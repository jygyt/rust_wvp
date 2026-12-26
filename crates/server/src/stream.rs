//! RTSP/RTMP pull proxy CRUD, on-demand lifecycle, reconnect reconciliation, push stream auth, and GB28181 code binding.
use crate::{App, Code, audit, auth, internal, zlm::Media};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::HeaderMap,
};
use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};
use wvp_storage::DbPool;
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use tokio::sync::Mutex;

pub const VIRTUAL_PROXY_DEVICE: &str = "virtual-proxy";
pub const VIRTUAL_PUSH_DEVICE: &str = "virtual-push";

#[derive(Default)]
struct Inner {
    #[cfg(test)]
    media_override: Option<Media>,
}

#[derive(Default, Clone)]
#[cfg_attr(not(test), allow(dead_code))]
pub struct StreamPool(Arc<Mutex<Inner>>);

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn random_hex16() -> String {
    format!("{:016x}", rand::random::<u64>())
}

fn random_hex32() -> String {
    format!("{:032x}", rand::random::<u128>())
}

fn valid_gb_code(raw: &str) -> bool {
    raw.is_empty() || (raw.len() == 20 && raw.bytes().all(|b| b.is_ascii_digit()))
}

fn valid_pull_url(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() || s.len() > 512 || s.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let Ok(u) = Url::parse(s) else {
        return false;
    };
    matches!(u.scheme(), "rtsp" | "rtsps" | "rtmp" | "rtmps") && u.host_str().is_some()
}

pub fn redact_url(raw: &str) -> String {
    let Ok(mut u) = Url::parse(raw) else {
        return raw.to_owned();
    };
    if u.password().is_some() || !u.username().is_empty() {
        let _ = u.set_password(Some("***"));
        if !u.username().is_empty() {
            let _ = u.set_username("***");
        }
    }
    u.to_string()
}

fn valid_stream_name(raw: &str) -> bool {
    (2..=48).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn mask_key(key: &str) -> String {
    if key.len() <= 8 {
        "****".into()
    } else {
        format!("{}****{}", &key[..4], &key[key.len() - 4..])
    }
}

async fn gb_code_taken(
    db: &DbPool,
    gb_code: &str,
    exclude_proxy: Option<&str>,
    exclude_push: Option<&str>,
) -> Result<bool, Code> {
    if gb_code.is_empty() {
        return Ok(false);
    }
    let p: bool = wvp_storage::db::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM stream_proxies WHERE gb_code=?1 AND (?2 IS NULL OR id!=?2))",
    )
    .bind(gb_code)
    .bind(exclude_proxy)
    .fetch_one(db)
    .await
    .map_err(internal)?;
    if p {
        return Ok(true);
    }
    wvp_storage::db::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM push_streams WHERE gb_code=?1 AND (?2 IS NULL OR id!=?2))",
    )
    .bind(gb_code)
    .bind(exclude_push)
    .fetch_one(db)
    .await
    .map_err(internal)
}

fn push_urls(media: Option<&Media>, stream_id: &str, key: &str) -> (String, String) {
    match media {
        Some(m) => (
            m.rtmp_push_url(stream_id, key),
            m.rtsp_push_url(stream_id, key),
        ),
        None => (
            format!("rtmp://<zlm-host>:1935/rtp/{stream_id}?token={key}"),
            format!("rtsp://<zlm-host>:554/rtp/{stream_id}?token={key}"),
        ),
    }
}

impl StreamPool {
    #[cfg(test)]
    pub async fn configure_for_test(&self, media: Media) {
        self.0.lock().await.media_override = Some(media);
    }

    pub async fn resolve_media(&self) -> Option<Media> {
        #[cfg(test)]
        {
            if let Some(m) = self.0.lock().await.media_override.clone() {
                return Some(m);
            }
        }
        Media::load().await
    }

    pub async fn has_enabled_proxy(&self, db: &DbPool, stream_id: &str) -> bool {
        wvp_storage::db::query_scalar::<bool>(
            "SELECT EXISTS(SELECT 1 FROM stream_proxies WHERE stream_id=? AND enabled=1)",
        )
        .bind(stream_id)
        .fetch_one(db)
        .await
        .unwrap_or(false)
    }

    pub async fn authorize_publish(
        &self,
        db: &DbPool,
        live: &crate::live::Pool,
        stream_id: &str,
        supplied_key: &str,
    ) -> bool {
        if supplied_key.is_empty() {
            return false;
        }
        let row: Option<(String, String, i64)> = wvp_storage::db::query_as(
            "SELECT channel_id,publish_key,enabled FROM push_streams WHERE stream_id=?",
        )
        .bind(stream_id)
        .fetch_optional(db)
        .await
        .ok()
        .flatten();
        let Some((channel_id, expected_key, enabled)) = row else {
            return false;
        };
        if enabled == 0 || !bool::from(expected_key.as_bytes().ct_eq(supplied_key.as_bytes())) {
            return false;
        }
        let now = now_epoch();
        let _ = wvp_storage::db::query(
            "UPDATE push_streams SET online=1,last_publish=?,updated=CURRENT_TIMESTAMP WHERE stream_id=?",
        )
        .bind(now)
        .bind(stream_id)
        .execute(db)
        .await;
        let _ = wvp_storage::db::query(
            "UPDATE channels SET status='ON',updated=CURRENT_TIMESTAMP WHERE channel_id=?",
        )
        .bind(&channel_id)
        .execute(db)
        .await;
        live.notify(stream_id, true).await;
        true
    }

