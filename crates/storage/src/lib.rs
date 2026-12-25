//! SQLite persistence layer: schema migrations, Sa-Token `SaStorage` implementation, and audit storage.
use sa_token_adapter::storage::*;
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool};
use std::time::Duration;

pub const SCHEMA_SQL: &str = include_str!("schema.sql");

pub struct Store(pub SqlitePool);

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

pub async fn init_sqlite_schema(db: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(SCHEMA_SQL).execute(db).await?;
    for (table, col, def) in [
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
        ("channels", "civil_code", "TEXT NOT NULL DEFAULT ''"),
        ("channels", "business_group", "TEXT NOT NULL DEFAULT ''"),
        ("channels", "source_type", "TEXT NOT NULL DEFAULT 'gb28181'"),
        ("active_dialogs", "session_kind", "TEXT NOT NULL DEFAULT 'live'"),
        ("active_dialogs", "zlm_node", "TEXT NOT NULL DEFAULT ''"),
    ] {
        ensure_column(db, table, col, def).await?;
    }
    Ok(())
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
        let store = Store(pool.clone());
        store.set("k1", "v1", Some(Duration::from_secs(60))).await.unwrap();
        assert_eq!(store.get("k1").await.unwrap().as_deref(), Some("v1"));
        assert!(store.compare_and_swap("k1", Some("v1"), "v2", None).await.unwrap());
        assert_eq!(store.get("k1").await.unwrap().as_deref(), Some("v2"));
        audit_record(&pool, "admin", "test.act", "t1", "ok\nline").await;
        let rec = audit_recent(&pool, 5).await;
        assert_eq!(rec.len(), 1);
        assert_eq!(rec[0]["detail"], "okline");
    }
}
