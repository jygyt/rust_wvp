use sa_token_adapter::storage::*;
use sqlx::SqlitePool;
use std::time::Duration;
pub struct Store(pub SqlitePool);
fn err(e: sqlx::Error) -> StorageError {
    StorageError::OperationFailed(e.to_string())
}
fn ms(t: Option<Duration>) -> Option<i64> {
    t.map(|v| v.as_millis() as i64)
}
#[async_trait::async_trait]
impl SaStorage for Store {
    async fn get(&self, k: &str) -> StorageResult<Option<String>> {
        sqlx::query_scalar("SELECT v FROM sessions WHERE k=? AND (deadline IS NULL OR deadline>unixepoch('subsec')*1000)").bind(k).fetch_optional(&self.0).await.map_err(err)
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
        sqlx::query("UPDATE sessions SET deadline=unixepoch('subsec')*1000+? WHERE k=? AND (deadline IS NULL OR deadline>unixepoch('subsec')*1000)").bind(ms(Some(t))).bind(k).execute(&self.0).await.map_err(err)?;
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
        Ok(sqlx::query("INSERT INTO sessions VALUES(?,?,unixepoch('subsec')*1000+?) ON CONFLICT(k) DO UPDATE SET v=excluded.v,deadline=excluded.deadline WHERE deadline<=unixepoch('subsec')*1000").bind(k).bind(v).bind(ms(t)).execute(&self.0).await.map_err(err)?.rows_affected()==1)
    }
    async fn get_del(&self, k: &str) -> StorageResult<Option<String>> {
        sqlx::query_scalar("DELETE FROM sessions WHERE k=? AND (deadline IS NULL OR deadline>unixepoch('subsec')*1000) RETURNING v").bind(k).fetch_optional(&self.0).await.map_err(err)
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
        Ok(sqlx::query("UPDATE sessions SET v=?,deadline=unixepoch('subsec')*1000+? WHERE k=? AND v=? AND (deadline IS NULL OR deadline>unixepoch('subsec')*1000)").bind(v).bind(ms(t)).bind(k).bind(old).execute(&self.0).await.map_err(err)?.rows_affected()==1)
    }
    async fn compare_and_delete(&self, k: &str, v: &str) -> StorageResult<bool> {
        Ok(sqlx::query("DELETE FROM sessions WHERE k=? AND v=? AND (deadline IS NULL OR deadline>unixepoch('subsec')*1000)").bind(k).bind(v).execute(&self.0).await.map_err(err)?.rows_affected()==1)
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
        Ok(sqlx::query("UPDATE sessions SET v=(SELECT json_group_array(value) FROM json_each(sessions.v) WHERE value<>?2) WHERE k=?1 AND (deadline IS NULL OR deadline>unixepoch('subsec')*1000) AND EXISTS(SELECT 1 FROM json_each(sessions.v) WHERE value=?2)").bind(k).bind(v).execute(&self.0).await.map_err(err)?.rows_affected()>0)
    }
    async fn list_range(
        &self,
        k: &str,
        start: usize,
        limit: Option<usize>,
    ) -> StorageResult<Vec<String>> {
        sqlx::query_scalar("SELECT j.value FROM sessions s,json_each(s.v) j WHERE s.k=? AND (deadline IS NULL OR deadline>unixepoch('subsec')*1000) ORDER BY j.key LIMIT ? OFFSET ?").bind(k).bind(limit.map_or(-1,|n|n as i64)).bind(start as i64).fetch_all(&self.0).await.map_err(err)
    }
    async fn list_len(&self, k: &str) -> StorageResult<usize> {
        Ok(self.list_range(k, 0, None).await?.len())
    }
    async fn scan(&self, pattern: &str, cursor: u64, limit: usize) -> StorageResult<ScanPage> {
        let mut keys:Vec<String>=sqlx::query_scalar("SELECT k FROM sessions WHERE k GLOB ? AND (deadline IS NULL OR deadline>unixepoch('subsec')*1000) ORDER BY k LIMIT ? OFFSET ?").bind(pattern).bind(limit.saturating_add(1) as i64).bind(cursor as i64).fetch_all(&self.0).await.map_err(err)?;
        let next_cursor = if keys.len() > limit {
            keys.pop();
            cursor + limit as u64
        } else {
            0
        };
        Ok(ScanPage { keys, next_cursor })
    }
}
