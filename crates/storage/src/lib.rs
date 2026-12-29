//! Multi-backend persistence layer (SQLite + PostgreSQL):
//! schema migrations, `SaStorage` implementations, abstract `Repository`, and startup guard.
pub mod cluster;
pub mod conformance;
pub mod db;
pub mod dialects;
pub mod pg;
pub mod redis;
pub mod repo;

pub use db::{DbPool, DbQueryResult, DbRow, DbTx};
pub use pg::{PgStore, SCHEMA_PG_SQL, init_postgres_schema};
pub use repo::{
    AuditEntry, ChannelRecord, DeviceRecord, PgRepo, Repository, RunMode, SessionBackend,
    SqliteRepo, StorageConfig, assert_schema_table_parity, parse_storage_config,
};

use sa_token_adapter::storage::*;
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool};
use std::time::Duration;

pub const SCHEMA_SQL: &str = include_str!("schema.sql");

// Legacy uploads retained the source path even after deleting the file.
// Only recover copies whose completed upload policy retained the local file.
const RESTORE_LOCAL_COPIES: &str = "UPDATE cloud_records SET local_copy=1
    WHERE storage_kind='s3' AND local_copy=0 AND file_path<>'' AND id IN
    (SELECT record_id FROM s3_upload_jobs WHERE status='completed')
    AND storage_id IN (SELECT id FROM s3_targets WHERE delete_local_after_upload=0)";

pub struct Store(pub SqlitePool);

impl Store {
    pub async fn purge_expired(&self) -> Result<u64, sqlx::Error> {
        let res = sqlx::query(
            "DELETE FROM sessions WHERE deadline IS NOT NULL AND deadline <= unixepoch('subsec')*1000",
        )
        .execute(&self.0)
        .await?;
        Ok(res.rows_affected())
    }
}

fn err(e: sqlx::Error) -> StorageError {
    StorageError::OperationFailed(e.to_string())
}

fn ms(t: Option<Duration>) -> Option<i64> {
    t.map(|v| v.as_millis() as i64)
}

pub async fn ensure_column(
    db: &SqlitePool,
    table: &str,
    col: &str,
    definition: &str,
) -> Result<(), sqlx::Error> {
    let pragma = format!("PRAGMA table_info({table})");
    let rows = sqlx::query(&pragma).fetch_all(db).await?;
    let exists = rows.iter().any(|r| r.get::<String, _>("name") == col);
    if !exists {
        let alter = format!("ALTER TABLE {table} ADD COLUMN {col} {definition}");
        sqlx::query(&alter).execute(db).await?;
    }
    Ok(())
}

