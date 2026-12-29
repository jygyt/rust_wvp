//! Cloud MP4 recording plans, ZLM on_record_mp4 indexing, disk watermark alerting, tiered cleanup, and Range serving.
use crate::{App, Code, audit, auth, internal, live::Profile, zlm::Media};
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
    path::{Path as FsPath, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::Mutex;
use wvp_storage::DbPool;

const DEFAULT_WATERMARK_BYTES: u64 = 10 * 1024 * 1024 * 1024; // 10 GiB default soft watermark

#[derive(Clone)]
struct ActiveRecording {
    binding_refresh: i64,
    since: i64,
    stream: String,
    profile: Profile,
    media: Media,
}

#[derive(Default)]
struct PlanUpdate {
    started: bool,
    stopped: bool,
    failed: bool,
}

struct Inner {
    record_root: PathBuf,
    zlm_prefix: Option<String>,
    tz_offset_min: i32,
    watermark_bytes: u64,
    active: HashMap<String, ActiveRecording>,
    last_cleanup: Option<i64>,
    cleanup_failed: Option<usize>,
}

fn default_tz_offset_min() -> i32 {
    if let Ok(raw) = std::env::var("WVP_TZ_OFFSET_MIN")
        && let Ok(v) = raw.trim().parse::<i32>()
    {
        return v.clamp(-720, 840);
    }
    if let Ok(tz) = std::env::var("TZ") {
        let low = tz.trim().to_ascii_lowercase();
        if low == "utc" || low == "gmt" || low == "etc/utc" {
            return 0;
        }
    }
    480 // Default Asia/Shanghai (UTC+8)
}

impl Default for Inner {
    fn default() -> Self {
        let record_root = std::env::var("WVP_RECORD_ROOT")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("data/records"));
        let zlm_prefix = std::env::var("WVP_ZLM_RECORD_PREFIX")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_owned())
            .filter(|s| !s.is_empty());
        Self {
            record_root,
            zlm_prefix,
            tz_offset_min: default_tz_offset_min(),
            watermark_bytes: DEFAULT_WATERMARK_BYTES,
            active: HashMap::new(),
            last_cleanup: None,
            cleanup_failed: None,
        }
    }
}

#[derive(Default, Clone)]
pub struct CloudRecordPool(Arc<Mutex<Inner>>, Arc<Mutex<()>>);

pub(crate) fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

const SEGMENT_GRACE: i64 = 900;

fn stale_segment(now: i64, since: Option<i64>, end: Option<i64>) -> bool {
    since.is_some_and(|start| now.saturating_sub(start.max(end.unwrap_or(start))) > SEGMENT_GRACE)
}

fn disk_snapshot(total: u64, available: u64) -> Value {
    if total == 0 || available > total {
        return json!({"status":"unknown"});
    }
    let status = if available <= total / 20 {
        "critical"
    } else if available <= total / 10 {
        "warning"
    } else {
        "ok"
    };
    json!({"status":status,"total_bytes":total,"available_bytes":available})
}

async fn probe_disk(root: PathBuf) -> Value {
    // A stalled network mount must not exhaust the blocking thread pool.
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let Ok(permit) = SLOTS.try_acquire() else {
        return json!({"status":"unknown"});
    };
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if !root.is_dir() {
            return None;
        }
        let stats = fs2::statvfs(&root).ok()?;
        Some(disk_snapshot(stats.total_space(), stats.available_space()))
    });
    match tokio::time::timeout(std::time::Duration::from_secs(2), task).await {
        Ok(Ok(Some(value))) => value,
        _ => json!({"status":"unknown"}),
    }
}

fn parse_hhmm(raw: &str) -> Option<u16> {
    let (h, m) = raw.trim().split_once(':')?;
    let h: u16 = h.parse().ok()?;
    let m: u16 = m.parse().ok()?;
    if h < 24 && m < 60 {
        Some(h * 60 + m)
    } else {
        None
    }
}

pub fn current_local_hhmm(tz_offset_min: i32) -> u16 {
    local_minute(now_epoch(), tz_offset_min)
}

fn local_minute(epoch: i64, offset: i32) -> u16 {
    (epoch
        .div_euclid(60)
        .saturating_add(i64::from(offset))
        .rem_euclid(1440)) as u16
}

pub fn in_window(now_hhmm: u16, start: &str, end: &str) -> bool {
    let Some(s) = parse_hhmm(start) else {
        return false;
    };
    let Some(e) = parse_hhmm(end) else {
        return false;
    };
    if s <= e {
        now_hhmm >= s && now_hhmm <= e
    } else {
        now_hhmm >= s || now_hhmm <= e
    }
}

fn parse_profile(s: &str) -> Profile {
    if s == "sub" {
        Profile::Sub
    } else {
        Profile::Main
    }
}

fn pin_reason(channel_id: &str) -> String {
    format!("record:{channel_id}")
}

fn path_within(root: &FsPath, candidate: &FsPath) -> Option<PathBuf> {
    let root_canon = std::fs::canonicalize(root).ok()?;
    let cand_canon = std::fs::canonicalize(candidate).ok()?;
    if cand_canon.starts_with(&root_canon) {
        Some(cand_canon)
    } else {
        None
    }
}

/// Resolves a ZLM-reported MP4 `file_path` safely inside `root`.
/// Handles cross-container bind-mount path differences (e.g. ZLM reports
/// `/opt/media/bin/www/record/...` while wvp-server mounts the volume at `/app/records`).
pub fn resolve_record_path(
    root: &FsPath,
    raw_path: &str,
    zlm_prefix: Option<&str>,
) -> Option<PathBuf> {
    if let Some(direct) = path_within(root, FsPath::new(raw_path)) {
        return Some(direct);
    }
    let normalized = raw_path.replace('\\', "/");
    let mut prefixes: Vec<&str> = Vec::with_capacity(4);
    if let Some(p) = zlm_prefix
        && !p.is_empty()
    {
        prefixes.push(p);
    }
    prefixes.push("/opt/media/bin/www/record");
    prefixes.push("/opt/media/www/record");
    for prefix in prefixes {
        let p = prefix.trim_end_matches('/');
        if !p.is_empty()
            && let Some(rest) = normalized.strip_prefix(p).and_then(|r| r.strip_prefix('/'))
        {
            let rel = rest.trim_start_matches('/');
            if !rel.is_empty() && !rel.contains("..") {
                let candidate = root.join(rel);
                if let Some(safe) = path_within(root, &candidate) {
                    return Some(safe);
                }
            }
        }
    }
    None
}

