use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use wvp_storage::db::{query, query_scalar};

#[derive(Clone, Default)]
struct Node {
    methods: Arc<std::sync::Mutex<Vec<String>>>,
    recording: Arc<AtomicBool>,
    refuse: Arc<AtomicBool>,
}

impl Node {
    fn count(&self, name: &str) -> usize {
        self.methods
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.as_str() == name)
            .count()
    }

    async fn register(app: &App, id: &'static str, load: i64) -> Self {
        let node = Node::default();
        let state = node.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = Router::new().route(
            "/index/api/{method}",
            post(
                move |axum::extract::Path(method): axum::extract::Path<String>| {
                    let n = state.clone();
                    async move {
                        n.methods.lock().unwrap().push(method.clone());
                        Json(match method.as_str() {
                            "startRecord" | "stopRecord" => {
                                if n.refuse.load(Ordering::SeqCst) {
                                    json!({"code":0,"result":false})
                                } else {
                                    n.recording.store(method == "startRecord", Ordering::SeqCst);
                                    json!({"code":0,"result":true})
                                }
                            }
                            "addStreamProxy" if n.refuse.load(Ordering::SeqCst) => {
                                json!({"code":-1})
                            }
                            "delStreamProxy" => {
                                json!({"code":0,"data":{"flag":!n.refuse.load(Ordering::SeqCst)}})
                            }
                            "isRecording" => {
                                json!({"code":0,"status":n.recording.load(Ordering::SeqCst)})
                            }
                            "isMediaOnline" => json!({"code":0,"online":true}),
                            _ => json!({"code":0}),
                        })
                    }
                },
            ),
        );
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        query(
            "INSERT INTO media_nodes(id,name,url,secret,allow_plain_http,status,active_streams)
               VALUES(?,?,?,'local-test-only',1,'online',?)",
        )
        .bind(id)
        .bind(id)
        .bind(format!("http://{addr}"))
        .bind(load)
        .execute(&app.db)
        .await
        .unwrap();
        node
    }
}

struct Fixture {
    app: App,
    admin: String,
    a: Node,
    b: Node,
}

impl Fixture {
    async fn new() -> Self {
        let app = init("sqlite::memory:").await.unwrap();
        let admin = cookie(
            &call(
                &app,
                "login",
                "",
                Some(json!({"setup":true,"password":"Record-test-only-123"})),
            )
            .await,
        );
        let a = Node::register(&app, "node-a", 50).await;
        let b = Node::register(&app, "node-b", 0).await;
        for sql in [
            "INSERT INTO devices(id,name,source_type) VALUES('dev','camera','onvif')",
            "INSERT INTO onvif_devices(id,name,xaddr,gb_device_id,status) VALUES('od','camera','http://127.0.0.1/onvif/device_service','dev','online')",
            "INSERT INTO channels(channel_id,device_id,code,name,parent,source_type,status,revision) VALUES('ch','dev','82000000001310000001','camera','dev','onvif','ON',1)",
            "INSERT INTO onvif_profiles(id,onvif_device_id,channel_id,profile_token,name,rtsp_uri,stream_id) VALUES('op','od','ch','p1','main','rtsp://127.0.0.1/test','wvp_record_fixture')",
            "INSERT INTO record_plans(channel_id,enabled) VALUES('ch',1)",
        ] {
            query(sql).execute(&app.db).await.unwrap();
        }
        Self { app, admin, a, b }
    }

    async fn tick(&self) -> Value {
        let res = call(
            &self.app,
            "record-plans/reconcile",
            &self.admin,
            Some(json!({})),
        )
        .await;
        assert_eq!(res.status(), Code::OK);
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 8192).await.unwrap()).unwrap()
    }

    async fn flag(&self) -> i64 {
        query_scalar("SELECT recording FROM record_plans WHERE channel_id='ch'")
            .fetch_one(&self.app.db)
            .await
            .unwrap()
    }

    async fn preview(&self) {
        let node = self
            .app
            .media
            .media_by_id(&self.app.db, "node-b")
            .await
            .unwrap();
        self.app
            .live
            .seed_ready_for_test("ch", "viewer", "operator", node)
            .await;
    }
}

