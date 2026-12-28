//! Voice broadcast (GB/T 28181 Broadcast) and two-way intercom with per-channel exclusive lock.
use crate::{App, Code, audit, auth, internal, sip, token, zlm::Media};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use tokio::sync::Mutex;
use tokio::time::Instant;

const TALK_TTL: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TalkMode {
    #[default]
    Broadcast,
    Sendrecv,
}

impl TalkMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Broadcast => "broadcast",
            Self::Sendrecv => "sendrecv",
        }
    }
}

struct TalkSession {
    device_id: String,
    channel_code: String,
    stream: String,
    ssrc: String,
    mode: TalkMode,
    lease: String,
    owner: String,
    account: String,
    since_ms: u64,
    expires: Instant,
    talk_tokens: Vec<(String, Instant)>,
    media: Option<Media>,
    zlm_sessions: HashSet<String>,
    device_connected: bool,
    dialog: Option<sip::DialogSnapshot>,
}

#[derive(Default)]
struct Inner {
    sessions: HashMap<String, TalkSession>,
    #[cfg(test)]
    media_override: Option<Media>,
}

#[derive(Default, Clone)]
pub struct TalkPool(Arc<Mutex<Inner>>);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn rand_hex() -> String {
    format!("{:032x}", rand::random::<u128>())
}

async fn teardown_session(presence: &sip::Shared, s: TalkSession) {
    if let Some(media) = s.media {
        let _ = media.stop_send_rtp(&s.stream, &s.ssrc).await;
        for sid in s.zlm_sessions {
            let _ = media.kick(&sid).await;
        }
        let _ = media.close(&s.stream).await;
    }
    if let Some(snap) = s.dialog {
        sip::talk::send_bye(presence, &snap).await;
    } else if s.mode == TalkMode::Broadcast {
        sip::talk::cancel_broadcast(presence, &s.device_id, &s.channel_code).await;
    }
}

impl TalkPool {
    #[cfg(test)]
    pub async fn set_media_override_for_test(&self, media: Media) {
        self.0.lock().await.media_override = Some(media);
    }

    async fn resolve_candidates(&self, a: &App, zone: &str) -> Vec<Media> {
        #[cfg(test)]
        {
            if let Some(m) = self.0.lock().await.media_override.clone() {
                return vec![m];
            }
        }
        a.media.select_candidates(a, zone, None, None).await
    }

    pub async fn active_count_by_node(&self) -> HashMap<String, usize> {
        let mut counts = HashMap::new();
        let inner = self.0.lock().await;
        for s in inner.sessions.values() {
            if let Some(ref m) = s.media
                && !m.node_id().is_empty()
            {
                *counts.entry(m.node_id().to_owned()).or_insert(0) += 1;
            }
        }
        counts
    }

    pub async fn sessions_for_node(&self, node_id: &str) -> Vec<Value> {
        if node_id.is_empty() {
            return Vec::new();
        }
        let inner = self.0.lock().await;
        inner
            .sessions
            .iter()
            .filter(|(_, s)| s.media.as_ref().is_some_and(|m| m.node_id() == node_id))
            .map(|(ch, s)| {
                json!({
                    "kind": "talk",
                    "channel_id": ch,
                    "stream_id": s.stream,
                    "account": s.account,
                    "mode": s.mode.as_str(),
                    "device_connected": s.device_connected,
                })
            })
            .collect()
    }

    pub async fn evict_node(&self, presence: &sip::Shared, node_id: &str) -> usize {
        if node_id.is_empty() {
            return 0;
        }
        let removed: Vec<TalkSession> = {
            let mut inner = self.0.lock().await;
            let keys: Vec<String> = inner
                .sessions
                .iter()
                .filter(|(_, s)| s.media.as_ref().is_some_and(|m| m.node_id() == node_id))
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter()
                .filter_map(|k| inner.sessions.remove(&k))
                .collect()
        };
        let count = removed.len();
        for s in removed {
            teardown_session(presence, s).await;
        }
        count
    }

    async fn sweep_expired(&self, presence: &sip::Shared) {
        let expired: Vec<TalkSession> = {
            let mut inner = self.0.lock().await;
            let now = Instant::now();
            let keys: Vec<String> = inner
                .sessions
                .iter()
                .filter(|(_, s)| s.expires <= now)
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter()
                .filter_map(|k| inner.sessions.remove(&k))
                .collect()
        };
        for s in expired {
            teardown_session(presence, s).await;
        }
    }