async fn remove_clip(
    db: &DbPool,
    root: &FsPath,
    prefix: Option<&str>,
    id: &str,
    path: &str,
) -> Result<bool, Code> {
    let Some(file) = resolve_record_path(root, path, prefix) else {
        tracing::warn!(id, "recording path unavailable, keeping index");
        return Ok(false);
    };
    // Roll back the claim on filesystem failure. A retained local copy shares
    // its index with the remote object and must never delete that index.
    let mut tx = db.begin().await.map_err(internal)?;
    let copy = wvp_storage::db::query(
        "UPDATE cloud_records SET local_copy=0,file_path='' WHERE id=? AND file_path=? AND storage_kind='s3' AND local_copy=1"
    ).bind(id).bind(path).execute(&mut tx).await.map_err(internal)?;
    if copy.rows_affected() == 0 {
        let claimed = wvp_storage::db::query(
            "DELETE FROM cloud_records WHERE id=? AND file_path=?
             AND storage_kind='local' AND archive_status='local'",
        )
        .bind(id)
        .bind(path)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
        if claimed.rows_affected() != 1 {
            return Ok(false);
        }
    }
    if let Err(err) = tokio::fs::remove_file(file).await {
        tracing::warn!(id,%err,"recording deletion failed, keeping index");
        return Ok(false);
    }
    tx.commit().await.map_err(internal)?;
    Ok(true)
}

fn parse_range_header(raw: &str, total: u64) -> Option<(u64, u64)> {
    let spec = raw.trim().strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (s, e) = first.split_once('-')?;
    if total == 0 {
        return None;
    }
    if s.is_empty() {
        let suffix: u64 = e.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        Some((start, total - 1))
    } else {
        let start: u64 = s.parse().ok()?;
        if start >= total {
            return None;
        }
        let end = if e.is_empty() {
            total - 1
        } else {
            e.parse::<u64>().ok()?.min(total - 1)
        };
        (start <= end).then_some((start, end))
    }
}

pub struct Mp4File<'a> {
    pub node: &'a str,
    pub stream: &'a str,
    pub file_name: &'a str,
    pub file_path: &'a str,
    pub file_size: i64,
    pub start_time: i64,
    pub duration: i64,
    pub record_tag: &'a str,
    pub storage_type: &'a str,
    pub s3_endpoint: &'a str,
    pub s3_public_endpoint: &'a str,
    pub s3_bucket: &'a str,
    pub s3_region: &'a str,
    pub s3_object_key: &'a str,
}

// ZLM may finish a multipart upload after the live session has already disappeared.
async fn bind_record_stream(
    db: &DbPool,
    node: &str,
    stream: &str,
    channel: &str,
) -> Result<(), Code> {
    wvp_storage::db::query(
        "INSERT INTO record_stream_bindings(node_id,stream_id,channel_id,expires_at) VALUES(?,?,?,?)
         ON CONFLICT(node_id,stream_id) DO UPDATE SET channel_id=excluded.channel_id, expires_at=excluded.expires_at"
    ).bind(node).bind(stream).bind(channel).bind(now_epoch()+86400)
      .execute(db).await.map_err(internal)?;
    Ok(())
}

impl CloudRecordPool {
    pub async fn record_root(&self) -> PathBuf {
        self.0.lock().await.record_root.clone()
    }

    pub async fn sessions_for_node(&self, node_id: &str) -> Vec<Value> {
        if node_id.is_empty() {
            return Vec::new();
        }
        let inner = self.0.lock().await;
        inner
            .active
            .iter()
            .filter(|(_, active)| active.media.node_id() == node_id)
            .map(|(ch, active)| {
                json!({
                    "kind": "cloud_record",
                    "channel_id": ch,
                    "stream_id": active.stream,
                    "profile": active.profile.as_str(),
                    "status": "recording",
                })
            })
            .collect()
    }

    #[cfg(test)]
    pub async fn configure_for_test(&self, record_root: PathBuf, watermark_bytes: u64) {
        let mut inner = self.0.lock().await;
        inner.record_root = record_root;
        inner.watermark_bytes = watermark_bytes;
    }