pub(crate) const SQLITE_UPGRADE_COLUMNS: &[(&str, &str, &str)] = &[
    ("devices", "manufacturer", "TEXT NOT NULL DEFAULT ''"),
    ("devices", "model", "TEXT NOT NULL DEFAULT ''"),
    ("devices", "firmware", "TEXT NOT NULL DEFAULT ''"),
    ("devices", "max_channels", "INTEGER NOT NULL DEFAULT 0"),
    ("devices", "device_status", "TEXT NOT NULL DEFAULT ''"),
    ("devices", "device_reason", "TEXT NOT NULL DEFAULT ''"),
    ("devices", "rtp_mode", "TEXT NOT NULL DEFAULT ''"),
    ("devices", "strict_ssrc", "INTEGER"),
    ("devices", "info_updated", "TEXT"),
    ("devices", "status_updated", "TEXT"),
    ("devices", "source_type", "TEXT NOT NULL DEFAULT 'gb28181'"),
    ("devices", "network_zone", "TEXT NOT NULL DEFAULT 'lan'"),
    ("devices", "lease_epoch", "INTEGER NOT NULL DEFAULT 0"),
    ("devices", "gb_version", "TEXT NOT NULL DEFAULT '2016'"),
    ("devices", "gb35114_enabled", "INTEGER NOT NULL DEFAULT 0"),
    ("devices", "sgcc_b_enabled", "INTEGER NOT NULL DEFAULT 0"),
    ("channels", "civil_code", "TEXT NOT NULL DEFAULT ''"),
    ("channels", "business_group", "TEXT NOT NULL DEFAULT ''"),
    ("channels", "source_type", "TEXT NOT NULL DEFAULT 'gb28181'"),
    ("channels", "ptz_type", "INTEGER NOT NULL DEFAULT 0"),
    ("channels", "resolution", "TEXT NOT NULL DEFAULT ''"),
    ("channels", "ext_2022_json", "TEXT NOT NULL DEFAULT '{}'"),
    (
        "active_dialogs",
        "session_kind",
        "TEXT NOT NULL DEFAULT 'live'",
    ),
    ("active_dialogs", "zlm_node", "TEXT NOT NULL DEFAULT ''"),
    (
        "active_dialogs",
        "lease_epoch",
        "INTEGER NOT NULL DEFAULT 0",
    ),
    ("active_dialogs", "stream_gen", "INTEGER NOT NULL DEFAULT 0"),
    (
        "cloud_records",
        "storage_id",
        "TEXT NOT NULL DEFAULT 'default'",
    ),
    (
        "cloud_records",
        "storage_kind",
        "TEXT NOT NULL DEFAULT 'local'",
    ),
    ("cloud_records", "local_copy", "INTEGER NOT NULL DEFAULT 0"),
    ("cloud_records", "record_tag", "TEXT NOT NULL DEFAULT ''"),
    ("cloud_records", "object_key", "TEXT NOT NULL DEFAULT ''"),
    (
        "cloud_records",
        "archive_status",
        "TEXT NOT NULL DEFAULT 'local'",
    ),
    ("s3_targets", "direct_play", "INTEGER NOT NULL DEFAULT 0"),
    ("s3_targets", "public_endpoint", "TEXT NOT NULL DEFAULT ''"),
    (
        "s3_targets",
        "auto_upload_local",
        "INTEGER NOT NULL DEFAULT 1",
    ),
    ("s3_upload_jobs", "lease", "TEXT NOT NULL DEFAULT ''"),
    ("media_nodes", "maintenance", "INTEGER NOT NULL DEFAULT 0"),
    (
        "media_nodes",
        "consecutive_failures",
        "INTEGER NOT NULL DEFAULT 0",
    ),
    (
        "media_nodes",
        "fail_threshold",
        "INTEGER NOT NULL DEFAULT 3",
    ),
    (
        "stream_proxies",
        "network_zone",
        "TEXT NOT NULL DEFAULT 'lan'",
    ),
    ("stream_proxies", "retry_at", "INTEGER NOT NULL DEFAULT 0"),
    ("stream_proxies", "zlm_node", "TEXT NOT NULL DEFAULT ''"),
    (
        "push_streams",
        "network_zone",
        "TEXT NOT NULL DEFAULT 'lan'",
    ),
    ("push_streams", "zlm_node", "TEXT NOT NULL DEFAULT ''"),
    (
        "onvif_devices",
        "network_zone",
        "TEXT NOT NULL DEFAULT 'lan'",
    ),
];