    pub async fn on_stream_changed(&self, db: &DbPool, stream_id: &str, online: bool) {
        if stream_id.starts_with("wvp_push_") {
            let now = now_epoch();
            if online {
                let _ = wvp_storage::db::query(
                    "UPDATE push_streams SET online=1,last_publish=?,updated=CURRENT_TIMESTAMP WHERE stream_id=?",
                )
                .bind(now)
                .bind(stream_id)
                .execute(db)
                .await;
            } else {
                let _ = wvp_storage::db::query(
                    "UPDATE push_streams SET online=0,updated=CURRENT_TIMESTAMP WHERE stream_id=?",
                )
                .bind(stream_id)
                .execute(db)
                .await;
            }
            if let Ok(Some(ch)) = wvp_storage::db::query_scalar::<String>(
                "SELECT channel_id FROM push_streams WHERE stream_id=?",
            )
            .bind(stream_id)
            .fetch_optional(db)
            .await
            {
                let _ = wvp_storage::db::query(
                    "UPDATE channels SET status=?,updated=CURRENT_TIMESTAMP WHERE channel_id=?",
                )
                .bind(if online { "ON" } else { "OFF" })
                .bind(ch)
                .execute(db)
                .await;
            }
        } else if stream_id.starts_with("wvp_proxy_") {
            let row: Option<(String, i64, i64)> = wvp_storage::db::query_as(
                "SELECT channel_id,enabled,on_demand FROM stream_proxies WHERE stream_id=?",
            )
            .bind(stream_id)
            .fetch_optional(db)
            .await
            .ok()
            .flatten();
            if let Some((ch, enabled, on_demand)) = row {
                let (next_status, ch_status) = if online {
                    ("online", "ON")
                } else if enabled == 0 {
                    ("disabled", "OFF")
                } else if on_demand != 0 {
                    ("idle", "OFF")
                } else {
                    ("reconnecting", "OFF")
                };
                if online {
                    let _ = wvp_storage::db::query(
                        "UPDATE stream_proxies SET status=?,retries=0,last_error='',last_online=?,updated=CURRENT_TIMESTAMP WHERE stream_id=?",
                    )
                    .bind(next_status)
                    .bind(now_epoch())
                    .bind(stream_id)
                    .execute(db)
                    .await;
                } else {
                    let _ = wvp_storage::db::query(
                        "UPDATE stream_proxies SET status=?,updated=CURRENT_TIMESTAMP WHERE stream_id=?",
                    )
                    .bind(next_status)
                    .bind(stream_id)
                    .execute(db)
                    .await;
                }
                let _ = wvp_storage::db::query(
                    "UPDATE channels SET status=?,updated=CURRENT_TIMESTAMP WHERE channel_id=?",
                )
                .bind(ch_status)
                .bind(ch)
                .execute(db)
                .await;
            }
        }
    }

