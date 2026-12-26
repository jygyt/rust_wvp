mod ai_assistant;
mod alarm;
mod audit;
mod auth;
mod backup;
mod cascade;
mod cloud_record;
mod cluster;
mod compat;
mod events;
mod gb2022;
mod hook;
mod jt808_gw;
mod live;
mod media_pool;
mod onvif_gw;
mod ops_tasks;
mod record;
mod s3_archive;
mod security;
mod share;
mod sip;
mod stream;
mod talk;
mod transcode;
mod vendor_gw;
mod wall_preset;
use wvp_media as zlm;
use wvp_storage as store;
use auth::{account, authorize};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode as Code, header},
    middleware,
    routing::{get, post},
};
use sa_token_plugin_axum::{SaTokenState, TokenStyle, TokenValue};
use serde::Deserialize;
use serde_json::{Value, json};
use wvp_storage::DbPool;
use std::sync::Arc;

#[derive(Clone)]
struct App {
    db: DbPool,
    db_kind: &'static str,
    session_kind: &'static str,
    auth: SaTokenState,
    presence: sip::Shared,
    live: live::Pool,
    media: media_pool::MediaPool,
    record: record::RecordPool,
    cloud_record: cloud_record::CloudRecordPool,
    streams: stream::StreamPool,
    alarms: alarm::AlarmPool,
    cascade: cascade::CascadePool,
    jt808: jt808_gw::Jt808Pool,
    onvif: onvif_gw::OnvifPool,
    vendor: vendor_gw::VendorPool,
    security: security::SecurityState,
    login_limiter: auth::LoginLimiter,
    public_limiter: auth::PublicRateLimiter,
    events: events::EventBus,
    talk: talk::TalkPool,
    metrics: wvp_core::obs::Metrics,
    cluster: cluster::ClusterConfig,
    settings: Arc<sip::settings::Settings>,
    hook: Option<(String, String)>,
    ffmpeg: transcode::FfmpegTranscodeWorker,
    transcoder: Arc<dyn transcode::TranscodeWorker>,
    backup_dir: std::path::PathBuf,
    started_at: std::time::Instant,
}
fn internal(e: impl std::fmt::Display) -> Code {
    eprintln!("{e}");
    Code::INTERNAL_SERVER_ERROR
}
#[cfg(test)]
async fn init(url: &str) -> Result<App, sqlx::Error> {
    init_with_storage(url, None).await
}

struct RuntimeStorage {
    pg_pool: Option<DbPool>,
    redis: Option<store::redis::RedisStore>,
}

impl RuntimeStorage {
    #[cfg(test)]
    fn is_redis(&self) -> bool {
        self.redis.is_some()
    }

    #[cfg(test)]
    fn is_postgres(&self) -> bool {
        self.pg_pool.is_some()
    }
}

async fn runtime_storage(cfg: &store::StorageConfig) -> Result<RuntimeStorage, &'static str> {
    let lower_db = cfg.database_url.trim().to_ascii_lowercase();
    let is_sqlite = lower_db.starts_with("sqlite:");
    let is_postgres = lower_db.starts_with("postgres://") || lower_db.starts_with("postgresql://");
    if !is_sqlite && !is_postgres {
        return Err(
            "wvp-server runtime supports SQLite and PostgreSQL WVP_DATABASE_URL. No fallback database was opened.",
        );
    }
    let redis = match &cfg.session_backend {
        store::SessionBackend::Database => None,
        store::SessionBackend::Memory => {
            return Err("In-memory sessions are unsupported by wvp-server");
        }
        store::SessionBackend::Redis(url) => {
            let config = store::redis::RedisConfig::parse_url(url)
                .map_err(|_| "Invalid Redis session URL. Expected redis://host:port/db")?;
            let redis = store::redis::RedisStore::new(config);
            tokio::time::timeout(std::time::Duration::from_secs(5), redis.ping())
                .await
                .map_err(|_| "Redis session startup check timed out")?
                .map_err(|_| {
                    "Redis session startup check failed. Check address, credentials and database"
                })?;
            Some(redis)
        }
    };
    let pg_pool = if is_postgres {
        let pool = DbPool::connect_postgres(
            &cfg.database_url,
            std::time::Duration::from_secs(3),
        )
        .await
        .map_err(|_| {
            "PostgreSQL startup check failed. Check host, credentials and database. No fallback database was opened."
        })?;
        Some(pool)
    } else {
        None
    };
    Ok(RuntimeStorage { pg_pool, redis })
}

async fn init_with_db(
    db: DbPool,
    redis: Option<store::redis::RedisStore>,
) -> Result<App, sqlx::Error> {
    db.init_schema().await?;
    wvp_storage::db::query(
        "INSERT OR IGNORE INTO devices(id,name,source_type) VALUES(?,'拉流代理','proxy')",
    )
    .bind(stream::VIRTUAL_PROXY_DEVICE)
    .execute(&db)
    .await?;
    wvp_storage::db::query(
        "INSERT OR IGNORE INTO devices(id,name,source_type) VALUES(?,'推流通道','push')",
    )
    .bind(stream::VIRTUAL_PUSH_DEVICE)
    .execute(&db)
    .await?;
    let db_kind = db.dialect_name();
    let (storage, session_kind): (Arc<dyn sa_token_adapter::storage::SaStorage>, &'static str) =
        match redis {
            Some(redis) => (Arc::new(redis), "redis"),
            None => match &db {
                DbPool::Sqlite(p) => (Arc::new(store::Store(p.clone())), "sqlite"),
                DbPool::Postgres(p) => (Arc::new(store::PgStore(p.clone())), "postgres"),
            },
        };
    let auth = SaTokenState::builder()
        .storage(storage)
        .timeout(86400)
        .token_style(TokenStyle::Random64)
        .build();
    let hook = match (
        std::env::var("WVP_HOOK_KEY"),
        std::env::var("WVP_HOOK_NODE"),
    ) {
        (Ok(k), Ok(n)) if k.len() >= 32 && !n.is_empty() => Some((k, n)),
        _ => None,
    };
    let events = events::EventBus::default();
    let alarms = alarm::AlarmPool::default();
    alarms.attach_events(events.clone()).await;
    let live = live::Pool::default();
    let metrics = wvp_core::obs::Metrics::default();
    let presence = sip::Shared::default();
    {
        let mut p = presence.write().await;
        p.attach_alarm_ctx(alarms.clone(), live.clone());
        p.attach_metrics(metrics.clone());
        p.attach_events(events.clone());
    }
    let ffmpeg = transcode::FfmpegTranscodeWorker::from_env();
    let transcoder: Arc<dyn transcode::TranscodeWorker> = Arc::new(ffmpeg.clone());
    let backup_dir = std::env::var("WVP_BACKUP_DIR")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("data/backups"));
    let app = App {
        db,
        db_kind,
        session_kind,
        auth,
        presence,
        settings: Arc::new(sip::settings::Settings::new("data/sip.json".into())),
        live,
        media: Default::default(),
        record: Default::default(),
        cloud_record: Default::default(),
        streams: Default::default(),
        alarms,
        cascade: Default::default(),
        jt808: Default::default(),
        onvif: Default::default(),
        vendor: Default::default(),
        security: Default::default(),
        login_limiter: Default::default(),
        public_limiter: Default::default(),
        events,
        talk: Default::default(),
        metrics,
        cluster: cluster::ClusterConfig::from_env(),
        hook,
        ffmpeg,
        transcoder,
        backup_dir,
        started_at: std::time::Instant::now(),
    };
    auth::sync_all_permissions(&app).await?;
    Ok(app)
}

async fn init_with_storage(
    url: &str,
    redis: Option<store::redis::RedisStore>,
) -> Result<App, sqlx::Error> {
    let db = DbPool::connect(url).await?;
    init_with_db(db, redis).await
}
fn token(h: &HeaderMap) -> Result<TokenValue, Code> {
    h.get(header::COOKIE)
        .and_then(|c| c.to_str().ok())
        .and_then(|s| s.split(';').find_map(|p| p.trim().strip_prefix("wvp=")))
        .map(TokenValue::new)
        .ok_or(Code::UNAUTHORIZED)
}
async fn logout(
    State(a): State<App>,
    h: HeaderMap,
) -> Result<[(header::HeaderName, String); 1], Code> {
    let actor = account(&a, &h).await.ok();
    let tok = token(&h)?;
    a.live.logout(tok.as_str()).await;
    a.record.logout(tok.as_str()).await;
    a.talk.logout(&a.presence, tok.as_str()).await;
    a.auth.manager.logout(&tok).await.map_err(internal)?;
    if let Some(u) = actor {
        a.events.notify_auth_changed(&u);
        audit::record(&a.db, &u, "auth.logout", &u, "").await;
    }
    Ok([(
        header::SET_COOKIE,
        format!(
            "wvp=; Max-Age=0; Path=/; HttpOnly; SameSite=Strict{}",
            auth::cookie_secure_flag()
        ),
    )])
}
#[derive(Deserialize, Default)]
struct ListPageQuery {
    device_id: Option<String>,
    #[serde(default)]
    page: Option<usize>,
    #[serde(default)]
    page_size: Option<usize>,
    #[serde(default)]
    q: String,
    #[serde(default)]
    zone: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    civil_code: String,
    #[serde(default)]
    business_group: String,
}

struct ProtocolCounts {
    onvif_total: usize,
    onvif_online: usize,
    jt808_total: usize,
    jt808_online: usize,
    vendor_total: usize,
    vendor_online: usize,
    offline_issues: Vec<Value>,
}