pub async fn init_sqlite_schema(db: &SqlitePool) -> Result<(), sqlx::Error> {
    let _ = sqlx::query("PRAGMA foreign_keys = ON").execute(db).await;
    let _ = sqlx::query("PRAGMA busy_timeout = 5000").execute(db).await;
    let _ = sqlx::query("PRAGMA synchronous = NORMAL").execute(db).await;
    let _ = sqlx::query("PRAGMA journal_mode = WAL").execute(db).await;
    sqlx::raw_sql(SCHEMA_SQL).execute(db).await?;
    for &(table, col, def) in SQLITE_UPGRADE_COLUMNS {
        ensure_column(db, table, col, def).await?;
    }
    for idx in [
        "CREATE INDEX IF NOT EXISTS idx_cloud_records_local_copy ON cloud_records(local_copy,start_time) WHERE local_copy=1",
        "CREATE INDEX IF NOT EXISTS idx_cloud_records_storage_expiry ON cloud_records(storage_id, storage_kind, start_time)",
        "CREATE INDEX IF NOT EXISTS idx_cloud_records_local_cleanup ON cloud_records(storage_kind, archive_status, start_time)",
        "CREATE INDEX IF NOT EXISTS idx_cloud_records_start_id ON cloud_records(start_time DESC, id DESC)",
        "CREATE INDEX IF NOT EXISTS idx_s3_upload_jobs_status_retry ON s3_upload_jobs(status, next_retry_at)",
        "CREATE INDEX IF NOT EXISTS idx_onvif_devices_status_zone ON onvif_devices(status, network_zone, created DESC)",
        "CREATE INDEX IF NOT EXISTS idx_onvif_profiles_device ON onvif_profiles(onvif_device_id)",
        "CREATE INDEX IF NOT EXISTS idx_jt808_terminals_status ON jt808_terminals(status, created DESC)",
        "CREATE INDEX IF NOT EXISTS idx_vendor_devices_status ON vendor_devices(status, gateway_id)",
        "CREATE INDEX IF NOT EXISTS idx_vendor_channels_device ON vendor_channels(vendor_device_id)",
        "CREATE INDEX IF NOT EXISTS idx_stream_proxies_node_zone ON stream_proxies(zlm_node, network_zone, status)",
        "CREATE INDEX IF NOT EXISTS idx_push_streams_node_zone ON push_streams(zlm_node, network_zone, online)",
        "CREATE INDEX IF NOT EXISTS idx_media_nodes_status_zone ON media_nodes(enabled, maintenance, status, network_zone)",
        "CREATE INDEX IF NOT EXISTS idx_record_plans_enabled_rec ON record_plans(enabled, recording)",
    ] {
        sqlx::query(idx).execute(db).await?;
    }
    sqlx::query(
        "INSERT INTO s3_targets(id,enabled,endpoint,region,bucket,access_key,secret_key,prefix,path_style,allow_plain_http,delete_local_after_upload,remote_retention_days) \
         SELECT 'default',enabled,endpoint,region,bucket,access_key,secret_key,prefix,path_style,allow_plain_http,delete_local_after_upload,remote_retention_days \
         FROM s3_config WHERE id=1 ON CONFLICT(id) DO NOTHING",
    )
    .execute(db)
    .await?;
    sqlx::query(RESTORE_LOCAL_COPIES).execute(db).await?;
    Ok(())
}

pub async fn audit_record_db(db: &DbPool, actor: &str, action: &str, target: &str, detail: &str) {
    let clean_detail: String = detail
        .chars()
        .filter(|c| !c.is_control())
        .take(240)
        .collect();
    let _ = db::query("INSERT INTO audit_logs(actor,action,target,detail) VALUES(?,?,?,?)")
        .bind(actor)
        .bind(action)
        .bind(target)
        .bind(clean_detail)
        .execute(db)
        .await;
}

pub async fn audit_recent_db(db: &DbPool, limit: i64) -> Vec<Value> {
    let Ok(rows) = db::query(
        "SELECT id,actor,action,target,detail,created FROM audit_logs ORDER BY id DESC LIMIT ?",
    )
    .bind(limit.clamp(1, 50))
    .fetch_all(db)
    .await
    else {
        return Vec::new();
    };
    rows.into_iter()
        .map(|r| {
            json!({
                "id": r.get::<i64, _>("id"),
                "actor": r.get::<String, _>("actor"),
                "action": r.get::<String, _>("action"),
                "target": r.get::<String, _>("target"),
                "detail": r.get::<String, _>("detail"),
                "created": r.get::<String, _>("created"),
            })
        })
        .collect()
}

pub async fn audit_record(db: &SqlitePool, actor: &str, action: &str, target: &str, detail: &str) {
    let clean_detail: String = detail
        .chars()
        .filter(|c| !c.is_control())
        .take(240)
        .collect();
    let _ = sqlx::query("INSERT INTO audit_logs(actor,action,target,detail) VALUES(?,?,?,?)")
        .bind(actor)
        .bind(action)
        .bind(target)
        .bind(clean_detail)
        .execute(db)
        .await;
}

