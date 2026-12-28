use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use wvp_storage::db::{query, query_scalar};

#[derive(Clone, Default)]
struct MockZlm {
    id: &'static str,
    methods: Arc<std::sync::Mutex<Vec<String>>>,
    down: Arc<AtomicBool>,
    fail_open: Arc<AtomicBool>,
    streams: Arc<std::sync::atomic::AtomicUsize>,
}

impl MockZlm {
    fn count(&self, method: &str) -> usize {
        self.methods
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.as_str() == method)
            .count()
    }

    async fn spawn_and_register(
        app: &App,
        admin: &str,
        id: &'static str,
        zone: &str,
        streams: usize,
        max_streams: i64,
    ) -> (Self, std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let mock = Self {
            id,
            methods: Arc::new(std::sync::Mutex::new(Vec::new())),
            down: Arc::new(AtomicBool::new(false)),
            fail_open: Arc::new(AtomicBool::new(false)),
            streams: Arc::new(std::sync::atomic::AtomicUsize::new(streams)),
        };
        let state = mock.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = Router::new().route(
            "/index/api/{method}",
            post(
                move |axum::extract::Path(method): axum::extract::Path<String>| {
                    let s = state.clone();
                    async move {
                        if s.down.load(Ordering::SeqCst) {
                            return (
                                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                                axum::body::Body::from(r#"{"code":-1,"msg":"down"}"#),
                            );
                        }
                        s.methods.lock().unwrap().push(method.clone());
                        if method == "getSnap" {
                            return (
                                axum::http::StatusCode::OK,
                                axum::body::Body::from(vec![0xFFu8, 0xD8, 0xFF, 0xD9]),
                            );
                        }
                        let body = match method.as_str() {
                            "getServerConfig" => {
                                json!({"code":0,"data":[{"general.mediaServerId":s.id}]})
                            }
                            "getMediaList" => {
                                let n = s.streams.load(Ordering::SeqCst);
                                let arr: Vec<Value> = (0..n)
                                    .map(|i| json!({"vhost":"__defaultVhost__","app":"rtp","stream":format!("wvp_{i}"),"bytesSpeed":100000}))
                                    .collect();
                                json!({"code":0,"data":arr})
                            }
                            "listRtpServer" => json!({"code":0,"data":[]}),
                            "openRtpServer" => {
                                if s.fail_open.load(Ordering::SeqCst) {
                                    json!({"code":-1,"msg":"port busy"})
                                } else {
                                    json!({"code":0,"port":32100})
                                }
                            }
                            "addStreamProxy" => {
                                if s.fail_open.load(Ordering::SeqCst) {
                                    json!({"code":-1,"msg":"proxy failed"})
                                } else {
                                    json!({"code":0,"data":{"key":format!("__defaultVhost__/rtp/{}", s.id)}})
                                }
                            }
                            "delStreamProxy" => json!({"code":0,"data":{"flag":true}}),
                            "isMediaOnline" => json!({"code":0,"online":true}),
                            "closeRtpServer" => json!({"code":0,"hit":1}),
                            _ => json!({"code":0}),
                        };
                        (
                            axum::http::StatusCode::OK,
                            axum::body::Body::from(body.to_string()),
                        )
                    }
                },
            ),
        );
        let handle = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let res = call(
            app,
            "media/nodes",
            admin,
            Some(json!({
                "id": id,
                "name": format!("节点-{id}"),
                "url": format!("http://{addr}"),
                "secret": "zlm-test-secret-0123",
                "allow_plain_http": true,
                "rtp_ip": "127.0.0.1",
                "rtp_port_min": 30000,
                "rtp_port_max": 30500,
                "max_streams": max_streams,
                "weight": 100,
                "network_zone": zone,
                "play_domain": format!("http://{addr}"),
                "webrtc_ice_ip": "127.0.0.1",
                "enabled": true,
                "fail_threshold": 3
            })),
        )
        .await;
        assert_eq!(res.status(), Code::CREATED, "register {id} failed");
        (mock, addr, handle)
    }
}