    pub async fn ingest_mp4(
        &self,
        db: &DbPool,
        live: &crate::live::Pool,
        file: Mp4File<'_>,
    ) -> Result<(), Code> {
        if file.file_name.trim().is_empty() {
            return Err(Code::BAD_REQUEST);
        }
        let mut channel_id = wvp_storage::db::query_scalar::<String>(
            "SELECT channel_id FROM record_stream_bindings WHERE (node_id=? OR node_id='') AND stream_id=? AND expires_at>? ORDER BY node_id DESC LIMIT 1"
        ).bind(file.node).bind(file.stream).bind(now_epoch()).fetch_optional(db).await.map_err(internal)?;
        if channel_id.is_none() {
            channel_id = live.channel_for_node_stream(file.node, file.stream).await;
        }
        if channel_id.is_none() {
            let inner = self.0.lock().await;
            channel_id = inner
                .active
                .iter()
                .find(|(_, active)| {
                    active.stream == file.stream
                        && (active.media.node_id().is_empty()
                            || active.media.node_id() == file.node)
                })
                .map(|(ch, _)| ch.clone());
        }
        if channel_id.is_none() {
            channel_id = wvp_storage::db::query_scalar::<String>(
                "SELECT channel_id FROM active_dialogs WHERE stream_id=? AND (zlm_node=? OR zlm_node='') LIMIT 1",
            )
            .bind(file.stream)
            .bind(file.node)
            .fetch_optional(db)
            .await
            .map_err(internal)?;
        }
        if channel_id.is_none() {
            channel_id = wvp_storage::db::query_scalar::<String>(
                "SELECT channel_id FROM stream_proxies WHERE stream_id=? AND (zlm_node=? OR zlm_node='') LIMIT 1",
            )
            .bind(file.stream)
            .bind(file.node)
            .fetch_optional(db)
            .await
            .map_err(internal)?;
        }
        let Some(channel_id) = channel_id else {
            let known: bool = wvp_storage::db::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM cloud_records WHERE stream_id=? AND file_name=?)",
            )
            .bind(file.stream)
            .bind(file.file_name)
            .fetch_one(db)
            .await
            .map_err(internal)?;
            return if known {
                Ok(())
            } else {
                Err(Code::SERVICE_UNAVAILABLE)
            };
        };
        let id = format!("{:016x}", rand::random::<u64>());
        let clean_tag: String = file
            .record_tag
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(128)
            .collect();
        if file.storage_type.eq_ignore_ascii_case("s3") {
            let Some(clean_key) = crate::s3_archive::clean_object_key(file.s3_object_key) else {
                tracing::warn!(
                    node = %file.node,
                    stream = %file.stream,
                    key = %file.s3_object_key,
                    "rejecting ZLM S3 hook with invalid object_key"
                );
                return Err(Code::BAD_REQUEST);
            };
            let matched = match crate::s3_archive::match_registered_target(
                db,
                file.s3_endpoint,
                file.s3_public_endpoint,
                file.s3_bucket,
            )
            .await
            {
                Ok(Some(storage_id)) => storage_id,
                Ok(None) => {
                    tracing::warn!(
                        node = %file.node,
                        stream = %file.stream,
                        endpoint = %file.s3_endpoint,
                        bucket = %file.s3_bucket,
                        region = %file.s3_region,
                        "rejecting ZLM S3 hook for unregistered or disabled s3 target"
                    );
                    return Err(Code::BAD_REQUEST);
                }
                Err(code) => return Err(code),
            };
            let result = wvp_storage::db::query(
                "INSERT INTO cloud_records(id,channel_id,stream_id,file_name,file_path,file_size,start_time,duration,storage_kind,storage_id,object_key,archive_status,record_tag) \
                 VALUES(?,?,?,?,?,?,?,?,'s3',?,?,'archived',?) ON CONFLICT(stream_id,file_name) DO NOTHING",
            )
            .bind(&id)
            .bind(&channel_id)
            .bind(file.stream)
            .bind(file.file_name)
            .bind(file.file_path)
            .bind(file.file_size.max(0))
            .bind(file.start_time)
            .bind(file.duration.max(0))
            .bind(&matched)
            .bind(&clean_key)
            .bind(&clean_tag)
            .execute(db)
            .await;
            return result.map(|_| ()).map_err(internal);
        }
        {
            let mut tx = db.begin().await.map_err(internal)?;
            let inserted = wvp_storage::db::query(
                "INSERT INTO cloud_records(id,channel_id,stream_id,file_name,file_path,file_size,start_time,duration,storage_kind,record_tag) \
                 VALUES(?,?,?,?,?,?,?,?,'local',?) ON CONFLICT(stream_id,file_name) DO NOTHING",
            )
            .bind(&id)
            .bind(&channel_id)
            .bind(file.stream)
            .bind(file.file_name)
            .bind(file.file_path)
            .bind(file.file_size.max(0))
            .bind(file.start_time)
            .bind(file.duration.max(0))
            .bind(&clean_tag)
            .execute(&mut tx)
            .await
            .map_err(internal)?;
            if inserted.rows_affected() == 1 {
                crate::s3_archive::enqueue_record(&mut tx, &id, &channel_id, file.file_name)
                    .await?;
            }
            tx.commit().await.map_err(internal)
        }
    }

    pub async fn recording_health(
        &self,
        db: &DbPool,
        all: bool,
        allowed: &std::collections::HashSet<String>,
        limit: usize,
    ) -> Result<Value, Code> {
        let now = now_epoch();
        let (minute, starts) = {
            let inner = self.0.lock().await;
            (
                local_minute(now, inner.tz_offset_min),
                inner
                    .active
                    .iter()
                    .map(|(id, rec)| (id.clone(), rec.since))
                    .collect::<HashMap<_, _>>(),
            )
        };
        // One indexed lookup per enabled plan in a single database round trip.
        let rows=wvp_storage::db::query(
            "SELECT p.channel_id,p.window_start,p.window_end,p.recording,COALESCE(c.name,p.channel_id) AS name,
             (SELECT r.start_time+r.duration FROM cloud_records r WHERE r.channel_id=p.channel_id
              AND r.duration>0 AND r.file_size>0 AND r.start_time<=? ORDER BY r.start_time DESC LIMIT 1) AS last_end
             FROM record_plans p LEFT JOIN channels c ON c.channel_id=p.channel_id
             WHERE p.enabled=1 ORDER BY p.channel_id",
        ).bind(now).fetch_all(db).await.map_err(internal)?;
        let (mut enabled, mut due, mut active, mut missing, mut stale) = (0, 0, 0, 0, 0);
        let mut issues = Vec::new();
        for row in rows {
            let id: String = row.get("channel_id");
            if !all && !allowed.contains(&id) {
                continue;
            }
            enabled += 1;
            if !in_window(
                minute,
                &row.get::<String, _>("window_start"),
                &row.get::<String, _>("window_end"),
            ) {
                continue;
            }
            due += 1;
            let end = row
                .get::<Option<i64>, _>("last_end")
                .filter(|end| *end <= now + 60);
            let reason = if row.get::<i64, _>("recording") == 0 {
                missing += 1;
                "not_recording"
            } else {
                active += 1;
                if !stale_segment(now, starts.get(&id).copied(), end) {
                    continue;
                }
                stale += 1;
                "segment_timeout"
            };
            if issues.len() < limit {
                issues.push(json!({"channel_id":id,"name":row.get::<String,_>("name"),"reason":reason,"last_end":end}));
            }
        }
        Ok(
            json!({"enabled_plans":enabled,"due":due,"active":active,"missing":missing+stale,"not_recording":missing,"stale":stale,"missing_channels":issues}),
        )
    }

    pub async fn storage_summary(&self, db: &DbPool) -> Result<Value, Code> {
        let (watermark, last_cleanup, cleanup_failed, root) = {
            let inner = self.0.lock().await;
            (
                inner.watermark_bytes,
                inner.last_cleanup,
                inner.cleanup_failed,
                inner.record_root.clone(),
            )
        };
        let row = wvp_storage::db::query(
            "SELECT CAST(COALESCE(SUM(file_size),0) AS BIGINT) AS total, COUNT(*) AS cnt FROM cloud_records WHERE storage_kind='local' OR local_copy=1",
        )
        .fetch_one(db)
        .await;
        let (total_bytes, count) = match row {
            Ok(r) => (
                r.get::<i64, _>("total").max(0) as u64,
                r.get::<i64, _>("cnt").max(0) as u64,
            ),
            Err(err) => return Err(internal(err)),
        };
        let hook_row = wvp_storage::db::query(
            "SELECT CAST(COALESCE(SUM(CASE WHEN retry_at>0 THEN 1 ELSE 0 END),0) AS BIGINT) AS retrying,
                    CAST(COALESCE(SUM(CASE WHEN retry_at=0 THEN 1 ELSE 0 END),0) AS BIGINT) AS manual
             FROM pending_record_hooks",
        )
        .fetch_one(db)
        .await
        .map_err(internal)?;
        let pending_record_hooks = hook_row.get::<i64, _>("retrying").max(0) as u64;
        let manual_recovery_hooks = hook_row.get::<i64, _>("manual").max(0) as u64;
        let usage_percent = if watermark == 0 {
            0.0
        } else {
            ((total_bytes as f64 / watermark as f64) * 100.0).min(100.0)
        };
        let alert = watermark > 0 && total_bytes >= watermark;
        Ok(json!({
            "total_bytes": total_bytes,
            "watermark_bytes": watermark,
            "usage_percent": (usage_percent * 10.0).round() / 10.0,
            "alert": alert,
            "record_count": count,
            "pending_record_hooks": pending_record_hooks,
            "manual_recovery_hooks": manual_recovery_hooks,
            "last_cleanup": last_cleanup,
            "cleanup_failed":cleanup_failed,
            "disk":probe_disk(root).await,
        }))
    }

    async fn apply_plan(&self, app: &App, channel: &str, desired: Option<Profile>) -> PlanUpdate {
        let mut update = PlanUpdate::default();
        let reason = pin_reason(channel);
        let current = self.0.lock().await.active.get(channel).cloned();
        if let Some(active) = current {
            let attached = app
                .live
                .recording_attached(channel, active.profile, &active.stream, &reason)
                .await;
            if !attached || desired != Some(active.profile) || active.binding_refresh <= now_epoch()
            {
                if bind_record_stream(&app.db, active.media.node_id(), &active.stream, channel)
                    .await
                    .is_err()
                {
                    // A removed channel can no longer satisfy the foreign key.
                    // Never prevent stop/unpin when the binding cannot be refreshed.
                    tracing::warn!(channel, "could not renew recording stream binding");
                } else if let Some(entry) = self.0.lock().await.active.get_mut(channel) {
                    entry.binding_refresh = now_epoch() + 43200;
                }
            }
            if attached && desired == Some(active.profile) {
                match active.media.recording(&active.stream).await {
                    Some(true) => return update,
                    None => {
                        // Unknown state is not confirmation of a lost recording.
                        update.failed = true;
                        return update;
                    }
                    Some(false) => {
                        if active.media.start_record(&active.stream, 600).await {
                            update.started = true;
                            return update;
                        }
                        update.failed = true;
                    }
                }
            } else if active.media.stop_record(&active.stream).await
                || active.media.recording(&active.stream).await == Some(false)
            {
                update.stopped = true;
            } else {
                update.failed = true;
                if attached {
                    // Keep the original node and pin until the stop can be retried.
                    return update;
                }
                // Keep cleanup independent of replacement streams and plan deletion.
                if wvp_storage::db::query(
                    "INSERT INTO pending_record_stops(node_id,stream_id) VALUES(?,?) ON CONFLICT DO NOTHING",
                )
                .bind(active.media.node_id())
                .bind(&active.stream)
                .execute(&app.db)
                .await
                .map_err(internal)
                .is_err()
                {
                    return update;
                }
            }
            app.live
                .unpin_source(channel, active.profile, &reason)
                .await;
            self.0.lock().await.active.remove(channel);
            if attached && update.failed {
                return update;
            }
        }

        let Some(profile) = desired else {
            return update;
        };
        let Some((stream, media)) = app
            .live
            .prepare_recording(app, channel, profile, &reason)
            .await
        else {
            update.failed = true;
            return update;
        };
        // A plan can be disabled, edited or deleted while the device is starting.
        let tz = self.0.lock().await.tz_offset_min;
        let still_due = wvp_storage::db::query(
            "SELECT profile,window_start,window_end FROM record_plans WHERE channel_id=? AND enabled=1",
        )
        .bind(channel)
        .fetch_optional(&app.db)
        .await
        .map_err(internal);
        update.failed |= still_due.is_err();
        let still_due = still_due.ok().flatten().is_some_and(|r| {
            parse_profile(&r.get::<String, _>("profile")) == profile
                && in_window(
                    current_local_hhmm(tz),
                    &r.get::<String, _>("window_start"),
                    &r.get::<String, _>("window_end"),
                )
        });
        if still_due
            && bind_record_stream(&app.db, media.node_id(), &stream, channel)
                .await
                .is_ok()
            && media.start_record(&stream, 600).await
        {
            self.0.lock().await.active.insert(
                channel.to_owned(),
                ActiveRecording {
                    binding_refresh: now_epoch() + 43200,
                    since: now_epoch(),
                    stream,
                    profile,
                    media,
                },
            );
            update.started = true;
        } else {
            app.live.unpin_source(channel, profile, &reason).await;
            update.failed |= still_due;
        }
        update
    }

    async fn retry_stops(&self, app: &App, rows: Vec<(String, String)>) -> Result<usize, Code> {
        let mut failed = 0;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
        for (node, stream) in rows {
            if tokio::time::Instant::now() >= deadline {
                failed += 1;
                continue;
            }
            // A restarted camera may reuse its previous stream ID.
            let reused = self
                .0
                .lock()
                .await
                .active
                .values()
                .any(|a| a.stream == stream && a.media.node_id() == node);
            if !reused {
                let media = if node.is_empty() {
                    Media::load().await
                } else {
                    app.media.media_by_id(&app.db, &node).await
                };
                let Some(media) = media else {
                    failed += 1;
                    continue;
                };
                if !media.stop_record(&stream).await
                    && media.recording(&stream).await != Some(false)
                    && media.online(&stream).await != Some(false)
                {
                    failed += 1;
                    continue;
                }
            }
            wvp_storage::db::query(
                "DELETE FROM pending_record_stops WHERE node_id=? AND stream_id=?",
            )
            .bind(node)
            .bind(stream)
            .execute(&app.db)
            .await
            .map_err(internal)?;
        }
        Ok(failed)
    }

    pub async fn reconcile_and_cleanup(&self, app: &App) -> Result<Value, Code> {
        // Manual and scheduled passes must not both open the same source.
        let _guard = self.1.lock().await;
        let rows: Vec<(String, String)> = wvp_storage::db::query_as(
            "SELECT node_id,stream_id FROM pending_record_stops ORDER BY RANDOM()",
        )
        .fetch_all(&app.db)
        .await
        .map_err(internal)?;
        let db = &app.db;
        let tz = self.0.lock().await.tz_offset_min;
        let now_hhmm = current_local_hhmm(tz);
        let now = now_epoch();
        wvp_storage::db::query("DELETE FROM record_stream_bindings WHERE expires_at<=?")
            .bind(now)
            .execute(db)
            .await
            .map_err(internal)?;
        let plans = wvp_storage::db::query(
            "SELECT channel_id,enabled,profile,window_start,window_end,retention_days,max_bytes,recording FROM record_plans",
        )
        .fetch_all(db)
        .await
        .map_err(internal)?;

        // Include removed plans (including cascaded channel deletions). Process
        // stops first, and bound the number of simultaneous device startups.
        let mut jobs = HashMap::new();
        for ch in self.0.lock().await.active.keys() {
            jobs.insert(ch.clone(), (None, false));
        }
        for row in &plans {
            let ch: String = row.get("channel_id");
            let due = row.get::<i64, _>("enabled") != 0
                && in_window(
                    now_hhmm,
                    &row.get::<String, _>("window_start"),
                    &row.get::<String, _>("window_end"),
                );
            let profile = due.then(|| parse_profile(&row.get::<String, _>("profile")));
            let recorded = row.get::<i64, _>("recording") != 0;
            if due || recorded || jobs.contains_key(&ch) {
                jobs.insert(ch, (profile, recorded));
            }
        }
        let mut jobs: Vec<_> = jobs.into_iter().collect();
        jobs.sort_by_key(|(_, (profile, _))| profile.is_some());
        let mut remaining = jobs.into_iter();
        let mut workers = tokio::task::JoinSet::new();
        let (mut started, mut stopped, mut failed) = (0usize, 0usize, 0usize);
        loop {
            while workers.len() < 32 {
                let Some((ch, (profile, recorded))) = remaining.next() else {
                    break;
                };
                let app = app.clone();
                workers.spawn(async move {
                    let pool = &app.cloud_record;
                    let mut result = pool.apply_plan(&app, &ch, profile).await;
                    let active = pool.0.lock().await.active.contains_key(&ch);
                    if active != recorded && wvp_storage::db::query(
                        "UPDATE record_plans SET recording=?,updated=CURRENT_TIMESTAMP WHERE channel_id=?",
                    ).bind(i64::from(active)).bind(&ch).execute(&app.db).await.map_err(internal).is_err() {
                        result.failed = true;
                    }
                    if result.failed {
                        tracing::warn!(channel = %ch, "record plan requires retry");
                    }
                    result
                });
            }
            match workers.join_next().await {
                None => break,
                Some(Ok(result)) => {
                    started += usize::from(result.started);
                    stopped += usize::from(result.stopped);
                    failed += usize::from(result.failed);
                }
                Some(Err(error)) => {
                    tracing::error!(%error, "record plan worker failed");
                    failed += 1;
                }
            }
        }

        failed += self.retry_stops(app, rows).await?;

        // Tiered non-blocking cleanup: (1) per-channel retention_days, (2) per-channel max_bytes, (3) global high watermark.
        let (root, watermark, zlm_prefix) = {
            let inner = self.0.lock().await;
            (
                inner.record_root.clone(),
                inner.watermark_bytes,
                inner.zlm_prefix.clone(),
            )
        };
        let mut deleted = 0u64;
        // Count failed files for reporting but reserve their bytes in the deletion
        // budget so they cannot trigger compensating deletion of newer clips.
        let mut deferred = std::collections::HashSet::<String>::new();
        let mut deferred_bytes = 0u64;
        for row in &plans {
            let ch: String = row.get("channel_id");
            let cutoff = now.saturating_sub(row.get::<i64, _>("retention_days").max(1) * 86_400);
            let limit = row.get::<i64, _>("max_bytes").max(0);
            // Remove expired clips first. Quota eviction then sees only the remaining bytes.
            let expired = wvp_storage::db::query(
                "SELECT id,file_path,file_size FROM cloud_records WHERE channel_id=? AND ((storage_kind='local' AND archive_status='local') OR local_copy=1) AND (start_time + duration) < ?",
            ).bind(&ch).bind(cutoff).fetch_all(db).await.map_err(internal)?;
            for clip in expired {
                if remove_clip(
                    db,
                    &root,
                    zlm_prefix.as_deref(),
                    &clip.get::<String, _>("id"),
                    &clip.get::<String, _>("file_path"),
                )
                .await?
                {
                    deleted += 1;
                } else {
                    deferred.insert(clip.get("id"));
                    deferred_bytes = deferred_bytes
                        .saturating_add(clip.get::<i64, _>("file_size").max(0) as u64);
                }
            }
            if limit == 0 {
                continue;
            }
            let clips = wvp_storage::db::query(
                "SELECT id,file_path,file_size FROM cloud_records WHERE channel_id=? AND ((storage_kind='local' AND archive_status='local') OR local_copy=1) ORDER BY start_time,id",
            ).bind(&ch).fetch_all(db).await.map_err(internal)?;
            let clips: Vec<_> = clips
                .into_iter()
                .filter(|clip| !deferred.contains(&clip.get::<String, _>("id")))
                .collect();
            let mut bytes: i64 = clips
                .iter()
                .map(|r| r.get::<i64, _>("file_size").max(0))
                .sum();
            for clip in clips {
                if bytes <= limit {
                    break;
                }
                bytes -= clip.get::<i64, _>("file_size").max(0);
                if !remove_clip(
                    db,
                    &root,
                    zlm_prefix.as_deref(),
                    &clip.get::<String, _>("id"),
                    &clip.get::<String, _>("file_path"),
                )
                .await?
                {
                    deferred.insert(clip.get("id"));
                    deferred_bytes = deferred_bytes
                        .saturating_add(clip.get::<i64, _>("file_size").max(0) as u64);
                    continue;
                }
                deleted += 1;
            }
        }
        let mut total_bytes = wvp_storage::db::query_scalar::<i64>(
            "SELECT CAST(COALESCE(SUM(file_size),0) AS BIGINT) FROM cloud_records WHERE storage_kind='local' OR local_copy=1",
        ).fetch_one(db).await.map_err(internal)?.max(0) as u64;
        if watermark > 0 && total_bytes.saturating_sub(deferred_bytes) >= watermark {
            let target = (watermark as f64 * 0.85) as u64;
            let oldest = wvp_storage::db::query(
                "SELECT id,file_path,file_size FROM cloud_records WHERE (storage_kind='local' AND archive_status='local') OR local_copy=1 ORDER BY start_time,id LIMIT 200",
            ).fetch_all(db).await.map_err(internal)?;
            for clip in oldest {
                if deferred.contains(&clip.get::<String, _>("id")) {
                    continue;
                }
                if total_bytes.saturating_sub(deferred_bytes) <= target {
                    break;
                }
                if !remove_clip(
                    db,
                    &root,
                    zlm_prefix.as_deref(),
                    &clip.get::<String, _>("id"),
                    &clip.get::<String, _>("file_path"),
                )
                .await?
                {
                    deferred.insert(clip.get("id"));
                    deferred_bytes = deferred_bytes
                        .saturating_add(clip.get::<i64, _>("file_size").max(0) as u64);
                    continue;
                }
                total_bytes =
                    total_bytes.saturating_sub(clip.get::<i64, _>("file_size").max(0) as u64);
                deleted += 1;
            }
        }

        {
            let mut inner = self.0.lock().await;
            inner.last_cleanup = Some(now);
            inner.cleanup_failed = Some(deferred.len());
        }
        if deleted > 0 || !deferred.is_empty() {
            audit::record(
                db,
                "system",
                "record.cleanup",
                "cloud_records",
                &format!(
                    "deleted={deleted} remaining_bytes={total_bytes} cleanup_failed={}",
                    deferred.len()
                ),
            )
            .await;
        }

        Ok(json!({
            "started": started,
            "stopped": stopped,
            "failed": failed,
            "deleted": deleted,
            "cleanup_failed": deferred.len(),
            "disk_alert": watermark > 0 && total_bytes >= watermark,
            "total_bytes": total_bytes,
            "watermark_bytes": watermark,
        }))
    }
}