    pub async fn start_proxy_by_id(&self, db: &DbPool, id: &str) -> Result<&'static str, Code> {
        let row = wvp_storage::db::query(
            "SELECT stream_id,url,rtp_type,enable_hls,enable_mp4,enabled FROM stream_proxies WHERE id=?",
        )
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)?;
        if row.get::<i64, _>("enabled") == 0 {
            return Err(Code::CONFLICT);
        }
        let stream_id: String = row.get("stream_id");
        let url: String = row.get("url");
        let rtp_type: i64 = row.get("rtp_type");
        let enable_hls = row.get::<i64, _>("enable_hls") != 0;
        let enable_mp4 = row.get::<i64, _>("enable_mp4") != 0;
        let media = self.resolve_media().await.ok_or(Code::SERVICE_UNAVAILABLE)?;
        match media
            .add_stream_proxy(&stream_id, &url, rtp_type, enable_hls, enable_mp4)
            .await
        {
            Some(key) => {
                let _ = wvp_storage::db::query(
                    "UPDATE stream_proxies SET proxy_key=?,status='pulling',last_error='',updated=CURRENT_TIMESTAMP WHERE id=?",
                )
                .bind(&key)
                .bind(id)
                .execute(db)
                .await;
                Ok("pulling")
            }
            None => {
                let _ = wvp_storage::db::query(
                    "UPDATE stream_proxies SET status='error',last_error='拉流代理调用失败',updated=CURRENT_TIMESTAMP WHERE id=?",
                )
                .bind(id)
                .execute(db)
                .await;
                Err(Code::BAD_GATEWAY)
            }
        }
    }

    pub async fn stop_proxy_by_id(&self, db: &DbPool, id: &str) -> Result<(), Code> {
        let row: Option<(String, String, String, i64)> = wvp_storage::db::query_as(
            "SELECT channel_id,stream_id,proxy_key,enabled FROM stream_proxies WHERE id=?",
        )
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(internal)?;
        let Some((channel_id, stream_id, proxy_key, enabled)) = row else {
            return Err(Code::NOT_FOUND);
        };
        if let Some(media) = self.resolve_media().await {
            let key = if proxy_key.is_empty() {
                format!("__defaultVhost__/rtp/{stream_id}")
            } else {
                proxy_key
            };
            let _ = media.del_stream_proxy(&key).await;
        }
        let next_status = if enabled != 0 { "idle" } else { "disabled" };
        let _ = wvp_storage::db::query(
            "UPDATE stream_proxies SET proxy_key='',status=?,updated=CURRENT_TIMESTAMP WHERE id=?",
        )
        .bind(next_status)
        .bind(id)
        .execute(db)
        .await;
        let _ = wvp_storage::db::query(
            "UPDATE channels SET status='OFF',updated=CURRENT_TIMESTAMP WHERE channel_id=?",
        )
        .bind(channel_id)
        .execute(db)
        .await;
        Ok(())
    }

    pub async fn ensure_proxy_for_live(
        &self,
        db: &DbPool,
        channel_id: &str,
    ) -> Result<(String, Media, bool), Code> {
        let row = wvp_storage::db::query(
            "SELECT id,stream_id,url,rtp_type,enable_hls,enable_mp4,enabled,on_demand,proxy_key,status FROM stream_proxies WHERE channel_id=?",
        )
        .bind(channel_id)
        .fetch_optional(db)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)?;
        if row.get::<i64, _>("enabled") == 0 {
            return Err(Code::CONFLICT);
        }
        let id: String = row.get("id");
        let stream_id: String = row.get("stream_id");
        let url: String = row.get("url");
        let rtp_type: i64 = row.get("rtp_type");
        let enable_hls = row.get::<i64, _>("enable_hls") != 0;
        let enable_mp4 = row.get::<i64, _>("enable_mp4") != 0;
        let on_demand = row.get::<i64, _>("on_demand") != 0;
        let proxy_key: String = row.get("proxy_key");
        let status: String = row.get("status");
        let media = self.resolve_media().await.ok_or(Code::SERVICE_UNAVAILABLE)?;

        if proxy_key.is_empty() || matches!(status.as_str(), "idle" | "error" | "reconnecting") {
            let key = media
                .add_stream_proxy(&stream_id, &url, rtp_type, enable_hls, enable_mp4)
                .await
                .ok_or(Code::BAD_GATEWAY)?;
            let _ = wvp_storage::db::query(
                "UPDATE stream_proxies SET proxy_key=?,status='pulling',last_error='',updated=CURRENT_TIMESTAMP WHERE id=?",
            )
            .bind(key)
            .bind(&id)
            .execute(db)
            .await;
        }
        Ok((stream_id, media, on_demand))
    }

    pub async fn on_proxy_live_stopped(&self, db: &DbPool, channel_id: &str) {
        let row: Option<(String, i64)> =
            wvp_storage::db::query_as("SELECT id,on_demand FROM stream_proxies WHERE channel_id=?")
                .bind(channel_id)
                .fetch_optional(db)
                .await
                .ok()
                .flatten();
        if let Some((id, on_demand)) = row
            && on_demand != 0
        {
            let _ = self.stop_proxy_by_id(db, &id).await;
        }
    }

    pub async fn push_info_for_live(
        &self,
        db: &DbPool,
        channel_id: &str,
    ) -> Result<(String, Media), Code> {
        let row: Option<(String, i64)> =
            wvp_storage::db::query_as("SELECT stream_id,enabled FROM push_streams WHERE channel_id=?")
                .bind(channel_id)
                .fetch_optional(db)
                .await
                .map_err(internal)?;
        let Some((stream_id, enabled)) = row else {
            return Err(Code::NOT_FOUND);
        };
        if enabled == 0 {
            return Err(Code::CONFLICT);
        }
        let media = self.resolve_media().await.ok_or(Code::SERVICE_UNAVAILABLE)?;
        Ok((stream_id, media))
    }

    pub async fn reconcile(&self, db: &DbPool) -> Value {
        let Some(media) = self.resolve_media().await else {
            return json!({"checked": 0, "online": 0, "reconnected": 0, "failed": 0});
        };
        let rows = wvp_storage::db::query(
            "SELECT id,channel_id,stream_id,url,rtp_type,enable_hls,enable_mp4,retries FROM stream_proxies WHERE enabled=1 AND on_demand=0",
        )
        .fetch_all(db)
        .await
        .unwrap_or_default();

        let checked = rows.len() as u64;
        let mut online = 0u64;
        let mut reconnected = 0u64;
        let mut failed = 0u64;

        for r in rows {
            let id: String = r.get("id");
            let channel_id: String = r.get("channel_id");
            let stream_id: String = r.get("stream_id");
            let url: String = r.get("url");
            let rtp_type: i64 = r.get("rtp_type");
            let enable_hls = r.get::<i64, _>("enable_hls") != 0;
            let enable_mp4 = r.get::<i64, _>("enable_mp4") != 0;
            let retries: i64 = r.get("retries");

            if media.online(&stream_id).await == Some(true) {
                online += 1;
                let _ = wvp_storage::db::query(
                    "UPDATE stream_proxies SET status='online',retries=0,last_error='',last_online=?,updated=CURRENT_TIMESTAMP WHERE id=?",
                )
                .bind(now_epoch())
                .bind(&id)
                .execute(db)
                .await;
                let _ = wvp_storage::db::query(
                    "UPDATE channels SET status='ON',updated=CURRENT_TIMESTAMP WHERE channel_id=?",
                )
                .bind(&channel_id)
                .execute(db)
                .await;
            } else {
                let next_retries = retries + 1;
                match media
                    .add_stream_proxy(&stream_id, &url, rtp_type, enable_hls, enable_mp4)
                    .await
                {
                    Some(key) => {
                        reconnected += 1;
                        let _ = wvp_storage::db::query(
                            "UPDATE stream_proxies SET proxy_key=?,status='reconnecting',retries=?,last_error='',updated=CURRENT_TIMESTAMP WHERE id=?",
                        )
                        .bind(key)
                        .bind(next_retries)
                        .bind(&id)
                        .execute(db)
                        .await;
                    }
                    None => {
                        failed += 1;
                        let _ = wvp_storage::db::query(
                            "UPDATE stream_proxies SET status='error',retries=?,last_error='重连拉流失败',updated=CURRENT_TIMESTAMP WHERE id=?",
                        )
                        .bind(next_retries)
                        .bind(&id)
                        .execute(db)
                        .await;
                    }
                }
                let _ = wvp_storage::db::query(
                    "UPDATE channels SET status='OFF',updated=CURRENT_TIMESTAMP WHERE channel_id=?",
                )
                .bind(&channel_id)
                .execute(db)
                .await;
            }
        }
        json!({
            "checked": checked,
            "online": online,
            "reconnected": reconnected,
            "failed": failed,
        })
    }
}