async fn read_json(res: axum::response::Response) -> Value {
    serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 65536).await.unwrap()).unwrap()
}

#[tokio::test]
async fn consecutive_failures_degrade_before_eviction_and_auto_recover() {
    let app = init("sqlite::memory:").await.unwrap();
    let admin = cookie(
        &call(
            &app,
            "login",
            "",
            Some(json!({"setup":true,"password":"Sched-test-only-123"})),
        )
        .await,
    );
    let (_a, _addr_a, ha) =
        MockZlm::spawn_and_register(&app, &admin, "node-a", "lan", 4, 100).await;
    let (b, _addr_b, hb) = MockZlm::spawn_and_register(&app, &admin, "node-b", "lan", 1, 100).await;

    let probe0 = read_json(call(&app, "media/nodes/probe", &admin, Some(json!({}))).await).await;
    assert_eq!(probe0["online"], 2);

    // Seed an active live session on node-b.
    let media_b = app.media.media_by_id(&app.db, "node-b").await.unwrap();
    app.live
        .seed_ready_for_test("ch-degrade", "viewer-tok", "admin", media_b)
        .await;

    // Take node-b down.
    b.down.store(true, Ordering::SeqCst);

    // Failure #1: node-b enters degraded, keeps live session, new streams route to node-a!
    let p1 = read_json(call(&app, "media/nodes/probe", &admin, Some(json!({}))).await).await;
    assert_eq!(p1["online"], 1);
    assert_eq!(p1["degraded"], 1);
    assert_eq!(p1["offline"], 0);
    assert_eq!(p1["evicted_sessions"], 0);
    assert_eq!(
        app.live.summary(true, &Default::default()).await["viewers"],
        1,
        "1st probe failure must NOT evict existing sessions"
    );
    let resolved = read_json(call(&app, "media/resolve?zone=lan", &admin, None).await).await;
    assert_eq!(resolved["node_id"], "node-a");

    // Failure #2: still degraded, still preserves session.
    let p2 = read_json(call(&app, "media/nodes/probe", &admin, Some(json!({}))).await).await;
    assert_eq!(p2["degraded"], 1);
    assert_eq!(p2["offline"], 0);
    assert_eq!(p2["evicted_sessions"], 0);
    assert_eq!(
        app.live.summary(true, &Default::default()).await["viewers"],
        1
    );

    // Failure #3 (reaches threshold=3): transitions to offline and evicts orphan sessions!
    let p3 = read_json(call(&app, "media/nodes/probe", &admin, Some(json!({}))).await).await;
    assert_eq!(p3["offline"], 1);
    assert_eq!(p3["evicted_sessions"], 1);
    assert_eq!(
        app.live.summary(true, &Default::default()).await["viewers"],
        0
    );

    // Bring node-b back up -> next probe auto-recovers to online and resets consecutive_failures.
    b.down.store(false, Ordering::SeqCst);
    let p4 = read_json(call(&app, "media/nodes/probe", &admin, Some(json!({}))).await).await;
    assert_eq!(p4["online"], 2);
    assert_eq!(p4["offline"], 0);
    let nodes = read_json(call(&app, "media/nodes", &admin, None).await).await;
    let nb = nodes
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "node-b")
        .unwrap();
    assert_eq!(nb["status"], "online");
    assert_eq!(nb["consecutive_failures"], 0);

    ha.abort();
    hb.abort();
}