#[tokio::test]
async fn plan_opens_idle_source_once_without_viewer_and_restarts_interrupted_recording() {
    let f = Fixture::new().await;
    let (one, two) = tokio::join!(f.tick(), f.tick());
    assert_eq!(
        one["started"].as_u64().unwrap() + two["started"].as_u64().unwrap(),
        1
    );
    assert_eq!(f.b.count("addStreamProxy"), 1);
    assert_eq!(f.b.count("startRecord"), 1);
    assert_eq!(f.a.count("startRecord"), 0);
    assert_eq!(f.flag().await, 1);
    assert!(
        f.app
            .live
            .is_pinned_for_test("ch", live::Profile::Main)
            .await
    );
    let summary = f.app.live.summary(true, &Default::default()).await;
    assert_eq!(summary["viewers"], 0);
    f.b.recording.store(false, Ordering::SeqCst);
    assert_eq!(f.tick().await["started"], 1);
    assert_eq!(f.b.count("startRecord"), 2);
    assert_eq!(f.b.count("addStreamProxy"), 1);
    query("DELETE FROM record_plans")
        .execute(&f.app.db)
        .await
        .unwrap();
    assert_eq!(f.tick().await["stopped"], 1);
    assert_eq!(f.b.count("stopRecord"), 1);
    assert!(
        !f.app
            .live
            .is_pinned_for_test("ch", live::Profile::Main)
            .await
    );
}

#[tokio::test]
async fn plan_uses_source_node_for_start_and_stop_and_keeps_preview() {
    let f = Fixture::new().await;
    f.preview().await;
    assert_eq!(f.tick().await["started"], 1);
    assert_eq!(f.b.count("startRecord"), 1);
    assert_eq!(f.a.count("startRecord"), 0);
    assert_eq!(f.b.count("addStreamProxy"), 0);
    query("UPDATE record_plans SET enabled=0")
        .execute(&f.app.db)
        .await
        .unwrap();
    assert_eq!(f.tick().await["stopped"], 1);
    assert_eq!(f.b.count("stopRecord"), 1);
    assert_eq!(f.a.count("stopRecord"), 0);
    assert_eq!(f.flag().await, 0);
    assert!(
        !f.app
            .live
            .is_pinned_for_test("ch", live::Profile::Main)
            .await
    );
    assert_eq!(
        f.app.live.summary(true, &Default::default()).await["viewers"],
        1
    );
}

#[tokio::test]
async fn plan_retries_rejected_commands_without_false_success() {
    let f = Fixture::new().await;
    f.preview().await;
    f.b.refuse.store(true, Ordering::SeqCst);
    assert_eq!(f.tick().await["started"], 0);
    assert_eq!(f.flag().await, 0);
    assert!(
        !f.app
            .live
            .is_pinned_for_test("ch", live::Profile::Main)
            .await
    );
    f.b.refuse.store(false, Ordering::SeqCst);
    assert_eq!(f.tick().await["started"], 1);
    f.b.refuse.store(true, Ordering::SeqCst);
    query("UPDATE record_plans SET enabled=0")
        .execute(&f.app.db)
        .await
        .unwrap();
    assert_eq!(f.tick().await["stopped"], 0);
    assert_eq!(f.flag().await, 1);
    f.b.refuse.store(false, Ordering::SeqCst);
    assert_eq!(f.tick().await["stopped"], 1);
    assert_eq!(f.flag().await, 0);
}