async fn count_external_protocols(db: &DbPool, user: &str) -> Result<ProtocolCounts, Code> {
    let (all_ch, allowed) = auth::allowed_channels_for_action(db, user, "device:list").await?;

    let mut out = ProtocolCounts {
        onvif_total: 0,
        onvif_online: 0,
        jt808_total: 0,
        jt808_online: 0,
        vendor_total: 0,
        vendor_online: 0,
        offline_issues: Vec::new(),
    };

    // ONVIF devices visible to user
    let onvif_rows: Vec<(String, String, String, String)> =
        wvp_storage::db::query_as("SELECT id,name,gb_device_id,status FROM onvif_devices")
            .fetch_all(db)
            .await
            .map_err(internal)?;
    for (id, name, gb_id, st) in onvif_rows {
        let visible = if all_ch {
            true
        } else {
            let chs: Vec<String> = wvp_storage::db::query_scalar(
                "SELECT channel_id FROM onvif_profiles WHERE onvif_device_id=?",
            )
            .bind(&id)
            .fetch_all(db)
            .await
            .map_err(internal)?;
            chs.iter().any(|c| allowed.contains(c))
        };
        if visible {
            out.onvif_total += 1;
            if st == "online" {
                out.onvif_online += 1;
            } else {
                out.offline_issues.push(json!({
                    "id": if gb_id.is_empty() { id } else { gb_id },
                    "name": name,
                    "status": "offline",
                    "sync": "idle",
                    "protocol": "onvif",
                }));
            }
        }
    }

    // JT/T 808 terminals visible to user
    let jt_rows: Vec<(String, String, String)> =
        wvp_storage::db::query_as("SELECT gb_device_id,name,status FROM jt808_terminals")
            .fetch_all(db)
            .await
            .map_err(internal)?;
    for (gb_dev, name, st) in jt_rows {
        let visible = if all_ch {
            true
        } else {
            let chs: Vec<String> =
                wvp_storage::db::query_scalar("SELECT channel_id FROM channels WHERE device_id=?")
                    .bind(&gb_dev)
                    .fetch_all(db)
                    .await
                    .map_err(internal)?;
            chs.iter().any(|c| allowed.contains(c))
        };
        if visible {
            out.jt808_total += 1;
            if st == "online" {
                out.jt808_online += 1;
            } else {
                out.offline_issues.push(json!({
                    "id": gb_dev,
                    "name": name,
                    "status": "offline",
                    "sync": "idle",
                    "protocol": "jt808",
                }));
            }
        }
    }

    // Vendor SDK / ISUP devices visible to user
    let vendor_rows: Vec<(String, String, String, String)> =
        wvp_storage::db::query_as("SELECT id,name,gb_device_id,status FROM vendor_devices")
            .fetch_all(db)
            .await
            .map_err(internal)?;
    for (vid, name, gb_id, st) in vendor_rows {
        let visible = if all_ch {
            true
        } else {
            let chs: Vec<String> = wvp_storage::db::query_scalar(
                "SELECT channel_id FROM vendor_channels WHERE vendor_device_id=?",
            )
            .bind(&vid)
            .fetch_all(db)
            .await
            .map_err(internal)?;
            chs.iter().any(|c| allowed.contains(c))
        };
        if visible {
            out.vendor_total += 1;
            if st == "online" {
                out.vendor_online += 1;
            } else {
                out.offline_issues.push(json!({
                    "id": if gb_id.is_empty() { vid } else { gb_id },
                    "name": name,
                    "status": "offline",
                    "sync": "idle",
                    "protocol": "vendor",
                }));
            }
        }
    }

    Ok(out)
}

async fn devices(
    State(a): State<App>,
    h: HeaderMap,
    axum::extract::Query(pq): axum::extract::Query<ListPageQuery>,
) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let rows = wvp_storage::db::query(
        "SELECT d.id,d.name,d.created,d.manufacturer,d.model,d.firmware,d.max_channels,d.device_status,d.device_reason,d.rtp_mode,d.strict_ssrc,d.network_zone,d.gb_version,d.gb35114_enabled,d.sgcc_b_enabled,d.info_updated,d.status_updated FROM devices d WHERE d.source_type='gb28181' AND EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list' JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND (rs.scope IN ('*', d.id, 'device:' || d.id) OR EXISTS(SELECT 1 FROM channels c WHERE c.device_id=d.id AND c.channel_id=rs.scope))) ORDER BY d.created DESC, d.id DESC",
    )
    .bind(&user)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let state = a.presence.read().await;
    let kw = pq.q.trim().to_ascii_lowercase();
    let zone_f = pq.zone.trim().to_ascii_lowercase();
    let status_f = pq.status.trim().to_ascii_lowercase();
    let mut cnt_total = 0usize;
    let mut cnt_online = 0usize;
    let mut cnt_offline = 0usize;
    let mut cnt_pending = 0usize;
    let mut cnt_unconfigured = 0usize;
    let mut cnt_issues = 0usize;
    let mut items: Vec<Value> = rows
        .into_iter()
        .filter_map(|r| {
            let id: String = r.get("id");
            let name: String = r.get("name");
            let zone: String = r.get("network_zone");
            let dev_status = state.status(&id);
            let dev_sync = state.sync_status(&id);
            cnt_total += 1;
            match dev_status {
                "online" => cnt_online += 1,
                "offline" => cnt_offline += 1,
                "pending" => cnt_pending += 1,
                _ => cnt_unconfigured += 1,
            }
            let is_issue = dev_status == "offline" || matches!(dev_sync, "partial" | "failed");
            if is_issue {
                cnt_issues += 1;
            }
            if !kw.is_empty()
                && !id.to_ascii_lowercase().contains(&kw)
                && !name.to_ascii_lowercase().contains(&kw)
            {
                return None;
            }
            if !zone_f.is_empty() && zone.to_ascii_lowercase() != zone_f {
                return None;
            }
            if !status_f.is_empty() && status_f != "all" {
                let matched = if status_f == "issues" {
                    is_issue
                } else {
                    dev_status == status_f
                };
                if !matched {
                    return None;
                }
            }
            Some(json!({
                "id": id,
                "name": name,
                "created": r.get::<String, _>("created"),
                "status": dev_status,
                "transport": state.transport(&id),
                "sync": dev_sync,
                "subscribed": state.is_subscribed(&id),
                "alarm_subscribed": state.is_alarm_subscribed(&id),
                "position_subscribed": state.is_position_subscribed(&id),
                "manufacturer": r.get::<String, _>("manufacturer"),
                "model": r.get::<String, _>("model"),
                "firmware": r.get::<String, _>("firmware"),
                "max_channels": r.get::<i64, _>("max_channels"),
                "device_status": r.get::<String, _>("device_status"),
                "device_reason": r.get::<String, _>("device_reason"),
                "rtp_mode": r.get::<String, _>("rtp_mode"),
                "strict_ssrc": r.get::<Option<i64>, _>("strict_ssrc").map(|v| v != 0),
                "network_zone": zone,
                "gb_version": r.get::<String, _>("gb_version"),
                "gb35114_enabled": r.get::<i64, _>("gb35114_enabled") != 0,
                "sgcc_b_enabled": r.get::<i64, _>("sgcc_b_enabled") != 0,
                "info_updated": r.get::<Option<String>, _>("info_updated"),
                "status_updated": r.get::<Option<String>, _>("status_updated"),
            }))
        })
        .collect();
    if pq.page.is_some() || pq.page_size.is_some() {
        let ext = count_external_protocols(&a.db, &user).await?;
        let all_total = cnt_total + ext.onvif_total + ext.jt808_total + ext.vendor_total;
        let all_online = cnt_online + ext.onvif_online + ext.jt808_online + ext.vendor_online;
        let all_offline = cnt_offline
            + ext.onvif_total.saturating_sub(ext.onvif_online)
            + ext.jt808_total.saturating_sub(ext.jt808_online)
            + ext.vendor_total.saturating_sub(ext.vendor_online);
        let total = items.len();
        let page_size = pq.page_size.unwrap_or(25).clamp(1, 200);
        let page = pq.page.unwrap_or(1).max(1);
        let start = (page - 1).saturating_mul(page_size).min(total);
        let end = (start + page_size).min(total);
        let slice = items.drain(start..end).collect::<Vec<_>>();
        return Ok(Json(json!({
            "items": slice,
            "total": total,
            "page": page,
            "page_size": page_size,
            "seq": a.events.current_seq(),
            "counts": {
                "total": cnt_total,
                "online": cnt_online,
                "offline": cnt_offline,
                "pending": cnt_pending,
                "unconfigured": cnt_unconfigured,
                "issues": cnt_issues,
                "all_total": all_total,
                "all_online": all_online,
                "all_offline": all_offline,
                "by_protocol": {
                    "gb28181": cnt_total,
                    "gb28181_online": cnt_online,
                    "onvif": ext.onvif_total,
                    "onvif_online": ext.onvif_online,
                    "jt808": ext.jt808_total,
                    "jt808_online": ext.jt808_online,
                    "vendor": ext.vendor_total,
                    "vendor_online": ext.vendor_online,
                },
            }
        })));
    }
    Ok(Json(Value::Array(items)))
}

#[derive(Deserialize)]
struct BatchDeviceConfigInput {
    device_ids: Vec<String>,
    #[serde(default)]
    network_zone: Option<String>,
    #[serde(default)]
    rtp_mode: Option<String>,
    #[serde(default)]
    gb35114_enabled: Option<bool>,
    #[serde(default)]
    sgcc_b_enabled: Option<bool>,
}

async fn batch_device_config(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<BatchDeviceConfigInput>,
) -> Result<Json<Value>, Code> {
    if p.device_ids.is_empty() || p.device_ids.len() > 200 {
        return Err(Code::BAD_REQUEST);
    }
    if let Some(ref z) = p.network_zone
        && !matches!(z.as_str(), "lan" | "wan" | "vpn" | "gatekeeper")
    {
        return Err(Code::BAD_REQUEST);
    }
    if let Some(ref m) = p.rtp_mode
        && !matches!(m.as_str(), "" | "udp" | "tcp_passive" | "tcp_active")
    {
        return Err(Code::BAD_REQUEST);
    }
    let mut actor = String::new();
    for did in &p.device_ids {
        actor = authorize(&a, &h, "device:add", did).await?;
    }
    let mut tx = a.db.begin().await.map_err(internal)?;
    let mut updated_ids = std::collections::HashSet::<&str>::new();
    for did in &p.device_ids {
        if let Some(ref z) = p.network_zone {
            let r = wvp_storage::db::query("UPDATE devices SET network_zone=? WHERE id=?")
                .bind(z)
                .bind(did)
                .execute(&mut tx)
                .await
                .map_err(internal)?;
            if r.rows_affected() > 0 {
                updated_ids.insert(did.as_str());
            }
        }
        if let Some(ref m) = p.rtp_mode {
            let r = wvp_storage::db::query("UPDATE devices SET rtp_mode=? WHERE id=?")
                .bind(m)
                .bind(did)
                .execute(&mut tx)
                .await
                .map_err(internal)?;
            if r.rows_affected() > 0 {
                updated_ids.insert(did.as_str());
            }
        }
        if let Some(gb) = p.gb35114_enabled {
            let r = wvp_storage::db::query("UPDATE devices SET gb35114_enabled=? WHERE id=?")
                .bind(i64::from(gb))
                .bind(did)
                .execute(&mut tx)
                .await
                .map_err(internal)?;
            if r.rows_affected() > 0 {
                updated_ids.insert(did.as_str());
            }
        }
        if let Some(sg) = p.sgcc_b_enabled {
            let r = wvp_storage::db::query("UPDATE devices SET sgcc_b_enabled=? WHERE id=?")
                .bind(i64::from(sg))
                .bind(did)
                .execute(&mut tx)
                .await
                .map_err(internal)?;
            if r.rows_affected() > 0 {
                updated_ids.insert(did.as_str());
            }
        }
    }
    let updated = updated_ids.len();
    let batch_details: Vec<Value> = p
        .device_ids
        .iter()
        .map(|did| {
            json!({
                "device_id": did,
                "result": if updated_ids.contains(did.as_str()) { "updated" } else { "unchanged" }
            })
        })
        .collect();
    tx.commit().await.map_err(internal)?;
    ops_tasks::record_ops_task(
        &a.db,
        "batch_device_config",
        "批量修改设备配置",
        &actor,
        updated,
        p.device_ids.len().saturating_sub(updated),
        &batch_details,
    )
    .await;
    audit::record(
        &a.db,
        &actor,
        "device.batch_config",
        &format!("count={updated}"),
        &format!(
            "zone={:?} rtp_mode={:?} gb35114={:?} sgcc_b={:?}",
            p.network_zone, p.rtp_mode, p.gb35114_enabled, p.sgcc_b_enabled
        ),
    )
    .await;
    Ok(Json(json!({"updated": updated})))
}

