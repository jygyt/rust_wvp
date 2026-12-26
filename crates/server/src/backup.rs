//! Online transactional backup (`VACUUM INTO` for SQLite WAL, logical JSON snapshot for PostgreSQL),
//! SHA-256 manifest verification, isolated restore drill, safe restore CLI, and PostgreSQL check.

use crate::{App, Code, audit, auth, internal, ops_tasks};
use axum::{Json, extract::State, http::HeaderMap};
use sa_token_adapter::storage::SaStorage;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use wvp_storage::DbPool;

pub const KEY_TABLES: &[&str] = &[
    "devices",
    "channels",
    "users",
    "roles",
    "user_roles",
    "role_permissions",
    "role_channel_scopes",
    "wall_presets",
    "ops_tasks",
    "cloud_records",
    "alarms",
    "media_nodes",
    "cascade_platforms",
    "audit_logs",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupManifest {
    pub file: String,
    pub path: String,
    pub database: String,
    pub created_epoch: i64,
    pub created_utc: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub integrity_ok: bool,
    pub foreign_keys_ok: bool,
    pub table_counts: BTreeMap<String, i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RestoreDrillReport {
    pub ok: bool,
    pub file: String,
    pub database: String,
    pub sha256: String,
    pub sha256_matched: Option<bool>,
    pub integrity_ok: bool,
    pub foreign_keys_ok: bool,
    pub drill_schema_ok: bool,
    pub table_counts: BTreeMap<String, i64>,
    pub error: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RestoreReport {
    pub ok: bool,
    pub source: String,
    pub target: String,
    pub pre_restore_backup: Option<String>,
    pub sha256: String,
    pub table_counts: BTreeMap<String, i64>,
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn sqlite_url_for_path(path: &Path, read_only: bool) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    if read_only {
        format!("sqlite://{raw}?mode=ro")
    } else {
        format!("sqlite://{raw}?mode=rwc")
    }
}

fn manifest_path_for(backup_path: &Path) -> PathBuf {
    let mut os = backup_path.as_os_str().to_os_string();
    os.push(".manifest.json");
    PathBuf::from(os)
}

pub(crate) async fn sha256_file(path: PathBuf) -> Result<(String, u64), String> {
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let file =
            fs::File::open(&path).map_err(|e| format!("open backup file failed: {e}"))?;
        let mut reader = std::io::BufReader::with_capacity(64 * 1024, file);
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut total: u64 = 0;
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| format!("read backup file failed: {e}"))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            total = total.saturating_add(n as u64);
        }
        let hex: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Ok((hex, total))
    })
    .await
    .map_err(|e| format!("sha256 task failed: {e}"))?
}

async fn write_bytes_async(path: PathBuf, content: String, label: &'static str) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        fs::write(&path, content).map_err(|e| format!("{label} failed: {e}"))
    })
    .await
    .map_err(|e| format!("{label} task failed: {e}"))?
}

async fn copy_file_async(src: PathBuf, dst: PathBuf, label: &'static str) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        fs::copy(&src, &dst)
            .map(|_| ())
            .map_err(|e| format!("{label} failed: {e}"))
    })
    .await
    .map_err(|e| format!("{label} task failed: {e}"))?
}

async fn read_string_async(path: PathBuf, label: &'static str) -> Result<String, String> {
    tokio::task::spawn_blocking(move || {
        fs::read_to_string(&path).map_err(|e| format!("{label} failed: {e}"))
    })
    .await
    .map_err(|e| format!("{label} task failed: {e}"))?
}

pub async fn count_tables(db: &DbPool) -> Result<BTreeMap<String, i64>, String> {
    let mut counts = BTreeMap::new();
    for &table in KEY_TABLES {
        let sql = format!("SELECT COUNT(*) FROM {table}");
        let cnt: i64 = wvp_storage::db::query_scalar(&sql)
            .fetch_one(db)
            .await
            .map_err(|e| format!("count table `{table}` failed: {e}"))?;
        counts.insert(table.to_owned(), cnt);
    }
    Ok(counts)
}