#[derive(Deserialize, Default)]
pub struct StreamListQuery {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    page: Option<usize>,
    #[serde(default)]
    page_size: Option<usize>,
}

pub async fn list_proxies(
    State(a): State<App>,
    h: HeaderMap,
    Query(pq): Query<StreamListQuery>,
) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let (all_ch, allowed) = auth::allowed_channels_for_action(&a.db, &user, "device:list").await?;
    let rows = wvp_storage::db::query(
        "SELECT id,channel_id,name,stream_id,url,rtp_type,enabled,on_demand,enable_hls,enable_mp4,gb_code,status,retries,last_error,last_online,created,updated FROM stream_proxies ORDER BY created DESC, id DESC",
    )
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let kw = pq
        .q
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let status_f = pq
        .status
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let mut cnt_total = 0usize;
    let mut cnt_online = 0usize;
    let mut cnt_pulling = 0usize;
    let mut cnt_idle = 0usize;
    let mut cnt_error = 0usize;
    let mut out = Vec::new();
    for r in rows {
        let ch: String = r.get("channel_id");
        if !(all_ch || allowed.contains(&ch)) {
            continue;
        }
        let name: String = r.get("name");
        let stream_id: String = r.get("stream_id");
        let raw_url: String = r.get("url");
        let safe_url = redact_url(&raw_url);
        let gb_code: String = r.get("gb_code");
        let status: String = r.get("status");
        cnt_total += 1;
        match status.as_str() {
            "online" => cnt_online += 1,
            "pulling" | "reconnecting" => cnt_pulling += 1,
            "idle" => cnt_idle += 1,
            _ => cnt_error += 1,
        }
        if !kw.is_empty()
            && !name.to_ascii_lowercase().contains(&kw)
            && !stream_id.to_ascii_lowercase().contains(&kw)
            && !safe_url.to_ascii_lowercase().contains(&kw)
            && !gb_code.to_ascii_lowercase().contains(&kw)
        {
            continue;
        }
        let status_ok = match status_f.as_str() {
            "" | "all" => true,
            "online" => status == "online",
            "pulling" => status == "pulling" || status == "reconnecting",
            "idle" => status == "idle",
            "error" => status == "error" || status == "disabled",
            other => status == other,
        };
        if !status_ok {
            continue;
        }
        out.push(json!({
            "id": r.get::<String, _>("id"),
            "channel_id": ch,
            "name": name,
            "stream_id": stream_id,
            "url": safe_url,
            "rtp_type": r.get::<i64, _>("rtp_type"),
            "enabled": r.get::<i64, _>("enabled") != 0,
            "on_demand": r.get::<i64, _>("on_demand") != 0,
            "enable_hls": r.get::<i64, _>("enable_hls") != 0,
            "enable_mp4": r.get::<i64, _>("enable_mp4") != 0,
            "gb_code": gb_code,
            "status": status,
            "retries": r.get::<i64, _>("retries"),
            "last_error": r.get::<String, _>("last_error"),
            "last_online": r.get::<Option<i64>, _>("last_online"),
            "created": r.get::<String, _>("created"),
            "updated": r.get::<String, _>("updated"),
        }));
    }
    if pq.page.is_some() || pq.page_size.is_some() {
        let total = out.len();
        let page_size = pq.page_size.unwrap_or(25).clamp(1, 200);
        let page = pq.page.unwrap_or(1).max(1);
        let start = (page - 1).saturating_mul(page_size).min(total);
        let end = (start + page_size).min(total);
        let slice = out.drain(start..end).collect::<Vec<_>>();
        return Ok(Json(json!({
            "items": slice,
            "total": total,
            "page": page,
            "page_size": page_size,
            "counts": {
                "total": cnt_total,
                "online": cnt_online,
                "pulling": cnt_pulling,
                "idle": cnt_idle,
                "error": cnt_error,
            }
        })));
    }
    Ok(Json(Value::Array(out)))
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
pub struct CreateProxyInput {
    name: String,
    url: String,
    #[serde(default)]
    rtp_type: i64,
    #[serde(default = "yes")]
    enabled: bool,
    #[serde(default)]
    on_demand: bool,
    #[serde(default = "yes")]
    enable_hls: bool,
    #[serde(default)]
    enable_mp4: bool,
    #[serde(default)]
    gb_code: String,
}