pub async fn audit_recent(db: &SqlitePool, limit: i64) -> Vec<Value> {
    let Ok(rows) = sqlx::query(
        "SELECT id,actor,action,target,detail,created FROM audit_logs ORDER BY id DESC LIMIT ?",
    )
    .bind(limit.clamp(1, 50))
    .fetch_all(db)
    .await
    else {
        return Vec::new();
    };
    rows.into_iter()
        .map(|r| {
            json!({
                "id": r.get::<i64, _>("id"),
                "actor": r.get::<String, _>("actor"),
                "action": r.get::<String, _>("action"),
                "target": r.get::<String, _>("target"),
                "detail": r.get::<String, _>("detail"),
                "created": r.get::<String, _>("created"),
            })
        })
        .collect()
}

#[async_trait::async_trait]
impl SaStorage for Store {
    async fn get(&self, k: &str) -> StorageResult<Option<String>> {
        sqlx::query_scalar(
            "SELECT v FROM sessions WHERE k=? AND (deadline IS NULL OR deadline>unixepoch('subsec')*1000)",
        )
        .bind(k)
        .fetch_optional(&self.0)
        .await
        .map_err(err)
    }
    async fn set(&self, k: &str, v: &str, t: Option<Duration>) -> StorageResult<()> {
        sqlx::query("INSERT OR REPLACE INTO sessions VALUES(?,?,unixepoch('subsec')*1000+?)")
            .bind(k)
            .bind(v)
            .bind(ms(t))
            .execute(&self.0)
            .await
            .map_err(err)?;
        Ok(())
    }
    async fn delete(&self, k: &str) -> StorageResult<()> {
        sqlx::query("DELETE FROM sessions WHERE k=?")
            .bind(k)
            .execute(&self.0)
            .await
            .map_err(err)?;
        Ok(())
    }
    async fn exists(&self, k: &str) -> StorageResult<bool> {
        Ok(self.get(k).await?.is_some())
    }
    async fn expire(&self, k: &str, t: Duration) -> StorageResult<()> {
        sqlx::query("UPDATE sessions SET deadline=unixepoch('subsec')*1000+? WHERE k=? AND (deadline IS NULL OR deadline>unixepoch('subsec')*1000)")
            .bind(ms(Some(t)))
            .bind(k)
            .execute(&self.0)
            .await
            .map_err(err)?;
        Ok(())
    }
    async fn ttl(&self, k: &str) -> StorageResult<Option<Duration>> {
        let left: Option<Option<i64>> = sqlx::query_scalar(
            "SELECT CAST(deadline-unixepoch('subsec')*1000 AS INTEGER) FROM sessions WHERE k=?",
        )
        .bind(k)
        .fetch_optional(&self.0)
        .await
        .map_err(err)?;
        Ok(left
            .flatten()
            .map(|n| Duration::from_millis(n.max(0) as u64)))
    }
    async fn clear(&self) -> StorageResult<()> {
        sqlx::query("DELETE FROM sessions")
            .execute(&self.0)
            .await
            .map_err(err)?;
        Ok(())
    }
    async fn set_if_absent(&self, k: &str, v: &str, t: Option<Duration>) -> StorageResult<bool> {
        Ok(sqlx::query("INSERT INTO sessions VALUES(?,?,unixepoch('subsec')*1000+?) ON CONFLICT(k) DO UPDATE SET v=excluded.v,deadline=excluded.deadline WHERE deadline<=unixepoch('subsec')*1000")
            .bind(k)
            .bind(v)
            .bind(ms(t))
            .execute(&self.0)
            .await
            .map_err(err)?
            .rows_affected()
            == 1)
    }
    async fn get_del(&self, k: &str) -> StorageResult<Option<String>> {
        sqlx::query_scalar("DELETE FROM sessions WHERE k=? AND (deadline IS NULL OR deadline>unixepoch('subsec')*1000) RETURNING v")
            .bind(k)
            .fetch_optional(&self.0)
            .await
            .map_err(err)
    }
    async fn compare_and_swap(
        &self,
        k: &str,
        old: Option<&str>,
        v: &str,
        t: Option<Duration>,
    ) -> StorageResult<bool> {
        let Some(old) = old else {
            return self.set_if_absent(k, v, t).await;
        };
        Ok(sqlx::query("UPDATE sessions SET v=?,deadline=unixepoch('subsec')*1000+? WHERE k=? AND v=? AND (deadline IS NULL OR deadline>unixepoch('subsec')*1000)")
            .bind(v)
            .bind(ms(t))
            .bind(k)
            .bind(old)
            .execute(&self.0)
            .await
            .map_err(err)?
            .rows_affected()
            == 1)
    }
    async fn compare_and_delete(&self, k: &str, v: &str) -> StorageResult<bool> {
        Ok(sqlx::query("DELETE FROM sessions WHERE k=? AND v=? AND (deadline IS NULL OR deadline>unixepoch('subsec')*1000)")
            .bind(k)
            .bind(v)
            .execute(&self.0)
            .await
            .map_err(err)?
            .rows_affected()
            == 1)
    }
    async fn list_push(
        &self,
        k: &str,
        v: &str,
        unique: bool,
        t: Option<Duration>,
    ) -> StorageResult<usize> {
        let count: i64 = sqlx::query_scalar(
            r#"
INSERT INTO sessions VALUES(?1,json_array(?2),unixepoch('subsec')*1000+?3)
ON CONFLICT(k) DO UPDATE SET v=CASE
WHEN deadline<=unixepoch('subsec')*1000 THEN excluded.v
WHEN ?4 AND EXISTS(SELECT 1 FROM json_each(sessions.v) WHERE value=?2) THEN sessions.v
ELSE json_insert(sessions.v,'$[#]',?2) END,
deadline=excluded.deadline RETURNING json_array_length(v)"#,
        )
        .bind(k)
        .bind(v)
        .bind(ms(t))
        .bind(unique)
        .fetch_one(&self.0)
        .await
        .map_err(err)?;
        Ok(count as usize)
    }
    async fn list_remove(&self, k: &str, v: &str) -> StorageResult<bool> {
        Ok(sqlx::query("UPDATE sessions SET v=(SELECT json_group_array(value) FROM json_each(sessions.v) WHERE value<>?2) WHERE k=?1 AND (deadline IS NULL OR deadline>unixepoch('subsec')*1000) AND EXISTS(SELECT 1 FROM json_each(sessions.v) WHERE value=?2)")
            .bind(k)
            .bind(v)
            .execute(&self.0)
            .await
            .map_err(err)?
            .rows_affected()
            > 0)
    }
    async fn list_range(
        &self,
        k: &str,
        start: usize,
        limit: Option<usize>,
    ) -> StorageResult<Vec<String>> {
        sqlx::query_scalar("SELECT j.value FROM sessions s,json_each(s.v) j WHERE s.k=? AND (deadline IS NULL OR deadline>unixepoch('subsec')*1000) ORDER BY j.key LIMIT ? OFFSET ?")
            .bind(k)
            .bind(limit.map_or(-1, |n| n as i64))
            .bind(start as i64)
            .fetch_all(&self.0)
            .await
            .map_err(err)
    }
    async fn list_len(&self, k: &str) -> StorageResult<usize> {
        Ok(self.list_range(k, 0, None).await?.len())
    }
    async fn scan(&self, pattern: &str, cursor: u64, limit: usize) -> StorageResult<ScanPage> {
        let mut keys: Vec<String> = sqlx::query_scalar("SELECT k FROM sessions WHERE k GLOB ? AND (deadline IS NULL OR deadline>unixepoch('subsec')*1000) ORDER BY k LIMIT ? OFFSET ?")
            .bind(pattern)
            .bind(limit.saturating_add(1) as i64)
            .bind(cursor as i64)
            .fetch_all(&self.0)
            .await
            .map_err(err)?;
        let next_cursor = if keys.len() > limit {
            keys.pop();
            cursor + limit as u64
        } else {
            0
        };
        Ok(ScanPage { keys, next_cursor })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn storage_bootstrap_session_and_audit() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        init_sqlite_schema(&pool).await.unwrap();
        let fk: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(&pool)
            .await
            .unwrap();
        let timeout: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(fk, 1);
        assert_eq!(timeout, 5000);
        let store = Store(pool.clone());
        store
            .set("k1", "v1", Some(Duration::from_secs(60)))
            .await
            .unwrap();
        assert_eq!(store.get("k1").await.unwrap().as_deref(), Some("v1"));
        assert!(
            store
                .compare_and_swap("k1", Some("v1"), "v2", None)
                .await
                .unwrap()
        );
        assert_eq!(store.get("k1").await.unwrap().as_deref(), Some("v2"));
        audit_record(&pool, "admin", "test.act", "t1", "ok\nline").await;
        let rec = audit_recent(&pool, 5).await;
        assert_eq!(rec.len(), 1);
        assert_eq!(rec[0]["detail"], "okline");
    }