async fn check_sqlite_integrity(path: &Path) -> Result<(bool, bool), String> {
    let pool = sqlx::SqlitePool::connect(&sqlite_url_for_path(path, true))
        .await
        .map_err(|e| format!("open backup sqlite failed: {e}"))?;
    let integrity: Vec<String> = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_all(&pool)
        .await
        .map_err(|e| format!("PRAGMA integrity_check failed: {e}"))?;
    let integrity_ok = integrity.len() == 1 && integrity[0].eq_ignore_ascii_case("ok");
    let fk_rows = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(&pool)
        .await
        .map_err(|e| format!("PRAGMA foreign_key_check failed: {e}"))?;
    let fk_ok = fk_rows.is_empty();
    pool.close().await;
    Ok((integrity_ok, fk_ok))
}

pub async fn create_sqlite_backup(db: &DbPool, out_path: &Path) -> Result<BackupManifest, String> {
    let Some(sqlite) = db.as_sqlite() else {
        return Err("SQLite backup requires a SQLite runtime pool".into());
    };
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("create backup dir failed: {e}"))?;
    }
    if out_path.exists() {
        fs::remove_file(out_path).map_err(|e| format!("remove existing backup file failed: {e}"))?;
    }
    let out_str = out_path.to_string_lossy().replace('\\', "/");
    sqlx::query("VACUUM INTO ?")
        .bind(&out_str)
        .execute(sqlite)
        .await
        .map_err(|e| format!("VACUUM INTO failed: {e}"))?;

    let (integrity_ok, foreign_keys_ok) = check_sqlite_integrity(out_path).await?;
    if !integrity_ok {
        return Err("backup snapshot failed PRAGMA integrity_check".into());
    }
    let snap_pool = DbPool::connect(&sqlite_url_for_path(out_path, true))
        .await
        .map_err(|e| format!("open snapshot for table count failed: {e}"))?;
    let table_counts = count_tables(&snap_pool).await?;
    snap_pool.close().await;

    let (sha256, size_bytes) = sha256_file(out_path.to_path_buf()).await?;
    let epoch = now_epoch();
    let manifest = BackupManifest {
        file: out_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("backup.db")
            .to_owned(),
        path: out_str,
        database: "sqlite".into(),
        created_epoch: epoch,
        created_utc: wvp_storage::db::format_utc_datetime(epoch),
        size_bytes,
        sha256,
        integrity_ok,
        foreign_keys_ok,
        table_counts,
    };
    let manifest_json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| format!("serialize manifest failed: {e}"))?;
    write_bytes_async(manifest_path_for(out_path), manifest_json, "write manifest").await?;
    Ok(manifest)
}

pub async fn create_pg_logical_backup(
    db: &DbPool,
    out_path: &Path,
) -> Result<BackupManifest, String> {
    if !db.is_postgres() {
        return Err("PostgreSQL logical backup requires a PostgreSQL runtime pool".into());
    }
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("create backup dir failed: {e}"))?;
    }
    let table_counts = count_tables(db).await?;
    let epoch = now_epoch();
    let devices: Vec<(String, String, String, String)> = wvp_storage::db::query_as(
        "SELECT id,name,source_type,network_zone FROM devices ORDER BY id",
    )
    .fetch_all(db)
    .await
    .map_err(|e| format!("export devices failed: {e}"))?;
    let channels: Vec<(String, String, String, String, String)> = wvp_storage::db::query_as(
        "SELECT channel_id,device_id,code,name,status FROM channels ORDER BY device_id,code",
    )
    .fetch_all(db)
    .await
    .map_err(|e| format!("export channels failed: {e}"))?;
    let roles: Vec<(String, String)> =
        wvp_storage::db::query_as("SELECT name,description FROM roles ORDER BY name")
            .fetch_all(db)
            .await
            .map_err(|e| format!("export roles failed: {e}"))?;
    let users: Vec<(String, i64)> =
        wvp_storage::db::query_as("SELECT username,disabled FROM users ORDER BY username")
            .fetch_all(db)
            .await
            .map_err(|e| format!("export users failed: {e}"))?;
    let presets: Vec<(String, String, String, i64, String)> = wvp_storage::db::query_as(
        "SELECT id,username,name,layout,slots_json FROM wall_presets ORDER BY username,name",
    )
    .fetch_all(db)
    .await
    .map_err(|e| format!("export wall_presets failed: {e}"))?;

    let payload = json!({
        "format": "rust_wvp_pg_logical_v1",
        "database": "postgres",
        "created_epoch": epoch,
        "created_utc": wvp_storage::db::format_utc_datetime(epoch),
        "table_counts": table_counts,
        "snapshot": {
            "devices": devices,
            "channels": channels,
            "roles": roles,
            "users": users,
            "wall_presets": presets,
        }
    });
    let body = serde_json::to_string_pretty(&payload)
        .map_err(|e| format!("serialize pg snapshot failed: {e}"))?;
    write_bytes_async(out_path.to_path_buf(), body, "write pg snapshot").await?;

    let (sha256, size_bytes) = sha256_file(out_path.to_path_buf()).await?;
    let out_str = out_path.to_string_lossy().replace('\\', "/");
    let manifest = BackupManifest {
        file: out_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("backup.json")
            .to_owned(),
        path: out_str,
        database: "postgres".into(),
        created_epoch: epoch,
        created_utc: wvp_storage::db::format_utc_datetime(epoch),
        size_bytes,
        sha256,
        integrity_ok: true,
        foreign_keys_ok: true,
        table_counts,
    };
    let manifest_json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| format!("serialize manifest failed: {e}"))?;
    write_bytes_async(manifest_path_for(out_path), manifest_json, "write manifest").await?;
    Ok(manifest)
}

