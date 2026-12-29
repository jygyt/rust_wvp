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

#[tokio::test]
async fn s3_routes_pin_history_and_reject_retargeting() {
    let f = Fixture::new().await;
    let db = &f.app.db;
    for id in ["default", "secondary"] {
        let result=call(&f.app,"cloud-records/s3/config",&f.admin,Some(json!({
            "id":id,"enabled":true,"endpoint":"https://objects.example.invalid","bucket":id,
            "access_key":"test","secret_key":"only-a-test","direct_play":true,"remote_retention_days":0
        }))).await;
        assert_eq!(result.status(), Code::OK);
    }
    query("UPDATE channels SET business_group='west' WHERE channel_id='ch'")
        .execute(db)
        .await
        .unwrap();
    for (scope, selector, target) in [
        ("global", "*", "secondary"),
        ("group", "west", "default"),
        ("device", "dev", "secondary"),
        ("channel", "ch", "default"),
    ] {
        let result = call(
            &f.app,
            "cloud-records/s3/routes",
            &f.admin,
            Some(json!({"scope":scope,"selector":selector,"target":target})),
        )
        .await;
        assert_eq!(result.status(), Code::OK);
        insert_clip(&f, scope, false, 42).await;
        let result = call(
            &f.app,
            "cloud-records/s3/backfill",
            &f.admin,
            Some(json!({"channel_id":"ch"})),
        )
        .await;
        assert_eq!(result.status(), Code::OK);
        let stored: String = query_scalar("SELECT storage_id FROM cloud_records WHERE id=?")
            .bind(scope)
            .fetch_one(db)
            .await
            .unwrap();
        assert_eq!(stored, target);
    }
    let old: String = query_scalar("SELECT storage_id FROM cloud_records WHERE id='global'")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(old, "secondary");
    query("UPDATE cloud_records SET archive_status='archived',storage_kind='s3' WHERE id='global'")
        .execute(db)
        .await
        .unwrap();
    let playback = call(&f.app, "cloud-records/global/file", &f.admin, None).await;
    assert_eq!(playback.status(), Code::TEMPORARY_REDIRECT);
    let location = playback.headers()["location"].to_str().unwrap();
    assert!(location.starts_with("https://objects.example.invalid/secondary/"));
    assert!(location.contains("X-Amz-Signature="));
    assert!(!location.contains("only-a-test"));
    let change=call(&f.app,"cloud-records/s3/config",&f.admin,Some(json!({
        "id":"secondary","enabled":true,"endpoint":"https://objects.example.invalid","bucket":"changed","access_key":"test"
    }))).await;
    assert_eq!(change.status(), Code::CONFLICT);
    let count: i64 = query_scalar("SELECT COUNT(*) FROM s3_upload_jobs")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(count, 4);
}

