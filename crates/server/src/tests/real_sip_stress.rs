use super::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::net::UdpSocket;
use wvp_storage::db::query_scalar;
use wvp_tools::stress::{SipTransport, StressConfig, run_stress};

/// Real end-to-end integration test:
/// boots an actual `wvp-server` HTTP router + real UDP `sip::Registrar` +
/// a ZLM mock that binds REAL OS UDP RTP sockets and marks a stream online
/// ONLY after genuine RFC 3550 RTP/MPEG-PS packets arrive on that UDP port,
/// then drives `wvp_tools::stress::run_stress` in `live_target` mode against it!
#[tokio::test]
async fn live_target_stress_registers_real_sip_devices_and_delivers_real_rtp_to_zlm() {
    let dir = tempfile::tempdir().unwrap();
    let db_url = format!("sqlite://{}/stress_e2e.db?mode=rwc", dir.path().display());
    let mut app = init(&db_url).await.unwrap();
    app.settings = Arc::new(sip::settings::Settings::new(dir.path().join("sip.json")));

    // 1. Setup admin account & login cookie.
    let login = call(
        &app,
        "login",
        "",
        Some(json!({"setup": true, "password": "Stress-Admin-Pass-123"})),
    )
    .await;
    assert_eq!(login.status(), Code::NO_CONTENT);
    let admin = cookie(&login);

    // 2. Spawn ZLM mock with REAL UDP RTP sockets that only report `online=true`
    //    once actual RFC 3550 PT=96 MPEG-PS packets arrive on the opened RTP port!
    let rtp_packets_arrived = Arc::new(AtomicUsize::new(0));
    let stream_online: Arc<tokio::sync::Mutex<HashMap<String, bool>>> =
        Arc::new(tokio::sync::Mutex::new(HashMap::new()));
    let stream_tasks: Arc<tokio::sync::Mutex<HashMap<String, tokio::task::JoinHandle<()>>>> =
        Arc::new(tokio::sync::Mutex::new(HashMap::new()));

    let zlm_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let zlm_addr = zlm_listener.local_addr().unwrap();
    let arrived_c = rtp_packets_arrived.clone();
    let online_c = stream_online.clone();
    let tasks_c = stream_tasks.clone();
    let zlm_router = Router::new().route(
        "/index/api/{method}",
        post(
            move |axum::extract::Path(method): axum::extract::Path<String>, body: String| {
                let arrived = arrived_c.clone();
                let online = online_c.clone();
                let tasks = tasks_c.clone();
                async move {
                    let param = |k: &str| {
                        body.split('&')
                            .filter_map(|p| p.split_once('='))
                            .find_map(|(pk, pv)| (pk == k).then(|| pv.to_owned()))
                            .unwrap_or_default()
                    };
                    match method.as_str() {
                        "getServerConfig" => Json(
                            json!({"code":0,"data":[{"general.mediaServerId":"zlm-stress"}]}),
                        ),
                        "getMediaList" | "listRtpServer" => Json(json!({"code":0,"data":[]})),
                        "openRtpServer" => {
                            let stream_id = param("stream_id");
                            let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
                            let port = sock.local_addr().unwrap().port();
                            online.lock().await.insert(stream_id.clone(), false);
                            let online_rx = online.clone();
                            let arrived_rx = arrived.clone();
                            let st_name = stream_id.clone();
                            let jh = tokio::spawn(async move {
                                let mut buf = [0u8; 2048];
                                loop {
                                    let Ok((n, _)) = sock.recv_from(&mut buf).await else {
                                        break;
                                    };
                                    // Verify genuine RFC 3550 RTP v2 PT=96 + MPEG-PS pack header!
                                    if n >= 16
                                        && (buf[0] >> 6) == 2
                                        && (buf[1] & 0x7f) == 96
                                        && &buf[12..16] == b"\x00\x00\x01\xBA"
                                    {
                                        arrived_rx.fetch_add(1, Ordering::Relaxed);
                                        online_rx.lock().await.insert(st_name.clone(), true);
                                    }
                                }
                            });
                            if let Some(old) = tasks.lock().await.insert(stream_id, jh) {
                                old.abort();
                            }
                            Json(json!({"code":0,"port":port}))
                        }
                        "isMediaOnline" => {
                            let stream = param("stream");
                            let is_on = online.lock().await.get(&stream).copied().unwrap_or(false);
                            Json(json!({"code":0,"online":is_on}))
                        }
                        "getMediaInfo" => {
                            let stream = param("stream");
                            let is_on = online.lock().await.get(&stream).copied().unwrap_or(false);
                            Json(json!({
                                "code":0,
                                "online":is_on,
                                "tracks":[{"codec_type":0,"codec_id_name":"H264","width":1920,"height":1080,"fps":25}]
                            }))
                        }
                        "closeRtpServer" => {
                            let stream_id = param("stream_id");
                            online.lock().await.remove(&stream_id);
                            if let Some(jh) = tasks.lock().await.remove(&stream_id) {
                                jh.abort();
                            }
                            Json(json!({"code":0,"hit":1}))
                        }
                        _ => Json(json!({"code":0})),
                    }
                }
            },
        ),
    );
    let zlm_srv = tokio::spawn(async move { axum::serve(zlm_listener, zlm_router).await.unwrap() });

    // Register ZLM node in media_nodes & probe online.
    assert_eq!(
        call(
            &app,
            "media/nodes",
            &admin,
            Some(json!({
                "id": "zlm-stress",
                "name": "压测节点",
                "url": format!("http://{zlm_addr}"),
                "secret": "zlm-stress-secret",
                "allow_plain_http": true,
                "rtp_ip": "127.0.0.1",
                "rtp_port_min": 30000,
                "rtp_port_max": 30500,
                "max_streams": 200,
                "network_zone": "lan",
                "enabled": true
            })),
        )
        .await
        .status(),
        Code::CREATED
    );
    assert_eq!(
        call(&app, "media/nodes/probe", &admin, Some(json!({})))
            .await
            .status(),
        Code::OK
    );

    // 3. Pick a free local UDP port and start REAL `wvp-server` SIP Registrar via HTTP API!
    let probe_udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let sip_addr = probe_udp.local_addr().unwrap();
    drop(probe_udp);

    // Use a temporary SIP settings file in tempdir so workspace data/sip.json is untouched.
    let sip_res = call(
        &app,
        "sip/config",
        &admin,
        Some(json!({
            "listen": sip_addr.to_string(),
            "tcp": false,
            "platform_id": "34020000002000000001",
            "realm": "3402000000",
            "default_password": "stress-sip-password-123"
        })),
    )
    .await;
    assert_eq!(sip_res.status(), Code::OK);

    // 4. Serve REAL HTTP API for `wvp-server`.
    let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = http_listener.local_addr().unwrap();
    let http_srv = tokio::spawn({
        let app_c = app.clone();
        let host_str = http_addr.to_string();
        async move {
            axum::serve(
                http_listener,
                router_with_allowed_hosts(app_c, vec![host_str]),
            )
            .await
            .unwrap();
        }
    });

    // 5. Run real `live_target` stress against our running `wvp-server`!
    let mut cfg = StressConfig::loopback(6, 3, 4, SipTransport::Udp, 0);
    cfg.sip_target = Some(sip_addr);
    cfg.password = "stress-sip-password-123".into();
    cfg.api_base = Some(format!("http://{http_addr}"));
    cfg.api_user = Some("admin".into());
    cfg.api_pass = Some("Stress-Admin-Pass-123".into());

    let report = run_stress(cfg).await.expect("live_target stress failed");
    assert_eq!(report.mode, "live_target");
    assert_eq!(report.devices_registered, 6, "report={report:?}");
    assert_eq!(report.live_streams_ok, 4, "report={report:?}");
    assert_eq!(report.failed, 0, "report={report:?}");
    assert_eq!(report.active_dialogs_after_stop, 0);
    assert!(report.first_frame_p95_ms <= 3000.0);
    assert!(
        rtp_packets_arrived.load(Ordering::Relaxed) >= 4,
        "mock ZLM must receive real RFC 3550 RTP/PS packets on its UDP ports"
    );

    let db_channels: i64 =
        query_scalar("SELECT COUNT(*) FROM channels WHERE source_type='gb28181'")
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(
        db_channels, 18,
        "all 6x3=18 channels must persist via real Catalog"
    );

    http_srv.abort();
    zlm_srv.abort();
    for (_, jh) in stream_tasks.lock().await.drain() {
        jh.abort();
    }
}
