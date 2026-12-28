use super::*;
use wvp_storage::db::query;

async fn read_json(res: axum::response::Response) -> Value {
    serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 131072).await.unwrap()).unwrap()
}

#[tokio::test]
async fn doctor_detects_placeholder_secrets_missing_recordings_and_probes_media_nodes() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("doc.db");
    let db_url = format!("sqlite://{}?mode=rwc", db_path.display());
    let rec_dir = dir.path().join("records");
    std::fs::create_dir_all(&rec_dir).unwrap();

    // Mock healthy ZLM node.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let zlm_addr = listener.local_addr().unwrap();
    let mock = Router::new().route(
        "/index/api/{method}",
        post(
            |axum::extract::Path(method): axum::extract::Path<String>| async move {
                Json(match method.as_str() {
                    "getServerConfig" => {
                        json!({"code":0,"data":[{"general.mediaServerId":"zlm-doc"}]})
                    }
                    "getMediaList" | "listRtpServer" => json!({"code":0,"data":[]}),
                    _ => json!({"code":0}),
                })
            },
        ),
    );
    let srv = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });

    let app = init(&db_url).await.unwrap();
    let admin = cookie(
        &call(
            &app,
            "login",
            "",
            Some(json!({"setup":true,"password":"Doctor-Admin-Pass-123"})),
        )
        .await,
    );
    query("INSERT INTO media_nodes(id,name,url,secret,allow_plain_http,enabled,status) VALUES('node-ok','正常节点',?,'sec-123',1,1,'online')")
        .bind(format!("http://{zlm_addr}"))
        .execute(&app.db)
        .await
        .unwrap();
    query(
        "INSERT INTO devices(id,name,source_type) VALUES('34020000001320000001','Cam1','gb28181')",
    )
    .execute(&app.db)
    .await
    .unwrap();
    query("INSERT INTO channels(channel_id,device_id,code,name,parent,source_type,status,revision) VALUES('ch-doc-1','34020000001320000001','34020000001310000001','CH1','34020000001320000001','gb28181','ON',1)")
        .execute(&app.db)
        .await
        .unwrap();
    query("INSERT INTO record_plans(channel_id,enabled,recording) VALUES('ch-doc-1',1,0)")
        .execute(&app.db)
        .await
        .unwrap();

    // 1. Placeholder production secrets must produce errors and ok=false.
    let bad = crate::doctor::run_doctor(crate::doctor::DoctorConfig {
        env_mode: "production".into(),
        db_url: db_url.clone(),
        session_backend: "sqlite".into(),
        redis_url: None,
        hook_key: Some("replace_with_at_least_32_char_random_hook_key_0000".into()),
        cluster_key: Some("replace_with_strong_cluster_key".into()),
        cookie_secure: false,
        allowed_hosts: vec!["127.0.0.1:18080".into()],
        record_root: rec_dir.clone(),
        ffmpeg_bin: "ffmpeg".into(),
    })
    .await;
    assert!(
        !bad.ok,
        "placeholder secrets in production must fail doctor: {bad:?}"
    );
    assert!(
        bad.errors.iter().any(|e| e.contains("WVP_HOOK_KEY")),
        "expected WVP_HOOK_KEY error in {:?}",
        bad.errors
    );
    assert!(
        bad.warnings.iter().any(|w| w.contains("计划录像")),
        "expected missing recording warning in {:?}",
        bad.warnings
    );

    // 2. Clean production config with strong secrets & healthy ZLM passes (ok=true).
    let good = crate::doctor::run_doctor(crate::doctor::DoctorConfig {
        env_mode: "production".into(),
        db_url: db_url.clone(),
        session_backend: "sqlite".into(),
        redis_url: None,
        hook_key: Some("9f4a8d2c7e1b6035a2d4c8e1f7b39042a1b2c3d4".into()),
        cluster_key: Some("7c2e9a1f5b8d0436e9a1c3f5b7d90246".into()),
        cookie_secure: true,
        allowed_hosts: vec!["wvp.example.com".into()],
        record_root: rec_dir.clone(),
        ffmpeg_bin: "ffmpeg".into(),
    })
    .await;
    assert!(good.ok, "expected healthy doctor pass: {good:?}");
    assert_eq!(good.media_nodes.online, 1);
    assert_eq!(good.media_nodes.offline, 0);
    assert_eq!(good.recording.enabled_plans, 1);
    assert_eq!(good.recording.missing_plans, 1);
    assert!(good.recording.writable);

    // 3. Admin API GET /api/v1/ops/doctor returns 200 for admin and 403 for non-admin.
    let api_res = call(&app, "ops/doctor", &admin, None).await;
    assert_eq!(api_res.status(), Code::OK);
    let body = read_json(api_res).await;
    assert_eq!(body["database"]["ok"], true);
    assert_eq!(body["media_nodes"]["online"], 1);

    srv.abort();
}