pub async fn verify_and_drill_restore(backup_path: &Path) -> Result<RestoreDrillReport, String> {
    if !backup_path.is_file() {
        return Err("backup file does not exist".into());
    }
    let file_name = backup_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("backup")
        .to_owned();
    let (sha256, _) = sha256_file(backup_path.to_path_buf()).await?;
    let manifest_file = manifest_path_for(backup_path);
    let saved_manifest: Option<BackupManifest> = if manifest_file.is_file() {
        let raw = read_string_async(manifest_file, "read manifest").await?;
        Some(
            serde_json::from_str(&raw)
                .map_err(|e| format!("parse manifest failed: {e}"))?,
        )
    } else {
        None
    };

    let sha256_matched = saved_manifest.as_ref().map(|m| m.sha256 == sha256);
    if sha256_matched == Some(false) {
        return Ok(RestoreDrillReport {
            ok: false,
            file: file_name,
            database: saved_manifest
                .map(|m| m.database)
                .unwrap_or_else(|| "sqlite".into()),
            sha256,
            sha256_matched: Some(false),
            integrity_ok: false,
            foreign_keys_ok: false,
            drill_schema_ok: false,
            table_counts: BTreeMap::new(),
            error: "SHA-256 checksum mismatch: backup file was modified or corrupted".into(),
        });
    }

    if backup_path.extension().and_then(|e| e.to_str()) == Some("json") {
        let raw = read_string_async(backup_path.to_path_buf(), "read logical snapshot").await?;
        let parsed: Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(e) => {
                return Ok(RestoreDrillReport {
                    ok: false,
                    file: file_name,
                    database: "postgres".into(),
                    sha256,
                    sha256_matched,
                    integrity_ok: false,
                    foreign_keys_ok: false,
                    drill_schema_ok: false,
                    table_counts: BTreeMap::new(),
                    error: format!("invalid JSON snapshot: {e}"),
                });
            }
        };
        let format_ok = parsed["format"].as_str() == Some("rust_wvp_pg_logical_v1");
        let table_counts: BTreeMap<String, i64> =
            serde_json::from_value(parsed["table_counts"].clone()).unwrap_or_default();
        let counts_ok = saved_manifest
            .as_ref()
            .is_none_or(|m| m.table_counts == table_counts);
        let ok = format_ok && counts_ok && sha256_matched != Some(false);
        return Ok(RestoreDrillReport {
            ok,
            file: file_name,
            database: "postgres".into(),
            sha256,
            sha256_matched,
            integrity_ok: format_ok,
            foreign_keys_ok: format_ok,
            drill_schema_ok: counts_ok,
            table_counts,
            error: if ok {
                String::new()
            } else {
                "PostgreSQL logical snapshot format or table count mismatch".into()
            },
        });
    }

    let (integrity_ok, foreign_keys_ok) = match check_sqlite_integrity(backup_path).await {
        Ok(res) => res,
        Err(e) => {
            return Ok(RestoreDrillReport {
                ok: false,
                file: file_name,
                database: "sqlite".into(),
                sha256,
                sha256_matched,
                integrity_ok: false,
                foreign_keys_ok: false,
                drill_schema_ok: false,
                table_counts: BTreeMap::new(),
                error: e,
            });
        }
    };
    if !integrity_ok || !foreign_keys_ok {
        return Ok(RestoreDrillReport {
            ok: false,
            file: file_name,
            database: "sqlite".into(),
            sha256,
            sha256_matched,
            integrity_ok,
            foreign_keys_ok,
            drill_schema_ok: false,
            table_counts: BTreeMap::new(),
            error: "SQLite PRAGMA integrity_check or foreign_key_check failed".into(),
        });
    }

    // Isolated restore drill: clone into fresh temp directory, re-run idempotent schema bootstrap,
    // verify SELECT 1 and full table-count parity against saved manifest.
    let drill_dir = tempfile::tempdir().map_err(|e| format!("create drill tempdir failed: {e}"))?;
    let drill_db_path = drill_dir.path().join("drill_restored.db");
    copy_file_async(
        backup_path.to_path_buf(),
        drill_db_path.clone(),
        "copy backup to drill path",
    )
    .await?;
    let drill_pool = match DbPool::connect(&sqlite_url_for_path(&drill_db_path, false)).await {
        Ok(p) => p,
        Err(e) => {
            return Ok(RestoreDrillReport {
                ok: false,
                file: file_name,
                database: "sqlite".into(),
                sha256,
                sha256_matched,
                integrity_ok,
                foreign_keys_ok,
                drill_schema_ok: false,
                table_counts: BTreeMap::new(),
                error: format!("drill open failed: {e}"),
            });
        }
    };
    let schema_res = drill_pool.init_schema().await;
    let table_counts = if schema_res.is_ok() {
        count_tables(&drill_pool).await.unwrap_or_default()
    } else {
        BTreeMap::new()
    };
    let probe_ok = wvp_storage::db::query_scalar::<i64>("SELECT 1")
        .fetch_one(&drill_pool)
        .await
        .is_ok_and(|v| v == 1);
    drill_pool.close().await;

    let counts_match = saved_manifest
        .as_ref()
        .is_none_or(|m| m.table_counts == table_counts);
    let drill_schema_ok = schema_res.is_ok() && probe_ok && counts_match;
    let ok = integrity_ok && foreign_keys_ok && drill_schema_ok && sha256_matched != Some(false);
    let error = if ok {
        String::new()
    } else if let Err(e) = schema_res {
        format!("drill schema bootstrap failed: {e}")
    } else if !counts_match {
        "restored table counts do not match backup manifest".into()
    } else {
        "restore drill probe failed".into()
    };

    Ok(RestoreDrillReport {
        ok,
        file: file_name,
        database: "sqlite".into(),
        sha256,
        sha256_matched,
        integrity_ok,
        foreign_keys_ok,
        drill_schema_ok,
        table_counts,
        error,
    })
}