#[tokio::test]
async fn zlm_s3_hook_ingests_registered_target_directly_and_rejects_unknown_or_traversal() {
    let mut f = Fixture::new().await;
    let hook_key = "h".repeat(32);
    f.app.hook = Some((hook_key.clone(), "node-b".into()));
    let stream_id = f
        .app
        .live
        .seed_ready_for_test(
            "ch",
            "viewer",
            "operator",
            f.app.media.media_by_id(&f.app.db, "node-b").await.unwrap(),
        )
        .await
        .1;

    // Register target with internal + public endpoint and auto_upload_local = false.
    let save = call(
        &f.app,
        "cloud-records/s3/config",
        &f.admin,
        Some(json!({
            "id": "minio-east",
            "enabled": true,
            "direct_play": true,
            "auto_upload_local": false,
            "endpoint": "http://172.30.6.252:39000/",
            "public_endpoint": "https://vod.example.invalid/",
            "region": "us-east-1",
            "bucket": "video",
            "access_key": "AKIAEAST",
            "secret_key": "SECRET-EAST-KEY",
            "path_style": true,
            "allow_plain_http": true,
            "remote_retention_days": 30
        })),
    )
    .await;
    assert_eq!(save.status(), Code::OK);

    let send_hook = |app: &App, body: Value| {
        let key = hook_key.clone();
        let app = app.clone();
        async move {
            router(app)
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/hooks/zlm/on_record_mp4")
                        .header("content-type", "application/json")
                        .header("x-wvp-hook", key)
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap()
        }
    };

    // 1. Valid ZLM direct S3 hook with floating time_len -> ingested directly as s3/archived without upload job.
    let res = send_hook(
        &f.app,
        json!({
            "mediaServerId": "node-b",
            "app": "rtp",
            "vhost": "__defaultVhost__",
            "stream": stream_id,
            "file_name": "2026-12-29-10-00-00-0.mp4",
            "file_path": "s3://video/record/course-01/rtp/stream/2026-12-29-10-00-00-0.mp4",
            "file_size": 123456,
            "start_time": 1798500000,
            "time_len": 599.84,
            "record_tag": "course-01",
            "storage_type": "s3",
            "s3_endpoint": "http://172.30.6.252:39000",
            "s3_public_endpoint": "https://vod.example.invalid",
            "s3_bucket": "video",
            "s3_region": "us-east-1",
            "s3_object_key": "record/course-01/rtp/stream/2026-12-29-10-00-00-0.mp4"
        }),
    )
    .await;
    assert_eq!(res.status(), Code::OK);

    // Duplicate delivery is idempotent.
    let dup = send_hook(
        &f.app,
        json!({
            "mediaServerId": "node-b",
            "app": "rtp",
            "vhost": "__defaultVhost__",
            "stream": stream_id,
            "file_name": "2026-12-29-10-00-00-0.mp4",
            "file_path": "s3://video/record/course-01/rtp/stream/2026-12-29-10-00-00-0.mp4",
            "file_size": 123456,
            "start_time": 1798500000,
            "time_len": 599.84,
            "record_tag": "course-01",
            "storage_type": "s3",
            "s3_endpoint": "http://172.30.6.252:39000",
            "s3_bucket": "video",
            "s3_object_key": "record/course-01/rtp/stream/2026-12-29-10-00-00-0.mp4"
        }),
    )
    .await;
    assert_eq!(dup.status(), Code::OK);

    let row = query("SELECT storage_kind,storage_id,archive_status,object_key,duration,record_tag FROM cloud_records WHERE file_name='2026-12-29-10-00-00-0.mp4'")
        .fetch_one(&f.app.db)
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("storage_kind"), "s3");
    assert_eq!(row.get::<String, _>("storage_id"), "minio-east");
    assert_eq!(row.get::<String, _>("archive_status"), "archived");
    assert_eq!(
        row.get::<String, _>("object_key"),
        "record/course-01/rtp/stream/2026-12-29-10-00-00-0.mp4"
    );
    assert_eq!(row.get::<i64, _>("duration"), 600);
    assert_eq!(row.get::<String, _>("record_tag"), "course-01");
    let jobs: i64 = query_scalar("SELECT COUNT(*) FROM s3_upload_jobs")
        .fetch_one(&f.app.db)
        .await
        .unwrap();
    assert_eq!(jobs, 0);

    // 2. Unregistered endpoint, spoofed endpoint paired with valid public_endpoint, and traversal object_key must be rejected.
    for (fname, ep, pub_ep, key) in [
        ("evil.mp4", "http://evil.invalid:9000", "", "record/a.mp4"),
        (
            "spoof.mp4",
            "http://evil.invalid:9000",
            "https://vod.example.invalid",
            "record/spoof.mp4",
        ),
        ("trav.mp4", "http://172.30.6.252:39000", "", "../secret.mp4"),
    ] {
        let r = send_hook(
            &f.app,
            json!({
                "mediaServerId": "node-b",
                "app": "rtp",
                "vhost": "__defaultVhost__",
                "stream": stream_id,
                "file_name": fname,
                "file_path": "s3://video/bad",
                "file_size": 1000,
                "start_time": 1798500100,
                "time_len": 10.0,
                "storage_type": "s3",
                "s3_endpoint": ep,
                "s3_public_endpoint": pub_ep,
                "s3_bucket": "video",
                "s3_object_key": key
            }),
        )
        .await;
        assert_eq!(r.status(), Code::OK);
        let body: Value =
            serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 8192).await.unwrap())
                .unwrap();
        assert_eq!(body["code"], 400);
        let cnt: i64 = query_scalar("SELECT COUNT(*) FROM cloud_records WHERE file_name=?")
            .bind(fname)
            .fetch_one(&f.app.db)
            .await
            .unwrap();
        assert_eq!(cnt, 0, "untrusted hook {fname} must not be stored");
    }

    // 3. Local fallback hook with auto_upload_local=false stores locally without queueing S3 upload.
    let route = call(
        &f.app,
        "cloud-records/s3/routes",
        &f.admin,
        Some(json!({"scope": "global", "selector": "*", "target": "minio-east"})),
    )
    .await;
    assert_eq!(route.status(), Code::OK);
    let loc = send_hook(
        &f.app,
        json!({
            "mediaServerId": "node-b",
            "app": "rtp",
            "vhost": "__defaultVhost__",
            "stream": stream_id,
            "file_name": "fallback.mp4",
            "file_path": "/opt/media/bin/www/record/fallback.mp4",
            "file_size": 2048,
            "start_time": 1798500200,
            "time_len": 12.2,
            "storage_type": "local"
        }),
    )
    .await;
    assert_eq!(loc.status(), Code::OK);
    let jobs_after: i64 = query_scalar("SELECT COUNT(*) FROM s3_upload_jobs")
        .fetch_one(&f.app.db)
        .await
        .unwrap();
    assert_eq!(jobs_after, 0);
}

