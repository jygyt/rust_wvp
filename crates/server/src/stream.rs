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
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use tokio::sync::Mutex;
use wvp_storage::DbPool;

pub const VIRTUAL_PROXY_DEVICE: &str = "virtual-proxy";
pub const VIRTUAL_PUSH_DEVICE: &str = "virtual-push";

#[derive(Default)]
struct Inner {
    operations: std::collections::HashMap<String, std::sync::Weak<Mutex<()>>>,
    #[cfg(test)]
    media_override: Option<Media>,
}

#[derive(Default, Clone)]
#[cfg_attr(not(test), allow(dead_code))]
pub struct StreamPool(Arc<Mutex<Inner>>, Arc<Mutex<()>>);

fn retry_time(retries: i64) -> i64 {
    now_epoch() + (15_i64 << retries.clamp(0, 5)).min(300)
}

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

    pub async fn resolve_candidates(
        &self,
        a: &App,
        zone: &str,
        preferred_node: Option<&str>,
    ) -> Vec<Media> {
        #[cfg(test)]
        {
            if let Some(m) = self.0.lock().await.media_override.clone() {
                return vec![m];
            }
        }
        let mut out = Vec::new();
        let pref = preferred_node.map(str::trim).filter(|s| !s.is_empty());
        if let Some(nid) = pref
            && let Some(m) = a.media.healthy_media_by_id(&a.db, nid, zone).await
        {
            out.push(m);
        }
        for cand in a.media.select_candidates(a, zone, None, None).await {
            if pref.is_some_and(|nid| cand.node_id() == nid) {
                continue;
            }
            out.push(cand);
        }
        out
    }

    pub async fn resolve_node_media(&self, a: &App, node_id: &str, zone: &str) -> Option<Media> {
        #[cfg(test)]
        {
            if let Some(m) = self.0.lock().await.media_override.clone() {
                return Some(m);
            }
        }
        if !node_id.trim().is_empty()
            && let Some(m) = a
                .media
                .media_by_id_for_zone(&a.db, node_id.trim(), zone)
                .await
        {
            return Some(m);
        }
        a.media
            .select_candidates(a, zone, None, None)
            .await
            .into_iter()
            .next()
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
        zlm_node: &str,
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
            "UPDATE push_streams SET online=1,last_publish=?,zlm_node=CASE WHEN ?!='' THEN ? ELSE zlm_node END,updated=CURRENT_TIMESTAMP WHERE stream_id=?",
        )
        .bind(now)
        .bind(zlm_node)
        .bind(zlm_node)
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

    pub async fn on_stream_changed(
        &self,
        db: &DbPool,
        stream_id: &str,
        online: bool,
        zlm_node: &str,
    ) {
        if stream_id.starts_with("wvp_push_") {
            let now = now_epoch();
            if online {
                let _ = wvp_storage::db::query(
                    "UPDATE push_streams SET online=1,last_publish=?,zlm_node=CASE WHEN ?!='' THEN ? ELSE zlm_node END,updated=CURRENT_TIMESTAMP WHERE stream_id=?",
                )
                .bind(now)
                .bind(zlm_node)
                .bind(zlm_node)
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
                "SELECT channel_id,enabled,on_demand FROM stream_proxies WHERE stream_id=? AND status NOT IN ('stop_pending','paused','disabled') AND (?='' OR zlm_node='' OR zlm_node=?)",
            )
            .bind(stream_id)
            .bind(zlm_node)
            .bind(zlm_node)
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
                        "UPDATE stream_proxies SET status=?,retries=0,retry_at=0,last_error='',last_online=?,updated=CURRENT_TIMESTAMP WHERE stream_id=? AND status NOT IN ('stop_pending','paused','disabled')",
                    )
                    .bind(next_status)
                    .bind(now_epoch())
                    .bind(stream_id)
                    .execute(db)
                    .await;
                } else {
                    let _ = wvp_storage::db::query(
                        "UPDATE stream_proxies SET status=?,updated=CURRENT_TIMESTAMP WHERE stream_id=? AND status NOT IN ('stop_pending','paused','disabled')",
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

    // Serialize ZLM calls and their database changes per proxy, never across cameras.
    async fn operation(&self, id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let mut inner = self.0.lock().await;
        let lock = match inner.operations.get(id).and_then(std::sync::Weak::upgrade) {
            Some(lock) => lock,
            None => {
                inner.operations.retain(|_, lock| lock.strong_count() > 0);
                let lock = Arc::new(Mutex::new(()));
                inner
                    .operations
                    .insert(id.to_owned(), Arc::downgrade(&lock));
                lock
            }
        };
        drop(inner);
        lock.lock_owned().await
    }

    pub async fn start_proxy_by_id(&self, a: &App, id: &str) -> Result<&'static str, Code> {
        let _guard = self.operation(id).await;
        self.start_locked(a, id).await
    }

    async fn start_locked(&self, a: &App, id: &str) -> Result<&'static str, Code> {
        let row = wvp_storage::db::query(
            "SELECT stream_id,url,rtp_type,enable_hls,enable_mp4,enabled,network_zone,zlm_node,proxy_key,status FROM stream_proxies WHERE id=?",
        )
        .bind(id)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)?;
        if row.get::<i64, _>("enabled") == 0 {
            return Err(Code::CONFLICT);
        }
        let status: String = row.get("status");
        if status == "stop_pending" {
            return Err(Code::CONFLICT);
        }
        if !row.get::<String, _>("proxy_key").is_empty() {
            match status.as_str() {
                "online" => return Ok("online"),
                "pulling" => return Ok("pulling"),
                "reconnecting" => return Ok("reconnecting"),
                _ => {}
            }
        }
        let stream_id: String = row.get("stream_id");
        let url: String = row.get("url");
        let rtp_type: i64 = row.get("rtp_type");
        let enable_hls = row.get::<i64, _>("enable_hls") != 0;
        let enable_mp4 = row.get::<i64, _>("enable_mp4") != 0;
        let zone: String = row.get("network_zone");
        let prev_node: String = row.get("zlm_node");
        let candidates = self
            .resolve_candidates(
                a,
                &zone,
                (!prev_node.is_empty()).then_some(prev_node.as_str()),
            )
            .await;
        if candidates.is_empty() {
            self.start_error(a, id, "无可用媒体节点").await?;
            return Err(Code::SERVICE_UNAVAILABLE);
        }
        for media in candidates {
            let _slot = a.media.reserve(media.node_id());
            if let Some(key) = media
                .add_stream_proxy(&stream_id, &url, rtp_type, enable_hls, enable_mp4)
                .await
            {
                self.save_binding(a, id, &media, &key, None).await?;
                return Ok("pulling");
            }
        }
        self.start_error(a, id, "拉流代理调用失败").await?;
        Err(Code::BAD_GATEWAY)
    }

    async fn save_binding(
        &self,
        a: &App,
        id: &str,
        media: &Media,
        key: &str,
        retry: Option<i64>,
    ) -> Result<(), Code> {
        let saved = async {
            let mut tx = a.db.begin().await.map_err(internal)?;
            // A probe may not yet have declared the previous node offline.
            wvp_storage::db::query(
                "INSERT INTO pending_proxy_stops(node_id,proxy_key,proxy_id,network_zone)
                 SELECT zlm_node,proxy_key,id,network_zone FROM stream_proxies
                 WHERE id=? AND zlm_node<>'' AND proxy_key<>'' AND (zlm_node<>? OR proxy_key<>?)
                 ON CONFLICT(node_id,proxy_key) DO NOTHING",
            ).bind(id).bind(media.node_id()).bind(key).execute(&mut tx).await.map_err(internal)?;
            let result = wvp_storage::db::query(
                "UPDATE stream_proxies SET proxy_key=?,zlm_node=?,status=?,retries=?,retry_at=?,last_error='',updated=CURRENT_TIMESTAMP WHERE id=?",
            )
            .bind(key)
            .bind(media.node_id())
            .bind(if retry.is_some() { "reconnecting" } else { "pulling" })
            .bind(retry.unwrap_or_default())
            .bind(retry.map(|n| retry_time(n-1)).unwrap_or_default())
            .bind(id)
            .execute(&mut tx).await.map_err(internal)?;
            if result.rows_affected() != 1 {return Err(Code::CONFLICT);}
            wvp_storage::db::query("DELETE FROM pending_proxy_stops WHERE node_id=? AND proxy_key=?")
                .bind(media.node_id()).bind(key).execute(&mut tx).await.map_err(internal)?;
            tx.commit().await.map_err(internal)?;
            Ok(())
        }.await;
        if saved.is_err() && !media.del_stream_proxy(key).await {
            tracing::error!(id, node = media.node_id(), "proxy compensation failed");
        }
        saved
    }

    async fn start_error(&self, a: &App, id: &str, message: &str) -> Result<(), Code> {
        wvp_storage::db::query(
            "UPDATE stream_proxies SET status='error',last_error=?,updated=CURRENT_TIMESTAMP WHERE id=?",
        )
        .bind(message)
        .bind(id)
        .execute(&a.db)
        .await
        .map_err(internal)?;
        Ok(())
    }

    pub async fn stop_proxy_by_id(&self, a: &App, id: &str) -> Result<(), Code> {
        let _guard = self.operation(id).await;
        self.stop_locked(a, id, true).await
    }

    async fn stop_locked(&self, a: &App, id: &str, manual: bool) -> Result<(), Code> {
        let row: Option<(String, String, String, i64, String, String)> = wvp_storage::db::query_as(
            "SELECT channel_id,stream_id,proxy_key,enabled,network_zone,zlm_node FROM stream_proxies WHERE id=?",
        )
        .bind(id)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?;
        let Some((channel_id, stream_id, proxy_key, enabled, zone, zlm_node)) = row else {
            return Err(Code::NOT_FOUND);
        };
        if !proxy_key.is_empty() || !zlm_node.is_empty() {
            // Never send a destructive request to a different node on lookup failure.
            let media = if zlm_node.is_empty() {
                self.resolve_node_media(a, "", &zone).await
            } else {
                a.media.media_by_id_for_zone(&a.db, &zlm_node, &zone).await
            }
            .ok_or(Code::SERVICE_UNAVAILABLE)?;
            let key = if proxy_key.is_empty() {
                format!("__defaultVhost__/rtp/{stream_id}")
            } else {
                proxy_key.clone()
            };
            if !media.del_stream_proxy(&key).await {
                return Err(Code::BAD_GATEWAY);
            }
        }
        let next_status = if enabled == 0 {
            "disabled"
        } else if manual {
            "paused"
        } else {
            "idle"
        };
        let mut tx = a.db.begin().await.map_err(internal)?;
        let changed = wvp_storage::db::query(
            "UPDATE stream_proxies SET proxy_key='',zlm_node='',status=?,retry_at=0,retries=0,last_error='',updated=CURRENT_TIMESTAMP WHERE id=? AND proxy_key=? AND zlm_node=?",
        )
        .bind(next_status)
        .bind(id)
        .bind(proxy_key)
        .bind(zlm_node)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
        if changed.rows_affected() == 0 {
            return Err(Code::CONFLICT);
        }
        wvp_storage::db::query(
            "UPDATE channels SET status='OFF',updated=CURRENT_TIMESTAMP WHERE channel_id=?",
        )
        .bind(channel_id)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
        tx.commit().await.map_err(internal)?;
        Ok(())
    }

    pub async fn ensure_proxy_for_live(
        &self,
        a: &App,
        channel_id: &str,
    ) -> Result<(String, Media, bool), Code> {
        let id: String =
            wvp_storage::db::query_scalar("SELECT id FROM stream_proxies WHERE channel_id=?")
                .bind(channel_id)
                .fetch_optional(&a.db)
                .await
                .map_err(internal)?
                .ok_or(Code::NOT_FOUND)?;
        let _guard = self.operation(&id).await;
        let row = wvp_storage::db::query(
            "SELECT id,stream_id,url,rtp_type,enable_hls,enable_mp4,enabled,on_demand,proxy_key,status,network_zone,zlm_node FROM stream_proxies WHERE channel_id=?",
        )
        .bind(channel_id)
        .fetch_optional(&a.db)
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
        let zone: String = row.get("network_zone");
        let zlm_node: String = row.get("zlm_node");

        if status == "paused" {
            return Err(Code::CONFLICT);
        }
        let need_start =
            proxy_key.is_empty() || matches!(status.as_str(), "idle" | "error" | "reconnecting");
        if !need_start && let Some(media) = self.resolve_node_media(a, &zlm_node, &zone).await {
            if status == "stop_pending" {
                wvp_storage::db::query(
                    "UPDATE stream_proxies SET status='pulling',last_error='' WHERE id=?",
                )
                .bind(&id)
                .execute(&a.db)
                .await
                .map_err(internal)?;
            }
            return Ok((stream_id, media, on_demand));
        }

        let candidates = self
            .resolve_candidates(
                a,
                &zone,
                (!zlm_node.is_empty()).then_some(zlm_node.as_str()),
            )
            .await;
        if candidates.is_empty() {
            return Err(Code::SERVICE_UNAVAILABLE);
        }
        for media in candidates {
            let _slot = a.media.reserve(media.node_id());
            if let Some(key) = media
                .add_stream_proxy(&stream_id, &url, rtp_type, enable_hls, enable_mp4)
                .await
            {
                self.save_binding(a, &id, &media, &key, None).await?;
                return Ok((stream_id, media, on_demand));
            }
        }
        Err(Code::BAD_GATEWAY)
    }

    pub async fn on_proxy_live_stopped(&self, a: &App, channel_id: &str) {
        match wvp_storage::db::query_scalar::<String>(
            "SELECT id FROM stream_proxies WHERE channel_id=? AND on_demand=1",
        )
        .bind(channel_id)
        .fetch_optional(&a.db)
        .await
        {
            Ok(Some(id)) => {
                let _guard = self.operation(&id).await;
                if let Err(code) = self.cleanup_locked(a, &id).await {
                    tracing::warn!(id, %code, "on-demand proxy cleanup failed");
                }
            }
            Ok(None) => {}
            Err(err) => tracing::warn!(%err, "proxy lookup failed"),
        }
    }

    async fn cleanup_locked(&self, a: &App, id: &str) -> Result<(), Code> {
        let bound: Option<String> = wvp_storage::db::query_scalar(
            "SELECT proxy_key FROM stream_proxies WHERE id=? AND on_demand=1 AND (proxy_key<>'' OR zlm_node<>'')",
        )
        .bind(id)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?;
        if bound.is_some()
            && let Err(code) = self.stop_locked(a, id, false).await
        {
            wvp_storage::db::query(
                "UPDATE stream_proxies SET status='stop_pending',last_error='停流失败，等待重试' WHERE id=? AND on_demand=1",
            )
            .bind(id)
            .execute(&a.db)
            .await
            .map_err(internal)?;
            return Err(code);
        }
        Ok(())
    }

    pub async fn push_info_for_live(
        &self,
        a: &App,
        channel_id: &str,
    ) -> Result<(String, Media), Code> {
        let row: Option<(String, i64, String, String)> = wvp_storage::db::query_as(
            "SELECT stream_id,enabled,network_zone,zlm_node FROM push_streams WHERE channel_id=?",
        )
        .bind(channel_id)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?;
        let Some((stream_id, enabled, zone, zlm_node)) = row else {
            return Err(Code::NOT_FOUND);
        };
        if enabled == 0 {
            return Err(Code::CONFLICT);
        }
        let media = self
            .resolve_node_media(a, &zlm_node, &zone)
            .await
            .ok_or(Code::SERVICE_UNAVAILABLE)?;
        Ok((stream_id, media))
    }

    async fn cleanup_detached(&self, a: &App) -> Result<u64, Code> {
        let tasks = wvp_storage::db::query(
            "SELECT p.proxy_id,p.node_id,p.proxy_key,p.network_zone,p.retries FROM pending_proxy_stops p
             JOIN media_nodes n ON n.id=p.node_id WHERE p.retry_at<=? AND n.enabled=1 AND n.status='online'
             ORDER BY p.retry_at,p.node_id,p.proxy_key LIMIT 32",
        ).bind(now_epoch()).fetch_all(&a.db).await.map_err(internal)?;
        let mut failed = 0;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        for task in tasks {
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            let id: String = task.get("proxy_id");
            let node: String = task.get("node_id");
            let key: String = task.get("proxy_key");
            let zone: String = task.get("network_zone");
            let _guard = self.operation(&id).await;
            // Recheck after waiting. A new start may have reclaimed this exact ZLM key.
            let pending: bool = wvp_storage::db::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM pending_proxy_stops WHERE node_id=? AND proxy_key=? AND proxy_id=?)",
            ).bind(&node).bind(&key).bind(&id).fetch_one(&a.db).await.map_err(internal)?;
            if !pending {
                continue;
            }
            let reused: bool = wvp_storage::db::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM stream_proxies WHERE zlm_node=? AND proxy_key=?)",
            )
            .bind(&node)
            .bind(&key)
            .fetch_one(&a.db)
            .await
            .map_err(internal)?;
            if !reused
                && !(match a.media.healthy_media_by_id(&a.db, &node, &zone).await {
                    Some(media) => media.del_stream_proxy(&key).await,
                    None => false,
                })
            {
                failed += 1;
                wvp_storage::db::query("UPDATE pending_proxy_stops SET retries=retries+1,retry_at=? WHERE node_id=? AND proxy_key=?")
                    .bind(retry_time(task.get("retries"))).bind(node).bind(key).execute(&a.db).await.map_err(internal)?;
                continue;
            }
            wvp_storage::db::query(
                "DELETE FROM pending_proxy_stops WHERE node_id=? AND proxy_key=?",
            )
            .bind(node)
            .bind(key)
            .execute(&a.db)
            .await
            .map_err(internal)?;
        }
        Ok(failed)
    }

    pub async fn reconcile(&self, a: &App) -> Value {
        let _pass = self.1.lock().await;
        let ids = match wvp_storage::db::query_scalar::<String>(
            "SELECT id FROM stream_proxies WHERE ((enabled=1 AND on_demand=0 AND status<>'paused') OR status='stop_pending') AND retry_at<=?",
        ).bind(now_epoch()).fetch_all(&a.db).await {
            Ok(ids) => ids,
            Err(err) => {
                tracing::error!(%err, "proxy reconciliation lookup failed");
                return json!({"checked":0,"online":0,"reconnected":0,"failed":1});
            }
        };
        let checked = ids.len();
        let mut pending = ids.into_iter();
        let mut tasks = tokio::task::JoinSet::new();
        let (mut online, mut reconnected, mut failed) = (0, 0, 0);
        loop {
            while tasks.len() < 8 {
                let Some(id) = pending.next() else { break };
                let app = a.clone();
                tasks.spawn(async move { app.streams.reconcile_one(&app, &id).await });
            }
            match tasks.join_next().await {
                None => break,
                Some(Ok(Ok("online"))) => online += 1,
                Some(Ok(Ok("reconnecting"))) => reconnected += 1,
                Some(Ok(Ok(_))) => {}
                Some(Ok(Err(_))) => failed += 1,
                Some(Err(err)) => {
                    tracing::error!(%err, "proxy reconciliation task failed");
                    failed += 1;
                }
            }
        }
        let cleanup_failed = self.cleanup_detached(a).await.unwrap_or_else(|code| {
            tracing::warn!(%code, "detached proxy cleanup failed");
            1
        });
        json!({"cleanup_failed":cleanup_failed,"checked":checked,"online":online,"reconnected":reconnected,"failed":failed})
    }

    async fn reconcile_one(&self, a: &App, id: &str) -> Result<&'static str, Code> {
        let _guard = self.operation(id).await;
        let Some(r) = wvp_storage::db::query(
            "SELECT channel_id,stream_id,url,rtp_type,enable_hls,enable_mp4,retries,network_zone,zlm_node,on_demand FROM stream_proxies WHERE id=? AND ((enabled=1 AND on_demand=0 AND status<>'paused') OR status='stop_pending') AND retry_at<=?",
        )
        .bind(id)
        .bind(now_epoch())
        .fetch_optional(&a.db).await.map_err(internal)? else {return Ok("skipped")};
        let stream_id: String = r.get("stream_id");
        let retries: i64 = r.get("retries");
        if r.get::<i64, _>("on_demand") != 0 {
            if !a.live.has_stream(&stream_id).await
                && let Err(code) = self.cleanup_locked(a, id).await
            {
                self.defer_retry(a, id, retries, "stop_pending", "停流失败，等待重试")
                    .await?;
                return Err(code);
            }
            return Ok("skipped");
        }
        let channel_id: String = r.get("channel_id");
        let url: String = r.get("url");
        let rtp_type: i64 = r.get("rtp_type");
        let enable_hls = r.get::<i64, _>("enable_hls") != 0;
        let enable_mp4 = r.get::<i64, _>("enable_mp4") != 0;
        let zone: String = r.get("network_zone");
        let zlm_node: String = r.get("zlm_node");
        let current_media = if !zlm_node.is_empty() {
            a.media.healthy_media_by_id(&a.db, &zlm_node, &zone).await
        } else {
            None
        };
        #[cfg(test)]
        let current_media = match self.0.lock().await.media_override.clone() {
            Some(m) => Some(m),
            None => current_media,
        };

        if let Some(ref media) = current_media
            && media.online(&stream_id).await == Some(true)
        {
            let mut tx = a.db.begin().await.map_err(internal)?;
            wvp_storage::db::query(
                    "UPDATE stream_proxies SET status='online',retries=0,retry_at=0,last_error='',last_online=?,updated=CURRENT_TIMESTAMP WHERE id=?",
                )
                .bind(now_epoch())
                .bind(id)
                .execute(&mut tx)
                .await.map_err(internal)?;
            wvp_storage::db::query(
                "UPDATE channels SET status='ON',updated=CURRENT_TIMESTAMP WHERE channel_id=?",
            )
            .bind(&channel_id)
            .execute(&mut tx)
            .await
            .map_err(internal)?;
            tx.commit().await.map_err(internal)?;
            return Ok("online");
        }

        wvp_storage::db::query(
            "UPDATE channels SET status='OFF',updated=CURRENT_TIMESTAMP WHERE channel_id=?",
        )
        .bind(&channel_id)
        .execute(&a.db)
        .await
        .map_err(internal)?;
        let next_retries = retries + 1;
        let candidates = self
            .resolve_candidates(
                a,
                &zone,
                (!zlm_node.is_empty()).then_some(zlm_node.as_str()),
            )
            .await;

        for media in candidates {
            let _slot = a.media.reserve(media.node_id());
            if let Some(key) = media
                .add_stream_proxy(&stream_id, &url, rtp_type, enable_hls, enable_mp4)
                .await
            {
                self.save_binding(a, id, &media, &key, Some(next_retries))
                    .await?;
                return Ok("reconnecting");
            }
        }
        self.defer_retry(a, id, retries, "error", "重连拉流失败")
            .await?;
        Err(Code::BAD_GATEWAY)
    }

    async fn defer_retry(
        &self,
        a: &App,
        id: &str,
        retries: i64,
        status: &str,
        message: &str,
    ) -> Result<(), Code> {
        wvp_storage::db::query("UPDATE stream_proxies SET status=?,retries=?,retry_at=?,last_error=?,updated=CURRENT_TIMESTAMP WHERE id=?")
            .bind(status).bind(retries+1).bind(retry_time(retries)).bind(message).bind(id)
            .execute(&a.db).await.map_err(internal)?;
        Ok(())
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
        "SELECT id,channel_id,name,stream_id,url,rtp_type,enabled,on_demand,enable_hls,enable_mp4,gb_code,network_zone,zlm_node,status,retries,last_error,last_online,created,updated FROM stream_proxies ORDER BY created DESC, id DESC",
    )
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let kw =
        pq.q.as_deref()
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
            "idle" | "paused" => cnt_idle += 1,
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
            "idle" => matches!(status.as_str(), "idle" | "paused"),
            "error" => matches!(status.as_str(), "error" | "disabled" | "stop_pending"),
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
            "network_zone": r.get::<String, _>("network_zone"),
            "zlm_node": r.get::<String, _>("zlm_node"),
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
fn default_zone() -> String {
    "lan".into()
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
    #[serde(default = "default_zone")]
    network_zone: String,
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
    let zone = p.network_zone.trim();
    if !(1..=80).contains(&name.chars().count())
        || !valid_pull_url(url)
        || !(0..=2).contains(&p.rtp_type)
        || !valid_gb_code(gb_code)
        || !crate::media_pool::valid_zone(zone)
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
        "INSERT INTO stream_proxies(id,channel_id,name,stream_id,url,rtp_type,enabled,on_demand,enable_hls,enable_mp4,gb_code,network_zone,status) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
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
    .bind(zone)
    .bind(initial_status)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)?;

    let mut status = initial_status;
    if p.enabled && !p.on_demand {
        match a.streams.start_proxy_by_id(&a, &id).await {
            Ok(st) => status = st,
            Err(_) => status = "error",
        }
    }
    let (zlm_node, last_error): (String, String) =
        wvp_storage::db::query_as("SELECT zlm_node,last_error FROM stream_proxies WHERE id=?")
            .bind(&id)
            .fetch_optional(&a.db)
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
    audit::record(
        &a.db,
        &actor,
        "stream.proxy.add",
        &id,
        &format!(
            "url={} on_demand={} zone={} gb={}",
            redact_url(url),
            p.on_demand,
            zone,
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
            "network_zone": zone,
            "zlm_node": zlm_node,
            "status": status,
            "retries": 0,
            "last_error": last_error,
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
    #[serde(default)]
    network_zone: Option<String>,
}

pub async fn update_proxy(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<UpdateProxyInput>,
) -> Result<Code, Code> {
    let _guard = a.streams.operation(&id).await;
    let row = wvp_storage::db::query(
        "SELECT channel_id,name,stream_id,url,rtp_type,enabled,on_demand,enable_hls,enable_mp4,gb_code,network_zone,status FROM stream_proxies WHERE id=?",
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
    let next_zone = match p.network_zone {
        Some(z) => {
            let t = z.trim();
            if !crate::media_pool::valid_zone(t) {
                return Err(Code::BAD_REQUEST);
            }
            t.to_owned()
        }
        None => row.get("network_zone"),
    };
    if gb_code_taken(&a.db, &next_gb, Some(&id), None).await? {
        return Err(Code::CONFLICT);
    }
    let ch_code = if next_gb.is_empty() {
        stream_id.as_str()
    } else {
        next_gb.as_str()
    };

    let changed = (next_enabled && !next_on_demand && row.get::<String, _>("status") == "error")
        || next_url != row.get::<String, _>("url")
        || next_zone != row.get::<String, _>("network_zone")
        || next_rtp != row.get::<i64, _>("rtp_type")
        || next_hls != (row.get::<i64, _>("enable_hls") != 0)
        || next_mp4 != (row.get::<i64, _>("enable_mp4") != 0)
        || next_enabled != (row.get::<i64, _>("enabled") != 0)
        || next_on_demand != (row.get::<i64, _>("on_demand") != 0);
    if changed || !next_enabled {
        // Stop with the original zone and binding before publishing new settings.
        a.streams.stop_locked(&a, &id, false).await?;
        a.live.revoke_channel(&channel_id).await;
    }

    let mut tx = a.db.begin().await.map_err(internal)?;
    wvp_storage::db::query(
        "UPDATE channels SET name=?,code=?,updated=CURRENT_TIMESTAMP WHERE channel_id=?",
    )
    .bind(&next_name)
    .bind(ch_code)
    .bind(&channel_id)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    wvp_storage::db::query(
        "UPDATE stream_proxies SET name=?,url=?,rtp_type=?,enabled=?,on_demand=?,enable_hls=?,enable_mp4=?,gb_code=?,network_zone=?,status=CASE WHEN ?=1 THEN ? ELSE status END,updated=CURRENT_TIMESTAMP WHERE id=?",
    )
    .bind(&next_name)
    .bind(&next_url)
    .bind(next_rtp)
    .bind(i64::from(next_enabled))
    .bind(i64::from(next_on_demand))
    .bind(i64::from(next_hls))
    .bind(i64::from(next_mp4))
    .bind(&next_gb)
    .bind(&next_zone)
    .bind(i64::from(changed || !next_enabled))
    .bind(if !next_enabled { "disabled" } else if row.get::<String,_>("status") == "paused" { "paused" } else { "idle" })
    .bind(&id)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)?;

    let restart =
        if changed && next_enabled && !next_on_demand && row.get::<String, _>("status") != "paused"
        {
            a.streams.start_locked(&a, &id).await.map(|_| ())
        } else {
            Ok(())
        };
    audit::record(
        &a.db,
        &actor,
        "stream.proxy.update",
        &id,
        &format!(
            "enabled={} on_demand={} zone={} url={} gb={}",
            next_enabled,
            next_on_demand,
            next_zone,
            redact_url(&next_url),
            next_gb
        ),
    )
    .await;
    restart?;
    Ok(Code::OK)
}

pub async fn start_proxy(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Code> {
    let ch: String =
        wvp_storage::db::query_scalar("SELECT channel_id FROM stream_proxies WHERE id=?")
            .bind(&id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?
            .ok_or(Code::NOT_FOUND)?;
    let actor = auth::authorize(&a, &h, "device:add", &ch).await?;
    let status = a.streams.start_proxy_by_id(&a, &id).await?;
    audit::record(&a.db, &actor, "stream.proxy.start", &id, status).await;
    Ok(Json(json!({"status": status})))
}

pub async fn stop_proxy(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Code, Code> {
    let ch: String =
        wvp_storage::db::query_scalar("SELECT channel_id FROM stream_proxies WHERE id=?")
            .bind(&id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?
            .ok_or(Code::NOT_FOUND)?;
    let actor = auth::authorize(&a, &h, "device:add", &ch).await?;
    a.streams.stop_proxy_by_id(&a, &id).await?;
    a.live.revoke_channel(&ch).await;
    audit::record(&a.db, &actor, "stream.proxy.stop", &id, "").await;
    Ok(Code::OK)
}

pub async fn delete_proxy(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Code, Code> {
    let ch: String =
        wvp_storage::db::query_scalar("SELECT channel_id FROM stream_proxies WHERE id=?")
            .bind(&id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?
            .ok_or(Code::NOT_FOUND)?;
    let actor = auth::authorize(&a, &h, "device:add", &ch).await?;
    let _guard = a.streams.operation(&id).await;
    a.streams.stop_locked(&a, &id, false).await?;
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
        "SELECT id,channel_id,name,stream_name,stream_id,publish_key,enabled,gb_code,network_zone,zlm_node,online,last_publish,created,updated FROM push_streams ORDER BY created DESC, id DESC",
    )
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let kw =
        pq.q.as_deref()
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
        let zone: String = r.get("network_zone");
        let zlm_node: String = r.get("zlm_node");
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
        let media = a.streams.resolve_node_media(&a, &zlm_node, &zone).await;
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
            "network_zone": zone,
            "zlm_node": zlm_node,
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
    #[serde(default = "default_zone")]
    network_zone: String,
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
    let zone = p.network_zone.trim();
    if !(1..=80).contains(&name.chars().count())
        || !valid_stream_name(stream_name)
        || !valid_gb_code(gb_code)
        || !crate::media_pool::valid_zone(zone)
    {
        return Err(Code::BAD_REQUEST);
    }
    if gb_code_taken(&a.db, gb_code, None, None).await? {
        return Err(Code::CONFLICT);
    }
    let exists: bool = wvp_storage::db::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM push_streams WHERE stream_name=?)",
    )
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
    let media = a.streams.resolve_node_media(&a, "", zone).await;
    let target_node = media
        .as_ref()
        .map(|m| m.node_id().to_owned())
        .unwrap_or_default();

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
        "INSERT INTO push_streams(id,channel_id,name,stream_name,stream_id,publish_key,enabled,gb_code,network_zone,zlm_node,online) VALUES(?,?,?,?,?,?,?,?,?,?,0)",
    )
    .bind(&id)
    .bind(&channel_id)
    .bind(name)
    .bind(stream_name)
    .bind(&stream_id)
    .bind(&publish_key)
    .bind(i64::from(p.enabled))
    .bind(gb_code)
    .bind(zone)
    .bind(&target_node)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)?;

    let (rtmp_url, rtsp_url) = push_urls(media.as_ref(), &stream_id, &publish_key);
    audit::record(
        &a.db,
        &actor,
        "stream.push.add",
        &id,
        &format!("stream={stream_id} zone={zone} gb={gb_code}"),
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
            "network_zone": zone,
            "zlm_node": target_node,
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
    #[serde(default)]
    network_zone: Option<String>,
}

pub async fn update_push(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<UpdatePushInput>,
) -> Result<Code, Code> {
    let row = wvp_storage::db::query(
        "SELECT channel_id,name,stream_id,enabled,gb_code,network_zone FROM push_streams WHERE id=?",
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
    let next_zone = match p.network_zone {
        Some(z) => {
            let t = z.trim();
            if !crate::media_pool::valid_zone(t) {
                return Err(Code::BAD_REQUEST);
            }
            t.to_owned()
        }
        None => row.get("network_zone"),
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
    wvp_storage::db::query(
        "UPDATE channels SET name=?,code=?,updated=CURRENT_TIMESTAMP WHERE channel_id=?",
    )
    .bind(&next_name)
    .bind(ch_code)
    .bind(&channel_id)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    wvp_storage::db::query(
        "UPDATE push_streams SET name=?,enabled=?,gb_code=?,network_zone=?,updated=CURRENT_TIMESTAMP WHERE id=?",
    )
    .bind(&next_name)
    .bind(i64::from(next_enabled))
    .bind(&next_gb)
    .bind(&next_zone)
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
        &format!("enabled={next_enabled} zone={next_zone} gb={next_gb}"),
    )
    .await;
    Ok(Code::OK)
}

pub async fn reveal_push_key(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Code> {
    let row: Option<(String, String, String, String, String)> = wvp_storage::db::query_as(
        "SELECT channel_id,stream_id,publish_key,network_zone,zlm_node FROM push_streams WHERE id=?",
    )
    .bind(&id)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?;
    let Some((ch, stream_id, publish_key, zone, zlm_node)) = row else {
        return Err(Code::NOT_FOUND);
    };
    let actor = auth::authorize(&a, &h, "device:add", &ch).await?;
    let media = a.streams.resolve_node_media(&a, &zlm_node, &zone).await;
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
    let row: Option<(String, String, String, String)> = wvp_storage::db::query_as(
        "SELECT channel_id,stream_id,network_zone,zlm_node FROM push_streams WHERE id=?",
    )
    .bind(&id)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?;
    let Some((ch, stream_id, zone, zlm_node)) = row else {
        return Err(Code::NOT_FOUND);
    };
    let actor = auth::authorize(&a, &h, "device:add", &ch).await?;
    let next_key = random_hex32();
    wvp_storage::db::query(
        "UPDATE push_streams SET publish_key=?,updated=CURRENT_TIMESTAMP WHERE id=?",
    )
    .bind(&next_key)
    .bind(&id)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    let media = a.streams.resolve_node_media(&a, &zlm_node, &zone).await;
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
    let ch: String =
        wvp_storage::db::query_scalar("SELECT channel_id FROM push_streams WHERE id=?")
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
    Ok(Json(a.streams.reconcile(&a).await))
}