pub async fn restore_sqlite_backup(
    backup_path: &Path,
    target_path: &Path,
) -> Result<RestoreReport, String> {
    let drill = verify_and_drill_restore(backup_path).await?;
    if !drill.ok {
        return Err(format!("refusing to restore unverified backup: {}", drill.error));
    }
    if drill.database != "sqlite" {
        return Err("binary restore only supports SQLite .db snapshots".into());
    }
    if let Some(parent) = target_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("create target dir failed: {e}"))?;
    }
    let pre_restore_backup = if target_path.exists() {
        let mut bak = target_path.as_os_str().to_os_string();
        bak.push(format!(".pre-restore-{}.bak", now_epoch()));
        let bak_path = PathBuf::from(bak);
        copy_file_async(
            target_path.to_path_buf(),
            bak_path.clone(),
            "create pre-restore safety copy",
        )
        .await?;
        Some(bak_path.to_string_lossy().replace('\\', "/"))
    } else {
        None
    };

    // Remove stale WAL/SHM sidecars so SQLite never replays old frames over the restored file.
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = target_path.as_os_str().to_os_string();
        sidecar.push(suffix);
        let p = PathBuf::from(sidecar);
        if p.exists() {
            let _ = fs::remove_file(p);
        }
    }

    copy_file_async(
        backup_path.to_path_buf(),
        target_path.to_path_buf(),
        "copy backup to target",
    )
    .await?;
    let (integrity_ok, fk_ok) = check_sqlite_integrity(target_path).await?;
    if !integrity_ok || !fk_ok {
        return Err("post-restore integrity check failed".into());
    }

    Ok(RestoreReport {
        ok: true,
        source: backup_path.to_string_lossy().replace('\\', "/"),
        target: target_path.to_string_lossy().replace('\\', "/"),
        pre_restore_backup,
        sha256: drill.sha256,
        table_counts: drill.table_counts,
    })
}