#[tokio::test]
async fn s3_public_endpoint_presign_direct_play_download_and_target_delete_guards() {
    let f = Fixture::new().await;
    for (id, pub_ep) in [
        ("default", ""),
        ("minio-east", "https://vod.example.invalid"),
        ("unused-node", ""),
    ] {
        let res = call(
            &f.app,
            "cloud-records/s3/config",
            &f.admin,
            Some(json!({
                "id": id,
                "enabled": true,
                "direct_play": true,
                "auto_upload_local": false,
                "endpoint": "http://10.0.0.10:9000",
                "public_endpoint": pub_ep,
                "bucket": id,
                "access_key": "AKIA1",
                "secret_key": "SECRET-KEY-TEST",
                "path_style": true,
                "allow_plain_http": true,
                "remote_retention_days": 30
            })),
        )
        .await;
        assert_eq!(res.status(), Code::OK);
    }

    query(
        "INSERT INTO cloud_records(id,channel_id,stream_id,file_name,file_path,file_size,start_time,duration,storage_kind,storage_id,object_key,archive_status) VALUES('rec-pub','ch','s1','demo.mp4','s3://minio-east/a/demo.mp4',4096,1798500000,60,'s3','minio-east','a/demo.mp4','archived')",
    )
    .execute(&f.app.db)
    .await
    .unwrap();

    // Direct play uses public_endpoint.
    let play = call(&f.app, "cloud-records/rec-pub/file", &f.admin, None).await;
    assert_eq!(play.status(), Code::TEMPORARY_REDIRECT);
    let loc = play.headers()["location"].to_str().unwrap();
    assert!(
        loc.starts_with("https://vod.example.invalid/minio-east/a/demo.mp4?"),
        "unexpected direct play location: {loc}"
    );
    assert!(loc.contains("X-Amz-Signature="));

    // Direct download also uses 307 + response-content-disposition.
    let dl = call(
        &f.app,
        "cloud-records/rec-pub/file?download=1",
        &f.admin,
        None,
    )
    .await;
    assert_eq!(dl.status(), Code::TEMPORARY_REDIRECT);
    let dl_loc = dl.headers()["location"].to_str().unwrap();
    assert!(
        dl_loc.starts_with("https://vod.example.invalid/minio-east/a/demo.mp4?"),
        "unexpected download location: {dl_loc}"
    );
    assert!(
        dl_loc.contains("response-content-disposition=attachment"),
        "download redirect must sign response-content-disposition: {dl_loc}"
    );

    // Updating public_endpoint / direct_play (or equivalent trailing-slash endpoint) on a target with history succeeds; changing bucket returns 409.
    let ok_update = call(
        &f.app,
        "cloud-records/s3/config",
        &f.admin,
        Some(json!({
            "id": "minio-east",
            "enabled": true,
            "direct_play": true,
            "auto_upload_local": false,
            "endpoint": "http://10.0.0.10:9000/",
            "public_endpoint": "https://cdn.example.invalid",
            "bucket": "minio-east",
            "access_key": "AKIA1",
            "path_style": true,
            "allow_plain_http": true,
            "remote_retention_days": 15
        })),
    )
    .await;
    assert_eq!(ok_update.status(), Code::OK);

    let bad_bucket = call(
        &f.app,
        "cloud-records/s3/config",
        &f.admin,
        Some(json!({
            "id": "minio-east",
            "enabled": true,
            "endpoint": "http://10.0.0.10:9000",
            "bucket": "other-bucket",
            "access_key": "AKIA1",
            "allow_plain_http": true
        })),
    )
    .await;
    assert_eq!(bad_bucket.status(), Code::CONFLICT);

    // Delete guards: default -> 409, in-use minio-east -> 409, unused-node -> 200.
    assert_eq!(
        call(
            &f.app,
            "cloud-records/s3/targets/default/delete",
            &f.admin,
            Some(json!({})),
        )
        .await
        .status(),
        Code::CONFLICT
    );
    assert_eq!(
        call(
            &f.app,
            "cloud-records/s3/targets/minio-east/delete",
            &f.admin,
            Some(json!({})),
        )
        .await
        .status(),
        Code::CONFLICT
    );
    assert_eq!(
        call(
            &f.app,
            "cloud-records/s3/targets/unused-node/delete",
            &f.admin,
            Some(json!({})),
        )
        .await
        .status(),
        Code::OK
    );
}