#[tokio::test]
async fn maintenance_mode_drains_without_evicting_and_blocks_new_streams() {
    let app = init("sqlite::memory:").await.unwrap();
    let admin = cookie(
        &call(
            &app,
            "login",
            "",
            Some(json!({"setup":true,"password":"Sched-test-only-123"})),
        )
        .await,
    );
    let (_a, _addr_a, ha) =
        MockZlm::spawn_and_register(&app, &admin, "node-a", "lan", 40, 100).await;
    let (_b, _addr_b, hb) =
        MockZlm::spawn_and_register(&app, &admin, "node-b", "lan", 0, 100).await;
    let _ = call(&app, "media/nodes/probe", &admin, Some(json!({}))).await;

    let media_b = app.media.media_by_id(&app.db, "node-b").await.unwrap();
    app.live
        .seed_ready_for_test("ch-maint", "viewer-tok", "admin", media_b)
        .await;

    // Enable maintenance mode on node-b.
    let res = call(
        &app,
        "media/nodes/node-b/maintenance",
        &admin,
        Some(json!({"maintenance": true})),
    )
    .await;
    assert_eq!(res.status(), Code::OK);

    // Existing live session stays intact!
    assert_eq!(
        app.live.summary(true, &Default::default()).await["viewers"],
        1
    );

    // New streams avoid maintenance node-b and choose node-a.
    let picked = read_json(call(&app, "media/resolve?zone=lan", &admin, None).await).await;
    assert_eq!(picked["node_id"], "node-a");

    // Probe must keep maintenance status instead of silently reverting to online.
    let _ = call(&app, "media/nodes/node-b/probe", &admin, Some(json!({}))).await;
    let nodes = read_json(call(&app, "media/nodes", &admin, None).await).await;
    let nb = nodes
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "node-b")
        .unwrap();
    assert_eq!(nb["maintenance"], true);
    assert_eq!(nb["status"], "maintenance");

    // Exit maintenance mode -> probe brings node-b back online and eligible for scheduling.
    let res2 = call(
        &app,
        "media/nodes/node-b/maintenance",
        &admin,
        Some(json!({"maintenance": false})),
    )
    .await;
    assert_eq!(res2.status(), Code::OK);
    let _ = call(&app, "media/nodes/node-b/probe", &admin, Some(json!({}))).await;
    let picked2 = read_json(call(&app, "media/resolve?zone=lan", &admin, None).await).await;
    assert_eq!(picked2["node_id"], "node-b");

    ha.abort();
    hb.abort();
}