pub async fn create_proxy(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<CreateProxyInput>,
) -> Result<(Code, Json<Value>), Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let name = p.name.trim();
    let url = p.url.trim();
    let gb_code = p.gb_code.trim();
    if !(1..=80).contains(&name.chars().count())
        || !valid_pull_url(url)
        || !(0..=2).contains(&p.rtp_type)
        || !valid_gb_code(gb_code)
    {
        return Err(Code::BAD_REQUEST);
    }
    if gb_code_taken(&a.db, gb_code, None, None).await? {
        return Err(Code::CONFLICT);
    }
    let id = random_hex16();
    let channel_id = random_hex32();
    let stream_id = format!("wvp_proxy_{id}");
    let ch_code = if gb_code.is_empty() {
        stream_id.as_str()
    } else {
        gb_code
    };
    let initial_status = if !p.enabled { "disabled" } else { "idle" };

    let mut tx = a.db.begin().await.map_err(internal)?;
    wvp_storage::db::query(
        "INSERT INTO channels(channel_id,device_id,code,name,parent,civil_code,business_group,source_type,status,revision) VALUES(?,?,?,?,?,'','','proxy','OFF',0)",
    )
    .bind(&channel_id)
    .bind(VIRTUAL_PROXY_DEVICE)
    .bind(ch_code)
    .bind(name)
    .bind(VIRTUAL_PROXY_DEVICE)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    wvp_storage::db::query(
        "INSERT INTO stream_proxies(id,channel_id,name,stream_id,url,rtp_type,enabled,on_demand,enable_hls,enable_mp4,gb_code,status) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(&id)
    .bind(&channel_id)
    .bind(name)
    .bind(&stream_id)
    .bind(url)
    .bind(p.rtp_type)
    .bind(i64::from(p.enabled))
    .bind(i64::from(p.on_demand))
    .bind(i64::from(p.enable_hls))
    .bind(i64::from(p.enable_mp4))
    .bind(gb_code)
    .bind(initial_status)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)?;

    let mut status = initial_status;
    if p.enabled && !p.on_demand {
        match a.streams.start_proxy_by_id(&a.db, &id).await {
            Ok(st) => status = st,
            Err(_) => status = "error",
        }
    }
    audit::record(
        &a.db,
        &actor,
        "stream.proxy.add",
        &id,
        &format!(
            "url={} on_demand={} gb={}",
            redact_url(url),
            p.on_demand,
            gb_code
        ),
    )
    .await;
    Ok((
        Code::CREATED,
        Json(json!({
            "id": id,
            "channel_id": channel_id,
            "name": name,
            "stream_id": stream_id,
            "url": redact_url(url),
            "rtp_type": p.rtp_type,
            "enabled": p.enabled,
            "on_demand": p.on_demand,
            "enable_hls": p.enable_hls,
            "enable_mp4": p.enable_mp4,
            "gb_code": gb_code,
            "status": status,
            "retries": 0,
            "last_error": "",
        })),
    ))
}

#[derive(Deserialize)]
pub struct UpdateProxyInput {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    rtp_type: Option<i64>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    on_demand: Option<bool>,
    #[serde(default)]
    enable_hls: Option<bool>,
    #[serde(default)]
    enable_mp4: Option<bool>,
    #[serde(default)]
    gb_code: Option<String>,
}