#[tokio::test]
async fn cloud_records_sql_pagination_enforces_scope_and_record_tag_filter() {
    let f = Fixture::new().await;
    query("INSERT INTO channels(channel_id,device_id,code,name,parent,source_type,status,revision) VALUES('ch2','dev','82000000001310000002','gate2','dev','onvif','ON',1)")
        .execute(&f.app.db)
        .await
        .unwrap();

    // Create a restricted operator role with live:play ONLY on channel `ch` (not `ch2`).
    assert!(
        call(
            &f.app,
            "roles",
            &f.admin,
            Some(json!({
                "name": "ch1-viewer",
                "actions": ["live:play"],
                "scopes": ["ch"]
            })),
        )
        .await
        .status()
        .is_success()
    );
    assert!(
        call(
            &f.app,
            "users",
            &f.admin,
            Some(json!({
                "username": "op1",
                "password": "Operator-test-only-123",
                "roles": ["ch1-viewer"]
            })),
        )
        .await
        .status()
        .is_success()
    );
    let op_cookie = cookie(
        &call(
            &f.app,
            "login",
            "",
            Some(json!({"username": "op1", "password": "Operator-test-only-123"})),
        )
        .await,
    );

    for (id, ch, fname, ts, tag) in [
        ("r1", "ch", "a1.mp4", 1798500100, "course-01"),
        ("r2", "ch", "a2.mp4", 1798500200, "course-01"),
        ("r3", "ch", "a3.mp4", 1798500300, "course-01"),
        ("r4", "ch", "other.mp4", 1798500400, "other-tag"),
        ("r5", "ch2", "secret.mp4", 1798500500, "course-01"),
    ] {
        query(
            "INSERT INTO cloud_records(id,channel_id,stream_id,file_name,file_path,file_size,start_time,duration,storage_kind,storage_id,object_key,archive_status,record_tag) \
             VALUES(?,?,?,?,'/tmp/x',1024,?,60,'s3','default','k','archived',?)",
        )
        .bind(id)
        .bind(ch)
        .bind(format!("s_{id}"))
        .bind(fname)
        .bind(ts)
        .bind(tag)
        .execute(&f.app.db)
        .await
        .unwrap();
    }

    // Restricted user sees ONLY ch records matching record_tag `course-01` (total=3, never ch2!).
    let p1: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            call(
                &f.app,
                "cloud-records?q=course-01&page=1&page_size=2",
                &op_cookie,
                None,
            )
            .await
            .into_body(),
            16384,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(p1["total"], 3, "{p1}");
    assert_eq!(p1["items"].as_array().unwrap().len(), 2);
    assert_eq!(p1["items"][0]["id"], "r3");
    assert_eq!(p1["items"][0]["record_tag"], "course-01");
    assert_eq!(p1["items"][1]["id"], "r2");

    let p2: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            call(
                &f.app,
                "cloud-records?q=course-01&page=2&page_size=2",
                &op_cookie,
                None,
            )
            .await
            .into_body(),
            16384,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(p2["total"], 3);
    assert_eq!(p2["items"].as_array().unwrap().len(), 1);
    assert_eq!(p2["items"][0]["id"], "r1");
}

#[tokio::test]
async fn serve_local_file_streams_full_range_and_flv_content_type() {
    let (f, dir) = cleanup_fixture(0).await;
    let mp4_bytes = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let flv_bytes = b"FLV\x01\x05\x00\x00\x00\x09\x00\x00\x00\x00";
    std::fs::write(dir.path().join("clip.mp4"), mp4_bytes).unwrap();
    std::fs::write(dir.path().join("legacy.flv"), flv_bytes).unwrap();
    insert_clip(&f, "clip.mp4", false, mp4_bytes.len() as i64).await;
    insert_clip(&f, "legacy.flv", false, flv_bytes.len() as i64).await;

    // 1. Full GET 200 streaming MP4.
    let full = call(&f.app, "cloud-records/clip.mp4/file", &f.admin, None).await;
    assert_eq!(full.status(), Code::OK);
    assert_eq!(full.headers()[header::CONTENT_TYPE], "video/mp4");
    assert_eq!(
        &axum::body::to_bytes(full.into_body(), 1024).await.unwrap()[..],
        mp4_bytes
    );

    // 2. Partial Range 206 streaming MP4.
    let range_res = router(f.app.clone())
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/cloud-records/clip.mp4/file")
                .header("host", "127.0.0.1:18080")
                .header("Cookie", &f.admin)
                .header(header::RANGE, "bytes=4-11")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(range_res.status(), Code::PARTIAL_CONTENT);
    assert_eq!(
        range_res.headers()[header::CONTENT_RANGE],
        format!("bytes 4-11/{}", mp4_bytes.len())
    );
    assert_eq!(
        &axum::body::to_bytes(range_res.into_body(), 1024)
            .await
            .unwrap()[..],
        &mp4_bytes[4..=11]
    );

    // 3. Invalid Range -> 416.
    let bad_range = router(f.app.clone())
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/cloud-records/clip.mp4/file")
                .header("host", "127.0.0.1:18080")
                .header("Cookie", &f.admin)
                .header(header::RANGE, "bytes=9999-10000")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_range.status(), Code::RANGE_NOT_SATISFIABLE);

    // 4. Legacy FLV returns video/x-flv.
    let flv_res = call(&f.app, "cloud-records/legacy.flv/file", &f.admin, None).await;
    assert_eq!(flv_res.status(), Code::OK);
    assert_eq!(flv_res.headers()[header::CONTENT_TYPE], "video/x-flv");
    assert_eq!(
        &axum::body::to_bytes(flv_res.into_body(), 1024)
            .await
            .unwrap()[..],
        flv_bytes
    );
}

#[tokio::test]
async fn s3_expiry_query_uses_composite_index_and_throttles_idle_scans() {
    let f = Fixture::new().await;
    let plan_rows = query(&format!(
        "EXPLAIN QUERY PLAN {}",
        crate::s3_archive::EXPIRED_RECORDS_SQL
    ))
    .bind("default")
    .bind(1_700_000_000i64)
    .bind(1_700_000_000i64)
    .fetch_all(&f.app.db)
    .await
    .unwrap();
    let plan_text: String = plan_rows
        .into_iter()
        .map(|r| r.get::<String, _>("detail"))
        .collect::<Vec<_>>()
        .join(" | ");
    assert!(
        plan_text.contains("idx_cloud_records_storage_expiry"),
        "expiry query must use composite index: {plan_text}"
    );
    assert!(
        !plan_text.contains("USE TEMP B-TREE"),
        "expiry query should avoid temp sort b-tree: {plan_text}"
    );
    assert!(
        plan_text.contains("start_time<?"),
        "expiry query must bind an indexed start_time range predicate: {plan_text}"
    );
}