#[tokio::test]
async fn unified_zlm_scheduling_for_playback_download_talk_proxy_alarm_and_sessions_view() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/unified.db?mode=rwc", dir.path().display());
    let mut app = init(&url).await.unwrap();
    let (sip_state, ipc, sip_task) = sip::tests::camera_on_db(app.db.clone()).await;
    app.presence = sip_state;

    let admin = cookie(
        &call(
            &app,
            "login",
            "",
            Some(json!({"setup":true,"password":"Sched-test-only-123"})),
        )
        .await,
    );

    // Register custom network zones zone-a and zone-b (no data/zlm.json!).
    let (a_zlm, _addr_a, ha) =
        MockZlm::spawn_and_register(&app, &admin, "node-a", "zone-a", 0, 100).await;
    let (b_zlm, _addr_b, hb) =
        MockZlm::spawn_and_register(&app, &admin, "node-b", "zone-b", 0, 100).await;
    let _ = call(&app, "media/nodes/probe", &admin, Some(json!({}))).await;

    // Assign the GB camera to zone-b.
    query("UPDATE devices SET network_zone='zone-b' WHERE id='34020000001320000001'")
        .execute(&app.db)
        .await
        .unwrap();
    let ch_id: String = query_scalar(
        "SELECT channel_id FROM channels WHERE device_id='34020000001320000001' LIMIT 1",
    )
    .fetch_one(&app.db)
    .await
    .unwrap();

    // Auto-reply 200 OK to SIP INVITEs from the simulated camera.
    let sip_reply = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        for _ in 0..4 {
            let Ok(Ok((n, peer))) =
                tokio::time::timeout(std::time::Duration::from_secs(4), ipc.recv_from(&mut buf))
                    .await
            else {
                break;
            };
            let req = std::str::from_utf8(&buf[..n]).unwrap_or("");
            if req.starts_with("INVITE ") || req.starts_with("BYE ") {
                let mut out = String::from("SIP/2.0 200 OK\r\n");
                for name in ["Via:", "From:", "To:", "Call-ID:", "CSeq:"] {
                    if let Some(line) = req.lines().find(|s| s.starts_with(name)) {
                        out.push_str(line);
                        if name == "To:" && !line.contains(";tag=") {
                            out.push_str(";tag=simcam");
                        }
                        out.push_str("\r\n");
                    }
                }
                out.push_str("Content-Length: 0\r\n\r\n");
                let _ = ipc.send_to(out.as_bytes(), peer).await;
            }
        }
    });

    // 1. Playback starts on node-b (zone-b) and persists zlm_node='node-b'.
    let pb_res = call(
        &app,
        &format!("channels/{ch_id}/playback/start"),
        &admin,
        Some(json!({"start_time":"2026-12-25T08:00:00","end_time":"2026-12-25T09:00:00"})),
    )
    .await;
    assert_eq!(pb_res.status(), Code::OK);
    let pb = read_json(pb_res).await;
    let pb_stream = pb["stream"].as_str().unwrap().to_owned();

    // 2. Download starts on node-b (zone-b) and persists zlm_node='node-b'.
    let dl_res = call(
        &app,
        &format!("channels/{ch_id}/downloads"),
        &admin,
        Some(
            json!({"start_time":"2026-12-25T08:00:00","end_time":"2026-12-25T08:10:00","speed":4}),
        ),
    )
    .await;
    assert_eq!(dl_res.status(), Code::CREATED);
    let dl = read_json(dl_res).await;
    let dl_stream = dl["stream"].as_str().unwrap().to_owned();

    // Wait briefly for spawned SIP/ZLM tasks to call openRtpServer and save active_dialogs.
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    let pb_node: String = query_scalar("SELECT zlm_node FROM active_dialogs WHERE stream_id=?")
        .bind(&pb_stream)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(pb_node, "node-b");
    let dl_node: String = query_scalar("SELECT zlm_node FROM active_dialogs WHERE stream_id=?")
        .bind(&dl_stream)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(dl_node, "node-b");

    // 3. Voice talk (sendrecv) schedules on node-b (zone-b).
    let talk_res = call(
        &app,
        &format!("channels/{ch_id}/talk/start"),
        &admin,
        Some(json!({"mode":"sendrecv"})),
    )
    .await;
    assert_eq!(talk_res.status(), Code::OK);

    // 4. Pull proxy in zone-b (on_demand: false) auto-starts on node-b and persists zlm_node.
    let proxy_res = call(
        &app,
        "streams/proxies",
        &admin,
        Some(json!({
            "name": "B区RTSP拉流",
            "url": "rtsp://127.0.0.1:554/zoneb/cam1",
            "network_zone": "zone-b",
            "on_demand": false,
            "enabled": true
        })),
    )
    .await;
    assert_eq!(proxy_res.status(), Code::CREATED);
    let proxy = read_json(proxy_res).await;
    let proxy_id = proxy["id"].as_str().unwrap().to_owned();
    assert_eq!(proxy["status"], "pulling");
    let proxy_node: String = query_scalar("SELECT zlm_node FROM stream_proxies WHERE id=?")
        .bind(&proxy_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(proxy_node, "node-b");
    assert_eq!(a_zlm.count("openRtpServer"), 0);
    assert_eq!(a_zlm.count("addStreamProxy"), 0);
    assert!(b_zlm.count("openRtpServer") >= 3);
    assert_eq!(b_zlm.count("addStreamProxy"), 1);

    // 5. Alarm snapshot uses the live stream's active node (node-b), not Media::load().
    let media_b = app.media.media_by_id(&app.db, "node-b").await.unwrap();
    app.live
        .seed_ready_for_test(&ch_id, "alarm-viewer", "admin", media_b)
        .await;
    let snap_dir = dir.path().join("snaps");
    app.alarms.set_snap_root_for_test(snap_dir).await;
    let ch_code: String = query_scalar("SELECT code FROM channels WHERE channel_id=?")
        .bind(&ch_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let alarm_id = app
        .alarms
        .ingest_alarm(
            &app.db,
            &app.live,
            crate::alarm::AlarmEvent {
                device_id: "34020000001320000001".into(),
                channel_code: ch_code,
                alarm_time: "2026-12-28T09:00:00".into(),
                alarm_epoch: 1800000000,
                alarm_priority: "1".into(),
                alarm_method: "5".into(),
                alarm_type: "2".into(),
                description: "motion".into(),
                longitude: None,
                latitude: None,
            },
        )
        .await
        .unwrap();
    let snap_path: String = query_scalar("SELECT snapshot_path FROM alarms WHERE id=?")
        .bind(&alarm_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert!(
        !snap_path.is_empty(),
        "alarm must capture snapshot from source node"
    );
    assert_eq!(b_zlm.count("getSnap"), 1);
    assert_eq!(a_zlm.count("getSnap"), 0);

    // 6. Per-node running business sessions endpoint lists live, playback, download, talk, and proxy!
    let sess_res = call(&app, "media/nodes/node-b/sessions", &admin, None).await;
    assert_eq!(sess_res.status(), Code::OK);
    let sess = read_json(sess_res).await;
    let items = sess["sessions"].as_array().unwrap();
    for kind in ["live", "playback", "download", "talk", "proxy"] {
        assert!(
            items.iter().any(|it| it["kind"] == kind),
            "missing session kind {kind} in {sess}"
        );
    }

    // 7. Stopping proxy calls delStreamProxy on node-b (its assigned node).
    let stop_proxy = call(
        &app,
        &format!("streams/proxies/{proxy_id}/stop"),
        &admin,
        Some(json!({})),
    )
    .await;
    assert_eq!(stop_proxy.status(), Code::OK);
    assert_eq!(b_zlm.count("delStreamProxy"), 1);
    assert_eq!(a_zlm.count("delStreamProxy"), 0);

    // 8. 3 consecutive failures on node-b evict live, playback, download, and talk sessions.
    b_zlm.down.store(true, Ordering::SeqCst);
    for _ in 0..3 {
        let _ = call(&app, "media/nodes/node-b/probe", &admin, Some(json!({}))).await;
    }
    let after = read_json(call(&app, "media/nodes/node-b/sessions", &admin, None).await).await;
    assert_eq!(after["sessions"].as_array().unwrap().len(), 0);

    sip_reply.abort();
    sip_task.abort();
    ha.abort();
    hb.abort();
}

#[tokio::test]
async fn failover_retry_across_candidates_when_first_node_rejects_stream() {
    let app = init("sqlite::memory:").await.unwrap();
    let admin = cookie(
        &call(
            &app,
            "login",
            "",
            Some(json!({"setup":true,"password":"Sched-test-only-123"})),
        )
        .await,
    );
    let (a_zlm, _addr_a, ha) =
        MockZlm::spawn_and_register(&app, &admin, "node-a", "zone-a", 0, 100).await;
    let (b_zlm, _addr_b, hb) =
        MockZlm::spawn_and_register(&app, &admin, "node-b", "zone-a", 10, 100).await;
    let _ = call(&app, "media/nodes/probe", &admin, Some(json!({}))).await;

    // node-a has lower load so it is chosen first, but fails addStreamProxy.
    a_zlm.fail_open.store(true, Ordering::SeqCst);

    let proxy_res = call(
        &app,
        "streams/proxies",
        &admin,
        Some(json!({
            "name": "自动重试拉流",
            "url": "rtsp://127.0.0.1:554/failover/cam1",
            "network_zone": "zone-a",
            "on_demand": true,
            "enabled": true
        })),
    )
    .await;
    assert_eq!(proxy_res.status(), Code::CREATED);
    let proxy_id = read_json(proxy_res).await["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let start = call(
        &app,
        &format!("streams/proxies/{proxy_id}/start"),
        &admin,
        Some(json!({})),
    )
    .await;
    assert_eq!(
        start.status(),
        Code::OK,
        "must fail over to node-b on node-a error"
    );
    assert_eq!(a_zlm.count("addStreamProxy"), 1);
    assert_eq!(b_zlm.count("addStreamProxy"), 1);
    let assigned: String = query_scalar("SELECT zlm_node FROM stream_proxies WHERE id=?")
        .bind(&proxy_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(assigned, "node-b");

    ha.abort();
    hb.abort();
}