    #[tokio::test]
    async fn t13_production_guard_rejects_in_memory_storage() {
        // Production + memory session storage MUST be rejected.
        assert!(
            parse_storage_config(
                Some("production"),
                Some("postgres://user:pw@127.0.0.1:5432/wvp"),
                Some("memory"),
            )
            .is_err()
        );
        // Production + sqlite::memory: MUST be rejected.
        assert!(
            parse_storage_config(
                Some("production"),
                Some("sqlite::memory:"),
                Some("database")
            )
            .is_err()
        );
        // Production + persistent Postgres + database session storage MUST succeed.
        let cfg = parse_storage_config(
            Some("production"),
            Some("postgres://user:pw@127.0.0.1:5432/wvp"),
            Some("database"),
        )
        .unwrap();
        assert_eq!(cfg.mode, RunMode::Production);
        assert_eq!(cfg.session_backend, SessionBackend::Database);
        // Short backend aliases used in deploy/.env.example and docker-compose.yml MUST succeed.
        let cfg_redis = parse_storage_config(
            Some("production"),
            Some("sqlite://data/wvp.db?mode=rwc"),
            Some("redis"),
        )
        .unwrap();
        assert!(matches!(
            cfg_redis.session_backend,
            SessionBackend::Redis(_)
        ));
        let cfg_sqlite = parse_storage_config(
            Some("production"),
            Some("sqlite://data/wvp.db?mode=rwc"),
            Some("sqlite"),
        )
        .unwrap();
        assert_eq!(cfg_sqlite.session_backend, SessionBackend::Database);
    }

