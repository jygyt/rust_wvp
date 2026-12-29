use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use wvp_storage::db::query_scalar;

#[derive(Clone, Default)]
struct ZoneZlm {
    id: &'static str,
    methods: Arc<std::sync::Mutex<Vec<String>>>,
    online: Arc<AtomicBool>,
}

impl ZoneZlm {
    fn count(&self, method: &str) -> usize {
        self.methods
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.as_str() == method)
            .count()
    }

    async fn spawn(
        app: &App,
        admin: &str,
        id: &'static str,
        zone: &str,
        streams: usize,
    ) -> (Self, tokio::task::JoinHandle<()>) {
        let z = Self {
            id,
            methods: Arc::new(std::sync::Mutex::new(Vec::new())),
            online: Arc::new(AtomicBool::new(true)),
        };
        let state = z.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = Router::new().route(
            "/index/api/{method}",
            post(
                move |axum::extract::Path(method): axum::extract::Path<String>| {
                    let s = state.clone();
                    async move {
                        s.methods.lock().unwrap().push(method.clone());
                        Json(match method.as_str() {
                            "getServerConfig" => {
                                json!({"code":0,"data":[{"general.mediaServerId":s.id}]})
                            }
                            "getMediaList" => {
                                let arr: Vec<Value> = (0..streams)
                                    .map(|i| json!({"vhost":"__defaultVhost__","app":"rtp","stream":format!("wvp_{i}"),"bytesSpeed":10000}))
                                    .collect();
                                json!({"code":0,"data":arr})
                            }
                            "listRtpServer" => json!({"code":0,"data":[]}),
                            "addStreamProxy" => {
                                json!({"code":0,"data":{"key":format!("__defaultVhost__/rtp/{}", s.id)}})
                            }
                            "delStreamProxy" => json!({"code":0,"data":{"flag":true}}),
                            "isMediaOnline" => {
                                json!({"code":0,"online":s.online.load(Ordering::SeqCst)})
                            }
                            "getMediaInfo" => json!({
                                "code": 0,
                                "online": s.online.load(Ordering::SeqCst),
                                "tracks": [
                                    {"codec_type": 0, "codec_id_name": "H264", "width": 1920, "height": 1080, "fps": 25}
                                ]
                            }),
                            _ => json!({"code":0}),
                        })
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
                "name": format!("ZLM-{id}"),
                "url": format!("http://{addr}"),
                "secret": "onvif-zone-secret",
                "allow_plain_http": true,
                "rtp_ip": "127.0.0.1",
                "rtp_port_min": 30000,
                "rtp_port_max": 30500,
                "max_streams": 100,
                "weight": 100,
                "network_zone": zone,
                "play_domain": format!("http://{addr}"),
                "webrtc_ice_ip": "127.0.0.1",
                "enabled": true
            })),
        )
        .await;
        assert_eq!(res.status(), Code::CREATED);
        (z, handle)
    }
}