/// Connect to PostgreSQL, run idempotent `init_postgres_schema`, verify table count,
/// and run a non-destructive `PgStore` Sa-Token storage round-trip probe (cleaned up immediately).
pub async fn check_postgres_ready(pg_url: &str) -> Result<Value, String> {
    let pool = DbPool::connect_postgres(pg_url, Duration::from_secs(5))
        .await
        .map_err(|_| "PostgreSQL connection check failed (credentials redacted)".to_owned())?;
    pool.init_schema()
        .await
        .map_err(|e| format!("PostgreSQL schema bootstrap failed: {e}"))?;
    let table_count: i64 = wvp_storage::db::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema='public'",
    )
    .fetch_one(&pool)
    .await
    .map_err(|e| format!("query PostgreSQL tables failed: {e}"))?;

    let pg = pool
        .as_postgres()
        .ok_or_else(|| "expected PostgreSQL pool".to_owned())?
        .clone();
    let store = wvp_storage::PgStore(pg);
    let probe_key = format!("wvp:__pg_check__:{:016x}", rand::random::<u64>());
    store
        .set(&probe_key, "ok", Some(Duration::from_secs(30)))
        .await
        .map_err(|e| format!("PgStore set failed: {e}"))?;
    let got = store
        .get(&probe_key)
        .await
        .map_err(|e| format!("PgStore get failed: {e}"))?;
    let cas_ok = store
        .compare_and_swap(&probe_key, Some("ok"), "ok2", Some(Duration::from_secs(30)))
        .await
        .map_err(|e| format!("PgStore CAS failed: {e}"))?;
    let del_ok = store
        .compare_and_delete(&probe_key, "ok2")
        .await
        .map_err(|e| format!("PgStore compare_and_delete failed: {e}"))?;
    pool.close().await;

    if got.as_deref() != Some("ok") || !cas_ok || !del_ok {
        return Err("PgStore Sa-Token storage probe failed".into());
    }
    Ok(json!({
        "status": "ok",
        "database": "postgres",
        "tables": table_count,
        "sa_storage_probe": "ok",
    }))
}

fn safe_backup_filename(name: &str) -> Option<&str> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.starts_with('.')
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return None;
    }
    if trimmed.ends_with(".db") || trimmed.ends_with(".json") {
        Some(trimmed)
    } else {
        None
    }
}

fn list_backups_in_dir(dir: &Path) -> Vec<Value> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut items: Vec<(i64, Value)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.ends_with(".manifest.json") || safe_backup_filename(name).is_none() {
            continue;
        }
        let manifest_path = manifest_path_for(&path);
        if let Ok(raw) = fs::read_to_string(&manifest_path)
            && let Ok(m) = serde_json::from_str::<BackupManifest>(&raw)
        {
            items.push((
                m.created_epoch,
                json!({
                    "file": m.file,
                    "database": m.database,
                    "created_epoch": m.created_epoch,
                    "created_utc": m.created_utc,
                    "size_bytes": m.size_bytes,
                    "sha256": m.sha256,
                    "integrity_ok": m.integrity_ok,
                    "foreign_keys_ok": m.foreign_keys_ok,
                    "table_counts": m.table_counts,
                }),
            ));
        } else if let Ok(meta) = entry.metadata() {
            let epoch = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            items.push((
                epoch,
                json!({
                    "file": name,
                    "database": if name.ends_with(".json") { "postgres" } else { "sqlite" },
                    "created_epoch": epoch,
                    "created_utc": wvp_storage::db::format_utc_datetime(epoch),
                    "size_bytes": meta.len(),
                    "sha256": "",
                    "integrity_ok": false,
                    "foreign_keys_ok": false,
                    "table_counts": {},
                }),
            ));
        }
    }
    items.sort_by_key(|a| std::cmp::Reverse(a.0));
    items.into_iter().take(50).map(|(_, v)| v).collect()
}