fn csv_cell(s: &str) -> String {
    if s.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_owned()
    }
}

async fn export_devices_csv(
    State(a): State<App>,
    h: HeaderMap,
) -> Result<axum::response::Response, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let rows = wvp_storage::db::query(
        "SELECT d.id,d.name,d.manufacturer,d.model,d.network_zone,d.rtp_mode,d.gb_version,d.gb35114_enabled,d.created FROM devices d WHERE d.source_type='gb28181' AND EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list' JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND (rs.scope IN ('*', d.id, 'device:' || d.id) OR EXISTS(SELECT 1 FROM channels c WHERE c.device_id=d.id AND c.channel_id=rs.scope))) ORDER BY d.created DESC, d.id DESC",
    )
    .bind(&user)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let state = a.presence.read().await;
    let mut out = String::from("\u{FEFF}id,name,status,manufacturer,model,network_zone,rtp_mode,gb_version,gb35114,created\r\n");
    for r in rows {
        let id: String = r.get("id");
        let cols = [
            csv_cell(&id),
            csv_cell(&r.get::<String, _>("name")),
            csv_cell(state.status(&id)),
            csv_cell(&r.get::<String, _>("manufacturer")),
            csv_cell(&r.get::<String, _>("model")),
            csv_cell(&r.get::<String, _>("network_zone")),
            csv_cell(&r.get::<String, _>("rtp_mode")),
            csv_cell(&r.get::<String, _>("gb_version")),
            if r.get::<i64, _>("gb35114_enabled") != 0 {
                "true".into()
            } else {
                "false".into()
            },
            csv_cell(&r.get::<String, _>("created")),
        ];
        out.push_str(&cols.join(","));
        out.push_str("\r\n");
    }
    axum::http::Response::builder()
        .status(Code::OK)
        .header(header::CONTENT_TYPE, "text/csv; charset=utf-8")
        .header(
            header::CONTENT_DISPOSITION,
            "attachment; filename=\"wvp-devices.csv\"",
        )
        .body(axum::body::Body::from(out))
        .map_err(internal)
}

async fn channels(
    State(a): State<App>,
    h: HeaderMap,
    axum::extract::Query(pq): axum::extract::Query<ListPageQuery>,
) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let rows = wvp_storage::db::query(
        "SELECT c.channel_id,c.device_id,COALESCE(d.name,'') AS device_name,c.code,c.name,c.parent,c.civil_code,c.business_group,c.source_type,c.status,c.updated FROM channels c LEFT JOIN devices d ON d.id=c.device_id WHERE (? IS NULL OR c.device_id=?) AND EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list' JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND rs.scope IN ('*', c.channel_id, c.device_id, 'device:' || c.device_id)) ORDER BY c.device_id,c.code",
    )
    .bind(pq.device_id.as_deref())
    .bind(pq.device_id.as_deref())
    .bind(&user)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let kw = pq.q.trim().to_ascii_lowercase();
    let status_f = pq.status.trim().to_ascii_uppercase();
    let civil_f = pq.civil_code.trim();
    let group_f = pq.business_group.trim();
    let mut items: Vec<Value> = rows
        .into_iter()
        .filter_map(|row| {
            let field = |k: &str| row.get::<String, _>(k);
            let name = field("name");
            let dev_name = field("device_name");
            let code = field("code");
            let civil = field("civil_code");
            let bg = field("business_group");
            let status = field("status");
            if !civil_f.is_empty() {
                if civil_f == "unassigned" {
                    if !civil.is_empty() {
                        return None;
                    }
                } else if !civil.starts_with(civil_f) {
                    return None;
                }
            }
            if !group_f.is_empty() {
                if group_f == "unassigned" {
                    if !bg.is_empty() {
                        return None;
                    }
                } else if bg != group_f {
                    return None;
                }
            }
            if !status_f.is_empty() && status_f != "ALL" && status.to_ascii_uppercase() != status_f {
                return None;
            }
            if !kw.is_empty()
                && !name.to_ascii_lowercase().contains(&kw)
                && !dev_name.to_ascii_lowercase().contains(&kw)
                && !code.to_ascii_lowercase().contains(&kw)
                && !civil.to_ascii_lowercase().contains(&kw)
                && !bg.to_ascii_lowercase().contains(&kw)
            {
                return None;
            }
            Some(json!({
                "id": field("channel_id"),
                "device": field("device_id"),
                "device_name": dev_name,
                "code": code,
                "name": name,
                "parent": field("parent"),
                "civil_code": civil,
                "business_group": bg,
                "source_type": field("source_type"),
                "status": status,
                "updated": field("updated")
            }))
        })
        .collect();
    if pq.page.is_some() || pq.page_size.is_some() {
        let total = items.len();
        let page_size = pq.page_size.unwrap_or(50).clamp(1, 200);
        let page = pq.page.unwrap_or(1).max(1);
        let start = (page - 1).saturating_mul(page_size).min(total);
        let end = (start + page_size).min(total);
        let slice = items.drain(start..end).collect::<Vec<_>>();
        return Ok(Json(json!({
            "items": slice,
            "total": total,
            "page": page,
            "page_size": page_size,
            "seq": a.events.current_seq(),
        })));
    }
    Ok(Json(Value::Array(items)))
}

async fn sync_state(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    use sha2::{Digest, Sha256};
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let devs: Vec<(String, String)> = wvp_storage::db::query_as(
        "SELECT d.id,d.name FROM devices d WHERE d.source_type='gb28181' AND EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list' JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND (rs.scope IN ('*', d.id, 'device:' || d.id) OR EXISTS(SELECT 1 FROM channels c WHERE c.device_id=d.id AND c.channel_id=rs.scope))) ORDER BY d.id ASC",
    )
    .bind(&user)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let chs: Vec<(String, String, String)> = wvp_storage::db::query_as(
        "SELECT c.channel_id,c.status,c.name FROM channels c WHERE EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list' JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND rs.scope IN ('*', c.channel_id, c.device_id, 'device:' || c.device_id)) ORDER BY c.channel_id ASC",
    )
    .bind(&user)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;

    let mut hasher = Sha256::new();
    let mut online = 0usize;
    {
        let st = a.presence.read().await;
        for (id, name) in &devs {
            let status = st.status(id);
            let sync = st.sync_status(id);
            if status == "online" {
                online += 1;
            }
            hasher.update(format!("D:{id}:{status}:{sync}:{name}\n").as_bytes());
        }
    }
    for (cid, status, name) in &chs {
        hasher.update(format!("C:{cid}:{status}:{name}\n").as_bytes());
    }
    let digest = hasher.finalize();
    let checksum: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    Ok(Json(json!({
        "seq": a.events.current_seq(),
        "devices_total": devs.len(),
        "devices_online": online,
        "channels_total": chs.len(),
        "checksum": checksum,
    })))
}
#[derive(Deserialize)]
struct TreeQuery {
    #[serde(default)]
    mode: String,
}
async fn channels_tree(
    State(a): State<App>,
    h: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<TreeQuery>,
) -> Result<Json<Value>, Code> {
    use std::collections::BTreeMap;
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let dev_rows: Vec<(String, String)> = wvp_storage::db::query_as("SELECT id,name FROM devices")
        .fetch_all(&a.db)
        .await
        .map_err(internal)?;
    let dev_names: std::collections::HashMap<String, String> = dev_rows.into_iter().collect();
    let rows = wvp_storage::db::query(
        "SELECT c.channel_id,c.device_id,c.code,c.name,c.parent,c.civil_code,c.business_group,c.source_type,c.status FROM channels c WHERE EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list' JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND rs.scope IN ('*', c.channel_id, c.device_id, 'device:' || c.device_id)) ORDER BY c.device_id,c.code",
    )
    .bind(&user)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;

    #[derive(Default)]
    struct NodeBuf {
        label: String,
        kind: &'static str,
        children: BTreeMap<String, NodeBuf>,
        channels: Vec<Value>,
    }
    impl NodeBuf {
        fn into_json(self, key: String) -> Value {
            let children: Vec<Value> = self
                .children
                .into_iter()
                .map(|(k, v)| v.into_json(k))
                .collect();
            let count = self.channels.len()
                + children
                    .iter()
                    .map(|c| c["count"].as_u64().unwrap_or(0) as usize)
                    .sum::<usize>();
            json!({
                "key": key,
                "label": self.label,
                "kind": self.kind,
                "count": count,
                "children": children,
                "channels": self.channels,
            })
        }
    }

    let mode = match q.mode.as_str() {
        "civil" => "civil",
        "group" => "group",
        _ => "device",
    };
    let mut roots: BTreeMap<String, NodeBuf> = BTreeMap::new();
    for r in rows {
        let ch_id: String = r.get("channel_id");
        let dev_id: String = r.get("device_id");
        let code: String = r.get("code");
        let name: String = r.get("name");
        let parent: String = r.get("parent");
        let civil: String = r.get("civil_code");
        let bg: String = r.get("business_group");
        let status: String = r.get("status");
        let source_type: String = r.get("source_type");
        let leaf = json!({
            "id": ch_id,
            "device": dev_id,
            "code": code,
            "name": name,
            "parent": parent,
            "civil_code": civil,
            "business_group": bg,
            "source_type": source_type,
            "status": status,
        });
        match mode {
            "civil" => {
                if civil.is_empty() {
                    let node = roots.entry("unassigned".into()).or_insert_with(|| NodeBuf {
                        label: "未分配行政区划".into(),
                        kind: "civil",
                        ..Default::default()
                    });
                    node.channels.push(leaf);
                } else {
                    let mut steps = Vec::new();
                    for n in [2usize, 4, 6, 8, 10] {
                        if civil.len() > n {
                            steps.push(civil[..n].to_owned());
                        }
                    }
                    steps.push(civil.clone());
                    let mut map = &mut roots;
                    let mut last_key = String::new();
                    for (idx, step) in steps.iter().enumerate() {
                        last_key = step.clone();
                        let entry = map.entry(step.clone()).or_insert_with(|| NodeBuf {
                            label: step.clone(),
                            kind: "civil",
                            ..Default::default()
                        });
                        if idx + 1 == steps.len() {
                            entry.channels.push(leaf);
                            break;
                        }
                        map = &mut entry.children;
                    }
                    let _ = last_key;
                }
            }
            "group" => {
                let g_key = if bg.is_empty() {
                    "unassigned".to_owned()
                } else {
                    bg.clone()
                };
                let g_label = if bg.is_empty() {
                    "未分配业务分组".to_owned()
                } else {
                    bg.clone()
                };
                let g_node = roots.entry(g_key).or_insert_with(|| NodeBuf {
                    label: g_label,
                    kind: "group",
                    ..Default::default()
                });
                if !parent.is_empty() && parent != dev_id {
                    let p_node = g_node
                        .children
                        .entry(parent.clone())
                        .or_insert_with(|| NodeBuf {
                            label: parent.clone(),
                            kind: "parent",
                            ..Default::default()
                        });
                    p_node.channels.push(leaf);
                } else {
                    g_node.channels.push(leaf);
                }
            }
            _ => {
                let d_label = dev_names
                    .get(&dev_id)
                    .cloned()
                    .unwrap_or_else(|| dev_id.clone());
                let d_node = roots.entry(dev_id.clone()).or_insert_with(|| NodeBuf {
                    label: d_label,
                    kind: "device",
                    ..Default::default()
                });
                if !parent.is_empty() && parent != dev_id && parent != "root" {
                    let p_node = d_node
                        .children
                        .entry(parent.clone())
                        .or_insert_with(|| NodeBuf {
                            label: parent.clone(),
                            kind: "parent",
                            ..Default::default()
                        });
                    p_node.channels.push(leaf);
                } else {
                    d_node.channels.push(leaf);
                }
            }
        }
    }
    Ok(Json(json!({
        "mode": mode,
        "nodes": roots
            .into_iter()
            .map(|(k, v)| v.into_json(k))
            .collect::<Vec<_>>(),
    })))
}
#[derive(Deserialize)]
struct ManualChannel {
    device_id: String,
    code: String,
    name: String,
    #[serde(default)]
    parent: String,
    #[serde(default)]
    civil_code: String,
    #[serde(default)]
    business_group: String,
    #[serde(default)]
    status: String,
}
async fn add_channel(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<ManualChannel>,
) -> Result<(Code, Json<Value>), Code> {
    let actor = authorize(&a, &h, "device:add", &p.device_id).await?;
    let name = p.name.trim();
    if p.device_id.len() != 20
        || !p.device_id.bytes().all(|b| b.is_ascii_digit())
        || p.code.len() != 20
        || !p.code.bytes().all(|b| b.is_ascii_digit())
        || !(1..=128).contains(&name.chars().count())
        || p.civil_code.chars().count() > 32
        || p.business_group.chars().count() > 64
        || p.parent.chars().count() > 64
    {
        return Err(Code::BAD_REQUEST);
    }
    let dev_exists: bool = wvp_storage::db::query_scalar("SELECT EXISTS(SELECT 1 FROM devices WHERE id=?)")
        .bind(&p.device_id)
        .fetch_one(&a.db)
        .await
        .map_err(internal)?;
    if !dev_exists {
        return Err(Code::NOT_FOUND);
    }
    let status = match p.status.trim() {
        "ON" => "ON",
        "OFF" => "OFF",
        _ => "UNKNOWN",
    };
    let parent = if p.parent.trim().is_empty() {
        p.device_id.as_str()
    } else {
        p.parent.trim()
    };
    let channel_id = format!("{:032x}", rand::random::<u128>());
    let res = wvp_storage::db::query(
        "INSERT INTO channels(channel_id,device_id,code,name,parent,civil_code,business_group,source_type,status,revision) VALUES(?,?,?,?,?,?,?,'manual',?,0) ON CONFLICT(device_id,code) DO NOTHING",
    )
    .bind(&channel_id)
    .bind(&p.device_id)
    .bind(&p.code)
    .bind(name)
    .bind(parent)
    .bind(p.civil_code.trim())
    .bind(p.business_group.trim())
    .bind(status)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    if res.rows_affected() == 0 {
        return Err(Code::CONFLICT);
    }
    audit::record(
        &a.db,
        &actor,
        "channel.manual.add",
        &channel_id,
        &format!("device={} code={}", p.device_id, p.code),
    )
    .await;
    a.events
        .publish_channels_changed(&p.device_id, Some(&channel_id), "add");
    Ok((
        Code::CREATED,
        Json(json!({
            "id": channel_id,
            "device": p.device_id,
            "code": p.code,
            "name": name,
            "parent": parent,
            "civil_code": p.civil_code.trim(),
            "business_group": p.business_group.trim(),
            "source_type": "manual",
            "status": status,
        })),
    ))
}
fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
struct UpdateChannelInput {
    name: String,
    code: String,
    #[serde(default)]
    civil_code: String,
    #[serde(default)]
    business_group: String,
    #[serde(default)]
    parent: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    cascade_platform_ids: Option<Vec<String>>,
    #[serde(default = "default_true")]
    push_catalog: bool,
}

