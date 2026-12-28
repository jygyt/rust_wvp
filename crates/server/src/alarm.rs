//! Alarm subscription/ingestion (dedup + ZLM getSnap + record linkage), GPS MobilePosition tracking,
//! WGS-84 <-> GCJ-02 transforms, and offline intranet map tile configuration.
use crate::{App, Code, audit, auth, internal, zlm::Media};
use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, Response, header},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    f64::consts::PI,
    path::{Path as FsPath, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;
use wvp_storage::DbPool;

const A: f64 = 6_378_245.0;
const EE: f64 = 0.006_693_421_622_965_943;

fn out_of_china(lng: f64, lat: f64) -> bool {
    !(72.004..=137.8347).contains(&lng) || !(0.8293..=55.8271).contains(&lat)
}

fn transform_lat(lng: f64, lat: f64) -> f64 {
    let mut ret =
        -100.0 + 2.0 * lng + 3.0 * lat + 0.2 * lat * lat + 0.1 * lng * lat + 0.2 * lng.abs().sqrt();
    ret += (20.0 * (6.0 * lng * PI).sin() + 20.0 * (2.0 * lng * PI).sin()) * 2.0 / 3.0;
    ret += (20.0 * (lat * PI).sin() + 40.0 * (lat / 3.0 * PI).sin()) * 2.0 / 3.0;
    ret += (160.0 * (lat / 12.0 * PI).sin() + 320.0 * (lat * PI / 30.0).sin()) * 2.0 / 3.0;
    ret
}

fn transform_lng(lng: f64, lat: f64) -> f64 {
    let mut ret =
        300.0 + lng + 2.0 * lat + 0.1 * lng * lng + 0.1 * lng * lat + 0.1 * lng.abs().sqrt();
    ret += (20.0 * (6.0 * lng * PI).sin() + 20.0 * (2.0 * lng * PI).sin()) * 2.0 / 3.0;
    ret += (20.0 * (lng * PI).sin() + 40.0 * (lng / 3.0 * PI).sin()) * 2.0 / 3.0;
    ret += (150.0 * (lng / 12.0 * PI).sin() + 300.0 * (lng / 30.0 * PI).sin()) * 2.0 / 3.0;
    ret
}

pub fn wgs84_to_gcj02(wgs_lng: f64, wgs_lat: f64) -> (f64, f64) {
    if out_of_china(wgs_lng, wgs_lat) {
        return (wgs_lng, wgs_lat);
    }
    let d_lat = transform_lat(wgs_lng - 105.0, wgs_lat - 35.0);
    let d_lng = transform_lng(wgs_lng - 105.0, wgs_lat - 35.0);
    let rad_lat = wgs_lat / 180.0 * PI;
    let magic = 1.0 - EE * rad_lat.sin().powi(2);
    let sqrt_magic = magic.sqrt();
    let d_lat = (d_lat * 180.0) / ((A * (1.0 - EE)) / (magic * sqrt_magic) * PI);
    let d_lng = (d_lng * 180.0) / (A / sqrt_magic * rad_lat.cos() * PI);
    (wgs_lng + d_lng, wgs_lat + d_lat)
}

pub fn gcj02_to_wgs84(gcj_lng: f64, gcj_lat: f64) -> (f64, f64) {
    if out_of_china(gcj_lng, gcj_lat) {
        return (gcj_lng, gcj_lat);
    }
    let (mg_lng, mg_lat) = wgs84_to_gcj02(gcj_lng, gcj_lat);
    (gcj_lng * 2.0 - mg_lng, gcj_lat * 2.0 - mg_lat)
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn parse_time_epoch(raw: &str) -> i64 {
    let s = raw.trim();
    if s.is_empty() {
        return now_epoch();
    }
    // Accept ISO-8601 "YYYY-MM-DDTHH:MM:SS" (with optional trailing Z) or "YYYY-MM-DD HH:MM:SS".
    let clean = s.replace(' ', "T");
    let clean = clean.strip_suffix('Z').unwrap_or(&clean);
    let Some((date_s, time_s)) = clean.split_once('T') else {
        return now_epoch();
    };
    let mut dp = date_s.split('-');
    let mut tp = time_s.split(':');
    let (Some(y), Some(m), Some(d)) = (
        dp.next().and_then(|v| v.parse::<i64>().ok()),
        dp.next().and_then(|v| v.parse::<i64>().ok()),
        dp.next().and_then(|v| v.parse::<i64>().ok()),
    ) else {
        return now_epoch();
    };
    let (Some(hh), Some(mm), ss) = (
        tp.next().and_then(|v| v.parse::<i64>().ok()),
        tp.next().and_then(|v| v.parse::<i64>().ok()),
        tp.next()
            .and_then(|v| v.split('.').next())
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0),
    ) else {
        return now_epoch();
    };
    // Howard Hinnant civil-from-days inverse for UTC epoch seconds.
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = y_adj - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400 + hh * 3600 + mm * 60 + ss
}

fn path_within(root: &FsPath, candidate: &FsPath) -> Option<PathBuf> {
    let root_canon = std::fs::canonicalize(root).ok()?;
    let cand_canon = std::fs::canonicalize(candidate).ok()?;
    cand_canon.starts_with(&root_canon).then_some(cand_canon)
}

#[derive(Clone, Debug)]
pub struct AlarmEvent {
    pub device_id: String,
    pub channel_code: String,
    pub alarm_time: String,
    pub alarm_epoch: i64,
    pub alarm_priority: String,
    pub alarm_method: String,
    pub alarm_type: String,
    pub description: String,
    pub longitude: Option<f64>,
    pub latitude: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct PositionEvent {
    pub device_id: String,
    pub channel_code: String,
    pub longitude: f64,
    pub latitude: f64,
    pub speed: f64,
    pub direction: f64,
    pub altitude: f64,
    pub recorded_at: String,
    pub recorded_epoch: i64,
}

struct Inner {
    snap_root: PathBuf,
    events: Option<crate::events::EventBus>,
    #[cfg(test)]
    media_override: Option<Media>,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            snap_root: PathBuf::from("data/snaps"),
            events: None,
            #[cfg(test)]
            media_override: None,
        }
    }
}

