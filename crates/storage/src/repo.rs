//! Abstract business repository trait (`Repository`), SQLite/PostgreSQL implementations,
//! production storage startup guard, and schema parity checker.
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row, SqlitePool};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunMode {
    Development,
    Production,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionBackend {
    Database,
    Memory,
    Redis(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageConfig {
    pub mode: RunMode,
    pub database_url: String,
    pub session_backend: SessionBackend,
}

/// Validates startup database and session storage configuration.
/// In production mode, rejects pure in-memory session storage and in-memory SQLite databases.
pub fn parse_storage_config(
    mode_env: Option<&str>,
    db_url_env: Option<&str>,
    session_env: Option<&str>,
) -> Result<StorageConfig, String> {
    let mode = match mode_env
        .map(str::trim)
        .unwrap_or("development")
        .to_ascii_lowercase()
        .as_str()
    {
        "production" | "prod" => RunMode::Production,
        "" | "development" | "dev" | "test" => RunMode::Development,
        other => return Err(format!("Unsupported WVP_ENV value: {other}")),
    };

    let database_url = db_url_env
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("sqlite://data/wvp.db?mode=rwc")
        .to_owned();

    let valid_scheme = database_url.starts_with("sqlite:")
        || database_url.starts_with("postgres://")
        || database_url.starts_with("postgresql://")
        || database_url.starts_with("mysql://")
        || database_url.starts_with("mariadb://")
        || database_url.starts_with("kingbase://")
        || database_url.starts_with("kingbase8://")
        || database_url.starts_with("dm://")
        || database_url.starts_with("dm8://");
    if !valid_scheme {
        return Err("Unsupported database URL scheme".into());
    }

    let raw_session = session_env.map(str::trim).unwrap_or("database");
    if (raw_session.eq_ignore_ascii_case("postgres")
        || raw_session.eq_ignore_ascii_case("postgresql"))
        && !database_url.starts_with("postgres://")
        && !database_url.starts_with("postgresql://")
    {
        return Err("PostgreSQL sessions require a PostgreSQL database".into());
    }
    let session_backend = if raw_session.is_empty()
        || raw_session.eq_ignore_ascii_case("database")
        || raw_session.eq_ignore_ascii_case("db")
        || raw_session.eq_ignore_ascii_case("sqlite")
        || raw_session.eq_ignore_ascii_case("postgres")
        || raw_session.eq_ignore_ascii_case("postgresql")
    {
        SessionBackend::Database
    } else if raw_session.eq_ignore_ascii_case("memory") || raw_session.eq_ignore_ascii_case("mem")
    {
        SessionBackend::Memory
    } else if raw_session.eq_ignore_ascii_case("redis") {
        let redis_url = match std::env::var("WVP_REDIS_URL") {
            Ok(url) => url.trim().to_owned(),
            Err(std::env::VarError::NotPresent) => "redis://127.0.0.1:6379/0".to_owned(),
            Err(_) => return Err("Invalid WVP_REDIS_URL".into()),
        };
        crate::redis::RedisConfig::parse_url(&redis_url)?;
        SessionBackend::Redis(redis_url)
    } else if raw_session.starts_with("redis://") || raw_session.starts_with("rediss://") {
        SessionBackend::Redis(raw_session.to_owned())
    } else {
        return Err("Unsupported WVP_SESSION_BACKEND".into());
    };

    if mode == RunMode::Production {
        if session_backend == SessionBackend::Memory {
            return Err(
                "Production mode forbids in-memory session storage; configure persistent database or Redis".into(),
            );
        }
        let lower_db = database_url.to_ascii_lowercase();
        if lower_db == "sqlite::memory:" || lower_db.contains("mode=memory") {
            return Err("Production mode forbids in-memory SQLite database".into());
        }
    }

    Ok(StorageConfig {
        mode,
        database_url,
        session_backend,
    })
}

pub fn extract_table_names(sql: &str) -> BTreeSet<String> {
    let mut tables = BTreeSet::new();
    for line in sql.lines() {
        let trimmed = line.trim();
        let upper = trimmed.to_ascii_uppercase();
        if let Some(rest_idx) = upper.find("CREATE TABLE IF NOT EXISTS ") {
            let after = &trimmed[rest_idx + "CREATE TABLE IF NOT EXISTS ".len()..];
            let name: String = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                tables.insert(name.to_ascii_lowercase());
            }
        }
    }
    tables
}

pub fn assert_schema_table_parity(sqlite_sql: &str, pg_sql: &str) {
    let sq = extract_table_names(sqlite_sql);
    let pg = extract_table_names(pg_sql);
    let missing_in_pg: Vec<_> = sq.difference(&pg).cloned().collect();
    let missing_in_sq: Vec<_> = pg.difference(&sq).cloned().collect();
    assert!(
        missing_in_pg.is_empty() && missing_in_sq.is_empty(),
        "Schema table mismatch! missing_in_pg={missing_in_pg:?} missing_in_sqlite={missing_in_sq:?}"
    );
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub id: String,
    pub name: String,
    pub source_type: String,
    pub network_zone: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelRecord {
    pub channel_id: String,
    pub device_id: String,
    pub code: String,
    pub name: String,
    pub parent: String,
    pub civil_code: String,
    pub business_group: String,
    pub source_type: String,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: i64,
    pub actor: String,
    pub action: String,
    pub target: String,
    pub detail: String,
}

#[async_trait]
pub trait Repository: Send + Sync {
    async fn insert_device(&self, id: &str, name: &str) -> Result<bool, String>;
    async fn get_device(&self, id: &str) -> Result<Option<DeviceRecord>, String>;
    async fn list_devices(&self) -> Result<Vec<DeviceRecord>, String>;
    async fn upsert_channel(&self, ch: &ChannelRecord) -> Result<(), String>;
    async fn list_channels_by_device(&self, device_id: &str) -> Result<Vec<ChannelRecord>, String>;
    async fn record_audit(
        &self,
        actor: &str,
        action: &str,
        target: &str,
        detail: &str,
    ) -> Result<(), String>;
    async fn recent_audits(&self, limit: i64) -> Result<Vec<AuditEntry>, String>;
    async fn purge_expired_sessions(&self) -> Result<u64, String>;
}

pub struct SqliteRepo(pub SqlitePool);
pub struct PgRepo(pub PgPool);

#[async_trait]
impl Repository for SqliteRepo {
    async fn insert_device(&self, id: &str, name: &str) -> Result<bool, String> {
        let res = sqlx::query("INSERT INTO devices(id,name) VALUES(?,?) ON CONFLICT DO NOTHING")
            .bind(id)
            .bind(name)
            .execute(&self.0)
            .await
            .map_err(|e| e.to_string())?;
        Ok(res.rows_affected() == 1)
    }

    async fn get_device(&self, id: &str) -> Result<Option<DeviceRecord>, String> {
        let row = sqlx::query("SELECT id,name,source_type,network_zone FROM devices WHERE id=?")
            .bind(id)
            .fetch_optional(&self.0)
            .await
            .map_err(|e| e.to_string())?;
        Ok(row.map(|r| DeviceRecord {
            id: r.get("id"),
            name: r.get("name"),
            source_type: r.get("source_type"),
            network_zone: r.get("network_zone"),
        }))
    }

    async fn list_devices(&self) -> Result<Vec<DeviceRecord>, String> {
        let rows = sqlx::query(
            "SELECT id,name,source_type,network_zone FROM devices WHERE source_type='gb28181' ORDER BY id",
        )
        .fetch_all(&self.0)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|r| DeviceRecord {
                id: r.get("id"),
                name: r.get("name"),
                source_type: r.get("source_type"),
                network_zone: r.get("network_zone"),
            })
            .collect())
    }

    async fn upsert_channel(&self, ch: &ChannelRecord) -> Result<(), String> {
        sqlx::query(
            "INSERT INTO channels(channel_id,device_id,code,name,parent,civil_code,business_group,source_type,status,revision) VALUES(?,?,?,?,?,?,?,?,?,1) ON CONFLICT(device_id,code) DO UPDATE SET name=excluded.name,parent=excluded.parent,civil_code=excluded.civil_code,business_group=excluded.business_group,status=excluded.status,updated=CURRENT_TIMESTAMP",
        )
        .bind(&ch.channel_id)
        .bind(&ch.device_id)
        .bind(&ch.code)
        .bind(&ch.name)
        .bind(&ch.parent)
        .bind(&ch.civil_code)
        .bind(&ch.business_group)
        .bind(&ch.source_type)
        .bind(&ch.status)
        .execute(&self.0)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    async fn list_channels_by_device(&self, device_id: &str) -> Result<Vec<ChannelRecord>, String> {
        let rows = sqlx::query(
            "SELECT channel_id,device_id,code,name,parent,civil_code,business_group,source_type,status FROM channels WHERE device_id=? ORDER BY code",
        )
        .bind(device_id)
        .fetch_all(&self.0)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|r| ChannelRecord {
                channel_id: r.get("channel_id"),
                device_id: r.get("device_id"),
                code: r.get("code"),
                name: r.get("name"),
                parent: r.get("parent"),
                civil_code: r.get("civil_code"),
                business_group: r.get("business_group"),
                source_type: r.get("source_type"),
                status: r.get("status"),
            })
            .collect())
    }

    async fn record_audit(
        &self,
        actor: &str,
        action: &str,
        target: &str,
        detail: &str,
    ) -> Result<(), String> {
        let clean: String = detail
            .chars()
            .filter(|c| !c.is_control())
            .take(240)
            .collect();
        sqlx::query("INSERT INTO audit_logs(actor,action,target,detail) VALUES(?,?,?,?)")
            .bind(actor)
            .bind(action)
            .bind(target)
            .bind(clean)
            .execute(&self.0)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    async fn recent_audits(&self, limit: i64) -> Result<Vec<AuditEntry>, String> {
        let rows = sqlx::query(
            "SELECT id,actor,action,target,detail FROM audit_logs ORDER BY id DESC LIMIT ?",
        )
        .bind(limit.clamp(1, 200))
        .fetch_all(&self.0)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|r| AuditEntry {
                id: r.get("id"),
                actor: r.get("actor"),
                action: r.get("action"),
                target: r.get("target"),
                detail: r.get("detail"),
            })
            .collect())
    }

    async fn purge_expired_sessions(&self) -> Result<u64, String> {
        crate::Store(self.0.clone())
            .purge_expired()
            .await
            .map_err(|e| e.to_string())
    }
}

