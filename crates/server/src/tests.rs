use super::*;
use axum::{body::Body, http::Request, response::Response};
use tower::ServiceExt;
async fn call(a: &App, route: &str, cookie: &str, p: Option<Value>) -> Response {
    let request = Request::builder()
        .method(if p.is_some() { "POST" } else { "GET" })
        .uri(format!("/api/v1/{route}"))
        .header("host", "127.0.0.1:18080")
        .header("Content-Type", "application/json")
        .header("x-wvp", "1")
        .header("Cookie", cookie)
        .body(Body::from(p.map(|v| v.to_string()).unwrap_or_default()))
        .unwrap();
    router(a.clone()).oneshot(request).await.unwrap()
}
#[tokio::test]
async fn lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/test.db?mode=rwc", dir.path().display());
    let mut a = init(&url).await.unwrap();
    let sip_path = dir.path().join("sip.json");
    a.settings = Arc::new(sip::settings::Settings::new(sip_path.clone()));
    assert_eq!(call(&a, "sip/config", "", None).await.status(), 401);
    assert_eq!(call(&a, "devices", "", None).await.status(), 401);
    assert_eq!(call(&a, "channels", "", None).await.status(), 401);
    assert_eq!(
        call(&a, "live-sessions", "", Some(json!({"channel_id":"none"})))
            .await
            .status(),
        401
    );
    let login = json!({"password":"Test-only-credential","setup":true});
    let r = call(&a, "login", "", Some(login.clone())).await;
    assert_eq!(r.status(), 204);
    let c = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    assert_eq!(call(&a, "login", "", Some(login)).await.status(), 409);
    let device = json!({"id":"34020000001320000001","name":"测试"});
    assert_eq!(
        call(&a, "devices", c, Some(device.clone())).await.status(),
        201
    );
    assert_eq!(
        call(&a, "live-sessions", c, Some(json!({"channel_id":"none"})))
            .await
            .status(),
        404
    );
    let listener = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut settings = json!({"listen":listener.local_addr().unwrap(),"tcp":false,"platform_id":"34020000002000000001","realm":"3402000000","passwords":{"34020000001320000001":"temporary-test-secret"}});
    assert_eq!(
        call(&a, "sip/config", c, Some(settings.clone()))
            .await
            .status(),
        409
    );
    assert!(!sip_path.exists());
    drop(listener);
    assert_eq!(
        call(&a, "sip/config", c, Some(settings.clone()))
            .await
            .status(),
        200
    );
    let r = call(&a, "sip/config", c, None).await;
    let bytes = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(!text.contains("temporary-test-secret"));
    assert!(text.contains("34020000001320000001"));
    settings["passwords"] = json!({});
    assert_eq!(
        call(&a, "sip/config", c, Some(settings)).await.status(),
        200
    );
    assert!(
        std::fs::read_to_string(&sip_path)
            .unwrap()
            .contains("temporary-test-secret")
    );
    let sync = "devices/34020000001320000001/catalog";
    assert_eq!(call(&a, sync, c, Some(json!({}))).await.status(), 409);
    assert_eq!(call(&a, "channels", c, None).await.status(), 200);
    a.db.close().await;
    let a = init(&url).await.unwrap();
    assert_eq!(call(&a, "devices", c, None).await.status(), 200);
    assert_eq!(
        call(&a, "devices", c, Some(device.clone())).await.status(),
        409
    );
    sqlx::query("UPDATE grants SET scope='other' WHERE action='device:add'")
        .execute(&a.db)
        .await
        .unwrap();
    assert_eq!(call(&a, "devices", c, Some(device)).await.status(), 403);
    assert_eq!(call(&a, sync, c, Some(json!({}))).await.status(), 403);
    assert_eq!(call(&a, "logout", c, Some(json!({}))).await.status(), 200);
    assert_eq!(call(&a, "devices", c, None).await.status(), 401);
}