#[derive(Default, Clone)]
pub struct AlarmPool(Arc<Mutex<Inner>>);

impl AlarmPool {
    pub async fn attach_events(&self, events: crate::events::EventBus) {
        self.0.lock().await.events = Some(events);
    }
    #[cfg(test)]
    pub async fn configure_for_test(&self, snap_root: PathBuf, media: Media) {
        let mut inner = self.0.lock().await;
        inner.snap_root = snap_root;
        inner.media_override = Some(media);
    }

    #[cfg(test)]
    pub async fn set_snap_root_for_test(&self, snap_root: PathBuf) {
        self.0.lock().await.snap_root = snap_root;
    }

    async fn resolve_media(&self, active_media: Media) -> Media {
        #[cfg(test)]
        {
            if let Some(m) = self.0.lock().await.media_override.clone() {
                return m;
            }
        }
        active_media
    }

    pub async fn ingest_alarm(
        &self,
        db: &DbPool,
        live: &crate::live::Pool,
        ev: AlarmEvent,
    ) -> Option<String> {
        let channel_id: String = if !ev.channel_code.is_empty() {
            wvp_storage::db::query_scalar::<String>(
                "SELECT channel_id FROM channels WHERE device_id=? AND code=? LIMIT 1",
            )
            .bind(&ev.device_id)
            .bind(&ev.channel_code)
            .fetch_optional(db)
            .await
            .ok()
            .flatten()
            .unwrap_or_default()
        } else {
            String::new()
        };
        let alarm_epoch = if ev.alarm_epoch > 0 {
            ev.alarm_epoch
        } else {
            parse_time_epoch(&ev.alarm_time)
        };
        let id = format!("{:016x}", rand::random::<u64>());
        let inserted = wvp_storage::db::query(
            "INSERT OR IGNORE INTO alarms(id,device_id,channel_id,channel_code,alarm_time,alarm_epoch,alarm_priority,alarm_method,alarm_type,description,longitude,latitude,status) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,'pending')",
        )
        .bind(&id)
        .bind(&ev.device_id)
        .bind(&channel_id)
        .bind(&ev.channel_code)
        .bind(&ev.alarm_time)
        .bind(alarm_epoch)
        .bind(&ev.alarm_priority)
        .bind(&ev.alarm_method)
        .bind(&ev.alarm_type)
        .bind(&ev.description)
        .bind(ev.longitude)
        .bind(ev.latitude)
        .execute(db)
        .await
        .ok()?;
        if inserted.rows_affected() == 0 {
            return None;
        }
        if let Some(bus) = self.0.lock().await.events.clone() {
            bus.publish_alarm(&id, &channel_id, &ev);
        }

        // Link nearest overlapping cloud record if available.
        if !channel_id.is_empty()
            && let Ok(Some(rec_id)) = wvp_storage::db::query_scalar::<String>(
                "SELECT id FROM cloud_records WHERE channel_id=? AND start_time <= ? AND (start_time + duration) >= ? ORDER BY ABS(start_time - ?) ASC LIMIT 1",
            )
            .bind(&channel_id)
            .bind(alarm_epoch + 60)
            .bind(alarm_epoch - 60)
            .bind(alarm_epoch)
            .fetch_optional(db)
            .await
        {
            let _ = wvp_storage::db::query("UPDATE alarms SET record_id=? WHERE id=?")
                .bind(rec_id)
                .bind(&id)
                .execute(db)
                .await;
        }

        // Trigger ZLM getSnap on the active stream's actual media node.
        if !channel_id.is_empty()
            && let Some((stream, active_media)) = live.stream_for_channel(&channel_id).await
        {
            let media = self.resolve_media(active_media).await;
            let stream_url = media.local_stream_url(&stream);
            if let Some(bytes) = media.get_snap(&stream_url, 5, 5).await {
                let root = self.0.lock().await.snap_root.clone();
                if tokio::fs::create_dir_all(&root).await.is_ok() {
                    let target = root.join(format!("{id}.jpg"));
                    if tokio::fs::write(&target, &bytes).await.is_ok() {
                        let _ =
                            wvp_storage::db::query("UPDATE alarms SET snapshot_path=? WHERE id=?")
                                .bind(target.to_string_lossy().into_owned())
                                .bind(&id)
                                .execute(db)
                                .await;
                    }
                }
            }
        }
        Some(id)
    }
}