#[tokio::test]
async fn s3_late_hook_survives_stop_and_failed_writes_replay_once() {
    let mut f = Fixture::new().await;
    f.app.hook = Some(("h".repeat(32), "node-b".into()));
    let db = &f.app.db;
    assert_eq!(f.tick().await["started"], 1);
    let stream: String =
        query_scalar("SELECT stream_id FROM record_stream_bindings WHERE node_id='node-b'")
            .fetch_one(db)
            .await
            .unwrap();
    query("UPDATE record_plans SET enabled=0")
        .execute(db)
        .await
        .unwrap();
    assert_eq!(f.tick().await["stopped"], 1);
    f.app.live.evict_node("node-b").await;
    query("DELETE FROM active_dialogs")
        .execute(db)
        .await
        .unwrap();
    query("INSERT INTO s3_targets(id,enabled,endpoint,bucket) VALUES('late',1,'https://store.invalid','video')").execute(db).await.unwrap();
    let send = |stream: &str, name: &str| {
        let app = f.app.clone();
        let body = json!({"mediaServerId":"node-b","app":"rtp","vhost":"__defaultVhost__","stream":stream,
            "file_name":name,"file_path":format!("s3://video/{name}"),"file_size":12345,
            "start_time":1798500000,"time_len":600,"storage_type":"s3",
            "s3_endpoint":"https://store.invalid","s3_bucket":"video","s3_object_key":name});
        async move {
            router(app)
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/hooks/zlm/on_record_mp4")
                        .header("content-type", "application/json")
                        .header("x-wvp-hook", "h".repeat(32))
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap()
                .status()
        }
    };
    assert_eq!(send(&stream, "late.mp4").await, Code::OK);
    query("CREATE TRIGGER fail_index BEFORE INSERT ON cloud_records BEGIN SELECT RAISE(ABORT,'forced write failure'); END").execute(db).await.unwrap();
    for _ in 0..2 {
        assert_eq!(send(&stream, "retry.mp4").await, Code::SERVICE_UNAVAILABLE);
    }
    assert_eq!(
        query_scalar::<i64>("SELECT COUNT(*) FROM pending_record_hooks")
            .fetch_one(db)
            .await
            .unwrap(),
        1
    );
    query("DROP TRIGGER fail_index").execute(db).await.unwrap();
    query("UPDATE pending_record_hooks SET retry_at=1")
        .execute(db)
        .await
        .unwrap();
    crate::hook::retry_record_hooks(&f.app).await.unwrap();
    assert_eq!(send(&stream, "retry.mp4").await, Code::OK);
    assert_eq!(
        query_scalar::<i64>(
            "SELECT COUNT(*) FROM cloud_records WHERE channel_id='ch' AND storage_id='late'"
        )
        .fetch_one(db)
        .await
        .unwrap(),
        2
    );
    assert_eq!(
        query_scalar::<i64>("SELECT COUNT(*) FROM pending_record_hooks")
            .fetch_one(db)
            .await
            .unwrap(),
        0
    );
    query("UPDATE record_stream_bindings SET expires_at=1")
        .execute(db)
        .await
        .unwrap();
    assert_eq!(send(&stream, "orphan.mp4").await, Code::SERVICE_UNAVAILABLE);
    assert_eq!(send(&stream, "retry.mp4").await, Code::OK);
    let summary = f.app.cloud_record.storage_summary(db).await.unwrap();
    assert_eq!(summary["pending_record_hooks"], 1);
    assert_eq!(summary["manual_recovery_hooks"], 0);
    query("UPDATE pending_record_hooks SET retry_at=1,expires_at=1")
        .execute(db)
        .await
        .unwrap();
    crate::hook::retry_record_hooks(&f.app).await.unwrap();
    assert_eq!(
        query_scalar::<i64>("SELECT retry_at FROM pending_record_hooks")
            .fetch_one(db)
            .await
            .unwrap(),
        0
    );
    let summary_after = f.app.cloud_record.storage_summary(db).await.unwrap();
    assert_eq!(summary_after["pending_record_hooks"], 0);
    assert_eq!(summary_after["manual_recovery_hooks"], 1);
}

