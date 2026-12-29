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

pub async fn init_postgres_schema(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(SCHEMA_PG_SQL).execute(pool).await?;
    for stmt in [
        "ALTER TABLE cloud_records ADD COLUMN IF NOT EXISTS storage_id TEXT NOT NULL DEFAULT 'default'",
        "ALTER TABLE cloud_records ADD COLUMN IF NOT EXISTS record_tag TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE s3_targets ADD COLUMN IF NOT EXISTS public_endpoint TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE s3_targets ADD COLUMN IF NOT EXISTS auto_upload_local INTEGER NOT NULL DEFAULT 1",
        "ALTER TABLE s3_upload_jobs ADD COLUMN IF NOT EXISTS lease TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE media_nodes ADD COLUMN IF NOT EXISTS maintenance INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE media_nodes ADD COLUMN IF NOT EXISTS consecutive_failures INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE media_nodes ADD COLUMN IF NOT EXISTS fail_threshold INTEGER NOT NULL DEFAULT 3",
        "ALTER TABLE stream_proxies ADD COLUMN IF NOT EXISTS network_zone TEXT NOT NULL DEFAULT 'lan'",
        "ALTER TABLE stream_proxies ADD COLUMN IF NOT EXISTS retry_at BIGINT NOT NULL DEFAULT 0",
        "ALTER TABLE stream_proxies ADD COLUMN IF NOT EXISTS zlm_node TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE push_streams ADD COLUMN IF NOT EXISTS network_zone TEXT NOT NULL DEFAULT 'lan'",
        "ALTER TABLE push_streams ADD COLUMN IF NOT EXISTS zlm_node TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE onvif_devices ADD COLUMN IF NOT EXISTS network_zone TEXT NOT NULL DEFAULT 'lan'",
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
