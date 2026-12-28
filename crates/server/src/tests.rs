use super::*;
use axum::{body::Body, http::Request, response::Response};
use tower::ServiceExt;
fn cookie(res: &Response) -> String {
    res.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}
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
    wvp_storage::db::query(
        "UPDATE role_channel_scopes SET scope='other' WHERE role='administrator'",
    )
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
    sqlx::raw_sql(wvp_storage::SCHEMA_SQL)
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
    let body_a: Value = serde_json::from_slice(
        &axum::body::to_bytes(renew_a.into_body(), 4096)
            .await
            .unwrap(),
    )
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
        serde_json::from_slice(&axum::body::to_bytes(ok.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(ok_json["code"], 0);

    let replay = hook_post(
        "on_play",
        &hook_key,
        json!({"mediaServerId":"node-1","app":"rtp","vhost":"__defaultVhost__","stream":stream,"id":"s-copy","params":format!("token={play_tok_a}")}),
    )
    .await;
    let replay_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(replay.into_body(), 4096)
            .await
            .unwrap(),
    )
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
    let sessions: Value = serde_json::from_slice(
        &axum::body::to_bytes(listed.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    let viewers = sessions[0]["viewers"].as_array().unwrap();
    assert_eq!(viewers.len(), 2);
    let alice_id = viewers.iter().find(|v| v["current"] == false).unwrap()["id"]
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
    let body_b: Value = serde_json::from_slice(
        &axum::body::to_bytes(renew_b.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    let play_tok_b = body_b["url"]
        .as_str()
        .unwrap()
        .split_once("?token=")
        .unwrap()
        .1;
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

#[tokio::test]
async fn same_role_scope_anti_escalation_and_revocation_kicks_zlm() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/rbac.db?mode=rwc", dir.path().display());
    let mut a = init(&url).await.unwrap();
    let hook_key = "h".repeat(32);
    a.hook = Some((hook_key.clone(), "node-1".into()));

    // Setup built-in admin.
    let r = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Admin-strong-pass-123","setup":true})),
    )
    .await;
    assert_eq!(r.status(), 204);
    let admin_cookie = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    // Register two devices and three channels (ch-a, ch-b, ch-c).
    for (dev, name) in [
        ("34020000001320000001", "东区NVR"),
        ("34020000001320000002", "北区NVR"),
    ] {
        assert_eq!(
            call(
                &a,
                "devices",
                &admin_cookie,
                Some(json!({"id": dev, "name": name}))
            )
            .await
            .status(),
            201
        );
    }
    for (cid, dev, code, name) in [
        (
            "ch-a",
            "34020000001320000001",
            "34020000001320000011",
            "东门通道A",
        ),
        (
            "ch-b",
            "34020000001320000001",
            "34020000001320000012",
            "西门通道B",
        ),
        (
            "ch-c",
            "34020000001320000002",
            "34020000001320000013",
            "北门通道C",
        ),
    ] {
        wvp_storage::db::query(
            "INSERT INTO channels(channel_id,device_id,code,name,parent,status,revision) VALUES(?,?,?,?,'root','ON',1)",
        )
        .bind(cid)
        .bind(dev)
        .bind(code)
        .bind(name)
        .execute(&a.db)
        .await
        .unwrap();
    }

    // Role alpha: can play + PTZ control ch-a.
    assert_eq!(
        call(
            &a,
            "roles",
            &admin_cookie,
            Some(json!({
                "name": "role_alpha",
                "description": "甲组可控A",
                "actions": ["device:list", "live:play", "ptz:control"],
                "scopes": ["ch-a"]
            })),
        )
        .await
        .status(),
        200
    );
    // Role beta: can only view/play ch-b (no PTZ).
    assert_eq!(
        call(
            &a,
            "roles",
            &admin_cookie,
            Some(json!({
                "name": "role_beta",
                "description": "乙组仅看B",
                "actions": ["device:list", "live:play"],
                "scopes": ["ch-b"]
            })),
        )
        .await
        .status(),
        200
    );
    // Create operator1 holding BOTH role_alpha and role_beta.
    assert_eq!(
        call(
            &a,
            "users",
            &admin_cookie,
            Some(json!({
                "username": "operator1",
                "password": "Operator-pass-12345",
                "roles": ["role_alpha", "role_beta"]
            })),
        )
        .await
        .status(),
        201
    );

    let op_login = call(
        &a,
        "login",
        "",
        Some(json!({
            "username": "operator1",
            "password": "Operator-pass-12345",
            "setup": false
        })),
    )
    .await;
    assert_eq!(op_login.status(), 204);
    let op_cookie = op_login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let op_tok = op_cookie.strip_prefix("wvp=").unwrap().to_owned();

    // Scope pushdown: operator1 sees only ch-a and ch-b, never ch-c, and only device 01.
    let ch_res = call(&a, "channels", &op_cookie, None).await;
    assert_eq!(ch_res.status(), 200);
    let ch_list: Value = serde_json::from_slice(
        &axum::body::to_bytes(ch_res.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    let visible_ids: Vec<&str> = ch_list
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(visible_ids, ["ch-a", "ch-b"]);
    let own_device = ch_list[0]["device"].as_str().unwrap();
    for (id, expected) in [(own_device, 2), ("unrelated", 0)] {
        let res = call(&a, &format!("channels?device_id={id}"), &op_cookie, None).await;
        let filtered: Value =
            serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 8192).await.unwrap())
                .unwrap();
        assert_eq!(filtered.as_array().unwrap().len(), expected);
    }

    let dev_res = call(&a, "devices", &op_cookie, None).await;
    assert_eq!(dev_res.status(), 200);
    let dev_list: Value = serde_json::from_slice(
        &axum::body::to_bytes(dev_res.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(dev_list.as_array().unwrap().len(), 1);

    // operator1 cannot access user management or unauthorized ch-c.
    assert_eq!(call(&a, "users", &op_cookie, None).await.status(), 403);
    assert_eq!(
        call(
            &a,
            "live-sessions",
            &op_cookie,
            Some(json!({"channel_id": "ch-c"}))
        )
        .await
        .status(),
        403
    );

    // Seed active live playback for operator1 on both ch-a and ch-b, plus admin on ch-b.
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

    let admin_tok = admin_cookie.strip_prefix("wvp=").unwrap().to_owned();
    let (lease_a, stream_a) = a
        .live
        .seed_ready_for_test("ch-a", &op_tok, "operator1", media.clone())
        .await;
    let (lease_b, stream_b) = a
        .live
        .seed_ready_for_test("ch-b", &op_tok, "operator1", media.clone())
        .await;
    let lease_admin_b = a
        .live
        .seed_viewer_for_test("ch-b", &admin_tok, "admin")
        .await;

    for (ch, lease, stream, sid) in [
        ("ch-a", &lease_a, &stream_a, "zlm-op-a"),
        ("ch-b", &lease_b, &stream_b, "zlm-op-b"),
    ] {
        let tok = a.live.issue_token(ch, lease, &op_tok).await.unwrap();
        assert!(a.live.authorize_play(stream, &tok, sid).await);
    }
    let tok_adm = a
        .live
        .issue_token("ch-b", &lease_admin_b, &admin_tok)
        .await
        .unwrap();
    assert!(
        a.live
            .authorize_play(&stream_b, &tok_adm, "zlm-admin-b")
            .await
    );

    // Same-role anti-escalation:
    // PTZ on ch-a passes RBAC (device offline -> 409), while PTZ on ch-b MUST be 403!
    assert_eq!(
        call(
            &a,
            "live-sessions/ch-a/ptz",
            &op_cookie,
            Some(json!({"lease": lease_a, "direction": "left", "speed": 64})),
        )
        .await
        .status(),
        409
    );
    assert_eq!(
        call(
            &a,
            "live-sessions/ch-b/ptz",
            &op_cookie,
            Some(json!({"lease": lease_b, "direction": "left", "speed": 64})),
        )
        .await
        .status(),
        403
    );

    // Shrinking role_beta to remove live:play immediately kicks ONLY operator1's zlm-op-b;
    // operator1's ch-a stream AND admin's ch-b stream continue uninterrupted!
    assert_eq!(
        call(
            &a,
            "roles",
            &admin_cookie,
            Some(json!({
                "name": "role_beta",
                "description": "乙组仅看目录",
                "actions": ["device:list"],
                "scopes": ["ch-b"]
            })),
        )
        .await
        .status(),
        200
    );
    let kicked_b = tokio::time::timeout(std::time::Duration::from_secs(2), kick_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(kicked_b.contains("id=zlm-op-b"), "{kicked_b}");
    assert!(kick_rx.try_recv().is_err());
    assert!(!a.live.owns("ch-b", &lease_b, &op_tok).await);
    assert!(a.live.owns("ch-a", &lease_a, &op_tok).await);
    assert!(a.live.owns("ch-b", &lease_admin_b, &admin_tok).await);

    // Kicking operator1 off the platform immediately kicks zlm-op-a and invalidates op_cookie!
    assert_eq!(
        call(&a, "users/operator1/kick", &admin_cookie, Some(json!({})))
            .await
            .status(),
        200
    );
    let kicked_a = tokio::time::timeout(std::time::Duration::from_secs(2), kick_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(kicked_a.contains("id=zlm-op-a"), "{kicked_a}");
    assert!(kick_rx.try_recv().is_err());
    assert_eq!(call(&a, "channels", &op_cookie, None).await.status(), 401);
    assert!(a.live.owns("ch-b", &lease_admin_b, &admin_tok).await);

    zlm_server.abort();
}

#[tokio::test]
async fn legacy_admin_db_upgrades_cleanly_to_rbac() {
    use argon2::PasswordHasher;
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/legacy.db?mode=rwc", dir.path().display());
    {
        let old = DbPool::connect(&url).await.unwrap();
        old.execute_raw(
            "CREATE TABLE sessions(k TEXT PRIMARY KEY,v TEXT NOT NULL,deadline REAL);
             CREATE TABLE admins(id INTEGER PRIMARY KEY CHECK(id=1), hash TEXT NOT NULL);
             CREATE TABLE grants(account TEXT,role TEXT,action TEXT,scope TEXT,PRIMARY KEY(account,role,action,scope));
             CREATE TABLE applied_changes(name TEXT PRIMARY KEY);
             INSERT INTO applied_changes VALUES('live-v1'),('controls-v1');",
        )
        .await
        .unwrap();
        let hash = argon2::Argon2::default()
            .hash_password(
                b"Legacy-admin-secret-1",
                &argon2::password_hash::SaltString::generate(
                    &mut argon2::password_hash::rand_core::OsRng,
                ),
            )
            .unwrap()
            .to_string();
        wvp_storage::db::query("INSERT INTO admins VALUES(1,?)")
            .bind(hash)
            .execute(&old)
            .await
            .unwrap();
        old.close().await;
    }
    let a = init(&url).await.unwrap();
    let r = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Legacy-admin-secret-1","setup":false})),
    )
    .await;
    assert_eq!(r.status(), 204);
    let c = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    assert_eq!(call(&a, "roles", c, None).await.status(), 200);
    assert_eq!(call(&a, "users", c, None).await.status(), 200);
}

#[tokio::test]
async fn t01_audit_overview_sip_trace_and_revocable_share_kicks_zlm() {
    // 1. SIP trace sanitization must never leak credentials, responses, nonces, or XML passwords.
    let raw = "REGISTER sip:34020000002000000001@3402000000 SIP/2.0\r\nAuthorization: Digest username=\"34020000001320000001\", realm=\"3402000000\", nonce=\"secret-nonce-999\", uri=\"sip:x\", response=\"deadbeef12345678\"\r\nWWW-Authenticate: Digest realm=\"3402000000\", nonce=\"chal-777\", algorithm=MD5\r\n\r\n<Config><Password>top-secret-pw</Password></Config>";
    let clean = sip::sanitize_sip(raw);
    assert!(!clean.contains("deadbeef12345678"), "{clean}");
    assert!(!clean.contains("secret-nonce-999"), "{clean}");
    assert!(!clean.contains("chal-777"), "{clean}");
    assert!(!clean.contains("top-secret-pw"), "{clean}");
    assert!(clean.contains("REGISTER sip:34020000002000000001@3402000000"));
    assert!(clean.contains("[REDACTED]"));

    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/t01.db?mode=rwc", dir.path().display());
    let mut a = init(&url).await.unwrap();
    let hook_key = "s".repeat(32);
    a.hook = Some((hook_key.clone(), "node-1".into()));

    let r = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Admin-strong-pass-123","setup":true})),
    )
    .await;
    assert_eq!(r.status(), 204);
    let admin_cookie = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let admin_tok = admin_cookie.strip_prefix("wvp=").unwrap().to_owned();

    assert_eq!(
        call(
            &a,
            "devices",
            &admin_cookie,
            Some(json!({"id":"34020000001320000001","name":"南门NVR"}))
        )
        .await
        .status(),
        201
    );
    wvp_storage::db::query(
        "INSERT INTO channels(channel_id,device_id,code,name,parent,status,revision) VALUES('ch-1','34020000001320000001','34020000001320000011','南门入口','root','ON',1)",
    )
    .execute(&a.db)
    .await
    .unwrap();

    // Seed a sanitized SIP trace entry and query via device SIP logs API.
    a.presence.write().await.record_trace(
        "34020000001320000001",
        "IN",
        "UDP",
        "127.0.0.1:5061",
        raw,
    );
    let trace_res = call(
        &a,
        "devices/34020000001320000001/sip-logs",
        &admin_cookie,
        None,
    )
    .await;
    assert_eq!(trace_res.status(), 200);
    let trace_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(trace_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    let first_raw = trace_json["entries"][0]["raw"].as_str().unwrap();
    assert!(!first_raw.contains("deadbeef12345678"));
    assert!(!first_raw.contains("top-secret-pw"));

    // Create a revocable login-free share link.
    let share_res = call(
        &a,
        "shares",
        &admin_cookie,
        Some(json!({"channel_id":"ch-1","profile":"main","label":"临时巡检","ttl_secs":3600})),
    )
    .await;
    assert_eq!(share_res.status(), 201);
    let share_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(share_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    let share_id = share_body["id"].as_str().unwrap().to_owned();
    let share_token = share_body["token"].as_str().unwrap().to_owned();

    // GET /api/v1/shares lists the share WITHOUT exposing the secret token.
    let list_res = call(&a, "shares", &admin_cookie, None).await;
    assert_eq!(list_res.status(), 200);
    let list_text = String::from_utf8(
        axum::body::to_bytes(list_res.into_body(), 8192)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(list_text.contains(&share_id));
    assert!(!list_text.contains(&share_token));

    // Seed active stream with admin watching + guest watching via share link.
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
    let (admin_lease, stream) = a
        .live
        .seed_ready_for_test("ch-1", &admin_tok, "admin", media.clone())
        .await;

    // Guest starts playback WITHOUT any login cookie using public share endpoint.
    let guest_start = call(
        &a,
        "public/share/start",
        "",
        Some(json!({"token": share_token})),
    )
    .await;
    assert_eq!(guest_start.status(), 200);
    let guest_start_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(guest_start.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    let guest_lease = guest_start_json["lease"].as_str().unwrap().to_owned();

    // Guest renews without cookie and receives a single-use play_token for ZLM on_play.
    let guest_renew = call(
        &a,
        "public/share/renew",
        "",
        Some(json!({"token": share_token, "lease": guest_lease})),
    )
    .await;
    assert_eq!(guest_renew.status(), 200);
    let guest_renew_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(guest_renew.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    let guest_url = guest_renew_json["url"].as_str().unwrap();
    let play_tok = guest_url.split_once("?token=").unwrap().1;
    assert!(
        a.live
            .authorize_play(&stream, play_tok, "zlm-guest-1")
            .await
    );

    // Overview endpoint summarizes devices, channels, active streams, and shares.
    let ov_res = call(&a, "overview", &admin_cookie, None).await;
    assert_eq!(ov_res.status(), 200);
    let ov_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(ov_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ov_json["devices"]["total"], 1);
    assert_eq!(ov_json["channels"]["total"], 1);
    assert_eq!(ov_json["live"]["sources"], 1);
    assert_eq!(ov_json["live"]["viewers"], 2);
    assert_eq!(ov_json["shares"]["active"], 1);

    // Revoking the share immediately kicks ONLY zlm-guest-1, rejects reuse, and leaves admin playing.
    let rev = call(
        &a,
        &format!("shares/{share_id}/revoke"),
        &admin_cookie,
        Some(json!({})),
    )
    .await;
    assert_eq!(rev.status(), 204);
    let kicked = tokio::time::timeout(std::time::Duration::from_secs(2), kick_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(kicked.contains("id=zlm-guest-1"), "{kicked}");
    assert!(kick_rx.try_recv().is_err());
    assert!(a.live.owns("ch-1", &admin_lease, &admin_tok).await);

    // Revoked share link cannot be reused for start or renew.
    assert_eq!(
        call(
            &a,
            "public/share/start",
            "",
            Some(json!({"token": share_token})),
        )
        .await
        .status(),
        401
    );
    assert_eq!(
        call(
            &a,
            "public/share/renew",
            "",
            Some(json!({"token": share_token, "lease": guest_lease})),
        )
        .await
        .status(),
        401
    );

    // Audit log recorded login, device.add, share.create, and share.revoke.
    let audit_res = call(&a, "audit-logs", &admin_cookie, None).await;
    assert_eq!(audit_res.status(), 200);
    let audit_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(audit_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    let actions: Vec<&str> = audit_json
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["action"].as_str().unwrap())
        .collect();
    assert!(actions.contains(&"auth.login"), "{actions:?}");
    assert!(actions.contains(&"device.add"), "{actions:?}");
    assert!(actions.contains(&"share.create"), "{actions:?}");
    assert!(actions.contains(&"share.revoke"), "{actions:?}");

    // Non-admin viewer without user:manage or scope to dev-1 must get 403 on audit logs and sip-logs.
    let role_res = call(
        &a,
        "roles",
        &admin_cookie,
        Some(json!({"name":"guest_role","description":"受限查看","actions":["device:list"],"scopes":[]})),
    )
    .await;
    assert_eq!(role_res.status(), 200);
    let user_res = call(
        &a,
        "users",
        &admin_cookie,
        Some(json!({"username":"viewer1","password":"Viewer-strong-pass-123","roles":["guest_role"]})),
    )
    .await;
    assert_eq!(user_res.status(), 201);
    let login_res = call(
        &a,
        "login",
        "",
        Some(json!({"username":"viewer1","password":"Viewer-strong-pass-123"})),
    )
    .await;
    assert_eq!(login_res.status(), 204);
    let viewer_cookie = login_res.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    assert_eq!(
        call(&a, "audit-logs", &viewer_cookie, None).await.status(),
        403
    );
    assert_eq!(
        call(
            &a,
            "devices/34020000001320000001/sip-logs",
            &viewer_cookie,
            None
        )
        .await
        .status(),
        403
    );

    zlm_server.abort();
}

#[tokio::test]
async fn t02_manual_channel_tree_modes_and_info_routes() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/t02.db?mode=rwc", dir.path().display());
    let a = init(&url).await.unwrap();

    let r = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Admin-strong-pass-123","setup":true})),
    )
    .await;
    assert_eq!(r.status(), 204);
    let admin = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    assert_eq!(
        call(
            &a,
            "devices",
            &admin,
            Some(json!({"id":"34020000001320000001","name":"园区NVR"}))
        )
        .await
        .status(),
        201
    );

    // Manual channel addition (with CivilCode & BusinessGroupID & ParentID).
    let ch_res = call(
        &a,
        "channels",
        &admin,
        Some(json!({
            "device_id": "34020000001320000001",
            "code": "34020000001320000091",
            "name": "大厅手工通道",
            "parent": "34020000002150000001",
            "civil_code": "340202",
            "business_group": "BG-LOBBY",
            "status": "ON"
        })),
    )
    .await;
    assert_eq!(ch_res.status(), 201);
    let ch_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(ch_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    let ch_id = ch_body["id"].as_str().unwrap().to_owned();

    // Duplicate (device_id, code) returns 409.
    assert_eq!(
        call(
            &a,
            "channels",
            &admin,
            Some(json!({
                "device_id": "34020000001320000001",
                "code": "34020000001320000091",
                "name": "重复通道"
            })),
        )
        .await
        .status(),
        409
    );

    // Query multi-level tree in device / civil / group modes.
    for mode in ["device", "civil", "group"] {
        let res = call(&a, &format!("channels/tree?mode={mode}"), &admin, None).await;
        assert_eq!(res.status(), 200);
        let text = String::from_utf8(
            axum::body::to_bytes(res.into_body(), 16384)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(text.contains(&ch_id), "mode={mode} missing channel: {text}");
        if mode == "civil" {
            assert!(text.contains("340202"), "{text}");
            assert!(text.contains("3402"), "{text}");
        }
        if mode == "group" {
            assert!(text.contains("BG-LOBBY"), "{text}");
            assert!(text.contains("34020000002150000001"), "{text}");
        }
    }

    // Offline device info & subscribe return 409.
    assert_eq!(
        call(
            &a,
            "devices/34020000001320000001/info",
            &admin,
            Some(json!({})),
        )
        .await
        .status(),
        409
    );
    assert_eq!(
        call(
            &a,
            "devices/34020000001320000001/subscribe",
            &admin,
            Some(json!({})),
        )
        .await
        .status(),
        409
    );

    // Legacy DB missing T02 columns upgrades idempotently in init().
    let devices_res = call(&a, "devices", &admin, None).await;
    assert_eq!(devices_res.status(), 200);
    let devices_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(devices_res.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(devices_json[0].get("manufacturer").is_some());
    assert!(devices_json[0].get("firmware").is_some());
}

#[tokio::test]
async fn t03_device_transport_config_hls_hook_revoke_and_h265_fallback() {
    use crate::transcode::{Codec, FallbackAction, PlaybackCapabilities, decide_h265_fallback};

    // 1. Verify H.265 fallback strategy order: H.264 substream -> FFmpeg transcode -> WASM -> Unsupported.
    assert_eq!(
        decide_h265_fallback(
            Codec::H265,
            &PlaybackCapabilities {
                hevc_supported: true,
                has_h264_substream: true,
                transcode_available: true,
                allow_wasm_fallback: true,
            }
        ),
        FallbackAction::Direct
    );
    assert_eq!(
        decide_h265_fallback(
            Codec::H265,
            &PlaybackCapabilities {
                hevc_supported: false,
                has_h264_substream: true,
                transcode_available: true,
                allow_wasm_fallback: true,
            }
        ),
        FallbackAction::SwitchToH264Substream
    );
    assert_eq!(
        decide_h265_fallback(
            Codec::H265,
            &PlaybackCapabilities {
                hevc_supported: false,
                has_h264_substream: false,
                transcode_available: true,
                allow_wasm_fallback: true,
            }
        ),
        FallbackAction::TranscodeToH264
    );
    assert_eq!(
        decide_h265_fallback(
            Codec::H265,
            &PlaybackCapabilities {
                hevc_supported: false,
                has_h264_substream: false,
                transcode_available: false,
                allow_wasm_fallback: true,
            }
        ),
        FallbackAction::ClientSoftDecode
    );
    assert_eq!(
        decide_h265_fallback(
            Codec::H265,
            &PlaybackCapabilities {
                hevc_supported: false,
                has_h264_substream: false,
                transcode_available: false,
                allow_wasm_fallback: false,
            }
        ),
        FallbackAction::Unsupported
    );

    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/t03.db?mode=rwc", dir.path().display());
    let mut a = init(&url).await.unwrap();
    let hook_key = "h".repeat(32);
    a.hook = Some((hook_key.clone(), "node-t03".into()));

    let r = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Admin-strong-pass-123","setup":true})),
    )
    .await;
    assert_eq!(r.status(), 204);
    let admin = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let admin_tok = admin.strip_prefix("wvp=").unwrap().to_owned();

    assert_eq!(
        call(
            &a,
            "devices",
            &admin,
            Some(json!({"id":"34020000001320000001","name":"北门NVR"}))
        )
        .await
        .status(),
        201
    );

    // Update per-device transport config (tcp_active + relaxed SSRC).
    let cfg_res = call(
        &a,
        "devices/34020000001320000001/config",
        &admin,
        Some(json!({"name":"北门NVR-TCP","rtp_mode":"tcp_active","strict_ssrc":false})),
    )
    .await;
    assert_eq!(cfg_res.status(), 200);
    // Reject invalid rtp_mode.
    assert_eq!(
        call(
            &a,
            "devices/34020000001320000001/config",
            &admin,
            Some(json!({"rtp_mode":"quic"})),
        )
        .await
        .status(),
        400
    );
    let devs_res = call(&a, "devices", &admin, None).await;
    let devs: Value = serde_json::from_slice(
        &axum::body::to_bytes(devs_res.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(devs[0]["name"], "北门NVR-TCP");
    assert_eq!(devs[0]["rtp_mode"], "tcp_active");
    assert_eq!(devs[0]["strict_ssrc"], false);

    // Transcode policy endpoint reports fallback chain and worker availability.
    let tc_res = call(&a, "media/transcode-policy", &admin, None).await;
    assert_eq!(tc_res.status(), 200);
    let tc_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(tc_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    let expected_worker = if a.transcoder.available() {
        "ffmpeg"
    } else {
        "noop"
    };
    assert_eq!(tc_json["worker"], expected_worker);
    assert_eq!(tc_json["available"], a.transcoder.available());

    // End-to-end ZLM on_play hook test for HLS schema + IP binding + revoke rejection.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let media = zlm::Media::local(listener.local_addr().unwrap());
    let (lease, stream) = a
        .live
        .seed_ready_for_test("ch-t03", &admin_tok, "admin", media)
        .await;
    let renewed = a
        .live
        .renew_for_owner("ch-t03", &lease, &admin_tok)
        .await
        .unwrap();
    let hls_tok = renewed["hls_url"]
        .as_str()
        .unwrap()
        .split_once("?token=")
        .unwrap()
        .1
        .to_owned();

    let send_hls_hook = |ip: &str, sid: &str| {
        let app = a.clone();
        let key = hook_key.clone();
        let st = stream.clone();
        let tok = hls_tok.clone();
        let ip = ip.to_owned();
        let sid = sid.to_owned();
        async move {
            let req = Request::builder()
                .method("POST")
                .uri("/hooks/zlm/on_play")
                .header("content-type", "application/json")
                .header("x-wvp-hook", key)
                .body(Body::from(
                    json!({
                        "mediaServerId": "node-t03",
                        "app": "rtp",
                        "vhost": "__defaultVhost__",
                        "stream": st,
                        "schema": "hls",
                        "ip": ip,
                        "id": sid,
                        "params": format!("token={tok}")
                    })
                    .to_string(),
                ))
                .unwrap();
            let res = router(app).oneshot(req).await.unwrap();
            let bytes = axum::body::to_bytes(res.into_body(), 4096).await.unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        }
    };

    assert_eq!(send_hls_hook("192.168.1.10", "h1").await["code"], 0);
    assert_eq!(send_hls_hook("192.168.1.10", "h2").await["code"], 0);
    assert_eq!(send_hls_hook("192.168.1.99", "h3").await["code"], 401);

    // Stop/revoke lease and verify HLS hook immediately rejects further requests.
    a.live.stop_for_owner("ch-t03", &lease, &admin_tok).await;
    assert_eq!(send_hls_hook("192.168.1.10", "h4").await["code"], 401);
}

#[tokio::test]
async fn t04_preset_query_cruise_home_aux_roundtrip_and_rbac_403() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/t04.db?mode=rwc", dir.path().display());
    let mut a = init(&url).await.unwrap();

    // Bring up a loopback SIP camera and bind its shared presence to App.
    let (sip_state, ipc, sip_task) = sip::tests::camera_on_db(a.db.clone()).await;
    a.presence = sip_state;

    let r = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Admin-strong-pass-123","setup":true})),
    )
    .await;
    assert_eq!(r.status(), 204);
    let admin = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let ch_id: String = wvp_storage::db::query_scalar(
        "SELECT channel_id FROM channels WHERE device_id='34020000001320000001' LIMIT 1",
    )
    .fetch_one(&a.db)
    .await
    .unwrap();

    // 1. Trigger PresetQuery -> receive SIP Query -> reply PresetQuery Response -> verify GET presets.
    let q_res = call(
        &a,
        &format!("channels/{ch_id}/presets/query"),
        &admin,
        Some(json!({})),
    )
    .await;
    assert_eq!(q_res.status(), 202);
    let mut buf = [0u8; 4096];
    let n = tokio::time::timeout(std::time::Duration::from_secs(2), ipc.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    let q_pkt = std::str::from_utf8(&buf[..n]).unwrap();
    assert!(q_pkt.contains("<CmdType>PresetQuery</CmdType>"), "{q_pkt}");
    assert!(
        q_pkt.contains("<DeviceID>34020000001320000010</DeviceID>"),
        "{q_pkt}"
    );

    let preset_resp_body = "<Response><CmdType>PresetQuery</CmdType><SN>55</SN><DeviceID>34020000001320000010</DeviceID><PresetList Num=\"2\"><Item><PresetID>1</PresetID><PresetName>东门</PresetName></Item><Item><PresetID>2</PresetID><PresetName>岗亭</PresetName></Item></PresetList></Response>";
    let preset_pkt = format!(
        "MESSAGE sip:34020000002000000001@3402000000 SIP/2.0\r\nVia: SIP/2.0/UDP 127.0.0.1:5061;branch=z9hG4bK55;rport\r\nFrom: <sip:34020000001320000001@3402000000>;tag=123\r\nTo: <sip:34020000002000000001@3402000000>\r\nCall-ID: test-preset@localhost\r\nCSeq: 55 MESSAGE\r\nContent-Type: Application/MANSCDP+xml\r\nContent-Length: {}\r\n\r\n{}",
        preset_resp_body.len(),
        preset_resp_body
    );
    ipc.send(preset_pkt.as_bytes()).await.unwrap();
    let n2 = tokio::time::timeout(std::time::Duration::from_secs(2), ipc.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert!(
        std::str::from_utf8(&buf[..n2])
            .unwrap()
            .starts_with("SIP/2.0 200")
    );

    let list_res = call(&a, &format!("channels/{ch_id}/presets"), &admin, None).await;
    assert_eq!(list_res.status(), 200);
    let presets: Value = serde_json::from_slice(
        &axum::body::to_bytes(list_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(presets.as_array().unwrap().len(), 2);
    assert_eq!(presets[0]["name"], "东门");

    // 2. Preset set / call / rename / delete.
    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/presets"),
            &admin,
            Some(json!({"action":"set","preset_id":3,"name":"地库入口"})),
        )
        .await
        .status(),
        202
    );
    let n = tokio::time::timeout(std::time::Duration::from_secs(2), ipc.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert!(
        std::str::from_utf8(&buf[..n])
            .unwrap()
            .contains("<PTZCmd>A50F018100030039</PTZCmd>")
    );

    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/presets"),
            &admin,
            Some(json!({"action":"rename","preset_id":3,"name":"地库主入口"})),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/presets"),
            &admin,
            Some(json!({"action":"call","preset_id":3})),
        )
        .await
        .status(),
        202
    );
    let n = tokio::time::timeout(std::time::Duration::from_secs(2), ipc.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert!(
        std::str::from_utf8(&buf[..n])
            .unwrap()
            .contains("<PTZCmd>A50F01820003003A</PTZCmd>")
    );

    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/presets"),
            &admin,
            Some(json!({"action":"delete","preset_id":3})),
        )
        .await
        .status(),
        202
    );
    let n = tokio::time::timeout(std::time::Duration::from_secs(2), ipc.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert!(
        std::str::from_utf8(&buf[..n])
            .unwrap()
            .contains("<PTZCmd>A50F01830003003B</PTZCmd>")
    );

    // 3. Cruise + HomePosition + Auxiliary (wiper_on).
    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/ptz/cruise"),
            &admin,
            Some(json!({"action":"start","group_id":1})),
        )
        .await
        .status(),
        202
    );
    let n = tokio::time::timeout(std::time::Duration::from_secs(2), ipc.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert!(
        std::str::from_utf8(&buf[..n])
            .unwrap()
            .contains("<PTZCmd>A50F01880100003E</PTZCmd>")
    );

    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/ptz/home"),
            &admin,
            Some(json!({"enabled":true,"reset_time":30,"preset_id":1})),
        )
        .await
        .status(),
        202
    );
    let n = tokio::time::timeout(std::time::Duration::from_secs(2), ipc.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    let home_pkt = std::str::from_utf8(&buf[..n]).unwrap();
    assert!(
        home_pkt.contains("<HomePosition>")
            && home_pkt.contains("<Enabled>1</Enabled>")
            && home_pkt.contains("<ResetTime>30</ResetTime>")
            && home_pkt.contains("<PresetIndex>1</PresetIndex>"),
        "{home_pkt}"
    );

    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/ptz/aux"),
            &admin,
            Some(json!({"action":"wiper_on","aux_id":1})),
        )
        .await
        .status(),
        202
    );
    let n = tokio::time::timeout(std::time::Duration::from_secs(2), ipc.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert!(
        std::str::from_utf8(&buf[..n])
            .unwrap()
            .contains("<PTZCmd>A50F018C01000042</PTZCmd>")
    );

    // 4. Cross-role / missing ptz:control must return 403.
    assert_eq!(
        call(
            &a,
            "roles",
            &admin,
            Some(json!({"name":"watch_only","description":"只看","actions":["device:list","live:play"],"scopes":["*"]})),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        call(
            &a,
            "users",
            &admin,
            Some(json!({"username":"watcher","password":"Watch-strong-pass-123","roles":["watch_only"]})),
        )
        .await
        .status(),
        201
    );
    let w_login = call(
        &a,
        "login",
        "",
        Some(json!({"username":"watcher","password":"Watch-strong-pass-123"})),
    )
    .await;
    let watcher = w_login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    assert_eq!(
        call(&a, &format!("channels/{ch_id}/presets"), &watcher, None)
            .await
            .status(),
        403
    );
    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/ptz/cruise"),
            &watcher,
            Some(json!({"action":"start","group_id":1})),
        )
        .await
        .status(),
        403
    );
    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/ptz/home"),
            &watcher,
            Some(json!({"enabled":true,"reset_time":10,"preset_id":1})),
        )
        .await
        .status(),
        403
    );
    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/ptz/aux"),
            &watcher,
            Some(json!({"action":"wiper_on"})),
        )
        .await
        .status(),
        403
    );

    // 5. Verify audit logs recorded PTZ preset/cruise/home/aux actions.
    let audit_res = call(&a, "audit-logs", &admin, None).await;
    let audit_text = String::from_utf8(
        axum::body::to_bytes(audit_res.into_body(), 16384)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(audit_text.contains("ptz.preset.set"), "{audit_text}");
    assert!(audit_text.contains("ptz.cruise.start"), "{audit_text}");
    assert!(audit_text.contains("ptz.home"), "{audit_text}");
    assert!(audit_text.contains("ptz.aux"), "{audit_text}");

    sip_task.abort();
}

#[tokio::test]
async fn t05_broadcast_talk_exclusive_lock_push_token_and_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/t05.db?mode=rwc", dir.path().display());
    let mut a = init(&url).await.unwrap();
    let hook_key = "t".repeat(32);
    a.hook = Some((hook_key.clone(), "node-t05".into()));

    // Start mock ZLM supporting openRtpServer, webrtc(type=push), startSendRtpTalk, stopSendRtp, kick_session, closeRtpServer.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let zlm_addr = listener.local_addr().unwrap();
    let (zlm_tx, mut zlm_rx) = tokio::sync::mpsc::channel(32);
    let mock_zlm = Router::new()
        .route(
            "/index/api/webrtc",
            post({
                let zlm_tx = zlm_tx.clone();
                move |uri: axum::http::Uri, body: String| {
                    let zlm_tx = zlm_tx.clone();
                    async move {
                        zlm_tx
                            .send(("webrtc".into(), uri.query().unwrap_or_default().to_owned(), body))
                            .await
                            .unwrap();
                        Json(json!({"code":0,"type":"answer","id":"rtc-talk-1","sdp":"v=0\r\nm=audio 9"}))
                    }
                }
            }),
        )
        .route(
            "/index/api/{method}",
            post({
                let zlm_tx = zlm_tx.clone();
                move |axum::extract::Path(method): axum::extract::Path<String>, body: String| {
                    let zlm_tx = zlm_tx.clone();
                    async move {
                        zlm_tx.send((method.clone(), String::new(), body)).await.unwrap();
                        Json(match method.as_str() {
                            "openRtpServer" => json!({"code":0,"port":31002}),
                            _ => json!({"code":0}),
                        })
                    }
                }
            }),
        );
    let zlm_srv = tokio::spawn(async move { axum::serve(listener, mock_zlm).await.unwrap() });
    a.talk
        .set_media_override_for_test(zlm::Media::local(zlm_addr))
        .await;

    let (sip_state, ipc, sip_task) = sip::tests::camera_on_db(a.db.clone()).await;
    a.presence = sip_state;

    let r = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Admin-strong-pass-123","setup":true})),
    )
    .await;
    assert_eq!(r.status(), 204);
    let admin = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    // Create a second operator with ptz:control + live:play to test 409 lock conflict.
    assert_eq!(
        call(
            &a,
            "roles",
            &admin,
            Some(json!({"name":"talker","description":"对讲员","actions":["device:list","live:play","ptz:control"],"scopes":["*"]})),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        call(
            &a,
            "users",
            &admin,
            Some(json!({"username":"bob","password":"Bob-strong-pass-1234","roles":["talker"]})),
        )
        .await
        .status(),
        201
    );
    let bob_login = call(
        &a,
        "login",
        "",
        Some(json!({"username":"bob","password":"Bob-strong-pass-1234"})),
    )
    .await;
    let bob = bob_login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let ch_id: String = wvp_storage::db::query_scalar(
        "SELECT channel_id FROM channels WHERE device_id='34020000001320000001' LIMIT 1",
    )
    .fetch_one(&a.db)
    .await
    .unwrap();

    // 1. Admin starts GB28181 Broadcast talk.
    let start_res = call(
        &a,
        &format!("channels/{ch_id}/talk/start"),
        &admin,
        Some(json!({"mode":"broadcast"})),
    )
    .await;
    assert_eq!(start_res.status(), 200);
    let started: Value = serde_json::from_slice(
        &axum::body::to_bytes(start_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    let talk_lease = started["lease"].as_str().unwrap().to_owned();
    let talk_stream = started["stream"].as_str().unwrap().to_owned();
    let talk_token = started["talk_token"].as_str().unwrap().to_owned();
    assert!(talk_stream.starts_with("wvp_talk_"), "{talk_stream}");

    // 2. Second user attempting to talk on the same channel gets 409 with holder="admin".
    let conflict = call(
        &a,
        &format!("channels/{ch_id}/talk/start"),
        &bob,
        Some(json!({"mode":"broadcast"})),
    )
    .await;
    assert_eq!(conflict.status(), 409);
    let conflict_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(conflict.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(conflict_body["holder"], "admin");

    // 3. Platform must send SIP MESSAGE Broadcast notify to device.
    let mut buf = [0u8; 4096];
    let n = tokio::time::timeout(std::time::Duration::from_secs(2), ipc.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    let bcast_msg = std::str::from_utf8(&buf[..n]).unwrap();
    assert!(
        bcast_msg.contains("<CmdType>Broadcast</CmdType>"),
        "{bcast_msg}"
    );
    assert!(
        bcast_msg.contains("<TargetID>34020000001320000010</TargetID>"),
        "{bcast_msg}"
    );

    // 4. Device sends reverse INVITE with audio SDP -> platform answers 200 OK and calls ZLM startSendRtpTalk.
    let dev_sdp = "v=0\r\no=34020000001320000001 0 0 IN IP4 127.0.0.1\r\ns=Broadcast\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio 43000 RTP/AVP 8\r\na=recvonly\r\na=rtpmap:8 PCMA/8000\r\n";
    let dev_invite = format!(
        "INVITE sip:34020000002000000001@3402000000 SIP/2.0\r\nVia: SIP/2.0/UDP 127.0.0.1:5061;branch=z9hG4bKbcast1;rport\r\nFrom: <sip:34020000001320000001@3402000000>;tag=devb1\r\nTo: <sip:34020000002000000001@3402000000>\r\nCall-ID: bcast-call-1@localhost\r\nCSeq: 1 INVITE\r\nSubject: 34020000001320000010:0,34020000002000000001:0\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{dev_sdp}",
        dev_sdp.len()
    );
    ipc.send(dev_invite.as_bytes()).await.unwrap();
    let n2 = tokio::time::timeout(std::time::Duration::from_secs(2), ipc.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    let ok_reply = std::str::from_utf8(&buf[..n2]).unwrap();
    assert!(ok_reply.starts_with("SIP/2.0 200 OK"), "{ok_reply}");
    assert!(ok_reply.contains("m=audio 31002 RTP/AVP 8"), "{ok_reply}");

    // Wait for ZLM startSendRtpTalk call.
    let mut saw_start_talk = false;
    for _ in 0..4 {
        let (method, _, body) =
            tokio::time::timeout(std::time::Duration::from_secs(2), zlm_rx.recv())
                .await
                .unwrap()
                .unwrap();
        if method == "startSendRtpTalk" {
            assert!(body.contains(&format!("stream={talk_stream}")), "{body}");
            assert!(body.contains("dst_port=43000"), "{body}");
            saw_start_talk = true;
            break;
        }
    }
    assert!(saw_start_talk, "expected ZLM startSendRtpTalk");

    // 5. on_publish hook verifies single-use talk_token and rejects replay.
    let send_publish = |tok: &str| {
        let app = a.clone();
        let key = hook_key.clone();
        let st = talk_stream.clone();
        let tok = tok.to_owned();
        async move {
            let req = Request::builder()
                .method("POST")
                .uri("/hooks/zlm/on_publish")
                .header("content-type", "application/json")
                .header("x-wvp-hook", key)
                .body(Body::from(
                    json!({
                        "mediaServerId": "node-t05",
                        "app": "rtp",
                        "vhost": "__defaultVhost__",
                        "stream": st,
                        "params": format!("token={tok}")
                    })
                    .to_string(),
                ))
                .unwrap();
            let res = router(app).oneshot(req).await.unwrap();
            let bytes = axum::body::to_bytes(res.into_body(), 4096).await.unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        }
    };
    assert_eq!(send_publish("bad-token").await["code"], 401);
    assert_eq!(send_publish(&talk_token).await["code"], 0);
    assert_eq!(send_publish(&talk_token).await["code"], 401);

    // 6. Browser WebRTC push negotiation uses type=push and binds session id.
    let rtc_res = call(
        &a,
        &format!("channels/{ch_id}/talk/webrtc"),
        &admin,
        Some(json!({"lease":talk_lease,"sdp":"v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n"})),
    )
    .await;
    assert_eq!(rtc_res.status(), 200);

    // 7. Admin logout releases the talk lock immediately and triggers ZLM cleanup so Bob can start.
    assert_eq!(
        call(&a, "logout", &admin, Some(json!({}))).await.status(),
        200
    );
    let status_after = call(&a, &format!("channels/{ch_id}/talk"), &bob, None).await;
    assert_eq!(status_after.status(), 200);
    let st_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(status_after.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(st_json["active"], false);

    // Drain ZLM calls to confirm stopSendRtp & kick_session happened on cleanup.
    let mut saw_stop = false;
    let mut saw_kick = false;
    while let Ok((m, _, _)) = zlm_rx.try_recv() {
        if m == "stopSendRtp" {
            saw_stop = true;
        }
        if m == "kick_session" {
            saw_kick = true;
        }
    }
    assert!(saw_stop, "expected stopSendRtp on cleanup");
    assert!(saw_kick, "expected kick_session on cleanup");

    // 8. Bob can now acquire talk lock in sendrecv mode and explicitly stop.
    let bob_start = call(
        &a,
        &format!("channels/{ch_id}/talk/start"),
        &bob,
        Some(json!({"mode":"sendrecv"})),
    )
    .await;
    assert_eq!(bob_start.status(), 200);
    let bob_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(bob_start.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    let bob_lease = bob_body["lease"].as_str().unwrap().to_owned();
    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/talk/stop"),
            &bob,
            Some(json!({"lease":bob_lease})),
        )
        .await
        .status(),
        204
    );

    sip_task.abort();
    zlm_srv.abort();
}

#[tokio::test]
async fn t06_playback_sip_info_control_download_and_teardown() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/t06.db?mode=rwc", dir.path().display());
    let mut a = init(&url).await.unwrap();

    // Mock ZLM for openRtpServer / isMediaOnline / closeRtpServer.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let zlm_addr = listener.local_addr().unwrap();
    let (zlm_tx, mut zlm_rx) = tokio::sync::mpsc::channel(32);
    let mock_zlm = Router::new().route(
        "/index/api/{method}",
        post(
            move |axum::extract::Path(method): axum::extract::Path<String>, body: String| {
                let zlm_tx = zlm_tx.clone();
                async move {
                    zlm_tx.send((method.clone(), body)).await.unwrap();
                    Json(match method.as_str() {
                        "openRtpServer" => json!({"code":0,"port":32010}),
                        "isMediaOnline" => json!({"code":0,"online":true}),
                        "closeRtpServer" => json!({"code":0,"hit":1}),
                        _ => json!({"code":0}),
                    })
                }
            },
        ),
    );
    let zlm_srv = tokio::spawn(async move { axum::serve(listener, mock_zlm).await.unwrap() });
    a.record
        .set_media_override_for_test(zlm::Media::local(zlm_addr))
        .await;

    let (sip_state, ipc, sip_task) = sip::tests::camera_on_db(a.db.clone()).await;
    a.presence = sip_state;

    let r = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Admin-strong-pass-123","setup":true})),
    )
    .await;
    assert_eq!(r.status(), 204);
    let admin = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let ch_id: String = wvp_storage::db::query_scalar(
        "SELECT channel_id FROM channels WHERE device_id='34020000001320000001' LIMIT 1",
    )
    .fetch_one(&a.db)
    .await
    .unwrap();

    // Helper: reply 200 OK to an incoming SIP request.
    let ok_for = |req: &str| {
        let mut out = String::from("SIP/2.0 200 OK\r\n");
        for name in ["Via:", "From:", "To:", "Call-ID:", "CSeq:"] {
            let line = req.lines().find(|s| s.starts_with(name)).unwrap();
            out.push_str(line);
            if name == "To:" && !line.contains(";tag=") {
                out.push_str(";tag=recdev");
            }
            out.push_str("\r\n");
        }
        out.push_str("Content-Length: 0\r\n\r\n");
        out
    };

    // 1. Start Playback session -> verify 1-prefixed SSRC, s=Playback, t=start end.
    let pb_res = call(
        &a,
        &format!("channels/{ch_id}/playback/start"),
        &admin,
        Some(json!({"start_time":"2026-12-25T08:00:00","end_time":"2026-12-25T09:00:00"})),
    )
    .await;
    assert_eq!(pb_res.status(), 200);
    let pb: Value = serde_json::from_slice(
        &axum::body::to_bytes(pb_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    let lease = pb["lease"].as_str().unwrap().to_owned();
    let ssrc = pb["ssrc"].as_str().unwrap().to_owned();
    let stream = pb["stream"].as_str().unwrap().to_owned();
    assert!(
        ssrc.starts_with('1'),
        "playback SSRC must start with 1: {ssrc}"
    );

    let mut buf = [0u8; 4096];
    let n = tokio::time::timeout(std::time::Duration::from_secs(2), ipc.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    let invite = std::str::from_utf8(&buf[..n]).unwrap().to_owned();
    assert!(invite.starts_with("INVITE "), "{invite}");
    assert!(invite.contains("s=Playback\r\n"), "{invite}");
    assert!(invite.contains(&format!("y={ssrc}\r\n")), "{invite}");
    assert!(invite.contains("t="), "{invite}");
    assert!(!invite.contains("t=0 0\r\n"), "{invite}");
    ipc.send(ok_for(&invite).as_bytes()).await.unwrap();
    // Receive ACK.
    let n = tokio::time::timeout(std::time::Duration::from_secs(2), ipc.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert!(std::str::from_utf8(&buf[..n]).unwrap().starts_with("ACK "));

    // Verify renew reports playback url once ZLM online.
    let mut ready = false;
    for _ in 0..10 {
        let rr = call(
            &a,
            &format!("channels/{ch_id}/playback/renew"),
            &admin,
            Some(json!({"lease":lease})),
        )
        .await;
        let rj: Value =
            serde_json::from_slice(&axum::body::to_bytes(rr.into_body(), 4096).await.unwrap())
                .unwrap();
        if rj["state"] == "ready" && rj["url"].is_string() {
            ready = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    }
    assert!(ready, "playback should become ready");

    // 2. SIP INFO MANSRTSP: PAUSE, PLAY, Scale 2.0, Range Seek 120.
    for (payload, expected) in [
        (
            json!({"lease":lease,"action":"pause"}),
            "PAUSE MANSRTSP/1.0",
        ),
        (json!({"lease":lease,"action":"play"}), "Range: npt=now-"),
        (
            json!({"lease":lease,"action":"scale","scale":2.0}),
            "Scale: 2.0",
        ),
        (
            json!({"lease":lease,"action":"seek","offset_secs":120}),
            "Range: npt=120-",
        ),
    ] {
        let res = call(
            &a,
            &format!("channels/{ch_id}/playback/control"),
            &admin,
            Some(payload),
        )
        .await;
        assert_eq!(res.status(), 202);
        let n = tokio::time::timeout(std::time::Duration::from_secs(2), ipc.recv(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let info = std::str::from_utf8(&buf[..n]).unwrap();
        assert!(info.starts_with("INFO "), "{info}");
        assert!(info.contains("Application/MANSRTSP"), "{info}");
        assert!(info.contains(expected), "expected {expected} in {info}");
    }

    // Invalid scale must return 400.
    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/playback/control"),
            &admin,
            Some(json!({"lease":lease,"action":"scale","scale":16.0})),
        )
        .await
        .status(),
        400
    );

    // 3. Stop playback -> BYE + closeRtpServer.
    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/playback/stop"),
            &admin,
            Some(json!({"lease":lease})),
        )
        .await
        .status(),
        204
    );
    let n = tokio::time::timeout(std::time::Duration::from_secs(2), ipc.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    let bye = std::str::from_utf8(&buf[..n]).unwrap().to_owned();
    assert!(bye.starts_with("BYE "), "{bye}");
    ipc.send(ok_for(&bye).as_bytes()).await.unwrap();

    let mut closed_pb = false;
    for _ in 0..20 {
        if let Ok(Some((m, body))) =
            tokio::time::timeout(std::time::Duration::from_millis(200), zlm_rx.recv()).await
            && m == "closeRtpServer"
            && body.contains(&stream)
        {
            closed_pb = true;
            break;
        }
    }
    assert!(
        closed_pb,
        "expected closeRtpServer for playback stream {stream}"
    );

    // 4. Download task -> s=Download + a=downloadspeed:4 -> list -> cancel -> BYE + closeRtpServer.
    let dl_res = call(
        &a,
        &format!("channels/{ch_id}/downloads"),
        &admin,
        Some(json!({"start_time":"2026-12-25T10:00:00","end_time":"2026-12-25T10:10:00","speed":4,"file_size":4096})),
    )
    .await;
    assert_eq!(dl_res.status(), 201);
    let dl: Value = serde_json::from_slice(
        &axum::body::to_bytes(dl_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    let dl_id = dl["id"].as_str().unwrap().to_owned();
    let dl_ssrc = dl["ssrc"].as_str().unwrap().to_owned();
    let dl_stream = dl["stream"].as_str().unwrap().to_owned();
    assert!(dl_ssrc.starts_with('1'));

    let n = tokio::time::timeout(std::time::Duration::from_secs(2), ipc.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    let dl_inv = std::str::from_utf8(&buf[..n]).unwrap().to_owned();
    assert!(dl_inv.contains("s=Download\r\n"), "{dl_inv}");
    assert!(dl_inv.contains("a=downloadspeed:4\r\n"), "{dl_inv}");
    ipc.send(ok_for(&dl_inv).as_bytes()).await.unwrap();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), ipc.recv(&mut buf))
        .await
        .unwrap()
        .unwrap(); // ACK

    let list_res = call(&a, "downloads", &admin, None).await;
    assert_eq!(list_res.status(), 200);
    let list_text = String::from_utf8(
        axum::body::to_bytes(list_res.into_body(), 8192)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(list_text.contains(&dl_id), "{list_text}");

    assert_eq!(
        call(
            &a,
            &format!("downloads/{dl_id}/cancel"),
            &admin,
            Some(json!({}))
        )
        .await
        .status(),
        204
    );
    let n = tokio::time::timeout(std::time::Duration::from_secs(2), ipc.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    let dl_bye = std::str::from_utf8(&buf[..n]).unwrap().to_owned();
    assert!(dl_bye.starts_with("BYE "), "{dl_bye}");
    ipc.send(ok_for(&dl_bye).as_bytes()).await.unwrap();

    let mut closed_dl = false;
    for _ in 0..20 {
        if let Ok(Some((m, body))) =
            tokio::time::timeout(std::time::Duration::from_millis(200), zlm_rx.recv()).await
            && m == "closeRtpServer"
            && body.contains(&dl_stream)
        {
            closed_dl = true;
            break;
        }
    }
    assert!(
        closed_dl,
        "expected closeRtpServer for download stream {dl_stream}"
    );

    sip_task.abort();
    zlm_srv.abort();
}

#[tokio::test]
async fn t07_cloud_record_hook_plan_pin_range_auth_and_disk_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let rec_dir = dir.path().join("records");
    std::fs::create_dir_all(&rec_dir).unwrap();
    let url = format!("sqlite://{}/t07.db?mode=rwc", dir.path().display());
    let mut a = init(&url).await.unwrap();
    let hook_key = "r".repeat(32);
    a.hook = Some((hook_key.clone(), "node-t07".into()));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let zlm_addr = listener.local_addr().unwrap();
    let (zlm_tx, mut zlm_rx) = tokio::sync::mpsc::channel(16);
    let mock_zlm = Router::new().route(
        "/index/api/{method}",
        post(
            move |axum::extract::Path(method): axum::extract::Path<String>, body: String| {
                let zlm_tx = zlm_tx.clone();
                async move {
                    if method == "isRecording" {
                        return Json(json!({"code":0,"status":true}));
                    }
                    zlm_tx.send((method.clone(), body)).await.unwrap();
                    Json(json!({"code":0,"result":true}))
                }
            },
        ),
    );
    let zlm_srv = tokio::spawn(async move { axum::serve(listener, mock_zlm).await.unwrap() });
    let media = zlm::Media::local(zlm_addr);
    a.cloud_record
        .configure_for_test(rec_dir.clone(), 120)
        .await;

    let r = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Admin-strong-pass-123","setup":true})),
    )
    .await;
    assert_eq!(r.status(), 204);
    let admin = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let admin_tok = admin.strip_prefix("wvp=").unwrap().to_owned();

    assert_eq!(
        call(
            &a,
            "devices",
            &admin,
            Some(json!({"id":"34020000001320000001","name":"仓库NVR"}))
        )
        .await
        .status(),
        201
    );
    wvp_storage::db::query(
        "INSERT INTO channels(channel_id,device_id,code,name,parent,status,revision) VALUES('ch-a','34020000001320000001','34020000001320000011','一楼','root','ON',1),('ch-b','34020000001320000001','34020000001320000012','二楼','root','ON',1)",
    )
    .execute(&a.db)
    .await
    .unwrap();

    // Seed an active stream on ch-a and create a recording plan covering 00:00..23:59.
    let (_lease, stream) = a
        .live
        .seed_ready_for_test("ch-a", &admin_tok, "admin", media.clone())
        .await;
    assert_eq!(
        call(
            &a,
            "channels/ch-a/record-plan",
            &admin,
            Some(json!({
                "enabled": true,
                "profile": "main",
                "window_start": "00:00",
                "window_end": "23:59",
                "retention_days": 7,
                "max_bytes": 1000
            })),
        )
        .await
        .status(),
        200
    );

    // Reconcile plans: must start ZLM record AND pin source so removing all viewers won't close it!
    let rec_res = call(&a, "record-plans/reconcile", &admin, Some(json!({}))).await;
    assert_eq!(rec_res.status(), 200);
    let (m, form) = tokio::time::timeout(std::time::Duration::from_secs(2), zlm_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(m, "startRecord");
    assert!(form.contains(&stream), "{form}");

    // Even after admin logs out of viewing, pinned recording source must NOT go idle/closing.
    a.live.logout(&admin_tok).await;
    assert!(a.live.is_pinned_for_test("ch-a", live::Profile::Main).await);

    // Create two MP4 files on disk: one expired (old) + one recent (large, triggers watermark).
    let old_file = rec_dir.join("old.mp4");
    let new_file = rec_dir.join("new.mp4");
    std::fs::write(&old_file, vec![b'O'; 80]).unwrap();
    std::fs::write(
        &new_file,
        b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ",
    )
    .unwrap();

    let now_sec = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let send_mp4_hook = |fname: &str, fpath: &std::path::Path, fsize: usize, start: i64| {
        let app = a.clone();
        let key = hook_key.clone();
        let st = stream.clone();
        let fname = fname.to_owned();
        let fpath = fpath.to_string_lossy().into_owned();
        async move {
            let req = Request::builder()
                .method("POST")
                .uri("/hooks/zlm/on_record_mp4")
                .header("content-type", "application/json")
                .header("x-wvp-hook", key)
                .body(Body::from(
                    json!({
                        "mediaServerId": "node-t07",
                        "app": "rtp",
                        "vhost": "__defaultVhost__",
                        "stream": st,
                        "file_name": fname,
                        "file_path": fpath,
                        "file_size": fsize,
                        "start_time": start,
                        "time_len": 60
                    })
                    .to_string(),
                ))
                .unwrap();
            router(app).oneshot(req).await.unwrap()
        }
    };

    assert_eq!(
        send_mp4_hook("old.mp4", &old_file, 80, now_sec - 10 * 86_400)
            .await
            .status(),
        200
    );
    assert_eq!(
        send_mp4_hook("new.mp4", &new_file, 72, now_sec - 120)
            .await
            .status(),
        200
    );

    // List cloud records -> both indexed initially, storage reports high watermark alert (152 > 120).
    let st_res = call(&a, "cloud-records/storage", &admin, None).await;
    assert_eq!(st_res.status(), 200);
    let st_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(st_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(st_json["alert"], true);
    assert_eq!(st_json["total_bytes"], 152);

    // Trigger reconcile/cleanup: expired old.mp4 (10 days > 7 days retention) must be evicted from DB and disk.
    let clean_res = call(&a, "record-plans/reconcile", &admin, Some(json!({}))).await;
    assert_eq!(clean_res.status(), 200);
    let clean_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(clean_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(clean_json["deleted"].as_u64().unwrap() >= 1, "{clean_json}");
    assert!(!old_file.exists(), "expired file must be deleted from disk");
    assert!(new_file.exists(), "fresh file within watermark must remain");

    // Fetch remaining record ID and verify HTTP Range 206 partial content.
    let list_res = call(&a, "cloud-records?channel_id=ch-a", &admin, None).await;
    assert_eq!(list_res.status(), 200);
    let list: Value = serde_json::from_slice(
        &axum::body::to_bytes(list_res.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    let rec_id = list[0]["id"].as_str().unwrap().to_owned();

    let range_req = Request::builder()
        .method("GET")
        .uri(format!("/api/v1/cloud-records/{rec_id}/file"))
        .header("host", "127.0.0.1:18080")
        .header("cookie", &admin)
        .header("range", "bytes=0-9")
        .body(Body::empty())
        .unwrap();
    let range_res = router(a.clone()).oneshot(range_req).await.unwrap();
    assert_eq!(range_res.status(), 206);
    assert_eq!(
        range_res.headers()["content-range"].to_str().unwrap(),
        "bytes 0-9/72"
    );
    let slice = axum::body::to_bytes(range_res.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(&slice[..], b"0123456789");

    // Restricted user allowed ONLY on ch-b must get 403 when attempting to play ch-a's MP4!
    assert_eq!(
        call(
            &a,
            "roles",
            &admin,
            Some(json!({"name":"floor2","description":"二楼看护","actions":["device:list","live:play"],"scopes":["ch-b"]})),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        call(
            &a,
            "users",
            &admin,
            Some(
                json!({"username":"guard2","password":"Guard2-strong-pass-123","roles":["floor2"]})
            ),
        )
        .await
        .status(),
        201
    );
    let g_login = call(
        &a,
        "login",
        "",
        Some(json!({"username":"guard2","password":"Guard2-strong-pass-123"})),
    )
    .await;
    let guard2 = g_login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    assert_eq!(
        call(&a, &format!("cloud-records/{rec_id}/file"), &guard2, None)
            .await
            .status(),
        403
    );

    // Disabling the plan calls stopRecord and unpins source.
    assert_eq!(
        call(
            &a,
            "channels/ch-a/record-plan",
            &admin,
            Some(json!({"enabled":false,"profile":"main","window_start":"00:00","window_end":"23:59","retention_days":7,"max_bytes":1000})),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        call(&a, "record-plans/reconcile", &admin, Some(json!({})))
            .await
            .status(),
        200
    );
    let (m2, _) = tokio::time::timeout(std::time::Duration::from_secs(2), zlm_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(m2, "stopRecord");
    assert!(!a.live.is_pinned_for_test("ch-a", live::Profile::Main).await);

    zlm_srv.abort();
}

#[tokio::test]
async fn t08_proxy_crud_on_demand_reconnect_and_gb_binding() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/t08_proxy.db?mode=rwc", dir.path().display());
    let a = init(&url).await.unwrap();

    let login = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Test-only-credential","setup":true})),
    )
    .await;
    assert_eq!(login.status(), 204);
    let admin = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let media = zlm::Media::local(listener.local_addr().unwrap());
    let online_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag_srv = online_flag.clone();
    let (zlm_tx, mut zlm_rx) = tokio::sync::mpsc::channel(16);
    let mock_zlm = Router::new().route(
        "/index/api/{method}",
        post(
            move |axum::extract::Path(method): axum::extract::Path<String>, body: String| {
                let zlm_tx = zlm_tx.clone();
                let flag_srv = flag_srv.clone();
                async move {
                    let _ = zlm_tx.send((method.clone(), body)).await;
                    Json(match method.as_str() {
                        "addStreamProxy" => {
                            json!({"code":0,"data":{"key":"__defaultVhost__/rtp/mock_proxy"}})
                        }
                        "delStreamProxy" => json!({"code":0,"data":{"flag":true}}),
                        "isMediaOnline" => {
                            json!({"code":0,"online":flag_srv.load(std::sync::atomic::Ordering::SeqCst)})
                        }
                        _ => json!({"code":0}),
                    })
                }
            },
        ),
    );
    let zlm_srv = tokio::spawn(async move { axum::serve(listener, mock_zlm).await.unwrap() });
    a.streams.configure_for_test(media.clone()).await;

    // Reject invalid URL scheme.
    assert_eq!(
        call(
            &a,
            "streams/proxies",
            &admin,
            Some(json!({"name":"非法源","url":"http://127.0.0.1/bad","rtp_type":0})),
        )
        .await
        .status(),
        400
    );

    // Create always-on proxy with embedded credentials + 20-digit GB code.
    let create_res = call(
        &a,
        "streams/proxies",
        &admin,
        Some(json!({
            "name": "北门RTSP代理",
            "url": "rtsp://admin:supersecret@127.0.0.1:8554/stream1",
            "rtp_type": 0,
            "enabled": true,
            "on_demand": false,
            "enable_hls": true,
            "enable_mp4": false,
            "gb_code": "34020000001320009001"
        })),
    )
    .await;
    assert_eq!(create_res.status(), 201);
    let proxy: Value = serde_json::from_slice(
        &axum::body::to_bytes(create_res.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    let proxy_id = proxy["id"].as_str().unwrap().to_owned();
    let ch_id = proxy["channel_id"].as_str().unwrap().to_owned();
    assert_eq!(proxy["gb_code"], "34020000001320009001");
    assert_eq!(proxy["status"], "pulling");

    let (m1, f1) = tokio::time::timeout(std::time::Duration::from_secs(2), zlm_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(m1, "addStreamProxy");
    assert!(f1.contains("wvp_proxy_"), "{f1}");

    // Audit logs must redact embedded RTSP password.
    let audit_res = call(&a, "audit-logs?action=stream.proxy.add", &admin, None).await;
    assert_eq!(audit_res.status(), 200);
    let audit_text = String::from_utf8(
        axum::body::to_bytes(audit_res.into_body(), 8192)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(!audit_text.contains("supersecret"), "{audit_text}");

    // Virtual device must NOT pollute /api/v1/devices, while channel IS visible in /api/v1/channels.
    let devs: Value = serde_json::from_slice(
        &axum::body::to_bytes(call(&a, "devices", &admin, None).await.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(devs.as_array().unwrap().len(), 0);
    let chs: Value = serde_json::from_slice(
        &axum::body::to_bytes(call(&a, "channels", &admin, None).await.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(chs.as_array().unwrap().len(), 1);
    assert_eq!(chs[0]["id"], ch_id);
    assert_eq!(chs[0]["code"], "34020000001320009001");
    assert_eq!(chs[0]["source_type"], "proxy");

    // Duplicate GB code must be rejected with 409.
    assert_eq!(
        call(
            &a,
            "streams/proxies",
            &admin,
            Some(json!({
                "name": "重复编码代理",
                "url": "rtsp://127.0.0.1:8554/stream2",
                "gb_code": "34020000001320009001"
            })),
        )
        .await
        .status(),
        409
    );

    // Reconcile while offline triggers reconnect (calls addStreamProxy again & increments retries).
    let rec_res = call(&a, "streams/reconcile", &admin, Some(json!({}))).await;
    assert_eq!(rec_res.status(), 200);
    let rec_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(rec_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(rec_json["reconnected"].as_u64().unwrap() >= 1, "{rec_json}");
    let list_after: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            call(&a, "streams/proxies", &admin, None).await.into_body(),
            8192,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert!(list_after[0]["retries"].as_u64().unwrap() >= 1);

    // Drain any buffered ZLM calls.
    while zlm_rx.try_recv().is_ok() {}

    // On-demand proxy must NOT call addStreamProxy on create, only on live preview start!
    let od_res = call(
        &a,
        "streams/proxies",
        &admin,
        Some(json!({
            "name": "按需代理",
            "url": "rtmp://127.0.0.1:1935/live/od",
            "on_demand": true,
            "enabled": true,
            "gb_code": "34020000001320009002"
        })),
    )
    .await;
    assert_eq!(od_res.status(), 201);
    let od: Value = serde_json::from_slice(
        &axum::body::to_bytes(od_res.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    let od_ch = od["channel_id"].as_str().unwrap().to_owned();
    assert_eq!(od["status"], "idle");
    assert!(
        zlm_rx.try_recv().is_err(),
        "on-demand must not start eagerly"
    );

    online_flag.store(true, std::sync::atomic::Ordering::SeqCst);
    let play_res = call(
        &a,
        "live-sessions",
        &admin,
        Some(json!({"channel_id": od_ch})),
    )
    .await;
    assert_eq!(play_res.status(), 200);
    let play_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(play_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    let lease = play_json["lease"].as_str().unwrap().to_owned();
    let mut saw_add = false;
    for _ in 0..4 {
        if let Ok(Some((m, _))) =
            tokio::time::timeout(std::time::Duration::from_secs(2), zlm_rx.recv()).await
            && m == "addStreamProxy"
        {
            saw_add = true;
            break;
        }
    }
    assert!(saw_add, "on-demand live preview must call addStreamProxy");

    // Wait briefly until proxy source reaches ready phase.
    let mut ready = false;
    for _ in 0..20 {
        let renew = call(
            &a,
            &format!("live-sessions/{od_ch}/renew"),
            &admin,
            Some(json!({"lease": lease})),
        )
        .await;
        assert_eq!(renew.status(), 200);
        let rj: Value =
            serde_json::from_slice(&axum::body::to_bytes(renew.into_body(), 4096).await.unwrap())
                .unwrap();
        if rj["state"] == "ready" {
            assert!(rj["url"].as_str().unwrap().contains("?token="));
            ready = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(ready, "proxy live source should transition to ready");

    // Restricted user without scope on proxy gets 403 and empty list.
    assert_eq!(
        call(
            &a,
            "roles",
            &admin,
            Some(json!({"name":"viewer_other","description":"无代理权限","actions":["device:list","live:play"],"scopes":[od_ch]})),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        call(
            &a,
            "users",
            &admin,
            Some(json!({"username":"op_proxy","password":"OpProxy-strong-pass-123","roles":["viewer_other"]})),
        )
        .await
        .status(),
        201
    );
    let op_login = call(
        &a,
        "login",
        "",
        Some(json!({"username":"op_proxy","password":"OpProxy-strong-pass-123"})),
    )
    .await;
    let op_cookie = op_login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let op_list: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            call(&a, "streams/proxies", &op_cookie, None)
                .await
                .into_body(),
            4096,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(op_list.as_array().unwrap().len(), 1);
    assert_eq!(op_list[0]["channel_id"], od_ch);
    assert_eq!(
        call(
            &a,
            &format!("streams/proxies/{proxy_id}/stop"),
            &op_cookie,
            Some(json!({})),
        )
        .await
        .status(),
        403
    );

    // Admin stops first proxy -> calls delStreamProxy.
    while zlm_rx.try_recv().is_ok() {}
    assert_eq!(
        call(
            &a,
            &format!("streams/proxies/{proxy_id}/stop"),
            &admin,
            Some(json!({})),
        )
        .await
        .status(),
        200
    );
    let (m_del, _) = tokio::time::timeout(std::time::Duration::from_secs(2), zlm_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(m_del, "delStreamProxy");

    zlm_srv.abort();
}

#[tokio::test]
async fn t08_push_auth_on_publish_key_rotation_and_gb_binding() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/t08_push.db?mode=rwc", dir.path().display());
    let mut a = init(&url).await.unwrap();
    let hook_key = "p".repeat(32);
    a.hook = Some((hook_key.clone(), "node-t08".into()));

    let login = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Test-only-credential","setup":true})),
    )
    .await;
    assert_eq!(login.status(), 204);
    let admin = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let media = zlm::Media::local(listener.local_addr().unwrap());
    let online_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let flag_srv = online_flag.clone();
    let mock_zlm =
        Router::new().route(
            "/index/api/isMediaOnline",
            post(move || {
                let f = flag_srv.clone();
                async move {
                    Json(json!({"code":0,"online":f.load(std::sync::atomic::Ordering::SeqCst)}))
                }
            }),
        );
    let zlm_srv = tokio::spawn(async move { axum::serve(listener, mock_zlm).await.unwrap() });
    a.streams.configure_for_test(media.clone()).await;

    // Create push stream with 20-digit GB code.
    let create_res = call(
        &a,
        "streams/push",
        &admin,
        Some(json!({
            "name": "无人机推流",
            "stream_name": "uav01",
            "enabled": true,
            "gb_code": "34020000001320009100"
        })),
    )
    .await;
    assert_eq!(create_res.status(), 201);
    let created: Value = serde_json::from_slice(
        &axum::body::to_bytes(create_res.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    let push_id = created["id"].as_str().unwrap().to_owned();
    let ch_id = created["channel_id"].as_str().unwrap().to_owned();
    let stream_id = created["stream_id"].as_str().unwrap().to_owned();
    let key1 = created["publish_key"].as_str().unwrap().to_owned();
    assert_eq!(stream_id, "wvp_push_uav01");
    assert!(key1.len() >= 16);
    assert!(created["rtmp_url"].as_str().unwrap().contains(&key1));

    // Listing push streams MUST NOT expose raw publish_key.
    let list_bytes = axum::body::to_bytes(
        call(&a, "streams/push", &admin, None).await.into_body(),
        8192,
    )
    .await
    .unwrap();
    let list_str = std::str::from_utf8(&list_bytes).unwrap();
    assert!(
        !list_str.contains(&key1),
        "GET must mask publish_key: {list_str}"
    );

    let publish_hook = |app_name: &str, stream: &str, params: &str| {
        let app = a.clone();
        let hk = hook_key.clone();
        let app_name = app_name.to_owned();
        let stream = stream.to_owned();
        let params = params.to_owned();
        async move {
            let req = Request::builder()
                .method("POST")
                .uri("/hooks/zlm/on_publish")
                .header("content-type", "application/json")
                .header("x-wvp-hook", hk)
                .body(Body::from(
                    json!({
                        "mediaServerId": "node-t08",
                        "app": app_name,
                        "vhost": "__defaultVhost__",
                        "stream": stream,
                        "params": params
                    })
                    .to_string(),
                ))
                .unwrap();
            let res = router(app).oneshot(req).await.unwrap();
            let body: Value =
                serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 1024).await.unwrap())
                    .unwrap();
            body["code"].as_i64().unwrap()
        }
    };

    // Illegal publishes must ALL be rejected with 401.
    assert_eq!(publish_hook("rtp", &stream_id, "").await, 401);
    assert_eq!(publish_hook("rtp", &stream_id, "token=wrongkey").await, 401);
    assert_eq!(
        publish_hook("rtp", "wvp_push_ghost", &format!("token={key1}")).await,
        401
    );
    assert_eq!(publish_hook("live", "intruder", "").await, 401);
    assert_eq!(publish_hook("rtp", "wvp_proxy_fake", "").await, 401);

    // Valid publish succeeds and sets online=true.
    assert_eq!(
        publish_hook("rtp", &stream_id, &format!("token={key1}")).await,
        0
    );
    let list_online: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            call(&a, "streams/push", &admin, None).await.into_body(),
            8192,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(list_online[0]["online"], true);

    // Live preview works using unified channel_id.
    let start_live = call(
        &a,
        "live-sessions",
        &admin,
        Some(json!({"channel_id": ch_id})),
    )
    .await;
    assert_eq!(start_live.status(), 200);

    // Reveal returns current key and logs audit event.
    let rev_res = call(
        &a,
        &format!("streams/push/{push_id}/reveal"),
        &admin,
        Some(json!({})),
    )
    .await;
    assert_eq!(rev_res.status(), 200);
    let rev_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(rev_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(rev_json["publish_key"], key1);

    // Rotate key: old key rejected, new key accepted.
    let rot_res = call(
        &a,
        &format!("streams/push/{push_id}/rotate"),
        &admin,
        Some(json!({})),
    )
    .await;
    assert_eq!(rot_res.status(), 200);
    let rot_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(rot_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    let key2 = rot_json["publish_key"].as_str().unwrap().to_owned();
    assert_ne!(key1, key2);
    assert_eq!(
        publish_hook("rtp", &stream_id, &format!("token={key1}")).await,
        401
    );
    assert_eq!(
        publish_hook("rtp", &stream_id, &format!("token={key2}")).await,
        0
    );

    // Disable push stream: even valid key must be rejected.
    assert_eq!(
        call(
            &a,
            &format!("streams/push/{push_id}/update"),
            &admin,
            Some(json!({"enabled": false})),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        publish_hook("rtp", &stream_id, &format!("token={key2}")).await,
        401
    );

    zlm_srv.abort();
}

#[tokio::test]
async fn t09_alarm_dedup_snap_linkage_rbac_gps_convert_and_tracks() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/t09.db?mode=rwc", dir.path().display());
    let a = init(&url).await.unwrap();
    let snap_root = dir.path().join("snaps");
    std::fs::create_dir_all(&snap_root).unwrap();

    let login = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Test-only-credential","setup":true})),
    )
    .await;
    assert_eq!(login.status(), 204);
    let admin = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let admin_tok = admin.strip_prefix("wvp=").unwrap().to_owned();

    // Seed two devices and channels + a cloud record covering the alarm epoch.
    for (dev, ch, code, name) in [
        (
            "34020000001320000001",
            "ch-al-1",
            "34020000001320000101",
            "东门球机",
        ),
        (
            "34020000001320000002",
            "ch-al-2",
            "34020000001320000102",
            "西门枪机",
        ),
    ] {
        wvp_storage::db::query("INSERT INTO devices(id,name) VALUES(?,?)")
            .bind(dev)
            .bind(name)
            .execute(&a.db)
            .await
            .unwrap();
        wvp_storage::db::query(
            "INSERT INTO channels(channel_id,device_id,code,name,parent,status,revision) VALUES(?,?,?,?,?,'ON',1)",
        )
        .bind(ch)
        .bind(dev)
        .bind(code)
        .bind(name)
        .bind(dev)
        .execute(&a.db)
        .await
        .unwrap();
    }
    let alarm_epoch = 1_766_656_800i64; // 2025-12-25T10:00:00Z
    wvp_storage::db::query(
        "INSERT INTO cloud_records(id,channel_id,stream_id,file_name,file_path,file_size,start_time,duration,storage_kind) VALUES('rec-link-1','ch-al-1','wvp_snap_1','a.mp4','/tmp/a.mp4',1024,?,120,'local')",
    )
    .bind(alarm_epoch - 30)
    .execute(&a.db)
    .await
    .unwrap();

    // Mock ZLM getSnap counter.
    let snap_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_srv = snap_hits.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let media = zlm::Media::local(listener.local_addr().unwrap());
    let mock_zlm = Router::new().route(
        "/index/api/getSnap",
        post(move || {
            let h = hits_srv.clone();
            async move {
                h.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                (
                    [(axum::http::header::CONTENT_TYPE, "image/jpeg")],
                    vec![0xFFu8, 0xD8, 0xFF, 0xE0, 0x11, 0x22, 0xFF, 0xD9],
                )
            }
        }),
    );
    let zlm_srv = tokio::spawn(async move { axum::serve(listener, mock_zlm).await.unwrap() });

    a.alarms
        .configure_for_test(snap_root.clone(), media.clone())
        .await;
    let _ = a
        .live
        .seed_ready_for_test("ch-al-1", &admin_tok, "admin", media)
        .await;

    // 1. Ingest alarm twice -> dedup ensures only 1 row and 1 ZLM getSnap call.
    let ev = alarm::AlarmEvent {
        device_id: "34020000001320000001".into(),
        channel_code: "34020000001320000101".into(),
        alarm_time: "2025-12-25T10:00:00Z".into(),
        alarm_epoch,
        alarm_priority: "1".into(),
        alarm_method: "5".into(),
        alarm_type: "2".into(),
        description: "越界告警".into(),
        longitude: Some(116.397428),
        latitude: Some(39.90923),
    };
    let id1 = a.alarms.ingest_alarm(&a.db, &a.live, ev.clone()).await;
    let id2 = a.alarms.ingest_alarm(&a.db, &a.live, ev).await;
    assert!(id1.is_some());
    assert!(id2.is_none(), "duplicate alarm must be ignored");
    assert_eq!(snap_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    let alarm_id = id1.unwrap();

    // Verify alarm list contains snapshot & linked cloud record.
    let list: Value = serde_json::from_slice(
        &axum::body::to_bytes(call(&a, "alarms", &admin, None).await.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["has_snapshot"], true);
    assert_eq!(list[0]["record_id"], "rec-link-1");

    // Fetch snapshot bytes.
    let snap_res = call(&a, &format!("alarms/{alarm_id}/snapshot"), &admin, None).await;
    assert_eq!(snap_res.status(), 200);
    let snap_bytes = axum::body::to_bytes(snap_res.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(&snap_bytes[..4], &[0xFF, 0xD8, 0xFF, 0xE0]);

    // Restricted user on ch-al-2 only gets 403 on ch-al-1 snapshot and confirm.
    assert_eq!(
        call(
            &a,
            "roles",
            &admin,
            Some(json!({"name":"west_only","description":"西门值守","actions":["device:list","device:add"],"scopes":["ch-al-2"]})),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        call(
            &a,
            "users",
            &admin,
            Some(json!({"username":"guard_west","password":"GuardWest-strong-pass-123","roles":["west_only"]})),
        )
        .await
        .status(),
        201
    );
    let w_login = call(
        &a,
        "login",
        "",
        Some(json!({"username":"guard_west","password":"GuardWest-strong-pass-123"})),
    )
    .await;
    let west = w_login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    assert_eq!(
        call(&a, &format!("alarms/{alarm_id}/snapshot"), &west, None)
            .await
            .status(),
        403
    );
    assert_eq!(
        call(
            &a,
            "alarms/confirm",
            &west,
            Some(json!({"ids":[alarm_id],"status":"confirmed"})),
        )
        .await
        .status(),
        403
    );

    // Admin batch confirms alarm.
    let conf_res = call(
        &a,
        "alarms/confirm",
        &admin,
        Some(json!({"ids":[alarm_id],"status":"confirmed"})),
    )
    .await;
    assert_eq!(conf_res.status(), 200);
    let list2: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            call(&a, "alarms?status=confirmed", &admin, None)
                .await
                .into_body(),
            8192,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(list2.as_array().unwrap().len(), 1);
    assert_eq!(list2[0]["confirmed_by"], "admin");

    // 2. WGS-84 <-> GCJ-02 precision test (Tiananmen reference offset ~ +0.0062 lng, +0.0014 lat).
    let (glng, glat) = alarm::wgs84_to_gcj02(116.397428, 39.90923);
    assert!((glng - 116.40367).abs() < 0.001, "gcj lng={glng}");
    assert!((glat - 39.91063).abs() < 0.001, "gcj lat={glat}");
    let (wlng, wlat) = alarm::gcj02_to_wgs84(glng, glat);
    assert!((wlng - 116.397428).abs() < 0.0001, "rt lng={wlng}");
    assert!((wlat - 39.90923).abs() < 0.0001, "rt lat={wlat}");

    // Out-of-China coordinate stays unchanged.
    assert_eq!(
        alarm::wgs84_to_gcj02(-122.4194, 37.7749),
        (-122.4194, 37.7749)
    );

    // HTTP convert endpoint works.
    let conv: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            call(
                &a,
                "map/convert?lng=116.397428&lat=39.90923&from=wgs84&to=gcj02",
                &admin,
                None,
            )
            .await
            .into_body(),
            1024,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert!((conv["lng"].as_f64().unwrap() - glng).abs() < 1e-6);

    // 3. Offline map tile config save & load (reject unsafe scheme).
    assert_eq!(
        call(
            &a,
            "map/config",
            &admin,
            Some(json!({"tile_url":"javascript:alert(1)","coord_system":"gcj02","center_lng":116.4,"center_lat":39.9,"zoom":12})),
        )
        .await
        .status(),
        400
    );
    assert_eq!(
        call(
            &a,
            "map/config",
            &admin,
            Some(json!({"tile_url":"/tiles/{z}/{x}/{y}.png","coord_system":"gcj02","center_lng":116.4,"center_lat":39.9,"zoom":13})),
        )
        .await
        .status(),
        200
    );
    let mcfg: Value = serde_json::from_slice(
        &axum::body::to_bytes(call(&a, "map/config", &admin, None).await.into_body(), 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(mcfg["tile_url"], "/tiles/{z}/{x}/{y}.png");
    assert_eq!(mcfg["zoom"], 13);

    // 4. GPS track ingestion & time-range query.
    for (offset, lng, lat) in [
        (0, 116.390, 39.900),
        (60, 116.395, 39.905),
        (600, 116.410, 39.920),
    ] {
        alarm::ingest_position(
            &a.db,
            alarm::PositionEvent {
                device_id: "34020000001320000001".into(),
                channel_code: "34020000001320000101".into(),
                longitude: lng,
                latitude: lat,
                speed: 20.0,
                direction: 90.0,
                altitude: 40.0,
                recorded_at: "2025-12-25T10:00:00Z".into(),
                recorded_epoch: alarm_epoch + offset,
            },
        )
        .await;
    }
    let tracks: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            call(
                &a,
                &format!(
                    "map/tracks?device_id=34020000001320000001&start={}&end={}",
                    alarm_epoch,
                    alarm_epoch + 120
                ),
                &admin,
                None,
            )
            .await
            .into_body(),
            8192,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(tracks.as_array().unwrap().len(), 2);

    zlm_srv.abort();
}

#[tokio::test]
async fn t10_multi_zlm_load_balance_failover_autoconfig_and_multinet_routing() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/t10.db?mode=rwc", dir.path().display());
    let a = init(&url).await.unwrap();

    // Legacy data/zlm.json migration test.
    let legacy_path = dir.path().join("legacy_zlm.json");
    std::fs::write(
        &legacy_path,
        r#"{"url":"http://127.0.0.1:19999","secret":"legacy-secret-123","allow_plain_http":true,"rtp_mode":"tcp_passive","strict_ssrc":false}"#,
    )
    .unwrap();
    assert!(a.media.migrate_legacy_file(&a.db, &legacy_path).await);
    // Running migration a second time must be a no-op.
    assert!(!a.media.migrate_legacy_file(&a.db, &legacy_path).await);

    let login = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Test-only-credential","setup":true})),
    )
    .await;
    assert_eq!(login.status(), 204);
    let admin = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let admin_tok = admin.strip_prefix("wvp=").unwrap().to_owned();

    // Remove migrated placeholder node so our dual mock ZLM nodes are the only active pool members.
    assert_eq!(
        call(
            &a,
            "media/nodes/default-zlm/delete",
            &admin,
            Some(json!({}))
        )
        .await
        .status(),
        204
    );

    // Spawn two local mock ZLM servers: node-a (higher load: 4 streams) and node-b (lower load: 1 stream).
    let (cfg_tx, mut cfg_rx) = tokio::sync::mpsc::channel(8);
    let spawn_mock_zlm = |zlm_id: &'static str,
                          streams: usize,
                          rtp_used: usize,
                          tx: Option<tokio::sync::mpsc::Sender<String>>| async move {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/index/api/{method}",
            post(
                move |axum::extract::Path(method): axum::extract::Path<String>, body: String| {
                    let tx = tx.clone();
                    async move {
                        if method == "setServerConfig"
                            && let Some(t) = tx
                        {
                            let _ = t.send(body).await;
                        }
                        Json(match method.as_str() {
                            "getServerConfig" => json!({"code":0,"data":[{"general.mediaServerId":zlm_id}]}),
                            "setServerConfig" => json!({"code":0,"changed":8}),
                            "getMediaList" => {
                                let arr: Vec<Value> = (0..streams)
                                    .map(|i| json!({"stream": format!("wvp_{i}"), "bytesSpeed": 500000}))
                                    .collect();
                                json!({"code":0,"data":arr})
                            }
                            "listRtpServer" => {
                                let arr: Vec<Value> = (0..rtp_used)
                                    .map(|i| json!({"stream_id": format!("wvp_{i}"), "port": 30000 + i * 2}))
                                    .collect();
                                json!({"code":0,"data":arr})
                            }
                            _ => json!({"code":0}),
                        })
                    }
                },
            ),
        );
        let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (addr, handle)
    };

    let (addr_a, srv_a) = spawn_mock_zlm("zlm-alpha", 4, 4, Some(cfg_tx)).await;
    let (addr_b, srv_b) = spawn_mock_zlm("zlm-beta", 1, 1, None).await;

    // Register Node A and Node B with multi-network routes (lan / wan / gatekeeper).
    for (id, name, addr, wan_ip, wan_domain, gk_ip) in [
        (
            "node-a",
            "华东节点A",
            addr_a,
            "203.0.113.11",
            "https://media-a.example.com:8443",
            "192.168.99.11",
        ),
        (
            "node-b",
            "华东节点B",
            addr_b,
            "203.0.113.12",
            "https://media-b.example.com:8443",
            "192.168.99.12",
        ),
    ] {
        let res = call(
            &a,
            "media/nodes",
            &admin,
            Some(json!({
                "id": id,
                "name": name,
                "url": format!("http://{addr}"),
                "secret": "zlm-top-secret-key",
                "allow_plain_http": true,
                "rtp_ip": "127.0.0.1",
                "rtp_port_min": 30000,
                "rtp_port_max": 30200,
                "max_streams": 100,
                "weight": 100,
                "network_zone": "lan",
                "play_domain": format!("http://{addr}"),
                "webrtc_ice_ip": "127.0.0.1",
                "hook_base_url": "http://127.0.0.1:18080",
                "enabled": true,
                "routes": [
                    {"zone": "wan", "sdp_ip": wan_ip, "play_base_url": wan_domain, "webrtc_ice_ip": wan_ip, "cascade_ip": wan_ip},
                    {"zone": "gatekeeper", "sdp_ip": gk_ip, "play_base_url": format!("http://{gk_ip}:8080"), "webrtc_ice_ip": gk_ip, "cascade_ip": gk_ip}
                ]
            })),
        )
        .await;
        assert_eq!(res.status(), 201);
    }

    // GET /api/v1/media/nodes must mask API secrets.
    let nodes_raw = axum::body::to_bytes(
        call(&a, "media/nodes", &admin, None).await.into_body(),
        16384,
    )
    .await
    .unwrap();
    let nodes_txt = std::str::from_utf8(&nodes_raw).unwrap();
    assert!(!nodes_txt.contains("zlm-top-secret-key"), "{nodes_txt}");

    // Apply baseline ZLM config + hooks on node-a.
    let apply_res = call(
        &a,
        "media/nodes/node-a/apply-config",
        &admin,
        Some(json!({})),
    )
    .await;
    assert_eq!(apply_res.status(), 200);
    let sent_cfg = tokio::time::timeout(std::time::Duration::from_secs(2), cfg_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        sent_cfg.contains("general.wait_track_ready_ms=1000"),
        "{sent_cfg}"
    );
    assert!(sent_cfg.contains("hook.enable=1"), "{sent_cfg}");
    assert!(sent_cfg.contains("on_play"), "{sent_cfg}");

    // Probe all nodes -> both online, node-a has 4 streams, node-b has 1 stream.
    let probe_res = call(&a, "media/nodes/probe", &admin, Some(json!({}))).await;
    assert_eq!(probe_res.status(), 200);
    let probe_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(probe_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(probe_json["online"], 2);
    assert_eq!(probe_json["offline"], 0);

    // Load-balancing: lower-load node-b (1 stream vs 4 streams) must be selected first!
    let res_wan: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            call(&a, "media/resolve?zone=wan", &admin, None)
                .await
                .into_body(),
            4096,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(res_wan["node_id"], "node-b");
    assert_eq!(res_wan["sdp_ip"], "203.0.113.12");
    assert_eq!(res_wan["play_base_url"], "https://media-b.example.com:8443");
    assert_eq!(res_wan["webrtc_ice_ip"], "203.0.113.12");

    // Multi-network gatekeeper route resolution.
    let res_gk: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            call(
                &a,
                "media/resolve?zone=gatekeeper&node_id=node-a",
                &admin,
                None,
            )
            .await
            .into_body(),
            4096,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(res_gk["node_id"], "node-a");
    assert_eq!(res_gk["sdp_ip"], "192.168.99.11");
    assert_eq!(res_gk["cascade_ip"], "192.168.99.11");

    // A restarted controller must keep an orphan until its specific ZLM is reachable.
    wvp_storage::db::query("INSERT INTO active_dialogs(call_id,channel_id,device_id,channel_code,stream_id,ssrc,rtp_port,from_header,to_header,remote_target,peer_addr,transport,cseq,established,zlm_node,updated)
        VALUES('late-close','ch','dev','code','wvp_late','123',30002,'','','','','udp',2,0,'missing',datetime('now','-60 seconds'))")
        .execute(&a.db).await.unwrap();
    assert_eq!(
        a.live
            .recover(
                a.db.clone(),
                a.presence.clone(),
                Some(zlm::Media::local(addr_a))
            )
            .await,
        0
    );
    let moved = wvp_storage::db::query(
        "UPDATE active_dialogs SET zlm_node='node-b' WHERE call_id='late-close'",
    )
    .execute(&a.db)
    .await
    .unwrap();
    assert_eq!(moved.rows_affected(), 1);
    a.media.probe_all(&a.db, &a.presence, &a.live).await;
    let remaining: i64 = wvp_storage::db::query_scalar(
        "SELECT COUNT(*) FROM active_dialogs WHERE call_id='late-close'",
    )
    .fetch_one(&a.db)
    .await
    .unwrap();
    assert_eq!(remaining, 0);

    // Equal candidates rotate on every call, including after other scheduling requests.
    wvp_storage::db::query("UPDATE media_nodes SET active_streams=1")
        .execute(&a.db)
        .await
        .unwrap();
    let mut order = Vec::new();
    for _ in 0..6 {
        let selected = a
            .media
            .select_media(&a.db, &a.live, "lan", None, None)
            .await
            .unwrap();
        order.push(selected.node_id().to_owned());
    }
    assert!(order.windows(2).all(|w| w[0] != w[1]));
    wvp_storage::db::query("UPDATE media_nodes SET weight=200 WHERE id='node-b'")
        .execute(&a.db)
        .await
        .unwrap();
    let selected = a
        .media
        .select_media(&a.db, &a.live, "lan", None, None)
        .await
        .unwrap();
    assert_eq!(selected.node_id(), "node-b");
    wvp_storage::db::query("UPDATE media_nodes SET max_streams=1")
        .execute(&a.db)
        .await
        .unwrap();
    assert!(
        a.media
            .select_media(&a.db, &a.live, "lan", None, None)
            .await
            .is_none()
    );
    wvp_storage::db::query("UPDATE media_nodes SET max_streams=100,weight=100")
        .execute(&a.db)
        .await
        .unwrap();

    // Seed an active live session bound to node-b, then shut down node-b -> probe must detect offline,
    // evict node-b sessions, and subsequent scheduling MUST fail over to node-a!
    let media_b = zlm::Media::local(addr_b).with_network_endpoints(
        "node-b".into(),
        "127.0.0.1".parse().unwrap(),
        None,
        None,
    );
    let _ = a
        .live
        .seed_ready_for_test("ch-failover", &admin_tok, "admin", media_b)
        .await;
    srv_b.abort();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // Consecutive-failure threshold (default 3): first 2 probes mark node-b degraded without evicting,
    // 3rd consecutive failure transitions node-b offline and evicts orphan sessions.
    for _ in 0..2 {
        let p = call(&a, "media/nodes/probe", &admin, Some(json!({}))).await;
        assert_eq!(p.status(), 200);
        let pj: Value =
            serde_json::from_slice(&axum::body::to_bytes(p.into_body(), 4096).await.unwrap())
                .unwrap();
        assert_eq!(pj["online"], 1);
        assert_eq!(pj["degraded"], 1);
        assert_eq!(pj["offline"], 0);
        assert_eq!(pj["evicted_sessions"], 0);
    }

    let fail_probe = call(&a, "media/nodes/probe", &admin, Some(json!({}))).await;
    assert_eq!(fail_probe.status(), 200);
    let fp: Value = serde_json::from_slice(
        &axum::body::to_bytes(fail_probe.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(fp["online"], 1);
    assert_eq!(fp["offline"], 1);
    assert_eq!(fp["evicted_sessions"], 1);

    // Scheduling after node-b failure MUST avoid node-b and pick healthy node-a with node-a's WAN route!
    let picked = a
        .media
        .select_media(&a.db, &a.live, "wan", None, None)
        .await
        .unwrap();
    assert_eq!(picked.node_id(), "node-a");
    assert_eq!(picked.ip.to_string(), "203.0.113.11");
    assert!(
        picked
            .playback("wvp_fo", "tk")
            .starts_with("wss://media-a.example.com:8443/rtp/wvp_fo.live.flv")
    );

    srv_a.abort();
}

#[tokio::test]
async fn t11_dual_parent_cascade_register_catalog_live_playback_info_ptz_gatekeeper_and_reconnect()
{
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/t11.db?mode=rwc", dir.path().display());
    let a = init(&url).await.unwrap();

    let login = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Test-only-credential","setup":true})),
    )
    .await;
    assert_eq!(login.status(), 204);
    let admin = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let admin_tok = admin.strip_prefix("wvp=").unwrap().to_owned();

    // 1. Seed a downstream device + channel + online simulated downstream SIP UDP endpoint.
    let dev_id = "34020000001320000001";
    let ch_code = "34020000001320000101";
    let ch_id = "ch-cas-1";
    wvp_storage::db::query("INSERT INTO devices(id,name) VALUES(?,?)")
        .bind(dev_id)
        .bind("南门高清球机")
        .execute(&a.db)
        .await
        .unwrap();
    wvp_storage::db::query(
        "INSERT INTO channels(channel_id,device_id,code,name,parent,civil_code,status,revision) VALUES(?,?,?,?,?,'340200','ON',1)",
    )
    .bind(ch_id)
    .bind(dev_id)
    .bind(ch_code)
    .bind("南门入口1号")
    .bind(dev_id)
    .execute(&a.db)
    .await
    .unwrap();
    wvp_storage::db::query(
        "INSERT INTO channels(channel_id,device_id,code,name,parent,civil_code,status,revision) VALUES('ch-cas-2',?,'34020000001320000102','南门入口2号',?,'340200','ON',1)",
    )
    .bind(dev_id)
    .bind(dev_id)
    .execute(&a.db)
    .await
    .unwrap();

    // Wire a simulated downstream SIP loopback device so we can observe forwarded PTZ & Playback INFO!
    let dev_sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let dev_addr = dev_sock.local_addr().unwrap();
    let sip_sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let sip_addr = sip_sock.local_addr().unwrap();
    let (down_ptz_tx, mut down_ptz_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (down_info_tx, mut down_info_rx) = tokio::sync::mpsc::channel::<String>(8);

    // Seed downstream device presence + outbox pump on sip_sock -> dev_sock.
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<(std::net::SocketAddr, String)>(32);
    a.presence.write().await.seed_udp_device_for_test(
        dev_id,
        dev_addr,
        sip_addr,
        "34020000002000000001",
        "3402000000",
        out_tx,
    );
    let sip_sock = std::sync::Arc::new(sip_sock);
    let sip_sock_tx = sip_sock.clone();
    let pump_tx = tokio::spawn(async move {
        while let Some((addr, pkt)) = out_rx.recv().await {
            let _ = sip_sock_tx.send_to(pkt.as_bytes(), addr).await;
        }
    });
    let pres_rx = a.presence.clone();
    let sip_sock_rx = sip_sock.clone();
    let pump_rx = tokio::spawn(async move {
        let mut buf = [0u8; 8192];
        while let Ok((n, _)) = sip_sock_rx.recv_from(&mut buf).await {
            if let Ok(text) = std::str::from_utf8(&buf[..n]) {
                pres_rx.write().await.deliver_response_for_test(text);
            }
        }
    });
    // Simulated downstream camera replying 200 OK to Playback INVITE and capturing PTZ & INFO!
    let dev_task = tokio::spawn(async move {
        let mut buf = [0u8; 8192];
        while let Ok((n, from)) = dev_sock.recv_from(&mut buf).await {
            let text = String::from_utf8_lossy(&buf[..n]).into_owned();
            let first = text.lines().next().unwrap_or("");
            let hdr = |name: &str| -> String {
                text.lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case(name)
                            .then(|| v.trim().to_owned())
                    })
                    .unwrap_or_default()
            };
            if first.starts_with("MESSAGE ") && text.contains("<PTZCmd>") {
                let _ = down_ptz_tx.send(text.clone()).await;
                let ok = format!(
                    "SIP/2.0 200 OK\r\nVia: {}\r\nFrom: {}\r\nTo: {};tag=cam1\r\nCall-ID: {}\r\nCSeq: {}\r\nContent-Length: 0\r\n\r\n",
                    hdr("Via"),
                    hdr("From"),
                    hdr("To"),
                    hdr("Call-ID"),
                    hdr("CSeq")
                );
                let _ = dev_sock.send_to(ok.as_bytes(), from).await;
            } else if first.starts_with("INVITE ") {
                let sdp = "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=Playback\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=video 40100 RTP/AVP 96\r\na=sendonly\r\na=rtpmap:96 PS/90000\r\n";
                let ok = format!(
                    "SIP/2.0 200 OK\r\nVia: {}\r\nFrom: {}\r\nTo: {};tag=campb\r\nCall-ID: {}\r\nCSeq: {}\r\nContact: <sip:{dev_id}@{dev_addr}>\r\nContent-Type: APPLICATION/SDP\r\nContent-Length: {}\r\n\r\n{sdp}",
                    hdr("Via"),
                    hdr("From"),
                    hdr("To"),
                    hdr("Call-ID"),
                    hdr("CSeq"),
                    sdp.len()
                );
                let _ = dev_sock.send_to(ok.as_bytes(), from).await;
            } else if first.starts_with("INFO ") {
                let _ = down_info_tx.send(text.clone()).await;
                let ok = format!(
                    "SIP/2.0 200 OK\r\nVia: {}\r\nFrom: {}\r\nTo: {}\r\nCall-ID: {}\r\nCSeq: {}\r\nContent-Length: 0\r\n\r\n",
                    hdr("Via"),
                    hdr("From"),
                    hdr("To"),
                    hdr("Call-ID"),
                    hdr("CSeq")
                );
                let _ = dev_sock.send_to(ok.as_bytes(), from).await;
            } else if first.starts_with("BYE ") {
                let ok = format!(
                    "SIP/2.0 200 OK\r\nVia: {}\r\nFrom: {}\r\nTo: {}\r\nCall-ID: {}\r\nCSeq: {}\r\nContent-Length: 0\r\n\r\n",
                    hdr("Via"),
                    hdr("From"),
                    hdr("To"),
                    hdr("Call-ID"),
                    hdr("CSeq")
                );
                let _ = dev_sock.send_to(ok.as_bytes(), from).await;
            }
        }
    });

    // 2. Mock ZLM tracking startSendRtp / stopSendRtp / openRtpServer / closeRtpServer.
    let zlm_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let media = zlm::Media::local(zlm_listener.local_addr().unwrap());
    let (zlm_tx, mut zlm_rx) = tokio::sync::mpsc::channel::<(String, String)>(32);
    let mock_zlm = Router::new().route(
        "/index/api/{method}",
        post(
            move |axum::extract::Path(method): axum::extract::Path<String>, body: String| {
                let zlm_tx = zlm_tx.clone();
                async move {
                    let _ = zlm_tx.send((method.clone(), body)).await;
                    Json(match method.as_str() {
                        "openRtpServer" => json!({"code":0,"port":32010}),
                        "startSendRtp" => json!({"code":0,"local_port":31002}),
                        "stopSendRtp" | "closeRtpServer" => json!({"code":0}),
                        "isMediaOnline" => json!({"code":0,"online":true}),
                        _ => json!({"code":0}),
                    })
                }
            },
        ),
    );
    let zlm_srv = tokio::spawn(async move { axum::serve(zlm_listener, mock_zlm).await.unwrap() });
    a.cascade.configure_for_test(media.clone()).await;

    // Seed an active local live source for ch-cas-1 -> BOTH parent platforms must REUSE this exact stream!
    let (_local_lease, local_stream) = a
        .live
        .seed_ready_for_test(ch_id, &admin_tok, "admin", media.clone())
        .await;

    // 3. Spin up TWO simulated parent platforms (Parent 1 normal UDP, Parent 2 gatekeeper mode with fixed port range).
    let p1_sock = std::sync::Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let p1_addr = p1_sock.local_addr().unwrap();
    let p2_sock = std::sync::Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let p2_addr = p2_sock.local_addr().unwrap();

    // Helper: spawn a simulated parent SIP server that challenges REGISTER with 401 Digest, accepts valid MD5 -> 200 OK,
    // and forwards received requests/responses to a test inbox channel.
    let spawn_parent = |sock: std::sync::Arc<tokio::net::UdpSocket>,
                        realm: &'static str,
                        expected_pass: &'static str| {
        let (inbox_tx, inbox_rx) = tokio::sync::mpsc::channel::<(std::net::SocketAddr, String)>(32);
        let reg_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reg_count_srv = reg_count.clone();
        let peer_holder =
            std::sync::Arc::new(tokio::sync::Mutex::new(None::<std::net::SocketAddr>));
        let peer_srv = peer_holder.clone();
        let task = tokio::spawn(async move {
            let mut buf = [0u8; 8192];
            while let Ok((n, from)) = sock.recv_from(&mut buf).await {
                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                *peer_srv.lock().await = Some(from);
                let first = text.lines().next().unwrap_or("");
                let hdr = |name: &str| -> String {
                    text.lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim()
                                .eq_ignore_ascii_case(name)
                                .then(|| v.trim().to_owned())
                        })
                        .unwrap_or_default()
                };
                if first.starts_with("REGISTER ") {
                    let auth = hdr("Authorization");
                    if auth.is_empty() {
                        let resp = format!(
                            "SIP/2.0 401 Unauthorized\r\nVia: {}\r\nFrom: {}\r\nTo: {};tag=p401\r\nCall-ID: {}\r\nCSeq: {}\r\nWWW-Authenticate: Digest realm=\"{realm}\", nonce=\"parentnonce123\", algorithm=MD5\r\nContent-Length: 0\r\n\r\n",
                            hdr("Via"),
                            hdr("From"),
                            hdr("To"),
                            hdr("Call-ID"),
                            hdr("CSeq")
                        );
                        let _ = sock.send_to(resp.as_bytes(), from).await;
                    } else if let Ok(mut parsed) = digest_auth::AuthorizationHeader::parse(&auth) {
                        let uri = first.split_whitespace().nth(1).unwrap_or("");
                        let uname = parsed.username.clone();
                        let mut ctx = digest_auth::AuthContext::new(&uname, expected_pass, uri);
                        ctx.method = digest_auth::HttpMethod("REGISTER".into());
                        let got = parsed.response.clone();
                        parsed.digest(&ctx);
                        if got == parsed.response {
                            reg_count_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            let resp = format!(
                                "SIP/2.0 200 OK\r\nVia: {}\r\nFrom: {}\r\nTo: {};tag=p200\r\nCall-ID: {}\r\nCSeq: {}\r\nExpires: 3600\r\nContent-Length: 0\r\n\r\n",
                                hdr("Via"),
                                hdr("From"),
                                hdr("To"),
                                hdr("Call-ID"),
                                hdr("CSeq")
                            );
                            let _ = sock.send_to(resp.as_bytes(), from).await;
                            let _ = inbox_tx.send((from, text)).await;
                        }
                    }
                } else if first.starts_with("MESSAGE ") || first.starts_with("NOTIFY ") {
                    let resp = format!(
                        "SIP/2.0 200 OK\r\nVia: {}\r\nFrom: {}\r\nTo: {};tag=pmok\r\nCall-ID: {}\r\nCSeq: {}\r\nContent-Length: 0\r\n\r\n",
                        hdr("Via"),
                        hdr("From"),
                        hdr("To"),
                        hdr("Call-ID"),
                        hdr("CSeq")
                    );
                    let _ = sock.send_to(resp.as_bytes(), from).await;
                    let _ = inbox_tx.send((from, text)).await;
                } else {
                    let _ = inbox_tx.send((from, text)).await;
                }
            }
        });
        (inbox_rx, reg_count, peer_holder, task)
    };

    let (mut p1_rx, p1_regs, p1_peer, p1_task) =
        spawn_parent(p1_sock.clone(), "1100000000", "parent1-pass");
    let (mut p2_rx, p2_regs, p2_peer, p2_task) =
        spawn_parent(p2_sock.clone(), "3100000000", "parent2-pass");

    // 4. Create BOTH parent platforms via REST API (Parent 2 uses Gatekeeper mode!).
    let r1 = call(
        &a,
        "cascade/platforms",
        &admin,
        Some(json!({
            "id": "plat-bj",
            "name": "北京总平台",
            "server_id": "11000000002000000001",
            "server_domain": "1100000000",
            "server_ip": "127.0.0.1",
            "server_port": p1_addr.port(),
            "local_id": "34020000002000000001",
            "local_domain": "3402000000",
            "password": "parent1-pass",
            "transport": "UDP",
            "keepalive_interval": 30,
            "enabled": true
        })),
    )
    .await;
    assert_eq!(r1.status(), 201);

    let r2 = call(
        &a,
        "cascade/platforms",
        &admin,
        Some(json!({
            "id": "plat-sh",
            "name": "上海网闸上级",
            "server_id": "31000000002000000001",
            "server_domain": "3100000000",
            "server_ip": "127.0.0.1",
            "server_port": p2_addr.port(),
            "local_id": "34020000002000000002",
            "local_domain": "3402000000",
            "password": "parent2-pass",
            "transport": "UDP",
            "keepalive_interval": 30,
            "gatekeeper_mode": true,
            "gatekeeper_ip": "192.168.88.10",
            "gatekeeper_port_min": 31000,
            "gatekeeper_port_max": 31010,
            "enabled": true
        })),
    )
    .await;
    assert_eq!(r2.status(), 201);

    // Wait for both platforms to register successfully!
    for _ in 0..30 {
        if p1_regs.load(std::sync::atomic::Ordering::SeqCst) >= 1
            && p2_regs.load(std::sync::atomic::Ordering::SeqCst) >= 1
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        p1_regs.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        "parent 1 must register"
    );
    assert!(
        p2_regs.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        "parent 2 must register"
    );

    // Verify Parent 2 REGISTER used gatekeeper_ip in Contact!
    let mut saw_gk_reg = false;
    while let Ok((_, msg)) = p2_rx.try_recv() {
        if msg.starts_with("REGISTER ") && msg.contains("192.168.88.10") {
            saw_gk_reg = true;
        }
    }
    assert!(
        saw_gk_reg,
        "gatekeeper platform REGISTER must rewrite Contact/Via IP"
    );

    // 5. Map the SAME internal channel ch-cas-1 to DIFFERENT 20-digit GB codes on Parent 1 vs Parent 2!
    let code_p1 = "11000000001320007701";
    let code_p2 = "31000000001320008801";
    assert_eq!(
        call(
            &a,
            "cascade/platforms/plat-bj/channels",
            &admin,
            Some(json!({"items":[
                {"channel_id": ch_id, "mapped_code": code_p1, "mapped_name": "北京南门1号", "civil_code": "110000"}
            ]})),
        )
        .await
        .status(),
        200
    );
    // Duplicate mapped_code on the SAME platform must return 409 Conflict!
    assert_eq!(
        call(
            &a,
            "cascade/platforms/plat-bj/channels",
            &admin,
            Some(json!({"items":[
                {"channel_id": ch_id, "mapped_code": code_p1, "mapped_name": "A"},
                {"channel_id": "ch-cas-2", "mapped_code": code_p1, "mapped_name": "B"}
            ]})),
        )
        .await
        .status(),
        409
    );
    assert_eq!(
        call(
            &a,
            "cascade/platforms/plat-sh/channels",
            &admin,
            Some(json!({"items":[
                {"channel_id": ch_id, "mapped_code": code_p2, "mapped_name": "上海南门1号", "civil_code": "310000"}
            ]})),
        )
        .await
        .status(),
        200
    );

    // 6. Parent 1 sends Catalog query -> receives mapped code_p1!
    let w1 = p1_peer.lock().await.unwrap();
    let w2 = p2_peer.lock().await.unwrap();
    while p1_rx.try_recv().is_ok() {}
    let cat_body = "<?xml version=\"1.0\"?>\r\n<Query><CmdType>Catalog</CmdType><SN>501</SN><DeviceID>34020000002000000001</DeviceID></Query>";
    let cat_req = format!(
        "MESSAGE sip:34020000002000000001@{w1} SIP/2.0\r\nVia: SIP/2.0/UDP {p1_addr};branch=z9hG4bKcat1\r\nFrom: <sip:11000000002000000001@1100000000>;tag=p1c\r\nTo: <sip:34020000002000000001@3402000000>\r\nCall-ID: cat-1@p1\r\nCSeq: 1 MESSAGE\r\nContent-Type: Application/MANSCDP+xml\r\nContent-Length: {}\r\n\r\n{cat_body}",
        cat_body.len()
    );
    p1_sock.send_to(cat_req.as_bytes(), w1).await.unwrap();
    let mut got_cat = false;
    for _ in 0..8 {
        if let Ok(Some((_, msg))) =
            tokio::time::timeout(std::time::Duration::from_secs(2), p1_rx.recv()).await
            && msg.contains("<CmdType>Catalog</CmdType>")
            && msg.contains(code_p1)
        {
            got_cat = true;
            break;
        }
    }
    assert!(
        got_cat,
        "parent 1 must receive Catalog with its mapped_code"
    );

    // 7. BOTH Parent 1 and Parent 2 send Live INVITE using their own mapped_code -> BOTH reuse local_stream via startSendRtp!
    while zlm_rx.try_recv().is_ok() {}
    let send_invite = |sock: std::sync::Arc<tokio::net::UdpSocket>,
                       from_addr: std::net::SocketAddr,
                       worker_addr: std::net::SocketAddr,
                       server_id: &str,
                       server_domain: &str,
                       mapped_code: &str,
                       call_id: &str,
                       ssrc: &str,
                       dst_port: u16,
                       session_name: &str,
                       t_line: &str| {
        let sdp = format!(
            "v=0\r\no={mapped_code} 0 0 IN IP4 127.0.0.1\r\ns={session_name}\r\nc=IN IP4 127.0.0.1\r\nt={t_line}\r\nm=video {dst_port} RTP/AVP 96\r\na=recvonly\r\na=rtpmap:96 PS/90000\r\ny={ssrc}\r\n"
        );
        let pkt = format!(
            "INVITE sip:{mapped_code}@{worker_addr} SIP/2.0\r\nVia: SIP/2.0/UDP {from_addr};branch=z9hG4bK{call_id}\r\nFrom: <sip:{server_id}@{server_domain}>;tag=ft-{call_id}\r\nTo: <sip:{mapped_code}@{server_domain}>\r\nCall-ID: {call_id}\r\nCSeq: 1 INVITE\r\nContact: <sip:{server_id}@{from_addr}>\r\nContent-Type: APPLICATION/SDP\r\nContent-Length: {}\r\n\r\n{sdp}",
            sdp.len()
        );
        async move {
            sock.send_to(pkt.as_bytes(), worker_addr).await.unwrap();
        }
    };

    send_invite(
        p1_sock.clone(),
        p1_addr,
        w1,
        "11000000002000000001",
        "1100000000",
        code_p1,
        "live-p1",
        "0100000001",
        41000,
        "Play",
        "0 0",
    )
    .await;
    send_invite(
        p2_sock.clone(),
        p2_addr,
        w2,
        "31000000002000000001",
        "3100000000",
        code_p2,
        "live-p2",
        "0200000002",
        42000,
        "Play",
        "0 0",
    )
    .await;

    let mut p1_200 = String::new();
    for _ in 0..8 {
        if let Ok(Some((_, m))) =
            tokio::time::timeout(std::time::Duration::from_secs(2), p1_rx.recv()).await
            && m.starts_with("SIP/2.0 200")
        {
            p1_200 = m;
            break;
        }
    }
    assert!(p1_200.contains("y=0100000001"), "{p1_200}");

    let mut p2_200 = String::new();
    for _ in 0..8 {
        if let Ok(Some((_, m))) =
            tokio::time::timeout(std::time::Duration::from_secs(2), p2_rx.recv()).await
            && m.starts_with("SIP/2.0 200")
        {
            p2_200 = m;
            break;
        }
    }
    // Gatekeeper mode must rewrite SDP c=IN IP4 to gatekeeper_ip!
    assert!(p2_200.contains("c=IN IP4 192.168.88.10"), "{p2_200}");

    // Confirm ZLM startSendRtp was called twice on the EXACT SAME local_stream, and Parent 2 passed fixed src_port in [31000,31010]!
    let mut send_calls = Vec::new();
    for _ in 0..4 {
        if let Ok(Some((m, body))) =
            tokio::time::timeout(std::time::Duration::from_millis(500), zlm_rx.recv()).await
            && m == "startSendRtp"
        {
            send_calls.push(body);
        }
    }
    assert_eq!(send_calls.len(), 2, "{send_calls:?}");
    assert!(
        send_calls
            .iter()
            .all(|b| b.contains(&format!("stream={local_stream}"))),
        "{send_calls:?}"
    );
    assert!(
        send_calls.iter().any(|b| b.contains("src_port=3100")),
        "gatekeeper must pass fixed src_port: {send_calls:?}"
    );

    // Parent 1 sends BYE -> stops ONLY Parent 1's push, Parent 2 remains active & local source remains pinned!
    let bye1 = format!(
        "BYE sip:{code_p1}@{w1} SIP/2.0\r\nVia: SIP/2.0/UDP {p1_addr};branch=z9hG4bKbye1\r\nFrom: <sip:11000000002000000001@1100000000>;tag=ft-live-p1\r\nTo: <sip:{code_p1}@1100000000>;tag=wvp\r\nCall-ID: live-p1\r\nCSeq: 2 BYE\r\nContent-Length: 0\r\n\r\n"
    );
    p1_sock.send_to(bye1.as_bytes(), w1).await.unwrap();
    let (m_stop, b_stop) = tokio::time::timeout(std::time::Duration::from_secs(2), zlm_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(m_stop, "stopSendRtp");
    assert!(b_stop.contains("ssrc=0100000001"), "{b_stop}");
    assert!(
        a.live.is_pinned_for_test(ch_id, live::Profile::Main).await,
        "Parent 2 pin must keep local source alive!"
    );

    // 8. Parent 1 sends Playback INVITE + SIP INFO (MANSRTSP Scale: 2.0) -> forwarded to downstream camera!
    send_invite(
        p1_sock.clone(),
        p1_addr,
        w1,
        "11000000002000000001",
        "1100000000",
        code_p1,
        "pb-p1",
        "1100000009",
        43000,
        "Playback",
        "1766620800 1766624400",
    )
    .await;
    let mut pb_200 = false;
    for _ in 0..8 {
        if let Ok(Some((_, m))) =
            tokio::time::timeout(std::time::Duration::from_secs(2), p1_rx.recv()).await
            && m.starts_with("SIP/2.0 200")
            && m.contains("s=Playback")
        {
            pb_200 = true;
            break;
        }
    }
    assert!(pb_200, "parent playback INVITE must succeed");

    let mansrtsp = "PLAY MANSRTSP/1.0\r\nCSeq: 2\r\nScale: 2.0\r\nRange: npt=60-\r\n\r\n";
    let info_pkt = format!(
        "INFO sip:{code_p1}@{w1} SIP/2.0\r\nVia: SIP/2.0/UDP {p1_addr};branch=z9hG4bKinfo1\r\nFrom: <sip:11000000002000000001@1100000000>;tag=ft-pb-p1\r\nTo: <sip:{code_p1}@1100000000>;tag=wvp\r\nCall-ID: pb-p1\r\nCSeq: 2 INFO\r\nContent-Type: Application/MANSRTSP\r\nContent-Length: {}\r\n\r\n{mansrtsp}",
        mansrtsp.len()
    );
    p1_sock.send_to(info_pkt.as_bytes(), w1).await.unwrap();
    let down_info = tokio::time::timeout(std::time::Duration::from_secs(2), down_info_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        down_info.contains("Scale: 2.0") && down_info.contains("Range: npt=60-"),
        "{down_info}"
    );

    // 9. Parent 1 sends PTZ DeviceControl -> forwarded to downstream camera with local ch_code!
    let ptz_xml = format!(
        "<?xml version=\"1.0\"?>\r\n<Control><CmdType>DeviceControl</CmdType><SN>901</SN><DeviceID>{code_p1}</DeviceID><PTZCmd>A50F0101200000D6</PTZCmd></Control>"
    );
    let ptz_pkt = format!(
        "MESSAGE sip:34020000002000000001@{w1} SIP/2.0\r\nVia: SIP/2.0/UDP {p1_addr};branch=z9hG4bKptz1\r\nFrom: <sip:11000000002000000001@1100000000>;tag=p1ptz\r\nTo: <sip:34020000002000000001@3402000000>\r\nCall-ID: ptz-1@p1\r\nCSeq: 1 MESSAGE\r\nContent-Type: Application/MANSCDP+xml\r\nContent-Length: {}\r\n\r\n{ptz_xml}",
        ptz_xml.len()
    );
    p1_sock.send_to(ptz_pkt.as_bytes(), w1).await.unwrap();
    let down_ptz = tokio::time::timeout(std::time::Duration::from_secs(2), down_ptz_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        down_ptz.contains("A50F0101200000D6") && down_ptz.contains(ch_code),
        "{down_ptz}"
    );

    // 10. Reconnect recovery: trigger reconnect -> re-registers and stays online.
    let before_regs = p1_regs.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        call(
            &a,
            "cascade/platforms/plat-bj/reconnect",
            &admin,
            Some(json!({}))
        )
        .await
        .status(),
        202
    );
    for _ in 0..30 {
        if p1_regs.load(std::sync::atomic::Ordering::SeqCst) > before_regs {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(p1_regs.load(std::sync::atomic::Ordering::SeqCst) > before_regs);

    // Cleanup spawned tasks cleanly.
    a.cascade.shutdown_all().await;
    p1_task.abort();
    p2_task.abort();
    dev_task.abort();
    pump_tx.abort();
    pump_rx.abort();
    zlm_srv.abort();
}

#[tokio::test]
async fn t12_prometheus_metrics_and_tracing_correlation_redaction() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/t12.db?mode=rwc", dir.path().display());
    let a = init(&url).await.unwrap();

    // Seed 2 devices (1 online via presence) + 1 media node with RTP headroom + 1 active live source.
    wvp_storage::db::query("INSERT INTO devices(id,name) VALUES('34020000001320000001','东门'),('34020000001320000002','西门')")
        .execute(&a.db)
        .await
        .unwrap();
    wvp_storage::db::query(
        "INSERT INTO media_nodes(id,name,url,secret,allow_plain_http,rtp_port_min,rtp_port_max,rtp_ports_used,enabled,status) VALUES('m1','节点1','http://127.0.0.1:8080','s1',1,30000,30100,10,1,'online')",
    )
    .execute(&a.db)
    .await
    .unwrap();

    let (tx, _rx) = tokio::sync::mpsc::channel(4);
    a.presence.write().await.seed_udp_device_for_test(
        "34020000001320000001",
        "127.0.0.1:15060".parse().unwrap(),
        "127.0.0.1:5060".parse().unwrap(),
        "34020000002000000001",
        "3402000000",
        tx,
    );

    // Record SIP transaction metrics & record write error metric.
    a.metrics.record_sip_tx(true, 18);
    a.metrics.record_sip_tx(false, 42);
    a.metrics.record_write_error();

    let login = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Test-only-credential","setup":true})),
    )
    .await;
    assert_eq!(login.status(), 204);
    // Correlation x-request-id header must be present on /api/v1 responses.
    assert!(
        login.headers().contains_key("x-request-id"),
        "expected x-request-id correlation header"
    );

    // Scrape /metrics in Prometheus text exposition format.
    let req = Request::builder()
        .method("GET")
        .uri("/metrics")
        .header("host", "127.0.0.1:18080")
        .body(Body::empty())
        .unwrap();
    let res = router(a.clone()).oneshot(req).await.unwrap();
    assert_eq!(res.status(), 200);
    assert!(
        res.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/plain")
    );
    let body = String::from_utf8(
        axum::body::to_bytes(res.into_body(), 16384)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(body.contains("wvp_devices_total 2"), "{body}");
    assert!(body.contains("wvp_devices_online 1"), "{body}");
    assert!(body.contains("wvp_device_online_ratio 0.5"), "{body}");
    assert!(body.contains("wvp_sip_transactions_total 2"), "{body}");
    assert!(
        body.contains("wvp_sip_transactions_success_total 1"),
        "{body}"
    );
    assert!(
        body.contains("wvp_sip_transaction_duration_ms_sum 60"),
        "{body}"
    );
    assert!(body.contains("wvp_rtp_ports_free 91"), "{body}");
    assert!(body.contains("wvp_live_sources_active 0"), "{body}");
    assert!(body.contains("wvp_live_viewers_active 0"), "{body}");
    assert!(body.contains("wvp_record_write_errors_total 1"), "{body}");

    // Sensitive redaction helper must scrub passwords, tokens, and RTSP credentials.
    let scrubbed = wvp_core::obs::redact_sensitive(
        "url=rtsp://admin:SuperSecret@10.0.0.1/cam token=abc123456 password=my_pw",
    );
    assert!(!scrubbed.contains("SuperSecret"), "{scrubbed}");
    assert!(!scrubbed.contains("abc123456"), "{scrubbed}");
    assert!(!scrubbed.contains("my_pw"), "{scrubbed}");
}

#[tokio::test]
async fn t14_s3_sigv4_upload_retry_proxy_range_and_remote_expiry_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let rec_root = dir.path().join("records");
    std::fs::create_dir_all(&rec_root).unwrap();
    let url = format!("sqlite://{}/t14.db?mode=rwc", dir.path().display());
    let mut a = init(&url).await.unwrap();
    let hook_key = "s".repeat(32);
    a.hook = Some((hook_key.clone(), "node-t14".into()));

    let login = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Test-only-credential","setup":true})),
    )
    .await;
    assert_eq!(login.status(), 204);
    let admin = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let admin_tok = admin.strip_prefix("wvp=").unwrap().to_owned();

    wvp_storage::db::query("INSERT INTO devices(id,name) VALUES('34020000001320000001','东门')")
        .execute(&a.db)
        .await
        .unwrap();
    wvp_storage::db::query(
        "INSERT INTO channels(channel_id,device_id,code,name,parent,status,revision) VALUES('ch-s3-1','34020000001320000001','34020000001320000101','东门主摄','34020000001320000001','ON',1)",
    )
    .execute(&a.db)
    .await
    .unwrap();

    // Local mock S3/MinIO server verifying SigV4 Authorization header, failing 1st PUT to exercise retry,
    // supporting Range GET 206, and recording DELETE.
    let s3_store: std::sync::Arc<tokio::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>> =
        Default::default();
    let put_attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let deleted_keys: std::sync::Arc<tokio::sync::Mutex<Vec<String>>> = Default::default();
    let s3_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s3_addr = s3_listener.local_addr().unwrap();

    let st_put = s3_store.clone();
    let st_get = s3_store.clone();
    let st_del = s3_store.clone();
    let del_log = deleted_keys.clone();
    let pa = put_attempts.clone();
    let mock_s3 = Router::new().route(
        "/{bucket}/{*key}",
        axum::routing::put(
            move |axum::extract::Path((bucket, key)): axum::extract::Path<(String, String)>,
                  headers: HeaderMap,
                  body: axum::body::Bytes| {
                let st_put = st_put.clone();
                let pa = pa.clone();
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    let amz_date = headers
                        .get("x-amz-date")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    let payload_hash = headers
                        .get("x-amz-content-sha256")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if !auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIAWVP/")
                        || amz_date.len() != 16
                        || payload_hash.len() != 64
                    {
                        return Code::FORBIDDEN;
                    }
                    let ok_sig = s3_archive::verify_sigv4(
                        "PUT",
                        &format!("/{bucket}/{key}"),
                        "",
                        &s3_addr.to_string(),
                        "us-east-1",
                        "AKIAWVP",
                        "SECRETWVPKEY",
                        amz_date,
                        &body,
                        auth,
                    );
                    if !ok_sig {
                        return Code::FORBIDDEN;
                    }
                    let attempt = pa.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if attempt == 0 {
                        // Fail first PUT to verify backoff retry!
                        return Code::SERVICE_UNAVAILABLE;
                    }
                    st_put
                        .lock()
                        .await
                        .insert(format!("{bucket}/{key}"), body.to_vec());
                    Code::OK
                }
            },
        )
        .get(
            move |axum::extract::Path((bucket, key)): axum::extract::Path<(String, String)>,
                  headers: HeaderMap| {
                let st_get = st_get.clone();
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if !auth.starts_with("AWS4-HMAC-SHA256 ") {
                        return axum::http::Response::builder()
                            .status(Code::FORBIDDEN)
                            .body(Body::empty())
                            .unwrap();
                    }
                    let map = st_get.lock().await;
                    let Some(data) = map.get(&format!("{bucket}/{key}")) else {
                        return axum::http::Response::builder()
                            .status(Code::NOT_FOUND)
                            .body(Body::empty())
                            .unwrap();
                    };
                    if let Some(range) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
                        && let Some(spec) = range.strip_prefix("bytes=")
                        && let Some((s, e)) = spec.split_once('-')
                        && let (Ok(start), Ok(end)) = (s.parse::<usize>(), e.parse::<usize>())
                        && start <= end
                        && end < data.len()
                    {
                        let slice = data[start..=end].to_vec();
                        return axum::http::Response::builder()
                            .status(Code::PARTIAL_CONTENT)
                            .header(header::CONTENT_TYPE, "video/mp4")
                            .header(
                                header::CONTENT_RANGE,
                                format!("bytes {start}-{end}/{}", data.len()),
                            )
                            .body(Body::from(slice))
                            .unwrap();
                    }
                    axum::http::Response::builder()
                        .status(Code::OK)
                        .header(header::CONTENT_TYPE, "video/mp4")
                        .body(Body::from(data.clone()))
                        .unwrap()
                }
            },
        )
        .delete(
            move |axum::extract::Path((bucket, key)): axum::extract::Path<(String, String)>,
                  headers: HeaderMap| {
                let st_del = st_del.clone();
                let del_log = del_log.clone();
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if !auth.starts_with("AWS4-HMAC-SHA256 ") {
                        return Code::FORBIDDEN;
                    }
                    let full = format!("{bucket}/{key}");
                    st_del.lock().await.remove(&full);
                    del_log.lock().await.push(full);
                    Code::NO_CONTENT
                }
            },
        ),
    );
    let s3_srv = tokio::spawn(async move { axum::serve(s3_listener, mock_s3).await.unwrap() });

    let media_l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let media = zlm::Media::local(media_l.local_addr().unwrap());
    a.cloud_record
        .configure_for_test(rec_root.clone(), 1024 * 1024)
        .await;
    let (_, stream) = a
        .live
        .seed_ready_for_test("ch-s3-1", &admin_tok, "admin", media)
        .await;

    // 1. Configure S3/MinIO archiving via REST API (secret masked on GET).
    assert_eq!(
        call(
            &a,
            "cloud-records/s3/config",
            &admin,
            Some(json!({
                "enabled": true,
                "endpoint": format!("http://{s3_addr}"),
                "region": "us-east-1",
                "bucket": "wvp-records",
                "access_key": "AKIAWVP",
                "secret_key": "SECRETWVPKEY",
                "prefix": "archive/",
                "path_style": true,
                "allow_plain_http": true,
                "delete_local_after_upload": true,
                "remote_retention_days": 7
            })),
        )
        .await
        .status(),
        200
    );
    let cfg_txt = String::from_utf8(
        axum::body::to_bytes(
            call(&a, "cloud-records/s3/config", &admin, None)
                .await
                .into_body(),
            4096,
        )
        .await
        .unwrap()
        .to_vec(),
    )
    .unwrap();
    assert!(!cfg_txt.contains("SECRETWVPKEY"), "{cfg_txt}");

    // 2. Write two MP4 files (one fresh, one expired 15 days ago) and ingest via on_record_mp4 hook.
    let fresh_path = rec_root.join("fresh.mp4");
    let expired_path = rec_root.join("expired.mp4");
    let fresh_bytes = b"MP4-S3-ARCHIVE-PAYLOAD-0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    std::fs::write(&fresh_path, fresh_bytes).unwrap();
    std::fs::write(&expired_path, b"OLD-EXPIRED-MP4-CONTENT").unwrap();
    let now_sec = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;

    for (fname, fpath, sz, st) in [
        ("fresh.mp4", &fresh_path, fresh_bytes.len(), now_sec - 120),
        ("expired.mp4", &expired_path, 23usize, now_sec - 15 * 86_400),
    ] {
        let req = Request::builder()
            .method("POST")
            .uri("/hooks/zlm/on_record_mp4")
            .header("content-type", "application/json")
            .header("x-wvp-hook", &hook_key)
            .body(Body::from(
                json!({
                    "mediaServerId": "node-t14",
                    "app": "rtp",
                    "vhost": "__defaultVhost__",
                    "stream": stream,
                    "file_name": fname,
                    "file_path": fpath.to_string_lossy(),
                    "file_size": sz,
                    "start_time": st,
                    "time_len": 60
                })
                .to_string(),
            ))
            .unwrap();
        assert_eq!(router(a.clone()).oneshot(req).await.unwrap().status(), 200);
    }

    // 3. First sync: 1st PUT fails with 503 (queued for retry), 2nd PUT succeeds!
    let sync1: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            call(
                &a,
                "cloud-records/s3/sync",
                &admin,
                Some(json!({"force": true})),
            )
            .await
            .into_body(),
            4096,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(sync1["failed"], 1, "{sync1}");
    assert_eq!(sync1["uploaded"], 1, "{sync1}");

    // 4. Second forced sync: retries failed job -> uploads cleanly, deletes local file, AND remote cleanup deletes expired object!
    let sync2: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            call(
                &a,
                "cloud-records/s3/sync",
                &admin,
                Some(json!({"force": true})),
            )
            .await
            .into_body(),
            4096,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(sync2["uploaded"], 1, "{sync2}");
    assert!(
        sync2["remote_deleted"].as_u64().unwrap() >= 1 || !deleted_keys.lock().await.is_empty(),
        "{sync2}"
    );
    assert!(
        !fresh_path.exists(),
        "local file must be deleted when delete_local_after_upload=true"
    );
    assert!(
        !deleted_keys.lock().await.is_empty(),
        "expired S3 object must be deleted via SigV4 DELETE"
    );

    // 5. Proxy Range 206 playback of the remaining S3-archived fresh.mp4!
    let list: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            call(&a, "cloud-records?channel_id=ch-s3-1", &admin, None)
                .await
                .into_body(),
            8192,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list[0]["storage_kind"], "s3");
    let rec_id = list[0]["id"].as_str().unwrap().to_owned();

    let range_req = Request::builder()
        .method("GET")
        .uri(format!("/api/v1/cloud-records/{rec_id}/file"))
        .header("host", "127.0.0.1:18080")
        .header("cookie", &admin)
        .header("range", "bytes=0-13")
        .body(Body::empty())
        .unwrap();
    let range_res = router(a.clone()).oneshot(range_req).await.unwrap();
    assert_eq!(range_res.status(), 206);
    assert_eq!(
        range_res.headers()["content-range"].to_str().unwrap(),
        format!("bytes 0-13/{}", fresh_bytes.len())
    );
    let part = axum::body::to_bytes(range_res.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(&part[..], b"MP4-S3-ARCHIVE");

    s3_srv.abort();
}

#[tokio::test]
async fn t15_jt808_1078_register_location_alarm_live_playback_and_cascade_gb() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use wvp_adapter_jt808 as jt;

    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/t15.db?mode=rwc", dir.path().display());
    let a = init(&url).await.unwrap();

    let login = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Test-only-credential","setup":true})),
    )
    .await;
    assert_eq!(login.status(), 204);
    let admin = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    // Mock ZLM supporting openRtpServer / isMediaOnline / closeRtpServer.
    let zlm_l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let media = zlm::Media::local(zlm_l.local_addr().unwrap());
    let (zlm_tx, mut zlm_rx) = tokio::sync::mpsc::channel::<String>(16);
    let mock_zlm = Router::new().route(
        "/index/api/{method}",
        post(
            move |axum::extract::Path(method): axum::extract::Path<String>| {
                let zlm_tx = zlm_tx.clone();
                async move {
                    let _ = zlm_tx.send(method.clone()).await;
                    Json(match method.as_str() {
                        "openRtpServer" => json!({"code":0,"port":35002}),
                        "isMediaOnline" => json!({"code":0,"online":true}),
                        _ => json!({"code":0}),
                    })
                }
            },
        ),
    );
    let zlm_srv = tokio::spawn(async move { axum::serve(zlm_l, mock_zlm).await.unwrap() });
    a.jt808.configure_for_test(media).await;

    // Start embedded JT/T 808 TCP + 1078 media TCP gateway on ephemeral loopback ports.
    let (jt808_addr, jt1078_addr) = a
        .jt808
        .start_listeners(&a, "127.0.0.1:0", "127.0.0.1:0")
        .await
        .unwrap();

    // 1. Simulated JT/T 808-2019 vehicle terminal connects, registers (0x0100 -> 0x8100), authenticates (0x0102 -> 0x8001).
    let mut term = tokio::net::TcpStream::connect(jt808_addr).await.unwrap();
    let phone = "00000000013800138001";
    let reg_pkt = jt::encode_packet(&jt::Packet {
        msg_id: jt::MSG_REGISTER,
        version_2019: true,
        phone: phone.into(),
        seq: 1,
        body: jt::encode_register_for_sim(11, 100, 1, "京A88888", true),
    });
    term.write_all(&reg_pkt).await.unwrap();
    let mut rbuf = Vec::new();
    let mut tmp = [0u8; 1024];
    let n = term.read(&mut tmp).await.unwrap();
    rbuf.extend_from_slice(&tmp[..n]);
    let reg_resp = jt::decode_packet(&jt::extract_frame(&mut rbuf).unwrap()).unwrap();
    assert_eq!(reg_resp.msg_id, jt::MSG_REGISTER_RESP);
    assert_eq!(reg_resp.body[2], 0); // success
    let auth_code = String::from_utf8(reg_resp.body[3..].to_vec()).unwrap();
    assert!(!auth_code.is_empty());

    let auth_pkt = jt::encode_packet(&jt::Packet {
        msg_id: jt::MSG_AUTH,
        version_2019: true,
        phone: phone.into(),
        seq: 2,
        body: auth_code.into_bytes(),
    });
    term.write_all(&auth_pkt).await.unwrap();
    let n = term.read(&mut tmp).await.unwrap();
    rbuf.extend_from_slice(&tmp[..n]);
    let auth_ack = jt::decode_packet(&jt::extract_frame(&mut rbuf).unwrap()).unwrap();
    assert_eq!(auth_ack.msg_id, jt::MSG_PLAT_GENERAL_ACK);
    assert_eq!(auth_ack.body[4], 0);

    // 2. Send Heartbeat (0x0002) and Location+Alarm (0x0200).
    let hb = jt::encode_packet(&jt::Packet {
        msg_id: jt::MSG_HEARTBEAT,
        version_2019: true,
        phone: phone.into(),
        seq: 3,
        body: Vec::new(),
    });
    term.write_all(&hb).await.unwrap();
    let n = term.read(&mut tmp).await.unwrap();
    rbuf.extend_from_slice(&tmp[..n]);
    assert_eq!(
        jt::decode_packet(&jt::extract_frame(&mut rbuf).unwrap())
            .unwrap()
            .msg_id,
        jt::MSG_PLAT_GENERAL_ACK
    );

    let loc_pkt = jt::encode_packet(&jt::Packet {
        msg_id: jt::MSG_LOCATION,
        version_2019: true,
        phone: phone.into(),
        seq: 4,
        body: jt::encode_location(
            &jt::LocationReport {
                alarm_flags: 1, // emergency alarm bit
                status_flags: 2,
                latitude: 39.90923,
                longitude: 116.397428,
                altitude: 50.0,
                speed_kmh: 62.5,
                direction: 180.0,
                recorded_at: "2026-12-25T11:00:00".into(),
            },
            "261225110000",
        ),
    });
    term.write_all(&loc_pkt).await.unwrap();
    let n = term.read(&mut tmp).await.unwrap();
    rbuf.extend_from_slice(&tmp[..n]);
    assert_eq!(
        jt::decode_packet(&jt::extract_frame(&mut rbuf).unwrap())
            .unwrap()
            .msg_id,
        jt::MSG_PLAT_GENERAL_ACK
    );

    // Verify terminal appears in /api/v1/jt808/terminals and unified channels in /api/v1/channels.
    let terms: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            call(&a, "jt808/terminals", &admin, None).await.into_body(),
            8192,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(terms.as_array().unwrap().len(), 1);
    assert_eq!(terms[0]["status"], "online");
    assert_eq!(terms[0]["plate_no"], "京A88888");
    let term_id = terms[0]["id"].as_str().unwrap().to_owned();
    let gb_dev_id = terms[0]["gb_device_id"].as_str().unwrap().to_owned();

    // Verify GPS track persisted for map & alarm persisted for alarm center!
    let tracks: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            call(
                &a,
                &format!("map/tracks?device_id={gb_dev_id}"),
                &admin,
                None,
            )
            .await
            .into_body(),
            4096,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(tracks.as_array().unwrap().len(), 1);
    let alarms: Value = serde_json::from_slice(
        &axum::body::to_bytes(call(&a, "alarms", &admin, None).await.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(alarms.as_array().unwrap().len(), 1);

    let chs: Value = serde_json::from_slice(
        &axum::body::to_bytes(call(&a, "channels", &admin, None).await.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    let ch1 = chs
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["source_type"] == "jt808")
        .unwrap();
    let ch_id = ch1["id"].as_str().unwrap().to_owned();

    // 3. Start unified live preview on the JT/T 808 channel -> terminal receives 0x9101 and streams 1078 RTP!
    let live_res = call(
        &a,
        "live-sessions",
        &admin,
        Some(json!({"channel_id": ch_id})),
    )
    .await;
    assert_eq!(live_res.status(), 200);
    let n = tokio::time::timeout(std::time::Duration::from_secs(2), term.read(&mut tmp))
        .await
        .unwrap()
        .unwrap();
    rbuf.extend_from_slice(&tmp[..n]);
    let cmd_9101 = jt::decode_packet(&jt::extract_frame(&mut rbuf).unwrap()).unwrap();
    assert_eq!(cmd_9101.msg_id, jt::MSG_LIVE_AV_REQ);

    // Connect to JT/T 1078 TCP ingress and send an H.264 keyframe packet!
    let mut media_conn = tokio::net::TcpStream::connect(jt1078_addr).await.unwrap();
    let rtp_frame = jt::rtp1078::encode_video_packet(
        &phone[phone.len() - 12..],
        1,
        98,
        1,
        true,
        1000,
        &[0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1e],
    );
    media_conn.write_all(&rtp_frame).await.unwrap();
    let mut saw_open = false;
    for _ in 0..4 {
        if let Ok(Some(m)) =
            tokio::time::timeout(std::time::Duration::from_secs(1), zlm_rx.recv()).await
            && m == "openRtpServer"
        {
            saw_open = true;
            break;
        }
    }
    assert!(saw_open, "JT808 live start must allocate ZLM RTP server");

    // 4. Query historical records (0x9205 -> 0x1205) and trigger playback (0x9201) + file upload (0x9206).
    let a_bg = a.clone();
    let admin_bg = admin.clone();
    let tid_bg = term_id.clone();
    let q_task = tokio::spawn(async move {
        call(
            &a_bg,
            &format!("jt808/terminals/{tid_bg}/records/query"),
            &admin_bg,
            Some(json!({"channel":1,"start_time":"2026-12-25T08:00:00","end_time":"2026-12-25T12:00:00"})),
        )
        .await
    });
    let n = tokio::time::timeout(std::time::Duration::from_secs(2), term.read(&mut tmp))
        .await
        .unwrap()
        .unwrap();
    rbuf.extend_from_slice(&tmp[..n]);
    let cmd_9205 = jt::decode_packet(&jt::extract_frame(&mut rbuf).unwrap()).unwrap();
    assert_eq!(cmd_9205.msg_id, jt::MSG_QUERY_RESOURCES);
    let resp_1205 = jt::encode_packet(&jt::Packet {
        msg_id: jt::MSG_RESOURCE_RESP,
        version_2019: true,
        phone: phone.into(),
        seq: 5,
        body: jt::encode_resource_resp(
            cmd_9205.seq,
            &[jt::ResourceItem {
                channel: 1,
                start_time: "2026-12-25T09:00:00".into(),
                end_time: "2026-12-25T09:30:00".into(),
                alarm_flags: 0,
                media_type: 0,
                stream_type: 1,
                storage_type: 1,
                file_size: 10_485_760,
            }],
        ),
    });
    term.write_all(&resp_1205).await.unwrap();
    let q_res = q_task.await.unwrap();
    assert_eq!(q_res.status(), 200);
    let q_json: Value =
        serde_json::from_slice(&axum::body::to_bytes(q_res.into_body(), 4096).await.unwrap())
            .unwrap();
    assert_eq!(q_json["items"].as_array().unwrap().len(), 1);

    // Historical playback instruction 0x9201.
    assert_eq!(
        call(
            &a,
            &format!("jt808/terminals/{term_id}/playback/start"),
            &admin,
            Some(json!({"channel":1,"start_time":"2026-12-25T09:00:00","end_time":"2026-12-25T09:30:00"})),
        )
        .await
        .status(),
        200
    );
    let n = tokio::time::timeout(std::time::Duration::from_secs(2), term.read(&mut tmp))
        .await
        .unwrap()
        .unwrap();
    rbuf.extend_from_slice(&tmp[..n]);
    let cmd_9201 = jt::decode_packet(&jt::extract_frame(&mut rbuf).unwrap()).unwrap();
    assert_eq!(cmd_9201.msg_id, jt::MSG_PLAYBACK_REQ);

    // 5. GB28181 Cascade binding works seamlessly with JT808 channel_id!
    assert_eq!(
        call(
            &a,
            "cascade/platforms",
            &admin,
            Some(json!({
                "id": "plat-jt",
                "name": "交通部级联",
                "server_id": "11000000002000000009",
                "server_domain": "1100000000",
                "server_ip": "127.0.0.1",
                "server_port": 5999,
                "local_id": "34020000002000000001",
                "local_domain": "3402000000",
                "password": "pw",
                "enabled": false
            })),
        )
        .await
        .status(),
        201
    );
    assert_eq!(
        call(
            &a,
            "cascade/platforms/plat-jt/channels",
            &admin,
            Some(json!({"items":[{"channel_id": ch_id, "mapped_code": "11000000001320008081", "mapped_name": "京A88888-CH1"}]})),
        )
        .await
        .status(),
        200
    );

    zlm_srv.abort();
}

#[tokio::test]
async fn compat_wvp_end_to_end_rbac_and_leases() {
    use axum::body::to_bytes;

    async fn call_compat(
        app: &Router,
        method: &str,
        uri: &str,
        access_tok: Option<&str>,
        body: Option<Value>,
    ) -> (axum::http::StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(uri);
        if let Some(t) = access_tok {
            req = req.header("access-token", t);
        }
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let req = req
            .body(Body::from(body.map(|v| v.to_string()).unwrap_or_default()))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, v)
    }

    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/compat.db?mode=rwc", dir.path().display());
    let a = init(&url).await.unwrap();
    let app = router(a.clone());

    // Bootstrap admin & test fixtures via /api/v1
    let r = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Admin-Password-123","setup":true})),
    )
    .await;
    assert_eq!(r.status(), 204);
    let admin_cookie = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let dev1 = "34020000001320000011";
    let ch1_code = "34020000001320000101";
    let ch2_code = "34020000001320000102";
    assert_eq!(
        call(
            &a,
            "devices",
            &admin_cookie,
            Some(json!({"id": dev1, "name": "NVR-A"}))
        )
        .await
        .status(),
        201
    );
    let r1 = call(
        &a,
        "channels",
        &admin_cookie,
        Some(json!({"device_id": dev1, "code": ch1_code, "name": "门口", "status": "ON"})),
    )
    .await;
    assert_eq!(r1.status(), 201);
    let b1 = to_bytes(r1.into_body(), 4096).await.unwrap();
    let ch1_id = serde_json::from_slice::<Value>(&b1).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let r2 = call(
        &a,
        "channels",
        &admin_cookie,
        Some(json!({"device_id": dev1, "code": ch2_code, "name": "机房", "status": "OFF"})),
    )
    .await;
    assert_eq!(r2.status(), 201);
    let b2 = to_bytes(r2.into_body(), 4096).await.unwrap();
    let ch2_id = serde_json::from_slice::<Value>(&b2).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Seed proxy, push, cascade platform, and media node (all secrets must stay masked!)
    assert_eq!(
        call(
            &a,
            "streams/proxies",
            &admin_cookie,
            Some(json!({"name": "门口代理", "url": "rtsp://admin:supersecret@127.0.0.1:8554/live", "enabled": false})),
        )
        .await
        .status(),
        201
    );
    assert_eq!(
        call(
            &a,
            "streams/push",
            &admin_cookie,
            Some(json!({"name": "车载推流", "stream_name": "compat_cam1"})),
        )
        .await
        .status(),
        201
    );
    assert_eq!(
        call(
            &a,
            "cascade/platforms",
            &admin_cookie,
            Some(json!({
                "id": "plat-c1",
                "name": "省厅平台",
                "server_id": "34020000002000000099",
                "server_domain": "3402000000",
                "server_ip": "127.0.0.1",
                "server_port": 5068,
                "local_id": "34020000002000000001",
                "local_domain": "3402000000",
                "password": "cascade-secret-xyz",
                "enabled": false
            })),
        )
        .await
        .status(),
        201
    );
    assert_eq!(
        call(
            &a,
            "media/nodes",
            &admin_cookie,
            Some(json!({
                "id": "zlm-c1",
                "name": "主媒体节点",
                "url": "http://127.0.0.1:8080",
                "secret": "zlm-secret-xyz-999",
                "allow_plain_http": true,
                "rtp_ip": "127.0.0.1",
                "enabled": false
            })),
        )
        .await
        .status(),
        201
    );

    // Create a restricted role allowing ONLY ch1 (device:list + live:play)
    assert_eq!(
        call(
            &a,
            "roles",
            &admin_cookie,
            Some(json!({
                "name": "compat_viewer",
                "description": "仅看ch1",
                "actions": ["device:list", "live:play"],
                "scopes": [ch1_id]
            })),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        call(
            &a,
            "users",
            &admin_cookie,
            Some(json!({
                "username": "viewer1",
                "password": "Viewer-Password-123",
                "roles": ["compat_viewer"]
            })),
        )
        .await
        .status(),
        201
    );

    // Unauthenticated legacy request -> 401 WVP envelope
    let (st, body) = call_compat(
        &app,
        "GET",
        "/api/device/query/devices?page=1&count=10",
        None,
        None,
    )
    .await;
    assert_eq!(st, 401);
    assert_eq!(body["code"], 401);

    // Login via legacy POST without X-WVP CSRF header or Host:127.0.0.1:18080
    let (st, body) = call_compat(
        &app,
        "POST",
        "/api/user/login",
        None,
        Some(json!({"username":"viewer1","password":"Viewer-Password-123"})),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(body["code"], 0);
    let viewer_tok = body["data"]["accessToken"].as_str().unwrap().to_owned();

    // Restricted user sees ONLY ch1 in paginated channel list
    let (st, body) = call_compat(
        &app,
        "GET",
        &format!("/api/device/query/devices/{dev1}/channels?page=1&count=10"),
        Some(&viewer_tok),
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(body["data"]["total"], 1);
    assert_eq!(body["data"]["list"][0]["channelId"], ch1_code);

    // Restricted user trying to play ch2 -> 403 WVP envelope (same-role scope enforced!)
    let (st, body) = call_compat(
        &app,
        "GET",
        &format!("/api/play/start/{dev1}/{ch2_code}"),
        Some(&viewer_tok),
        None,
    )
    .await;
    assert_eq!(st, 403);
    assert_eq!(body["code"], 403);
    let _ = ch2_id;

    // Seed an active stream on ch1 with another viewer (admin) and verify compat play/stop only drops compat viewer
    let mock_media = zlm::Media::from_config(
        "http://127.0.0.1:1",
        "sec",
        true,
        Some(std::net::Ipv4Addr::LOCALHOST),
        zlm::RtpMode::Udp,
        false,
    )
    .unwrap();
    let (_admin_lease, _stream) = a
        .live
        .seed_ready_for_test(&ch1_id, "admin-cookie-owner", "admin", mock_media)
        .await;
    let (st, body) = call_compat(
        &app,
        "GET",
        &format!("/api/play/start/{dev1}/{ch1_code}"),
        Some(&viewer_tok),
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(body["data"]["status"], true);
    assert!(body["data"]["ws_flv"].as_str().unwrap().contains("token="));

    // Stop via legacy route releases only compat viewer's lease, keeping admin's viewer alive
    let (st, _) = call_compat(
        &app,
        "GET",
        &format!("/api/play/stop/{dev1}/{ch1_code}"),
        Some(&viewer_tok),
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(a.live.count_viewers_by_owner("admin-cookie-owner").await, 1);
    assert_eq!(a.live.count_viewers_by_owner(&viewer_tok).await, 0);

    // Admin compat token checks proxy/push/platform/media secret redaction
    let (st, body) = call_compat(
        &app,
        "GET",
        "/api/user/login?username=admin&password=Admin-Password-123",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200);
    let admin_tok = body["data"]["accessToken"].as_str().unwrap().to_owned();

    let (st, proxies) = call_compat(
        &app,
        "GET",
        "/api/proxy/list?page=1&count=15",
        Some(&admin_tok),
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(proxies["data"]["total"], 1);
    assert!(!proxies.to_string().contains("supersecret"));

    let (st, pushes) = call_compat(
        &app,
        "GET",
        "/api/push/list?page=1&count=15",
        Some(&admin_tok),
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(pushes["data"]["total"], 1);

    let (st, plats) = call_compat(
        &app,
        "GET",
        "/api/platform/query/15/1",
        Some(&admin_tok),
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(plats["data"]["total"], 1);
    assert!(!plats.to_string().contains("cascade-secret-xyz"));

    let (st, nodes) = call_compat(
        &app,
        "GET",
        "/api/server/media_server/list",
        Some(&admin_tok),
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(nodes["data"].as_array().unwrap().len(), 1);
    assert!(!nodes.to_string().contains("zlm-secret-xyz-999"));

    // Logout revokes token immediately
    let (st, _) = call_compat(&app, "POST", "/api/user/logout", Some(&viewer_tok), None).await;
    assert_eq!(st, 200);
    let (st, _) = call_compat(
        &app,
        "GET",
        "/api/device/query/devices?page=1&count=10",
        Some(&viewer_tok),
        None,
    )
    .await;
    assert_eq!(st, 401);
}

#[tokio::test]
async fn t17_dual_instance_fencing_forwarding_and_multidialect_parity() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/cluster.db?mode=rwc", dir.path().display());

    let mut node_a = init(&url).await.unwrap();
    let mut node_b = init(&url).await.unwrap();

    // Start node_b HTTP listener on loopback ephemeral port for cross-instance forwarding.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let b_addr = listener.local_addr().unwrap().to_string();
    let cluster_key = "cluster-shared-secret-key-123456";

    node_a.cluster = cluster::ClusterConfig {
        instance_id: "node-a".into(),
        advertise_addr: "127.0.0.1:1".into(),
        cluster_key: Some(cluster_key.into()),
    };
    node_b.cluster = cluster::ClusterConfig {
        instance_id: "node-b".into(),
        advertise_addr: b_addr.clone(),
        cluster_key: Some(cluster_key.into()),
    };

    let b_router = router(node_b.clone());
    let srv_b = tokio::spawn(async move {
        let _ = axum::serve(listener, b_router).await;
    });

    // Bootstrap admin and device
    let r = call(
        &node_a,
        "login",
        "",
        Some(json!({"password":"Cluster-Admin-1234","setup":true})),
    )
    .await;
    assert_eq!(r.status(), 204);
    let admin_cookie = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let dev = "34020000001320000077";
    assert_eq!(
        call(
            &node_a,
            "devices",
            &admin_cookie,
            Some(json!({"id": dev, "name": "ClusterCam"})),
        )
        .await
        .status(),
        201
    );

    let now = cluster::now_epoch();
    // node-a acquires initial lease (epoch 1)
    let l1 = wvp_storage::cluster::acquire_device_lease(
        &node_a.db,
        dev,
        "node-a",
        "127.0.0.1:1",
        60,
        now,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(l1.lease_epoch, 1);

    // node-b takes over ownership (epoch 2, stream_gen 2)
    let l2 = wvp_storage::cluster::force_takeover_device_lease(
        &node_b.db,
        dev,
        "node-b",
        &b_addr,
        60,
        now + 1,
    )
    .await
    .unwrap();
    assert_eq!(l2.lease_epoch, 2);

    // Direct call to node-b with wrong cluster key -> 403
    let bad_req = Request::builder()
        .method("POST")
        .uri("/internal/cluster/forward")
        .header("content-type", "application/json")
        .header(cluster::CLUSTER_KEY_HEADER, "wrong-key")
        .body(Body::from(
            json!({"device_id": dev, "lease_epoch": 2, "command": "status_update", "payload": {"status": "ON"}})
                .to_string(),
        ))
        .unwrap();
    assert_eq!(
        router(node_b.clone())
            .oneshot(bad_req)
            .await
            .unwrap()
            .status(),
        403
    );

    // Direct call to node-b with stale epoch (1) -> 409 Conflict
    let stale_req = Request::builder()
        .method("POST")
        .uri("/internal/cluster/forward")
        .header("content-type", "application/json")
        .header(cluster::CLUSTER_KEY_HEADER, cluster_key)
        .body(Body::from(
            json!({"device_id": dev, "lease_epoch": l1.lease_epoch, "command": "status_update", "payload": {"status": "OFF"}})
                .to_string(),
        ))
        .unwrap();
    assert_eq!(
        router(node_b.clone())
            .oneshot(stale_req)
            .await
            .unwrap()
            .status(),
        409
    );

    // Cross-instance dispatch from node-a forwards to node-b and updates fenced status
    let forwarded = cluster::dispatch_to_owner(
        &node_a,
        dev,
        "status_update",
        json!({"status": "ON", "reason": "node-b-ok"}),
    )
    .await
    .unwrap();
    assert_eq!(forwarded["handled_by"], "node-b");
    assert_eq!(forwarded["lease_epoch"], 2);
    assert_eq!(forwarded["updated"], true);

    let saved: (String, String, i64) = wvp_storage::db::query_as(
        "SELECT device_status,device_reason,lease_epoch FROM devices WHERE id=?",
    )
    .bind(dev)
    .fetch_one(&node_a.db)
    .await
    .unwrap();
    assert_eq!(saved, ("ON".into(), "node-b-ok".into(), 2));

    // /api/v1/cluster/leases lists active lease
    let lr = call(&node_a, "cluster/leases", &admin_cookie, None).await;
    assert_eq!(lr.status(), 200);
    let lb = axum::body::to_bytes(lr.into_body(), 4096).await.unwrap();
    let lv: Value = serde_json::from_slice(&lb).unwrap();
    assert_eq!(lv["instance_id"], "node-a");
    assert_eq!(lv["leases"][0]["owner_instance"], "node-b");
    assert_eq!(lv["leases"][0]["lease_epoch"], 2);

    srv_b.abort();
}

#[tokio::test]
async fn t18_gb2022_negotiation_catalog_ext_manscdp_readback_and_rbac() {
    use tokio::net::UdpSocket;
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/gb2022.db?mode=rwc", dir.path().display());
    let a = init(&url).await.unwrap();

    // Bootstrap admin & device + channel
    let r = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Gb2022-Admin-12345","setup":true})),
    )
    .await;
    assert_eq!(r.status(), 204);
    let admin = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let dev = "34020000001320002022";
    let code = "34020000001320002101";
    assert_eq!(
        call(
            &a,
            "devices",
            &admin,
            Some(json!({"id": dev, "name": "2022IPC"}))
        )
        .await
        .status(),
        201
    );
    let rc = call(
        &a,
        "channels",
        &admin,
        Some(json!({"device_id": dev, "code": code, "name": "超清球机", "status": "ON"})),
    )
    .await;
    assert_eq!(rc.status(), 201);
    let ch_body = axum::body::to_bytes(rc.into_body(), 4096).await.unwrap();
    let ch_id = serde_json::from_slice::<Value>(&ch_body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Seed mock UDP device listening on loopback
    let ipc = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let ipc_addr = ipc.local_addr().unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    a.presence.write().await.seed_udp_device_for_test(
        dev,
        ipc_addr,
        "127.0.0.1:5060".parse().unwrap(),
        "34020000002000000001",
        "3402000000",
        tx,
    );

    // 1. Save encode / OSD / mask / flip / snapshot / precise PTZ
    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/gb2022/encode"),
            &admin,
            Some(json!({
                "main": {"codec": "H.265", "width": 2560, "height": 1440, "fps": 30, "bitrate_kbps": 6144, "gop": 30, "bitrate_mode": "CBR"},
                "sub": {"codec": "H.264", "width": 640, "height": 360, "fps": 15, "bitrate_kbps": 512, "gop": 15, "bitrate_mode": "VBR"}
            })),
        )
        .await
        .status(),
        202
    );
    let (_, p1) = rx.recv().await.unwrap();
    assert!(p1.contains("<VideoParamOpt>"));
    assert!(p1.contains("H.265"));

    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/gb2022/osd"),
            &admin,
            Some(json!({
                "show_time": true,
                "time_pos_x": 16,
                "time_pos_y": 16,
                "items": [{"text": "北门主摄", "pos_x": 50, "pos_y": 80, "enabled": true}]
            })),
        )
        .await
        .status(),
        202
    );
    let (_, p2) = rx.recv().await.unwrap();
    assert!(p2.contains("<OSDConfig>"));
    assert!(p2.contains("北门主摄"));

    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/gb2022/mask"),
            &admin,
            Some(
                json!({"enabled": true, "areas": [{"x": 10, "y": 20, "width": 100, "height": 80}]})
            ),
        )
        .await
        .status(),
        202
    );
    let (_, p3) = rx.recv().await.unwrap();
    assert!(p3.contains("<MaskConfig>"));

    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/gb2022/flip"),
            &admin,
            Some(json!({"mode": "horizontal"})),
        )
        .await
        .status(),
        202
    );
    let (_, p4) = rx.recv().await.unwrap();
    assert!(p4.contains("<ImageFlip><Mode>horizontal</Mode></ImageFlip>"));

    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/gb2022/snapshot"),
            &admin,
            Some(json!({"snap_num": 2, "interval": 1, "upload_url": "http://127.0.0.1:18080/up", "session_id": "s22"})),
        )
        .await
        .status(),
        202
    );
    let (_, p5) = rx.recv().await.unwrap();
    assert!(p5.contains("<SnapShotConfig>"));

    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/gb2022/ptz-precise"),
            &admin,
            Some(json!({"mode": "absolute", "pan": 90.5, "tilt": -10.0, "zoom": 3.5, "speed": 64})),
        )
        .await
        .status(),
        202
    );
    let (_, p6) = rx.recv().await.unwrap();
    assert!(p6.contains("<PTZPreciseCtrl>"));

    // 2. Query read-back and verify stored config via GET /api/v1/channels/{id}/gb2022
    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/gb2022/query"),
            &admin,
            Some(json!({"kind": "ptz_position"}))
        )
        .await
        .status(),
        202
    );
    let (_, pq) = rx.recv().await.unwrap();
    assert!(pq.contains("<CmdType>PTZPosition</CmdType>"));

    // Invalid flip mode rejected with 400
    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/gb2022/flip"),
            &admin,
            Some(json!({"mode": "skew"}))
        )
        .await
        .status(),
        400
    );

    let g = call(&a, &format!("channels/{ch_id}/gb2022"), &admin, None).await;
    assert_eq!(g.status(), 200);
    let gb = axum::body::to_bytes(g.into_body(), 8192).await.unwrap();
    let gv: Value = serde_json::from_slice(&gb).unwrap();
    assert_eq!(gv["encode"]["main"]["codec"], "H.265");
    assert_eq!(gv["flip_mode"], "horizontal");
    assert_eq!(gv["mask"]["enabled"], true);
    assert_eq!(gv["osd"]["items"][0]["text"], "北门主摄");

    // Restricted viewer without device:add cannot write encode config (403)
    assert_eq!(
        call(
            &a,
            "roles",
            &admin,
            Some(json!({"name": "ro22", "description": "ro", "actions": ["device:list"], "scopes": [ch_id]})),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        call(
            &a,
            "users",
            &admin,
            Some(json!({"username": "rouser", "password": "Ro-Password-12345", "roles": ["ro22"]})),
        )
        .await
        .status(),
        201
    );
    let lr = call(
        &a,
        "login",
        "",
        Some(json!({"username": "rouser", "password": "Ro-Password-12345"})),
    )
    .await;
    let ro_cookie = lr.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    assert_eq!(
        call(&a, &format!("channels/{ch_id}/gb2022"), &ro_cookie, None)
            .await
            .status(),
        200
    );
    assert_eq!(
        call(
            &a,
            &format!("channels/{ch_id}/gb2022/flip"),
            &ro_cookie,
            Some(json!({"mode": "none"}))
        )
        .await
        .status(),
        403
    );
}

#[tokio::test]
async fn t19_gb2022_ops_upgrade_sd_config_and_reverse_keyframe_playback() {
    use tokio::net::UdpSocket;
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/gb2022_ops.db?mode=rwc", dir.path().display());
    let a = init(&url).await.unwrap();

    let r = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Gb2022-Ops-Admin-12","setup":true})),
    )
    .await;
    assert_eq!(r.status(), 204);
    let admin = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let dev = "34020000001320002029";
    assert_eq!(
        call(
            &a,
            "devices",
            &admin,
            Some(json!({"id": dev, "name": "OpsIPC"}))
        )
        .await
        .status(),
        201
    );

    let ipc = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let ipc_addr = ipc.local_addr().unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    a.presence.write().await.seed_udp_device_for_test(
        dev,
        ipc_addr,
        "127.0.0.1:5060".parse().unwrap(),
        "34020000002000000001",
        "3402000000",
        tx,
    );

    // 1. SmartTrack + SD format + DeviceUpgrade + DeviceRecord + DeviceAlarm + Query
    assert_eq!(
        call(
            &a,
            &format!("devices/{dev}/gb2022-ops/smart-track"),
            &admin,
            Some(json!({"mode": "auto", "duration_secs": 120, "target_id": "car-1"})),
        )
        .await
        .status(),
        202
    );
    assert!(rx.recv().await.unwrap().1.contains("<SmartTrack>"));

    assert_eq!(
        call(
            &a,
            &format!("devices/{dev}/gb2022-ops/sd-manage"),
            &admin,
            Some(json!({"slot": 1, "action": "format"})),
        )
        .await
        .status(),
        202
    );
    assert!(rx.recv().await.unwrap().1.contains("<SDCardCmd>"));

    assert_eq!(
        call(
            &a,
            &format!("devices/{dev}/gb2022-ops/upgrade"),
            &admin,
            Some(json!({"firmware_version": "V6.0.1", "url": "https://ota.local/v6.bin", "checksum": "deadbeef"})),
        )
        .await
        .status(),
        202
    );
    assert!(rx.recv().await.unwrap().1.contains("<DeviceUpgrade>"));

    assert_eq!(
        call(
            &a,
            &format!("devices/{dev}/gb2022-ops/record-config"),
            &admin,
            Some(json!({"enabled": true, "stream_type": "main", "pre_record_secs": 15, "retention_days": 30, "schedule": "00:00-23:59"})),
        )
        .await
        .status(),
        202
    );
    assert!(rx.recv().await.unwrap().1.contains("<RecordPlanOpt>"));

    assert_eq!(
        call(
            &a,
            &format!("devices/{dev}/gb2022-ops/alarm-config"),
            &admin,
            Some(json!({"enabled": true, "sensitivity": 75, "motion_detect": true, "tamper_detect": true, "io_alarm": false, "interval_secs": 20})),
        )
        .await
        .status(),
        202
    );
    assert!(rx.recv().await.unwrap().1.contains("<AlarmParamOpt>"));

    assert_eq!(
        call(
            &a,
            &format!("devices/{dev}/gb2022-ops/query"),
            &admin,
            Some(json!({"kind": "sd"})),
        )
        .await
        .status(),
        202
    );
    assert!(
        rx.recv()
            .await
            .unwrap()
            .1
            .contains("<ConfigType>SDCardStatus</ConfigType>")
    );

    // 2. GET /gb2022-ops returns persisted configs & upgrade state
    let gr = call(&a, &format!("devices/{dev}/gb2022-ops"), &admin, None).await;
    assert_eq!(gr.status(), 200);
    let gb = axum::body::to_bytes(gr.into_body(), 8192).await.unwrap();
    let gv: Value = serde_json::from_slice(&gb).unwrap();
    assert_eq!(gv["upgrade"]["version"], "V6.0.1");
    assert_eq!(gv["upgrade"]["status"], "queued");
    assert_eq!(gv["smart_track"]["mode"], "auto");
    assert_eq!(gv["device_record"]["retention_days"], 30);
    assert_eq!(gv["device_alarm"]["sensitivity"], 75);

    // 3. Invalid SD action / non-http upgrade URL rejected with 400
    assert_eq!(
        call(
            &a,
            &format!("devices/{dev}/gb2022-ops/sd-manage"),
            &admin,
            Some(json!({"slot": 1, "action": "wipe"})),
        )
        .await
        .status(),
        400
    );
    assert_eq!(
        call(
            &a,
            &format!("devices/{dev}/gb2022-ops/upgrade"),
            &admin,
            Some(json!({"firmware_version": "V6", "url": "ftp://bad/fw.bin"})),
        )
        .await
        .status(),
        400
    );
}

#[tokio::test]
async fn t20_onvif_discover_enroll_live_ptz_imaging_time_and_cascade() {
    use tokio::net::{TcpListener, UdpSocket};

    // 1. Loopback WS-Discovery responder
    let disc_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let disc_addr = disc_sock.local_addr().unwrap();

    // 2. Loopback ONVIF SOAP server
    let soap_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let soap_base = format!("http://{}", soap_listener.local_addr().unwrap());
    let soap_xaddr = format!("{soap_base}/onvif/device_service");
    let soap_xaddr_disc = soap_xaddr.clone();
    let disc_srv = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        if let Ok((n, src)) = disc_sock.recv_from(&mut buf).await
            && std::str::from_utf8(&buf[..n])
                .unwrap_or("")
                .contains("NetworkVideoTransmitter")
        {
            let reply = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://schemas.xmlsoap.org/ws/2005/04/discovery" xmlns:a="http://schemas.xmlsoap.org/ws/2004/08/addressing"><s:Body><d:ProbeMatches><d:ProbeMatch><a:EndpointReference><a:Address>urn:uuid:onvif-e2e-1</a:Address></a:EndpointReference><d:Scopes>onvif://www.onvif.org/name/WestGate</d:Scopes><d:XAddrs>{soap_xaddr_disc}</d:XAddrs></d:ProbeMatch></d:ProbeMatches></s:Body></s:Envelope>"#
            );
            let _ = disc_sock.send_to(reply.as_bytes(), src).await;
        }
    });

    let soap_hits = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
    let hits_c = soap_hits.clone();
    let xaddr_c = soap_xaddr.clone();
    let soap_app = Router::new().route(
        "/onvif/device_service",
        post(move |body: String| {
            let hits = hits_c.clone();
            let ep = xaddr_c.clone();
            async move {
                assert!(body.contains("PasswordDigest"));
                hits.lock().await.push(body.clone());
                if body.contains("GetDeviceInformation") {
                    r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetDeviceInformationResponse><Manufacturer>TestCam</Manufacturer><Model>OV-4K</Model><FirmwareVersion>V3.0</FirmwareVersion><SerialNumber>OV999</SerialNumber><HardwareId>H1</HardwareId></GetDeviceInformationResponse></s:Body></s:Envelope>"#.to_owned()
                } else if body.contains("GetCapabilities") {
                    format!(
                        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetCapabilitiesResponse><Capabilities><Media><XAddr>{ep}</XAddr></Media><PTZ><XAddr>{ep}</XAddr></PTZ><Imaging><XAddr>{ep}</XAddr></Imaging><Extension><Recording><XAddr>{ep}</XAddr></Recording><Replay><XAddr>{ep}</XAddr></Replay></Extension></Capabilities></GetCapabilitiesResponse></s:Body></s:Envelope>"#
                    )
                } else if body.contains("GetProfiles") {
                    r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetProfilesResponse><Profiles token="main_prof"><Name>Main</Name><VideoSourceConfiguration><SourceToken>vs_main</SourceToken></VideoSourceConfiguration><VideoEncoderConfiguration><Encoding>H264</Encoding><Resolution><Width>1920</Width><Height>1080</Height></Resolution></VideoEncoderConfiguration></Profiles></GetProfilesResponse></s:Body></s:Envelope>"#.to_owned()
                } else if body.contains("GetStreamUri") {
                    r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetStreamUriResponse><MediaUri><Uri>rtsp://127.0.0.1:554/onvif_live</Uri></MediaUri></GetStreamUriResponse></s:Body></s:Envelope>"#.to_owned()
                } else if body.contains("GetRecordings") {
                    r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetRecordingsResponse><RecordingItem><RecordingToken>rec_ov1</RecordingToken><Configuration><Source><Name>OVTrack</Name></Source></Configuration></RecordingItem></GetRecordingsResponse></s:Body></s:Envelope>"#.to_owned()
                } else if body.contains("GetReplayUri") {
                    r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetReplayUriResponse><Uri>rtsp://admin:secret@127.0.0.1:554/replay/rec_ov1</Uri></GetReplayUriResponse></s:Body></s:Envelope>"#.to_owned()
                } else {
                    r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><Ok/></s:Body></s:Envelope>"#.to_owned()
                }
            }
        }),
    );
    let soap_srv = tokio::spawn(async move {
        let _ = axum::serve(soap_listener, soap_app).await;
    });

    // 3. Loopback ZLM mock verifying addStreamProxy on live start
    let zlm_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let zlm_url = format!("http://{}", zlm_listener.local_addr().unwrap());
    let zlm_proxy_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let zlm_flag = zlm_proxy_called.clone();
    let zlm_app = Router::new()
        .route(
            "/index/api/addStreamProxy",
            post(move || {
                let f = zlm_flag.clone();
                async move {
                    f.store(true, std::sync::atomic::Ordering::SeqCst);
                    Json(json!({"code": 0, "data": {"key": "__defaultVhost__/rtp/mock"}}))
                }
            }),
        )
        .route(
            "/index/api/delStreamProxy",
            post(|| async { Json(json!({"code": 0})) }),
        )
        .route(
            "/index/api/isMediaOnline",
            post(|| async { Json(json!({"code": 0, "online": true})) }),
        );
    let zlm_srv = tokio::spawn(async move {
        let _ = axum::serve(zlm_listener, zlm_app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/onvif.db?mode=rwc", dir.path().display());
    let a = init(&url).await.unwrap();
    let media = zlm::Media::from_config(
        &zlm_url,
        "sec",
        true,
        Some(std::net::Ipv4Addr::LOCALHOST),
        zlm::RtpMode::Udp,
        false,
    )
    .unwrap();
    a.onvif.configure_media_for_test(media).await;

    let r = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Onvif-Admin-12345","setup":true})),
    )
    .await;
    let admin = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    // Discover via loopback UDP
    let dr = call(
        &a,
        "onvif/discover",
        &admin,
        Some(json!({"target": disc_addr.to_string(), "timeout_ms": 400})),
    )
    .await;
    assert_eq!(dr.status(), 200);
    let dv: Value =
        serde_json::from_slice(&axum::body::to_bytes(dr.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(dv["devices"][0]["xaddrs"][0], soap_xaddr);

    // Enroll ONVIF device
    let er = call(
        &a,
        "onvif/devices",
        &admin,
        Some(json!({"xaddr": soap_xaddr, "name": "西门摄像机", "username": "admin", "password": "onvif-secret-pw"})),
    )
    .await;
    assert_eq!(er.status(), 201);
    let ev: Value =
        serde_json::from_slice(&axum::body::to_bytes(er.into_body(), 8192).await.unwrap()).unwrap();
    let onvif_id = ev["id"].as_str().unwrap().to_owned();
    let ch_id = ev["profiles"][0]["channel_id"].as_str().unwrap().to_owned();

    // List hides password
    let lr = call(&a, "onvif/devices", &admin, None).await;
    assert_eq!(lr.status(), 200);
    let lb = String::from_utf8(
        axum::body::to_bytes(lr.into_body(), 16384)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(!lb.contains("onvif-secret-pw"));

    // Start live preview via unified /api/v1/live-sessions -> triggers ZLM addStreamProxy
    let sr = call(
        &a,
        "live-sessions",
        &admin,
        Some(json!({"channel_id": ch_id})),
    )
    .await;
    assert_eq!(sr.status(), 200);
    assert!(zlm_proxy_called.load(std::sync::atomic::Ordering::SeqCst));

    // PTZ + Imaging + Time Sync + Replay URI redaction + Cascade binding
    assert_eq!(
        call(
            &a,
            &format!("onvif/channels/{ch_id}/ptz"),
            &admin,
            Some(json!({"action": "continuous", "pan": 0.5, "tilt": 0.0, "zoom": 0.0})),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        call(
            &a,
            &format!("onvif/channels/{ch_id}/imaging"),
            &admin,
            Some(json!({"action": "focus_move", "value": 0.3})),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        call(
            &a,
            &format!("onvif/devices/{onvif_id}/sync-time"),
            &admin,
            Some(json!({}))
        )
        .await
        .status(),
        200
    );
    let rep = call(&a, &format!("onvif/channels/{ch_id}/replay"), &admin, None).await;
    assert_eq!(rep.status(), 200);
    let rep_str = String::from_utf8(
        axum::body::to_bytes(rep.into_body(), 8192)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(rep_str.contains("rec_ov1"));
    assert!(!rep_str.contains("admin:secret@"));

    // Cascade binding works directly with ONVIF unified channel_id
    assert_eq!(
        call(
            &a,
            "cascade/platforms",
            &admin,
            Some(json!({
                "id": "plat-ov",
                "name": "上级级联",
                "server_id": "11000000002000000010",
                "server_domain": "1100000000",
                "server_ip": "127.0.0.1",
                "server_port": 5998,
                "local_id": "34020000002000000001",
                "local_domain": "3402000000",
                "password": "pw",
                "enabled": false
            })),
        )
        .await
        .status(),
        201
    );
    assert_eq!(
        call(
            &a,
            "cascade/platforms/plat-ov/channels",
            &admin,
            Some(json!({"items":[{"channel_id": ch_id, "mapped_code": "11000000001320008201", "mapped_name": "西门ONVIF"}]})),
        )
        .await
        .status(),
        200
    );

    disc_srv.abort();
    soap_srv.abort();
    zlm_srv.abort();
}

#[tokio::test]
async fn t21_vendor_sdk_isup_isolation_recovery_and_rbac() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use wvp_adapter_vendor_sdk::isup::{
        CMD_ALARM_NOTIFY, CMD_CATALOG, CMD_KEEPALIVE, CMD_PLAYBACK_START, CMD_PTZ_CONTROL,
        CMD_REGISTER, CMD_RESPONSE, IsupFrame, encode_frame, extract_frame,
    };

    // 1. Mock ZLM HTTP server tracking addStreamProxy
    let zlm_proxy_called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let zlm_flag = zlm_proxy_called.clone();
    let zlm_app = axum::Router::new()
        .route(
            "/index/api/addStreamProxy",
            axum::routing::post(move || {
                let f = zlm_flag.clone();
                async move {
                    f.store(true, std::sync::atomic::Ordering::SeqCst);
                    axum::Json(json!({"code": 0, "data": {"key": "__defaultVhost__/rtp/vendor"}}))
                }
            }),
        )
        .route(
            "/index/api/delStreamProxy",
            axum::routing::post(|| async { axum::Json(json!({"code": 0})) }),
        )
        .route(
            "/index/api/getMediaList",
            axum::routing::post(|| async { axum::Json(json!({"code": 0, "data": []})) }),
        );
    let zlm_l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let zlm_addr = zlm_l.local_addr().unwrap();
    let zlm_srv = tokio::spawn(async move {
        let _ = axum::serve(zlm_l, zlm_app).await;
    });

    // Locate compiled wvp-vendor-worker binary
    let bin_name = if cfg!(windows) {
        "wvp-vendor-worker.exe"
    } else {
        "wvp-vendor-worker"
    };
    let worker_bin = [
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/debug")
            .join(bin_name),
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/release")
            .join(bin_name),
    ]
    .into_iter()
    .find(|p| p.is_file())
    .expect(
        "wvp-vendor-worker binary must exist; run `cargo test -p wvp-adapter-vendor-sdk` first",
    );

    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/vendor.db?mode=rwc", dir.path().display());
    let a = init(&url).await.unwrap();
    let media = zlm::Media::local(zlm_addr);
    a.vendor.configure_for_test(worker_bin, media).await;

    let lr = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Vendor-Admin-12345","setup":true})),
    )
    .await;
    assert_eq!(lr.status(), 204);
    let admin = lr
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    // 2. Create Dahua SDK isolated gateway & verify secret masking
    let cr = call(
        &a,
        "vendor/gateways",
        &admin,
        Some(json!({
            "name": "大华厂区网关",
            "vendor": "dahua_sdk",
            "ehome_key": "super-secret-ehome-key",
            "lib_path": "/nonexistent/libdhnetsdk.so"
        })),
    )
    .await;
    assert_eq!(cr.status(), 201);
    let cv: Value =
        serde_json::from_slice(&axum::body::to_bytes(cr.into_body(), 8192).await.unwrap()).unwrap();
    let dh_gw_id = cv["id"].as_str().unwrap().to_owned();
    let pid1 = cv["worker_health"]["pid"].as_u64().unwrap();
    assert_eq!(cv["has_ehome_key"], true);
    assert!(!cv.to_string().contains("super-secret-ehome-key"));

    let gl = call(&a, "vendor/gateways", &admin, None).await;
    assert_eq!(gl.status(), 200);
    let gl_str = String::from_utf8(
        axum::body::to_bytes(gl.into_body(), 16384)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(!gl_str.contains("super-secret-ehome-key"));

    // 3. Crash isolation & auto-restart in isolated worker subprocess
    let ct = call(
        &a,
        &format!("vendor/gateways/{dh_gw_id}/crash-test"),
        &admin,
        Some(json!({})),
    )
    .await;
    assert_eq!(ct.status(), 200);
    let ctv: Value =
        serde_json::from_slice(&axum::body::to_bytes(ct.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(ctv["isolated"], true);
    assert_eq!(ctv["recovered"], true);
    assert!(ctv["worker_health"]["restart_count"].as_u64().unwrap() >= 1);
    assert_ne!(ctv["worker_health"]["pid"].as_u64(), Some(pid1));

    // 4. Sync Dahua mock catalog into unified channels -> live -> PTZ -> playback
    let sy = call(
        &a,
        &format!("vendor/gateways/{dh_gw_id}/sync"),
        &admin,
        Some(json!({"device_code": "DH-NVR-01", "name": "东门大华NVR"})),
    )
    .await;
    assert_eq!(sy.status(), 200);
    let syv: Value =
        serde_json::from_slice(&axum::body::to_bytes(sy.into_body(), 16384).await.unwrap())
            .unwrap();
    let gb_id = syv["devices"][0]["gb_device_id"].as_str().unwrap();
    assert!(gb_id.starts_with("8300000000"));
    let dh_ch_id = syv["devices"][0]["channels"][0]["channel_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let live_res = call(
        &a,
        "live-sessions",
        &admin,
        Some(json!({"channel_id": dh_ch_id})),
    )
    .await;
    assert_eq!(live_res.status(), 200);
    assert!(zlm_proxy_called.load(std::sync::atomic::Ordering::SeqCst));

    assert_eq!(
        call(
            &a,
            &format!("vendor/channels/{dh_ch_id}/ptz"),
            &admin,
            Some(json!({"cmd": "left"})),
        )
        .await
        .status(),
        200
    );
    let pb = call(
        &a,
        &format!("vendor/channels/{dh_ch_id}/playback"),
        &admin,
        Some(json!({
            "start_time": "2026-12-25T00:00:00",
            "end_time": "2026-12-25T01:00:00"
        })),
    )
    .await;
    assert_eq!(pb.status(), 200);

    // 5. Hikvision ISUP/EHome TCP gateway: bad key rejected, valid register/keepalive/catalog/alarm + RPC
    let ic = call(
        &a,
        "vendor/gateways",
        &admin,
        Some(json!({
            "name": "海康 ISUP 中心",
            "vendor": "hikvision_isup",
            "listen_addr": "127.0.0.1:0",
            "ehome_key": "isup-key-ok"
        })),
    )
    .await;
    assert_eq!(ic.status(), 201);
    let icv: Value =
        serde_json::from_slice(&axum::body::to_bytes(ic.into_body(), 8192).await.unwrap()).unwrap();
    let isup_gw_id = icv["id"].as_str().unwrap().to_owned();
    let isup_addr = icv["isup_listen_addr"].as_str().unwrap().to_owned();

    let isup_dev = tokio::spawn(async move {
        let mut s = tokio::net::TcpStream::connect(&isup_addr).await.unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];

        // Bad key rejected
        let bad = encode_frame(&IsupFrame {
            version: 5,
            cmd: CMD_REGISTER,
            seq: 1,
            payload: json!({"device_code": "HK-DEV-01", "ehome_key": "wrong"}),
        });
        s.write_all(&bad).await.unwrap();
        let n = s.read(&mut chunk).await.unwrap();
        buf.extend_from_slice(&chunk[..n]);
        let r1 = extract_frame(&mut buf).unwrap();
        assert_eq!(r1.cmd, CMD_RESPONSE);
        assert_eq!(r1.payload["ok"], false);
        assert_eq!(r1.payload["code"], 401);

        // Valid register
        let reg = encode_frame(&IsupFrame {
            version: 5,
            cmd: CMD_REGISTER,
            seq: 2,
            payload: json!({"device_code": "HK-DEV-01", "ehome_key": "isup-key-ok", "model": "DS-2CD"}),
        });
        s.write_all(&reg).await.unwrap();
        let n = s.read(&mut chunk).await.unwrap();
        buf.extend_from_slice(&chunk[..n]);
        assert_eq!(extract_frame(&mut buf).unwrap().payload["ok"], true);

        // Keepalive + Catalog + Alarm
        for frame in [
            IsupFrame {
                version: 5,
                cmd: CMD_KEEPALIVE,
                seq: 3,
                payload: json!({"device_code": "HK-DEV-01"}),
            },
            IsupFrame {
                version: 5,
                cmd: CMD_CATALOG,
                seq: 4,
                payload: json!({
                    "device_code": "HK-DEV-01",
                    "channels": [{"channel_no": 1, "name": "海康大门", "online": true}]
                }),
            },
            IsupFrame {
                version: 5,
                cmd: CMD_ALARM_NOTIFY,
                seq: 5,
                payload: json!({"device_code": "HK-DEV-01", "alarm_type": "motion"}),
            },
        ] {
            s.write_all(&encode_frame(&frame)).await.unwrap();
            let n = s.read(&mut chunk).await.unwrap();
            buf.extend_from_slice(&chunk[..n]);
            assert_eq!(extract_frame(&mut buf).unwrap().payload["ok"], true);
        }

        // Answer server-pushed PTZ and Playback commands
        for _ in 0..2 {
            let cmd = loop {
                if let Some(f) = extract_frame(&mut buf) {
                    break f;
                }
                let n = s.read(&mut chunk).await.unwrap();
                if n == 0 {
                    return;
                }
                buf.extend_from_slice(&chunk[..n]);
            };
            assert!(matches!(cmd.cmd, CMD_PTZ_CONTROL | CMD_PLAYBACK_START));
            let resp = encode_frame(&IsupFrame {
                version: cmd.version,
                cmd: CMD_RESPONSE,
                seq: cmd.seq,
                payload: json!({"ok": true}),
            });
            s.write_all(&resp).await.unwrap();
        }
    });

    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    let hl = call(
        &a,
        &format!("vendor/gateways/{isup_gw_id}/health"),
        &admin,
        None,
    )
    .await;
    assert_eq!(hl.status(), 200);
    let hlv: Value =
        serde_json::from_slice(&axum::body::to_bytes(hl.into_body(), 16384).await.unwrap())
            .unwrap();
    assert_eq!(hlv["isup_devices"].as_array().unwrap().len(), 1);
    assert_eq!(hlv["alarms"].as_array().unwrap().len(), 1);

    let isy = call(
        &a,
        &format!("vendor/gateways/{isup_gw_id}/sync"),
        &admin,
        Some(json!({})),
    )
    .await;
    assert_eq!(isy.status(), 200);
    let isyv: Value =
        serde_json::from_slice(&axum::body::to_bytes(isy.into_body(), 16384).await.unwrap())
            .unwrap();
    let hk_ch_id = isyv["devices"][0]["channels"][0]["channel_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let ptz_r = call(
        &a,
        &format!("vendor/channels/{hk_ch_id}/ptz"),
        &admin,
        Some(json!({"cmd": "right"})),
    )
    .await;
    assert_eq!(ptz_r.status(), 200);
    let ptzv: Value =
        serde_json::from_slice(&axum::body::to_bytes(ptz_r.into_body(), 8192).await.unwrap())
            .unwrap();
    assert_eq!(ptzv["via"], "isup_tcp");

    let pb_r = call(
        &a,
        &format!("vendor/channels/{hk_ch_id}/playback"),
        &admin,
        Some(json!({"start_time": "2026-12-25T00:00:00", "end_time": "2026-12-25T00:30:00"})),
    )
    .await;
    assert_eq!(pb_r.status(), 200);
    let pbv: Value =
        serde_json::from_slice(&axum::body::to_bytes(pb_r.into_body(), 8192).await.unwrap())
            .unwrap();
    assert_eq!(pbv["via"], "isup_tcp");
    isup_dev.await.unwrap();

    // 6. RBAC: restricted viewer cannot create gateway or PTZ-control vendor channel
    assert_eq!(
        call(
            &a,
            "roles",
            &admin,
            Some(json!({
                "name": "readonly_vendor",
                "description": "仅查看",
                "actions": ["device:list"],
                "scopes": ["*"]
            })),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        call(
            &a,
            "users",
            &admin,
            Some(json!({
                "username": "v_guest",
                "password": "Guest-Password-123",
                "roles": ["readonly_vendor"]
            })),
        )
        .await
        .status(),
        201
    );
    let glr = call(
        &a,
        "login",
        "",
        Some(json!({"username": "v_guest", "password": "Guest-Password-123"})),
    )
    .await;
    assert_eq!(glr.status(), 204);
    let guest = glr
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    assert_eq!(
        call(
            &a,
            "vendor/gateways",
            &guest,
            Some(json!({"name": "bad", "vendor": "dahua_sdk"})),
        )
        .await
        .status(),
        403
    );
    assert_eq!(
        call(
            &a,
            &format!("vendor/channels/{dh_ch_id}/ptz"),
            &guest,
            Some(json!({"cmd": "left"})),
        )
        .await
        .status(),
        403
    );

    // 7. Cleanup gateways & subprocesses
    assert_eq!(
        call(
            &a,
            &format!("vendor/gateways/{dh_gw_id}/delete"),
            &admin,
            Some(json!({})),
        )
        .await
        .status(),
        204
    );
    assert_eq!(
        call(
            &a,
            &format!("vendor/gateways/{isup_gw_id}/delete"),
            &admin,
            Some(json!({})),
        )
        .await
        .status(),
        204
    );
    zlm_srv.abort();
}

#[tokio::test]
async fn t22_gb35114_mutual_auth_rejects_expired_forged_vkek_and_sgcc_b() {
    use wvp_adapter_gb35114::{
        crypto::hex_decode,
        gb35114::{GmCert, VkekEnvelope, build_device_auth_proof, unwrap_vkek},
        sgcc_b::{SgccResource, build_resource_push_xml},
    };

    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/gb35114.db?mode=rwc", dir.path().display());
    let a = init(&url).await.unwrap();

    let lr = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Sec-Admin-12345","setup":true})),
    )
    .await;
    assert_eq!(lr.status(), 204);
    let admin = lr
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    // 1. Register a GB device and toggle GB 35114 & SGCC B flags
    assert_eq!(
        call(
            &a,
            "devices",
            &admin,
            Some(json!({"id": "34020000001320000099", "name": "国密测试球机"})),
        )
        .await
        .status(),
        201
    );
    let cfg = call(
        &a,
        "security/devices/34020000001320000099/config",
        &admin,
        Some(json!({"gb35114_enabled": true, "sgcc_b_enabled": true})),
    )
    .await;
    assert_eq!(cfg.status(), 200);

    // 2. Initialize pure-Rust SM2 root CA & platform certificate
    let ca_res = call(&a, "security/ca/init", &admin, Some(json!({}))).await;
    assert_eq!(ca_res.status(), 201);
    let cav: Value = serde_json::from_slice(
        &axum::body::to_bytes(ca_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    let srv_pub = cav["platform_cert"]["pub_hex"].as_str().unwrap().to_owned();

    // 3. Issue valid & expired device certificates
    let ok_cert_r = call(
        &a,
        "security/certs/issue",
        &admin,
        Some(json!({"device_id": "34020000001320000099", "ttl_secs": 86400})),
    )
    .await;
    assert_eq!(ok_cert_r.status(), 201);
    let ok_v: Value = serde_json::from_slice(
        &axum::body::to_bytes(ok_cert_r.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    let ok_cert: GmCert = serde_json::from_value(ok_v["cert"].clone()).unwrap();
    let ok_priv = ok_v["device_priv_hex"].as_str().unwrap().to_owned();

    let exp_cert_r = call(
        &a,
        "security/certs/issue",
        &admin,
        Some(json!({
            "device_id": "34020000001320000088",
            "not_before_offset": -7200,
            "ttl_secs": 3600
        })),
    )
    .await;
    assert_eq!(exp_cert_r.status(), 201);
    let exp_v: Value = serde_json::from_slice(
        &axum::body::to_bytes(exp_cert_r.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    let exp_cert: GmCert = serde_json::from_value(exp_v["cert"].clone()).unwrap();
    let exp_priv = exp_v["device_priv_hex"].as_str().unwrap().to_owned();

    // Ensure private keys are never leaked in /security/status
    let st_r = call(&a, "security/status", &admin, None).await;
    assert_eq!(st_r.status(), 200);
    let st_str = String::from_utf8(
        axum::body::to_bytes(st_r.into_body(), 16384)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(!st_str.contains(&ok_priv));

    // 4. Valid GB 35114 Class-A mutual auth succeeds
    let ch_r = call(
        &a,
        "security/gb35114/challenge",
        &admin,
        Some(json!({"device_id": "34020000001320000099"})),
    )
    .await;
    assert_eq!(ch_r.status(), 200);
    let chv: Value =
        serde_json::from_slice(&axum::body::to_bytes(ch_r.into_body(), 4096).await.unwrap())
            .unwrap();
    let r1 = chv["random1"].as_str().unwrap();
    let srv_id = chv["server_id"].as_str().unwrap();
    let proof =
        build_device_auth_proof("34020000001320000099", srv_id, r1, &ok_cert, &ok_priv).unwrap();
    let vr = call(
        &a,
        "security/gb35114/verify",
        &admin,
        Some(serde_json::to_value(&proof).unwrap()),
    )
    .await;
    assert_eq!(vr.status(), 200);

    // 5. Forged signature rejected with 401
    let ch_r2 = call(
        &a,
        "security/gb35114/challenge",
        &admin,
        Some(json!({"device_id": "34020000001320000099"})),
    )
    .await;
    let chv2: Value =
        serde_json::from_slice(&axum::body::to_bytes(ch_r2.into_body(), 4096).await.unwrap())
            .unwrap();
    let mut forged = build_device_auth_proof(
        "34020000001320000099",
        srv_id,
        chv2["random1"].as_str().unwrap(),
        &ok_cert,
        &ok_priv,
    )
    .unwrap();
    forged.random2 = "deadbeefdeadbeef".into();
    assert_eq!(
        call(
            &a,
            "security/gb35114/verify",
            &admin,
            Some(serde_json::to_value(&forged).unwrap()),
        )
        .await
        .status(),
        401
    );

    // 6. Expired cert rejected with 401
    let ch_r3 = call(
        &a,
        "security/gb35114/challenge",
        &admin,
        Some(json!({"device_id": "34020000001320000088"})),
    )
    .await;
    let chv3: Value =
        serde_json::from_slice(&axum::body::to_bytes(ch_r3.into_body(), 4096).await.unwrap())
            .unwrap();
    let exp_proof = build_device_auth_proof(
        "34020000001320000088",
        srv_id,
        chv3["random1"].as_str().unwrap(),
        &exp_cert,
        &exp_priv,
    )
    .unwrap();
    assert_eq!(
        call(
            &a,
            "security/gb35114/verify",
            &admin,
            Some(serde_json::to_value(&exp_proof).unwrap()),
        )
        .await
        .status(),
        401
    );

    // 7. VKEK negotiation & client unwrap verification
    let kek_hex = "00112233445566778899aabbccddeeff";
    let vkek_r = call(
        &a,
        "security/gb35114/vkek",
        &admin,
        Some(json!({
            "device_id": "34020000001320000099",
            "channel_id": "ch-gm-1",
            "kek_hex": kek_hex
        })),
    )
    .await;
    assert_eq!(vkek_r.status(), 200);
    let vkv: Value = serde_json::from_slice(
        &axum::body::to_bytes(vkek_r.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    let env: VkekEnvelope = serde_json::from_value(vkv["envelope"].clone()).unwrap();
    let kek: [u8; 16] = hex_decode(kek_hex).unwrap().try_into().unwrap();
    assert!(unwrap_vkek(&env, &kek, &srv_pub).is_ok());

    // 8. SGCC B-interface XML resource sync
    let xml = build_resource_push_xml(&[SgccResource {
        res_code: "10010000001310000099".into(),
        parent_code: "10010000002000000001".into(),
        res_name: "2号变电站主变".into(),
        res_type: "IPC".into(),
        status: "ON".into(),
    }]);
    let sgcc_r = call(
        &a,
        "security/sgcc-b/sync",
        &admin,
        Some(json!({"xml": xml, "device_id": "34020000001320000099"})),
    )
    .await;
    assert_eq!(sgcc_r.status(), 200);
    let sres = call(&a, "security/sgcc-b/resources", &admin, None).await;
    assert_eq!(sres.status(), 200);
    let sbody = String::from_utf8(
        axum::body::to_bytes(sres.into_body(), 8192)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(sbody.contains("10010000001310000099"));
}

#[tokio::test]
async fn t23_ai_assistant_rbac_confirmation_and_audit() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let step = std::sync::Arc::new(AtomicUsize::new(0));
    let seen_secret = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let step_c = step.clone();
    let seen_c = seen_secret.clone();

    let mock_llm = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |body: String| {
            let s = step_c.clone();
            let f = seen_c.clone();
            async move {
                if body.contains("sk-leak-999999") {
                    f.store(true, Ordering::SeqCst);
                }
                let n = s.fetch_add(1, Ordering::SeqCst);
                let tool_call = match n {
                    0 => json!({
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "ptz_move", "arguments": "{\"channel_id\":\"ch-ai-2\",\"direction\":\"left\"}"}
                    }),
                    _ => json!({
                        "id": "call_2",
                        "type": "function",
                        "function": {"name": "stop_session", "arguments": "{\"channel_id\":\"ch-ai-1\"}"}
                    }),
                };
                axum::Json(json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": "正在处理您的指令。",
                            "tool_calls": [tool_call]
                        }
                    }]
                }))
            }
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(l, mock_llm).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/ai.db?mode=rwc", dir.path().display());
    let a = init(&url).await.unwrap();
    let lr = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Ai-Admin-12345","setup":true})),
    )
    .await;
    assert_eq!(lr.status(), 204);
    let admin = lr
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    // Seed two devices/channels & an active viewer on ch-ai-1
    wvp_storage::db::query("INSERT INTO devices(id,name) VALUES('34020000001320000001','AI-NVR')")
        .execute(&a.db)
        .await
        .unwrap();
    wvp_storage::db::query("INSERT INTO channels(channel_id,device_id,code,name,parent,status,revision) VALUES('ch-ai-1','34020000001320000001','34020000001320000001','授权通道1','34020000001320000001','ON',1),('ch-ai-2','34020000001320000001','34020000001320000002','越权通道2','34020000001320000001','ON',1)")
        .execute(&a.db)
        .await
        .unwrap();

    // Restricted role: only ch-ai-1
    assert_eq!(
        call(
            &a,
            "roles",
            &admin,
            Some(json!({
                "name": "ai_op",
                "description": "AI受限值守",
                "actions": ["device:list", "live:play", "ptz:control"],
                "scopes": ["ch-ai-1"]
            })),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        call(
            &a,
            "users",
            &admin,
            Some(json!({
                "username": "op_ai",
                "password": "OpAi-Password-1234",
                "roles": ["ai_op"]
            })),
        )
        .await
        .status(),
        201
    );
    let ol = call(
        &a,
        "login",
        "",
        Some(json!({"username":"op_ai","password":"OpAi-Password-1234"})),
    )
    .await;
    assert_eq!(ol.status(), 204);
    let op_cookie = ol
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let op_tok = op_cookie.strip_prefix("wvp=").unwrap();
    let (_lease, _st) = a
        .live
        .seed_ready_for_test("ch-ai-1", op_tok, "op_ai", zlm::Media::local(addr))
        .await;

    // Configure loopback OpenAI-compatible LLM & verify api_key masking
    let cr = call(
        &a,
        "ai/config",
        &admin,
        Some(json!({
            "provider": "openai_compat",
            "base_url": format!("http://{addr}/v1"),
            "model": "mock-gpt",
            "api_key": "sk-admin-key-xyz",
            "enabled": true
        })),
    )
    .await;
    assert_eq!(cr.status(), 200);
    let gs = String::from_utf8(
        axum::body::to_bytes(call(&a, "ai/config", &admin, None).await.into_body(), 4096)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(!gs.contains("sk-admin-key-xyz"));

    // 1. Unauthorized tool call on ch-ai-2 -> 403 + secret scrubbed outbound
    let denied = call(
        &a,
        "ai/chat",
        &op_cookie,
        Some(json!({"message": "请向左转动越权通道 sk-leak-999999"})),
    )
    .await;
    assert_eq!(denied.status(), 403);
    assert!(!seen_secret.load(Ordering::SeqCst), "secret leaked to LLM!");

    // 2. Authorized control tool creates pending proposal WITHOUT executing yet
    let prop_r = call(
        &a,
        "ai/chat",
        &op_cookie,
        Some(json!({"message": "请断开授权通道1的活跃会话"})),
    )
    .await;
    assert_eq!(prop_r.status(), 200);
    let pv: Value = serde_json::from_slice(
        &axum::body::to_bytes(prop_r.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    let prop_id = pv["proposals"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(pv["proposals"][0]["status"], "pending");
    assert_eq!(a.live.count_viewers_by_owner(op_tok).await, 1);

    // 3. Confirming proposal executes stop_session & writes audit logs
    let cf = call(
        &a,
        &format!("ai/proposals/{prop_id}/confirm"),
        &op_cookie,
        Some(json!({})),
    )
    .await;
    assert_eq!(cf.status(), 200);
    let cfv: Value =
        serde_json::from_slice(&axum::body::to_bytes(cf.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(cfv["status"], "executed");
    assert_eq!(a.live.count_viewers_by_owner(op_tok).await, 0);

    let audit_rows: Vec<String> = wvp_storage::db::query_scalar("SELECT action FROM audit_logs")
        .fetch_all(&a.db)
        .await
        .unwrap();
    for expected in [
        "ai.tool.denied",
        "ai.proposal.created",
        "ai.proposal.confirm",
        "ai.tool.execute",
    ] {
        assert!(
            audit_rows.iter().any(|x| x == expected),
            "missing audit action {expected}"
        );
    }

    srv.abort();
}

#[tokio::test]
async fn opt_legacy_password_upgrade_and_login_rate_limit() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/opt.db?mode=rwc", dir.path().display());
    let a = init(&url).await.unwrap();

    // Seed migrated legacy user with MD5("123456") = e10adc3949ba59abbe56e057f20f883e
    wvp_storage::db::query("INSERT INTO roles(name,description) VALUES('legacy_role','迁移')")
        .execute(&a.db)
        .await
        .unwrap();
    wvp_storage::db::query("INSERT INTO users(username,hash,disabled) VALUES('legacy_u','legacy_upgrade$md5:e10adc3949ba59abbe56e057f20f883e',0)")
        .execute(&a.db)
        .await
        .unwrap();
    wvp_storage::db::query(
        "INSERT INTO user_roles(username,role) VALUES('legacy_u','legacy_role')",
    )
    .execute(&a.db)
    .await
    .unwrap();

    // 1. First login verifies legacy MD5 & transparently upgrades DB hash to Argon2
    assert_eq!(
        call(
            &a,
            "login",
            "",
            Some(json!({"username":"legacy_u","password":"wrong-password-1"}))
        )
        .await
        .status(),
        401
    );
    let ok1 = call(
        &a,
        "login",
        "",
        Some(json!({"username":"legacy_u","password":"123456"})),
    )
    .await;
    assert_eq!(ok1.status(), 204);
    let upgraded: String =
        wvp_storage::db::query_scalar("SELECT hash FROM users WHERE username='legacy_u'")
            .fetch_one(&a.db)
            .await
            .unwrap();
    assert!(
        upgraded.starts_with("$argon2"),
        "expected argon2 hash, got {upgraded}"
    );

    // 2. Subsequent login succeeds using the upgraded Argon2 hash
    let ok2 = call(
        &a,
        "login",
        "",
        Some(json!({"username":"legacy_u","password":"123456"})),
    )
    .await;
    assert_eq!(ok2.status(), 204);

    // 3. Five consecutive failed logins trigger 429 rate limiting
    for _ in 0..5 {
        assert_eq!(
            call(
                &a,
                "login",
                "",
                Some(json!({"username":"legacy_u","password":"bad-password-99"}))
            )
            .await
            .status(),
            401
        );
    }
    assert_eq!(
        call(
            &a,
            "login",
            "",
            Some(json!({"username":"legacy_u","password":"123456"}))
        )
        .await
        .status(),
        429
    );
}

#[tokio::test]
async fn opt_h264_h265_track_metadata_transcode_alias_and_sse_events() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/h265.db?mode=rwc", dir.path().display());
    let mut a = init(&url).await.unwrap();
    a.hook = Some(("h".repeat(32), "node-hevc".into()));

    let lr = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Hevc-Admin-12345","setup":true})),
    )
    .await;
    assert_eq!(lr.status(), 204);
    let admin = lr
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let admin_tok = admin.strip_prefix("wvp=").unwrap();

    wvp_storage::db::query(
        "INSERT INTO devices(id,name) VALUES('34020000001320000055','H265球机')",
    )
    .execute(&a.db)
    .await
    .unwrap();
    wvp_storage::db::query("INSERT INTO channels(channel_id,device_id,code,name,parent,status,revision) VALUES('ch-hevc','34020000001320000055','34020000001320000055','4K主通道','34020000001320000055','ON',1)")
        .execute(&a.db)
        .await
        .unwrap();

    let media = zlm::Media::local("127.0.0.1:19999".parse().unwrap());
    let (lease, stream) = a
        .live
        .seed_ready_for_test("ch-hevc", admin_tok, "admin", media)
        .await;

    // 1. ZLM on_stream_changed carries H.265 + PCMA track metadata
    let hook_req = Request::builder()
        .method("POST")
        .uri("/hooks/zlm/on_stream_changed")
        .header("content-type", "application/json")
        .header("x-wvp-hook", "h".repeat(32))
        .body(Body::from(
            json!({
                "mediaServerId": "node-hevc",
                "app": "rtp",
                "stream": stream,
                "schema": "rtmp",
                "vhost": "__defaultVhost__",
                "regist": true,
                "tracks": [
                    {"codec_id": 1, "codec_id_name": "H265", "codec_type": 0, "width": 2560, "height": 1440, "fps": 25.0},
                    {"codec_id": 3, "codec_id_name": "PCMA", "codec_type": 1}
                ]
            })
            .to_string(),
        ))
        .unwrap();
    assert_eq!(
        router(a.clone()).oneshot(hook_req).await.unwrap().status(),
        200
    );

    // 2. Renew returns H265 metadata, WS-FLV, WS-TS, HLS, and fMP4 HLS URLs
    let rn = call(
        &a,
        "live-sessions/ch-hevc/renew",
        &admin,
        Some(json!({"lease": lease})),
    )
    .await;
    assert_eq!(rn.status(), 200);
    let rnv: Value =
        serde_json::from_slice(&axum::body::to_bytes(rn.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(rnv["video_codec"], "H265");
    assert_eq!(rnv["audio_codec"], "PCMA");
    assert_eq!(rnv["width"], 2560);
    assert_eq!(rnv["height"], 1440);
    assert!(rnv["url"].as_str().unwrap().contains(".live.flv?token="));
    assert!(rnv["ts_url"].as_str().unwrap().contains(".live.ts?token="));
    assert!(
        rnv["fmp4_hls_url"]
            .as_str()
            .unwrap()
            .contains("/hls.fmp4.m3u8?token=")
    );

    // WS-FLV and WS-TS carry distinct single-use tokens so FLV->TS H.265 fallback never hits 401
    let flv_tok = rnv["url"]
        .as_str()
        .unwrap()
        .split("token=")
        .nth(1)
        .unwrap()
        .to_owned();
    let ts_tok = rnv["ts_url"]
        .as_str()
        .unwrap()
        .split("token=")
        .nth(1)
        .unwrap()
        .to_owned();
    assert_ne!(flv_tok, ts_tok);
    assert!(
        a.live
            .authorize_play_request(&stream, &flv_tok, "sess-flv", "flv", "127.0.0.1")
            .await
    );
    assert!(
        !a.live
            .authorize_play_request(&stream, &flv_tok, "sess-flv-2", "flv", "127.0.0.1")
            .await
    );

    // 3. Transcoded `{stream}_h264` alias is authorized by on_publish and on_play using ts_tok
    let play_tok = ts_tok;
    let h264_stream = format!("{stream}_h264");
    let pub_req = Request::builder()
        .method("POST")
        .uri("/hooks/zlm/on_publish")
        .header("content-type", "application/json")
        .header("x-wvp-hook", "h".repeat(32))
        .body(Body::from(
            json!({
                "mediaServerId": "node-hevc",
                "app": "rtp",
                "stream": h264_stream,
                "vhost": "__defaultVhost__",
                "params": format!("token={play_tok}")
            })
            .to_string(),
        ))
        .unwrap();
    let pub_res = router(a.clone()).oneshot(pub_req).await.unwrap();
    let pub_v: Value = serde_json::from_slice(
        &axum::body::to_bytes(pub_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(pub_v["code"], 0);
    assert!(
        a.live
            .authorize_play_request(&h264_stream, &play_tok, "sess-h264", "ts", "127.0.0.1")
            .await
    );

    // 4. SSE /api/v1/events enforces authentication and serves text/event-stream
    assert_eq!(call(&a, "events", "", None).await.status(), 401);
    let sse = call(&a, "events", &admin, None).await;
    assert_eq!(sse.status(), 200);
    let ct = sse.headers().get("content-type").unwrap().to_str().unwrap();
    assert!(ct.starts_with("text/event-stream"), "{ct}");
}

#[tokio::test]
async fn wave2_pagination_batch_config_rbac_and_csv_export() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/w2.db?mode=rwc", dir.path().display());
    let a = init(&url).await.unwrap();

    let lr = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Wave2-Admin-12345","setup":true})),
    )
    .await;
    assert_eq!(lr.status(), 204);
    let admin = lr
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    for (id, name) in [
        ("34020000001320000101", "东门球机"),
        ("34020000001320000102", "西门枪机"),
        ("34020000001320000103", "北门枪机"),
    ] {
        assert_eq!(
            call(&a, "devices", &admin, Some(json!({"id": id, "name": name})))
                .await
                .status(),
            201
        );
    }

    // 1. Server-side pagination returns { items, total, page, page_size }
    let pg = call(&a, "devices?page=1&page_size=2", &admin, None).await;
    assert_eq!(pg.status(), 200);
    let pgv: Value =
        serde_json::from_slice(&axum::body::to_bytes(pg.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(pgv["total"], 3);
    assert_eq!(pgv["items"].as_array().unwrap().len(), 2);

    // 2. Batch config updates network_zone & rtp_mode atomically and reports exact affected count
    let bc = call(
        &a,
        "devices/batch-config",
        &admin,
        Some(json!({
            "device_ids": ["34020000001320000101", "34020000001320000102", "34020000001320009999"],
            "network_zone": "wan",
            "rtp_mode": "tcp_passive"
        })),
    )
    .await;
    assert_eq!(bc.status(), 200);
    let bcv: Value =
        serde_json::from_slice(&axum::body::to_bytes(bc.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(bcv["updated"], 2);
    let wan_pg = call(&a, "devices?page=1&page_size=10&zone=wan", &admin, None).await;
    let wan_v: Value = serde_json::from_slice(
        &axum::body::to_bytes(wan_pg.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(wan_v["total"], 2);

    // 3. Restricted user trying batch-config on out-of-scope device gets 403
    assert_eq!(
        call(
            &a,
            "roles",
            &admin,
            Some(json!({
                "name": "single_dev",
                "description": "仅管一台",
                "actions": ["device:list", "device:add"],
                "scopes": ["device:34020000001320000101"]
            })),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        call(
            &a,
            "users",
            &admin,
            Some(json!({"username":"op_w2","password":"OpW2-Password-123","roles":["single_dev"]})),
        )
        .await
        .status(),
        201
    );
    let ol = call(
        &a,
        "login",
        "",
        Some(json!({"username":"op_w2","password":"OpW2-Password-123"})),
    )
    .await;
    let op = ol
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    assert_eq!(
        call(
            &a,
            "devices/batch-config",
            &op,
            Some(json!({
                "device_ids": ["34020000001320000101", "34020000001320000103"],
                "network_zone": "vpn"
            })),
        )
        .await
        .status(),
        403
    );

    // 4. CSV export respects device:list scope & emits UTF-8 BOM CSV
    let csv_r = call(&a, "devices/export", &op, None).await;
    assert_eq!(csv_r.status(), 200);
    let csv = String::from_utf8(
        axum::body::to_bytes(csv_r.into_body(), 8192)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(csv.starts_with('\u{FEFF}'));
    assert!(csv.contains("34020000001320000101"));
    assert!(!csv.contains("34020000001320000103"));
}

#[tokio::test]
async fn wave3_ai_multi_turn_device_diagnosis_rbac_and_healthz() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/w3.db?mode=rwc", dir.path().display());
    let a = init(&url).await.unwrap();

    // 1. /healthz works without auth
    let hz_req = Request::builder()
        .method("GET")
        .uri("/healthz")
        .body(Body::empty())
        .unwrap();
    let hz = router(a.clone()).oneshot(hz_req).await.unwrap();
    assert_eq!(hz.status(), 200);
    let hzv: Value =
        serde_json::from_slice(&axum::body::to_bytes(hz.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(hzv["status"], "ok");

    let lr = call(
        &a,
        "login",
        "",
        Some(json!({"password":"Wave3-Admin-12345","setup":true})),
    )
    .await;
    assert_eq!(lr.status(), 204);
    let admin = lr
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    for (id, name) in [
        ("34020000001320000201", "一号主变"),
        ("34020000001320000202", "二号主变"),
    ] {
        assert_eq!(
            call(&a, "devices", &admin, Some(json!({"id": id, "name": name})))
                .await
                .status(),
            201
        );
    }

    // 2. Multi-turn context-aware diagnosis returns structured findings
    let diag = call(
        &a,
        "ai/chat",
        &admin,
        Some(json!({
            "message": "请诊断当前设备为什么离线",
            "history": [{"role": "user", "content": "刚才有设备离线"}],
            "context": {"active_tab": "devices", "device_id": "34020000001320000201"}
        })),
    )
    .await;
    assert_eq!(diag.status(), 200);
    let dv: Value =
        serde_json::from_slice(&axum::body::to_bytes(diag.into_body(), 16384).await.unwrap())
            .unwrap();
    assert_eq!(dv["tool_results"][0]["tool"], "diagnose_device");
    assert_eq!(
        dv["tool_results"][0]["items"][0]["device_id"],
        "34020000001320000201"
    );
    assert!(
        !dv["tool_results"][0]["findings"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // 3. Restricted user cannot diagnose out-of-scope device (403 + ai.tool.denied audit)
    assert_eq!(
        call(
            &a,
            "roles",
            &admin,
            Some(json!({
                "name": "only_201",
                "description": "仅看201",
                "actions": ["device:list"],
                "scopes": ["device:34020000001320000201"]
            })),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        call(
            &a,
            "users",
            &admin,
            Some(json!({"username":"op_w3","password":"OpW3-Password-123","roles":["only_201"]})),
        )
        .await
        .status(),
        201
    );
    let ol = call(
        &a,
        "login",
        "",
        Some(json!({"username":"op_w3","password":"OpW3-Password-123"})),
    )
    .await;
    let op = ol
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    assert_eq!(
        call(
            &a,
            "ai/chat",
            &op,
            Some(json!({
                "message": "请诊断二号主变",
                "context": {"device_id": "34020000001320000202"}
            })),
        )
        .await
        .status(),
        403
    );
}

#[tokio::test]
async fn batch1_batch2_hardening_delete_device_self_password_and_record_mapping() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = init(&format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("wvp.db").display()
    ))
    .await
    .unwrap();
    let sip_path = dir.path().join("sip.json");
    app.settings = Arc::new(sip::settings::Settings::new(sip_path.clone()));

    // 1. Setup admin & login
    let res = call(
        &app,
        "login",
        "",
        Some(json!({"password":"AdminPassword1234","setup":true})),
    )
    .await;
    assert_eq!(res.status(), 204);
    let cookie = res.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    // 2. Self-service password change: wrong current password -> 401; same password -> 400; valid -> 204
    assert_eq!(
        call(
            &app,
            "me/password",
            &cookie,
            Some(json!({"current_password":"WrongPassword1234","new_password":"NewAdminPass5678"})),
        )
        .await
        .status(),
        401
    );
    assert_eq!(
        call(
            &app,
            "me/password",
            &cookie,
            Some(
                json!({"current_password":"AdminPassword1234","new_password":"AdminPassword1234"})
            ),
        )
        .await
        .status(),
        400
    );
    assert_eq!(
        call(
            &app,
            "me/password",
            &cookie,
            Some(json!({"current_password":"AdminPassword1234","new_password":"NewAdminPass5678"})),
        )
        .await
        .status(),
        204
    );

    // Old password now fails; new password succeeds
    assert_eq!(
        call(
            &app,
            "login",
            "",
            Some(json!({"username":"admin","password":"AdminPassword1234"})),
        )
        .await
        .status(),
        401
    );
    assert_eq!(
        call(
            &app,
            "login",
            "",
            Some(json!({"username":"admin","password":"NewAdminPass5678"})),
        )
        .await
        .status(),
        204
    );

    // 3. Add GB28181 device + manual channel, save SIP config with extern_ip, rename, then delete device cleanly
    let dev_id = "34020000001320000099";
    assert_eq!(
        call(
            &app,
            "devices",
            &cookie,
            Some(json!({"id": dev_id, "name": "东门球机"})),
        )
        .await
        .status(),
        201
    );
    assert_eq!(
        call(
            &app,
            "channels",
            &cookie,
            Some(
                json!({"device_id": dev_id, "code": "34020000001310000099", "name": "东门主通道"})
            ),
        )
        .await
        .status(),
        201
    );
    let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let listen_addr = sock.local_addr().unwrap();
    drop(sock);
    assert_eq!(
        call(
            &app,
            "sip/config",
            &cookie,
            Some(json!({
                "listen": listen_addr,
                "extern_ip": "203.0.113.42",
                "tcp": false,
                "platform_id": "34020000002000000001",
                "realm": "3402000000",
                "passwords": { dev_id: "SipSecretPass123" }
            })),
        )
        .await
        .status(),
        200
    );
    let sip_cfg_res = call(&app, "sip/config", &cookie, None).await;
    assert_eq!(sip_cfg_res.status(), 200);
    let sip_cfg_bytes = axum::body::to_bytes(sip_cfg_res.into_body(), 16 * 1024)
        .await
        .unwrap();
    let sip_cfg_json: Value = serde_json::from_slice(&sip_cfg_bytes).unwrap();
    assert_eq!(sip_cfg_json["extern_ip"], "203.0.113.42");

    assert_eq!(
        call(
            &app,
            &format!("devices/{dev_id}/config"),
            &cookie,
            Some(json!({"name": "东门球机-已更名"})),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        call(
            &app,
            &format!("devices/{dev_id}/delete"),
            &cookie,
            Some(json!({}))
        )
        .await
        .status(),
        204
    );
    let left_devs: i64 = wvp_storage::db::query_scalar("SELECT COUNT(*) FROM devices WHERE id=?")
        .bind(dev_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let left_chs: i64 =
        wvp_storage::db::query_scalar("SELECT COUNT(*) FROM channels WHERE device_id=?")
            .bind(dev_id)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(left_devs, 0);
    assert_eq!(left_chs, 0);
    let sip_disk = std::fs::read_to_string(&sip_path).unwrap();
    assert!(!sip_disk.contains(dev_id));

    // 4. Cloud record cross-container ZLM prefix mapping & traversal protection
    let rec_root = dir.path().join("records");
    let sub = rec_root.join("rtp").join("wvp_test");
    std::fs::create_dir_all(&sub).unwrap();
    let mp4 = sub.join("clip.mp4");
    std::fs::write(&mp4, b"ftypmp42").unwrap();
    assert!(
        crate::cloud_record::resolve_record_path(
            &rec_root,
            "/opt/media/bin/www/record/rtp/wvp_test/clip.mp4",
            None,
        )
        .is_some()
    );
    assert!(
        crate::cloud_record::resolve_record_path(
            &rec_root,
            "/opt/media/bin/www/record/../../wvp.db",
            None,
        )
        .is_none()
    );

    // 5. FFmpeg push token verification for *_h264 streams
    app.ffmpeg
        .register_test_token("wvp_demo_h264", "secret_push_tok_123456")
        .await;
    assert_eq!(
        app.ffmpeg
            .verify_push_token("wvp_demo_h264", Some("secret_push_tok_123456"))
            .await,
        Some(true)
    );
    assert_eq!(
        app.ffmpeg
            .verify_push_token("wvp_demo_h264", Some("wrong_tok"))
            .await,
        Some(false)
    );
    assert_eq!(
        app.ffmpeg.verify_push_token("wvp_demo_h264", None).await,
        Some(false)
    );

    // 6. Public share rate limiter blocks excessive requests with 429
    let limiter = auth::PublicRateLimiter::default();
    for _ in 0..60 {
        assert!(limiter.check("203.0.113.10").await.is_ok());
    }
    assert_eq!(
        limiter.check("203.0.113.10").await,
        Err(Code::TOO_MANY_REQUESTS)
    );
}

#[tokio::test]
async fn p0_3_paginated_devices_channels_delta_sse_and_reconnect_checksum() {
    let dir = tempfile::tempdir().unwrap();
    let app = init(&format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("p03.db").display()
    ))
    .await
    .unwrap();

    // 1. Setup admin
    let res = call(
        &app,
        "login",
        "",
        Some(json!({"password":"AdminPassword1234","setup":true})),
    )
    .await;
    assert_eq!(res.status(), 204);
    let cookie = res.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let mut sub = app.events.subscribe();

    // 2. Capture initial sync/state checksum
    let s0_res = call(&app, "sync/state", &cookie, None).await;
    assert_eq!(s0_res.status(), 200);
    let s0: Value = serde_json::from_slice(
        &axum::body::to_bytes(s0_res.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(s0["devices_total"], 0);
    assert_eq!(s0["channels_total"], 0);

    // 3. Add 3 devices & verify delta SSE events + monotonic seq + paginated counts/status filter
    for idx in 1..=3 {
        let id = format!("3402000000132000000{idx}");
        assert_eq!(
            call(
                &app,
                "devices",
                &cookie,
                Some(json!({"id": id, "name": format!("摄像头-{idx}")})),
            )
            .await
            .status(),
            201
        );
        let ev = sub.try_recv().expect("must emit device_changed");
        assert_eq!(ev.kind, "device_changed");
        assert_eq!(ev.payload["action"], "add");
        assert!(ev.seq > 0);
    }

    // Add 3 channels on device 1 with civil_code & business_group
    let d1 = "34020000001320000001";
    for cidx in 1..=3 {
        assert_eq!(
            call(
                &app,
                "channels",
                &cookie,
                Some(json!({
                    "device_id": d1,
                    "code": format!("3402000000131000000{cidx}"),
                    "name": format!("通道-{cidx}"),
                    "civil_code": if cidx <= 2 { "340200" } else { "110100" },
                    "business_group": "grp-a",
                    "status": if cidx == 3 { "OFF" } else { "ON" }
                })),
            )
            .await
            .status(),
            201
        );
    }

    // Paginated devices response carries counts + seq + status filtering
    let dp_res = call(&app, "devices?page=1&page_size=2&status=all", &cookie, None).await;
    assert_eq!(dp_res.status(), 200);
    let dp: Value = serde_json::from_slice(
        &axum::body::to_bytes(dp_res.into_body(), 16 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(dp["total"], 3);
    assert_eq!(dp["items"].as_array().unwrap().len(), 2);
    assert_eq!(dp["counts"]["total"], 3);
    assert!(dp["seq"].as_u64().unwrap() >= 3);

    // Paginated channels response filters by civil_code + status and returns seq
    let cp_res = call(
        &app,
        "channels?page=1&page_size=1&civil_code=340200&status=ON",
        &cookie,
        None,
    )
    .await;
    assert_eq!(cp_res.status(), 200);
    let cp: Value = serde_json::from_slice(
        &axum::body::to_bytes(cp_res.into_body(), 16 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(cp["total"], 2);
    assert_eq!(cp["items"].as_array().unwrap().len(), 1);
    assert!(cp["seq"].as_u64().unwrap() >= 3);

    // Reconnect consistency check: checksum and counts MUST change after mutations
    let s1_res = call(&app, "sync/state", &cookie, None).await;
    assert_eq!(s1_res.status(), 200);
    let s1: Value = serde_json::from_slice(
        &axum::body::to_bytes(s1_res.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(s1["devices_total"], 3);
    assert_eq!(s1["channels_total"], 3);
    assert_ne!(s1["checksum"], s0["checksum"]);
    assert!(s1["seq"].as_u64().unwrap() > s0["seq"].as_u64().unwrap());
}

#[tokio::test]
async fn p0_4_wall_presets_per_account_isolation_and_restore_permission_recheck() {
    let dir = tempfile::tempdir().unwrap();
    let app = init(&format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("p04.db").display()
    ))
    .await
    .unwrap();

    // 1. Setup admin, device, two channels
    let r = call(
        &app,
        "login",
        "",
        Some(json!({"password":"AdminPassword1234","setup":true})),
    )
    .await;
    assert_eq!(r.status(), 204);
    let admin_cookie = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let dev = "34020000001320000044";
    assert_eq!(
        call(
            &app,
            "devices",
            &admin_cookie,
            Some(json!({"id": dev, "name": "四分屏测试机"}))
        )
        .await
        .status(),
        201
    );
    let c1_res = call(
        &app,
        "channels",
        &admin_cookie,
        Some(json!({"device_id": dev, "code": "34020000001310000001", "name": "东门"})),
    )
    .await;
    assert_eq!(c1_res.status(), 201);
    let c1: Value = serde_json::from_slice(
        &axum::body::to_bytes(c1_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    let ch1 = c1["id"].as_str().unwrap().to_owned();

    let c2_res = call(
        &app,
        "channels",
        &admin_cookie,
        Some(json!({"device_id": dev, "code": "34020000001310000002", "name": "西门"})),
    )
    .await;
    assert_eq!(c2_res.status(), 201);
    let c2: Value = serde_json::from_slice(
        &axum::body::to_bytes(c2_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    let ch2 = c2["id"].as_str().unwrap().to_owned();

    // 2. Create role 'guard' with live:play on both ch1 & ch2, and users 'alice' + 'bob'
    assert_eq!(
        call(
            &app,
            "roles",
            &admin_cookie,
            Some(json!({
                "name": "guard",
                "description": "值守员",
                "actions": ["device:list", "live:play"],
                "scopes": [ch1, ch2]
            })),
        )
        .await
        .status(),
        200
    );
    for u in ["alice", "bob"] {
        assert_eq!(
            call(
                &app,
                "users",
                &admin_cookie,
                Some(json!({
                    "username": u,
                    "password": "GuardPassword1234",
                    "roles": ["guard"]
                })),
            )
            .await
            .status(),
            201
        );
    }

    let alice_login = call(
        &app,
        "login",
        "",
        Some(json!({"username": "alice", "password": "GuardPassword1234"})),
    )
    .await;
    assert_eq!(alice_login.status(), 204);
    let alice_cookie = alice_login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let bob_login = call(
        &app,
        "login",
        "",
        Some(json!({"username": "bob", "password": "GuardPassword1234"})),
    )
    .await;
    assert_eq!(bob_login.status(), 204);
    let bob_cookie = bob_login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    // 3. Alice saves a 4-split preset containing ch1 & ch2
    let save_res = call(
        &app,
        "wall-presets",
        &alice_cookie,
        Some(json!({
            "name": "夜班四分屏",
            "layout": 4,
            "profile_policy": "auto",
            "proto": "flv",
            "slots": { "0": ch1, "1": ch2 }
        })),
    )
    .await;
    assert_eq!(save_res.status(), 201);
    let saved: Value = serde_json::from_slice(
        &axum::body::to_bytes(save_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    let preset_id = saved["id"].as_str().unwrap().to_owned();

    // 4. Bob MUST NOT see, restore, or delete Alice's preset (per-account isolation)
    let bob_list_res = call(&app, "wall-presets", &bob_cookie, None).await;
    let bob_list: Value = serde_json::from_slice(
        &axum::body::to_bytes(bob_list_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(bob_list.as_array().unwrap().len(), 0);
    assert_eq!(
        call(
            &app,
            &format!("wall-presets/{preset_id}/restore"),
            &bob_cookie,
            Some(json!({}))
        )
        .await
        .status(),
        404
    );
    assert_eq!(
        call(
            &app,
            &format!("wall-presets/{preset_id}/delete"),
            &bob_cookie,
            Some(json!({}))
        )
        .await
        .status(),
        404
    );

    // 5. Admin narrows 'guard' scope to ONLY ch1 (revoking ch2)
    assert_eq!(
        call(
            &app,
            "roles",
            &admin_cookie,
            Some(json!({
                "name": "guard",
                "description": "缩权后值守员",
                "actions": ["device:list", "live:play"],
                "scopes": [ch1]
            })),
        )
        .await
        .status(),
        200
    );

    // 6. Alice restores her preset -> ch1 restored, ch2 stripped into denied list!
    let rest_res = call(
        &app,
        &format!("wall-presets/{preset_id}/restore"),
        &alice_cookie,
        Some(json!({})),
    )
    .await;
    assert_eq!(rest_res.status(), 200);
    let rest: Value = serde_json::from_slice(
        &axum::body::to_bytes(rest_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(rest["restored"]["0"], ch1);
    assert!(rest["restored"].get("1").is_none());
    let denied = rest["denied"].as_array().unwrap();
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0]["channel_id"], ch2);
    assert_eq!(denied[0]["reason"], "permission_revoked");
}

#[tokio::test]
async fn p1_6_batch_ops_task_center_and_multi_channel_timeline_rbac() {
    let dir = tempfile::tempdir().unwrap();
    let app = init(&format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("p16.db").display()
    ))
    .await
    .unwrap();

    // 1. Setup admin, 2 devices & 2 channels with cloud records
    let r = call(
        &app,
        "login",
        "",
        Some(json!({"password":"AdminPassword1234","setup":true})),
    )
    .await;
    assert_eq!(r.status(), 204);
    let admin_cookie = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let d1 = "34020000001320000101";
    let d2 = "34020000001320000102";
    for (id, name) in [(d1, "一区摄像机"), (d2, "二区摄像机")] {
        assert_eq!(
            call(
                &app,
                "devices",
                &admin_cookie,
                Some(json!({"id": id, "name": name}))
            )
            .await
            .status(),
            201
        );
    }
    let c1_res = call(
        &app,
        "channels",
        &admin_cookie,
        Some(json!({"device_id": d1, "code": "34020000001310000101", "name": "一区通道"})),
    )
    .await;
    let ch1 = serde_json::from_slice::<Value>(
        &axum::body::to_bytes(c1_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let c2_res = call(
        &app,
        "channels",
        &admin_cookie,
        Some(json!({"device_id": d2, "code": "34020000001310000102", "name": "二区通道"})),
    )
    .await;
    let ch2 = serde_json::from_slice::<Value>(
        &axum::body::to_bytes(c2_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Seed cloud records for both channels
    for (rid, cid, st) in [("r1", &ch1, 1700000100i64), ("r2", &ch2, 1700000200i64)] {
        wvp_storage::db::query(
            "INSERT INTO cloud_records(id,channel_id,stream_id,file_name,file_path,file_size,start_time,duration,storage_kind) VALUES(?,?,?,?,?,?,?,120,'local')",
        )
        .bind(rid)
        .bind(cid)
        .bind(format!("wvp_{rid}"))
        .bind(format!("{rid}.mp4"))
        .bind(format!("data/records/{rid}.mp4"))
        .bind(4096i64)
        .bind(st)
        .execute(&app.db)
        .await
        .unwrap();
    }

    // Create restricted operator who only has scope on d1 / ch1
    assert_eq!(
        call(
            &app,
            "roles",
            &admin_cookie,
            Some(json!({
                "name": "zone1",
                "description": "仅一区",
                "actions": ["device:list", "device:add", "live:play"],
                "scopes": [format!("device:{d1}"), ch1]
            })),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        call(
            &app,
            "users",
            &admin_cookie,
            Some(json!({"username": "op1", "password": "Op1Password12345", "roles": ["zone1"]})),
        )
        .await
        .status(),
        201
    );
    let op_login = call(
        &app,
        "login",
        "",
        Some(json!({"username": "op1", "password": "Op1Password12345"})),
    )
    .await;
    let op_cookie = op_login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    // 2. Operator runs batch-ops on [d1, d2]: d1 is authorized (offline), d2 MUST be recorded as denied!
    let bo_res = call(
        &app,
        "tasks/batch-ops",
        &op_cookie,
        Some(json!({"kind": "catalog_sync", "device_ids": [d1, d2]})),
    )
    .await;
    assert_eq!(bo_res.status(), 200);
    let bo: Value = serde_json::from_slice(
        &axum::body::to_bytes(bo_res.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(bo["total"], 2);
    assert_eq!(bo["details"][0]["result"], "offline");
    assert_eq!(bo["details"][1]["result"], "denied");

    // 3. Task Center lists persisted ops_task
    let tc_res = call(&app, "tasks", &op_cookie, None).await;
    assert_eq!(tc_res.status(), 200);
    let tc: Value = serde_json::from_slice(
        &axum::body::to_bytes(tc_res.into_body(), 16 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(tc["ops_tasks"].as_array().unwrap().len(), 1);
    assert_eq!(tc["ops_tasks"][0]["kind"], "catalog_sync");

    // 4. Multi-channel timeline returns ONLY ch1 for op1 (ch2 filtered out by RBAC!), and BOTH for admin
    let tl_op = call(
        &app,
        &format!("cloud-records/timeline?channel_ids={ch1},{ch2}&start=1700000000&end=1700001000"),
        &op_cookie,
        None,
    )
    .await;
    assert_eq!(tl_op.status(), 200);
    let tl_op_json: Value =
        serde_json::from_slice(&axum::body::to_bytes(tl_op.into_body(), 8192).await.unwrap())
            .unwrap();
    assert_eq!(tl_op_json["tracks"].as_array().unwrap().len(), 1);
    assert_eq!(tl_op_json["tracks"][0]["channel_id"], ch1);
    assert_eq!(
        tl_op_json["tracks"][0]["segments"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let tl_adm = call(
        &app,
        &format!("cloud-records/timeline?channel_ids={ch1},{ch2}&start=1700000000&end=1700001000"),
        &admin_cookie,
        None,
    )
    .await;
    let tl_adm_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(tl_adm.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(tl_adm_json["tracks"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn runtime_storage_refuses_fallback_without_exposing_urls() {
    assert!(store::parse_storage_config(None, None, Some("postgres")).is_err());
    let cfg = store::parse_storage_config(None, None, None).unwrap();
    let rs = runtime_storage(&cfg).await.unwrap();
    assert!(!rs.is_redis() && !rs.is_postgres());
    for (db, session) in [
        ("postgres://user:private@localhost/db", "database"),
        ("sqlite::memory:", "rediss://:private@localhost:6379"),
        ("sqlite::memory:", "redis://:private@localhost"),
        ("sqlite::memory:", "memory"),
    ] {
        let cfg = store::parse_storage_config(None, Some(db), Some(session)).unwrap();
        let Err(message) = runtime_storage(&cfg).await else {
            panic!("unexpected session fallback");
        };
        assert!(!message.contains("private"));
    }
}

#[tokio::test]
async fn redis_startup_requires_pong_after_auth_and_select() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    for ok in [true, false] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("redis://:pw@{}/2", listener.local_addr().unwrap());
        let cfg = store::parse_storage_config(None, None, Some(&url)).unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            for (cmd, reply) in [
                ("*2\r\n$4\r\nAUTH\r\n$2\r\npw\r\n", "+OK\r\n"),
                ("*2\r\n$6\r\nSELECT\r\n$1\r\n2\r\n", "+OK\r\n"),
                (
                    "*1\r\n$4\r\nPING\r\n",
                    if ok { "+PONG\r\n" } else { "-ERR denied\r\n" },
                ),
            ] {
                let mut buf = vec![0; cmd.len()];
                socket.read_exact(&mut buf).await.unwrap();
                assert_eq!(buf, cmd.as_bytes());
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let result = runtime_storage(&cfg).await;
        if ok {
            assert!(result.is_ok_and(|r| r.is_redis() && !r.is_postgres()));
        } else {
            assert!(result.is_err());
        }
        task.await.unwrap();
    }
}

#[tokio::test]
async fn p1_7_sa_token_dynamic_revocation_across_live_playback_talk_sse_and_redis() {
    use futures_core::Stream;
    use std::pin::Pin;
    use std::task::Poll;

    let dir = tempfile::tempdir().unwrap();
    let db_url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("p17_revoke.db").display()
    );
    let app = init(&db_url).await.unwrap();

    // 1. Setup admin, device, two channels, watcher role, and two operators.
    let setup = call(
        &app,
        "login",
        "",
        Some(json!({"password":"AdminPassword1234","setup":true})),
    )
    .await;
    assert_eq!(setup.status(), Code::NO_CONTENT);
    let admin_cookie = cookie(&setup);

    let dev_id = "34020000001320007701";
    assert_eq!(
        call(
            &app,
            "devices",
            &admin_cookie,
            Some(json!({"id": dev_id, "name": "撤权测试NVR"})),
        )
        .await
        .status(),
        Code::CREATED
    );
    for (cid, code, name) in [
        ("ch-rev-1", "34020000001310007701", "东门通道1"),
        ("ch-rev-2", "34020000001310007702", "西门通道2"),
    ] {
        wvp_storage::db::query(
            "INSERT INTO channels(channel_id,device_id,code,name,parent,status,revision) VALUES(?,?,?,?,?,'ON',1)",
        )
        .bind(cid)
        .bind(dev_id)
        .bind(code)
        .bind(name)
        .bind(dev_id)
        .execute(&app.db)
        .await
        .unwrap();
    }

    assert_eq!(
        call(
            &app,
            "roles",
            &admin_cookie,
            Some(json!({
                "name": "watcher",
                "description": "动态撤权测试角色",
                "actions": ["device:list", "live:play", "ptz:control"],
                "scopes": ["ch-rev-1", "ch-rev-2"],
            })),
        )
        .await
        .status(),
        Code::OK
    );
    for u in ["op_rev", "op_dis"] {
        assert_eq!(
            call(
                &app,
                "users",
                &admin_cookie,
                Some(
                    json!({"username": u, "password": "OperatorPassword123", "roles": ["watcher"]})
                ),
            )
            .await
            .status(),
            Code::CREATED
        );
    }

    // 2. Multi-session login for op_rev: web cookie + compat Bearer access-token.
    let op_login = call(
        &app,
        "login",
        "",
        Some(json!({"username": "op_rev", "password": "OperatorPassword123"})),
    )
    .await;
    assert_eq!(op_login.status(), Code::NO_CONTENT);
    let op_cookie = cookie(&op_login);
    let op_tok = op_cookie.strip_prefix("wvp=").unwrap().to_owned();

    let (compat_tok, _, _) = auth::login_issue_token(&app, "op_rev", "OperatorPassword123")
        .await
        .unwrap();
    let compat_tv = TokenValue::new(&compat_tok);
    assert!(
        auth::authorize_with_token(&app, &compat_tv, "live:play", "ch-rev-2")
            .await
            .is_ok()
    );

    // 3. Mock ZLM capturing /index/api/kick_session.
    let (kick_tx, mut kick_rx) = tokio::sync::mpsc::channel::<String>(16);
    let zlm_app = Router::new().route(
        "/index/api/kick_session",
        post(move |body: String| {
            let kick_tx = kick_tx.clone();
            async move {
                let _ = kick_tx.send(body).await;
                Json(json!({"code": 0}))
            }
        }),
    );
    let zlm_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let zlm_addr = zlm_listener.local_addr().unwrap();
    let zlm_srv = tokio::spawn(async move {
        axum::serve(zlm_listener, zlm_app).await.unwrap();
    });
    let media = zlm::Media::local(zlm_addr);

    // Attach active live AND playback sessions on both ch-rev-1 and ch-rev-2.
    let (lease_l1, stream_l1) = app
        .live
        .seed_ready_for_test("ch-rev-1", &op_tok, "op_rev", media.clone())
        .await;
    let tok_l1 = app
        .live
        .issue_token("ch-rev-1", &lease_l1, &op_tok)
        .await
        .unwrap();
    assert!(
        app.live
            .authorize_play(&stream_l1, &tok_l1, "zlm-live-1")
            .await
    );

    let (lease_l2, stream_l2) = app
        .live
        .seed_ready_for_test("ch-rev-2", &op_tok, "op_rev", media.clone())
        .await;
    let tok_l2 = app
        .live
        .issue_token("ch-rev-2", &lease_l2, &op_tok)
        .await
        .unwrap();
    assert!(
        app.live
            .authorize_play(&stream_l2, &tok_l2, "zlm-live-2")
            .await
    );
    app.record
        .insert_ready_playback_for_test(
            "lease-p1",
            "ch-rev-1",
            &op_tok,
            "op_rev",
            "wvp_pb_1",
            "zlm-pb-1",
            media.clone(),
        )
        .await;
    app.record
        .insert_ready_playback_for_test(
            "lease-p2",
            "ch-rev-2",
            &op_tok,
            "op_rev",
            "wvp_pb_2",
            "zlm-pb-2",
            media.clone(),
        )
        .await;

    // 4. Open SSE stream for op_rev before role narrowing.
    let sse_res = call(&app, "events", &op_cookie, None).await;
    assert_eq!(sse_res.status(), Code::OK);
    let mut sse_body = sse_res.into_body().into_data_stream();

    async fn read_sse_chunk(
        stream: &mut (impl Stream<Item = Result<axum::body::Bytes, axum::Error>> + Unpin),
        ms: u64,
    ) -> Option<String> {
        tokio::time::timeout(
            std::time::Duration::from_millis(ms),
            std::future::poll_fn(|cx| match Pin::new(&mut *stream).poll_next(cx) {
                Poll::Ready(Some(Ok(b))) => {
                    Poll::Ready(Some(String::from_utf8_lossy(&b).into_owned()))
                }
                Poll::Ready(None) => Poll::Ready(None),
                Poll::Ready(Some(Err(_))) => Poll::Ready(None),
                Poll::Pending => Poll::Pending,
            }),
        )
        .await
        .ok()
        .flatten()
    }

    let connected = read_sse_chunk(&mut sse_body, 1500)
        .await
        .unwrap_or_default();
    assert!(
        connected.contains("connected"),
        "expected connected frame: {connected}"
    );

    // 5. Role scope narrowing: remove ch-rev-2 from watcher.
    assert_eq!(
        call(
            &app,
            "roles",
            &admin_cookie,
            Some(json!({
                "name": "watcher",
                "description": "仅保留东门通道1",
                "actions": ["device:list", "live:play", "ptz:control"],
                "scopes": ["ch-rev-1"],
            })),
        )
        .await
        .status(),
        Code::OK
    );

    // Both live AND playback ZLM sessions for ch-rev-2 MUST be kicked immediately; ch-rev-1 stays alive!
    let mut kicked_bodies = Vec::new();
    for _ in 0..2 {
        let body = tokio::time::timeout(std::time::Duration::from_secs(2), kick_rx.recv())
            .await
            .expect("expected kick for revoked channel")
            .unwrap();
        kicked_bodies.push(body);
    }
    assert!(
        kicked_bodies.iter().any(|b| b.contains("id=zlm-live-2")),
        "{kicked_bodies:?}"
    );
    assert!(
        kicked_bodies.iter().any(|b| b.contains("id=zlm-pb-2")),
        "{kicked_bodies:?}"
    );
    assert!(
        kick_rx.try_recv().is_err(),
        "ch-rev-1 must not be kicked yet"
    );
    assert!(app.record.has_playback_for_test("lease-p1").await);
    assert!(!app.record.has_playback_for_test("lease-p2").await);

    // Compat token MUST also immediately lose ch-rev-2 access while keeping ch-rev-1.
    assert_eq!(
        auth::authorize_with_token(&app, &compat_tv, "live:play", "ch-rev-2").await,
        Err(Code::FORBIDDEN)
    );
    assert!(
        auth::authorize_with_token(&app, &compat_tv, "live:play", "ch-rev-1")
            .await
            .is_ok()
    );

    // Publish event for revoked ch-rev-2 then allowed ch-rev-1: SSE MUST drop ch-rev-2 and deliver ch-rev-1!
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    app.events
        .publish_channels_changed("", Some("ch-rev-2"), "updated");
    app.events
        .publish_channels_changed("", Some("ch-rev-1"), "updated");
    let sse_ev = read_sse_chunk(&mut sse_body, 1500)
        .await
        .unwrap_or_default();
    assert!(
        sse_ev.contains("ch-rev-1"),
        "expected ch-rev-1 frame: {sse_ev}"
    );
    assert!(
        !sse_ev.contains("ch-rev-2"),
        "revoked ch-rev-2 must be filtered: {sse_ev}"
    );

    // 6. Action revocation: remove ptz:control -> Sa-Token permissions update immediately!
    assert_eq!(
        call(
            &app,
            "roles",
            &admin_cookie,
            Some(json!({
                "name": "watcher",
                "description": "仅查看",
                "actions": ["device:list", "live:play"],
                "scopes": ["ch-rev-1"],
            })),
        )
        .await
        .status(),
        Code::OK
    );
    assert_eq!(
        auth::authorize_with_token(&app, &compat_tv, "ptz:control", "ch-rev-1").await,
        Err(Code::FORBIDDEN)
    );

    // 7. Kick op_rev: invalidates BOTH cookie and compat token, kicks remaining live+playback, and closes SSE!
    let kick_res = call(&app, "users/op_rev/kick", &admin_cookie, Some(json!({}))).await;
    assert_eq!(kick_res.status(), Code::OK);
    let kick_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(kick_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(kick_json["revoked_leases"], 1);
    assert_eq!(kick_json["revoked_playbacks"], 1);

    let mut kicked_final = Vec::new();
    for _ in 0..2 {
        let body = tokio::time::timeout(std::time::Duration::from_secs(2), kick_rx.recv())
            .await
            .expect("expected kick on user kick")
            .unwrap();
        kicked_final.push(body);
    }
    assert!(
        kicked_final.iter().any(|b| b.contains("id=zlm-live-1")),
        "{kicked_final:?}"
    );
    assert!(
        kicked_final.iter().any(|b| b.contains("id=zlm-pb-1")),
        "{kicked_final:?}"
    );
    assert_eq!(
        auth::account_with_token(&app, &TokenValue::new(&op_tok)).await,
        Err(Code::UNAUTHORIZED)
    );
    assert_eq!(
        auth::account_with_token(&app, &compat_tv).await,
        Err(Code::UNAUTHORIZED)
    );
    let revoked_frame = read_sse_chunk(&mut sse_body, 1500)
        .await
        .unwrap_or_default();
    assert!(
        revoked_frame.contains("auth_revoked"),
        "expected SSE auth_revoked frame on kick, got: {revoked_frame}"
    );
    // Stream must terminate cleanly after auth_revoked.
    assert!(read_sse_chunk(&mut sse_body, 500).await.is_none());

    // 8. Disabling op_dis immediately revokes playback, cookie, and open SSE.
    let dis_login = call(
        &app,
        "login",
        "",
        Some(json!({"username": "op_dis", "password": "OperatorPassword123"})),
    )
    .await;
    assert_eq!(dis_login.status(), Code::NO_CONTENT);
    let dis_cookie = cookie(&dis_login);
    let dis_tok = dis_cookie.strip_prefix("wvp=").unwrap().to_owned();
    app.record
        .insert_ready_playback_for_test(
            "lease-dis",
            "ch-rev-1",
            &dis_tok,
            "op_dis",
            "wvp_pb_dis",
            "zlm-pb-dis",
            media.clone(),
        )
        .await;
    let dis_sse = call(&app, "events", &dis_cookie, None).await;
    assert_eq!(dis_sse.status(), Code::OK);
    let mut dis_stream = dis_sse.into_body().into_data_stream();
    let _ = read_sse_chunk(&mut dis_stream, 1000).await;

    assert_eq!(
        call(
            &app,
            "users/op_dis/access",
            &admin_cookie,
            Some(json!({"roles": ["watcher"], "disabled": true})),
        )
        .await
        .status(),
        Code::NO_CONTENT
    );
    let dis_kick = tokio::time::timeout(std::time::Duration::from_secs(2), kick_rx.recv())
        .await
        .expect("expected playback kick on disable")
        .unwrap();
    assert!(dis_kick.contains("id=zlm-pb-dis"), "{dis_kick}");
    assert_eq!(
        auth::account_with_token(&app, &TokenValue::new(&dis_tok)).await,
        Err(Code::UNAUTHORIZED)
    );
    let dis_revoked = read_sse_chunk(&mut dis_stream, 1500)
        .await
        .unwrap_or_default();
    assert!(dis_revoked.contains("auth_revoked"), "{dis_revoked}");

    zlm_srv.abort();

    // 9. Verify Sa-Token dynamic permission update + kick_out over non-SQLite RedisStore (in-memory RESP2 mock).
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let kv = Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::<
        String,
        String,
    >::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redis_url = format!("redis://{}/0", listener.local_addr().unwrap());
    let kv_srv = kv.clone();
    let redis_task = tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else {
                break;
            };
            let kv = kv_srv.clone();
            tokio::spawn(async move {
                let (rh, mut wh) = sock.into_split();
                let mut r = BufReader::new(rh);
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).await.unwrap_or(0) == 0 {
                        break;
                    }
                    let count: usize = line
                        .trim()
                        .strip_prefix('*')
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                    let mut args = Vec::with_capacity(count);
                    for _ in 0..count {
                        let mut len_line = String::new();
                        if r.read_line(&mut len_line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        let len: usize = len_line
                            .trim()
                            .strip_prefix('$')
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(0);
                        let mut buf = vec![0u8; len + 2];
                        if r.read_exact(&mut buf).await.is_err() {
                            return;
                        }
                        args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
                    }
                    let cmd = args
                        .first()
                        .map(|s| s.to_ascii_uppercase())
                        .unwrap_or_default();
                    let resp = match cmd.as_str() {
                        "PING" => "+PONG\r\n".to_owned(),
                        "SELECT" => "+OK\r\n".to_owned(),
                        "GET" => {
                            let map = kv.lock().await;
                            match args.get(1).and_then(|k| map.get(k)) {
                                Some(v) => format!("${}\r\n{}\r\n", v.len(), v),
                                None => "$-1\r\n".to_owned(),
                            }
                        }
                        "SET" => {
                            if let (Some(k), Some(v)) = (args.get(1), args.get(2)) {
                                kv.lock().await.insert(k.clone(), v.clone());
                            }
                            "+OK\r\n".to_owned()
                        }
                        "DEL" => {
                            let mut map = kv.lock().await;
                            let removed = args.get(1).and_then(|k| map.remove(k)).is_some();
                            format!(":{}\r\n", usize::from(removed))
                        }
                        "EXISTS" => {
                            let map = kv.lock().await;
                            let ex = args.get(1).is_some_and(|k| map.contains_key(k));
                            format!(":{}\r\n", usize::from(ex))
                        }
                        "EXPIRE" | "PEXPIRE" => ":1\r\n".to_owned(),
                        "PTTL" => ":60000\r\n".to_owned(),
                        "RPUSH" => {
                            let mut map = kv.lock().await;
                            let k = args[1].clone();
                            let mut list: Vec<String> = map
                                .get(&k)
                                .and_then(|s| serde_json::from_str(s).ok())
                                .unwrap_or_default();
                            for item in args.iter().skip(2) {
                                list.push(item.clone());
                            }
                            let n = list.len();
                            map.insert(k, serde_json::to_string(&list).unwrap());
                            format!(":{n}\r\n")
                        }
                        "LRANGE" => {
                            let map = kv.lock().await;
                            let list: Vec<String> = args
                                .get(1)
                                .and_then(|k| map.get(k))
                                .and_then(|s| serde_json::from_str(s).ok())
                                .unwrap_or_default();
                            let mut out = format!("*{}\r\n", list.len());
                            for item in list {
                                out.push_str(&format!("${}\r\n{}\r\n", item.len(), item));
                            }
                            out
                        }
                        "LREM" => {
                            let mut map = kv.lock().await;
                            if let (Some(k), Some(val)) = (args.get(1), args.get(3)) {
                                let mut list: Vec<String> = map
                                    .get(k)
                                    .and_then(|s| serde_json::from_str(s).ok())
                                    .unwrap_or_default();
                                let before = list.len();
                                list.retain(|x| x != val);
                                let removed = before - list.len();
                                map.insert(k.clone(), serde_json::to_string(&list).unwrap());
                                format!(":{removed}\r\n")
                            } else {
                                ":0\r\n".to_owned()
                            }
                        }
                        "LLEN" => {
                            let map = kv.lock().await;
                            let len = args
                                .get(1)
                                .and_then(|k| map.get(k))
                                .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
                                .map(|v| v.len())
                                .unwrap_or(0);
                            format!(":{len}\r\n")
                        }
                        _ => "+OK\r\n".to_owned(),
                    };
                    if wh.write_all(resp.as_bytes()).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    let redis_cfg = store::redis::RedisConfig::parse_url(&redis_url).unwrap();
    let redis_store = store::redis::RedisStore::new(redis_cfg);
    let redis_app = init_with_storage(
        &format!(
            "sqlite://{}?mode=rwc",
            dir.path().join("p17_redis.db").display()
        ),
        Some(redis_store),
    )
    .await
    .unwrap();
    assert_eq!(redis_app.session_kind, "redis");
    let r_setup = call(
        &redis_app,
        "login",
        "",
        Some(json!({"password":"AdminPassword1234","setup":true})),
    )
    .await;
    assert_eq!(r_setup.status(), Code::NO_CONTENT);
    let r_admin = cookie(&r_setup);
    assert_eq!(
        call(
            &redis_app,
            "roles",
            &r_admin,
            Some(
                json!({"name": "r_op", "actions": ["device:list", "ptz:control"], "scopes": ["*"]})
            ),
        )
        .await
        .status(),
        Code::OK
    );
    assert_eq!(
        call(
            &redis_app,
            "users",
            &r_admin,
            Some(json!({"username": "redis_user", "password": "OperatorPassword123", "roles": ["r_op"]})),
        )
        .await
        .status(),
        Code::CREATED
    );
    let r_u_login = call(
        &redis_app,
        "login",
        "",
        Some(json!({"username": "redis_user", "password": "OperatorPassword123"})),
    )
    .await;
    let r_u_tok = TokenValue::new(cookie(&r_u_login).strip_prefix("wvp=").unwrap());
    assert!(
        auth::authorize_with_token(&redis_app, &r_u_tok, "ptz:control", "*")
            .await
            .is_ok()
    );
    // Shrink role on Redis-backed Sa-Token -> immediately forbidden!
    assert_eq!(
        call(
            &redis_app,
            "roles",
            &r_admin,
            Some(json!({"name": "r_op", "actions": ["device:list"], "scopes": ["*"]})),
        )
        .await
        .status(),
        Code::OK
    );
    assert_eq!(
        auth::authorize_with_token(&redis_app, &r_u_tok, "ptz:control", "*").await,
        Err(Code::FORBIDDEN)
    );
    // Kick user on Redis-backed Sa-Token -> immediately unauthorized!
    assert_eq!(
        call(
            &redis_app,
            "users/redis_user/kick",
            &r_admin,
            Some(json!({}))
        )
        .await
        .status(),
        Code::OK
    );
    assert_eq!(
        auth::account_with_token(&redis_app, &r_u_tok).await,
        Err(Code::UNAUTHORIZED)
    );
    redis_task.abort();
}

#[tokio::test]
async fn p1_7_online_backup_integrity_tamper_detection_and_restore_drill() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("live.db");
    let db_url = format!("sqlite://{}?mode=rwc", db_path.display());
    let mut app = init(&db_url).await.unwrap();
    app.backup_dir = dir.path().join("backups");

    // 1. Seed admin, operator, device, channel, wall preset, and ops task.
    let setup = call(
        &app,
        "login",
        "",
        Some(json!({"password":"AdminPassword1234","setup":true})),
    )
    .await;
    assert_eq!(setup.status(), Code::NO_CONTENT);
    let admin_cookie = cookie(&setup);

    assert_eq!(
        call(
            &app,
            "roles",
            &admin_cookie,
            Some(json!({"name": "viewer", "actions": ["device:list"], "scopes": ["*"]})),
        )
        .await
        .status(),
        Code::OK
    );
    assert_eq!(
        call(
            &app,
            "users",
            &admin_cookie,
            Some(
                json!({"username": "viewer1", "password": "ViewerPassword123", "roles": ["viewer"]})
            ),
        )
        .await
        .status(),
        Code::CREATED
    );
    let v_login = call(
        &app,
        "login",
        "",
        Some(json!({"username": "viewer1", "password": "ViewerPassword123"})),
    )
    .await;
    let viewer_cookie = cookie(&v_login);

    let dev_id = "34020000001320008801";
    assert_eq!(
        call(
            &app,
            "devices",
            &admin_cookie,
            Some(json!({"id": dev_id, "name": "灾备演练NVR"})),
        )
        .await
        .status(),
        Code::CREATED
    );
    wvp_storage::db::query(
        "INSERT INTO channels(channel_id,device_id,code,name,parent,status,revision) VALUES('ch-bak-1',?,'34020000001310008801','灾备主通道',?,'ON',1)",
    )
    .bind(dev_id)
    .bind(dev_id)
    .execute(&app.db)
    .await
    .unwrap();
    assert_eq!(
        call(
            &app,
            "wall-presets",
            &admin_cookie,
            Some(json!({"name": "灾备监控预案", "layout": 4, "slots": {"0": "ch-bak-1"}})),
        )
        .await
        .status(),
        Code::CREATED
    );

    // 2. RBAC check: non-admin cannot inspect storage or trigger backups.
    assert_eq!(
        call(&app, "system/storage", &viewer_cookie, None)
            .await
            .status(),
        Code::FORBIDDEN
    );
    assert_eq!(
        call(&app, "system/backup", &viewer_cookie, Some(json!({})))
            .await
            .status(),
        Code::FORBIDDEN
    );

    // 3. Storage status reports SQLite WAL and live table counts.
    let st_res = call(&app, "system/storage", &admin_cookie, None).await;
    assert_eq!(st_res.status(), Code::OK);
    let st_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(st_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(st_json["database"], "sqlite");
    assert_eq!(st_json["journal_mode"], "wal");
    assert!(st_json["table_counts"]["wall_presets"].as_i64().unwrap() >= 1);

    // 4. Online VACUUM INTO backup + SHA-256 manifest + audit + ops_tasks.
    let bak_res = call(&app, "system/backup", &admin_cookie, Some(json!({}))).await;
    assert_eq!(bak_res.status(), Code::OK);
    let bak_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(bak_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(bak_json["integrity_ok"], true);
    assert_eq!(bak_json["foreign_keys_ok"], true);
    let file_name = bak_json["file"].as_str().unwrap().to_owned();
    assert!(file_name.ends_with(".db"));
    assert_eq!(bak_json["sha256"].as_str().unwrap().len(), 64);

    // 5. Reject path traversal on verify route, then pass legitimate isolated restore drill.
    assert_eq!(
        call(
            &app,
            "system/backup/verify",
            &admin_cookie,
            Some(json!({"file": "../live.db"})),
        )
        .await
        .status(),
        Code::BAD_REQUEST
    );
    let ver_res = call(
        &app,
        "system/backup/verify",
        &admin_cookie,
        Some(json!({"file": file_name})),
    )
    .await;
    assert_eq!(ver_res.status(), Code::OK);
    let ver_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(ver_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ver_json["ok"], true);
    assert_eq!(ver_json["sha256_matched"], true);
    assert_eq!(ver_json["integrity_ok"], true);
    assert_eq!(ver_json["foreign_keys_ok"], true);
    assert_eq!(ver_json["drill_schema_ok"], true);

    // 6. Tamper detection: corrupting bytes in a snapshot MUST fail verify AND block restore!
    let orig_bak = app.backup_dir.join(&file_name);
    let tampered = dir.path().join("tampered.db");
    std::fs::copy(&orig_bak, &tampered).unwrap();
    std::fs::copy(
        format!("{}.manifest.json", orig_bak.display()),
        format!("{}.manifest.json", tampered.display()),
    )
    .unwrap();
    let mut raw_bytes = std::fs::read(&tampered).unwrap();
    raw_bytes[0] ^= 0xFF;
    std::fs::write(&tampered, &raw_bytes).unwrap();
    let tamper_report = backup::verify_and_drill_restore(&tampered).await.unwrap();
    assert!(!tamper_report.ok);
    assert_eq!(tamper_report.sha256_matched, Some(false));
    assert!(
        backup::restore_sqlite_backup(&tampered, &dir.path().join("should_not_exist.db"))
            .await
            .is_err()
    );

    // 7. Full disaster recovery drill: restore verified backup into a target path that had stale data,
    //    then boot a fresh App against the restored DB and confirm 100% data recovery!
    let target_db = dir.path().join("restored_prod.db");
    std::fs::write(&target_db, b"stale broken db content").unwrap();
    let restore_rep = backup::restore_sqlite_backup(&orig_bak, &target_db)
        .await
        .unwrap();
    assert!(restore_rep.ok);
    assert!(restore_rep.pre_restore_backup.is_some());

    let restored_app = init(&format!("sqlite://{}?mode=rwc", target_db.display()))
        .await
        .unwrap();
    let restored_login = call(
        &restored_app,
        "login",
        "",
        Some(json!({"password": "AdminPassword1234"})),
    )
    .await;
    assert_eq!(restored_login.status(), Code::NO_CONTENT);
    let restored_cookie = cookie(&restored_login);
    let devs_res = call(&restored_app, "devices", &restored_cookie, None).await;
    let devs_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(devs_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(
        devs_json
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["id"] == dev_id && d["name"] == "灾备演练NVR")
    );
    let presets_res = call(&restored_app, "wall-presets", &restored_cookie, None).await;
    let presets_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(presets_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(
        presets_json
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "灾备监控预案")
    );
}

#[tokio::test]
async fn p1_7_postgres_main_service_runtime_smoke() {
    // 1. Always verify /healthz reports active database + session_backend on SQLite.
    let dir = tempfile::tempdir().unwrap();
    let sq_app = init(&format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("hz.db").display()
    ))
    .await
    .unwrap();
    let hz_req = axum::http::Request::builder()
        .uri("/healthz")
        .header("host", "127.0.0.1:18080")
        .body(axum::body::Body::empty())
        .unwrap();
    let hz_res = router(sq_app).oneshot(hz_req).await.unwrap();
    assert_eq!(hz_res.status(), Code::OK);
    let hz_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(hz_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(hz_json["status"], "ok");
    assert_eq!(hz_json["database"], "sqlite");
    assert_eq!(hz_json["session_backend"], "sqlite");

    // 2. When WVP_TEST_PG_URL is configured, boot the FULL wvp-server App directly on PostgreSQL!
    let Ok(pg_url) = std::env::var("WVP_TEST_PG_URL") else {
        return;
    };
    if pg_url.trim().is_empty() {
        return;
    }
    let cfg = store::parse_storage_config(None, Some(&pg_url), Some("postgres")).unwrap();
    let rs = runtime_storage(&cfg)
        .await
        .expect("PostgreSQL runtime_storage failed");
    assert!(rs.is_postgres());
    let mut pg_app = init_with_db(rs.pg_pool.unwrap(), rs.redis)
        .await
        .expect("PostgreSQL init_with_db failed");
    pg_app.backup_dir = dir.path().join("pg_backups");
    assert_eq!(pg_app.db_kind, "postgres");
    assert_eq!(pg_app.session_kind, "postgres");

    let check = backup::check_postgres_ready(&pg_url).await.unwrap();
    assert_eq!(check["status"], "ok");
    assert_eq!(check["sa_storage_probe"], "ok");

    let pg_hz_req = axum::http::Request::builder()
        .uri("/healthz")
        .header("host", "127.0.0.1:18080")
        .body(axum::body::Body::empty())
        .unwrap();
    let pg_hz = router(pg_app.clone()).oneshot(pg_hz_req).await.unwrap();
    assert_eq!(pg_hz.status(), Code::OK);
    let pg_hz_json: Value =
        serde_json::from_slice(&axum::body::to_bytes(pg_hz.into_body(), 4096).await.unwrap())
            .unwrap();
    assert_eq!(pg_hz_json["database"], "postgres");
    assert_eq!(pg_hz_json["session_backend"], "postgres");
}

#[tokio::test]
async fn production_hardening_bounded_limiters_sip_eviction_and_streaming_sha256() {
    use sha2::{Digest, Sha256};
    use std::collections::HashMap;
    use std::time::Duration;
    use tokio::time::Instant;

    // 1. LoginLimiter enforces strict memory bound under random username/IP flood
    //    while still throttling an active attacker with 429.
    let login_lim = auth::LoginLimiter::with_max_keys_for_test(8);
    for i in 0..40 {
        let user = format!("scan_user_{i}");
        let ip = format!("198.51.100.{}", (i % 200) + 1);
        login_lim.record_failure_with_ip(&user, Some(&ip)).await;
        assert!(
            login_lim.tracked_keys_for_test().await <= 9,
            "LoginLimiter map exceeded cap"
        );
    }
    for _ in 0..5 {
        login_lim
            .record_failure_with_ip("active_attacker", Some("203.0.113.77"))
            .await;
    }
    assert_eq!(
        login_lim
            .check_with_ip("active_attacker", Some("203.0.113.77"))
            .await,
        Err(Code::TOO_MANY_REQUESTS)
    );

    // 2. PublicRateLimiter stays strictly bounded under random IP flood.
    let pub_lim = auth::PublicRateLimiter::with_max_keys_for_test(8);
    for i in 0..50 {
        assert!(pub_lim.check(&format!("192.0.2.{i}")).await.is_ok());
        assert!(
            pub_lim.tracked_keys_for_test().await <= 8,
            "PublicRateLimiter map exceeded cap"
        );
    }

    // 3. SIP expiring cache prunes expired entries first and enforces hard cap.
    let now = Instant::now();
    let mut map: HashMap<String, Instant> = HashMap::new();
    for i in 0..10 {
        map.insert(format!("expired_{i}"), now - Duration::from_secs(5));
    }
    for i in 0..12 {
        map.insert(format!("live_{i}"), now + Duration::from_secs(10 + i));
    }
    sip::prune_expiring(&mut map, now, 8, |&exp| exp);
    assert!(map.len() < 8);
    assert!(!map.keys().any(|k| k.starts_with("expired_")));
    assert!(map.contains_key("live_11"));

    // 4. Streaming SHA-256 across multiple 64 KiB chunks matches reference digest exactly.
    let dir = tempfile::tempdir().unwrap();
    let big_file = dir.path().join("chunked.bin");
    let data: Vec<u8> = (0..(220 * 1024)).map(|i| (i % 251) as u8).collect();
    std::fs::write(&big_file, &data).unwrap();
    let expected_hex: String = Sha256::digest(&data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let (got_hex, got_len) = backup::sha256_file(big_file).await.unwrap();
    assert_eq!(got_len, data.len() as u64);
    assert_eq!(got_hex, expected_hex);
}

#[tokio::test]
async fn channel_gb_edit_upstream_binding_and_cascade_cold_start_onvif() {
    let dir = tempfile::tempdir().unwrap();
    let app = init(&format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("onvif_gb_cas.db").display()
    ))
    .await
    .unwrap();

    // 1. Setup admin + restricted viewer user for RBAC check.
    let setup = call(
        &app,
        "login",
        "",
        Some(json!({"password": "AdminPassword1234", "setup": true})),
    )
    .await;
    assert_eq!(setup.status(), Code::NO_CONTENT);
    let admin_cookie = cookie(&setup);

    assert_eq!(
        call(
            &app,
            "roles",
            &admin_cookie,
            Some(json!({"name": "readonly", "actions": ["device:list"], "scopes": ["*"]})),
        )
        .await
        .status(),
        Code::OK
    );
    assert_eq!(
        call(
            &app,
            "users",
            &admin_cookie,
            Some(json!({"username": "ro_user", "password": "ViewerPassword123", "roles": ["readonly"]})),
        )
        .await
        .status(),
        Code::CREATED
    );
    let ro_login = call(
        &app,
        "login",
        "",
        Some(json!({"username": "ro_user", "password": "ViewerPassword123"})),
    )
    .await;
    let ro_cookie = cookie(&ro_login);

    // 2. Seed an ONVIF device + channel + profile in DB.
    let onvif_gb_dev = "82000000001320000001";
    let onvif_ch_id = "ch-onvif-gb-1";
    let onvif_stream = "wvp_onvif_cold1";
    wvp_storage::db::query(
        "INSERT INTO devices(id,name,source_type) VALUES(?,'ONVIF-海康','onvif')",
    )
    .bind(onvif_gb_dev)
    .execute(&app.db)
    .await
    .unwrap();
    wvp_storage::db::query(
        "INSERT INTO onvif_devices(id,name,xaddr,username,password,gb_device_id,status) VALUES('od-1','ONVIF-海康','http://127.0.0.1:9999/onvif/device_service','admin','pw123',?,'online')",
    )
    .bind(onvif_gb_dev)
    .execute(&app.db)
    .await
    .unwrap();
    wvp_storage::db::query(
        "INSERT INTO channels(channel_id,device_id,code,name,parent,civil_code,business_group,source_type,status,revision) VALUES(?,?,'82000000001310000001','默认ONVIF通道',?,'','','onvif','ON',1)",
    )
    .bind(onvif_ch_id)
    .bind(onvif_gb_dev)
    .bind(onvif_gb_dev)
    .execute(&app.db)
    .await
    .unwrap();
    wvp_storage::db::query(
        "INSERT INTO onvif_profiles(id,onvif_device_id,channel_id,profile_token,name,rtsp_uri,stream_id) VALUES('op-1','od-1',?,'Profile_1','主码流','rtsp://127.0.0.1:554/Streaming/Channels/101',?)",
    )
    .bind(onvif_ch_id)
    .bind(onvif_stream)
    .execute(&app.db)
    .await
    .unwrap();

    // 3. Spin up a mock ZLM server capturing addStreamProxy, startSendRtp, stopSendRtp, delStreamProxy.
    let (zlm_tx, mut zlm_rx) = tokio::sync::mpsc::channel::<(String, String)>(32);
    let zlm_app = Router::new().route(
        "/index/api/{method}",
        post(move |axum::extract::Path(method): axum::extract::Path<String>, body: String| {
            let zlm_tx = zlm_tx.clone();
            async move {
                let _ = zlm_tx.send((method.clone(), body)).await;
                let payload = match method.as_str() {
                    "addStreamProxy" => json!({"code": 0, "data": {"key": "__defaultVhost__/rtp/wvp_onvif_cold1"}}),
                    "startSendRtp" => json!({"code": 0, "local_port": 31020}),
                    _ => json!({"code": 0}),
                };
                Json(payload)
            }
        }),
    );
    let zlm_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let zlm_media = zlm::Media::local(zlm_listener.local_addr().unwrap());
    let zlm_srv = tokio::spawn(async move { axum::serve(zlm_listener, zlm_app).await.unwrap() });
    app.onvif.configure_media_for_test(zlm_media.clone()).await;
    app.cascade.configure_for_test(zlm_media.clone()).await;

    // 4. Spin up a mock UDP GB28181 Parent Platform that accepts REGISTER, receives Catalog Push,
    //    and sends a COLD-START live INVITE for the custom 20-digit mapped ONVIF channel!
    let parent_sock = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let parent_addr = parent_sock.local_addr().unwrap();
    let (cat_tx, mut cat_rx) = tokio::sync::mpsc::channel::<String>(8);
    let (inv_tx, mut inv_rx) = tokio::sync::mpsc::channel::<String>(8);
    let p_sock_rx = parent_sock.clone();
    let (child_peer_tx, mut child_peer_rx) = tokio::sync::mpsc::channel::<std::net::SocketAddr>(4);
    let parent_task = tokio::spawn(async move {
        let mut buf = [0u8; 8192];
        loop {
            let Ok((n, from)) = p_sock_rx.recv_from(&mut buf).await else {
                break;
            };
            let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
            if raw.starts_with("REGISTER ") {
                let _ = child_peer_tx.try_send(from);
                let msg = wvp_cascade::ParsedSip::parse(&raw).unwrap();
                let resp = msg.response("200 OK", "Expires: 3600\r\n", "");
                let _ = p_sock_rx.send_to(resp.as_bytes(), from).await;
            } else if raw.starts_with("MESSAGE ") {
                let msg = wvp_cascade::ParsedSip::parse(&raw).unwrap();
                let resp = msg.response("200 OK", "", "");
                let _ = p_sock_rx.send_to(resp.as_bytes(), from).await;
                if raw.contains("<CmdType>Catalog</CmdType>") {
                    let _ = cat_tx.send(raw).await;
                }
            } else if raw.starts_with("SIP/2.0 ") {
                let _ = inv_tx.send(raw).await;
            }
        }
    });

    // Create parent cascade platform via API
    let plat_res = call(
        &app,
        "cascade/platforms",
        &admin_cookie,
        Some(json!({
            "name": "省厅上级国标平台",
            "server_id": "34020000002000000999",
            "server_domain": "3402000000",
            "server_ip": "127.0.0.1",
            "server_port": parent_addr.port(),
            "local_id": "34020000002000000001",
            "local_domain": "3402000000",
            "password": "parent-secret-password",
            "transport": "UDP",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(plat_res.status(), Code::CREATED);
    let plat_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(plat_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    let plat_id = plat_json["id"].as_str().unwrap().to_owned();
    let child_peer = tokio::time::timeout(std::time::Duration::from_secs(3), child_peer_rx.recv())
        .await
        .expect("cascade platform must register")
        .unwrap();

    // 5. RBAC check: readonly user cannot edit channel GB attributes (403).
    let custom_gb_code = "34020000001310008888";
    assert_eq!(
        call(
            &app,
            &format!("channels/{onvif_ch_id}/update"),
            &ro_cookie,
            Some(json!({
                "name": "越权修改",
                "code": custom_gb_code,
            })),
        )
        .await
        .status(),
        Code::FORBIDDEN
    );

    // 6. Admin edits the ONVIF channel's 20-digit GB code, name, civil_code, business_group
    //    AND binds it to the parent platform with push_catalog=true in one call!
    let upd = call(
        &app,
        &format!("channels/{onvif_ch_id}/update"),
        &admin_cookie,
        Some(json!({
            "name": "大堂ONVIF转国标",
            "code": custom_gb_code,
            "civil_code": "34020200",
            "business_group": "BG-HALL",
            "cascade_platform_ids": [plat_id],
            "push_catalog": true,
        })),
    )
    .await;
    assert_eq!(upd.status(), Code::OK);
    let upd_json: Value =
        serde_json::from_slice(&axum::body::to_bytes(upd.into_body(), 4096).await.unwrap())
            .unwrap();
    assert_eq!(upd_json["code"], custom_gb_code);
    assert_eq!(upd_json["name"], "大堂ONVIF转国标");
    assert_eq!(upd_json["cascade_bound_count"], 1);

    // Verify GET cascade-bindings returns the binding
    let bind_res = call(
        &app,
        &format!("channels/{onvif_ch_id}/cascade-bindings"),
        &admin_cookie,
        None,
    )
    .await;
    assert_eq!(bind_res.status(), Code::OK);
    let bind_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(bind_res.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(bind_json["bindings"][0]["mapped_code"], custom_gb_code);

    // Verify parent platform immediately received Catalog XML containing the edited 20-digit code & name!
    let cat_xml = tokio::time::timeout(std::time::Duration::from_secs(3), cat_rx.recv())
        .await
        .expect("parent must receive pushed Catalog XML")
        .unwrap();
    assert!(cat_xml.contains(custom_gb_code), "{cat_xml}");
    assert!(cat_xml.contains("大堂ONVIF转国标"), "{cat_xml}");
    assert!(
        cat_xml.contains("<CivilCode>34020200</CivilCode>"),
        "{cat_xml}"
    );

    // 7. Parent sends COLD-START live INVITE (zero local viewers!) for the ONVIF channel's custom GB code!
    let sdp = "v=0\r\no=34020000002000000999 0 0 IN IP4 127.0.0.1\r\ns=Play\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=video 39000 RTP/AVP 96\r\na=recvonly\r\na=rtpmap:96 PS/90000\r\ny=0200008888\r\n";
    let invite = format!(
        "INVITE sip:{custom_gb_code}@127.0.0.1:{} SIP/2.0\r\nVia: SIP/2.0/UDP 127.0.0.1:{};branch=z9hG4bKcold1\r\nFrom: <sip:34020000002000000999@3402000000>;tag=ptag1\r\nTo: <sip:{custom_gb_code}@3402000000>\r\nCall-ID: cold-onvif-call-1\r\nCSeq: 1 INVITE\r\nContent-Type: APPLICATION/SDP\r\nContent-Length: {}\r\n\r\n{sdp}",
        child_peer.port(),
        parent_addr.port(),
        sdp.len()
    );
    parent_sock
        .send_to(invite.as_bytes(), child_peer)
        .await
        .unwrap();

    let inv_resp = tokio::time::timeout(std::time::Duration::from_secs(3), inv_rx.recv())
        .await
        .expect("cascade must reply 200 OK to cold-start ONVIF INVITE")
        .unwrap();
    assert!(inv_resp.starts_with("SIP/2.0 200 OK"), "{inv_resp}");
    assert!(inv_resp.contains("m=video 31020 RTP/AVP 96"), "{inv_resp}");

    // Verify ZLM received BOTH addStreamProxy (with RTSP credentials) AND startSendRtp!
    let mut zlm_calls = Vec::new();
    for _ in 0..2 {
        let item = tokio::time::timeout(std::time::Duration::from_secs(2), zlm_rx.recv())
            .await
            .expect("expected ZLM calls for cold-start ONVIF cascade")
            .unwrap();
        zlm_calls.push(item);
    }
    assert!(
        zlm_calls
            .iter()
            .any(|(m, b)| m == "addStreamProxy" && b.contains(onvif_stream)),
        "{zlm_calls:?}"
    );
    assert!(
        zlm_calls.iter().any(|(m, b)| m == "startSendRtp"
            && b.contains(onvif_stream)
            && b.contains("ssrc=0200008888")),
        "{zlm_calls:?}"
    );

    // 8. Parent sends BYE -> stops sendRtp AND tears down cold-started ONVIF proxy cleanly!
    let bye = format!(
        "BYE sip:{custom_gb_code}@127.0.0.1:{} SIP/2.0\r\nVia: SIP/2.0/UDP 127.0.0.1:{};branch=z9hG4bKcold2\r\nFrom: <sip:34020000002000000999@3402000000>;tag=ptag1\r\nTo: <sip:{custom_gb_code}@3402000000>;tag=wvp\r\nCall-ID: cold-onvif-call-1\r\nCSeq: 2 BYE\r\nContent-Length: 0\r\n\r\n",
        child_peer.port(),
        parent_addr.port(),
    );
    parent_sock
        .send_to(bye.as_bytes(), child_peer)
        .await
        .unwrap();
    let mut teardown_calls = Vec::new();
    for _ in 0..2 {
        if let Ok(Some(item)) =
            tokio::time::timeout(std::time::Duration::from_secs(2), zlm_rx.recv()).await
        {
            teardown_calls.push(item);
        }
    }
    assert!(
        teardown_calls.iter().any(|(m, _)| m == "stopSendRtp"),
        "{teardown_calls:?}"
    );
    assert!(
        teardown_calls.iter().any(|(m, _)| m == "delStreamProxy"),
        "{teardown_calls:?}"
    );

    app.cascade.shutdown_all().await;
    parent_task.abort();
    zlm_srv.abort();
}

#[tokio::test]
async fn multi_protocol_counts_and_onvif_jt808_vendor_pagination() {
    let dir = tempfile::tempdir().unwrap();
    let app = init(&format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("multi_proto_page.db").display()
    ))
    .await
    .unwrap();

    let setup = call(
        &app,
        "login",
        "",
        Some(json!({"password": "AdminPassword1234", "setup": true})),
    )
    .await;
    assert_eq!(setup.status(), Code::NO_CONTENT);
    let admin_cookie = cookie(&setup);

    // 1. Seed 1 offline GB28181 device, 3 ONVIF devices (2 online, 1 offline),
    //    2 JT/T 808 terminals (1 online, 1 offline), and 2 Vendor devices (1 online, 1 offline).
    assert_eq!(
        call(
            &app,
            "devices",
            &admin_cookie,
            Some(json!({"id": "34020000001320000001", "name": "国标离线机"})),
        )
        .await
        .status(),
        Code::CREATED
    );
    for i in 1..=3 {
        let st = if i <= 2 { "online" } else { "offline" };
        let gbid = format!("8200000000132000000{i}");
        wvp_storage::db::query("INSERT INTO devices(id,name,source_type) VALUES(?,?,'onvif')")
            .bind(&gbid)
            .bind(format!("ONVIF-{i}"))
            .execute(&app.db)
            .await
            .unwrap();
        wvp_storage::db::query(
            "INSERT INTO onvif_devices(id,name,xaddr,manufacturer,model,gb_device_id,status) VALUES(?,?,?,'HIKVISION','DS-2CD',?,?)",
        )
        .bind(format!("od-{i}"))
        .bind(format!("ONVIF相机-{i}"))
        .bind(format!("http://192.0.2.{i}/onvif/device_service"))
        .bind(&gbid)
        .bind(st)
        .execute(&app.db)
        .await
        .unwrap();
    }
    for i in 1..=2 {
        let st = if i == 1 { "online" } else { "offline" };
        let gbid = format!("8100000000132000000{i}");
        wvp_storage::db::query(
            "INSERT INTO jt808_terminals(id,phone,name,plate_no,protocol_version,channel_count,gb_device_id,status) VALUES(?,?,?,?,'2019',4,?,?)",
        )
        .bind(format!("jt-{i}"))
        .bind(format!("1380013800{i}"))
        .bind(format!("车载终端-{i}"))
        .bind(format!("京A0000{i}"))
        .bind(&gbid)
        .bind(st)
        .execute(&app.db)
        .await
        .unwrap();
    }
    wvp_storage::db::query(
        "INSERT INTO vendor_gateways(id,name,vendor,listen_addr,enabled) VALUES('vg-1','海康ISUP','hikvision_isup','',1)",
    )
    .execute(&app.db)
    .await
    .unwrap();
    for i in 1..=2 {
        let st = if i == 1 { "online" } else { "offline" };
        wvp_storage::db::query(
            "INSERT INTO vendor_devices(id,gateway_id,device_code,name,model,gb_device_id,status) VALUES(?,'vg-1',?,?,'NVR',?,?)",
        )
        .bind(format!("vd-{i}"))
        .bind(format!("HK-DEV-{i}"))
        .bind(format!("厂商设备-{i}"))
        .bind(format!("8300000000132000000{i}"))
        .bind(st)
        .execute(&app.db)
        .await
        .unwrap();
    }

    // 2. Verify /api/v1/devices?page=1&page_size=25 returns accurate all_total (1+3+2+2=8)
    //    and all_online (0+2+1+1=4) across all 4 protocols!
    let dev_res = call(&app, "devices?page=1&page_size=25", &admin_cookie, None).await;
    assert_eq!(dev_res.status(), Code::OK);
    let dev_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(dev_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(dev_json["counts"]["total"], 1);
    assert_eq!(dev_json["counts"]["online"], 0);
    assert_eq!(dev_json["counts"]["all_total"], 8);
    assert_eq!(dev_json["counts"]["all_online"], 4);
    assert_eq!(dev_json["counts"]["by_protocol"]["onvif"], 3);
    assert_eq!(dev_json["counts"]["by_protocol"]["onvif_online"], 2);
    assert_eq!(dev_json["counts"]["by_protocol"]["jt808"], 2);
    assert_eq!(dev_json["counts"]["by_protocol"]["jt808_online"], 1);
    assert_eq!(dev_json["counts"]["by_protocol"]["vendor"], 2);
    assert_eq!(dev_json["counts"]["by_protocol"]["vendor_online"], 1);

    // 3. Verify /api/v1/overview also exposes matching multi-protocol all_total & all_online!
    let ov_res = call(&app, "overview", &admin_cookie, None).await;
    assert_eq!(ov_res.status(), Code::OK);
    let ov_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(ov_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ov_json["devices"]["all_total"], 8);
    assert_eq!(ov_json["devices"]["all_online"], 4);

    // 4. Verify server-side pagination + search + status filter on ONVIF, JT/T 808, and Vendor devices!
    let onvif_p1 = call(
        &app,
        "onvif/devices?page=1&page_size=2&status=online",
        &admin_cookie,
        None,
    )
    .await;
    assert_eq!(onvif_p1.status(), Code::OK);
    let onvif_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(onvif_p1.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(onvif_json["total"], 2);
    assert_eq!(onvif_json["items"].as_array().unwrap().len(), 2);

    let jt_p = call(
        &app,
        "jt808/terminals?page=1&page_size=1&q=13800138001",
        &admin_cookie,
        None,
    )
    .await;
    assert_eq!(jt_p.status(), Code::OK);
    let jt_json: Value =
        serde_json::from_slice(&axum::body::to_bytes(jt_p.into_body(), 16384).await.unwrap())
            .unwrap();
    assert_eq!(jt_json["total"], 1);
    assert_eq!(jt_json["items"][0]["phone"], "13800138001");

    let vd_p = call(
        &app,
        "vendor/devices?page=1&page_size=1&status=offline",
        &admin_cookie,
        None,
    )
    .await;
    assert_eq!(vd_p.status(), Code::OK);
    let vd_json: Value =
        serde_json::from_slice(&axum::body::to_bytes(vd_p.into_body(), 16384).await.unwrap())
            .unwrap();
    assert_eq!(vd_json["total"], 1);
    assert_eq!(vd_json["items"][0]["device_code"], "HK-DEV-2");
}

#[tokio::test]
async fn production_audit_pagination_search_and_exact_counts() {
    let dir = tempfile::tempdir().unwrap();
    let app = init(&format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("audit_page.db").display()
    ))
    .await
    .unwrap();
    let setup = call(
        &app,
        "login",
        "",
        Some(json!({"password": "AdminPassword1234", "setup": true})),
    )
    .await;
    assert_eq!(setup.status(), Code::NO_CONTENT);
    let admin_cookie = cookie(&setup);

    // 1. Seed 1 offline GB28181 device (with a channel marked ON in DB) + 1 online ONVIF channel
    //    and 1 offline ONVIF device to verify overview channel online accuracy & cross-protocol issues.
    wvp_storage::db::query(
        "INSERT INTO devices(id,name,source_type) VALUES('34020000001320000051','离线国标主机','gb28181')",
    )
    .execute(&app.db)
    .await
    .unwrap();
    wvp_storage::db::query(
        "INSERT INTO channels(channel_id,device_id,code,name,parent,civil_code,business_group,source_type,status,revision) VALUES('ch-gb-off','34020000001320000051','34020000001310000051','前台通道','34020000001320000051','','','gb28181','ON',0)",
    )
    .execute(&app.db)
    .await
    .unwrap();
    wvp_storage::db::query(
        "INSERT INTO devices(id,name,source_type) VALUES('82000000001320000052','海康ONVIF球机','onvif')",
    )
    .execute(&app.db)
    .await
    .unwrap();
    wvp_storage::db::query(
        "INSERT INTO onvif_devices(id,name,xaddr,manufacturer,model,gb_device_id,status) VALUES('onv-on','海康ONVIF球机','http://192.0.2.52/onvif/device_service','HIKVISION','DS-2CD','82000000001320000052','online')",
    )
    .execute(&app.db)
    .await
    .unwrap();
    wvp_storage::db::query(
        "INSERT INTO onvif_devices(id,name,xaddr,manufacturer,model,gb_device_id,status) VALUES('onv-off','离线ONVIF枪机','http://192.0.2.53/onvif/device_service','HIKVISION','DS-2CD','82000000001320000053','offline')",
    )
    .execute(&app.db)
    .await
    .unwrap();
    wvp_storage::db::query(
        "INSERT INTO channels(channel_id,device_id,code,name,parent,civil_code,business_group,source_type,status,revision) VALUES('ch-onv-on','82000000001320000052','82000000001310000052','海康主码流','82000000001320000052','340200','grp-a','onvif','ON',0)",
    )
    .execute(&app.db)
    .await
    .unwrap();

    // Overview: GB28181 parent is NOT SIP-online -> its 'ON' channel MUST count as offline, NOT online!
    let ov_res = call(&app, "overview", &admin_cookie, None).await;
    assert_eq!(ov_res.status(), Code::OK);
    let ov: Value = serde_json::from_slice(
        &axum::body::to_bytes(ov_res.into_body(), 32768)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ov["channels"]["total"], 2);
    assert_eq!(ov["channels"]["online"], 1);
    assert_eq!(ov["channels"]["offline"], 1);
    assert_eq!(ov["devices"]["all_total"], 3);
    assert_eq!(ov["devices"]["all_online"], 1);
    assert_eq!(ov["devices"]["all_offline"], 1);
    let issues = ov["devices"]["issues"].as_array().unwrap();
    assert!(
        issues
            .iter()
            .any(|it| it["protocol"] == "onvif" && it["name"] == "离线ONVIF枪机"),
        "expected offline ONVIF device in overview issues: {issues:?}"
    );

    // 2. Channels: device_name populated, q matches device_name, civil_code=unassigned works!
    let ch_unassigned = call(
        &app,
        "channels?civil_code=unassigned&page=1&page_size=10",
        &admin_cookie,
        None,
    )
    .await;
    assert_eq!(ch_unassigned.status(), Code::OK);
    let ch_u: Value = serde_json::from_slice(
        &axum::body::to_bytes(ch_unassigned.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ch_u["total"], 1);
    assert_eq!(ch_u["items"][0]["id"], "ch-gb-off");
    assert_eq!(ch_u["items"][0]["device_name"], "离线国标主机");

    let ch_by_devname = call(
        &app,
        "channels?q=%E6%B5%B7%E5%BA%B7ONVIF&page=1&page_size=10",
        &admin_cookie,
        None,
    )
    .await;
    assert_eq!(ch_by_devname.status(), Code::OK);
    let ch_d: Value = serde_json::from_slice(
        &axum::body::to_bytes(ch_by_devname.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ch_d["total"], 1);
    assert_eq!(ch_d["items"][0]["device_name"], "海康ONVIF球机");

    // 3. Audit logs: server-side pagination + keyword search + accurate total
    for i in 1..=5 {
        crate::audit::record(
            &app.db,
            "admin",
            "channel.gb.update",
            &format!("ch-target-{i}"),
            &format!("batch_marker_{i}"),
        )
        .await;
    }
    let au_res = call(
        &app,
        "audit-logs?page=2&page_size=2&q=batch_marker_",
        &admin_cookie,
        None,
    )
    .await;
    assert_eq!(au_res.status(), Code::OK);
    let au: Value = serde_json::from_slice(
        &axum::body::to_bytes(au_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(au["total"], 5);
    assert_eq!(au["page"], 2);
    assert_eq!(au["items"].as_array().unwrap().len(), 2);

    // 4. Alarms: server-side pagination + q + per-status counts
    for (idx, st) in [
        (1, "pending"),
        (2, "pending"),
        (3, "confirmed"),
        (4, "resolved"),
    ] {
        wvp_storage::db::query(
            "INSERT INTO alarms(id,device_id,channel_id,channel_code,alarm_time,alarm_epoch,alarm_priority,alarm_method,alarm_type,description,status) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
        )
        .bind(format!("alm-pg-{idx}"))
        .bind("34020000001320000051")
        .bind("ch-gb-off")
        .bind("34020000001310000051")
        .bind(format!("2026-12-26T10:00:0{idx}"))
        .bind(1_798_279_200 + idx)
        .bind("1")
        .bind("2")
        .bind("1")
        .bind(format!("perimeter_alert_{idx}"))
        .bind(st)
        .execute(&app.db)
        .await
        .unwrap();
    }
    let al_res = call(
        &app,
        "alarms?page=1&page_size=1&status=pending&q=perimeter_alert",
        &admin_cookie,
        None,
    )
    .await;
    assert_eq!(al_res.status(), Code::OK);
    let al: Value = serde_json::from_slice(
        &axum::body::to_bytes(al_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(al["total"], 2);
    assert_eq!(al["items"].as_array().unwrap().len(), 1);
    assert_eq!(al["counts"]["all"], 4);
    assert_eq!(al["counts"]["pending"], 2);
    assert_eq!(al["counts"]["confirmed"], 1);
    assert_eq!(al["counts"]["resolved"], 1);

    // 5. Cloud records & downloads server-side pagination
    for idx in 1..=3 {
        wvp_storage::db::query(
            "INSERT INTO cloud_records(id,channel_id,stream_id,file_name,file_path,file_size,start_time,duration,storage_kind) VALUES(?,?,?,?,?,?,?,?, 'local')",
        )
        .bind(format!("crec-{idx}"))
        .bind("ch-onv-on")
        .bind("wvp_test_rec")
        .bind(format!("clip_{idx}.mp4"))
        .bind(format!("/tmp/clip_{idx}.mp4"))
        .bind(1024 * idx)
        .bind(1_798_279_000 + idx * 60)
        .bind(60)
        .execute(&app.db)
        .await
        .unwrap();
        wvp_storage::db::query(
            "INSERT INTO download_tasks(id,device_id,channel_id,stream_id,ssrc,start_time,end_time,speed,status,progress,file_size,created_by,error) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
        )
        .bind(format!("dl-{idx}"))
        .bind("82000000001320000052")
        .bind("ch-onv-on")
        .bind(format!("wvp_dl_{idx}"))
        .bind(format!("010000000{idx}"))
        .bind("2026-12-26T00:00:00")
        .bind("2026-12-26T01:00:00")
        .bind(4)
        .bind(if idx == 1 { "completed" } else { "failed" })
        .bind(100)
        .bind(2048)
        .bind("admin")
        .bind("")
        .execute(&app.db)
        .await
        .unwrap();
    }
    let cr_res = call(
        &app,
        "cloud-records?channel_id=ch-onv-on&q=clip_&page=1&page_size=2",
        &admin_cookie,
        None,
    )
    .await;
    assert_eq!(cr_res.status(), Code::OK);
    let cr: Value = serde_json::from_slice(
        &axum::body::to_bytes(cr_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(cr["total"], 3);
    assert_eq!(cr["items"].as_array().unwrap().len(), 2);

    let dl_res = call(
        &app,
        "downloads?status=failed&page=1&page_size=1",
        &admin_cookie,
        None,
    )
    .await;
    assert_eq!(dl_res.status(), Code::OK);
    let dl: Value = serde_json::from_slice(
        &axum::body::to_bytes(dl_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(dl["total"], 2);
    assert_eq!(dl["items"].as_array().unwrap().len(), 1);

    // 6. Streams, Cascade platforms, and Users pagination + counts
    let pr_res = call(
        &app,
        "streams/proxies?page=1&page_size=10",
        &admin_cookie,
        None,
    )
    .await;
    assert_eq!(pr_res.status(), Code::OK);
    let pr: Value = serde_json::from_slice(
        &axum::body::to_bytes(pr_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(pr["total"], 0);
    assert_eq!(pr["counts"]["total"], 0);

    let ps_res = call(
        &app,
        "streams/push?page=1&page_size=10",
        &admin_cookie,
        None,
    )
    .await;
    assert_eq!(ps_res.status(), Code::OK);
    let ps: Value = serde_json::from_slice(
        &axum::body::to_bytes(ps_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ps["total"], 0);
    assert_eq!(ps["counts"]["total"], 0);

    let ca_res = call(
        &app,
        "cascade/platforms?page=1&page_size=10",
        &admin_cookie,
        None,
    )
    .await;
    assert_eq!(ca_res.status(), Code::OK);
    let ca: Value = serde_json::from_slice(
        &axum::body::to_bytes(ca_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ca["total"], 0);
    assert_eq!(ca["counts"]["total"], 0);

    let us_res = call(
        &app,
        "users?page=1&page_size=10&q=admin",
        &admin_cookie,
        None,
    )
    .await;
    assert_eq!(us_res.status(), Code::OK);
    let us: Value = serde_json::from_slice(
        &axum::body::to_bytes(us_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(us["total"], 1);
    assert_eq!(us["counts"]["active"], 1);
    assert_eq!(us["items"][0]["username"], "admin");
}

async fn check_directory_pages(app: &App) {
    async fn get(app: &App, cookie: &str, route: &str) -> Value {
        let response = call(app, route, cookie, None).await;
        assert_eq!(response.status(), Code::OK, "{route}");
        let body = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    let login = call(
        app,
        "login",
        "",
        Some(json!({"password": "DirectoryTest-1234", "setup": true})),
    )
    .await;
    assert_eq!(login.status(), Code::NO_CONTENT);
    let admin = cookie(&login);
    for (i, name) in ["东楼 10%_!", "东楼 1001", "西楼"].iter().enumerate() {
        let id = format!("3402000000132000000{i}");
        wvp_storage::db::query("INSERT INTO devices(id,name,network_zone) VALUES(?,?,?)")
            .bind(&id)
            .bind(*name)
            .bind(if i == 2 { "wan" } else { "lan" })
            .execute(&app.db)
            .await
            .unwrap();
        for n in 0..3 {
            wvp_storage::db::query(
                "INSERT INTO channels(channel_id,device_id,code,name,parent,civil_code,business_group,status,revision)
                 VALUES(?,?,?,?,?,?,?,?,'1')",
            )
            .bind(format!("chan-{i}-{n}")).bind(&id).bind(format!("340200000013100000{i}{n}"))
            .bind(format!("Gate_{n}")).bind(if n == 2 { "root" } else { "p1" })
            .bind(if n == 2 { "" } else { "340201" })
            .bind(if n == 2 { "" } else { "a/b" }).bind(if n == 2 { "OFF" } else { "ON" })
            .execute(&app.db).await.unwrap();
        }
    }
    let pg = get(
        app,
        &admin,
        "devices?page=2&page_size=1&zone=LAN&status=unconfigured",
    )
    .await;
    assert_eq!(pg["total"], 2);
    assert_eq!(pg["counts"]["unconfigured"], 3);
    assert_eq!(pg["items"].as_array().unwrap().len(), 1);
    let literal = get(app, &admin, "devices?page=1&q=%25_%21").await;
    assert_eq!(literal["total"], 1);
    assert_eq!(literal["items"][0]["name"], "东楼 10%_!");
    let empty = get(app, &admin, "devices?page=999&page_size=1").await;
    assert_eq!(empty["total"], 3);
    assert_eq!(empty["items"], json!([]));
    let by_parent = get(
        app,
        &admin,
        "channels?page=2&page_size=1&device_id=34020000001320000000&parent=p1&q=GaTe_&status=on",
    )
    .await;
    assert_eq!(by_parent["total"], 2);
    assert_eq!(by_parent["items"][0]["id"], "chan-0-1");
    let grouped = get(
        app,
        &admin,
        "channels?business_group=a%2Fb&parent=p1&civil_code=3402&page_size=2&page=3",
    )
    .await;
    assert_eq!(grouped["total"], 6);
    assert_eq!(grouped["items"][1]["id"], "chan-2-1");
    let unmatched = get(
        app,
        &admin,
        "channels?business_group=unassigned&page=5&page_size=1",
    )
    .await;
    assert_eq!(unmatched["total"], 3);
    assert_eq!(unmatched["items"], json!([]));
    let legacy = get(app, &admin, "channels?q=%E4%B8%9C%E6%A5%BC").await;
    assert_eq!(legacy.as_array().unwrap().len(), 6);
    for mode in ["device", "civil", "group"] {
        let summary = get(
            app,
            &admin,
            &format!("channels/tree?mode={mode}&summary=true"),
        )
        .await;
        let full = get(app, &admin, &format!("channels/tree?mode={mode}")).await;
        assert_eq!(summary["nodes"][0]["count"], full["nodes"][0]["count"]);
        assert!(!summary.to_string().contains("chan-0-1"));
        assert!(full.to_string().contains("chan-0-1"));
    }
    for i in 0..2 {
        let id = format!("od-{i}");
        wvp_storage::db::query(
            "INSERT INTO onvif_devices(id,name,xaddr,manufacturer,model,gb_device_id,status) VALUES(?,?,?,'test','test',?,'offline')",
        )
        .bind(&id).bind(format!("镜头{i}")).bind(format!("http://192.0.2.{i}/onvif/device_service"))
        .bind(format!("3402000000132000000{i}")).execute(&app.db).await.unwrap();
        wvp_storage::db::query(
            "INSERT INTO onvif_profiles(id,onvif_device_id,channel_id,profile_token,name,rtsp_uri,stream_id) VALUES(?,?,?,'p1','主码流','rtsp://localhost/stream',?)",
        ).bind(format!("op-{i}")).bind(&id).bind(format!("chan-{i}-0")).bind(format!("stream-{i}"))
        .execute(&app.db).await.unwrap();
    }
    let overview = get(app, &admin, "overview").await;
    assert_eq!(overview["devices"]["by_protocol"]["onvif"], 2);
    // A role limited to two leaves must not see the third channel or other devices.
    let role = call(
        app,
        "roles",
        &admin,
        Some(json!({
            "name":"paged_view", "description":"directory", "actions":["device:list"],
            "scopes":["chan-1-0","chan-1-2"]
        })),
    )
    .await;
    assert_eq!(role.status(), Code::OK);
    let user = call(
        app,
        "users",
        &admin,
        Some(json!({
            "username":"paged_user","password":"ViewerTest-12345","roles":["paged_view"]
        })),
    )
    .await;
    assert_eq!(user.status(), Code::CREATED);
    let login = call(
        app,
        "login",
        "",
        Some(json!({
            "username":"paged_user","password":"ViewerTest-12345","setup":false
        })),
    )
    .await;
    assert_eq!(login.status(), Code::NO_CONTENT);
    let restricted = cookie(&login);
    let visible = get(app, &restricted, "devices?page=1&status=unconfigured").await;
    assert_eq!(visible["counts"]["total"], 1);
    assert_eq!(visible["items"][0]["name"], "东楼 1001");
    assert_eq!(visible["counts"]["by_protocol"]["onvif"], 1);
    let overview = get(app, &restricted, "overview").await;
    assert_eq!(overview["devices"]["all_total"], 2);
    assert_eq!(overview["devices"]["issues"][0]["name"], "镜头1");
    assert_eq!(overview["devices"]["issues"].as_array().unwrap().len(), 1);
    assert_eq!(overview["channels"]["total"], 2);
    let visible = get(app, &restricted, "channels?parent=p1&page_size=1").await;
    assert_eq!(visible["total"], 1);
    assert_eq!(visible["items"][0]["id"], "chan-1-0");
    let visible = get(app, &restricted, "channels/tree?mode=device&summary=true").await;
    assert_eq!(visible["nodes"][0]["count"], 2);
    assert_eq!(visible["nodes"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn sqlite_directory_pages_and_scopes() {
    let app = init("sqlite::memory:").await.unwrap();
    check_directory_pages(&app).await;
}

#[tokio::test]
async fn postgres_directory_pages_and_scopes() {
    wvp_storage::conformance::with_test_postgres(|pool| async move {
        let app = init_with_db(DbPool::Postgres(pool), None).await.unwrap();
        check_directory_pages(&app).await;
    })
    .await;
}

mod media_scheduling;
mod onvif_zones;
mod ops_doctor;
mod protocol_pagination;
mod real_sip_stress;
mod recording;