    #[tokio::test]
    async fn t13_sqlite_and_pg_schema_parity_and_dual_conformance() {
        // Verify PG schema defines every single table that SQLite schema defines.
        assert_schema_table_parity(SCHEMA_SQL, SCHEMA_PG_SQL);

        // Run full session + repository conformance suite on SQLite.
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        init_sqlite_schema(&pool).await.unwrap();
        let fk: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(&pool)
            .await
            .unwrap();
        let timeout: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(fk, 1);
        assert_eq!(timeout, 5000);
        let store = Store(pool.clone());
        let repo = SqliteRepo(pool.clone());
        conformance::run_session_conformance(&store).await;
        conformance::run_repository_conformance(&repo).await;

        conformance::with_test_postgres(|pg_pool| async move {
            init_postgres_schema(&pg_pool).await.unwrap();
            // Recreate the older recording layout in the private test schema.
            sqlx::raw_sql(
                "ALTER TABLE cloud_records DROP COLUMN storage_id, DROP COLUMN storage_kind,
                  DROP COLUMN archive_status, DROP COLUMN record_tag, DROP COLUMN object_key,
                  DROP COLUMN local_copy;"
            ).execute(&pg_pool).await.unwrap();
            init_postgres_schema(&pg_pool).await.unwrap();
            sqlx::query("SELECT storage_id,storage_kind,archive_status,record_tag,object_key,local_copy FROM cloud_records LIMIT 0")
                .execute(&pg_pool).await.unwrap();
            let pg_store = PgStore(pg_pool.clone());
            let pg_repo = PgRepo(pg_pool);
            conformance::run_session_conformance(&pg_store).await;
            conformance::run_repository_conformance(&pg_repo).await;
        })
        .await;
    }