async fn spawn_mock_onvif_camera(model: &'static str) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let xaddr = format!(
        "http://{}/onvif/device_service",
        listener.local_addr().unwrap()
    );
    let ep = xaddr.clone();
    let app = Router::new().route(
        "/onvif/device_service",
        post(move |body: String| {
            let ep = ep.clone();
            async move {
                if body.contains("GetSystemDateAndTime") {
                    r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetSystemDateAndTimeResponse><SystemDateAndTime><UTCDateTime><Time><Hour>12</Hour><Minute>0</Minute><Second>0</Second></Time><Date><Year>2026</Year><Month>12</Month><Day>28</Day></Date></UTCDateTime></SystemDateAndTime></GetSystemDateAndTimeResponse></s:Body></s:Envelope>"#.to_owned()
                } else if body.contains("GetDeviceInformation") {
                    format!(
                        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetDeviceInformationResponse><Manufacturer>HikTest</Manufacturer><Model>{model}</Model><FirmwareVersion>V5.7</FirmwareVersion><SerialNumber>SN-{model}</SerialNumber><HardwareId>HW1</HardwareId></GetDeviceInformationResponse></s:Body></s:Envelope>"#
                    )
                } else if body.contains("GetCapabilities") {
                    format!(
                        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetCapabilitiesResponse><Capabilities><Media><XAddr>{ep}</XAddr></Media><PTZ><XAddr>{ep}</XAddr></PTZ></Capabilities></GetCapabilitiesResponse></s:Body></s:Envelope>"#
                    )
                } else if body.contains("GetProfiles") {
                    r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetProfilesResponse><Profiles token="p_main"><Name>Main</Name><VideoSourceConfiguration><SourceToken>vs1</SourceToken></VideoSourceConfiguration><VideoEncoderConfiguration><Encoding>H264</Encoding><Resolution><Width>1920</Width><Height>1080</Height></Resolution></VideoEncoderConfiguration></Profiles></GetProfilesResponse></s:Body></s:Envelope>"#.to_owned()
                } else if body.contains("GetStreamUri") {
                    r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetStreamUriResponse><MediaUri><Uri>rtsp://127.0.0.1:554/stream1</Uri></MediaUri></GetStreamUriResponse></s:Body></s:Envelope>"#.to_owned()
                } else {
                    r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><Ok/></s:Body></s:Envelope>"#.to_owned()
                }
            }
        }),
    );
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (xaddr, handle)
}

async fn read_json(res: axum::response::Response) -> Value {
    serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 65536).await.unwrap()).unwrap()
}