#[tokio::test]
async fn plan_reopens_after_node_loss_and_clears_stale_flags() {
    let f = Fixture::new().await;
    f.preview().await;
    assert_eq!(f.tick().await["started"], 1);
    query("UPDATE media_nodes SET status='offline' WHERE id='node-b'")
        .execute(&f.app.db)
        .await
        .unwrap();
    assert_eq!(f.app.live.evict_node("node-b").await, 1);
    assert_eq!(f.tick().await["started"], 1);
    assert_eq!(f.a.count("startRecord"), 1);
    assert_eq!(f.a.count("addStreamProxy"), 1);
    assert_eq!(f.b.count("stopRecord"), 1);
    query("UPDATE record_plans SET enabled=0")
        .execute(&f.app.db)
        .await
        .unwrap();
    assert_eq!(f.tick().await["stopped"], 1);
    assert_eq!(f.a.count("stopRecord"), 1);
    query("UPDATE record_plans SET recording=1")
        .execute(&f.app.db)
        .await
        .unwrap();
    f.tick().await;
    assert_eq!(f.flag().await, 0);
}

#[tokio::test]
async fn cleanup_retries_detached_recording_without_stopping_replacement() {
    let f = Fixture::new().await;
    f.preview().await;
    assert_eq!(f.tick().await["started"], 1);
    f.b.refuse.store(true, Ordering::SeqCst);
    query("UPDATE media_nodes SET status='offline' WHERE id='node-b'")
        .execute(&f.app.db)
        .await
        .unwrap();
    f.app.live.evict_node("node-b").await;
    assert_eq!(f.tick().await["started"], 1);
    f.b.refuse.store(false, Ordering::SeqCst);
    f.tick().await;
    assert_eq!(f.b.count("stopRecord"), 2);
    assert_eq!(f.a.count("stopRecord"), 0);
    assert_eq!(f.flag().await, 1);
}

#[tokio::test]
async fn cleanup_preserves_proxy_binding_when_node_rejects_delete() {
    let f = Fixture::new().await;
    query("INSERT INTO stream_proxies(id,channel_id,name,stream_id,url,proxy_key,zlm_node,status) VALUES('p','ch','proxy','wvp_proxy_test','rtsp://127.0.0.1/test','k','node-b','online')").execute(&f.app.db).await.unwrap();
    f.b.refuse.store(true, Ordering::SeqCst);
    assert!(f.app.streams.stop_proxy_by_id(&f.app, "p").await.is_err());
    let key: String =
        query_scalar("SELECT proxy_key FROM stream_proxies WHERE id='p' AND zlm_node='node-b'")
            .fetch_one(&f.app.db)
            .await
            .unwrap();
    assert_eq!(key, "k");
    f.b.refuse.store(false, Ordering::SeqCst);
    f.app.streams.stop_proxy_by_id(&f.app, "p").await.unwrap();
    assert_eq!(f.b.count("delStreamProxy"), 2);
    assert_eq!(f.a.count("delStreamProxy"), 0);
}

async fn seed_proxy(f: &Fixture) {
    query("INSERT INTO stream_proxies(id,channel_id,name,stream_id,url,proxy_key,zlm_node,status,on_demand) VALUES('p','ch','proxy','wvp_proxy_test','rtsp://127.0.0.1/test','k','node-b','online',1)")
        .execute(&f.app.db).await.unwrap();
}

#[tokio::test]
async fn proxy_failed_zone_change_keeps_original_settings() {
    let f = Fixture::new().await;
    seed_proxy(&f).await;
    f.b.refuse.store(true, Ordering::SeqCst);
    let edit = json!({"network_zone":"zone-new","name":"changed","enabled":false});
    let res = call(
        &f.app,
        "streams/proxies/p/update",
        &f.admin,
        Some(edit.clone()),
    )
    .await;
    assert_eq!(res.status(), Code::BAD_GATEWAY);
    let count: i64 = query_scalar("SELECT COUNT(*) FROM stream_proxies WHERE name='proxy' AND network_zone='lan' AND enabled=1 AND proxy_key='k'")
        .fetch_one(&f.app.db).await.unwrap();
    assert_eq!(count, 1);
    f.b.refuse.store(false, Ordering::SeqCst);
    let res = call(&f.app, "streams/proxies/p/update", &f.admin, Some(edit)).await;
    assert_eq!(res.status(), Code::OK);
    assert_eq!(f.b.count("delStreamProxy"), 2);
    assert_eq!(f.a.count("delStreamProxy"), 0);
}