#[tokio::test]
async fn sqlite_index() {
    use sa_token_adapter::storage::SaStorage;
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("schema.sql"))
        .execute(&pool)
        .await
        .unwrap();
    let s = store::Store(pool);
    for v in ["a", "b", "a"] {
        s.list_push("ids", v, true, None).await.unwrap();
    }
    assert_eq!(s.list_range("ids", 0, None).await.unwrap(), ["a", "b"]);
    assert!(s.list_remove("ids", "a").await.unwrap());
    assert_eq!(s.list_len("ids").await.unwrap(), 1);
    s.expire("ids", std::time::Duration::ZERO).await.unwrap();
    assert_eq!(s.list_len("ids").await.unwrap(), 0);
}

#[tokio::test]
async fn hook_play_auth_and_session_revoke_routes() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/hooks.db?mode=rwc", dir.path().display());
    let mut a = init(&url).await.unwrap();
    let hook_key = "k".repeat(32);
    a.hook = Some((hook_key.clone(), "node-1".into()));

    let login = json!({"password":"Test-only-credential","setup":true});
    let r = call(&a, "login", "", Some(login)).await;
    assert_eq!(r.status(), 204);
    let cookie_a = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let tok_a = cookie_a.strip_prefix("wvp=").unwrap().to_owned();

    let r2 = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Test-only-credential","setup":false})),
    )
    .await;
    assert_eq!(r2.status(), 204);
    let cookie_b = r2.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let tok_b = cookie_b.strip_prefix("wvp=").unwrap().to_owned();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let media = zlm::Media::local(listener.local_addr().unwrap());
    let (kick_tx, mut kick_rx) = tokio::sync::mpsc::channel(8);
    let mock_zlm = Router::new().route(
        "/index/api/kick_session",
        post(move |body: String| {
            let kick_tx = kick_tx.clone();
            async move {
                kick_tx.send(body).await.unwrap();
                Json(json!({"code":0,"msg":"success"}))
            }
        }),
    );
    let zlm_server = tokio::spawn(async move { axum::serve(listener, mock_zlm).await.unwrap() });

    let (lease_a, stream) = a
        .live
        .seed_ready_for_test("ch-demo", &tok_a, "admin", media.clone())
        .await;
    let lease_b = a
        .live
        .seed_viewer_for_test("ch-demo", &tok_b, "admin")
        .await;

    // Renew returns a tokenized WS-FLV URL for each viewer.
    let renew_a = call(
        &a,
        "live-sessions/ch-demo/renew",
        &cookie_a,
        Some(json!({"lease": lease_a})),
    )
    .await;
    assert_eq!(renew_a.status(), 200);
    let body_a: Value =
        serde_json::from_slice(&axum::body::to_bytes(renew_a.into_body(), 4096).await.unwrap())
            .unwrap();
    let url_a = body_a["url"].as_str().unwrap();
    let play_tok_a = url_a.split_once("?token=").unwrap().1;

    let hook_post = |route: &str, key: &str, payload: Value| {
        let app = a.clone();
        let req = Request::builder()
            .method("POST")
            .uri(format!("/hooks/zlm/{route}"))
            .header("Content-Type", "application/json")
            .header("x-wvp-hook", key)
            .body(Body::from(payload.to_string()))
            .unwrap();
        async move { router(app).oneshot(req).await.unwrap() }
    };

    // Untrusted hook key -> 403.
    let bad = hook_post(
        "on_play",
        "wrong",
        json!({"mediaServerId":"node-1","app":"rtp","vhost":"__defaultVhost__","stream":stream,"id":"s1","params":format!("token={play_tok_a}")}),
    )
    .await;
    assert_eq!(bad.status(), 403);

    // Valid token accepted once, then rejected on replay.
    let ok = hook_post(
        "on_play",
        &hook_key,
        json!({"mediaServerId":"node-1","app":"rtp","vhost":"__defaultVhost__","stream":stream,"id":"s-alice","params":format!("token={play_tok_a}")}),
    )
    .await;
    assert_eq!(ok.status(), 200);
    let ok_json: Value =
        serde_json::from_slice(&axum::body::to_bytes(ok.into_body(), 4096).await.unwrap())
            .unwrap();
    assert_eq!(ok_json["code"], 0);

    let replay = hook_post(
        "on_play",
        &hook_key,
        json!({"mediaServerId":"node-1","app":"rtp","vhost":"__defaultVhost__","stream":stream,"id":"s-copy","params":format!("token={play_tok_a}")}),
    )
    .await;
    let replay_json: Value =
        serde_json::from_slice(&axum::body::to_bytes(replay.into_body(), 4096).await.unwrap())
            .unwrap();
    assert_eq!(replay_json["code"], 401);

    // on_stream_none_reader tells ZLM not to close behind WVP's back.
    let none = hook_post(
        "on_stream_none_reader",
        &hook_key,
        json!({"mediaServerId":"node-1"}),
    )
    .await;
    let none_json: Value =
        serde_json::from_slice(&axum::body::to_bytes(none.into_body(), 4096).await.unwrap())
            .unwrap();
    assert_eq!(none_json, json!({"code":0,"close":false}));

    // Viewer B lists active sessions and revokes Viewer A without losing its own lease.
    let listed = call(&a, "live-sessions", &cookie_b, None).await;
    assert_eq!(listed.status(), 200);
    let sessions: Value =
        serde_json::from_slice(&axum::body::to_bytes(listed.into_body(), 8192).await.unwrap())
            .unwrap();
    let viewers = sessions[0]["viewers"].as_array().unwrap();
    assert_eq!(viewers.len(), 2);
    let alice_id = viewers
        .iter()
        .find(|v| v["current"] == false)
        .unwrap()["id"]
        .as_str()
        .unwrap();

    let revoked = call(
        &a,
        "live-sessions/ch-demo/revoke",
        &cookie_b,
        Some(json!({"viewer": alice_id})),
    )
    .await;
    assert_eq!(revoked.status(), 204);
    let kicked = tokio::time::timeout(std::time::Duration::from_secs(2), kick_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(kicked.contains("id=s-alice"));
    assert!(a.live.owns("ch-demo", &lease_b, &tok_b).await);
    assert!(!a.live.owns("ch-demo", &lease_a, &tok_a).await);

    // Viewer B connects and then disconnects via on_flow_report; revoking B sends no extra kick.
    let renew_b = call(
        &a,
        "live-sessions/ch-demo/renew",
        &cookie_b,
        Some(json!({"lease": lease_b})),
    )
    .await;
    let body_b: Value =
        serde_json::from_slice(&axum::body::to_bytes(renew_b.into_body(), 4096).await.unwrap())
            .unwrap();
    let play_tok_b = body_b["url"].as_str().unwrap().split_once("?token=").unwrap().1;
    let ok_b = hook_post(
        "on_play",
        &hook_key,
        json!({"mediaServerId":"node-1","app":"rtp","vhost":"__defaultVhost__","stream":stream,"id":"s-bob","params":format!("token={play_tok_b}")}),
    )
    .await;
    assert_eq!(ok_b.status(), 200);
    let flow = hook_post(
        "on_flow_report",
        &hook_key,
        json!({"mediaServerId":"node-1","app":"rtp","vhost":"__defaultVhost__","stream":stream,"id":"s-bob","isPlayer":true}),
    )
    .await;
    assert_eq!(flow.status(), 200);
    let stop_b = call(
        &a,
        "live-sessions/ch-demo/stop",
        &cookie_b,
        Some(json!({"lease": lease_b})),
    )
    .await;
    assert_eq!(stop_b.status(), 204);
    assert!(kick_rx.try_recv().is_err());

    zlm_server.abort();
}