pub async fn update_proxy(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<UpdateProxyInput>,
) -> Result<Code, Code> {
    let row = wvp_storage::db::query(
        "SELECT channel_id,name,stream_id,url,rtp_type,enabled,on_demand,enable_hls,enable_mp4,gb_code FROM stream_proxies WHERE id=?",
    )
    .bind(&id)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?
    .ok_or(Code::NOT_FOUND)?;
    let channel_id: String = row.get("channel_id");
    let actor = auth::authorize(&a, &h, "device:add", &channel_id).await?;
    let stream_id: String = row.get("stream_id");

    let next_name = match p.name {
        Some(n) => {
            let t = n.trim();
            if !(1..=80).contains(&t.chars().count()) {
                return Err(Code::BAD_REQUEST);
            }
            t.to_owned()
        }
        None => row.get("name"),
    };
    let next_url = match p.url {
        Some(u) => {
            let t = u.trim();
            if t.is_empty() || t.contains(":***@") {
                row.get("url")
            } else if valid_pull_url(t) {
                t.to_owned()
            } else {
                return Err(Code::BAD_REQUEST);
            }
        }
        None => row.get("url"),
    };
    let next_rtp = match p.rtp_type {
        Some(v) if (0..=2).contains(&v) => v,
        Some(_) => return Err(Code::BAD_REQUEST),
        None => row.get("rtp_type"),
    };
    let next_enabled = p.enabled.unwrap_or(row.get::<i64, _>("enabled") != 0);
    let next_on_demand = p.on_demand.unwrap_or(row.get::<i64, _>("on_demand") != 0);
    let next_hls = p.enable_hls.unwrap_or(row.get::<i64, _>("enable_hls") != 0);
    let next_mp4 = p.enable_mp4.unwrap_or(row.get::<i64, _>("enable_mp4") != 0);
    let next_gb = match p.gb_code {
        Some(g) => {
            let t = g.trim();
            if !valid_gb_code(t) {
                return Err(Code::BAD_REQUEST);
            }
            t.to_owned()
        }
        None => row.get("gb_code"),
    };
    if gb_code_taken(&a.db, &next_gb, Some(&id), None).await? {
        return Err(Code::CONFLICT);
    }
    let ch_code = if next_gb.is_empty() {
        stream_id.as_str()
    } else {
        next_gb.as_str()
    };

    let mut tx = a.db.begin().await.map_err(internal)?;
    wvp_storage::db::query("UPDATE channels SET name=?,code=?,updated=CURRENT_TIMESTAMP WHERE channel_id=?")
        .bind(&next_name)
        .bind(ch_code)
        .bind(&channel_id)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    wvp_storage::db::query(
        "UPDATE stream_proxies SET name=?,url=?,rtp_type=?,enabled=?,on_demand=?,enable_hls=?,enable_mp4=?,gb_code=?,updated=CURRENT_TIMESTAMP WHERE id=?",
    )
    .bind(&next_name)
    .bind(&next_url)
    .bind(next_rtp)
    .bind(i64::from(next_enabled))
    .bind(i64::from(next_on_demand))
    .bind(i64::from(next_hls))
    .bind(i64::from(next_mp4))
    .bind(&next_gb)
    .bind(&id)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)?;

    if !next_enabled {
        let _ = a.streams.stop_proxy_by_id(&a.db, &id).await;
        a.live.revoke_channel(&channel_id).await;
    } else if !next_on_demand {
        let _ = a.streams.stop_proxy_by_id(&a.db, &id).await;
        let _ = a.streams.start_proxy_by_id(&a.db, &id).await;
    }
    audit::record(
        &a.db,
        &actor,
        "stream.proxy.update",
        &id,
        &format!(
            "enabled={} on_demand={} url={} gb={}",
            next_enabled,
            next_on_demand,
            redact_url(&next_url),
            next_gb
        ),
    )
    .await;
    Ok(Code::OK)
}

pub async fn start_proxy(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Code> {
    let ch: String = wvp_storage::db::query_scalar("SELECT channel_id FROM stream_proxies WHERE id=?")
        .bind(&id)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)?;
    let actor = auth::authorize(&a, &h, "device:add", &ch).await?;
    let status = a.streams.start_proxy_by_id(&a.db, &id).await?;
    audit::record(&a.db, &actor, "stream.proxy.start", &id, status).await;
    Ok(Json(json!({"status": status})))
}

pub async fn stop_proxy(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Code, Code> {
    let ch: String = wvp_storage::db::query_scalar("SELECT channel_id FROM stream_proxies WHERE id=?")
        .bind(&id)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)?;
    let actor = auth::authorize(&a, &h, "device:add", &ch).await?;
    a.streams.stop_proxy_by_id(&a.db, &id).await?;
    a.live.revoke_channel(&ch).await;
    audit::record(&a.db, &actor, "stream.proxy.stop", &id, "").await;
    Ok(Code::OK)
}

pub async fn delete_proxy(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Code, Code> {
    let ch: String = wvp_storage::db::query_scalar("SELECT channel_id FROM stream_proxies WHERE id=?")
        .bind(&id)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)?;
    let actor = auth::authorize(&a, &h, "device:add", &ch).await?;
    let _ = a.streams.stop_proxy_by_id(&a.db, &id).await;
    a.live.revoke_channel(&ch).await;
    let mut tx = a.db.begin().await.map_err(internal)?;
    wvp_storage::db::query("DELETE FROM stream_proxies WHERE id=?")
        .bind(&id)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    wvp_storage::db::query("DELETE FROM channels WHERE channel_id=?")
        .bind(&ch)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    audit::record(&a.db, &actor, "stream.proxy.delete", &id, "").await;
    Ok(Code::NO_CONTENT)
}