#[tokio::test]
async fn proxy_rejected_restart_reports_error_and_can_retry() {
    let f = Fixture::new().await;
    seed_proxy(&f).await;
    query("UPDATE stream_proxies SET proxy_key='',zlm_node='',status='idle'")
        .execute(&f.app.db)
        .await
        .unwrap();
    f.a.refuse.store(true, Ordering::SeqCst);
    f.b.refuse.store(true, Ordering::SeqCst);
    let edit = json!({"on_demand":false});
    let res = call(
        &f.app,
        "streams/proxies/p/update",
        &f.admin,
        Some(edit.clone()),
    )
    .await;
    assert_eq!(res.status(), Code::BAD_GATEWAY);
    let status: String = query_scalar("SELECT status FROM stream_proxies WHERE last_error<>''")
        .fetch_one(&f.app.db)
        .await
        .unwrap();
    assert_eq!(status, "error");
    f.b.refuse.store(false, Ordering::SeqCst);
    let res = call(&f.app, "streams/proxies/p/update", &f.admin, Some(edit)).await;
    assert_eq!(res.status(), Code::OK);
    let status: String = query_scalar("SELECT status FROM stream_proxies WHERE last_error=''")
        .fetch_one(&f.app.db)
        .await
        .unwrap();
    assert_eq!(status, "pulling");
}

#[tokio::test]
async fn proxy_pending_stop_retries_on_original_node() {
    let f = Fixture::new().await;
    seed_proxy(&f).await;
    f.b.refuse.store(true, Ordering::SeqCst);
    f.app.streams.on_proxy_live_stopped(&f.app, "ch").await;
    f.app
        .streams
        .on_stream_changed(&f.app.db, "wvp_proxy_test", true, "node-b")
        .await;
    f.b.refuse.store(false, Ordering::SeqCst);
    f.app.streams.reconcile(&f.app).await;
    f.app.streams.reconcile(&f.app).await;
    assert_eq!(f.b.count("delStreamProxy"), 2);
    assert_eq!(f.a.count("delStreamProxy"), 0);
    let status: String =
        query_scalar("SELECT status FROM stream_proxies WHERE proxy_key='' AND last_error=''")
            .fetch_one(&f.app.db)
            .await
            .unwrap();
    assert_eq!(status, "idle");
}

#[tokio::test]
async fn manual_pause_survives_reconciliation_and_late_hook() {
    let f = Fixture::new().await;
    seed_proxy(&f).await;
    query("UPDATE stream_proxies SET on_demand=0")
        .execute(&f.app.db)
        .await
        .unwrap();
    let res = call(&f.app, "streams/proxies/p/stop", &f.admin, Some(json!({}))).await;
    assert_eq!(res.status(), Code::OK);
    f.app
        .streams
        .on_stream_changed(&f.app.db, "wvp_proxy_test", true, "node-b")
        .await;
    assert_eq!(f.app.streams.reconcile(&f.app).await["checked"], 0);
    assert!(
        f.app
            .streams
            .ensure_proxy_for_live(&f.app, "ch")
            .await
            .is_err()
    );
    assert_eq!(f.b.count("addStreamProxy") + f.a.count("addStreamProxy"), 0);
    f.app.streams.start_proxy_by_id(&f.app, "p").await.unwrap();
    assert_eq!(f.b.count("addStreamProxy") + f.a.count("addStreamProxy"), 1);
}