async fn channel_cascade_bindings(
    State(a): State<App>,
    h: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<Json<Value>, Code> {
    authorize(&a, &h, "device:list", &id).await?;
    let rows = wvp_storage::db::query(
        "SELECT cc.platform_id,p.name AS platform_name,p.status AS platform_status,cc.mapped_code,cc.mapped_name,cc.civil_code FROM cascade_channels cc JOIN cascade_platforms p ON p.id=cc.platform_id WHERE cc.channel_id=? ORDER BY p.name",
    )
    .bind(&id)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    Ok(Json(json!({
        "channel_id": id,
        "bindings": rows.into_iter().map(|r| json!({
            "platform_id": r.get::<String, _>("platform_id"),
            "platform_name": r.get::<String, _>("platform_name"),
            "platform_status": r.get::<String, _>("platform_status"),
            "mapped_code": r.get::<String, _>("mapped_code"),
            "mapped_name": r.get::<String, _>("mapped_name"),
            "civil_code": r.get::<String, _>("civil_code"),
        })).collect::<Vec<_>>(),
    })))
}

async fn update_channel(
    State(a): State<App>,
    h: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(p): Json<UpdateChannelInput>,
) -> Result<Json<Value>, (Code, Json<Value>)> {
    let err = |code: Code, msg: &str| (code, Json(json!({ "error": msg })));
    let actor = authorize(&a, &h, "device:add", &id)
        .await
        .map_err(|c| err(c, "当前账户没有编辑通道国标属性的权限"))?;

    let name = p.name.trim();
    let code = p.code.trim();
    let civil = p.civil_code.trim();
    let group = p.business_group.trim();
    if code.len() != 20
        || !code.bytes().all(|b| b.is_ascii_digit())
        || !(1..=128).contains(&name.chars().count())
        || civil.chars().count() > 32
        || group.chars().count() > 64
        || p.parent.as_deref().is_some_and(|v| v.trim().chars().count() > 64)
    {
        return Err(err(
            Code::BAD_REQUEST,
            "请填写合法的 20 位数字国标编号与通道名称",
        ));
    }

    let existing: Option<(String, String, String, String, String)> = wvp_storage::db::query_as(
        "SELECT device_id,code,source_type,parent,status FROM channels WHERE channel_id=?",
    )
    .bind(&id)
    .fetch_optional(&a.db)
    .await
    .map_err(|e| err(internal(e), "查询通道失败"))?;
    let Some((device_id, _old_code, source_type, old_parent, old_status)) = existing else {
        return Err(err(Code::NOT_FOUND, "通道不存在"));
    };

    let parent = match p.parent.as_deref().map(str::trim) {
        Some(v) if !v.is_empty() => v.to_owned(),
        _ => old_parent,
    };
    let status = match p.status.as_deref().map(str::trim) {
        Some("ON") => "ON".to_owned(),
        Some("OFF") => "OFF".to_owned(),
        Some("UNKNOWN") => "UNKNOWN".to_owned(),
        Some("") | None => old_status,
        _ => return Err(err(Code::BAD_REQUEST, "无效通道状态")),
    };

    let mut tx = a
        .db
        .begin()
        .await
        .map_err(|e| err(internal(e), "开启数据库事务失败"))?;

    let code_clash: bool = wvp_storage::db::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM channels WHERE device_id=? AND code=? AND channel_id<>?)",
    )
    .bind(&device_id)
    .bind(code)
    .bind(&id)
    .fetch_one(&mut tx)
    .await
    .map_err(|e| err(internal(e), "检查通道编码冲突失败"))?;
    if code_clash {
        return Err(err(
            Code::CONFLICT,
            "同设备下已存在相同的 20 位国标编码，请更换编号",
        ));
    }

    if source_type == "proxy" {
        let proxy_clash: bool = wvp_storage::db::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM stream_proxies WHERE gb_code=? AND channel_id<>?)",
        )
        .bind(code)
        .bind(&id)
        .fetch_one(&mut tx)
        .await
        .map_err(|e| err(internal(e), "检查拉流代理国标编码冲突失败"))?;
        if proxy_clash {
            return Err(err(
                Code::CONFLICT,
                "该 20 位国标编码已被其他拉流代理占用",
            ));
        }
        wvp_storage::db::query(
            "UPDATE stream_proxies SET gb_code=?,name=?,updated=CURRENT_TIMESTAMP WHERE channel_id=?",
        )
        .bind(code)
        .bind(name)
        .bind(&id)
        .execute(&mut tx)
        .await
        .map_err(|e| err(internal(e), "同步拉流代理国标编码失败"))?;
    } else if source_type == "push" {
        let push_clash: bool = wvp_storage::db::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM push_streams WHERE gb_code=? AND channel_id<>?)",
        )
        .bind(code)
        .bind(&id)
        .fetch_one(&mut tx)
        .await
        .map_err(|e| err(internal(e), "检查推流通道国标编码冲突失败"))?;
        if push_clash {
            return Err(err(
                Code::CONFLICT,
                "该 20 位国标编码已被其他推流通道占用",
            ));
        }
        wvp_storage::db::query(
            "UPDATE push_streams SET gb_code=?,name=?,updated=CURRENT_TIMESTAMP WHERE channel_id=?",
        )
        .bind(code)
        .bind(name)
        .bind(&id)
        .execute(&mut tx)
        .await
        .map_err(|e| err(internal(e), "同步推流通道国标编码失败"))?;
    }

    wvp_storage::db::query(
        "UPDATE channels SET code=?,name=?,parent=?,civil_code=?,business_group=?,status=?,updated=CURRENT_TIMESTAMP WHERE channel_id=?",
    )
    .bind(code)
    .bind(name)
    .bind(&parent)
    .bind(civil)
    .bind(group)
    .bind(&status)
    .bind(&id)
    .execute(&mut tx)
    .await
    .map_err(|e| err(internal(e), "更新通道国标属性失败"))?;

    let mut affected_platforms: Vec<String> = Vec::new();
    let mut bound_count: Option<usize> = None;
    if let Some(raw_pids) = p.cascade_platform_ids {
        let mut unique_pids = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for pid in raw_pids {
            let t = pid.trim().to_owned();
            if !t.is_empty() && seen.insert(t.clone()) {
                let exists: bool = wvp_storage::db::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM cascade_platforms WHERE id=?)",
                )
                .bind(&t)
                .fetch_one(&mut tx)
                .await
                .map_err(|e| err(internal(e), "校验上级平台失败"))?;
                if !exists {
                    return Err(err(Code::BAD_REQUEST, "指定的上级国标平台不存在"));
                }
                let mapped_clash: bool = wvp_storage::db::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM cascade_channels WHERE platform_id=? AND mapped_code=? AND channel_id<>?)",
                )
                .bind(&t)
                .bind(code)
                .bind(&id)
                .fetch_one(&mut tx)
                .await
                .map_err(|e| err(internal(e), "检查上级平台映射编号冲突失败"))?;
                if mapped_clash {
                    return Err(err(
                        Code::CONFLICT,
                        "所选上级平台中该 20 位国标编码已被其他通道占用",
                    ));
                }
                unique_pids.push(t);
            }
        }
        let prev_pids: Vec<String> = wvp_storage::db::query_scalar(
            "SELECT platform_id FROM cascade_channels WHERE channel_id=?",
        )
        .bind(&id)
        .fetch_all(&mut tx)
        .await
        .map_err(|e| err(internal(e), "读取已有级联绑定失败"))?;
        wvp_storage::db::query("DELETE FROM cascade_channels WHERE channel_id=?")
            .bind(&id)
            .execute(&mut tx)
            .await
            .map_err(|e| err(internal(e), "更新级联通道授权失败"))?;
        for pid in &unique_pids {
            let map_id = format!("{:016x}", rand::random::<u64>());
            wvp_storage::db::query(
                "INSERT INTO cascade_channels(id,platform_id,channel_id,mapped_code,mapped_name,parent_group,civil_code) VALUES(?,?,?,?,?,'',?)",
            )
            .bind(&map_id)
            .bind(pid)
            .bind(&id)
            .bind(code)
            .bind(name)
            .bind(civil)
            .execute(&mut tx)
            .await
            .map_err(|e| err(internal(e), "写入级联通道映射失败"))?;
        }
        bound_count = Some(unique_pids.len());
        let mut notify_set = std::collections::HashSet::new();
        for pid in prev_pids.into_iter().chain(unique_pids) {
            if notify_set.insert(pid.clone()) {
                affected_platforms.push(pid);
            }
        }
    }

    tx.commit()
        .await
        .map_err(|e| err(internal(e), "提交通道国标变更失败"))?;

    if p.push_catalog && !affected_platforms.is_empty() {
        a.cascade
            .push_catalog_for_platforms(&affected_platforms)
            .await;
    }

    audit::record(
        &a.db,
        &actor,
        "channel.gb.update",
        &id,
        &format!(
            "source={} code={} cascade_platforms={}",
            source_type,
            code,
            bound_count.map_or_else(|| "unchanged".into(), |n| n.to_string())
        ),
    )
    .await;
    a.events
        .publish_channels_changed(&device_id, Some(&id), "update");

    Ok(Json(json!({
        "id": id,
        "device": device_id,
        "code": code,
        "name": name,
        "parent": parent,
        "civil_code": civil,
        "business_group": group,
        "source_type": source_type,
        "status": status,
        "cascade_bound_count": bound_count,
    })))
}