pub async fn list_plans(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let (all_ch, allowed) = auth::allowed_channels_for_action(&a.db, &user, "device:list").await?;
    let rows = wvp_storage::db::query(
        "SELECT p.channel_id,c.name AS channel_name,p.enabled,p.profile,p.window_start,p.window_end,p.retention_days,p.max_bytes,p.recording,p.updated FROM record_plans p LEFT JOIN channels c ON c.channel_id=p.channel_id ORDER BY p.channel_id",
    )
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let mut out = Vec::new();
    for r in rows {
        let ch: String = r.get("channel_id");
        if !(all_ch || allowed.contains(&ch)) {
            continue;
        }
        out.push(json!({
            "channel_id": ch,
            "channel_name": r.get::<Option<String>, _>("channel_name").unwrap_or_default(),
            "enabled": r.get::<i64, _>("enabled") != 0,
            "profile": r.get::<String, _>("profile"),
            "window_start": r.get::<String, _>("window_start"),
            "window_end": r.get::<String, _>("window_end"),
            "retention_days": r.get::<i64, _>("retention_days"),
            "max_bytes": r.get::<i64, _>("max_bytes"),
            "recording": r.get::<i64, _>("recording") != 0,
            "updated": r.get::<String, _>("updated"),
        }));
    }
    Ok(Json(Value::Array(out)))
}