pub async fn ingest_alarm_plain(db: &DbPool, ev: AlarmEvent) -> Option<String> {
    let channel_id: String = if !ev.channel_code.is_empty() {
        wvp_storage::db::query_scalar::<String>(
            "SELECT channel_id FROM channels WHERE device_id=? AND code=? LIMIT 1",
        )
        .bind(&ev.device_id)
        .bind(&ev.channel_code)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
    } else {
        String::new()
    };
    let alarm_epoch = if ev.alarm_epoch > 0 {
        ev.alarm_epoch
    } else {
        parse_time_epoch(&ev.alarm_time)
    };
    let id = format!("{:016x}", rand::random::<u64>());
    let inserted = wvp_storage::db::query(
        "INSERT OR IGNORE INTO alarms(id,device_id,channel_id,channel_code,alarm_time,alarm_epoch,alarm_priority,alarm_method,alarm_type,description,longitude,latitude,status) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,'pending')",
    )
    .bind(&id)
    .bind(&ev.device_id)
    .bind(&channel_id)
    .bind(&ev.channel_code)
    .bind(&ev.alarm_time)
    .bind(alarm_epoch)
    .bind(&ev.alarm_priority)
    .bind(&ev.alarm_method)
    .bind(&ev.alarm_type)
    .bind(&ev.description)
    .bind(ev.longitude)
    .bind(ev.latitude)
    .execute(db)
    .await
    .ok()?;
    (inserted.rows_affected() > 0).then_some(id)
}

