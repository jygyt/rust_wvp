//! Shared conformance test suite executed identically against SQLite and PostgreSQL backends.
use crate::repo::{ChannelRecord, Repository};
use sa_token_adapter::storage::SaStorage;
use std::time::Duration;

/// Run fixtures in a private schema so the session clear and fixed device IDs
/// never touch an existing installation or interfere with a concurrent suite.
pub async fn with_test_postgres<F, Fut>(test: F)
where
    F: FnOnce(sqlx::PgPool) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let Ok(url) = std::env::var("WVP_TEST_PG_URL") else {
        return;
    };
    if url.trim().is_empty() {
        return;
    }
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let schema = format!("wvp_test_{}_{nonce}", std::process::id());
    let options = url
        .parse::<sqlx::postgres::PgConnectOptions>()
        .unwrap()
        .options([("search_path", schema.as_str())]);
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_with(options)
        .await
        .unwrap();
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&pool)
        .await
        .unwrap();
    // Join first so a failed assertion still allows the schema to be dropped.
    let run = tokio::spawn(test(pool.clone())).await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    run.unwrap();
}

pub async fn run_session_conformance<S: SaStorage + Sync>(store: &S) {
    store.clear().await.unwrap();

    // 1. Basic set/get/exists/ttl/expire/delete.
    store
        .set("ns1:tok:a", "alice", Some(Duration::from_secs(60)))
        .await
        .unwrap();
    store
        .set("ns2:tok:a", "bob", Some(Duration::from_secs(60)))
        .await
        .unwrap();
    assert_eq!(
        store.get("ns1:tok:a").await.unwrap().as_deref(),
        Some("alice")
    );
    assert_eq!(
        store.get("ns2:tok:a").await.unwrap().as_deref(),
        Some("bob")
    );
    assert!(store.exists("ns1:tok:a").await.unwrap());
    assert!(store.ttl("ns1:tok:a").await.unwrap().is_some());

    // 2. Expiry rejection.
    store.expire("ns1:tok:a", Duration::ZERO).await.unwrap();
    tokio::time::sleep(Duration::from_millis(15)).await;
    assert_eq!(store.get("ns1:tok:a").await.unwrap(), None);
    assert!(!store.exists("ns1:tok:a").await.unwrap());

    // 3. Atomic set_if_absent & compare_and_swap & compare_and_delete & get_del.
    assert!(
        store
            .set_if_absent("cas:k", "v1", Some(Duration::from_secs(60)))
            .await
            .unwrap()
    );
    assert!(
        !store
            .set_if_absent("cas:k", "v2", Some(Duration::from_secs(60)))
            .await
            .unwrap()
    );
    assert!(
        !store
            .compare_and_swap("cas:k", Some("wrong"), "v2", None)
            .await
            .unwrap()
    );
    assert!(
        store
            .compare_and_swap("cas:k", Some("v1"), "v2", Some(Duration::from_secs(60)))
            .await
            .unwrap()
    );
    assert!(!store.compare_and_delete("cas:k", "v1").await.unwrap());
    assert!(store.compare_and_delete("cas:k", "v2").await.unwrap());
    assert_eq!(store.get("cas:k").await.unwrap(), None);

    store.set("once:k", "payload", None).await.unwrap();
    assert_eq!(
        store.get_del("once:k").await.unwrap().as_deref(),
        Some("payload")
    );
    assert_eq!(store.get_del("once:k").await.unwrap(), None);

    // 4. List operations (unique dedup, range slicing, remove, expiry reset).
    assert_eq!(
        store
            .list_push("list:u1", "tok1", true, Some(Duration::from_secs(60)))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        store
            .list_push("list:u1", "tok2", true, Some(Duration::from_secs(60)))
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        store
            .list_push("list:u1", "tok1", true, Some(Duration::from_secs(60)))
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        store.list_range("list:u1", 0, None).await.unwrap(),
        vec!["tok1", "tok2"]
    );
    assert_eq!(
        store.list_range("list:u1", 1, Some(1)).await.unwrap(),
        vec!["tok2"]
    );
    assert!(store.list_remove("list:u1", "tok1").await.unwrap());
    assert!(!store.list_remove("list:u1", "tok1").await.unwrap());
    assert_eq!(store.list_len("list:u1").await.unwrap(), 1);
    store.expire("list:u1", Duration::ZERO).await.unwrap();
    tokio::time::sleep(Duration::from_millis(15)).await;
    assert_eq!(store.list_len("list:u1").await.unwrap(), 0);
    assert_eq!(
        store
            .list_push("list:u1", "tok3", true, Some(Duration::from_secs(60)))
            .await
            .unwrap(),
        1
    );

    // 5. Glob scan with pagination.
    for k in ["scan:a", "scan:b", "scan:c"] {
        store
            .set(k, "1", Some(Duration::from_secs(60)))
            .await
            .unwrap();
    }
    let page1 = store.scan("scan:*", 0, 2).await.unwrap();
    assert_eq!(page1.keys, vec!["scan:a", "scan:b"]);
    assert_eq!(page1.next_cursor, 2);
    let page2 = store.scan("scan:*", page1.next_cursor, 2).await.unwrap();
    assert_eq!(page2.keys, vec!["scan:c"]);
    assert_eq!(page2.next_cursor, 0);
}

pub async fn run_repository_conformance<R: Repository + Sync>(repo: &R) {
    // Device insert + duplicate rejection.
    let dev1 = "34020000001320001001";
    let dev2 = "34020000001320001002";
    assert!(repo.insert_device(dev1, "一号 NVR").await.unwrap());
    assert!(!repo.insert_device(dev1, "重复 NVR").await.unwrap());
    assert!(repo.insert_device(dev2, "二号 NVR").await.unwrap());
    assert_eq!(
        repo.get_device(dev1).await.unwrap().unwrap().name,
        "一号 NVR"
    );
    assert!(repo.list_devices().await.unwrap().len() >= 2);

    // Two NVRs sharing the exact same 20-digit channel code stay isolated by internal channel_id!
    let shared_code = "34020000001310000001";
    repo.upsert_channel(&ChannelRecord {
        channel_id: "ch-conf-1".into(),
        device_id: dev1.into(),
        code: shared_code.into(),
        name: "东门通道1".into(),
        parent: dev1.into(),
        civil_code: "340200".into(),
        business_group: "bg1".into(),
        source_type: "gb28181".into(),
        status: "ON".into(),
    })
    .await
    .unwrap();
    repo.upsert_channel(&ChannelRecord {
        channel_id: "ch-conf-2".into(),
        device_id: dev2.into(),
        code: shared_code.into(),
        name: "西门通道1".into(),
        parent: dev2.into(),
        civil_code: "340200".into(),
        business_group: "bg1".into(),
        source_type: "gb28181".into(),
        status: "ON".into(),
    })
    .await
    .unwrap();
    let d1_chs = repo.list_channels_by_device(dev1).await.unwrap();
    let d2_chs = repo.list_channels_by_device(dev2).await.unwrap();
    assert_eq!(d1_chs.len(), 1);
    assert_eq!(d2_chs.len(), 1);
    assert_ne!(d1_chs[0].channel_id, d2_chs[0].channel_id);

    // Audit sanitization & descending ordering.
    repo.record_audit("admin", "conformance.test", dev1, "ok\r\nline")
        .await
        .unwrap();
    let audits = repo.recent_audits(5).await.unwrap();
    assert!(!audits.is_empty());
    assert_eq!(audits[0].detail, "okline");

    // Expired session purge works cleanly.
    let _ = repo.purge_expired_sessions().await.unwrap();
}
