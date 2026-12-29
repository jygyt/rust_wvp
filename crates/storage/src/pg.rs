//! PostgreSQL schema bootstrap & full `SaStorage` implementation (`PgStore`)
//! with atomic CAS, JSONB `list_*`, glob `scan`, and expired-session cleanup.
use sa_token_adapter::storage::*;
use sqlx::PgPool;
use std::time::Duration;

pub const SCHEMA_PG_SQL: &str = include_str!("schema_pg.sql");

pub struct PgStore(pub PgPool);

fn err(e: sqlx::Error) -> StorageError {
    StorageError::OperationFailed(e.to_string())
}

fn ms(t: Option<Duration>) -> Option<i64> {
    t.map(|v| v.as_millis() as i64)
}

fn glob_to_like(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 4);
    for ch in pattern.chars() {
        match ch {
            '*' => out.push('%'),
            '?' => out.push('_'),
            '%' | '_' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

pub(crate) const PG_UPGRADE_COLUMNS: &[(&str, &str, &str)] = &[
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
    ("devices", "lease_epoch", "BIGINT NOT NULL DEFAULT 0"),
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
    ("active_dialogs", "lease_epoch", "BIGINT NOT NULL DEFAULT 0"),
    ("active_dialogs", "stream_gen", "BIGINT NOT NULL DEFAULT 0"),
    (
        "cloud_records",
        "storage_kind",
        "TEXT NOT NULL DEFAULT 'local'",
    ),
    ("cloud_records", "object_key", "TEXT NOT NULL DEFAULT ''"),
    (
        "cloud_records",
        "archive_status",
        "TEXT NOT NULL DEFAULT 'local'",
    ),
    ("cloud_records", "local_copy", "INTEGER NOT NULL DEFAULT 0"),
    (
        "cloud_records",
        "storage_id",
        "TEXT NOT NULL DEFAULT 'default'",
    ),
    ("cloud_records", "record_tag", "TEXT NOT NULL DEFAULT ''"),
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
    ("stream_proxies", "retry_at", "BIGINT NOT NULL DEFAULT 0"),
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

pub async fn init_postgres_schema(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(SCHEMA_PG_SQL).execute(pool).await?;
    for &(table, col, def) in PG_UPGRADE_COLUMNS {
        let alter = format!("ALTER TABLE {table} ADD COLUMN IF NOT EXISTS {col} {def}");
        sqlx::query(&alter).execute(pool).await?;
    }
    for stmt in [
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
        "INSERT INTO s3_targets(id,enabled,endpoint,region,bucket,access_key,secret_key,prefix,path_style,allow_plain_http,delete_local_after_upload,remote_retention_days) SELECT 'default',enabled,endpoint,region,bucket,access_key,secret_key,prefix,path_style,allow_plain_http,delete_local_after_upload,remote_retention_days FROM s3_config WHERE id=1 ON CONFLICT(id) DO NOTHING",
        crate::RESTORE_LOCAL_COPIES,
    ] {
        sqlx::query(stmt).execute(pool).await?;
    }
    Ok(())
}

impl PgStore {
    pub async fn purge_expired(&self) -> Result<u64, sqlx::Error> {
        let res = sqlx::query(
            "DELETE FROM sessions WHERE deadline IS NOT NULL AND deadline <= (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT",
        )
        .execute(&self.0)
        .await?;
        Ok(res.rows_affected())
    }
}

#[async_trait::async_trait]
impl SaStorage for PgStore {
    async fn get(&self, k: &str) -> StorageResult<Option<String>> {
        sqlx::query_scalar(
            "SELECT v FROM sessions WHERE k=$1 AND (deadline IS NULL OR deadline > (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT)",
        )
        .bind(k)
        .fetch_optional(&self.0)
        .await
        .map_err(err)
    }

    async fn set(&self, k: &str, v: &str, t: Option<Duration>) -> StorageResult<()> {
        sqlx::query(
            "INSERT INTO sessions(k, v, deadline) VALUES($1, $2, CASE WHEN $3::BIGINT IS NULL THEN NULL ELSE (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT + $3 END) ON CONFLICT(k) DO UPDATE SET v=EXCLUDED.v, deadline=EXCLUDED.deadline",
        )
        .bind(k)
        .bind(v)
        .bind(ms(t))
        .execute(&self.0)
        .await
        .map_err(err)?;
        Ok(())
    }

    async fn delete(&self, k: &str) -> StorageResult<()> {
        sqlx::query("DELETE FROM sessions WHERE k=$1")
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
        sqlx::query(
            "UPDATE sessions SET deadline = (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT + $1 WHERE k=$2 AND (deadline IS NULL OR deadline > (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT)",
        )
        .bind(ms(Some(t)))
        .bind(k)
        .execute(&self.0)
        .await
        .map_err(err)?;
        Ok(())
    }

    async fn ttl(&self, k: &str) -> StorageResult<Option<Duration>> {
        let left: Option<Option<i64>> = sqlx::query_scalar(
            "SELECT (deadline - (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT) FROM sessions WHERE k=$1",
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
        let res = sqlx::query(
            "INSERT INTO sessions(k, v, deadline) VALUES($1, $2, CASE WHEN $3::BIGINT IS NULL THEN NULL ELSE (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT + $3 END) ON CONFLICT(k) DO UPDATE SET v=EXCLUDED.v, deadline=EXCLUDED.deadline WHERE sessions.deadline IS NOT NULL AND sessions.deadline <= (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT",
        )
        .bind(k)
        .bind(v)
        .bind(ms(t))
        .execute(&self.0)
        .await
        .map_err(err)?;
        Ok(res.rows_affected() == 1)
    }

    async fn get_del(&self, k: &str) -> StorageResult<Option<String>> {
        sqlx::query_scalar(
            "DELETE FROM sessions WHERE k=$1 AND (deadline IS NULL OR deadline > (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT) RETURNING v",
        )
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
        let res = sqlx::query(
            "UPDATE sessions SET v=$1, deadline=CASE WHEN $2::BIGINT IS NULL THEN NULL ELSE (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT + $2 END WHERE k=$3 AND v=$4 AND (deadline IS NULL OR deadline > (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT)",
        )
        .bind(v)
        .bind(ms(t))
        .bind(k)
        .bind(old)
        .execute(&self.0)
        .await
        .map_err(err)?;
        Ok(res.rows_affected() == 1)
    }

    async fn compare_and_delete(&self, k: &str, v: &str) -> StorageResult<bool> {
        let res = sqlx::query(
            "DELETE FROM sessions WHERE k=$1 AND v=$2 AND (deadline IS NULL OR deadline > (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT)",
        )
        .bind(k)
        .bind(v)
        .execute(&self.0)
        .await
        .map_err(err)?;
        Ok(res.rows_affected() == 1)
    }

    async fn list_push(
        &self,
        k: &str,
        v: &str,
        unique: bool,
        t: Option<Duration>,
    ) -> StorageResult<usize> {
        let count: i32 = sqlx::query_scalar(
            r#"
INSERT INTO sessions(k, v, deadline)
VALUES(
  $1,
  jsonb_build_array($2::text)::text,
  CASE WHEN $3::BIGINT IS NULL THEN NULL ELSE (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT + $3 END
)
ON CONFLICT(k) DO UPDATE SET
  v = CASE
    WHEN sessions.deadline IS NOT NULL AND sessions.deadline <= (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT
      THEN EXCLUDED.v
    WHEN $4 AND (sessions.v::jsonb @> jsonb_build_array($2::text))
      THEN sessions.v
    ELSE (sessions.v::jsonb || jsonb_build_array($2::text))::text
  END,
  deadline = EXCLUDED.deadline
RETURNING jsonb_array_length(v::jsonb)
"#,
        )
        .bind(k)
        .bind(v)
        .bind(ms(t))
        .bind(unique)
        .fetch_one(&self.0)
        .await
        .map_err(err)?;
        Ok(count.max(0) as usize)
    }

    async fn list_remove(&self, k: &str, v: &str) -> StorageResult<bool> {
        let res = sqlx::query(
            r#"
UPDATE sessions
SET v = COALESCE(
  (SELECT jsonb_agg(elem)::text FROM jsonb_array_elements(sessions.v::jsonb) AS elem WHERE elem <> to_jsonb($2::text)),
  '[]'
)
WHERE k=$1
  AND (deadline IS NULL OR deadline > (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT)
  AND (sessions.v::jsonb @> jsonb_build_array($2::text))
"#,
        )
        .bind(k)
        .bind(v)
        .execute(&self.0)
        .await
        .map_err(err)?;
        Ok(res.rows_affected() > 0)
    }

    async fn list_range(
        &self,
        k: &str,
        start: usize,
        limit: Option<usize>,
    ) -> StorageResult<Vec<String>> {
        if let Some(lim) = limit {
            sqlx::query_scalar(
                "SELECT t.elem FROM sessions s, jsonb_array_elements_text(s.v::jsonb) WITH ORDINALITY AS t(elem, ord) WHERE s.k=$1 AND (s.deadline IS NULL OR s.deadline > (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT) ORDER BY t.ord LIMIT $2 OFFSET $3",
            )
            .bind(k)
            .bind(lim as i64)
            .bind(start as i64)
            .fetch_all(&self.0)
            .await
            .map_err(err)
        } else {
            sqlx::query_scalar(
                "SELECT t.elem FROM sessions s, jsonb_array_elements_text(s.v::jsonb) WITH ORDINALITY AS t(elem, ord) WHERE s.k=$1 AND (s.deadline IS NULL OR s.deadline > (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT) ORDER BY t.ord OFFSET $2",
            )
            .bind(k)
            .bind(start as i64)
            .fetch_all(&self.0)
            .await
            .map_err(err)
        }
    }

    async fn list_len(&self, k: &str) -> StorageResult<usize> {
        Ok(self.list_range(k, 0, None).await?.len())
    }

    async fn scan(&self, pattern: &str, cursor: u64, limit: usize) -> StorageResult<ScanPage> {
        let like = glob_to_like(pattern);
        let mut keys: Vec<String> = sqlx::query_scalar(
            "SELECT k FROM sessions WHERE k LIKE $1 ESCAPE '\\' AND (deadline IS NULL OR deadline > (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT) ORDER BY k LIMIT $2 OFFSET $3",
        )
        .bind(like)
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