pub async fn ingest_position(db: &DbPool, ev: PositionEvent) -> bool {
    if !(-180.0..=180.0).contains(&ev.longitude)
        || !(-90.0..=90.0).contains(&ev.latitude)
        || !ev.longitude.is_finite()
        || !ev.latitude.is_finite()
    {
        return false;
    }
    let channel_id: String = if !ev.channel_code.is_empty() {
        wvp_storage::db::query_scalar::<String>(
            "SELECT channel_id FROM channels WHERE device_id=? AND code=? LIMIT 1",
        )
        .bind(&ev.device_id)
        .bind(&ev.channel_code)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
    } else {
        String::new()
    };
    let (gcj_lng, gcj_lat) = wgs84_to_gcj02(ev.longitude, ev.latitude);
    let epoch = if ev.recorded_epoch > 0 {
        ev.recorded_epoch
    } else {
        parse_time_epoch(&ev.recorded_at)
    };
    wvp_storage::db::query(
        "INSERT INTO mobile_positions(device_id,channel_id,longitude,latitude,gcj_lng,gcj_lat,speed,direction,altitude,recorded_at,recorded_epoch) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(&ev.device_id)
    .bind(channel_id)
    .bind(ev.longitude)
    .bind(ev.latitude)
    .bind(gcj_lng)
    .bind(gcj_lat)
    .bind(ev.speed)
    .bind(ev.direction)
    .bind(ev.altitude)
    .bind(&ev.recorded_at)
    .bind(epoch)
    .execute(db)
    .await
    .is_ok()
}

pub async fn count_pending(
    db: &DbPool,
    visible_all: bool,
    allowed: &std::collections::HashSet<String>,
) -> usize {
    let rows: Vec<(String, String)> =
        wvp_storage::db::query_as("SELECT channel_id,device_id FROM alarms WHERE status='pending'")
            .fetch_all(db)
            .await
            .unwrap_or_default();
    if visible_all {
        return rows.len();
    }
    rows.into_iter()
        .filter(|(ch, _)| !ch.is_empty() && allowed.contains(ch))
        .count()
}

pub async fn subscribe_alarm(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:list", &id).await?;
    auth::authorize(&a, &h, "device:add", &id).await?;
    if a.presence.write().await.request_alarm_subscribe(&id) {
        audit::record(&a.db, &actor, "device.alarm.subscribe", &id, "").await;
        Ok(Code::ACCEPTED)
    } else {
        Err(Code::CONFLICT)
    }
}

#[derive(Deserialize)]
pub struct PositionSubInput {
    #[serde(default = "default_interval")]
    interval: u32,
}
fn default_interval() -> u32 {
    5
}

pub async fn subscribe_position(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<PositionSubInput>>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:list", &id).await?;
    auth::authorize(&a, &h, "device:add", &id).await?;
    let interval = body.map(|b| b.interval).unwrap_or(5).clamp(1, 3600);
    if a.presence
        .write()
        .await
        .request_position_subscribe(&id, interval)
    {
        audit::record(
            &a.db,
            &actor,
            "device.position.subscribe",
            &id,
            &format!("interval={interval}s"),
        )
        .await;
        Ok(Code::ACCEPTED)
    } else {
        Err(Code::CONFLICT)
    }
}

#[derive(Deserialize)]
pub struct AlarmQuery {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    device_id: Option<String>,
    #[serde(default)]
    priority: Option<String>,
    #[serde(default)]
    start: Option<i64>,
    #[serde(default)]
    end: Option<i64>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    page: Option<usize>,
    #[serde(default)]
    page_size: Option<usize>,
}

pub async fn list_alarms(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<AlarmQuery>,
) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let (all_ch, allowed) = auth::allowed_channels_for_action(&a.db, &user, "device:list").await?;
    let paginated = q.page.is_some() || q.page_size.is_some();
    let status_filter = q
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"));
    let kw =
        q.q.as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();

    // When paginating, fetch all matching device/priority/time rows so status breakdown counts &
    // total pagination count are 100% accurate instead of being truncated at 300.
    let sql = if paginated {
        "SELECT al.id,al.device_id,d.name AS device_name,al.channel_id,c.name AS channel_name,al.channel_code,al.alarm_time,al.alarm_epoch,al.alarm_priority,al.alarm_method,al.alarm_type,al.description,al.longitude,al.latitude,al.status,al.confirmed_by,al.confirmed_at,al.snapshot_path,al.record_id,al.created FROM alarms al LEFT JOIN devices d ON d.id=al.device_id LEFT JOIN channels c ON c.channel_id=al.channel_id WHERE (?1 IS NULL OR al.device_id=?1) AND (?2 IS NULL OR al.alarm_priority=?2) AND (?3 IS NULL OR al.alarm_epoch>=?3) AND (?4 IS NULL OR al.alarm_epoch<=?4) ORDER BY al.alarm_epoch DESC, al.id DESC"
    } else {
        "SELECT al.id,al.device_id,d.name AS device_name,al.channel_id,c.name AS channel_name,al.channel_code,al.alarm_time,al.alarm_epoch,al.alarm_priority,al.alarm_method,al.alarm_type,al.description,al.longitude,al.latitude,al.status,al.confirmed_by,al.confirmed_at,al.snapshot_path,al.record_id,al.created FROM alarms al LEFT JOIN devices d ON d.id=al.device_id LEFT JOIN channels c ON c.channel_id=al.channel_id WHERE (?1 IS NULL OR al.device_id=?1) AND (?2 IS NULL OR al.alarm_priority=?2) AND (?3 IS NULL OR al.alarm_epoch>=?3) AND (?4 IS NULL OR al.alarm_epoch<=?4) ORDER BY al.alarm_epoch DESC, al.id DESC LIMIT 300"
    };
    let rows = wvp_storage::db::query(sql)
        .bind(q.device_id.as_deref().filter(|s| !s.is_empty()))
        .bind(q.priority.as_deref().filter(|s| !s.is_empty()))
        .bind(q.start)
        .bind(q.end)
        .fetch_all(&a.db)
        .await
        .map_err(internal)?;

    let mut cnt_all = 0usize;
    let mut cnt_pending = 0usize;
    let mut cnt_confirmed = 0usize;
    let mut cnt_resolved = 0usize;
    let mut out = Vec::new();
    for r in rows {
        let ch: String = r.get("channel_id");
        let dev: String = r.get("device_id");
        if !all_ch && (ch.is_empty() || !allowed.contains(&ch)) {
            let dev_ok: bool = wvp_storage::db::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list' JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND rs.scope IN (?, 'device:' || ?))",
            )
            .bind(&user)
            .bind(&dev)
            .bind(&dev)
            .fetch_one(&a.db)
            .await
            .unwrap_or(false);
            if !dev_ok {
                continue;
            }
        }
        let dev_name = r
            .get::<Option<String>, _>("device_name")
            .unwrap_or_default();
        let ch_name = r
            .get::<Option<String>, _>("channel_name")
            .unwrap_or_default();
        let ch_code: String = r.get("channel_code");
        let desc: String = r.get("description");
        let alarm_type: String = r.get("alarm_type");
        if !kw.is_empty()
            && !dev.to_ascii_lowercase().contains(&kw)
            && !dev_name.to_ascii_lowercase().contains(&kw)
            && !ch_name.to_ascii_lowercase().contains(&kw)
            && !ch_code.to_ascii_lowercase().contains(&kw)
            && !desc.to_ascii_lowercase().contains(&kw)
            && !alarm_type.to_ascii_lowercase().contains(&kw)
        {
            continue;
        }
        let st: String = r.get("status");
        cnt_all += 1;
        match st.as_str() {
            "pending" => cnt_pending += 1,
            "confirmed" => cnt_confirmed += 1,
            "resolved" => cnt_resolved += 1,
            _ => {}
        }
        if let Some(sf) = status_filter
            && st != sf
        {
            continue;
        }
        let snap: String = r.get("snapshot_path");
        out.push(json!({
            "id": r.get::<String, _>("id"),
            "device_id": dev,
            "device_name": dev_name,
            "channel_id": ch,
            "channel_name": ch_name,
            "channel_code": ch_code,
            "alarm_time": r.get::<String, _>("alarm_time"),
            "alarm_epoch": r.get::<i64, _>("alarm_epoch"),
            "alarm_priority": r.get::<String, _>("alarm_priority"),
            "alarm_method": r.get::<String, _>("alarm_method"),
            "alarm_type": alarm_type,
            "description": desc,
            "longitude": r.get::<Option<f64>, _>("longitude"),
            "latitude": r.get::<Option<f64>, _>("latitude"),
            "status": st,
            "confirmed_by": r.get::<String, _>("confirmed_by"),
            "confirmed_at": r.get::<Option<i64>, _>("confirmed_at"),
            "has_snapshot": !snap.is_empty(),
            "record_id": r.get::<String, _>("record_id"),
            "created": r.get::<String, _>("created"),
        }));
    }
    if paginated {
        let total = out.len();
        let page_size = q.page_size.unwrap_or(50).clamp(1, 200);
        let page = q.page.unwrap_or(1).max(1);
        let start = (page - 1).saturating_mul(page_size).min(total);
        let end = (start + page_size).min(total);
        let slice = out.drain(start..end).collect::<Vec<_>>();
        return Ok(Json(json!({
            "items": slice,
            "total": total,
            "page": page,
            "page_size": page_size,
            "counts": {
                "all": cnt_all,
                "pending": cnt_pending,
                "confirmed": cnt_confirmed,
                "resolved": cnt_resolved,
            }
        })));
    }
    Ok(Json(Value::Array(out)))
}