#[tokio::test]
async fn rejected_proxy_create_reports_error_and_retries_back_off() {
    let f = Fixture::new().await;
    f.a.refuse.store(true, Ordering::SeqCst);
    f.b.refuse.store(true, Ordering::SeqCst);
    let res = call(
        &f.app,
        "streams/proxies",
        &f.admin,
        Some(json!({"name":"test","url":"rtsp://127.0.0.1/test","enabled":true,"on_demand":false})),
    )
    .await;
    assert_eq!(res.status(), Code::CREATED);
    let body: Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 8192).await.unwrap())
            .unwrap();
    assert_eq!(body["status"], "error");
    assert!(!body["last_error"].as_str().unwrap().is_empty());
    assert_eq!(f.app.streams.reconcile(&f.app).await["failed"], 1);
    assert_eq!(f.app.streams.reconcile(&f.app).await["checked"], 0);
    query("UPDATE stream_proxies SET retry_at=0")
        .execute(&f.app.db)
        .await
        .unwrap();
    f.b.refuse.store(false, Ordering::SeqCst);
    assert_eq!(f.app.streams.reconcile(&f.app).await["reconnected"], 1);
}

#[tokio::test]
async fn failed_binding_write_compensates_reconnect() {
    let f = Fixture::new().await;
    seed_proxy(&f).await;
    query("UPDATE stream_proxies SET on_demand=0,zlm_node='',proxy_key=''")
        .execute(&f.app.db)
        .await
        .unwrap();
    query("CREATE TRIGGER reject_binding BEFORE UPDATE OF proxy_key ON stream_proxies BEGIN SELECT RAISE(ABORT,'test'); END").execute(&f.app.db).await.unwrap();
    let result = f.app.streams.reconcile(&f.app).await;
    assert_eq!(result["failed"], 1);
    assert_eq!(result["reconnected"], 0);
    assert_eq!(f.b.count("delStreamProxy") + f.a.count("delStreamProxy"), 1);
}

