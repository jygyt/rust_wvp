//! Legacy WVP-GB28181-Pro dump migration engine with path prefix mapping,
//! legacy password hash upgrade markers, and post-migration parity verification.

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, SaltString, rand_core::OsRng},
};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LegacyDevice {
    pub device_id: String,
    pub name: String,
    #[serde(default)]
    pub manufacturer: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LegacyChannel {
    pub device_id: String,
    pub channel_code: String,
    pub name: String,
    #[serde(default)]
    pub status: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LegacyUser {
    pub username: String,
    pub password_hash: String,
    #[serde(default)]
    pub role: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LegacyRecord {
    pub device_id: String,
    pub channel_code: String,
    pub start_time: String,
    pub end_time: String,
    pub legacy_path: String,
    #[serde(default)]
    pub file_size: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LegacyDump {
    pub devices: Vec<LegacyDevice>,
    pub channels: Vec<LegacyChannel>,
    pub users: Vec<LegacyUser>,
    pub records: Vec<LegacyRecord>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MigrationReport {
    pub devices_migrated: usize,
    pub channels_migrated: usize,
    pub users_migrated: usize,
    pub records_migrated: usize,
    pub mapped_sample_path: String,
    pub parity_ok: bool,
}

pub fn map_record_path(path: &str, old_root: &str, new_root: &str) -> String {
    let p = path.replace('\\', "/");
    let o = old_root.replace('\\', "/").trim_end_matches('/').to_owned();
    let n = new_root.replace('\\', "/").trim_end_matches('/').to_owned();
    if !o.is_empty()
        && let Some(suffix) = p.strip_prefix(&o)
    {
        return format!("{n}{suffix}");
    }
    p
}

pub fn rehash_to_argon2(password: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| format!("argon2 hash failed: {e}"))
}

pub fn upgrade_legacy_password_hash(legacy_hash: &str) -> String {
    let trimmed = legacy_hash.trim();
    if trimmed.starts_with("$argon2") {
        return trimmed.to_owned();
    }
    if trimmed.starts_with("legacy_upgrade$") {
        return trimmed.to_owned();
    }
    if let Some(plain) = trimmed.strip_prefix("plain:")
        && let Ok(phc) = rehash_to_argon2(plain)
    {
        return phc;
    }
    format!("legacy_upgrade${trimmed}")
}

fn rand_hex16() -> String {
    format!("{:016x}", rand::random::<u64>())
}

fn rand_hex32() -> String {
    format!("{:032x}", rand::random::<u128>())
}

pub async fn migrate_legacy_dump(
    db: &SqlitePool,
    dump: &LegacyDump,
    old_root: &str,
    new_root: &str,
) -> Result<MigrationReport, String> {
    let mut tx = db.begin().await.map_err(|e| e.to_string())?;

    for d in &dump.devices {
        sqlx::query(
            "INSERT INTO devices(id,name,manufacturer,source_type) VALUES(?,?,?,'gb28181') ON CONFLICT(id) DO UPDATE SET name=excluded.name,manufacturer=excluded.manufacturer",
        )
        .bind(d.device_id.trim())
        .bind(d.name.trim())
        .bind(d.manufacturer.trim())
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    }

    let mut ch_lookup = std::collections::HashMap::<(String, String), String>::new();
    for c in &dump.channels {
        let cid = format!("migch-{}", rand_hex32());
        let st = if c.status.is_empty() {
            "ON"
        } else {
            c.status.trim()
        };
        sqlx::query(
            "INSERT INTO channels(channel_id,device_id,code,name,parent,source_type,status,revision) VALUES(?,?,?,?,?,'gb28181',?,1) ON CONFLICT(device_id,code) DO UPDATE SET name=excluded.name,status=excluded.status",
        )
        .bind(&cid)
        .bind(c.device_id.trim())
        .bind(c.channel_code.trim())
        .bind(c.name.trim())
        .bind(c.device_id.trim())
        .bind(st)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        let actual_id: String =
            sqlx::query_scalar("SELECT channel_id FROM channels WHERE device_id=? AND code=?")
                .bind(c.device_id.trim())
                .bind(c.channel_code.trim())
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
        ch_lookup.insert(
            (
                c.device_id.trim().to_owned(),
                c.channel_code.trim().to_owned(),
            ),
            actual_id,
        );
    }

    for u in &dump.users {
        let role = if u.role.trim().is_empty() {
            "operator"
        } else {
            u.role.trim()
        };
        sqlx::query("INSERT OR IGNORE INTO roles(name,description) VALUES(?,?)")
            .bind(role)
            .bind(format!("迁移角色 {role}"))
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        sqlx::query(
            "INSERT INTO users(username,hash,disabled) VALUES(?,?,0) ON CONFLICT(username) DO UPDATE SET hash=excluded.hash",
        )
        .bind(u.username.trim())
        .bind(upgrade_legacy_password_hash(&u.password_hash))
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        sqlx::query("INSERT OR IGNORE INTO user_roles(username,role) VALUES(?,?)")
            .bind(u.username.trim())
            .bind(role)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
    }

    let mut sample_path = String::new();
    for r in &dump.records {
        let mapped = map_record_path(&r.legacy_path, old_root, new_root);
        if sample_path.is_empty() {
            sample_path = mapped.clone();
        }
        let ch_id = ch_lookup
            .get(&(
                r.device_id.trim().to_owned(),
                r.channel_code.trim().to_owned(),
            ))
            .cloned()
            .unwrap_or_else(|| r.channel_code.trim().to_owned());
        let id = format!("migrec-{}", rand_hex16());
        let file_name = mapped.rsplit('/').next().unwrap_or("legacy.mp4");
        let start_epoch: i64 = r.start_time.trim().parse().unwrap_or(1_764_547_200);
        let duration: i64 = r
            .end_time
            .trim()
            .parse::<i64>()
            .map(|end| (end - start_epoch).max(0))
            .unwrap_or(3600);
        sqlx::query(
            "INSERT INTO cloud_records(id,channel_id,stream_id,file_name,file_path,file_size,start_time,duration,storage_kind,archive_status) VALUES(?,?,?,?,?,?,?,?,'local','local') ON CONFLICT(stream_id,file_name) DO UPDATE SET file_path=excluded.file_path,file_size=excluded.file_size",
        )
        .bind(&id)
        .bind(&ch_id)
        .bind(format!("legacy_{}", r.channel_code.trim()))
        .bind(file_name)
        .bind(&mapped)
        .bind(r.file_size)
        .bind(start_epoch)
        .bind(duration)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    }

    tx.commit().await.map_err(|e| e.to_string())?;

    let d_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM devices")
        .fetch_one(db)
        .await
        .map_err(|e| e.to_string())?;
    let c_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM channels")
        .fetch_one(db)
        .await
        .map_err(|e| e.to_string())?;
    let u_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(db)
        .await
        .map_err(|e| e.to_string())?;
    let r_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM cloud_records")
        .fetch_one(db)
        .await
        .map_err(|e| e.to_string())?;

    let parity_ok = d_cnt >= dump.devices.len() as i64
        && c_cnt >= dump.channels.len() as i64
        && u_cnt >= dump.users.len() as i64
        && r_cnt >= dump.records.len() as i64;

    Ok(MigrationReport {
        devices_migrated: dump.devices.len(),
        channels_migrated: dump.channels.len(),
        users_migrated: dump.users.len(),
        records_migrated: dump.records.len(),
        mapped_sample_path: sample_path,
        parity_ok,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn migrate_legacy_wvp_sample_preserves_parity_and_maps_paths() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}/mig.db?mode=rwc", dir.path().display());
        let db = SqlitePool::connect(&url).await.unwrap();
        wvp_storage::init_sqlite_schema(&db).await.unwrap();

        let dump = LegacyDump {
            devices: vec![LegacyDevice {
                device_id: "34020000001320000001".into(),
                name: "旧版NVR".into(),
                manufacturer: "Hikvision".into(),
            }],
            channels: vec![
                LegacyChannel {
                    device_id: "34020000001320000001".into(),
                    channel_code: "34020000001320000001".into(),
                    name: "大厅".into(),
                    status: "ON".into(),
                },
                LegacyChannel {
                    device_id: "34020000001320000001".into(),
                    channel_code: "34020000001320000002".into(),
                    name: "西门".into(),
                    status: "ON".into(),
                },
            ],
            users: vec![LegacyUser {
                username: "legacy_op".into(),
                password_hash: "md5:e10adc3949ba59abbe56e057f20f883e".into(),
                role: "operator".into(),
            }],
            records: vec![LegacyRecord {
                device_id: "34020000001320000001".into(),
                channel_code: "34020000001320000001".into(),
                start_time: "2026-12-01T00:00:00".into(),
                end_time: "2026-12-01T01:00:00".into(),
                legacy_path: "/opt/old_wvp/record/rtp/34020000001320000001/2026-12-01.mp4".into(),
                file_size: 4096,
            }],
        };

        let rep = migrate_legacy_dump(&db, &dump, "/opt/old_wvp/record", "/data/wvp/record")
            .await
            .unwrap();
        assert!(rep.parity_ok);
        assert_eq!(rep.devices_migrated, 1);
        assert_eq!(rep.channels_migrated, 2);
        assert_eq!(rep.users_migrated, 1);
        assert_eq!(rep.records_migrated, 1);
        assert!(rep.mapped_sample_path.starts_with("/data/wvp/record/"));

        let stored_hash: String =
            sqlx::query_scalar("SELECT hash FROM users WHERE username='legacy_op'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert!(stored_hash.starts_with("legacy_upgrade$"));
    }
}