    pub async fn authorize_publish(&self, stream: &str, talk_token: &str) -> bool {
        let mut inner = self.0.lock().await;
        let now = Instant::now();
        let Some(s) = inner
            .sessions
            .values_mut()
            .find(|s| s.stream == stream && s.expires > now)
        else {
            return false;
        };
        s.talk_tokens.retain(|(_, exp)| *exp > now);
        if let Some(pos) = s
            .talk_tokens
            .iter()
            .position(|(t, _)| bool::from(t.as_bytes().ct_eq(talk_token.as_bytes())))
        {
            s.talk_tokens.remove(pos);
            true
        } else {
            false
        }
    }

    pub async fn logout(&self, presence: &sip::Shared, owner: &str) {
        let removed: Vec<TalkSession> = {
            let mut inner = self.0.lock().await;
            let keys: Vec<String> = inner
                .sessions
                .iter()
                .filter(|(_, s)| s.owner == owner)
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter()
                .filter_map(|k| inner.sessions.remove(&k))
                .collect()
        };
        for s in removed {
            teardown_session(presence, s).await;
        }
    }

    pub async fn revoke_account(&self, presence: &sip::Shared, account: &str) {
        let removed: Vec<TalkSession> = {
            let mut inner = self.0.lock().await;
            let keys: Vec<String> = inner
                .sessions
                .iter()
                .filter(|(_, s)| s.account == account)
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter()
                .filter_map(|k| inner.sessions.remove(&k))
                .collect()
        };
        for s in removed {
            teardown_session(presence, s).await;
        }
    }

    pub async fn reconcile_account(
        &self,
        presence: &sip::Shared,
        account: &str,
        allow_all_play: bool,
        allowed_play: &HashSet<String>,
        allow_all_ptz: bool,
        allowed_ptz: &HashSet<String>,
    ) {
        if allow_all_play && allow_all_ptz {
            return;
        }
        let removed: Vec<TalkSession> = {
            let mut inner = self.0.lock().await;
            let keys: Vec<String> = inner
                .sessions
                .iter()
                .filter(|(ch, s)| {
                    if s.account != account {
                        return false;
                    }
                    let play_ok = allow_all_play || allowed_play.contains(*ch);
                    let ptz_ok = allow_all_ptz || allowed_ptz.contains(*ch);
                    !(play_ok && ptz_ok)
                })
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter()
                .filter_map(|k| inner.sessions.remove(&k))
                .collect()
        };
        for s in removed {
            teardown_session(presence, s).await;
        }
    }
}

pub async fn status(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "live:play", &channel_id).await?;
    let owner = token(&h)?;
    a.talk.sweep_expired(&a.presence).await;
    let inner = a.talk.0.lock().await;
    let now = Instant::now();
    if let Some(s) = inner.sessions.get(&channel_id) {
        Ok(Json(json!({
            "active": true,
            "holder": s.account,
            "mode": s.mode.as_str(),
            "mine": s.owner == owner.as_str(),
            "device_connected": s.device_connected,
            "since_ms": s.since_ms,
            "ttl_secs": s.expires.saturating_duration_since(now).as_secs(),
        })))
    } else {
        Ok(Json(json!({ "active": false })))
    }
}

#[derive(Deserialize)]
pub struct StartInput {
    #[serde(default)]
    mode: TalkMode,
}