#[derive(Deserialize)]
pub struct ConfirmInput {
    ids: Vec<String>,
    #[serde(default = "default_confirmed")]
    status: String,
}
fn default_confirmed() -> String {
    "confirmed".into()
}

pub async fn confirm_alarms(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<ConfirmInput>,
) -> Result<Json<Value>, Code> {
    if p.ids.is_empty() || p.ids.len() > 200 {
        return Err(Code::BAD_REQUEST);
    }
    let next_status = match p.status.as_str() {
        "confirmed" => "confirmed",
        "resolved" => "resolved",
        _ => return Err(Code::BAD_REQUEST),
    };
    let mut actor = String::new();
    for id in &p.ids {
        let row: Option<(String, String)> =
            wvp_storage::db::query_as("SELECT device_id,channel_id FROM alarms WHERE id=?")
                .bind(id)
                .fetch_optional(&a.db)
                .await
                .map_err(internal)?;
        let Some((dev, ch)) = row else {
            return Err(Code::NOT_FOUND);
        };
        let scope = if ch.is_empty() {
            dev.as_str()
        } else {
            ch.as_str()
        };
        actor = auth::authorize(&a, &h, "device:add", scope).await?;
    }
    let now = now_epoch();
    let mut updated = 0u64;
    for id in &p.ids {
        let res = wvp_storage::db::query(
            "UPDATE alarms SET status=?,confirmed_by=?,confirmed_at=? WHERE id=?",
        )
        .bind(next_status)
        .bind(&actor)
        .bind(now)
        .bind(id)
        .execute(&a.db)
        .await
        .map_err(internal)?;
        updated += res.rows_affected();
    }
    audit::record(
        &a.db,
        &actor,
        if next_status == "resolved" {
            "alarm.resolve"
        } else {
            "alarm.confirm"
        },
        &format!("count={updated}"),
        &p.ids.join(","),
    )
    .await;
    Ok(Json(json!({"updated": updated, "status": next_status})))
}