#[derive(Deserialize)]
pub struct SavePlanInput {
    enabled: bool,
    #[serde(default)]
    profile: Profile,
    #[serde(default = "default_start")]
    window_start: String,
    #[serde(default = "default_end")]
    window_end: String,
    #[serde(default = "default_retention")]
    retention_days: i64,
    #[serde(default)]
    max_bytes: i64,
}
fn default_start() -> String {
    "00:00".into()
}
fn default_end() -> String {
    "23:59".into()
}
fn default_retention() -> i64 {
    7
}

pub async fn save_plan(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<SavePlanInput>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", &channel_id).await?;
    if parse_hhmm(&p.window_start).is_none()
        || parse_hhmm(&p.window_end).is_none()
        || !(1..=3650).contains(&p.retention_days)
        || p.max_bytes < 0
    {
        return Err(Code::BAD_REQUEST);
    }
    let exists: bool =
        wvp_storage::db::query_scalar("SELECT EXISTS(SELECT 1 FROM channels WHERE channel_id=?)")
            .bind(&channel_id)
            .fetch_one(&a.db)
            .await
            .map_err(internal)?;
    if !exists {
        return Err(Code::NOT_FOUND);
    }
    wvp_storage::db::query(
        "INSERT INTO record_plans(channel_id,enabled,profile,window_start,window_end,retention_days,max_bytes) VALUES(?,?,?,?,?,?,?) ON CONFLICT(channel_id) DO UPDATE SET enabled=excluded.enabled,profile=excluded.profile,window_start=excluded.window_start,window_end=excluded.window_end,retention_days=excluded.retention_days,max_bytes=excluded.max_bytes,updated=CURRENT_TIMESTAMP",
    )
    .bind(&channel_id)
    .bind(i64::from(p.enabled))
    .bind(p.profile.as_str())
    .bind(&p.window_start)
    .bind(&p.window_end)
    .bind(p.retention_days)
    .bind(p.max_bytes)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(
        &a.db,
        &actor,
        "record.plan.save",
        &channel_id,
        &format!(
            "enabled={} {}-{} keep={}d",
            p.enabled, p.window_start, p.window_end, p.retention_days
        ),
    )
    .await;
    Ok(Code::OK)
}