#[tokio::test]
async fn s3_hook_resolves_media_node_alias_and_rejects_empty_filename() {
    let mut f = Fixture::new().await;
    f.app.hook = Some(("h".repeat(32), "env-fallback".into()));
    let db = &f.app.db;
    query("UPDATE media_nodes SET zlm_node_id='zlm-real-b' WHERE id='node-b'")
        .execute(db)
        .await
        .unwrap();
    assert_eq!(f.tick().await["started"], 1);
    let stream: String =
        query_scalar("SELECT stream_id FROM record_stream_bindings WHERE node_id='node-b'")
            .fetch_one(db)
            .await
            .unwrap();
    query("UPDATE record_plans SET enabled=0")
        .execute(db)
        .await
        .unwrap();
    assert_eq!(f.tick().await["stopped"], 1);
    f.app.live.evict_node("node-b").await;
    query("DELETE FROM active_dialogs")
        .execute(db)
        .await
        .unwrap();
    query("INSERT INTO s3_targets(id,enabled,endpoint,bucket) VALUES('alias-target',1,'https://alias.invalid','video')")
        .execute(db)
        .await
        .unwrap();

    // ZLM sends its own mediaServerId (`zlm-real-b`) rather than WVP's media_nodes.id (`node-b`).
    let ok_res = router(f.app.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/hooks/zlm/on_record_mp4")
                .header("content-type", "application/json")
                .header("x-wvp-hook", "h".repeat(32))
                .body(Body::from(
                    json!({
                        "mediaServerId": "zlm-real-b",
                        "app": "rtp",
                        "vhost": "__defaultVhost__",
                        "stream": stream,
                        "file_name": "alias-late.mp4",
                        "file_path": "s3://video/alias-late.mp4",
                        "file_size": 2048,
                        "start_time": 1798500100,
                        "time_len": 60.0,
                        "storage_type": "s3",
                        "s3_endpoint": "https://alias.invalid",
                        "s3_bucket": "video",
                        "s3_object_key": "clips/alias-late.mp4"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_res.status(), Code::OK);
    let ok_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(ok_res.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ok_body["code"], 0);
    assert_eq!(
        query_scalar::<i64>(
            "SELECT COUNT(*) FROM cloud_records WHERE channel_id='ch' AND file_name='alias-late.mp4' AND storage_id='alias-target'"
        )
        .fetch_one(db)
        .await
        .unwrap(),
        1
    );

    // Empty file_name is a client error (code 400) and must never enter pending_record_hooks.
    let bad_res = router(f.app.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/hooks/zlm/on_record_mp4")
                .header("content-type", "application/json")
                .header("x-wvp-hook", "h".repeat(32))
                .body(Body::from(
                    json!({
                        "mediaServerId": "zlm-real-b",
                        "app": "rtp",
                        "vhost": "__defaultVhost__",
                        "stream": stream,
                        "file_name": "   ",
                        "file_path": "s3://video/empty",
                        "file_size": 0,
                        "start_time": 1798500200,
                        "time_len": 1.0,
                        "storage_type": "s3",
                        "s3_endpoint": "https://alias.invalid",
                        "s3_bucket": "video",
                        "s3_object_key": "clips/empty.mp4"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_res.status(), Code::OK);
    let bad_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(bad_res.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(bad_body["code"], 400);
    assert_eq!(
        query_scalar::<i64>("SELECT COUNT(*) FROM pending_record_hooks")
            .fetch_one(db)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn s3_conflicting_endpoint_aliases_fail_closed_for_new_and_legacy_nodes() {
    let f = Fixture::new().await;
    check_target_aliases(&f.app, &f.admin).await;

    // Also exercise real multi-connection WAL SQLite where BEGIN IMMEDIATE prevents 500 snapshot conflicts.
    let dir = tempfile::tempdir().unwrap();
    let db_file = dir.path().join("wal-s3-aliases.db");
    let url = format!(
        "sqlite://{}?mode=rwc",
        db_file.to_string_lossy().replace('\\', "/")
    );
    let wal_app = init(&url).await.unwrap();
    let wal_admin = cookie(
        &call(
            &wal_app,
            "login",
            "",
            Some(json!({"password":"Test-only-credential","setup":true})),
        )
        .await,
    );
    check_target_aliases(&wal_app, &wal_admin).await;
    wal_app.db.close().await;

    wvp_storage::conformance::with_test_postgres(|pool| async move {
        let app = init_with_db(DbPool::Postgres(pool), None).await.unwrap();
        let admin = call(
            &app,
            "login",
            "",
            Some(json!({"password":"Test-only-credential","setup":true})),
        )
        .await;
        let cookie = admin.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        check_target_aliases(&app, cookie).await;
    })
    .await;
}

async fn check_target_aliases(app: &App, admin: &str) {
    let save = |id: &str, ep: &str, public: &str| {
        call(
            app,
            "cloud-records/s3/config",
            admin,
            Some(json!({
                "id":id,"enabled":true,"endpoint":ep,"public_endpoint":public,"bucket":"video",
                "access_key":"test","secret_key":"only-a-test","remote_retention_days":1
            })),
        )
    };
    let (a, b) = tokio::join!(
        save("one", "https://Store.invalid:443/", "https://vod.invalid"),
        save("two", "https://store.invalid", "https://vod.invalid")
    );
    assert!(matches!(
        (a.status(), b.status()),
        (Code::OK, Code::CONFLICT) | (Code::CONFLICT, Code::OK)
    ));
    assert_eq!(
        save("three", "https://vod.invalid", "").await.status(),
        Code::CONFLICT
    );
    assert_eq!(
        save("four", "https://other.invalid", "https://store.invalid/")
            .await
            .status(),
        Code::CONFLICT
    );
    query("INSERT INTO s3_targets(id,enabled,endpoint,bucket) VALUES('legacy',1,'https://store.invalid','video')").execute(&app.db).await.unwrap();
    assert_eq!(
        crate::s3_archive::match_registered_target(&app.db, "https://store.invalid", "", "video")
            .await,
        Err(Code::CONFLICT)
    );
}

#[tokio::test]
async fn s3_expiring_either_copy_preserves_the_remaining_recording() {
    let (f, dir) = cleanup_fixture(0).await;
    let db = &f.app.db;
    for (name, expired) in [("remote.mp4", true), ("local.mp4", false)] {
        std::fs::write(dir.path().join(name), [0; 40]).unwrap();
        insert_clip(&f, name, expired, 40).await;
    }
    query("UPDATE cloud_records SET storage_kind='s3',archive_status='archived',local_copy=1,object_key=file_name").execute(db).await.unwrap();
    query("INSERT INTO s3_upload_jobs(record_id,object_key,status) SELECT id,object_key,'completed' FROM cloud_records").execute(db).await.unwrap();
    assert_eq!(
        f.app.cloud_record.storage_summary(db).await.unwrap()["total_bytes"],
        80
    );
    let result = f.tick().await;
    assert_eq!(result["total_bytes"], 40);
    assert!(!dir.path().join("remote.mp4").exists());
    assert_eq!(query_scalar::<i64>("SELECT COUNT(*) FROM cloud_records WHERE id='remote.mp4' AND storage_kind='s3' AND local_copy=0 AND file_path=''").fetch_one(db).await.unwrap(),1);
    for name in ["local.mp4", "remote.mp4"] {
        assert_eq!(
            crate::s3_archive::finish_remote_expiry(db, name, "default", name)
                .await
                .unwrap(),
            1
        );
    }
    assert_eq!(
        query_scalar::<i64>("SELECT COUNT(*) FROM s3_upload_jobs")
            .fetch_one(db)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        query_scalar::<String>("SELECT storage_kind FROM cloud_records")
            .fetch_one(db)
            .await
            .unwrap(),
        "local"
    );
    assert!(dir.path().join("local.mp4").exists());
    assert_eq!(
        call(&f.app, "cloud-records/local.mp4/file", &f.admin, None)
            .await
            .status(),
        Code::OK
    );
}

#[tokio::test]
async fn s3_archive_workers_isolate_slow_target_and_report_backlog() {
    let (f, dir) = cleanup_fixture(0).await;
    let db = &f.app.db;
    let slow_started = Arc::new(tokio::sync::Notify::new());
    let slow_notify = slow_started.clone();

    let payload = b"0123456789ABCDEF0123456789ABCDEF";
    let payload_len = payload.len().to_string();
    let head_len = payload_len.clone();
    let mock = Router::new()
        .route(
            "/slow-bucket/{*key}",
            axum::routing::put(move || {
                let notify = slow_notify.clone();
                async move {
                    notify.notify_one();
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    Code::OK
                }
            }),
        )
        .route(
            "/fast-bucket/{*key}",
            axum::routing::put(|| async { Code::OK }).head(move || {
                let len = head_len.clone();
                async move {
                    axum::http::Response::builder()
                        .status(Code::OK)
                        .header(header::CONTENT_LENGTH, len)
                        .body(Body::empty())
                        .unwrap()
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });

    for (id, bucket) in [("slow", "slow-bucket"), ("fast", "fast-bucket")] {
        let save = call(
            &f.app,
            "cloud-records/s3/config",
            &f.admin,
            Some(json!({
                "id": id,
                "enabled": true,
                "auto_upload_local": true,
                "delete_local_after_upload": false,
                "endpoint": format!("http://{addr}"),
                "region": "us-east-1",
                "bucket": bucket,
                "access_key": "test-ak",
                "secret_key": "test-sk",
                "path_style": true,
                "allow_plain_http": true,
                "remote_retention_days": 0
            })),
        )
        .await;
        assert_eq!(save.status(), Code::OK);
    }

    for (rec, target, key) in [
        ("slow.mp4", "slow", "wvp/ch/slow.mp4"),
        ("fast.mp4", "fast", "wvp/ch/fast.mp4"),
    ] {
        std::fs::write(dir.path().join(rec), payload).unwrap();
        insert_clip(&f, rec, false, payload.len() as i64).await;
        query("UPDATE cloud_records SET storage_id=?,object_key=?,archive_status='pending' WHERE id=?")
            .bind(target)
            .bind(key)
            .bind(rec)
            .execute(db)
            .await
            .unwrap();
        query("INSERT INTO s3_upload_jobs(record_id,object_key,status) VALUES(?,?,'pending')")
            .bind(rec)
            .bind(key)
            .execute(db)
            .await
            .unwrap();
    }

    // Backlog counts are reported per target before workers drain the queue.
    let cfg_res = call(&f.app, "cloud-records/s3/config?id=fast", &f.admin, None).await;
    assert_eq!(cfg_res.status(), Code::OK);
    let cfg_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(cfg_res.into_body(), 16384)
            .await
            .unwrap(),
    )
    .unwrap();
    let targets = cfg_json["targets"].as_array().unwrap();
    let fast_meta = targets.iter().find(|t| t["id"] == "fast").unwrap();
    assert_eq!(fast_meta["pending_jobs"], 1);
    assert_eq!(fast_meta["failed_jobs"], 0);

    let worker_handle = tokio::spawn(crate::s3_archive::run_archive_workers_with_poll(
        db.clone(),
        dir.path().to_path_buf(),
        std::time::Duration::from_millis(50),
    ));

    // Wait until slow upload is in flight, then confirm fast completes well before slow finishes.
    tokio::time::timeout(std::time::Duration::from_secs(2), slow_started.notified())
        .await
        .expect("slow worker should start");

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let status: String =
            query_scalar("SELECT status FROM s3_upload_jobs WHERE record_id='fast.mp4'")
                .fetch_one(db)
                .await
                .unwrap();
        if status == "completed" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "fast target should not wait on slow target (status={status})"
        );
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }

    let slow_status: String =
        query_scalar("SELECT status FROM s3_upload_jobs WHERE record_id='slow.mp4'")
            .fetch_one(db)
            .await
            .unwrap();
    assert_eq!(slow_status, "uploading");
    let fast_row = query("SELECT storage_kind,local_copy FROM cloud_records WHERE id='fast.mp4'")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(fast_row.get::<String, _>("storage_kind"), "s3");
    assert_eq!(fast_row.get::<i64, _>("local_copy"), 1);

    worker_handle.abort();
    srv.abort();
}

#[tokio::test]
async fn s3_proxy_playback_streams_full_and_range_via_pooled_client() {
    let f = Fixture::new().await;
    let body_bytes = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ".to_vec();
    let full_bytes = body_bytes.clone();
    let mock = Router::new().route(
        "/vod/clips/demo.mp4",
        axum::routing::get(move |h: HeaderMap| {
            let data = full_bytes.clone();
            async move {
                if let Some(raw) = h.get(header::RANGE).and_then(|v| v.to_str().ok())
                    && raw == "bytes=4-11"
                {
                    return axum::http::Response::builder()
                        .status(Code::PARTIAL_CONTENT)
                        .header(header::CONTENT_TYPE, "video/mp4")
                        .header(header::CONTENT_RANGE, format!("bytes 4-11/{}", data.len()))
                        .header(header::CONTENT_LENGTH, "8")
                        .body(Body::from(data[4..=11].to_vec()))
                        .unwrap();
                }
                axum::http::Response::builder()
                    .status(Code::OK)
                    .header(header::CONTENT_TYPE, "video/mp4")
                    .header(header::CONTENT_LENGTH, data.len().to_string())
                    .body(Body::from(data))
                    .unwrap()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });

    let save = call(
        &f.app,
        "cloud-records/s3/config",
        &f.admin,
        Some(json!({
            "id": "proxy-s3",
            "enabled": true,
            "direct_play": false,
            "auto_upload_local": false,
            "endpoint": format!("http://{addr}"),
            "region": "us-east-1",
            "bucket": "vod",
            "access_key": "test-ak",
            "secret_key": "test-sk",
            "path_style": true,
            "allow_plain_http": true,
            "remote_retention_days": 30
        })),
    )
    .await;
    assert_eq!(save.status(), Code::OK);

    query(
        "INSERT INTO cloud_records(id,channel_id,stream_id,file_name,file_path,file_size,start_time,duration,storage_kind,storage_id,object_key,archive_status,local_copy) \
         VALUES('rec-proxy','ch','wvp_proxy','demo.mp4','',?,1798500000,60,'s3','proxy-s3','clips/demo.mp4','archived',0)",
    )
    .bind(body_bytes.len() as i64)
    .execute(&f.app.db)
    .await
    .unwrap();

    // 1. Full proxy stream.
    let full = call(&f.app, "cloud-records/rec-proxy/file", &f.admin, None).await;
    assert_eq!(full.status(), Code::OK);
    assert_eq!(full.headers()[header::CONTENT_TYPE], "video/mp4");
    assert_eq!(
        &axum::body::to_bytes(full.into_body(), 1024).await.unwrap()[..],
        &body_bytes[..]
    );

    // 2. Range 206 proxy stream reusing the pooled streaming HTTP client.
    let range_res = router(f.app.clone())
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/cloud-records/rec-proxy/file")
                .header("host", "127.0.0.1:18080")
                .header("Cookie", &f.admin)
                .header(header::RANGE, "bytes=4-11")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(range_res.status(), Code::PARTIAL_CONTENT);
    assert_eq!(
        range_res.headers()[header::CONTENT_RANGE],
        format!("bytes 4-11/{}", body_bytes.len())
    );
    assert_eq!(
        &axum::body::to_bytes(range_res.into_body(), 1024)
            .await
            .unwrap()[..],
        &body_bytes[4..=11]
    );

    srv.abort();
}