pub async fn get_snapshot(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response<Body>, Code> {
    let row: Option<(String, String, String)> = wvp_storage::db::query_as(
        "SELECT device_id,channel_id,snapshot_path FROM alarms WHERE id=?",
    )
    .bind(&id)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?;
    let Some((dev, ch, snap_path)) = row else {
        return Err(Code::NOT_FOUND);
    };
    let scope = if ch.is_empty() {
        dev.as_str()
    } else {
        ch.as_str()
    };
    auth::authorize(&a, &h, "device:list", scope).await?;
    if snap_path.is_empty() {
        return Err(Code::NOT_FOUND);
    }
    let root = a.alarms.0.lock().await.snap_root.clone();
    let safe = path_within(&root, FsPath::new(&snap_path)).ok_or(Code::NOT_FOUND)?;
    let bytes = tokio::fs::read(&safe).await.map_err(|_| Code::NOT_FOUND)?;
    Response::builder()
        .status(Code::OK)
        .header(header::CONTENT_TYPE, "image/jpeg")
        .header(header::CONTENT_LENGTH, bytes.len().to_string())
        .body(Body::from(bytes))
        .map_err(internal)
}

fn valid_tile_url(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return true;
    }
    if s.len() > 512 || s.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    s.starts_with('/') || s.starts_with("http://") || s.starts_with("https://")
}