pub async fn reconcile(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "device:add", "*").await?;
    // Finish the pass even if the operator closes the browser during startup.
    let result = tokio::spawn(async move { a.cloud_record.reconcile_and_cleanup(&a).await })
        .await
        .map_err(internal)??;
    Ok(Json(result))
}

#[derive(Deserialize)]
pub struct RecordFilter {
    #[serde(default)]
    channel_id: Option<String>,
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

pub async fn list_records(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<RecordFilter>,
) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "live:play").await?;
    if let Some(ref ch) = q.channel_id {
        auth::authorize(&a, &h, "live:play", ch).await?;
    }
    let paginated = q.page.is_some() || q.page_size.is_some();
    let kw =
        q.q.as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();

    enum Arg {
        Str(String),
        I64(i64),
    }
    let mut from_where = String::from(
        "FROM cloud_records r LEFT JOIN channels c ON c.channel_id=r.channel_id \
         WHERE EXISTS (SELECT 1 FROM user_roles ur \
           JOIN role_permissions rp ON rp.role=ur.role AND rp.action='live:play' \
           JOIN role_channel_scopes rs ON rs.role=ur.role \
           WHERE ur.username=? \
             AND (rs.scope IN ('*', r.channel_id) \
               OR (c.device_id IS NOT NULL AND rs.scope IN (c.device_id, 'device:' || c.device_id))))",
    );
    let mut args = vec![Arg::Str(user)];
    if let Some(ref ch) = q.channel_id {
        from_where.push_str(" AND r.channel_id=?");
        args.push(Arg::Str(ch.clone()));
    }
    if let Some(start) = q.start {
        from_where.push_str(" AND r.start_time>=?");
        args.push(Arg::I64(start));
    }
    if let Some(end) = q.end {
        from_where.push_str(" AND r.start_time<=?");
        args.push(Arg::I64(end));
    }
    if !kw.is_empty() {
        let escaped = kw.replace('!', "!!").replace('%', "!%").replace('_', "!_");
        let pattern = format!("%{escaped}%");
        from_where.push_str(
            " AND (LOWER(r.file_name) LIKE ? ESCAPE '!' \
              OR LOWER(COALESCE(c.name,'')) LIKE ? ESCAPE '!' \
              OR LOWER(r.stream_id) LIKE ? ESCAPE '!' \
              OR LOWER(r.record_tag) LIKE ? ESCAPE '!')",
        );
        for _ in 0..4 {
            args.push(Arg::Str(pattern.clone()));
        }
    }

    let select_cols = "r.id,r.channel_id,c.name AS channel_name,r.stream_id,r.file_name,\
                       r.file_size,r.start_time,r.duration,r.storage_kind,r.storage_id,\
                       r.object_key,r.archive_status,r.record_tag,r.created";
    let map_row = |r: wvp_storage::db::DbRow| -> Value {
        json!({
            "id": r.get::<String, _>("id"),
            "channel_id": r.get::<String, _>("channel_id"),
            "channel_name": r.get::<Option<String>, _>("channel_name").unwrap_or_default(),
            "stream_id": r.get::<String, _>("stream_id"),
            "file_name": r.get::<String, _>("file_name"),
            "file_size": r.get::<i64, _>("file_size"),
            "start_time": r.get::<i64, _>("start_time"),
            "duration": r.get::<i64, _>("duration"),
            "storage_kind": r.get::<String, _>("storage_kind"),
            "storage_id": r.get::<String, _>("storage_id"),
            "object_key": r.get::<String, _>("object_key"),
            "archive_status": r.get::<String, _>("archive_status"),
            "record_tag": r.get::<String, _>("record_tag"),
            "created": r.get::<String, _>("created"),
        })
    };

    if paginated {
        let page_size = q.page_size.unwrap_or(50).clamp(1, 200);
        let page = q.page.unwrap_or(1).max(1);
        let offset = (page - 1).saturating_mul(page_size);
        let count_sql = format!("SELECT COUNT(*) {from_where}");
        let page_sql = format!(
            "SELECT {select_cols} {from_where} ORDER BY r.start_time DESC, r.id DESC LIMIT ? OFFSET ?"
        );
        let mut tx = a.db.begin().await.map_err(internal)?;
        let mut count_q = wvp_storage::db::query_scalar::<i64>(&count_sql);
        for arg in &args {
            count_q = match arg {
                Arg::Str(s) => count_q.bind(s),
                Arg::I64(n) => count_q.bind(*n),
            };
        }
        let total = count_q.fetch_one(&mut tx).await.map_err(internal)?.max(0) as usize;
        let mut page_q = wvp_storage::db::query(&page_sql);
        for arg in &args {
            page_q = match arg {
                Arg::Str(s) => page_q.bind(s),
                Arg::I64(n) => page_q.bind(*n),
            };
        }
        let rows = page_q
            .bind(page_size as i64)
            .bind(offset as i64)
            .fetch_all(&mut tx)
            .await
            .map_err(internal)?;
        tx.commit().await.map_err(internal)?;
        let items: Vec<Value> = rows.into_iter().map(map_row).collect();
        return Ok(Json(json!({
            "items": items,
            "total": total,
            "page": page,
            "page_size": page_size,
        })));
    }

    let list_sql = format!(
        "SELECT {select_cols} {from_where} ORDER BY r.start_time DESC, r.id DESC LIMIT 300"
    );
    let mut list_q = wvp_storage::db::query(&list_sql);
    for arg in &args {
        list_q = match arg {
            Arg::Str(s) => list_q.bind(s),
            Arg::I64(n) => list_q.bind(*n),
        };
    }
    let rows = list_q.fetch_all(&a.db).await.map_err(internal)?;
    Ok(Json(Value::Array(rows.into_iter().map(map_row).collect())))
}