#[tokio::test]
async fn detached_proxy_survives_outage_and_retries_only_original_node() {
    let f = Fixture::new().await;
    seed_proxy(&f).await;
    let db = &f.app.db;
    query("UPDATE media_nodes SET status='offline' WHERE id='node-b'")
        .execute(db)
        .await
        .unwrap();
    query("UPDATE stream_proxies SET on_demand=0")
        .execute(db)
        .await
        .unwrap();
    crate::media_pool::detach_node_proxies(db, "node-b")
        .await
        .unwrap();
    let report = f.app.streams.reconcile(&f.app).await;
    assert_eq!(report["reconnected"], 1);
    assert_eq!(f.a.count("addStreamProxy"), 1);
    assert_eq!(f.b.count("delStreamProxy"), 0);
    query("UPDATE media_nodes SET status='online' WHERE id='node-b'")
        .execute(db)
        .await
        .unwrap();
    f.b.refuse.store(true, Ordering::SeqCst);
    let report = f.app.streams.reconcile(&f.app).await;
    assert_eq!(report["checked"], 0);
    assert_eq!(report["cleanup_failed"], 1);
    f.b.refuse.store(false, Ordering::SeqCst);
    query("UPDATE pending_proxy_stops SET retry_at=0")
        .execute(db)
        .await
        .unwrap();
    f.app.streams.reconcile(&f.app).await;
    assert_eq!(f.b.count("delStreamProxy"), 2);
    assert_eq!(f.a.count("delStreamProxy"), 0);
    let left: i64 = query_scalar("SELECT COUNT(*) FROM pending_proxy_stops")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn detached_cleanup_skips_reused_key_and_keeps_pending_stops() {
    let f = Fixture::new().await;
    seed_proxy(&f).await;
    let db = &f.app.db;
    crate::media_pool::detach_node_proxies(db, "node-b")
        .await
        .unwrap();
    query("UPDATE stream_proxies SET proxy_key='k',zlm_node='node-b',status='online'")
        .execute(db)
        .await
        .unwrap();
    f.app.streams.reconcile(&f.app).await;
    assert_eq!(f.b.count("delStreamProxy"), 0);
    query("UPDATE stream_proxies SET status='stop_pending'")
        .execute(db)
        .await
        .unwrap();
    crate::media_pool::detach_node_proxies(db, "node-b")
        .await
        .unwrap();
    f.app.streams.reconcile(&f.app).await;
    assert_eq!(f.b.count("delStreamProxy"), 1);
}

#[tokio::test]
async fn concurrent_proxy_starts_create_one_binding() {
    let f = Fixture::new().await;
    seed_proxy(&f).await;
    f.app.streams.stop_proxy_by_id(&f.app, "p").await.unwrap();
    let (first, second) = tokio::join!(
        f.app.streams.start_proxy_by_id(&f.app, "p"),
        f.app.streams.start_proxy_by_id(&f.app, "p")
    );
    assert_eq!(first.unwrap(), "pulling");
    assert_eq!(second.unwrap(), "pulling");
    assert_eq!(f.a.count("addStreamProxy") + f.b.count("addStreamProxy"), 1);
}

#[tokio::test]
async fn failed_cleanup_enqueue_does_not_lose_original_binding() {
    let f = Fixture::new().await;
    seed_proxy(&f).await;
    let db = &f.app.db;
    query("CREATE TRIGGER reject_detach BEFORE INSERT ON pending_proxy_stops BEGIN SELECT RAISE(ABORT,'test'); END").execute(db).await.unwrap();
    assert!(
        crate::media_pool::detach_node_proxies(db, "node-b")
            .await
            .is_err()
    );
    let key: String = query_scalar("SELECT proxy_key FROM stream_proxies WHERE zlm_node='node-b'")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(key, "k");
}

async fn cleanup_fixture(watermark: u64) -> (Fixture, tempfile::TempDir) {
    let f = Fixture::new().await;
    let dir = tempfile::tempdir().unwrap();
    f.app
        .cloud_record
        .configure_for_test(dir.path().to_path_buf(), watermark)
        .await;
    query("UPDATE record_plans SET enabled=0,retention_days=1,max_bytes=100")
        .execute(&f.app.db)
        .await
        .unwrap();
    (f, dir)
}

async fn insert_clip(f: &Fixture, name: &str, expired: bool, size: i64) {
    let start = if expired {
        1
    } else {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    };
    query("INSERT INTO cloud_records(id,channel_id,stream_id,file_name,file_path,file_size,start_time) VALUES(?,'ch','clip',?,?,?,?)")
        .bind(name).bind(name).bind(format!("/opt/media/bin/www/record/{name}")).bind(size).bind(start)
        .execute(&f.app.db).await.unwrap();
}

#[tokio::test]
async fn cleanup_counts_expired_bytes_once() {
    let (f, dir) = cleanup_fixture(0).await;
    for (name, expired) in [("old.mp4", true), ("recent.mp4", false)] {
        std::fs::write(dir.path().join(name), [0; 80]).unwrap();
        insert_clip(&f, name, expired, 80).await;
    }
    let result = f.tick().await;
    assert_eq!(result["deleted"], 1);
    assert!(dir.path().join("recent.mp4").exists());
    assert_eq!(result["total_bytes"], 80);
}

#[tokio::test]
async fn cleanup_keeps_index_and_retries_failed_removal() {
    let (f, dir) = cleanup_fixture(0).await;
    let path = dir.path().join("locked.mp4");
    std::fs::create_dir(&path).unwrap();
    insert_clip(&f, "locked.mp4", true, 64).await;
    let result = f.tick().await;
    assert_eq!(result["deleted"], 0);
    assert_eq!(result["total_bytes"], 64);
    assert_eq!(
        f.app.cloud_record.storage_summary(&f.app.db).await.unwrap()["cleanup_failed"],
        1
    );
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, [0; 64]).unwrap();
    assert_eq!(f.tick().await["deleted"], 1);
    assert!(!path.exists());
}