async fn sync_info(
    State(a): State<App>,
    h: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<Code, Code> {
    let actor = authorize(&a, &h, "device:list", &id).await?;
    authorize(&a, &h, "device:add", &id).await?;
    if a.presence.write().await.request_info(&id) {
        audit::record(&a.db, &actor, "device.info.sync", &id, "").await;
        Ok(Code::ACCEPTED)
    } else {
        Err(Code::CONFLICT)
    }
}
async fn subscribe_catalog(
    State(a): State<App>,
    h: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<Code, Code> {
    let actor = authorize(&a, &h, "device:list", &id).await?;
    authorize(&a, &h, "device:add", &id).await?;
    if a.presence.write().await.request_subscribe(&id) {
        audit::record(&a.db, &actor, "device.catalog.subscribe", &id, "").await;
        Ok(Code::ACCEPTED)
    } else {
        Err(Code::CONFLICT)
    }
}
fn deserialize_some<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}
#[derive(Deserialize)]
struct DeviceConfigUpdate {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    rtp_mode: Option<String>,
    #[serde(default, deserialize_with = "deserialize_some")]
    strict_ssrc: Option<Option<bool>>,
    #[serde(default)]
    network_zone: Option<String>,
}
async fn update_device_config(
    State(a): State<App>,
    h: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(p): Json<DeviceConfigUpdate>,
) -> Result<Code, Code> {
    let actor = authorize(&a, &h, "device:add", &id).await?;
    let current: Option<(String, String, Option<i64>, String)> =
        wvp_storage::db::query_as("SELECT name,rtp_mode,strict_ssrc,network_zone FROM devices WHERE id=?")
            .bind(&id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?;
    let Some((cur_name, cur_mode, cur_ssrc, cur_zone)) = current else {
        return Err(Code::NOT_FOUND);
    };
    let next_name = match p.name {
        Some(n) => {
            let trimmed = n.trim();
            if !(1..=80).contains(&trimmed.chars().count()) {
                return Err(Code::BAD_REQUEST);
            }
            trimmed.to_owned()
        }
        None => cur_name,
    };
    let next_mode = match p.rtp_mode {
        Some(m) => {
            let trimmed = m.trim();
            if !trimmed.is_empty() && zlm::RtpMode::parse(trimmed).is_none() {
                return Err(Code::BAD_REQUEST);
            }
            trimmed.to_owned()
        }
        None => cur_mode,
    };
    let next_ssrc = match p.strict_ssrc {
        Some(opt) => opt.map(i64::from),
        None => cur_ssrc,
    };
    let next_zone = match p.network_zone {
        Some(z) => {
            let trimmed = z.trim();
            if !matches!(trimmed, "lan" | "wan" | "vpn" | "gatekeeper") {
                return Err(Code::BAD_REQUEST);
            }
            trimmed.to_owned()
        }
        None => cur_zone,
    };
    wvp_storage::db::query("UPDATE devices SET name=?,rtp_mode=?,strict_ssrc=?,network_zone=? WHERE id=?")
        .bind(&next_name)
        .bind(&next_mode)
        .bind(next_ssrc)
        .bind(&next_zone)
        .bind(&id)
        .execute(&a.db)
        .await
        .map_err(internal)?;
    let detail = format!(
        "rtp_mode={} strict_ssrc={}",
        if next_mode.is_empty() {
            "default"
        } else {
            &next_mode
        },
        match next_ssrc {
            None => "default",
            Some(0) => "false",
            Some(_) => "true",
        }
    );
    audit::record(&a.db, &actor, "device.config.save", &id, &detail).await;
    let (st, tr, sy) = {
        let p = a.presence.read().await;
        (p.status(&id), p.transport(&id), p.sync_status(&id))
    };
    a.events
        .publish_device_changed(&id, "update", Some(st), tr, Some(sy));
    Ok(Code::OK)
}
async fn sync_catalog(
    State(a): State<App>,
    h: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<Code, Code> {
    authorize(&a, &h, "device:list", &id).await?;
    authorize(&a, &h, "device:add", &id).await?;
    if a.presence.write().await.request_sync(&id) {
        Ok(Code::ACCEPTED)
    } else {
        Err(Code::CONFLICT)
    }
}
#[derive(Deserialize)]
struct Device {
    id: String,
    name: String,
}
async fn add(State(a): State<App>, h: HeaderMap, Json(d): Json<Device>) -> Result<Code, Code> {
    let actor = authorize(&a, &h, "device:add", &d.id).await?;
    if d.id.len() != 20
        || !d.id.bytes().all(|b| b.is_ascii_digit())
        || !(1..=80).contains(&d.name.trim().chars().count())
    {
        return Err(Code::BAD_REQUEST);
    }
    let name = d.name.trim().to_owned();
    let r = wvp_storage::db::query("INSERT INTO devices(id,name) VALUES(?,?) ON CONFLICT DO NOTHING")
        .bind(&d.id)
        .bind(&name)
        .execute(&a.db)
        .await
        .map_err(internal)?;
    if r.rows_affected() == 0 {
        Err(Code::CONFLICT)
    } else {
        audit::record(&a.db, &actor, "device.add", &d.id, &name).await;
        let st = a.presence.read().await.status(&d.id);
        a.events
            .publish_device_changed(&d.id, "add", Some(st), None, Some("idle"));
        Ok(Code::CREATED)
    }
}
async fn delete_device(
    State(a): State<App>,
    h: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<Code, Code> {
    let actor = authorize(&a, &h, "device:add", &id).await?;
    if id.len() != 20 || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Code::BAD_REQUEST);
    }
    let existing: Option<String> = wvp_storage::db::query_scalar(
        "SELECT name FROM devices WHERE id=? AND source_type='gb28181'",
    )
    .bind(&id)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?;
    let Some(name) = existing else {
        return Err(Code::NOT_FOUND);
    };
    let ch_ids: Vec<String> = wvp_storage::db::query_scalar("SELECT channel_id FROM channels WHERE device_id=?")
        .bind(&id)
        .fetch_all(&a.db)
        .await
        .unwrap_or_default();
    for ch_id in &ch_ids {
        a.live.evict_channel(ch_id).await;
    }
    let settings_guard = a.settings.revoke_device(&id, &a.presence).await?;
    let mut tx = a.db.begin().await.map_err(internal)?;
    let _ = wvp_storage::db::query("DELETE FROM active_dialogs WHERE device_id=?")
        .bind(&id)
        .execute(&mut tx)
        .await;
    let _ = wvp_storage::db::query("DELETE FROM channels WHERE device_id=?")
        .bind(&id)
        .execute(&mut tx)
        .await;
    wvp_storage::db::query("DELETE FROM devices WHERE id=? AND source_type='gb28181'")
        .bind(&id)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    drop(settings_guard);
    a.events
        .publish_device_changed(&id, "delete", None, None, None);
    a.events.publish_channels_changed(&id, None, "delete");
    audit::record(&a.db, &actor, "device.delete", &id, &name).await;
    Ok(Code::NO_CONTENT)
}
async fn sip_logs(
    State(a): State<App>,
    h: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<Json<Value>, Code> {
    authorize(&a, &h, "device:list", &id).await?;
    let entries = a.presence.read().await.traces(&id);
    Ok(Json(json!({"device_id": id, "entries": entries})))
}
async fn overview(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let devices: Vec<(String, String)> = wvp_storage::db::query_as(
        "SELECT d.id,d.name FROM devices d WHERE d.source_type='gb28181' AND EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list' JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND (rs.scope IN ('*', d.id, 'device:' || d.id) OR EXISTS(SELECT 1 FROM channels c WHERE c.device_id=d.id AND c.channel_id=rs.scope))) ORDER BY d.created DESC, d.id DESC",
    )
    .bind(&user)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let channels: Vec<(String, String, String, String)> = wvp_storage::db::query_as(
        "SELECT c.channel_id,c.device_id,c.source_type,c.status FROM channels c WHERE EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list' JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND rs.scope IN ('*', c.channel_id, c.device_id, 'device:' || c.device_id))",
    )
    .bind(&user)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;

    let (
        dev_online,
        dev_offline,
        dev_pending,
        dev_unconfigured,
        mut sync_issues,
        sip_info,
        ch_on,
        ch_off,
        ch_unknown,
    ) = {
        let state = a.presence.read().await;
        let mut online = 0usize;
        let mut offline = 0usize;
        let mut pending = 0usize;
        let mut unconfigured = 0usize;
        let mut issues = Vec::new();
        for (id, name) in &devices {
            let status = state.status(id);
            let sync = state.sync_status(id);
            match status {
                "online" => online += 1,
                "offline" => offline += 1,
                "pending" => pending += 1,
                _ => unconfigured += 1,
            }
            if status == "offline" || matches!(sync, "partial" | "failed") {
                issues.push(json!({"id": id, "name": name, "status": status, "sync": sync, "protocol": "gb28181"}));
            }
        }
        let mut c_on = 0usize;
        let mut c_off = 0usize;
        let mut c_unknown = 0usize;
        for (_, dev_id, source_type, st) in &channels {
            let is_gb_backed = matches!(source_type.as_str(), "gb28181" | "manual");
            if is_gb_backed && state.status(dev_id) != "online" {
                c_off += 1;
            } else {
                match st.as_str() {
                    "ON" => c_on += 1,
                    "OFF" => c_off += 1,
                    _ => c_unknown += 1,
                }
            }
        }
        (
            online,
            offline,
            pending,
            unconfigured,
            issues,
            state.listening_info(),
            c_on,
            c_off,
            c_unknown,
        )
    };

    let (vis_all, vis_ch) = auth::allowed_channels_for_action(&a.db, &user, "live:play").await?;
    let live_summary = a.live.summary(vis_all, &vis_ch).await;
    let active_shares = share::count_active(&a.db, vis_all, &vis_ch).await;
    let recent_audit = if authorize(&a, &h, "user:manage", "*").await.is_ok() {
        audit::recent(&a.db, 8).await
    } else {
        Vec::new()
    };

    let storage = a.cloud_record.storage_summary(&a.db).await;
    let alarms_pending = alarm::count_pending(&a.db, vis_all, &vis_ch).await;
    let media_nodes = a.media.summary(&a.db).await;
    let ext = count_external_protocols(&a.db, &user).await?;
    let all_total = devices.len() + ext.onvif_total + ext.jt808_total + ext.vendor_total;
    let all_online = dev_online + ext.onvif_online + ext.jt808_online + ext.vendor_online;
    let all_offline = dev_offline
        + ext.onvif_total.saturating_sub(ext.onvif_online)
        + ext.jt808_total.saturating_sub(ext.jt808_online)
        + ext.vendor_total.saturating_sub(ext.vendor_online);
    sync_issues.extend(ext.offline_issues);
    Ok(Json(json!({
        "devices": {
            "total": devices.len(),
            "online": dev_online,
            "offline": dev_offline,
            "pending": dev_pending,
            "unconfigured": dev_unconfigured,
            "all_total": all_total,
            "all_online": all_online,
            "all_offline": all_offline,
            "by_protocol": {
                "gb28181": devices.len(),
                "gb28181_online": dev_online,
                "onvif": ext.onvif_total,
                "onvif_online": ext.onvif_online,
                "jt808": ext.jt808_total,
                "jt808_online": ext.jt808_online,
                "vendor": ext.vendor_total,
                "vendor_online": ext.vendor_online,
            },
            "issues": sync_issues,
        },
        "channels": {
            "total": channels.len(),
            "online": ch_on,
            "offline": ch_off,
            "unknown": ch_unknown,
        },
        "live": live_summary,
        "shares": {
            "active": active_shares,
        },
        "alarms": {
            "pending": alarms_pending,
        },
        "media_nodes": media_nodes,
        "storage": storage,
        "sip": {
            "running": sip_info.is_some(),
            "listen": sip_info.as_ref().map(|(l, _)| l),
            "tcp": sip_info.as_ref().map(|(_, t)| *t).unwrap_or(false),
        },
        "recent_audit": recent_audit,
    })))
}
async fn check_zlm(State(a): State<App>, h: HeaderMap) -> Result<Json<zlm::Health>, Code> {
    authorize(&a, &h, "device:list", "*").await?;
    authorize(&a, &h, "device:add", "*").await?;
    Ok(Json(zlm::check().await))
}
async fn healthz(State(a): State<App>) -> Result<Json<Value>, Code> {
    let ok: i64 = wvp_storage::db::query_scalar("SELECT 1")
        .fetch_one(&a.db)
        .await
        .map_err(|_| Code::SERVICE_UNAVAILABLE)?;
    Ok(Json(json!({
        "status": if ok == 1 { "ok" } else { "degraded" },
        "version": env!("CARGO_PKG_VERSION"),
        "database": a.db_kind,
        "session_backend": a.session_kind,
        "uptime_secs": a.started_at.elapsed().as_secs(),
    })))
}

#[derive(Deserialize, Default)]
struct MetricsQuery {
    #[serde(default)]
    token: String,
}

async fn prometheus_metrics(
    State(a): State<App>,
    h: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<MetricsQuery>,
) -> Result<axum::http::Response<axum::body::Body>, Code> {
    if let Ok(expected) = std::env::var("WVP_METRICS_TOKEN")
        && !expected.trim().is_empty()
    {
        use subtle::ConstantTimeEq;
        let exp = expected.trim();
        let bearer = h
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .map(str::trim);
        let supplied = bearer.or_else(|| (!q.token.trim().is_empty()).then_some(q.token.trim()));
        let ok = supplied.is_some_and(|tok| bool::from(exp.as_bytes().ct_eq(tok.as_bytes())));
        if !ok {
            return Err(Code::UNAUTHORIZED);
        }
    }
    let dev_ids: Vec<String> =
        wvp_storage::db::query_scalar("SELECT id FROM devices WHERE source_type='gb28181'")
            .fetch_all(&a.db)
            .await
            .unwrap_or_default();
    let dev_online = {
        let state = a.presence.read().await;
        dev_ids
            .iter()
            .filter(|id| state.status(id) == "online")
            .count() as u64
    };
    let live_sum = a.live.summary(true, &std::collections::HashSet::new()).await;
    let media_sum = a.media.summary(&a.db).await;
    let storage_sum = a.cloud_record.storage_summary(&a.db).await;
    let cascade_active = a.cascade.active_session_count().await;
    let alarms_pending =
        alarm::count_pending(&a.db, true, &std::collections::HashSet::new()).await as u64;
    let snap = wvp_core::obs::MetricsSnapshot {
        devices_total: dev_ids.len() as u64,
        devices_online: dev_online,
        rtp_ports_free: media_sum["rtp_ports_free"].as_u64().unwrap_or(0),
        media_nodes_online: media_sum["online"].as_u64().unwrap_or(0),
        media_nodes_offline: media_sum["offline"].as_u64().unwrap_or(0),
        live_sources_active: live_sum["sources"].as_u64().unwrap_or(0),
        live_viewers_active: live_sum["viewers"].as_u64().unwrap_or(0),
        cloud_records_bytes: storage_sum["total_bytes"].as_u64().unwrap_or(0),
        cloud_storage_alert: storage_sum["alert"].as_bool().unwrap_or(false),
        cascade_sessions_active: cascade_active,
        alarms_pending,
    };
    let body = a.metrics.render_prometheus(&snap);
    axum::http::Response::builder()
        .status(Code::OK)
        .header(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )
        .header(header::CACHE_CONTROL, "no-store")
        .body(axum::body::Body::from(body))
        .map_err(internal)
}
fn http_listen_addr() -> String {
    std::env::var("WVP_HTTP_LISTEN")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "127.0.0.1:18080".into())
}

fn configured_allowed_hosts() -> Vec<String> {
    if let Ok(raw) = std::env::var("WVP_ALLOWED_HOSTS") {
        let items: Vec<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if !items.is_empty() {
            return items;
        }
    }
    let listen = http_listen_addr();
    let mut hosts = vec!["127.0.0.1:18080".into(), "localhost:18080".into()];
    if !hosts.contains(&listen) {
        hosts.push(listen);
    }
    hosts
}

fn router(a: App) -> Router {
    let metrics_for_mw = a.metrics.clone();
    let allowed_hosts = Arc::new(configured_allowed_hosts());
    Router::new()
        .route("/api/v1/me", get(auth::me))
        .route("/api/v1/events", get(events::sse_stream))
        .route("/api/v1/overview", get(overview))
        .route("/api/v1/audit-logs", get(audit::list))
        .route("/api/v1/shares", get(share::list).post(share::create))
        .route("/api/v1/shares/{id}/revoke", post(share::revoke))
        .route("/api/v1/public/share/start", post(share::public_start))
        .route("/api/v1/public/share/renew", post(share::public_renew))
        .route("/api/v1/public/share/webrtc", post(share::public_offer))
        .route("/api/v1/public/share/stop", post(share::public_stop))
        .route("/api/v1/devices/{id}/sip-logs", get(sip_logs))
        .route(
            "/api/v1/roles",
            get(auth::list_roles).post(auth::save_role),
        )
        .route("/api/v1/roles/{name}/delete", post(auth::delete_role))
        .route(
            "/api/v1/users",
            get(auth::list_users).post(auth::create_user),
        )
        .route(
            "/api/v1/users/{username}/access",
            post(auth::update_user_access),
        )
        .route("/api/v1/users/{username}/kick", post(auth::kick_user))
        .route("/api/v1/live-sessions/{id}/webrtc", post(live::offer))
        .route(
            "/api/v1/live-sessions/{id}/transcode",
            post(transcode::start_live_transcode),
        )
        .route(
            "/api/v1/wall-presets",
            get(wall_preset::list).post(wall_preset::save),
        )
        .route(
            "/api/v1/wall-presets/{id}/delete",
            post(wall_preset::delete),
        )
        .route(
            "/api/v1/wall-presets/{id}/restore",
            post(wall_preset::restore),
        )
        .route(
            "/api/v1/sip/config",
            get(sip::settings::get_config).post(sip::settings::save_config),
        )
        .route("/api/v1/live-sessions/{id}/ptz", post(sip::ptz::control))
        .route(
            "/api/v1/channels/{id}/presets",
            get(sip::ptz::list_presets).post(sip::ptz::preset_action),
        )
        .route(
            "/api/v1/channels/{id}/presets/query",
            post(sip::ptz::query_presets),
        )
        .route(
            "/api/v1/channels/{id}/ptz/cruise",
            post(sip::ptz::cruise_action),
        )
        .route(
            "/api/v1/channels/{id}/ptz/home",
            post(sip::ptz::home_position),
        )
        .route("/api/v1/channels/{id}/ptz/aux", post(sip::ptz::aux_control))
        .route("/api/v1/channels/{id}/gb2022", get(gb2022::get_config))
        .route("/api/v1/channels/{id}/gb2022/query", post(gb2022::query_device))
        .route(
            "/api/v1/channels/{id}/gb2022/ptz-precise",
            post(gb2022::ptz_precise),
        )
        .route("/api/v1/channels/{id}/gb2022/snapshot", post(gb2022::snapshot))
        .route("/api/v1/channels/{id}/gb2022/encode", post(gb2022::save_encode))
        .route("/api/v1/channels/{id}/gb2022/osd", post(gb2022::save_osd))
        .route("/api/v1/channels/{id}/gb2022/mask", post(gb2022::save_mask))
        .route("/api/v1/channels/{id}/gb2022/flip", post(gb2022::save_flip))
        .route("/api/v1/devices/{id}/gb2022-ops", get(gb2022::get_ops))
        .route("/api/v1/devices/{id}/gb2022-ops/query", post(gb2022::query_ops))
        .route(
            "/api/v1/devices/{id}/gb2022-ops/smart-track",
            post(gb2022::smart_track),
        )
        .route(
            "/api/v1/devices/{id}/gb2022-ops/sd-manage",
            post(gb2022::sd_manage),
        )
        .route(
            "/api/v1/devices/{id}/gb2022-ops/upgrade",
            post(gb2022::device_upgrade),
        )
        .route(
            "/api/v1/devices/{id}/gb2022-ops/record-config",
            post(gb2022::save_device_record),
        )
        .route(
            "/api/v1/devices/{id}/gb2022-ops/alarm-config",
            post(gb2022::save_device_alarm),
        )
        .route("/api/v1/channels/{id}/talk", get(talk::status))
        .route("/api/v1/channels/{id}/talk/start", post(talk::start))
        .route("/api/v1/channels/{id}/talk/webrtc", post(talk::offer))
        .route("/api/v1/channels/{id}/talk/renew", post(talk::renew))
        .route("/api/v1/channels/{id}/talk/stop", post(talk::stop))
        .route(
            "/api/v1/channels/{id}/records/query",
            post(record::query_records),
        )
        .route(
            "/api/v1/channels/{id}/playback/start",
            post(record::playback_start),
        )
        .route(
            "/api/v1/channels/{id}/playback/renew",
            post(record::playback_renew),
        )
        .route(
            "/api/v1/channels/{id}/playback/control",
            post(record::playback_control),
        )
        .route(
            "/api/v1/channels/{id}/playback/stop",
            post(record::playback_stop),
        )
        .route("/api/v1/channels/{id}/downloads", post(record::download_start))
        .route("/api/v1/downloads", get(record::download_list))
        .route(
            "/api/v1/downloads/{id}/cancel",
            post(record::download_cancel),
        )
        .route("/api/v1/record-plans", get(cloud_record::list_plans))
        .route(
            "/api/v1/channels/{id}/record-plan",
            post(cloud_record::save_plan),
        )
        .route(
            "/api/v1/record-plans/reconcile",
            post(cloud_record::reconcile),
        )
        .route("/api/v1/cloud-records", get(cloud_record::list_records))
        .route(
            "/api/v1/cloud-records/storage",
            get(cloud_record::storage),
        )
        .route(
            "/api/v1/cloud-records/{id}/file",
            get(cloud_record::serve_file),
        )
        .route(
            "/api/v1/cloud-records/timeline",
            get(ops_tasks::multi_cloud_timeline),
        )
        .route("/api/v1/tasks", get(ops_tasks::list_tasks))
        .route("/api/v1/tasks/batch-ops", post(ops_tasks::run_batch_ops))
        .route("/api/v1/system/storage", get(backup::storage_status))
        .route("/api/v1/system/backup", post(backup::trigger_backup))
        .route(
            "/api/v1/system/backup/verify",
            post(backup::verify_backup_route),
        )
        .route(
            "/api/v1/cloud-records/s3/config",
            get(s3_archive::get_config).post(s3_archive::save_config),
        )
        .route("/api/v1/cloud-records/s3/jobs", get(s3_archive::list_jobs))
        .route("/api/v1/cloud-records/s3/sync", post(s3_archive::sync_now))
        .route(
            "/api/v1/streams/proxies",
            get(stream::list_proxies).post(stream::create_proxy),
        )
        .route(
            "/api/v1/streams/proxies/{id}/update",
            post(stream::update_proxy),
        )
        .route(
            "/api/v1/streams/proxies/{id}/delete",
            post(stream::delete_proxy),
        )
        .route(
            "/api/v1/streams/proxies/{id}/start",
            post(stream::start_proxy),
        )
        .route(
            "/api/v1/streams/proxies/{id}/stop",
            post(stream::stop_proxy),
        )
        .route(
            "/api/v1/streams/push",
            get(stream::list_push).post(stream::create_push),
        )
        .route(
            "/api/v1/streams/push/{id}/update",
            post(stream::update_push),
        )
        .route(
            "/api/v1/streams/push/{id}/reveal",
            post(stream::reveal_push_key),
        )
        .route(
            "/api/v1/streams/push/{id}/rotate",
            post(stream::rotate_push_key),
        )
        .route(
            "/api/v1/streams/push/{id}/delete",
            post(stream::delete_push),
        )
        .route("/api/v1/streams/reconcile", post(stream::reconcile))
        .route(
            "/api/v1/devices/{id}/subscribe-alarm",
            post(alarm::subscribe_alarm),
        )
        .route(
            "/api/v1/devices/{id}/subscribe-position",
            post(alarm::subscribe_position),
        )
        .route("/api/v1/alarms", get(alarm::list_alarms))
        .route("/api/v1/alarms/confirm", post(alarm::confirm_alarms))
        .route("/api/v1/alarms/{id}/snapshot", get(alarm::get_snapshot))
        .route(
            "/api/v1/map/config",
            get(alarm::get_map_config).post(alarm::save_map_config),
        )
        .route("/api/v1/map/convert", get(alarm::convert_coords))
        .route("/api/v1/map/positions", get(alarm::list_positions))
        .route("/api/v1/map/tracks", get(alarm::list_tracks))
        .route("/api/v1/live-sessions", get(live::list).post(live::start))
        .route("/api/v1/live-sessions/{id}/renew", post(live::renew))
        .route("/api/v1/live-sessions/{id}/stop", post(live::stop))
        .route("/api/v1/live-sessions/{id}/revoke", post(live::revoke))
        .route("/api/v1/media/check", post(check_zlm))
        .route("/api/v1/media/transcode-policy", get(transcode::policy))
        .route(
            "/api/v1/media/nodes",
            get(media_pool::list_nodes).post(media_pool::create_node),
        )
        .route("/api/v1/media/nodes/probe", post(media_pool::probe_all_route))
        .route(
            "/api/v1/media/nodes/{id}/update",
            post(media_pool::update_node),
        )
        .route(
            "/api/v1/media/nodes/{id}/delete",
            post(media_pool::delete_node),
        )
        .route(
            "/api/v1/media/nodes/{id}/probe",
            post(media_pool::probe_single),
        )
        .route(
            "/api/v1/media/nodes/{id}/apply-config",
            post(media_pool::apply_config),
        )
        .route("/api/v1/media/resolve", get(media_pool::resolve_route))
        .route("/api/v1/cluster/leases", get(cluster::list_leases))
        .route("/api/v1/cluster/dispatch", post(cluster::dispatch_route))
        .route(
            "/api/v1/cascade/platforms",
            get(cascade::list_platforms).post(cascade::create_platform),
        )
        .route(
            "/api/v1/cascade/platforms/{id}/update",
            post(cascade::update_platform),
        )
        .route(
            "/api/v1/cascade/platforms/{id}/delete",
            post(cascade::delete_platform),
        )
        .route(
            "/api/v1/cascade/platforms/{id}/reconnect",
            post(cascade::reconnect_platform),
        )
        .route(
            "/api/v1/cascade/platforms/{id}/push-catalog",
            post(cascade::push_catalog),
        )
        .route(
            "/api/v1/cascade/platforms/{id}/channels",
            get(cascade::list_platform_channels).post(cascade::save_platform_channels),
        )
        .route(
            "/api/v1/cascade/platforms/{id}/channels/{channel_id}/delete",
            post(cascade::delete_platform_channel),
        )
        .route("/api/v1/cascade/sessions", get(cascade::list_sessions))
        .route(
            "/api/v1/cascade/sessions/{id}/stop",
            post(cascade::stop_session),
        )
        .route("/api/v1/jt808/status", get(jt808_gw::status))
        .route(
            "/api/v1/jt808/terminals",
            get(jt808_gw::list_terminals).post(jt808_gw::create_terminal),
        )
        .route(
            "/api/v1/jt808/terminals/{id}/update",
            post(jt808_gw::update_terminal),
        )
        .route(
            "/api/v1/jt808/terminals/{id}/delete",
            post(jt808_gw::delete_terminal),
        )
        .route(
            "/api/v1/jt808/terminals/{id}/records/query",
            post(jt808_gw::query_records),
        )
        .route(
            "/api/v1/jt808/terminals/{id}/playback/start",
            post(jt808_gw::playback_start),
        )
        .route(
            "/api/v1/jt808/terminals/{id}/playback/control",
            post(jt808_gw::playback_control),
        )
        .route(
            "/api/v1/jt808/terminals/{id}/upload",
            post(jt808_gw::file_upload),
        )
        .route("/api/v1/onvif/discover", post(onvif_gw::discover_route))
        .route(
            "/api/v1/onvif/devices",
            get(onvif_gw::list_devices).post(onvif_gw::enroll_device),
        )
        .route(
            "/api/v1/onvif/devices/{id}/delete",
            post(onvif_gw::delete_device),
        )
        .route(
            "/api/v1/onvif/devices/{id}/sync-time",
            post(onvif_gw::sync_time),
        )
        .route("/api/v1/onvif/devices/{id}/reboot", post(onvif_gw::reboot))
        .route(
            "/api/v1/onvif/devices/{id}/reset",
            post(onvif_gw::factory_reset),
        )
        .route(
            "/api/v1/onvif/channels/{id}/ptz",
            post(onvif_gw::ptz_control),
        )
        .route(
            "/api/v1/onvif/channels/{id}/imaging",
            post(onvif_gw::imaging_control),
        )
        .route(
            "/api/v1/onvif/channels/{id}/replay",
            get(onvif_gw::list_replay),
        )
        .route(
            "/api/v1/vendor/gateways",
            get(vendor_gw::list_gateways).post(vendor_gw::create_gateway),
        )
        .route(
            "/api/v1/vendor/gateways/{id}/delete",
            post(vendor_gw::delete_gateway),
        )
        .route(
            "/api/v1/vendor/gateways/{id}/health",
            get(vendor_gw::gateway_health),
        )
        .route(
            "/api/v1/vendor/gateways/{id}/restart",
            post(vendor_gw::restart_gateway),
        )
        .route(
            "/api/v1/vendor/gateways/{id}/crash-test",
            post(vendor_gw::crash_test_gateway),
        )
        .route(
            "/api/v1/vendor/gateways/{id}/sync",
            post(vendor_gw::sync_gateway),
        )
        .route("/api/v1/vendor/devices", get(vendor_gw::list_devices))
        .route(
            "/api/v1/vendor/channels/{id}/ptz",
            post(vendor_gw::ptz_control),
        )
        .route(
            "/api/v1/vendor/channels/{id}/playback",
            post(vendor_gw::playback_start),
        )
        .route("/api/v1/security/status", get(security::status))
        .route("/api/v1/security/ca/init", post(security::init_ca))
        .route("/api/v1/security/certs/issue", post(security::issue_cert))
        .route(
            "/api/v1/security/devices/{id}/config",
            post(security::update_device_security),
        )
        .route(
            "/api/v1/security/gb35114/challenge",
            post(security::gb35114_challenge),
        )
        .route(
            "/api/v1/security/gb35114/verify",
            post(security::gb35114_verify),
        )
        .route(
            "/api/v1/security/gb35114/vkek",
            post(security::negotiate_vkek),
        )
        .route("/api/v1/security/sgcc-b/sync", post(security::sgcc_b_sync))
        .route(
            "/api/v1/security/sgcc-b/resources",
            get(security::sgcc_b_resources),
        )
        .route(
            "/api/v1/ai/config",
            get(ai_assistant::get_config).post(ai_assistant::set_config),
        )
        .route("/api/v1/ai/chat", post(ai_assistant::chat))
        .route(
            "/api/v1/ai/proposals",
            get(ai_assistant::list_proposals),
        )
        .route(
            "/api/v1/ai/proposals/{id}/confirm",
            post(ai_assistant::confirm_proposal),
        )
        .route(
            "/api/v1/ai/proposals/{id}/reject",
            post(ai_assistant::reject_proposal),
        )
        .route("/api/v1/login", post(auth::login))
        .route("/api/v1/logout", post(logout))
        .route("/api/v1/me/password", post(auth::change_my_password))
        .route("/api/v1/channels", get(channels).post(add_channel))
        .route("/api/v1/channels/{id}/update", post(update_channel))
        .route(
            "/api/v1/channels/{id}/cascade-bindings",
            get(channel_cascade_bindings),
        )
        .route("/api/v1/channels/tree", get(channels_tree))
        .route("/api/v1/sync/state", get(sync_state))
        .route("/api/v1/devices/{id}/catalog", post(sync_catalog))
        .route("/api/v1/devices/{id}/config", post(update_device_config))
        .route("/api/v1/devices/{id}/delete", post(delete_device))
        .route("/api/v1/devices/{id}/info", post(sync_info))
        .route("/api/v1/devices/{id}/subscribe", post(subscribe_catalog))
        .route("/api/v1/devices/batch-config", post(batch_device_config))
        .route("/api/v1/devices/export", get(export_devices_csv))
        .route("/api/v1/devices", get(devices).post(add))
        .layer(middleware::from_fn(
            move |req: axum::extract::Request, next: middleware::Next| {
                let metrics = metrics_for_mw.clone();
                let hosts = allowed_hosts.clone();
                async move {
                    let h = req.headers();
                    let host_ok = hosts.iter().any(|x| x == "*")
                        || h.get("host")
                            .and_then(|v| v.to_str().ok())
                            .is_some_and(|hv| {
                                hosts.iter().any(|allowed| allowed.eq_ignore_ascii_case(hv))
                            });
                    if !host_ok
                        || (req.method() == "POST" && !h.get("x-wvp").is_some_and(|v| v == "1"))
                    {
                        return Err(Code::FORBIDDEN);
                    }
                    let req_id = h
                        .get("x-request-id")
                        .and_then(|v| v.to_str().ok())
                        .filter(|s| !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_graphic()))
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("{:016x}", rand::random::<u64>()));
                    let method = req.method().to_string();
                    let path = req.uri().path().to_owned();
                    metrics.record_http_request();
                    let mut res = next.run(req).await;
                    let status = res.status().as_u16();
                    tracing::info!(
                        request_id = %req_id,
                        method = %method,
                        path = %path,
                        status = status,
                        "http_request"
                    );
                    if let Ok(val) = req_id.parse() {
                        res.headers_mut().insert("x-request-id", val);
                    }
                    res.headers_mut()
                        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
                    Ok(res)
                }
            },
        ))
        .route("/healthz", get(healthz))
        .route("/metrics", get(prometheus_metrics))
        .route("/hooks/zlm/on_stream_changed", post(hook::changed))
        .route("/hooks/zlm/on_play", post(hook::play))
        .route("/hooks/zlm/on_flow_report", post(hook::flow_report))
        .route("/hooks/zlm/on_stream_none_reader", post(hook::none_reader))
        .route("/hooks/zlm/on_publish", post(hook::publish))
        .route("/hooks/zlm/on_record_mp4", post(hook::record_mp4))
        .route("/internal/cluster/forward", post(cluster::forward_handler))
        .with_state(a.clone())
        .merge(compat::router(a))
        .fallback_service(tower_http::services::ServeDir::new("web/dist").not_found_service(
            axum::routing::get(|uri: axum::http::Uri| async move {
                let p = uri.path();
                if p.starts_with("/api/")
                    || p.starts_with("/hooks/")
                    || p.starts_with("/internal/")
                    || p == "/metrics"
                {
                    return axum::response::IntoResponse::into_response(Code::NOT_FOUND);
                }
                match tokio::fs::read("web/dist/index.html").await {
                    Ok(bytes) => axum::response::IntoResponse::into_response((
                        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                        bytes,
                    )),
                    Err(_) => axum::response::IntoResponse::into_response(Code::NOT_FOUND),
                }
            }),
        ))
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    wvp_core::obs::install_redacting_tracing();
    let cli_args: Vec<String> = std::env::args().collect();
    if let Some(cmd) = cli_args.get(1).map(String::as_str) {
        match cmd {
            "--check-zlm" => {
                let health = zlm::check().await;
                println!("{}", serde_json::to_string(&health)?);
                if health.status != "online" {
                    return Err("ZLM check did not pass".into());
                }
                return Ok(());
            }
            "--backup" => {
                let out = cli_args
                    .get(2)
                    .map(std::path::PathBuf::from)
                    .ok_or_else(|| std::io::Error::other("usage: wvp-server --backup <output_path>"))?;
                let db_url = std::env::var("WVP_DATABASE_URL")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "sqlite://data/wvp.db?mode=rwc".into());
                let db = DbPool::connect(&db_url).await?;
                db.init_schema().await?;
                let manifest = if db.is_postgres() {
                    backup::create_pg_logical_backup(&db, &out)
                        .await
                        .map_err(std::io::Error::other)?
                } else {
                    backup::create_sqlite_backup(&db, &out)
                        .await
                        .map_err(std::io::Error::other)?
                };
                println!("{}", serde_json::to_string_pretty(&manifest)?);
                return Ok(());
            }
            "--verify-backup" => {
                let path = cli_args
                    .get(2)
                    .map(std::path::PathBuf::from)
                    .ok_or_else(|| std::io::Error::other("usage: wvp-server --verify-backup <backup_path>"))?;
                let report = backup::verify_and_drill_restore(&path)
                    .await
                    .map_err(std::io::Error::other)?;
                println!("{}", serde_json::to_string_pretty(&report)?);
                if !report.ok {
                    return Err(std::io::Error::other(report.error).into());
                }
                return Ok(());
            }
            "--restore" => {
                let src = cli_args
                    .get(2)
                    .map(std::path::PathBuf::from)
                    .ok_or_else(|| {
                        std::io::Error::other("usage: wvp-server --restore <backup_db> <target_db>")
                    })?;
                let dst = cli_args
                    .get(3)
                    .map(std::path::PathBuf::from)
                    .ok_or_else(|| {
                        std::io::Error::other("usage: wvp-server --restore <backup_db> <target_db>")
                    })?;
                let report = backup::restore_sqlite_backup(&src, &dst)
                    .await
                    .map_err(std::io::Error::other)?;
                println!("{}", serde_json::to_string_pretty(&report)?);
                return Ok(());
            }
            "--check-pg" => {
                let pg_url = cli_args
                    .get(2)
                    .cloned()
                    .or_else(|| std::env::var("WVP_DATABASE_URL").ok())
                    .filter(|s| {
                        let l = s.trim().to_ascii_lowercase();
                        l.starts_with("postgres://") || l.starts_with("postgresql://")
                    })
                    .ok_or_else(|| {
                        std::io::Error::other("usage: wvp-server --check-pg <postgres_url>")
                    })?;
                let report = backup::check_postgres_ready(&pg_url)
                    .await
                    .map_err(std::io::Error::other)?;
                println!("{}", serde_json::to_string_pretty(&report)?);
                return Ok(());
            }
            _ => {}
        }
    }
    let storage_cfg = wvp_storage::parse_storage_config(
        std::env::var("WVP_ENV").ok().as_deref(),
        std::env::var("WVP_DATABASE_URL").ok().as_deref(),
        std::env::var("WVP_SESSION_BACKEND").ok().as_deref(),
    )
    .map_err(std::io::Error::other)?;
    let runtime = runtime_storage(&storage_cfg)
        .await
        .map_err(std::io::Error::other)?;
    std::fs::create_dir_all("data")?;
    let app = match runtime.pg_pool {
        Some(pg) => init_with_db(pg, runtime.redis).await?,
        None => init_with_storage(&storage_cfg.database_url, runtime.redis).await?,
    };
    tracing::info!(
        database = app.db_kind,
        session_backend = app.session_kind,
        "storage initialized"
    );
    let _ = app
        .media
        .migrate_legacy_file(&app.db, std::path::Path::new("data/zlm.json"))
        .await;
    app.cascade.start_all(&app).await;
    app.vendor.start_all(&app.db).await;
    if let Ok(addr_808) = std::env::var("WVP_JT808_LISTEN")
        && !addr_808.trim().is_empty()
    {
        let addr_1078 = std::env::var("WVP_JT1078_LISTEN")
            .unwrap_or_else(|_| "127.0.0.1:10780".into());
        if let Err(e) = app
            .jt808
            .start_listeners(&app, addr_808.trim(), addr_1078.trim())
            .await
        {
            eprintln!("JT/T 808 disabled: {e}");
        }
    }
    let http_listen = http_listen_addr();
    let socket = tokio::net::TcpListener::bind(&http_listen).await?;
    if let Err(e) = sip::start(app.db.clone(), app.presence.clone()).await {
        eprintln!("SIP disabled: {e}")
    }
    tokio::spawn({
        let live = app.live.clone();
        let db = app.db.clone();
        let presence = app.presence.clone();
        async move {
            let media = zlm::Media::load().await;
            let n = live.recover(db, presence, media).await;
            if n > 0 {
                eprintln!("Recovered {n} orphaned live dialog(s)");
            }
        }
    });
    tokio::spawn({
        let cloud = app.cloud_record.clone();
        let db = app.db.clone();
        let live = app.live.clone();
        async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                let _ = db.purge_expired_sessions().await;
                let _ = cloud.reconcile_and_cleanup(&db, &live).await;
                let root = cloud.record_root().await;
                let _ = s3_archive::sync_queue_and_cleanup(&db, &root, false).await;
            }
        }
    });
    tokio::spawn({
        let streams = app.streams.clone();
        let db = app.db.clone();
        async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(15));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                let _ = streams.reconcile(&db).await;
            }
        }
    });
    tokio::spawn({
        let media = app.media.clone();
        let db = app.db.clone();
        let presence = app.presence.clone();
        let live = app.live.clone();
        let ffmpeg = app.ffmpeg.clone();
        async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(15));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                let _ = media.probe_all(&db, &presence, &live).await;
                let _ = ffmpeg.reap_orphan_jobs(&live).await;
            }
        }
    });
    println!("http://{http_listen}");
    let app_shutdown = app.clone();
    axum::serve(socket, router(app))
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            eprintln!("Shutting down Rust WVP gracefully...");
            app_shutdown.vendor.shutdown_all().await;
            app_shutdown.ffmpeg.shutdown_all().await;
            app_shutdown.live.shutdown_all().await;
        })
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[cfg(test)]
mod tests;