pub async fn storage(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let (all, allowed) = auth::allowed_channels_for_action(&a.db, &user, "device:list").await?;
    let mut summary = a.cloud_record.storage_summary(&a.db).await?;
    summary["recording"] = a
        .cloud_record
        .recording_health(&a.db, all, &allowed, usize::MAX)
        .await?;
    Ok(Json(summary))
}

#[derive(Deserialize)]
pub struct FileQuery {
    #[serde(default)]
    download: Option<u8>,
}

pub async fn serve_file(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<FileQuery>,
) -> Result<Response<Body>, Code> {
    let row = wvp_storage::db::query(
        "SELECT channel_id,file_name,file_path,storage_kind,object_key,storage_id,local_copy FROM cloud_records WHERE id=?",
    )
    .bind(&id)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?
    .ok_or(Code::NOT_FOUND)?;
    let channel_id: String = row.get("channel_id");
    let file_name: String = row.get("file_name");
    let file_path: String = row.get("file_path");
    let storage_kind: String = row.get("storage_kind");
    let object_key: String = row.get("object_key");
    let storage_id: String = row.get("storage_id");
    auth::authorize(&a, &h, "live:play", &channel_id).await?;

    let clean_name: String = file_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let disp_name = if clean_name.is_empty() {
        "record.mp4".to_owned()
    } else {
        clean_name
    };
    let content_type = if disp_name.to_ascii_lowercase().ends_with(".flv") {
        "video/x-flv"
    } else {
        "video/mp4"
    };

    let (root, zlm_prefix) = {
        let inner = a.cloud_record.0.lock().await;
        (inner.record_root.clone(), inner.zlm_prefix.clone())
    };
    let local_safe = if storage_kind == "local" || row.get::<i64, _>("local_copy") == 1 {
        resolve_record_path(&root, &file_path, zlm_prefix.as_deref())
    } else {
        None
    };
    if local_safe.is_none() && storage_kind == "s3" && !object_key.is_empty() {
        let range_val = h.get(header::RANGE).and_then(|v| v.to_str().ok());
        let download_name = (q.download == Some(1)).then_some(disp_name.as_str());
        let response = match crate::s3_archive::playback(
            &a.db,
            &storage_id,
            &object_key,
            range_val,
            download_name,
        )
        .await?
        {
            Ok(resp) => resp,
            Err(location) => {
                return Response::builder()
                    .status(Code::TEMPORARY_REDIRECT)
                    .header(header::LOCATION, location)
                    .header(header::CACHE_CONTROL, "no-store")
                    .header("referrer-policy", "no-referrer")
                    .body(Body::empty())
                    .map_err(internal);
            }
        };
        let mut builder = Response::builder()
            .status(response.status())
            .header(header::CONTENT_TYPE, content_type)
            .header(header::ACCEPT_RANGES, "bytes");
        for name in [header::CONTENT_LENGTH, header::CONTENT_RANGE] {
            if let Some(value) = response.headers().get(&name) {
                builder = builder.header(name, value);
            }
        }
        if q.download == Some(1) {
            builder = builder.header(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{disp_name}\""),
            );
        }
        return builder
            .body(Body::from_stream(response.bytes_stream()))
            .map_err(internal);
    }

    let safe_path = local_safe.ok_or(Code::NOT_FOUND)?;
    let mut file = tokio::fs::File::open(&safe_path)
        .await
        .map_err(|_| Code::NOT_FOUND)?;
    let meta = file.metadata().await.map_err(|_| Code::NOT_FOUND)?;
    let total = meta.len();

    if let Some(range_val) = h.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        let Some((start, end)) = parse_range_header(range_val, total) else {
            return Err(Code::RANGE_NOT_SATISFIABLE);
        };
        let len = end - start + 1;
        file.seek(std::io::SeekFrom::Start(start))
            .await
            .map_err(internal)?;
        let stream = tokio_util::io::ReaderStream::with_capacity(file.take(len), 64 * 1024);
        let mut builder = Response::builder()
            .status(Code::PARTIAL_CONTENT)
            .header(header::CONTENT_TYPE, content_type)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_LENGTH, len.to_string())
            .header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{end}/{total}"),
            );
        if q.download == Some(1) {
            builder = builder.header(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{disp_name}\""),
            );
        }
        return builder.body(Body::from_stream(stream)).map_err(internal);
    }

    let stream = tokio_util::io::ReaderStream::with_capacity(file, 64 * 1024);
    let mut builder = Response::builder()
        .status(Code::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, total.to_string());
    if q.download == Some(1) {
        builder = builder.header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{disp_name}\""),
        );
    }
    builder.body(Body::from_stream(stream)).map_err(internal)
}