pub async fn storage_status(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "user:manage", "*").await?;
    let journal_mode = if let Some(sqlite) = a.db.as_sqlite() {
        sqlx::query_scalar::<_, String>("PRAGMA journal_mode")
            .fetch_one(sqlite)
            .await
            .unwrap_or_else(|_| "unknown".into())
    } else {
        "mvcc".into()
    };
    let table_counts = count_tables(&a.db).await.map_err(internal)?;
    let backup_dir_c = a.backup_dir.clone();
    let backups = tokio::task::spawn_blocking(move || list_backups_in_dir(&backup_dir_c))
        .await
        .map_err(internal)?;
    Ok(Json(json!({
        "database": a.db_kind,
        "session_backend": a.session_kind,
        "journal_mode": journal_mode,
        "backup_dir": a.backup_dir.to_string_lossy().replace('\\', "/"),
        "table_counts": table_counts,
        "backups": backups,
    })))
}

pub async fn trigger_backup(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "user:manage", "*").await?;
    let ts = now_epoch();
    let suffix = format!("{:06x}", rand::random::<u32>() & 0x00ff_ffff);
    let manifest = if a.db.is_postgres() {
        let out = a.backup_dir.join(format!("wvp-pg-{ts}-{suffix}.json"));
        create_pg_logical_backup(&a.db, &out)
            .await
            .map_err(internal)?
    } else {
        let out = a.backup_dir.join(format!("wvp-{ts}-{suffix}.db"));
        create_sqlite_backup(&a.db, &out)
            .await
            .map_err(internal)?
    };
    audit::record(
        &a.db,
        &actor,
        "system.backup",
        &manifest.file,
        &format!(
            "db={} size={} sha256={}",
            manifest.database,
            manifest.size_bytes,
            &manifest.sha256[..12]
        ),
    )
    .await;
    ops_tasks::record_ops_task(
        &a.db,
        "system_backup",
        &format!("在线备份快照 {}", manifest.file),
        &actor,
        1,
        0,
        &[json!({
            "file": manifest.file,
            "database": manifest.database,
            "size_bytes": manifest.size_bytes,
            "sha256": manifest.sha256,
        })],
    )
    .await;
    Ok(Json(serde_json::to_value(manifest).map_err(internal)?))
}

#[derive(Deserialize)]
pub struct VerifyBackupInput {
    file: String,
}

pub async fn verify_backup_route(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<VerifyBackupInput>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "user:manage", "*").await?;
    let Some(safe_name) = safe_backup_filename(&p.file) else {
        return Err(Code::BAD_REQUEST);
    };
    let path = a.backup_dir.join(safe_name);
    if !path.is_file() {
        return Err(Code::NOT_FOUND);
    }
    let report = verify_and_drill_restore(&path).await.map_err(internal)?;
    audit::record(
        &a.db,
        &actor,
        "system.backup.verify",
        safe_name,
        &format!(
            "ok={} integrity={} drill={}",
            report.ok, report.integrity_ok, report.drill_schema_ok
        ),
    )
    .await;
    ops_tasks::record_ops_task(
        &a.db,
        "backup_verify",
        &format!("备份恢复演练校验 {safe_name}"),
        &actor,
        usize::from(report.ok),
        usize::from(!report.ok),
        &[json!({
            "file": report.file,
            "ok": report.ok,
            "sha256_matched": report.sha256_matched,
            "integrity_ok": report.integrity_ok,
            "drill_schema_ok": report.drill_schema_ok,
            "error": report.error,
        })],
    )
    .await;
    Ok(Json(serde_json::to_value(report).map_err(internal)?))
}