pub async fn start(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<StartInput>,
) -> Result<(Code, Json<Value>), (Code, Json<Value>)> {
    let err = |c: Code, msg: &str| (c, Json(json!({ "error": msg })));
    let actor = auth::authorize(&a, &h, "ptz:control", &channel_id)
        .await
        .map_err(|c| err(c, "forbidden"))?;
    auth::authorize(&a, &h, "live:play", &channel_id)
        .await
        .map_err(|c| err(c, "forbidden"))?;
    let owner = token(&h).map_err(|c| err(c, "unauthorized"))?;
    a.talk.sweep_expired(&a.presence).await;

    let (device_id, channel_code): (String, String) =
        wvp_storage::db::query_as("SELECT device_id,code FROM channels WHERE channel_id=?")
            .bind(&channel_id)
            .fetch_optional(&a.db)
            .await
            .map_err(|e| err(internal(e), "db_error"))?
            .ok_or_else(|| err(Code::NOT_FOUND, "channel_not_found"))?;

    let domain = a
        .presence
        .read()
        .await
        .ssrc_domain(&device_id)
        .ok_or_else(|| err(Code::CONFLICT, "device_offline"))?;

    let dev_zone: String =
        wvp_storage::db::query_scalar("SELECT network_zone FROM devices WHERE id=?")
            .bind(&device_id)
            .fetch_optional(&a.db)
            .await
            .map_err(|e| err(internal(e), "db_error"))?
            .unwrap_or_else(|| "lan".into());

    let candidates = a.talk.resolve_candidates(&a, &dev_zone).await;
    let Some(first_media) = candidates.first().cloned() else {
        return Err(err(Code::SERVICE_UNAVAILABLE, "media_unavailable"));
    };

    let stream = format!("wvp_talk_{}", rand_hex());
    let ssrc = format!("0{domain}{:04}", rand::random::<u32>() % 10000);
    let lease = rand_hex();
    let talk_token = rand_hex();
    let since_ms = now_ms();
    let now = Instant::now();

    // Acquire exclusive per-channel lock atomically.
    {
        let mut inner = a.talk.0.lock().await;
        if let Some(existing) = inner.sessions.get(&channel_id)
            && existing.expires > now
        {
            return Err((
                Code::CONFLICT,
                Json(json!({
                    "error": "occupied",
                    "holder": existing.account,
                    "mode": existing.mode.as_str(),
                    "since_ms": existing.since_ms,
                })),
            ));
        }
        inner.sessions.insert(
            channel_id.clone(),
            TalkSession {
                device_id: device_id.clone(),
                channel_code: channel_code.clone(),
                stream: stream.clone(),
                ssrc: ssrc.clone(),
                mode: p.mode,
                lease: lease.clone(),
                owner: owner.as_str().to_owned(),
                account: actor.clone(),
                since_ms,
                expires: now + TALK_TTL,
                talk_tokens: vec![(talk_token.clone(), now + Duration::from_secs(30))],
                media: Some(first_media),
                zlm_sessions: HashSet::new(),
                device_connected: false,
                dialog: None,
            },
        );
    }

    let mut chosen = None;
    for cand in candidates {
        let _resv = a.media.reserve(cand.node_id());
        if let Some(port) = cand.open(&stream, &ssrc).await
            && port > 0
        {
            chosen = Some((cand, port));
            break;
        }
    }
    let Some((media, recv_port)) = chosen else {
        let removed = a.talk.0.lock().await.sessions.remove(&channel_id);
        if let Some(s) = removed {
            teardown_session(&a.presence, s).await;
        }
        return Err(err(Code::SERVICE_UNAVAILABLE, "rtp_port_failed"));
    };
    if let Some(s) = a.talk.0.lock().await.sessions.get_mut(&channel_id)
        && s.lease == lease
    {
        s.media = Some(media.clone());
    }

    if p.mode == TalkMode::Broadcast {
        match sip::talk::send_broadcast(&a.presence, &device_id, &channel_code, media.ip, recv_port)
            .await
        {
            Ok(rx) => {
                let pool = a.talk.clone();
                let ch = channel_id.clone();
                let st = stream.clone();
                let ssrc_c = ssrc.clone();
                let media_c = media.clone();
                let lease_c = lease.clone();
                tokio::spawn(async move {
                    if let Ok(Ok(target)) =
                        tokio::time::timeout(Duration::from_secs(20), rx).await
                    {
                        let still_same = {
                            let inner = pool.0.lock().await;
                            inner
                                .sessions
                                .get(&ch)
                                .is_some_and(|s| s.lease == lease_c)
                        };
                        if !still_same {
                            return;
                        }
                        let ok = media_c
                            .start_send_rtp_talk(
                                &st,
                                &ssrc_c,
                                &target.dst_ip,
                                target.dst_port,
                                target.is_udp,
                            )
                            .await;
                        let mut inner = pool.0.lock().await;
                        if let Some(s) = inner.sessions.get_mut(&ch)
                            && s.lease == lease_c
                        {
                            s.dialog = Some(target.snapshot);
                            s.device_connected = ok;
                        }
                    }
                });
            }
            Err(code) => {
                let removed = a.talk.0.lock().await.sessions.remove(&channel_id);
                if let Some(s) = removed {
                    teardown_session(&a.presence, s).await;
                }
                return Err(err(code, "broadcast_notify_failed"));
            }
        }
    } else {
        // Vendor sendrecv mode: session stays ready for WebRTC push and tracks active lock.
        if let Some(s) = a.talk.0.lock().await.sessions.get_mut(&channel_id)
            && s.lease == lease
        {
            s.device_connected = true;
        }
    }

    audit::record(
        &a.db,
        &actor,
        "talk.start",
        &channel_id,
        &format!("mode={} stream={stream}", p.mode.as_str()),
    )
    .await;

    Ok((
        Code::OK,
        Json(json!({
            "lease": lease,
            "stream": stream,
            "mode": p.mode.as_str(),
            "talk_token": talk_token,
            "holder": actor,
            "since_ms": since_ms,
        })),
    ))
}