pub async fn get_map_config(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let row = wvp_storage::db::query(
        "SELECT tile_url,coord_system,center_lng,center_lat,zoom FROM map_config WHERE id=1",
    )
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?;
    Ok(Json(match row {
        Some(r) => json!({
            "tile_url": r.get::<String, _>("tile_url"),
            "coord_system": r.get::<String, _>("coord_system"),
            "center_lng": r.get::<f64, _>("center_lng"),
            "center_lat": r.get::<f64, _>("center_lat"),
            "zoom": r.get::<i64, _>("zoom"),
        }),
        None => json!({
            "tile_url": "",
            "coord_system": "gcj02",
            "center_lng": 116.397428,
            "center_lat": 39.90923,
            "zoom": 12,
        }),
    }))
}

#[derive(Deserialize)]
pub struct MapConfigInput {
    #[serde(default)]
    tile_url: String,
    #[serde(default = "default_coord")]
    coord_system: String,
    #[serde(default = "default_lng")]
    center_lng: f64,
    #[serde(default = "default_lat")]
    center_lat: f64,
    #[serde(default = "default_zoom")]
    zoom: i64,
}
fn default_coord() -> String {
    "gcj02".into()
}
fn default_lng() -> f64 {
    116.397_428
}
fn default_lat() -> f64 {
    39.909_23
}
fn default_zoom() -> i64 {
    12
}

pub async fn save_map_config(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<MapConfigInput>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let coord = match p.coord_system.as_str() {
        "wgs84" => "wgs84",
        "gcj02" => "gcj02",
        _ => return Err(Code::BAD_REQUEST),
    };
    if !valid_tile_url(&p.tile_url)
        || !(-180.0..=180.0).contains(&p.center_lng)
        || !(-90.0..=90.0).contains(&p.center_lat)
        || !(1..=20).contains(&p.zoom)
    {
        return Err(Code::BAD_REQUEST);
    }
    wvp_storage::db::query(
        "INSERT INTO map_config(id,tile_url,coord_system,center_lng,center_lat,zoom) VALUES(1,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET tile_url=excluded.tile_url,coord_system=excluded.coord_system,center_lng=excluded.center_lng,center_lat=excluded.center_lat,zoom=excluded.zoom,updated=CURRENT_TIMESTAMP",
    )
    .bind(p.tile_url.trim())
    .bind(coord)
    .bind(p.center_lng)
    .bind(p.center_lat)
    .bind(p.zoom)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(&a.db, &actor, "map.config.save", "map", coord).await;
    Ok(Code::OK)
}

#[derive(Deserialize)]
pub struct ConvertQuery {
    lng: f64,
    lat: f64,
    #[serde(default = "default_wgs")]
    from: String,
    #[serde(default = "default_coord")]
    to: String,
}
fn default_wgs() -> String {
    "wgs84".into()
}