    #[tokio::test]
    async fn legacy_db_upgrades_cloud_records_and_s3_targets_cleanly() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        // Simulate a pre-upgrade production DB missing storage_id, record_tag, archive_status, and s3_targets.
        sqlx::raw_sql(
            "CREATE TABLE devices(id TEXT PRIMARY KEY, name TEXT NOT NULL DEFAULT '');
             CREATE TABLE channels(channel_id TEXT PRIMARY KEY, device_id TEXT NOT NULL, code TEXT NOT NULL, name TEXT NOT NULL DEFAULT '', parent TEXT NOT NULL DEFAULT '', status TEXT NOT NULL DEFAULT 'ON', revision INTEGER NOT NULL DEFAULT 1);
             CREATE TABLE cloud_records(id TEXT PRIMARY KEY, channel_id TEXT NOT NULL, stream_id TEXT NOT NULL, file_name TEXT NOT NULL, file_path TEXT NOT NULL, file_size INTEGER NOT NULL DEFAULT 0, start_time INTEGER NOT NULL, duration INTEGER NOT NULL DEFAULT 0, storage_kind TEXT NOT NULL DEFAULT 'local', created TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, UNIQUE(stream_id, file_name));
             CREATE TABLE s3_config(id INTEGER PRIMARY KEY CHECK(id=1), enabled INTEGER NOT NULL DEFAULT 0, endpoint TEXT NOT NULL DEFAULT '', region TEXT NOT NULL DEFAULT 'us-east-1', bucket TEXT NOT NULL DEFAULT '', access_key TEXT NOT NULL DEFAULT '', secret_key TEXT NOT NULL DEFAULT '', prefix TEXT NOT NULL DEFAULT 'wvp/', path_style INTEGER NOT NULL DEFAULT 1, allow_plain_http INTEGER NOT NULL DEFAULT 0, delete_local_after_upload INTEGER NOT NULL DEFAULT 0, remote_retention_days INTEGER NOT NULL DEFAULT 30, updated TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
             INSERT INTO s3_config(id, enabled, endpoint, bucket, access_key, secret_key, allow_plain_http) VALUES(1, 1, 'http://127.0.0.1:9000', 'legacy', 'ak', 'sk', 1);",
        )
        .execute(&pool)
        .await
        .unwrap();

        init_sqlite_schema(&pool).await.unwrap();

        let migrated_bucket: String =
            sqlx::query_scalar("SELECT bucket FROM s3_targets WHERE id='default'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(migrated_bucket, "legacy");
        let idxs: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type='index' AND name LIKE 'idx_cloud_records%' ORDER BY name",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert!(idxs.contains(&"idx_cloud_records_storage_expiry".to_owned()));
        assert!(idxs.contains(&"idx_cloud_records_local_cleanup".to_owned()));
        assert!(idxs.contains(&"idx_cloud_records_start_id".to_owned()));
        assert!(idxs.contains(&"idx_cloud_records_local_copy".to_owned()));
        sqlx::raw_sql("INSERT INTO devices(id) VALUES('d');
            INSERT INTO channels(channel_id,device_id,code) VALUES('c','d','c');
            INSERT INTO cloud_records(id,channel_id,stream_id,file_name,file_path,start_time,storage_kind,archive_status)
              VALUES('kept','c','s','a.mp4','/record/a.mp4',1,'s3','archived'),
                    ('direct','c','s','b.mp4','s3://legacy/b.mp4',2,'s3','archived');
            INSERT INTO s3_upload_jobs(record_id,object_key,status) VALUES('kept','a.mp4','completed');")
            .execute(&pool).await.unwrap();
        init_sqlite_schema(&pool).await.unwrap();
        let copies: Vec<String> =
            sqlx::query_scalar("SELECT id FROM cloud_records WHERE local_copy=1")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(copies, vec!["kept"]);
    }

    #[test]
    fn sqlite_and_postgres_upgrade_columns_have_exact_parity() {
        use std::collections::BTreeSet;
        let sqlite_cols: BTreeSet<(&str, &str)> = SQLITE_UPGRADE_COLUMNS
            .iter()
            .map(|&(t, c, _)| (t, c))
            .collect();
        let pg_cols: BTreeSet<(&str, &str)> = pg::PG_UPGRADE_COLUMNS
            .iter()
            .map(|&(t, c, _)| (t, c))
            .collect();
        assert_eq!(
            sqlite_cols, pg_cols,
            "SQLite and PostgreSQL upgrade column lists must stay in 1:1 parity"
        );
    }
}