#[derive(Deserialize)]
pub struct OfferInput {
    lease: String,
    sdp: String,
}

pub async fn offer(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<OfferInput>,
) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "ptz:control", &channel_id).await?;
    auth::authorize(&a, &h, "live:play", &channel_id).await?;
    let owner = token(&h)?;
    if p.sdp.len() > 65536 || !p.sdp.starts_with("v=0") || !p.sdp.contains("m=audio ") {
        return Err(Code::BAD_REQUEST);
    }
    let (stream, media, talk_token) = {
        let mut inner = a.talk.0.lock().await;
        let now = Instant::now();
        let Some(s) = inner.sessions.get_mut(&channel_id) else {
            return Err(Code::NOT_FOUND);
        };
        if s.owner != owner.as_str() || s.lease != p.lease || s.expires <= now {
            return Err(Code::FORBIDDEN);
        }
        let tok = rand_hex();
        s.talk_tokens.push((tok.clone(), now + Duration::from_secs(30)));
        s.expires = now + TALK_TTL;
        (s.stream.clone(), s.media.clone().ok_or(Code::SERVICE_UNAVAILABLE)?, tok)
    };
    let (answer, session_id) = media
        .negotiate_push(&stream, &talk_token, p.sdp)
        .await
        .ok_or(Code::BAD_GATEWAY)?;
    if let Some(sid) = session_id {
        let mut inner = a.talk.0.lock().await;
        if let Some(s) = inner.sessions.get_mut(&channel_id)
            && s.lease == p.lease
            && s.owner == owner.as_str()
        {
            s.zlm_sessions.insert(sid);
        } else {
            drop(inner);
            let _ = media.kick(&sid).await;
            return Err(Code::FORBIDDEN);
        }
    }
    Ok(Json(json!({ "type": "answer", "sdp": answer })))
}

#[derive(Deserialize)]
pub struct LeaseInput {
    lease: String,
}

pub async fn renew(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<LeaseInput>,
) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "ptz:control", &channel_id).await?;
    let owner = token(&h)?;
    let mut inner = a.talk.0.lock().await;
    let now = Instant::now();
    let Some(s) = inner.sessions.get_mut(&channel_id) else {
        return Err(Code::NOT_FOUND);
    };
    if s.owner != owner.as_str() || s.lease != p.lease || s.expires <= now {
        return Err(Code::FORBIDDEN);
    }
    s.expires = now + TALK_TTL;
    Ok(Json(json!({
        "active": true,
        "mode": s.mode.as_str(),
        "holder": s.account,
        "device_connected": s.device_connected,
        "ttl_secs": TALK_TTL.as_secs(),
    })))
}

pub async fn stop(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<LeaseInput>,
) -> Result<Code, Code> {
    let caller = auth::account(&a, &h).await?;
    let owner = token(&h)?;
    let removed = {
        let mut inner = a.talk.0.lock().await;
        if inner
            .sessions
            .get(&channel_id)
            .is_some_and(|s| s.owner == owner.as_str() && s.lease == p.lease)
        {
            inner.sessions.remove(&channel_id)
        } else {
            None
        }
    };
    if let Some(s) = removed {
        teardown_session(&a.presence, s).await;
        audit::record(&a.db, &caller, "talk.stop", &channel_id, "").await;
    }
    Ok(Code::NO_CONTENT)
}