pub async fn convert_coords(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<ConvertQuery>,
) -> Result<Json<Value>, Code> {
    auth::has_any_role_with_action(&a, &h, "device:list").await?;
    if !(-180.0..=180.0).contains(&q.lng) || !(-90.0..=90.0).contains(&q.lat) {
        return Err(Code::BAD_REQUEST);
    }
    let (lng, lat) = match (q.from.as_str(), q.to.as_str()) {
        ("wgs84", "gcj02") => wgs84_to_gcj02(q.lng, q.lat),
        ("gcj02", "wgs84") => gcj02_to_wgs84(q.lng, q.lat),
        ("wgs84", "wgs84") | ("gcj02", "gcj02") => (q.lng, q.lat),
        _ => return Err(Code::BAD_REQUEST),
    };
    Ok(Json(json!({"lng": lng, "lat": lat, "system": q.to})))
}

pub async fn list_positions(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let rows = wvp_storage::db::query(
        "SELECT d.id,d.name,p.longitude,p.latitude,p.gcj_lng,p.gcj_lat,p.speed,p.direction,p.altitude,p.recorded_at,p.recorded_epoch FROM devices d JOIN mobile_positions p ON p.id=(SELECT MAX(id) FROM mobile_positions WHERE device_id=d.id) WHERE d.source_type IN ('gb28181','jt808') AND EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list' JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND (rs.scope IN ('*', d.id, 'device:' || d.id) OR EXISTS(SELECT 1 FROM channels c WHERE c.device_id=d.id AND c.channel_id=rs.scope))) ORDER BY p.recorded_epoch DESC",
    )
    .bind(&user)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let state = a.presence.read().await;
    let mut latest = HashMap::new();
    let mut out = Vec::new();
    for r in rows {
        let dev_id: String = r.get("id");
        if latest.insert(dev_id.clone(), ()).is_some() {
            continue;
        }
        out.push(json!({
            "device_id": dev_id,
            "device_name": r.get::<String, _>("name"),
            "status": state.status(&dev_id),
            "longitude": r.get::<f64, _>("longitude"),
            "latitude": r.get::<f64, _>("latitude"),
            "gcj_lng": r.get::<f64, _>("gcj_lng"),
            "gcj_lat": r.get::<f64, _>("gcj_lat"),
            "speed": r.get::<f64, _>("speed"),
            "direction": r.get::<f64, _>("direction"),
            "altitude": r.get::<f64, _>("altitude"),
            "recorded_at": r.get::<String, _>("recorded_at"),
            "recorded_epoch": r.get::<i64, _>("recorded_epoch"),
        }));
    }
    Ok(Json(Value::Array(out)))
}

#[derive(Deserialize)]
pub struct TrackQuery {
    device_id: String,
    #[serde(default)]
    start: Option<i64>,
    #[serde(default)]
    end: Option<i64>,
}

pub async fn list_tracks(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<TrackQuery>,
) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "device:list", &q.device_id).await?;
    let rows = wvp_storage::db::query(
        "SELECT longitude,latitude,gcj_lng,gcj_lat,speed,direction,altitude,recorded_at,recorded_epoch FROM mobile_positions WHERE device_id=?1 AND (?2 IS NULL OR recorded_epoch>=?2) AND (?3 IS NULL OR recorded_epoch<=?3) ORDER BY recorded_epoch ASC, id ASC LIMIT 2000",
    )
    .bind(&q.device_id)
    .bind(q.start)
    .bind(q.end)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    Ok(Json(Value::Array(
        rows.into_iter()
            .map(|r| {
                json!({
                    "longitude": r.get::<f64, _>("longitude"),
                    "latitude": r.get::<f64, _>("latitude"),
                    "gcj_lng": r.get::<f64, _>("gcj_lng"),
                    "gcj_lat": r.get::<f64, _>("gcj_lat"),
                    "speed": r.get::<f64, _>("speed"),
                    "direction": r.get::<f64, _>("direction"),
                    "altitude": r.get::<f64, _>("altitude"),
                    "recorded_at": r.get::<String, _>("recorded_at"),
                    "recorded_epoch": r.get::<i64, _>("recorded_epoch"),
                })
            })
            .collect(),
    )))
}