pub async fn list_push(
    State(a): State<App>,
    h: HeaderMap,
    Query(pq): Query<StreamListQuery>,
) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let (all_ch, allowed) = auth::allowed_channels_for_action(&a.db, &user, "device:list").await?;
    let rows = wvp_storage::db::query(
        "SELECT id,channel_id,name,stream_name,stream_id,publish_key,enabled,gb_code,online,last_publish,created,updated FROM push_streams ORDER BY created DESC, id DESC",
    )
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let media = a.streams.resolve_media().await;
    let kw = pq
        .q
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let status_f = pq
        .status
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let mut cnt_total = 0usize;
    let mut cnt_online = 0usize;
    let mut cnt_idle = 0usize;
    let mut cnt_disabled = 0usize;
    let mut out = Vec::new();
    for r in rows {
        let ch: String = r.get("channel_id");
        if !(all_ch || allowed.contains(&ch)) {
            continue;
        }
        let name: String = r.get("name");
        let stream_name: String = r.get("stream_name");
        let stream_id: String = r.get("stream_id");
        let raw_key: String = r.get("publish_key");
        let enabled = r.get::<i64, _>("enabled") != 0;
        let online = r.get::<i64, _>("online") != 0;
        let gb_code: String = r.get("gb_code");
        cnt_total += 1;
        if !enabled {
            cnt_disabled += 1;
        } else if online {
            cnt_online += 1;
        } else {
            cnt_idle += 1;
        }
        if !kw.is_empty()
            && !name.to_ascii_lowercase().contains(&kw)
            && !stream_name.to_ascii_lowercase().contains(&kw)
            && !stream_id.to_ascii_lowercase().contains(&kw)
            && !gb_code.to_ascii_lowercase().contains(&kw)
        {
            continue;
        }
        let status_ok = match status_f.as_str() {
            "" | "all" => true,
            "online" => enabled && online,
            "idle" => enabled && !online,
            "disabled" => !enabled,
            _ => true,
        };
        if !status_ok {
            continue;
        }
        let (rtmp_tmpl, rtsp_tmpl) = push_urls(media.as_ref(), &stream_id, "<key>");
        out.push(json!({
            "id": r.get::<String, _>("id"),
            "channel_id": ch,
            "name": name,
            "stream_name": stream_name,
            "stream_id": stream_id,
            "key_preview": mask_key(&raw_key),
            "rtmp_url_template": rtmp_tmpl,
            "rtsp_url_template": rtsp_tmpl,
            "enabled": enabled,
            "gb_code": gb_code,
            "online": online,
            "last_publish": r.get::<Option<i64>, _>("last_publish"),
            "created": r.get::<String, _>("created"),
            "updated": r.get::<String, _>("updated"),
        }));
    }
    if pq.page.is_some() || pq.page_size.is_some() {
        let total = out.len();
        let page_size = pq.page_size.unwrap_or(25).clamp(1, 200);
        let page = pq.page.unwrap_or(1).max(1);
        let start = (page - 1).saturating_mul(page_size).min(total);
        let end = (start + page_size).min(total);
        let slice = out.drain(start..end).collect::<Vec<_>>();
        return Ok(Json(json!({
            "items": slice,
            "total": total,
            "page": page,
            "page_size": page_size,
            "counts": {
                "total": cnt_total,
                "online": cnt_online,
                "idle": cnt_idle,
                "disabled": cnt_disabled,
            }
        })));
    }
    Ok(Json(Value::Array(out)))
}

#[derive(Deserialize)]
pub struct CreatePushInput {
    name: String,
    stream_name: String,
    #[serde(default = "yes")]
    enabled: bool,
    #[serde(default)]
    gb_code: String,
}

pub async fn create_push(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<CreatePushInput>,
) -> Result<(Code, Json<Value>), Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let name = p.name.trim();
    let stream_name = p.stream_name.trim();
    let gb_code = p.gb_code.trim();
    if !(1..=80).contains(&name.chars().count())
        || !valid_stream_name(stream_name)
        || !valid_gb_code(gb_code)
    {
        return Err(Code::BAD_REQUEST);
    }
    if gb_code_taken(&a.db, gb_code, None, None).await? {
        return Err(Code::CONFLICT);
    }
    let exists: bool =
        wvp_storage::db::query_scalar("SELECT EXISTS(SELECT 1 FROM push_streams WHERE stream_name=?)")
            .bind(stream_name)
            .fetch_one(&a.db)
            .await
            .map_err(internal)?;
    if exists {
        return Err(Code::CONFLICT);
    }
    let id = random_hex16();
    let channel_id = random_hex32();
    let stream_id = format!("wvp_push_{stream_name}");
    let publish_key = random_hex32();
    let ch_code = if gb_code.is_empty() {
        stream_id.as_str()
    } else {
        gb_code
    };

    let mut tx = a.db.begin().await.map_err(internal)?;
    wvp_storage::db::query(
        "INSERT INTO channels(channel_id,device_id,code,name,parent,civil_code,business_group,source_type,status,revision) VALUES(?,?,?,?,?,'','','push','OFF',0)",
    )
    .bind(&channel_id)
    .bind(VIRTUAL_PUSH_DEVICE)
    .bind(ch_code)
    .bind(name)
    .bind(VIRTUAL_PUSH_DEVICE)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    wvp_storage::db::query(
        "INSERT INTO push_streams(id,channel_id,name,stream_name,stream_id,publish_key,enabled,gb_code,online) VALUES(?,?,?,?,?,?,?,?,0)",
    )
    .bind(&id)
    .bind(&channel_id)
    .bind(name)
    .bind(stream_name)
    .bind(&stream_id)
    .bind(&publish_key)
    .bind(i64::from(p.enabled))
    .bind(gb_code)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)?;

    let media = a.streams.resolve_media().await;
    let (rtmp_url, rtsp_url) = push_urls(media.as_ref(), &stream_id, &publish_key);
    audit::record(
        &a.db,
        &actor,
        "stream.push.add",
        &id,
        &format!("stream={stream_id} gb={gb_code}"),
    )
    .await;
    Ok((
        Code::CREATED,
        Json(json!({
            "id": id,
            "channel_id": channel_id,
            "name": name,
            "stream_name": stream_name,
            "stream_id": stream_id,
            "publish_key": publish_key,
            "key_preview": mask_key(&publish_key),
            "rtmp_url": rtmp_url,
            "rtsp_url": rtsp_url,
            "enabled": p.enabled,
            "gb_code": gb_code,
            "online": false,
        })),
    ))
}