#[cfg(test)]
mod health_tests {
    use super::*;
    #[test]
    fn late_evening_and_wrapping_windows() {
        assert_eq!(local_minute(65536, 0), 1092);
        assert_eq!(local_minute(86399, 0), 1439);
        assert_eq!(local_minute(86399, 480), 479);
        assert!(in_window(1439, "22:00", "06:00"));
        assert!(in_window(10, "22:00", "06:00"));
        assert!(!in_window(600, "22:00", "06:00"));
    }

    #[test]
    fn recording_grace_and_segment_recovery() {
        assert!(!stale_segment(1000, Some(100), None));
        assert!(stale_segment(1001, Some(100), None));
        assert!(stale_segment(2000, Some(100), Some(1099)));
        assert!(!stale_segment(2000, Some(100), Some(1900)));
    }

    #[tokio::test]
    async fn disk_status_boundaries_and_missing_mount() {
        assert_eq!(disk_snapshot(100, 5)["status"], "critical");
        assert_eq!(disk_snapshot(100, 10)["status"], "warning");
        assert_eq!(disk_snapshot(100, 11)["status"], "ok");
        assert_eq!(disk_snapshot(0, 0)["status"], "unknown");
        let dir = tempfile::tempdir().unwrap();
        let snapshot = probe_disk(dir.path().to_owned()).await;
        assert!(snapshot["total_bytes"].as_u64().unwrap() > 0);
        let missing = dir.path().join("missing");
        assert_eq!(probe_disk(missing.clone()).await["status"], "unknown");
        assert!(!missing.exists());
    }
}