#[tokio::test]
async fn onvif_enrolls_with_network_zone_and_routes_live_to_matching_zlm_and_supports_zone_update()
{
    let app = init("sqlite::memory:").await.unwrap();
    let admin = cookie(
        &call(
            &app,
            "login",
            "",
            Some(json!({"setup":true,"password":"Onvif-zone-test-123"})),
        )
        .await,
    );

    // node-a in zone-a has 0 load; node-b in zone-b has 50 load.
    let (za, ha) = ZoneZlm::spawn(&app, &admin, "node-a", "zone-a", 0).await;
    let (zb, hb) = ZoneZlm::spawn(&app, &admin, "node-b", "zone-b", 50).await;
    let _ = call(&app, "media/nodes/probe", &admin, Some(json!({}))).await;

    let (cam_xaddr, hcam) = spawn_mock_onvif_camera("DS-2CD-B1").await;

    // Enroll camera in zone-b -> must persist network_zone='zone-b' on onvif_devices & devices.
    let er = call(
        &app,
        "onvif/devices",
        &admin,
        Some(json!({
            "xaddr": cam_xaddr,
            "name": "B区东门枪机",
            "username": "admin",
            "password": "secret-password",
            "network_zone": "zone-b"
        })),
    )
    .await;
    assert_eq!(er.status(), Code::CREATED);
    let ev = read_json(er).await;
    assert_eq!(ev["network_zone"], "zone-b");
    let dev_id = ev["id"].as_str().unwrap().to_owned();
    let gb_id = ev["gb_device_id"].as_str().unwrap().to_owned();
    let ch_id = ev["profiles"][0]["channel_id"].as_str().unwrap().to_owned();

    let dev_zone: String = query_scalar("SELECT network_zone FROM devices WHERE id=?")
        .bind(&gb_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(dev_zone, "zone-b");

    // Start live preview -> MUST pick node-b (zone-b match beats lower load on node-a!).
    let sr = call(
        &app,
        "live-sessions",
        &admin,
        Some(json!({"channel_id": ch_id})),
    )
    .await;
    assert_eq!(sr.status(), Code::OK);
    assert_eq!(zb.count("addStreamProxy"), 1);
    assert_eq!(za.count("addStreamProxy"), 0);

    // Update ONVIF device to zone-a -> revokes active stream and routes next live preview to node-a!
    let ur = call(
        &app,
        &format!("onvif/devices/{dev_id}/update"),
        &admin,
        Some(json!({"network_zone": "zone-a", "name": "A区东门枪机"})),
    )
    .await;
    assert_eq!(ur.status(), Code::OK);
    let list = read_json(call(&app, "onvif/devices", &admin, None).await).await;
    assert_eq!(list[0]["network_zone"], "zone-a");
    assert_eq!(list[0]["name"], "A区东门枪机");

    let sr2 = call(
        &app,
        "live-sessions",
        &admin,
        Some(json!({"channel_id": ch_id})),
    )
    .await;
    assert_eq!(sr2.status(), Code::OK);
    assert_eq!(za.count("addStreamProxy"), 1);

    hcam.abort();
    ha.abort();
    hb.abort();
}

#[tokio::test]
async fn onvif_relays_crud_duplicate_detection_batch_enroll_and_staged_diagnose() {
    let app = init("sqlite::memory:").await.unwrap();
    let admin = cookie(
        &call(
            &app,
            "login",
            "",
            Some(json!({"setup":true,"password":"Onvif-zone-test-123"})),
        )
        .await,
    );
    let (_za, ha) = ZoneZlm::spawn(&app, &admin, "node-a", "zone-a", 0).await;
    let (zb, hb) = ZoneZlm::spawn(&app, &admin, "node-b", "zone-b", 10).await;
    let _ = call(&app, "media/nodes/probe", &admin, Some(json!({}))).await;

    let (cam_xaddr, hcam) = spawn_mock_onvif_camera("DS-2CD-B2").await;

    // Mock WS-Discovery responder announcing cam_xaddr.
    let disc_sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let disc_addr = disc_sock.local_addr().unwrap();
    let cam_xaddr_c = cam_xaddr.clone();
    let disc_srv = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        loop {
            let Ok((_, peer)) = disc_sock.recv_from(&mut buf).await else {
                break;
            };
            let reply = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><e:Envelope xmlns:e="http://www.w3.org/2003/05/soap-envelope" xmlns:w="http://schemas.xmlsoap.org/ws/2004/08/addressing" xmlns:d="http://schemas.xmlsoap.org/ws/2005/04/discovery"><e:Body><d:ProbeMatches><d:ProbeMatch><w:EndpointReference><w:Address>urn:uuid:cam-zone-b-1</w:Address></w:EndpointReference><d:Scopes>onvif://www.onvif.org/name/ZoneBCam onvif://www.onvif.org/hardware/DS-2CD-B2</d:Scopes><d:XAddrs>{cam_xaddr_c}</d:XAddrs></d:ProbeMatch></d:ProbeMatches></e:Body></e:Envelope>"#
            );
            let _ = disc_sock.send_to(reply.as_bytes(), peer).await;
        }
    });

    // 1. Save a discovery relay for zone-b.
    let cr = call(
        &app,
        "onvif/relays",
        &admin,
        Some(json!({
            "name": "B区机房代理",
            "target": disc_addr.to_string(),
            "network_zone": "zone-b",
            "note": "VLAN 50 发现代理"
        })),
    )
    .await;
    assert_eq!(cr.status(), Code::CREATED);
    let relay = read_json(cr).await;
    let relay_id = relay["id"].as_str().unwrap().to_owned();

    let relays = read_json(call(&app, "onvif/relays", &admin, None).await).await;
    assert_eq!(relays.as_array().unwrap().len(), 1);
    assert_eq!(relays[0]["network_zone"], "zone-b");

    // 2. Discover using saved relay_id -> device marked already_enrolled=false.
    let dr1 = call(
        &app,
        "onvif/discover",
        &admin,
        Some(json!({"relay_id": relay_id, "timeout_ms": 400})),
    )
    .await;
    assert_eq!(dr1.status(), Code::OK);
    let dv1 = read_json(dr1).await;
    assert_eq!(dv1["network_zone"], "zone-b");
    assert_eq!(dv1["devices"][0]["xaddrs"][0], cam_xaddr);
    assert_eq!(dv1["devices"][0]["already_enrolled"], false);

    // 3. Staged connectivity diagnosis (discovery + auth + zone-b media_route + temporary rtsp_pull & cleanup).
    let diag_res = call(
        &app,
        "onvif/diagnose",
        &admin,
        Some(json!({
            "xaddr": cam_xaddr,
            "username": "admin",
            "password": "pw",
            "network_zone": "zone-b",
            "target": disc_addr.to_string(),
            "timeout_ms": 400
        })),
    )
    .await;
    assert_eq!(diag_res.status(), Code::OK);
    let diag = read_json(diag_res).await;
    assert_eq!(diag["stages"]["discovery"]["ok"], true);
    assert_eq!(diag["stages"]["auth"]["ok"], true);
    assert_eq!(diag["stages"]["media_route"]["ok"], true);
    assert_eq!(diag["stages"]["media_route"]["node_id"], "node-b");
    assert_eq!(diag["stages"]["media_route"]["zone_matched"], true);
    assert_eq!(diag["stages"]["rtsp_pull"]["ok"], true);
    assert_eq!(zb.count("addStreamProxy"), 1);
    assert_eq!(
        zb.count("delStreamProxy"),
        1,
        "diagnostic pull must clean up temporary proxy"
    );

    // 4. Batch enroll: preserve input order across concurrent jobs and duplicate addresses.
    let br1 = call(
        &app,
        "onvif/devices/batch-enroll",
        &admin,
        Some(json!({
            "default_username": "admin",
            "default_password": "pw",
            "default_network_zone": "zone-b",
            "items": [
                {"xaddr": cam_xaddr, "name": "B区批量1"},
                {"xaddr": "ftp://invalid-scheme/onvif", "name": "无效设备"},
                {"xaddr": cam_xaddr, "name": "重复设备"}
            ]
        })),
    )
    .await;
    assert_eq!(br1.status(), Code::OK);
    let bv1 = read_json(br1).await;
    assert_eq!(bv1["enrolled"], 1);
    assert_eq!(bv1["failed"], 1);
    assert_eq!(bv1["duplicate"], 1);
    assert_eq!(bv1["results"][0]["status"], "enrolled");
    assert_eq!(bv1["results"][1]["status"], "failed");
    assert_eq!(
        bv1["results"][2]["existing_device_id"],
        bv1["results"][0]["id"]
    );

    // 5. Re-discover -> now flags already_enrolled=true!
    let dv2 = read_json(
        call(
            &app,
            "onvif/discover",
            &admin,
            Some(json!({"relay_id": relay_id, "timeout_ms": 400})),
        )
        .await,
    )
    .await;
    assert_eq!(dv2["devices"][0]["already_enrolled"], true);
    assert!(dv2["devices"][0]["existing_device_id"].as_str().is_some());

    // 6. Re-running batch enroll skips duplicate cleanly.
    let bv2 = read_json(
        call(
            &app,
            "onvif/devices/batch-enroll",
            &admin,
            Some(json!({
                "default_username": "admin",
                "default_password": "pw",
                "default_network_zone": "zone-b",
                "items": [{"xaddr": cam_xaddr}]
            })),
        )
        .await,
    )
    .await;
    assert_eq!(bv2["duplicate"], 1);
    assert_eq!(bv2["enrolled"], 0);

    // 7. Delete relay.
    let del = call(
        &app,
        &format!("onvif/relays/{relay_id}/delete"),
        &admin,
        Some(json!({})),
    )
    .await;
    assert_eq!(del.status(), Code::NO_CONTENT);

    disc_srv.abort();
    hcam.abort();
    ha.abort();
    hb.abort();
}