#[derive(Deserialize)]
pub struct UpdatePushInput {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    gb_code: Option<String>,
}

pub async fn update_push(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<UpdatePushInput>,
) -> Result<Code, Code> {
    let row = wvp_storage::db::query(
        "SELECT channel_id,name,stream_id,enabled,gb_code FROM push_streams WHERE id=?",
    )
    .bind(&id)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?
    .ok_or(Code::NOT_FOUND)?;
    let channel_id: String = row.get("channel_id");
    let actor = auth::authorize(&a, &h, "device:add", &channel_id).await?;
    let stream_id: String = row.get("stream_id");

    let next_name = match p.name {
        Some(n) => {
            let t = n.trim();
            if !(1..=80).contains(&t.chars().count()) {
                return Err(Code::BAD_REQUEST);
            }
            t.to_owned()
        }
        None => row.get("name"),
    };
    let next_enabled = p.enabled.unwrap_or(row.get::<i64, _>("enabled") != 0);
    let next_gb = match p.gb_code {
        Some(g) => {
            let t = g.trim();
            if !valid_gb_code(t) {
                return Err(Code::BAD_REQUEST);
            }
            t.to_owned()
        }
        None => row.get("gb_code"),
    };
    if gb_code_taken(&a.db, &next_gb, None, Some(&id)).await? {
        return Err(Code::CONFLICT);
    }
    let ch_code = if next_gb.is_empty() {
        stream_id.as_str()
    } else {
        next_gb.as_str()
    };

    let mut tx = a.db.begin().await.map_err(internal)?;
    wvp_storage::db::query("UPDATE channels SET name=?,code=?,updated=CURRENT_TIMESTAMP WHERE channel_id=?")
        .bind(&next_name)
        .bind(ch_code)
        .bind(&channel_id)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    wvp_storage::db::query(
        "UPDATE push_streams SET name=?,enabled=?,gb_code=?,updated=CURRENT_TIMESTAMP WHERE id=?",
    )
    .bind(&next_name)
    .bind(i64::from(next_enabled))
    .bind(&next_gb)
    .bind(&id)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)?;

    if !next_enabled {
        a.live.revoke_channel(&channel_id).await;
    }
    audit::record(
        &a.db,
        &actor,
        "stream.push.update",
        &id,
        &format!("enabled={next_enabled} gb={next_gb}"),
    )
    .await;
    Ok(Code::OK)
}

pub async fn reveal_push_key(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Code> {
    let row: Option<(String, String, String)> =
        wvp_storage::db::query_as("SELECT channel_id,stream_id,publish_key FROM push_streams WHERE id=?")
            .bind(&id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?;
    let Some((ch, stream_id, publish_key)) = row else {
        return Err(Code::NOT_FOUND);
    };
    let actor = auth::authorize(&a, &h, "device:add", &ch).await?;
    let media = a.streams.resolve_media().await;
    let (rtmp_url, rtsp_url) = push_urls(media.as_ref(), &stream_id, &publish_key);
    audit::record(&a.db, &actor, "stream.push.reveal", &id, &stream_id).await;
    Ok(Json(json!({
        "id": id,
        "stream_id": stream_id,
        "publish_key": publish_key,
        "rtmp_url": rtmp_url,
        "rtsp_url": rtsp_url,
    })))
}

pub async fn rotate_push_key(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Code> {
    let row: Option<(String, String)> =
        wvp_storage::db::query_as("SELECT channel_id,stream_id FROM push_streams WHERE id=?")
            .bind(&id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?;
    let Some((ch, stream_id)) = row else {
        return Err(Code::NOT_FOUND);
    };
    let actor = auth::authorize(&a, &h, "device:add", &ch).await?;
    let next_key = random_hex32();
    wvp_storage::db::query("UPDATE push_streams SET publish_key=?,updated=CURRENT_TIMESTAMP WHERE id=?")
        .bind(&next_key)
        .bind(&id)
        .execute(&a.db)
        .await
        .map_err(internal)?;
    let media = a.streams.resolve_media().await;
    let (rtmp_url, rtsp_url) = push_urls(media.as_ref(), &stream_id, &next_key);
    audit::record(&a.db, &actor, "stream.push.rotate", &id, &stream_id).await;
    Ok(Json(json!({
        "id": id,
        "stream_id": stream_id,
        "publish_key": next_key,
        "key_preview": mask_key(&next_key),
        "rtmp_url": rtmp_url,
        "rtsp_url": rtsp_url,
    })))
}

pub async fn delete_push(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Code, Code> {
    let ch: String = wvp_storage::db::query_scalar("SELECT channel_id FROM push_streams WHERE id=?")
        .bind(&id)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)?;
    let actor = auth::authorize(&a, &h, "device:add", &ch).await?;
    a.live.revoke_channel(&ch).await;
    let mut tx = a.db.begin().await.map_err(internal)?;
    wvp_storage::db::query("DELETE FROM push_streams WHERE id=?")
        .bind(&id)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    wvp_storage::db::query("DELETE FROM channels WHERE channel_id=?")
        .bind(&ch)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    audit::record(&a.db, &actor, "stream.push.delete", &id, "").await;
    Ok(Code::NO_CONTENT)
}

pub async fn reconcile(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "device:add", "*").await?;
    Ok(Json(a.streams.reconcile(&a.db).await))
}