#[async_trait]
impl Repository for PgRepo {
    async fn insert_device(&self, id: &str, name: &str) -> Result<bool, String> {
        let res = sqlx::query("INSERT INTO devices(id,name) VALUES($1,$2) ON CONFLICT DO NOTHING")
            .bind(id)
            .bind(name)
            .execute(&self.0)
            .await
            .map_err(|e| e.to_string())?;
        Ok(res.rows_affected() == 1)
    }

    async fn get_device(&self, id: &str) -> Result<Option<DeviceRecord>, String> {
        let row = sqlx::query("SELECT id,name,source_type,network_zone FROM devices WHERE id=$1")
            .bind(id)
            .fetch_optional(&self.0)
            .await
            .map_err(|e| e.to_string())?;
        Ok(row.map(|r| DeviceRecord {
            id: r.get("id"),
            name: r.get("name"),
            source_type: r.get("source_type"),
            network_zone: r.get("network_zone"),
        }))
    }

    async fn list_devices(&self) -> Result<Vec<DeviceRecord>, String> {
        let rows = sqlx::query(
            "SELECT id,name,source_type,network_zone FROM devices WHERE source_type='gb28181' ORDER BY id",
        )
        .fetch_all(&self.0)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|r| DeviceRecord {
                id: r.get("id"),
                name: r.get("name"),
                source_type: r.get("source_type"),
                network_zone: r.get("network_zone"),
            })
            .collect())
    }

    async fn upsert_channel(&self, ch: &ChannelRecord) -> Result<(), String> {
        sqlx::query(
            "INSERT INTO channels(channel_id,device_id,code,name,parent,civil_code,business_group,source_type,status,revision) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,1) ON CONFLICT(device_id,code) DO UPDATE SET name=EXCLUDED.name,parent=EXCLUDED.parent,civil_code=EXCLUDED.civil_code,business_group=EXCLUDED.business_group,status=EXCLUDED.status,updated=to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')",
        )
        .bind(&ch.channel_id)
        .bind(&ch.device_id)
        .bind(&ch.code)
        .bind(&ch.name)
        .bind(&ch.parent)
        .bind(&ch.civil_code)
        .bind(&ch.business_group)
        .bind(&ch.source_type)
        .bind(&ch.status)
        .execute(&self.0)
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    async fn list_channels_by_device(&self, device_id: &str) -> Result<Vec<ChannelRecord>, String> {
        let rows = sqlx::query(
            "SELECT channel_id,device_id,code,name,parent,civil_code,business_group,source_type,status FROM channels WHERE device_id=$1 ORDER BY code",
        )
        .bind(device_id)
        .fetch_all(&self.0)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|r| ChannelRecord {
                channel_id: r.get("channel_id"),
                device_id: r.get("device_id"),
                code: r.get("code"),
                name: r.get("name"),
                parent: r.get("parent"),
                civil_code: r.get("civil_code"),
                business_group: r.get("business_group"),
                source_type: r.get("source_type"),
                status: r.get("status"),
            })
            .collect())
    }

    async fn record_audit(
        &self,
        actor: &str,
        action: &str,
        target: &str,
        detail: &str,
    ) -> Result<(), String> {
        let clean: String = detail
            .chars()
            .filter(|c| !c.is_control())
            .take(240)
            .collect();
        sqlx::query("INSERT INTO audit_logs(actor,action,target,detail) VALUES($1,$2,$3,$4)")
            .bind(actor)
            .bind(action)
            .bind(target)
            .bind(clean)
            .execute(&self.0)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    async fn recent_audits(&self, limit: i64) -> Result<Vec<AuditEntry>, String> {
        let rows = sqlx::query(
            "SELECT id,actor,action,target,detail FROM audit_logs ORDER BY id DESC LIMIT $1",
        )
        .bind(limit.clamp(1, 200))
        .fetch_all(&self.0)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|r| AuditEntry {
                id: r.get("id"),
                actor: r.get("actor"),
                action: r.get("action"),
                target: r.get("target"),
                detail: r.get("detail"),
            })
            .collect())
    }

    async fn purge_expired_sessions(&self) -> Result<u64, String> {
        crate::PgStore(self.0.clone())
            .purge_expired()
            .await
            .map_err(|e| e.to_string())
    }
}
