//! Production pre-flight and live ops health diagnostics (`wvp-server --doctor` & `GET /api/v1/ops/doctor`).

use crate::{App, Code, auth, zlm};
use axum::{Json, extract::State, http::HeaderMap};
use serde::Serialize;
use std::{net::Ipv4Addr, path::PathBuf};
use wvp_storage::{DbPool, db};

#[derive(Clone, Debug)]
pub struct DoctorConfig {
    pub env_mode: String,
    pub db_url: String,
    pub session_backend: String,
    pub redis_url: Option<String>,
    pub hook_key: Option<String>,
    pub cluster_key: Option<String>,
    pub cookie_secure: bool,
    pub allowed_hosts: Vec<String>,
    pub record_root: PathBuf,
    pub ffmpeg_bin: String,
}

impl DoctorConfig {
    pub fn from_env() -> Self {
        let env_mode = std::env::var("WVP_ENV")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "development".into());
        let db_url = std::env::var("WVP_DATABASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "sqlite://data/wvp.db?mode=rwc".into());
        let session_backend = std::env::var("WVP_SESSION_BACKEND")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                if db_url.to_ascii_lowercase().starts_with("postgres") {
                    "postgres".into()
                } else {
                    "sqlite".into()
                }
            });
        let redis_url = std::env::var("WVP_REDIS_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let hook_key = std::env::var("WVP_HOOK_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let cluster_key = std::env::var("WVP_CLUSTER_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let cookie_secure = std::env::var("WVP_COOKIE_SECURE")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
        let allowed_hosts = std::env::var("WVP_ALLOWED_HOSTS")
            .ok()
            .map(|raw| {
                raw.split(',')
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let record_root = std::env::var("WVP_RECORD_ROOT")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("data/records"));
        let ffmpeg_bin = std::env::var("WVP_FFMPEG_BIN")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "ffmpeg".into());

        Self {
            env_mode,
            db_url,
            session_backend,
            redis_url,
            hook_key,
            cluster_key,
            cookie_secure,
            allowed_hosts,
            record_root,
            ffmpeg_bin,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct EnvSecurityCheck {
    pub env_mode: String,
    pub hook_configured: bool,
    pub hook_strong: bool,
    pub cluster_key_strong: bool,
    pub cookie_secure: bool,
    pub wildcard_host: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct DatabaseCheck {
    pub ok: bool,
    pub kind: String,
    pub journal_mode: String,
    pub integrity_ok: bool,
    pub devices: i64,
    pub channels: i64,
    pub media_nodes: i64,
    pub active_dialogs: i64,
    pub error: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct SessionCheck {
    pub ok: bool,
    pub backend: String,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct NodeProbeEntry {
    pub id: String,
    pub name: String,
    pub network_zone: String,
    pub maintenance: bool,
    pub reachable: bool,
    pub status: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct MediaNodesCheck {
    pub total: usize,
    pub online: usize,
    pub maintenance: usize,
    pub offline: usize,
    pub nodes: Vec<NodeProbeEntry>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RecordingCheck {
    pub record_root: String,
    pub writable: bool,
    pub enabled_plans: i64,
    pub active_plans: i64,
    pub missing_plans: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct BinariesCheck {
    pub ffmpeg_available: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub version: String,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub env_security: EnvSecurityCheck,
    pub database: DatabaseCheck,
    pub session_backend: SessionCheck,
    pub media_nodes: MediaNodesCheck,
    pub recording: RecordingCheck,
    pub binaries: BinariesCheck,
}

fn looks_like_placeholder(val: &str) -> bool {
    let lower = val.trim().to_ascii_lowercase();
    lower.is_empty()
        || lower.contains("replace_with")
        || lower.contains("change_me")
        || lower.contains("example")
        || lower.contains("00000000")
        || lower == "secret"
        || lower == "password"
}

fn check_writable_dir(dir: &std::path::Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".wvp-doctor-{:08x}.tmp", rand::random::<u32>()));
    match std::fs::write(&probe, b"ok") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

async fn check_ffmpeg(bin: &str) -> bool {
    tokio::process::Command::new(bin)
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
        .is_ok_and(|s| s.success())
}

async fn run_doctor_with_pool(cfg: DoctorConfig, existing_db: Option<&DbPool>) -> DoctorReport {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let is_prod = cfg.env_mode.eq_ignore_ascii_case("production")
        || cfg.env_mode.eq_ignore_ascii_case("prod");

    // 1. Environment & secret hygiene check.
    let hook_configured = cfg
        .hook_key
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let hook_strong = cfg
        .hook_key
        .as_deref()
        .is_some_and(|s| s.trim().len() >= 32 && !looks_like_placeholder(s));
    let cluster_key_strong = cfg
        .cluster_key
        .as_deref()
        .is_none_or(|s| s.trim().len() >= 16 && !looks_like_placeholder(s));
    let wildcard_host = cfg.allowed_hosts.iter().any(|h| h == "*");

    if hook_configured && !hook_strong {
        let msg = "WVP_HOOK_KEY 使用占位值或长度不足 32 位，请替换为高熵随机密钥".to_owned();
        if is_prod {
            errors.push(msg);
        } else {
            warnings.push(msg);
        }
    }
    if cfg.cluster_key.is_some() && !cluster_key_strong {
        let msg = "WVP_CLUSTER_KEY 使用占位值或长度不足 16 位，请替换为强随机密钥".to_owned();
        if is_prod {
            errors.push(msg);
        } else {
            warnings.push(msg);
        }
    }
    if is_prod && !cfg.cookie_secure {
        warnings.push("生产环境建议在 HTTPS 反向代理后将 WVP_COOKIE_SECURE 设为 1".into());
    }
    if is_prod && wildcard_host {
        warnings.push("WVP_ALLOWED_HOSTS 包含通配符 *，建议收敛为明确访问域名/IP".into());
    }
    let env_security = EnvSecurityCheck {
        env_mode: cfg.env_mode.clone(),
        hook_configured,
        hook_strong,
        cluster_key_strong,
        cookie_secure: cfg.cookie_secure,
        wildcard_host,
    };

    // 2. Database connectivity, integrity, and core table metrics.
    let owned_pool = if existing_db.is_some() {
        Ok(None)
    } else {
        match DbPool::connect(&cfg.db_url).await {
            Ok(p) => {
                if let Err(e) = p.init_schema().await {
                    Err(format!("数据库建表/迁移检查失败：{e}"))
                } else {
                    Ok(Some(p))
                }
            }
            Err(e) => Err(format!("无法连接数据库：{e}")),
        }
    };
    let db_ref = match (&existing_db, &owned_pool) {
        (Some(p), _) => Some(*p),
        (None, Ok(Some(p))) => Some(p),
        _ => None,
    };

    let mut database = DatabaseCheck {
        ok: false,
        kind: if cfg.db_url.to_ascii_lowercase().starts_with("postgres") {
            "postgres".into()
        } else {
            "sqlite".into()
        },
        journal_mode: String::new(),
        integrity_ok: false,
        devices: 0,
        channels: 0,
        media_nodes: 0,
        active_dialogs: 0,
        error: String::new(),
    };

    if let Err(e) = &owned_pool {
        database.error = e.clone();
        errors.push(e.clone());
    } else if let Some(pool) = db_ref {
        database.kind = if pool.is_postgres() {
            "postgres".into()
        } else {
            "sqlite".into()
        };
        if pool.is_postgres() {
            database.journal_mode = "mvcc".into();
            database.integrity_ok = db::query_scalar::<i64>("SELECT 1")
                .fetch_one(pool)
                .await
                .is_ok();
        } else {
            database.journal_mode = db::query_scalar::<String>("PRAGMA journal_mode")
                .fetch_one(pool)
                .await
                .unwrap_or_default();
            let check = db::query_scalar::<String>("PRAGMA quick_check")
                .fetch_one(pool)
                .await
                .unwrap_or_default();
            database.integrity_ok = check.eq_ignore_ascii_case("ok");
            if !database.integrity_ok {
                let msg = format!("SQLite 完整性校验未通过：{check}");
                database.error = msg.clone();
                errors.push(msg);
            }
        }
        database.devices = db::query_scalar("SELECT COUNT(*) FROM devices")
            .fetch_one(pool)
            .await
            .unwrap_or(0);
        database.channels = db::query_scalar("SELECT COUNT(*) FROM channels")
            .fetch_one(pool)
            .await
            .unwrap_or(0);
        database.media_nodes = db::query_scalar("SELECT COUNT(*) FROM media_nodes")
            .fetch_one(pool)
            .await
            .unwrap_or(0);
        database.active_dialogs = db::query_scalar("SELECT COUNT(*) FROM active_dialogs")
            .fetch_one(pool)
            .await
            .unwrap_or(0);
        database.ok = database.integrity_ok;
        if database.active_dialogs > 0 {
            warnings.push(format!(
                "当前存在 {} 条 active_dialogs 记录（正常直播或待回收孤立会话）",
                database.active_dialogs
            ));
        }
    }

    // 3. Session backend check.
    let backend_lower = cfg.session_backend.trim().to_ascii_lowercase();
    let session_backend = match backend_lower.as_str() {
        "redis" => {
            if let Some(ref url) = cfg.redis_url {
                match wvp_storage::redis::RedisConfig::parse_url(url) {
                    Ok(rcfg) => {
                        let store = wvp_storage::redis::RedisStore::new(rcfg);
                        match store.ping().await {
                            Ok(()) => SessionCheck {
                                ok: true,
                                backend: "redis".into(),
                                detail: "Redis PING 正常".into(),
                            },
                            Err(e) => {
                                let msg = format!("Redis PING 失败：{e}");
                                errors.push(msg.clone());
                                SessionCheck {
                                    ok: false,
                                    backend: "redis".into(),
                                    detail: msg,
                                }
                            }
                        }
                    }
                    Err(e) => {
                        let msg = format!("WVP_REDIS_URL 配置无效：{e}");
                        errors.push(msg.clone());
                        SessionCheck {
                            ok: false,
                            backend: "redis".into(),
                            detail: msg,
                        }
                    }
                }
            } else {
                let msg = "已配置 WVP_SESSION_BACKEND=redis 但未设置 WVP_REDIS_URL".to_owned();
                errors.push(msg.clone());
                SessionCheck {
                    ok: false,
                    backend: "redis".into(),
                    detail: msg,
                }
            }
        }
        "memory" => {
            if is_prod {
                let msg = "生产环境禁止使用纯内存会话后端 (memory)".to_owned();
                errors.push(msg.clone());
                SessionCheck {
                    ok: false,
                    backend: "memory".into(),
                    detail: msg,
                }
            } else {
                SessionCheck {
                    ok: true,
                    backend: "memory".into(),
                    detail: "开发环境内存会话".into(),
                }
            }
        }
        other => SessionCheck {
            ok: database.ok,
            backend: other.to_owned(),
            detail: if database.ok {
                format!("{other} 持久化会话可用")
            } else {
                format!("{other} 会话依赖数据库，当前数据库未就绪")
            },
        },
    };

    // 4. Media nodes reachability probe (media_nodes table, or legacy zlm.json fallback).
    let mut media_nodes = MediaNodesCheck {
        total: 0,
        online: 0,
        maintenance: 0,
        offline: 0,
        nodes: Vec::new(),
    };
    if let Some(pool) = db_ref {
        let rows = db::query(
            "SELECT id,name,url,secret,allow_plain_http,rtp_ip,rtp_mode,strict_ssrc,network_zone,enabled,maintenance FROM media_nodes ORDER BY created ASC, id ASC",
        )
        .fetch_all(pool)
        .await
        .unwrap_or_default();
        for r in rows {
            if r.get::<i64, _>("enabled") == 0 {
                continue;
            }
            media_nodes.total += 1;
            let id: String = r.get("id");
            let name: String = r.get("name");
            let url: String = r.get("url");
            let secret: String = r.get("secret");
            let allow_plain = r.get::<i64, _>("allow_plain_http") != 0;
            let rtp_ip = r.get::<String, _>("rtp_ip").trim().parse::<Ipv4Addr>().ok();
            let rtp_mode = zlm::RtpMode::parse(&r.get::<String, _>("rtp_mode")).unwrap_or_default();
            let strict = r.get::<i64, _>("strict_ssrc") != 0;
            let zone: String = r.get("network_zone");
            let maint = r.get::<i64, _>("maintenance") != 0;
            let reachable =
                match zlm::Media::from_config(&url, &secret, allow_plain, rtp_ip, rtp_mode, strict)
                {
                    Some(m) => m.get_server_config().await.is_some(),
                    None => false,
                };
            let status = if maint {
                media_nodes.maintenance += 1;
                "maintenance"
            } else if reachable {
                media_nodes.online += 1;
                "online"
            } else {
                media_nodes.offline += 1;
                errors.push(format!("媒体节点「{name}」({id}, 区域 {zone}) 探测不可达"));
                "offline"
            };
            media_nodes.nodes.push(NodeProbeEntry {
                id,
                name,
                network_zone: zone,
                maintenance: maint,
                reachable,
                status: status.into(),
            });
        }
    }
    if media_nodes.total == 0 {
        let legacy = zlm::check().await;
        if legacy.status == "online" {
            media_nodes.total = 1;
            media_nodes.online = 1;
            media_nodes.nodes.push(NodeProbeEntry {
                id: "legacy-zlm".into(),
                name: "默认 ZLM (zlm.json)".into(),
                network_zone: "lan".into(),
                maintenance: false,
                reachable: true,
                status: "online".into(),
            });
        } else {
            warnings.push("尚未登记启用的媒体节点（请前往「媒体节点」添加 ZLMediaKit）".into());
        }
    }

    // 5. Cloud recording storage writability & plan health.
    let writable = check_writable_dir(&cfg.record_root);
    if !writable {
        errors.push(format!(
            "云端录像存储目录不可写：{}",
            cfg.record_root.display()
        ));
    }
    let (enabled_plans, active_plans) = if let Some(pool) = db_ref {
        let en: i64 = db::query_scalar("SELECT COUNT(*) FROM record_plans WHERE enabled=1")
            .fetch_one(pool)
            .await
            .unwrap_or(0);
        let act: i64 =
            db::query_scalar("SELECT COUNT(*) FROM record_plans WHERE enabled=1 AND recording=1")
                .fetch_one(pool)
                .await
                .unwrap_or(0);
        (en, act)
    } else {
        (0, 0)
    };
    let missing_plans = (enabled_plans - active_plans).max(0);
    if missing_plans > 0 {
        warnings.push(format!(
            "当前有 {missing_plans}/{enabled_plans} 路已启用计划录像未在录制（可执行计划对账或排查摄像机在线状态）"
        ));
    }
    let recording = RecordingCheck {
        record_root: cfg.record_root.to_string_lossy().into_owned(),
        writable,
        enabled_plans,
        active_plans,
        missing_plans,
    };

    // 6. Optional binaries check (FFmpeg for H.265 server transcode).
    let ffmpeg_available = check_ffmpeg(&cfg.ffmpeg_bin).await;
    if !ffmpeg_available {
        warnings.push("未检测到 FFmpeg，H.265 服务端转码回退能力将不可用".into());
    }

    DoctorReport {
        ok: errors.is_empty(),
        version: env!("CARGO_PKG_VERSION").into(),
        errors,
        warnings,
        env_security,
        database,
        session_backend,
        media_nodes,
        recording,
        binaries: BinariesCheck { ffmpeg_available },
    }
}

pub async fn run_doctor(cfg: DoctorConfig) -> DoctorReport {
    run_doctor_with_pool(cfg, None).await
}

pub async fn doctor_route(State(a): State<App>, h: HeaderMap) -> Result<Json<DoctorReport>, Code> {
    auth::authorize(&a, &h, "user:manage", "*").await?;
    let mut cfg = DoctorConfig::from_env();
    cfg.record_root = a.cloud_record.record_root().await;
    let report = run_doctor_with_pool(cfg, Some(&a.db)).await;
    Ok(Json(report))
}