#[tokio::test]
async fn cleanup_watermark_resolves_container_paths() {
    let (f, dir) = cleanup_fixture(50).await;
    let path = dir.path().join("recent.mp4");
    std::fs::write(&path, [0; 80]).unwrap();
    insert_clip(&f, "recent.mp4", false, 80).await;
    assert_eq!(f.tick().await["deleted"], 1);
    assert!(!path.exists());
}

#[tokio::test]
async fn storage_summary_propagates_query_failure() {
    let f = Fixture::new().await;
    query("ALTER TABLE cloud_records RENAME TO unavailable_records")
        .execute(&f.app.db)
        .await
        .unwrap();
    assert!(f.app.cloud_record.storage_summary(&f.app.db).await.is_err());
}

#[tokio::test]
async fn cleanup_preserves_unarchived_uploads() {
    let (f, dir) = cleanup_fixture(50).await;
    let path = dir.path().join("upload.mp4");
    std::fs::write(&path, [0; 120]).unwrap();
    insert_clip(&f, "upload.mp4", true, 120).await;
    query("UPDATE cloud_records SET archive_status='pending'")
        .execute(&f.app.db)
        .await
        .unwrap();
    let result = f.tick().await;
    assert_eq!(result["deleted"], 0);
    assert_eq!(result["disk_alert"], true);
    assert!(path.exists());
}

#[tokio::test]
async fn cleanup_does_not_replace_failed_deletion_with_newer_footage() {
    let (f, dir) = cleanup_fixture(100).await;
    insert_clip(&f, "unmounted.mp4", true, 90).await;
    std::fs::write(dir.path().join("keep.mp4"), [0; 80]).unwrap();
    insert_clip(&f, "keep.mp4", false, 80).await;
    let result = f.tick().await;
    assert_eq!(result["cleanup_failed"], 1);
    assert_eq!(result["deleted"], 0);
    assert_eq!(result["total_bytes"], 170);
    assert_eq!(result["disk_alert"], true);
    assert!(dir.path().join("keep.mp4").exists());
}

#[tokio::test]
async fn quota_stops_after_removing_only_required_bytes() {
    let (f, dir) = cleanup_fixture(0).await;
    for name in ["a.mp4", "b.mp4", "c.mp4"] {
        std::fs::write(dir.path().join(name), [0; 45]).unwrap();
        insert_clip(&f, name, false, 45).await;
    }
    let result = f.tick().await;
    assert_eq!(result["deleted"], 1);
    assert_eq!(result["total_bytes"], 90);
    assert!(!dir.path().join("a.mp4").exists());
    assert!(dir.path().join("b.mp4").exists());
    assert!(dir.path().join("c.mp4").exists());
}

#[tokio::test]
async fn recording_health_filters_scope_and_schedule() {
    let f = Fixture::new().await;
    let allowed = std::collections::HashSet::new();
    let pool = &f.app.cloud_record;
    let db = &f.app.db;
    let hidden = pool.recording_health(db, false, &allowed, 8).await.unwrap();
    assert_eq!(hidden["enabled_plans"], 0);
    assert_eq!(hidden["missing_channels"], json!([]));
    let visible = pool.recording_health(db, true, &allowed, 8).await.unwrap();
    assert_eq!(visible["missing"], 1);
    assert_eq!(visible["missing_channels"][0]["reason"], "not_recording");
    query("UPDATE record_plans SET window_start='invalid'")
        .execute(db)
        .await
        .unwrap();
    let outside = pool.recording_health(db, true, &allowed, 8).await.unwrap();
    assert_eq!(outside["enabled_plans"], 1);
    assert_eq!(outside["due"], 0);
    assert_eq!(outside["missing"], 0);
}
