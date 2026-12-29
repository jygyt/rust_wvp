use crate::{
    App, Code, authorize, internal, sip, token,
    zlm::{Media, RtpMode},
};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{sync::Mutex, time::Instant};
use wvp_storage::DbPool;

struct PlayToken {
    value: String,
    expires: Instant,
}
struct HlsGrant {
    value: String,
    expires: Instant,
    bound_ip: Option<String>,
}
struct Viewer {
    id: String,
    owner: String,
    account: String,
    until: Instant,
    tokens: Vec<PlayToken>,
    hls_grant: Option<HlsGrant>,
    sessions: HashSet<String>,
}
impl Viewer {
    fn mint_token(&mut self, now: Instant) -> String {
        self.tokens.retain(|t| t.expires > now);
        if self.tokens.len() >= 6 {
            self.tokens.remove(0);
        }
        let value = random();
        self.tokens.push(PlayToken {
            value: value.clone(),
            expires: now + TOKEN_TTL,
        });
        value
    }
    /// Returns two distinct single-use tokens (for WS-FLV and WS-TS) so automatic
    /// H.265 fallback from WS-FLV to WS-TS never collides on a consumed token.
    fn ws_token_pair(&mut self, now: Instant) -> (String, String) {
        self.tokens.retain(|t| t.expires > now);
        if !self.sessions.is_empty() {
            return (String::new(), String::new());
        }
        let fresh: Vec<String> = self
            .tokens
            .iter()
            .rev()
            .filter(|t| t.expires > now + TOKEN_REUSE_MARGIN)
            .map(|t| t.value.clone())
            .collect();
        if fresh.len() >= 2 {
            return (fresh[0].clone(), fresh[1].clone());
        }
        let first = fresh
            .into_iter()
            .next()
            .unwrap_or_else(|| self.mint_token(now));
        let second = self.mint_token(now);
        (first, second)
    }
    fn hls_token(&mut self, now: Instant) -> String {
        if let Some(grant) = self.hls_grant.as_mut()
            && grant.expires > now
        {
            grant.expires = now + HLS_WINDOW_TTL;
            return grant.value.clone();
        }
        let value = random();
        self.hls_grant = Some(HlsGrant {
            value: value.clone(),
            expires: now + HLS_WINDOW_TTL,
            bound_ip: None,
        });
        value
    }
}
pub use wvp_core::Profile;
type SourceKey = (String, Profile);
#[derive(Clone, Copy)]
enum ProxiedKind {
    Jt808,
    Onvif,
    Vendor,
}
struct Source {
    media: Option<Media>,
    changed: Option<bool>,
    stream: String,
    ssrc: String,
    phase: &'static str,
    progress: &'static str,
    url: Option<String>,
    viewers: HashMap<String, Viewer>,
    pinned: HashSet<String>,
    empty_since: Option<Instant>,
    tracks: crate::zlm::MediaTrackInfo,
}
#[derive(Default, Clone)]
pub struct Pool(Arc<Mutex<HashMap<SourceKey, Source>>>, Arc<[Mutex<()>; 32]>);
#[derive(Deserialize)]
pub struct Start {
    channel_id: String,
    #[serde(default)]
    profile: Profile,
}
fn random() -> String {
    format!("{:032x}", rand::random::<u128>())
}
const TTL: Duration = Duration::from_secs(40);
const TOKEN_TTL: Duration = Duration::from_secs(30);
const TOKEN_REUSE_MARGIN: Duration = Duration::from_secs(10);
const HLS_WINDOW_TTL: Duration = Duration::from_secs(30);

async fn kick_all(targets: Vec<(Media, Vec<String>)>) {
    for (media, sessions) in targets {
        for id in sessions {
            let _ = media.kick(&id).await;
        }
    }
}
async fn save_dialog(
    db: &DbPool,
    channel: &str,
    stream: &str,
    ssrc: &str,
    port: u16,
    zlm_node: &str,
    snap: &sip::DialogSnapshot,
) {
    let _ = wvp_storage::db::query(
        "INSERT INTO active_dialogs(call_id,channel_id,device_id,channel_code,stream_id,ssrc,rtp_port,from_header,to_header,remote_target,peer_addr,transport,cseq,established,zlm_node) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,0,?) ON CONFLICT(call_id) DO UPDATE SET channel_id=excluded.channel_id,device_id=excluded.device_id,channel_code=excluded.channel_code,stream_id=excluded.stream_id,ssrc=excluded.ssrc,rtp_port=excluded.rtp_port,from_header=excluded.from_header,to_header=excluded.to_header,remote_target=excluded.remote_target,peer_addr=excluded.peer_addr,transport=excluded.transport,cseq=excluded.cseq,established=0,zlm_node=excluded.zlm_node,updated=CURRENT_TIMESTAMP",
    )
    .bind(&snap.call_id)
    .bind(channel)
    .bind(&snap.device_id)
    .bind(&snap.channel_code)
    .bind(stream)
    .bind(ssrc)
    .bind(i64::from(port))
    .bind(&snap.from_header)
    .bind(&snap.to_header)
    .bind(&snap.remote_target)
    .bind(&snap.peer_addr)
    .bind(&snap.transport)
    .bind(i64::from(snap.cseq))
    .bind(zlm_node)
    .execute(db)
    .await;
}
async fn mark_established(db: &DbPool, snap: &sip::DialogSnapshot) {
    let _ = wvp_storage::db::query(
        "UPDATE active_dialogs SET to_header=?,remote_target=?,cseq=?,established=1,updated=CURRENT_TIMESTAMP WHERE call_id=?",
    )
    .bind(&snap.to_header)
    .bind(&snap.remote_target)
    .bind(i64::from(snap.cseq))
    .bind(&snap.call_id)
    .execute(db)
    .await;
}
async fn clear_established(db: &DbPool, call_id: &str) {
    let _ = wvp_storage::db::query(
        "UPDATE active_dialogs SET established=0,updated=CURRENT_TIMESTAMP WHERE call_id=?",
    )
    .bind(call_id)
    .execute(db)
    .await;
}
async fn delete_dialog(db: &DbPool, call_id: &str) {
    let _ = wvp_storage::db::query("DELETE FROM active_dialogs WHERE call_id=?")
        .bind(call_id)
        .execute(db)
        .await;
}

impl Pool {
    /// A plan may reuse an open source or start one through the usual protocol
    /// dispatcher. Exchange the temporary lease for a pin only after readiness.
    pub async fn prepare_recording(
        &self,
        app: &App,
        channel: &str,
        profile: Profile,
        reason: &str,
    ) -> Option<(String, Media)> {
        let key = (channel.to_owned(), profile);
        let lease = self
            .start_any_for_owner(app, channel, profile, reason, "system")
            .await
            .ok()?;
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            {
                let mut all = self.0.lock().await;
                let src = all.get_mut(&key)?;
                if !src.viewers.contains_key(&lease) {
                    return None;
                }
                if src.phase == "ready" {
                    src.viewers.remove(&lease);
                    let media = src.media.clone()?;
                    src.pinned.insert(reason.to_owned());
                    src.empty_since = None;
                    return Some((src.stream.clone(), media));
                }
                if src.phase != "starting" || Instant::now() >= until {
                    src.viewers.remove(&lease);
                    return None;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub async fn recording_attached(
        &self,
        channel: &str,
        profile: Profile,
        stream: &str,
        reason: &str,
    ) -> bool {
        self.0
            .lock()
            .await
            .get(&(channel.to_owned(), profile))
            .is_some_and(|s| s.phase == "ready" && s.stream == stream && s.pinned.contains(reason))
    }

    pub async fn pin_source_media(
        &self,
        channel: &str,
        profile: Profile,
        reason: &str,
    ) -> Option<(String, Media)> {
        let mut all = self.0.lock().await;
        let src = all.get_mut(&(channel.to_owned(), profile))?;
        if !matches!(src.phase, "starting" | "ready") {
            return None;
        }
        let media = src.media.clone()?;
        src.pinned.insert(reason.to_owned());
        src.empty_since = None;
        Some((src.stream.clone(), media))
    }
    pub async fn unpin_source(&self, channel: &str, profile: Profile, reason: &str) {
        if let Some(src) = self.0.lock().await.get_mut(&(channel.to_owned(), profile)) {
            src.pinned.remove(reason);
        }
    }
    pub async fn has_stream(&self, stream: &str) -> bool {
        self.0.lock().await.values().any(|s| s.stream == stream)
    }
    pub async fn active_count_by_node(&self) -> HashMap<String, usize> {
        let mut counts = HashMap::new();
        let all = self.0.lock().await;
        for src in all.values() {
            if matches!(src.phase, "starting" | "ready")
                && let Some(ref m) = src.media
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
        let now = Instant::now();
        let all = self.0.lock().await;
        all.iter()
            .filter(|(_, src)| {
                matches!(src.phase, "starting" | "ready")
                    && src.media.as_ref().is_some_and(|m| m.node_id() == node_id)
            })
            .map(|((ch, profile), src)| {
                let viewers = src.viewers.values().filter(|v| v.until > now).count();
                let mut pinned: Vec<&str> = src.pinned.iter().map(String::as_str).collect();
                pinned.sort_unstable();
                json!({
                    "kind": "live",
                    "channel_id": ch,
                    "stream_id": src.stream,
                    "profile": profile.as_str(),
                    "phase": src.phase,
                    "viewers": viewers,
                    "pinned": pinned,
                })
            })
            .collect()
    }
    pub async fn evict_node(&self, node_id: &str) -> usize {
        if node_id.is_empty() {
            return 0;
        }
        let mut all = self.0.lock().await;
        let keys: Vec<_> = all
            .iter()
            .filter(|(_, src)| src.media.as_ref().is_some_and(|m| m.node_id() == node_id))
            .map(|(k, _)| k.clone())
            .collect();
        let count = keys.len();
        for k in keys {
            all.remove(&k);
        }
        count
    }
    pub async fn evict_channel(&self, channel_id: &str) {
        self.revoke_channel(channel_id).await;
        let mut all = self.0.lock().await;
        let keys: Vec<_> = all
            .keys()
            .filter(|(ch, _)| ch == channel_id)
            .cloned()
            .collect();
        for k in keys {
            all.remove(&k);
        }
    }
    pub async fn stream_for_channel(&self, channel: &str) -> Option<(String, Media)> {
        let all = self.0.lock().await;
        all.iter()
            .find(|((ch, _), s)| ch == channel && s.phase == "ready")
            .and_then(|(_, s)| s.media.clone().map(|m| (s.stream.clone(), m)))
    }
    pub async fn revoke_channel(&self, channel: &str) {
        let mut targets = Vec::new();
        {
            let mut all = self.0.lock().await;
            let keys: Vec<_> = all
                .keys()
                .filter(|(ch, _)| ch == channel)
                .cloned()
                .collect();
            for k in keys {
                if let Some(src) = all.remove(&k) {
                    let sessions: Vec<String> = src
                        .viewers
                        .values()
                        .flat_map(|v| v.sessions.iter().cloned())
                        .collect();
                    if !sessions.is_empty()
                        && let Some(media) = src.media
                    {
                        targets.push((media, sessions));
                    }
                }
            }
        }
        kick_all(targets).await;
    }
    pub async fn channel_for_stream(&self, stream: &str) -> Option<String> {
        self.channel_for_node_stream("", stream).await
    }
    pub async fn channel_for_node_stream(&self, node: &str, stream: &str) -> Option<String> {
        let all = self.0.lock().await;
        all.iter()
            .find(|(_, s)| {
                s.stream == stream
                    && (node.is_empty()
                        || s.media
                            .as_ref()
                            .is_some_and(|m| m.node_id().is_empty() || m.node_id() == node))
            })
            .map(|((ch, _), _)| ch.clone())
    }
    #[cfg(test)]
    pub async fn is_pinned_for_test(&self, channel: &str, profile: Profile) -> bool {
        self.0
            .lock()
            .await
            .get(&(channel.to_owned(), profile))
            .is_some_and(|s| !s.pinned.is_empty())
    }
    pub async fn notify(&self, stream: &str, online: bool) {
        let _ = self.notify_with_tracks(stream, online, None).await;
    }
    pub async fn notify_with_tracks(
        &self,
        stream: &str,
        online: bool,
        tracks: Option<crate::zlm::MediaTrackInfo>,
    ) -> Option<(String, &'static str, String, u32, u32)> {
        let mut all = self.0.lock().await;
        if let Some(((ch, prof), s)) = all.iter_mut().find(|(_, s)| s.stream == stream) {
            s.changed = Some(online);
            if let Some(t) = tracks {
                s.tracks = t;
            }
            return Some((
                ch.clone(),
                prof.as_str(),
                s.tracks.video_codec.clone(),
                s.tracks.width,
                s.tracks.height,
            ));
        }
        None
    }
    pub async fn set_tracks(&self, key: &SourceKey, tracks: crate::zlm::MediaTrackInfo) {
        if let Some(s) = self.0.lock().await.get_mut(key) {
            s.tracks = tracks;
        }
    }
    pub async fn transcode_source_for_owner(
        &self,
        channel_id: &str,
        lease: &str,
        owner: &str,
    ) -> Result<(String, Media, String, String), Code> {
        let mut all = self.0.lock().await;
        let now = Instant::now();
        let Some((_, src)) = all.iter_mut().find(|((ch, _), s)| {
            ch == channel_id
                && s.phase == "ready"
                && s.viewers
                    .get(lease)
                    .is_some_and(|v| v.owner == owner && v.until > now)
        }) else {
            return Err(Code::NOT_FOUND);
        };
        let media = src.media.clone().ok_or(Code::SERVICE_UNAVAILABLE)?;
        let v = src.viewers.get_mut(lease).unwrap();
        let (flv_tok, ts_tok) = v.ws_token_pair(now);
        Ok((src.stream.clone(), media, flv_tok, ts_tok))
    }
    pub async fn shutdown_all(&self) {
        let mut to_close = Vec::new();
        {
            let mut all = self.0.lock().await;
            for (_, src) in all.drain() {
                if let Some(media) = src.media {
                    to_close.push((media, src.stream));
                }
            }
        }
        for (media, stream) in to_close {
            let _ = media.close(&stream).await;
        }
    }
    pub async fn owns(&self, id: &str, lease: &str, owner: &str) -> bool {
        let now = Instant::now();
        self.0
            .lock()
            .await
            .iter()
            .filter(|((ch, _), s)| ch == id && s.phase == "ready")
            .find_map(|(_, s)| s.viewers.get(lease))
            .is_some_and(|v| v.owner == owner && v.until > now)
    }
    #[cfg(test)]
    pub async fn issue_token(&self, channel: &str, lease: &str, owner: &str) -> Option<String> {
        let mut all = self.0.lock().await;
        let now = Instant::now();
        let src = all
            .iter_mut()
            .filter(|((ch, _), s)| ch == channel && s.phase == "ready")
            .map(|(_, s)| s)
            .find(|s| s.viewers.contains_key(lease))?;
        let viewer = src
            .viewers
            .get_mut(lease)
            .filter(|v| v.owner == owner && v.until > now)?;
        Some(viewer.mint_token(now))
    }
    pub async fn attach_session(&self, channel: &str, lease: &str, owner: &str, session_id: &str) {
        if session_id.is_empty() {
            return;
        }
        let mut all = self.0.lock().await;
        let now = Instant::now();
        if let Some(viewer) = all
            .iter_mut()
            .filter(|((ch, _), _)| ch == channel)
            .find_map(|(_, s)| s.viewers.get_mut(lease))
            .filter(|v| v.owner == owner && v.until > now)
        {
            viewer.sessions.insert(session_id.to_owned());
        }
    }
    #[cfg(test)]
    pub async fn authorize_play(&self, stream: &str, play_token: &str, session_id: &str) -> bool {
        self.authorize_play_request(stream, play_token, session_id, "", "")
            .await
    }
    pub async fn authorize_play_request(
        &self,
        stream: &str,
        play_token: &str,
        session_id: &str,
        schema: &str,
        client_ip: &str,
    ) -> bool {
        let base_stream = stream.strip_suffix("_h264").unwrap_or(stream);
        let mut all = self.0.lock().await;
        let Some(src) = all
            .values_mut()
            .find(|s| (s.stream == stream || s.stream == base_stream) && s.phase == "ready")
        else {
            return false;
        };
        let now = Instant::now();
        if schema.eq_ignore_ascii_case("hls") {
            for viewer in src.viewers.values_mut() {
                if viewer.until <= now {
                    continue;
                }
                if let Some(grant) = viewer.hls_grant.as_mut() {
                    if grant.expires <= now {
                        viewer.hls_grant = None;
                        continue;
                    }
                    if bool::from(grant.value.as_bytes().ct_eq(play_token.as_bytes())) {
                        if !client_ip.is_empty() {
                            match &grant.bound_ip {
                                Some(ip) if ip != client_ip => return false,
                                None => grant.bound_ip = Some(client_ip.to_owned()),
                                _ => {}
                            }
                        }
                        if !session_id.is_empty() {
                            viewer.sessions.insert(session_id.to_owned());
                        }
                        return true;
                    }
                }
            }
            return false;
        }
        for viewer in src.viewers.values_mut() {
            if viewer.until <= now {
                continue;
            }
            viewer.tokens.retain(|t| t.expires > now);
            if let Some(pos) = viewer
                .tokens
                .iter()
                .position(|t| bool::from(t.value.as_bytes().ct_eq(play_token.as_bytes())))
            {
                viewer.tokens.remove(pos);
                if !session_id.is_empty() {
                    viewer.sessions.insert(session_id.to_owned());
                }
                return true;
            }
        }
        false
    }
    pub async fn detach_session(&self, stream: &str, session_id: &str) {
        let mut all = self.0.lock().await;
        if let Some(src) = all.values_mut().find(|s| s.stream == stream) {
            for viewer in src.viewers.values_mut() {
                viewer.sessions.remove(session_id);
            }
        }
    }
    pub async fn logout(&self, owner: &str) {
        let mut targets = Vec::new();
        {
            let mut all = self.0.lock().await;
            for src in all.values_mut() {
                let mut sessions = Vec::new();
                src.viewers.retain(|_, v| {
                    if v.owner == owner {
                        sessions.extend(v.sessions.iter().cloned());
                        false
                    } else {
                        true
                    }
                });
                if !sessions.is_empty()
                    && let Some(media) = src.media.clone()
                {
                    targets.push((media, sessions));
                }
            }
        }
        kick_all(targets).await;
    }
    pub async fn revoke_account(&self, account: &str) -> usize {
        let mut targets = Vec::new();
        let mut removed = 0;
        {
            let mut all = self.0.lock().await;
            for src in all.values_mut() {
                let mut sessions = Vec::new();
                src.viewers.retain(|_, v| {
                    if v.account == account {
                        removed += 1;
                        sessions.extend(v.sessions.iter().cloned());
                        false
                    } else {
                        true
                    }
                });
                if !sessions.is_empty()
                    && let Some(media) = src.media.clone()
                {
                    targets.push((media, sessions));
                }
            }
        }
        kick_all(targets).await;
        removed
    }
    pub async fn reconcile_account(
        &self,
        account: &str,
        allow_all: bool,
        allowed_channels: &HashSet<String>,
    ) -> usize {
        if allow_all {
            return 0;
        }
        let mut targets = Vec::new();
        let mut removed = 0;
        {
            let mut all = self.0.lock().await;
            for ((ch, _), src) in all.iter_mut() {
                if allowed_channels.contains(ch) {
                    continue;
                }
                let mut sessions = Vec::new();
                src.viewers.retain(|_, v| {
                    if v.account == account {
                        removed += 1;
                        sessions.extend(v.sessions.iter().cloned());
                        false
                    } else {
                        true
                    }
                });
                if !sessions.is_empty()
                    && let Some(media) = src.media.clone()
                {
                    targets.push((media, sessions));
                }
            }
        }
        kick_all(targets).await;
        removed
    }
    pub async fn viewer_account(&self, channel: &str, viewer_id: &str) -> Option<String> {
        let now = Instant::now();
        let all = self.0.lock().await;
        all.iter()
            .filter(|((ch, _), _)| ch == channel)
            .flat_map(|(_, s)| s.viewers.values())
            .find(|v| v.id == viewer_id && v.until > now)
            .map(|v| v.account.clone())
    }
    pub async fn revoke_viewer(&self, channel: &str, viewer_id: &str) -> bool {
        let mut targets = Vec::new();
        let mut removed = false;
        {
            let mut all = self.0.lock().await;
            for ((ch, _), src) in all.iter_mut() {
                if ch != channel {
                    continue;
                }
                let mut sessions = Vec::new();
                src.viewers.retain(|_, v| {
                    if v.id == viewer_id {
                        removed = true;
                        sessions.extend(v.sessions.iter().cloned());
                        false
                    } else {
                        true
                    }
                });
                if !sessions.is_empty()
                    && let Some(media) = src.media.clone()
                {
                    targets.push((media, sessions));
                }
            }
        }
        kick_all(targets).await;
        removed
    }
    #[cfg(test)]
    pub async fn list(&self, current_owner: &str) -> Vec<Value> {
        self.list_filtered(
            current_owner,
            "",
            true,
            &HashSet::new(),
            true,
            &HashSet::new(),
        )
        .await
    }
    pub async fn list_filtered(
        &self,
        current_owner: &str,
        caller_account: &str,
        visible_all: bool,
        visible_channels: &HashSet<String>,
        manage_all: bool,
        managed_channels: &HashSet<String>,
    ) -> Vec<Value> {
        let now = Instant::now();
        let all = self.0.lock().await;
        let mut entries: Vec<_> = all
            .iter()
            .filter(|((ch, _), _)| visible_all || visible_channels.contains(ch))
            .collect();
        entries.sort_by_key(|(a, _)| *a);
        entries
            .into_iter()
            .filter_map(|((channel_id, profile), src)| {
                let can_manage = manage_all || managed_channels.contains(channel_id);
                let mut viewers: Vec<_> = src
                    .viewers
                    .values()
                    .filter(|v| v.until > now && (can_manage || v.account == caller_account))
                    .map(|v| {
                        json!({
                            "id": v.id,
                            "account": v.account,
                            "sessions": v.sessions.len(),
                            "current": v.owner == current_owner,
                            "ttl": v.until.saturating_duration_since(now).as_secs(),
                        })
                    })
                    .collect();
                if !can_manage && viewers.is_empty() {
                    return None;
                }
                viewers.sort_by(|a, b| {
                    a["id"]
                        .as_str()
                        .unwrap_or_default()
                        .cmp(b["id"].as_str().unwrap_or_default())
                });
                Some(json!({
                    "channel_id": channel_id,
                    "profile": profile.as_str(),
                    "stream": src.stream,
                    "phase": src.phase,
                    "viewers": viewers,
                }))
            })
            .collect()
    }
    async fn acquire(
        &self,
        channel: &str,
        profile: Profile,
        owner: &str,
        account: &str,
        domain: &str,
    ) -> Result<(String, Option<(String, String)>), Code> {
        let mut all = self.0.lock().await;
        let key = (channel.to_owned(), profile);
        let mut launch = None;
        if !all.contains_key(&key) {
            let stream = format!("wvp_{}", random());
            let start = rand::random::<u32>() % 10000;
            let ssrc = (0..10000)
                .map(|offset| format!("0{domain}{:04}", (start + offset) % 10000))
                .find(|n| !all.values().any(|s| s.ssrc == *n))
                .ok_or(Code::SERVICE_UNAVAILABLE)?;
            launch = Some((stream.clone(), ssrc.clone()));
            all.insert(
                key.clone(),
                Source {
                    media: None,
                    changed: None,
                    stream,
                    ssrc,
                    phase: "starting",
                    progress: "allocate",
                    url: None,
                    viewers: HashMap::new(),
                    pinned: HashSet::new(),
                    empty_since: None,
                    tracks: Default::default(),
                },
            );
        }
        let src = all.get_mut(&key).unwrap();
        if !matches!(src.phase, "starting" | "ready") {
            return Err(Code::CONFLICT);
        }
        let lease = random();
        src.viewers.insert(
            lease.clone(),
            Viewer {
                id: format!("{:016x}", rand::random::<u64>()),
                owner: owner.into(),
                account: account.into(),
                until: Instant::now() + TTL,
                tokens: Vec::new(),
                hls_grant: None,
                sessions: HashSet::new(),
            },
        );
        src.empty_since = None;
        Ok((lease, launch))
    }
    async fn progress(&self, key: &SourceKey, stream: &str, stage: &'static str) {
        if let Some(src) = self.0.lock().await.get_mut(key)
            && src.stream == stream
            && src.phase == "starting"
        {
            src.progress = stage;
        }
    }
    async fn phase(&self, key: &SourceKey, phase: &'static str, url: Option<String>) {
        if let Some(s) = self.0.lock().await.get_mut(key) {
            s.phase = phase;
            s.url = url;
        }
    }
    async fn idle(&self, key: &SourceKey) -> bool {
        let mut expired = Vec::new();
        let closing = {
            let mut all = self.0.lock().await;
            let Some(s) = all.get_mut(key) else {
                return true;
            };
            let now = Instant::now();
            let mut sessions = Vec::new();
            s.viewers.retain(|_, v| {
                if v.until > now {
                    true
                } else {
                    sessions.extend(v.sessions.iter().cloned());
                    false
                }
            });
            if !sessions.is_empty()
                && let Some(media) = s.media.clone()
            {
                expired.push((media, sessions));
            }
            if !s.viewers.is_empty() || !s.pinned.is_empty() {
                s.empty_since = None;
                false
            } else if now.duration_since(*s.empty_since.get_or_insert(now))
                < Duration::from_secs(10)
            {
                false
            } else {
                s.phase = "closing";
                s.url = None;
                true
            }
        };
        kick_all(expired).await;
        closing
    }
    pub async fn recover(&self, db: DbPool, presence: sip::Shared, media: Option<Media>) -> usize {
        let Ok(rows) = wvp_storage::db::query(
            "SELECT call_id,device_id,channel_code,stream_id,from_header,to_header,remote_target,peer_addr,transport,cseq,established,zlm_node FROM active_dialogs ORDER BY updated ASC",
        )
        .fetch_all(&db)
        .await
        else {
            return 0;
        };
        let pool_lookup = crate::media_pool::MediaPool::default();
        let mut reclaimed = 0;
        for row in rows {
            let stream_id: String = row.get("stream_id");
            if !stream_id.starts_with("wvp_") {
                continue;
            }
            if self.0.lock().await.values().any(|s| s.stream == stream_id) {
                continue;
            }
            let call_id: String = row.get("call_id");
            let established: i64 = row.get("established");
            let zlm_node: String = row.get("zlm_node");
            let snap = sip::DialogSnapshot {
                call_id: call_id.clone(),
                device_id: row.get("device_id"),
                channel_code: row.get("channel_code"),
                from_header: row.get("from_header"),
                to_header: row.get("to_header"),
                remote_target: row.get("remote_target"),
                peer_addr: row.get("peer_addr"),
                transport: row.get("transport"),
                cseq: row.get::<i64, _>("cseq").max(2) as u32,
            };
            let bye_ok = if established != 0 {
                if sip::Dialog::recover_bye(&presence, &snap).await {
                    clear_established(&db, &call_id).await;
                    true
                } else {
                    false
                }
            } else {
                true
            };
            let node_media = if !zlm_node.is_empty() {
                pool_lookup.media_by_id(&db, &zlm_node).await
            } else {
                None
            };
            let target_media = if zlm_node.is_empty() {
                media.as_ref()
            } else {
                node_media.as_ref()
            };
            let zlm_ok = if let Some(media) = target_media {
                let mut closed = false;
                for attempt in 0..3 {
                    if media.close(&stream_id).await {
                        closed = true;
                        break;
                    }
                    if attempt < 2 {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                }
                closed
            } else {
                false
            };
            if bye_ok && zlm_ok {
                delete_dialog(&db, &call_id).await;
                reclaimed += 1;
            }
        }
        reclaimed
    }
    #[allow(clippy::too_many_arguments)]
    async fn run(
        &self,
        key: SourceKey,
        stream: String,
        ssrc: String,
        media: Media,
        fallbacks: Vec<Media>,
        mut dialog: sip::Dialog,
        db: Option<DbPool>,
    ) {
        let (channel, profile) = (&key.0, key.1);
        let mut chosen = media;
        let mut port = chosen.open(&stream, &ssrc).await;
        if port.is_none() {
            for cand in fallbacks {
                if let Some(p) = cand.open(&stream, &ssrc).await {
                    chosen = cand;
                    port = Some(p);
                    break;
                }
            }
        }
        let media = chosen;
        if let Some(s) = self.0.lock().await.get_mut(&key) {
            s.media = Some(media.clone());
        }
        let mut sip_established = false;
        let mut media_ready_to_poll = false;
        let mut failure = "rtp_error";
        if let Some(port) = port {
            if let Some(db) = &db {
                save_dialog(
                    db,
                    channel,
                    &stream,
                    &ssrc,
                    port,
                    media.node_id(),
                    &dialog.snapshot(false),
                )
                .await;
            }
            self.progress(&key, &stream, "invite").await;
            let outcome = dialog
                .invite(
                    media.ip,
                    port,
                    &ssrc,
                    media.rtp_mode,
                    profile == Profile::Sub,
                )
                .await;
            sip_established = outcome.established;
            if sip_established {
                if let Some(db) = &db {
                    mark_established(db, &dialog.snapshot(true)).await;
                }
                if media.rtp_mode == RtpMode::TcpActive {
                    self.progress(&key, &stream, "connect").await;
                    if let Some((dst_ip, dst_port)) = outcome.remote_rtp {
                        if media.connect_rtp(&stream, &dst_ip, dst_port).await {
                            media_ready_to_poll = true;
                        } else {
                            failure = "rtp_error";
                        }
                    } else {
                        failure = "rtp_error";
                    }
                } else {
                    media_ready_to_poll = true;
                }
            } else {
                failure = "sip_error";
            }
        }
        if media_ready_to_poll {
            self.progress(&key, &stream, "media").await;
            let start = Instant::now();
            let mut next = start;
            let mut ready = false;
            let mut misses = 0;
            loop {
                if self.idle(&key).await {
                    failure = "closing";
                    break;
                }
                if !dialog.poll().await {
                    failure = "disconnected";
                    break;
                }
                let changed = self
                    .0
                    .lock()
                    .await
                    .get_mut(&key)
                    .and_then(|s| s.changed.take());
                if changed.is_some() || Instant::now() >= next {
                    if changed == Some(true) || media.online(&stream).await == Some(true) {
                        misses = 0;
                        if !ready {
                            if let Some(info) = media.media_info(&stream).await {
                                self.set_tracks(&key, info).await;
                            }
                            self.phase(&key, "ready", Some(media.playback(&stream, "")))
                                .await;
                            ready = true;
                        }
                    } else {
                        misses += 1;
                        if (!ready && start.elapsed() >= Duration::from_secs(12))
                            || (ready && misses >= 3)
                        {
                            failure = "media_timeout";
                            break;
                        }
                    }
                    next = Instant::now()
                        + if ready {
                            Duration::from_secs(5)
                        } else {
                            Duration::from_millis(500)
                        };
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
        self.phase(&key, failure, None).await;
        // Keep accepting late final responses after an INVITE timeout.
        let teardown = tokio::spawn(dialog.finish(sip_established, port.is_some()));
        let mut closed = false;
        for attempt in 0..3 {
            if media.close(&stream).await {
                closed = true;
                break;
            }
            if attempt == 2 {
                eprintln!("RTP close failed for {stream}");
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        if sip_established {
            let _ = teardown.await;
        }
        if port.is_some()
            && let Some(db) = &db
        {
            if closed {
                delete_dialog(db, &stream).await;
            } else {
                clear_established(db, &stream).await;
            }
        }
        if failure != "closing" {
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        let mut all = self.0.lock().await;
        if all.get(&key).is_some_and(|s| s.stream == stream) {
            all.remove(&key);
        }
    }
    pub async fn count_viewers_by_owner(&self, owner: &str) -> usize {
        let now = Instant::now();
        self.0
            .lock()
            .await
            .values()
            .flat_map(|s| s.viewers.values())
            .filter(|v| v.owner == owner && v.until > now)
            .count()
    }
    pub async fn summary(&self, visible_all: bool, visible_channels: &HashSet<String>) -> Value {
        let now = Instant::now();
        let all = self.0.lock().await;
        let mut sources = 0usize;
        let mut viewers = 0usize;
        let mut main_sources = 0usize;
        let mut sub_sources = 0usize;
        for ((ch, profile), src) in all.iter() {
            if !(visible_all || visible_channels.contains(ch)) {
                continue;
            }
            sources += 1;
            match profile {
                Profile::Main => main_sources += 1,
                Profile::Sub => sub_sources += 1,
            }
            viewers += src.viewers.values().filter(|v| v.until > now).count();
        }
        json!({
            "sources": sources,
            "viewers": viewers,
            "main_sources": main_sources,
            "sub_sources": sub_sources,
        })
    }
    async fn start_gb_for_app(
        &self,
        a: &App,
        channel_id: &str,
        profile: Profile,
        owner: &str,
        account: &str,
    ) -> Result<String, Code> {
        let (device, code): (String, String) =
            wvp_storage::db::query_as("SELECT device_id,code FROM channels WHERE channel_id=?")
                .bind(channel_id)
                .fetch_optional(&a.db)
                .await
                .map_err(internal)?
                .ok_or(Code::NOT_FOUND)?;
        let _admission = a.media.admission.lock().await;
        let joined = {
            let mut all = self.0.lock().await;
            let key = (channel_id.to_owned(), profile);
            if let Some(src) = all.get_mut(&key) {
                if !matches!(src.phase, "starting" | "ready") {
                    return Err(Code::CONFLICT);
                }
                let lease = random();
                src.viewers.insert(
                    lease.clone(),
                    Viewer {
                        id: format!("{:016x}", rand::random::<u64>()),
                        owner: owner.into(),
                        account: account.into(),
                        until: Instant::now() + TTL,
                        tokens: Vec::new(),
                        hls_grant: None,
                        sessions: HashSet::new(),
                    },
                );
                src.empty_since = None;
                Some(lease)
            } else {
                None
            }
        };
        if let Some(lease) = joined {
            return Ok(lease);
        }
        let domain = a
            .presence
            .read()
            .await
            .ssrc_domain(&device)
            .ok_or(Code::CONFLICT)?;
        let (dev_rtp_mode, dev_strict_ssrc, dev_zone): (String, Option<i64>, String) =
            wvp_storage::db::query_as(
                "SELECT rtp_mode,strict_ssrc,network_zone FROM devices WHERE id=?",
            )
            .bind(&device)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?
            .unwrap_or_else(|| (String::new(), None, "lan".into()));
        let mode_ov = RtpMode::parse(&dev_rtp_mode);
        let ssrc_ov = dev_strict_ssrc.map(|v| v != 0);
        let mut iter = a
            .media
            .select_candidates(a, &dev_zone, mode_ov, ssrc_ov)
            .await
            .into_iter();
        let media = iter.next().ok_or(Code::SERVICE_UNAVAILABLE)?;
        let fallbacks: Vec<Media> = iter.collect();
        let _slot = a.media.reserve(media.node_id());
        let (lease, launch) = self
            .acquire(channel_id, profile, owner, account, &domain)
            .await?;
        if let Some((stream, ssrc)) = launch {
            if let Some(src) = self
                .0
                .lock()
                .await
                .get_mut(&(channel_id.to_owned(), profile))
            {
                src.media = Some(media.clone());
            }
            let pool = self.clone();
            let presence = a.presence.clone();
            let db = a.db.clone();
            let key = (channel_id.to_owned(), profile);
            tokio::spawn(async move {
                if let Some(dialog) = sip::Dialog::create(&presence, &device, &code, &stream).await
                {
                    pool.run(key, stream, ssrc, media, fallbacks, dialog, Some(db))
                        .await;
                } else {
                    pool.0.lock().await.remove(&key);
                }
            });
        }
        Ok(lease)
    }
    pub async fn start_any_for_owner(
        &self,
        a: &App,
        channel_id: &str,
        profile: Profile,
        owner: &str,
        account: &str,
    ) -> Result<String, Code> {
        let source_type: Option<String> =
            wvp_storage::db::query_scalar("SELECT source_type FROM channels WHERE channel_id=?")
                .bind(channel_id)
                .fetch_optional(&a.db)
                .await
                .map_err(internal)?;
        match source_type.as_deref() {
            Some("proxy" | "push") => {
                self.start_external_for_owner(
                    a,
                    channel_id,
                    source_type.as_deref().unwrap(),
                    profile,
                    owner,
                    account,
                )
                .await
            }
            Some("jt808") => {
                self.start_proxied_for_owner(
                    a,
                    ProxiedKind::Jt808,
                    channel_id,
                    profile,
                    owner,
                    account,
                )
                .await
            }
            Some("onvif") => {
                self.start_proxied_for_owner(
                    a,
                    ProxiedKind::Onvif,
                    channel_id,
                    profile,
                    owner,
                    account,
                )
                .await
            }
            Some("vendor") => {
                self.start_proxied_for_owner(
                    a,
                    ProxiedKind::Vendor,
                    channel_id,
                    profile,
                    owner,
                    account,
                )
                .await
            }
            Some(_) => {
                self.start_gb_for_app(a, channel_id, profile, owner, account)
                    .await
            }
            None => Err(Code::NOT_FOUND),
        }
    }
    #[allow(clippy::too_many_arguments)]
    async fn start_external_for_owner(
        &self,
        a: &App,
        channel_id: &str,
        source_type: &str,
        profile: Profile,
        owner: &str,
        account: &str,
    ) -> Result<String, Code> {
        if let Some(lease) = {
            let mut all = self.0.lock().await;
            let key = (channel_id.to_owned(), profile);
            if let Some(src) = all.get_mut(&key) {
                if !matches!(src.phase, "starting" | "ready") {
                    return Err(Code::CONFLICT);
                }
                let lease = random();
                src.viewers.insert(
                    lease.clone(),
                    Viewer {
                        id: format!("{:016x}", rand::random::<u64>()),
                        owner: owner.into(),
                        account: account.into(),
                        until: Instant::now() + TTL,
                        tokens: Vec::new(),
                        hls_grant: None,
                        sessions: HashSet::new(),
                    },
                );
                src.empty_since = None;
                Some(lease)
            } else {
                None
            }
        } {
            return Ok(lease);
        }

        let (stream, media, is_proxy) = if source_type == "proxy" {
            let (st, m, _) = a.streams.ensure_proxy_for_live(a, channel_id).await?;
            (st, m, true)
        } else {
            let (st, m) = a.streams.push_info_for_live(a, channel_id).await?;
            (st, m, false)
        };

        let key = (channel_id.to_owned(), profile);
        let lease = random();
        {
            let mut all = self.0.lock().await;
            if let Some(src) = all.get_mut(&key) {
                if !matches!(src.phase, "starting" | "ready") {
                    return Err(Code::CONFLICT);
                }
                src.viewers.insert(
                    lease.clone(),
                    Viewer {
                        id: format!("{:016x}", rand::random::<u64>()),
                        owner: owner.into(),
                        account: account.into(),
                        until: Instant::now() + TTL,
                        tokens: Vec::new(),
                        hls_grant: None,
                        sessions: HashSet::new(),
                    },
                );
                src.empty_since = None;
                return Ok(lease);
            }
            let mut viewers = HashMap::new();
            viewers.insert(
                lease.clone(),
                Viewer {
                    id: format!("{:016x}", rand::random::<u64>()),
                    owner: owner.into(),
                    account: account.into(),
                    until: Instant::now() + TTL,
                    tokens: Vec::new(),
                    hls_grant: None,
                    sessions: HashSet::new(),
                },
            );
            all.insert(
                key.clone(),
                Source {
                    media: Some(media.clone()),
                    changed: None,
                    stream: stream.clone(),
                    ssrc: String::new(),
                    phase: "starting",
                    progress: "media",
                    url: None,
                    viewers,
                    pinned: HashSet::new(),
                    empty_since: None,
                    tracks: Default::default(),
                },
            );
        }
        let pool = self.clone();
        let app_c = a.clone();
        tokio::spawn(async move {
            pool.run_external(key, stream, media, is_proxy, app_c).await;
        });
        Ok(lease)
    }
    async fn start_proxied_for_owner(
        &self,
        a: &App,
        kind: ProxiedKind,
        channel_id: &str,
        profile: Profile,
        owner: &str,
        account: &str,
    ) -> Result<String, Code> {
        // Serialize duplicate opens without blocking unrelated channel groups.
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        channel_id.hash(&mut hash);
        let _opening = self.1[hash.finish() as usize % self.1.len()].lock().await;
        if let Some(lease) = {
            let mut all = self.0.lock().await;
            let key = (channel_id.to_owned(), profile);
            if let Some(src) = all.get_mut(&key) {
                if !matches!(src.phase, "starting" | "ready") {
                    return Err(Code::CONFLICT);
                }
                let lease = random();
                src.viewers.insert(
                    lease.clone(),
                    Viewer {
                        id: format!("{:016x}", rand::random::<u64>()),
                        owner: owner.into(),
                        account: account.into(),
                        until: Instant::now() + TTL,
                        tokens: Vec::new(),
                        hls_grant: None,
                        sessions: HashSet::new(),
                    },
                );
                src.empty_since = None;
                Some(lease)
            } else {
                None
            }
        } {
            return Ok(lease);
        }
        let (stream, media) = match kind {
            ProxiedKind::Jt808 => {
                a.jt808
                    .start_channel_live(a, channel_id, profile == Profile::Sub)
                    .await?
            }
            ProxiedKind::Onvif => a.onvif.ensure_stream_for_live(a, channel_id).await?,
            ProxiedKind::Vendor => a.vendor.ensure_stream_for_live(a, channel_id).await?,
        };
        let key = (channel_id.to_owned(), profile);
        let lease = random();
        {
            let mut all = self.0.lock().await;
            let mut viewers = HashMap::new();
            viewers.insert(
                lease.clone(),
                Viewer {
                    id: format!("{:016x}", rand::random::<u64>()),
                    owner: owner.into(),
                    account: account.into(),
                    until: Instant::now() + TTL,
                    tokens: Vec::new(),
                    hls_grant: None,
                    sessions: HashSet::new(),
                },
            );
            all.insert(
                key.clone(),
                Source {
                    media: Some(media.clone()),
                    changed: None,
                    stream: stream.clone(),
                    ssrc: String::new(),
                    phase: "starting",
                    progress: "media",
                    url: None,
                    viewers,
                    pinned: HashSet::new(),
                    empty_since: None,
                    tracks: Default::default(),
                },
            );
        }
        let pool = self.clone();
        let app_c = a.clone();
        tokio::spawn(async move {
            let start = Instant::now();
            let mut next = start;
            let mut ready = false;
            let mut misses = 0;
            let mut failure = "closing";
            loop {
                if pool.idle(&key).await {
                    break;
                }
                let changed = pool
                    .0
                    .lock()
                    .await
                    .get_mut(&key)
                    .and_then(|s| s.changed.take());
                if changed.is_some() || Instant::now() >= next {
                    if changed == Some(true) || media.online(&stream).await == Some(true) {
                        misses = 0;
                        if !ready {
                            if let Some(info) = media.media_info(&stream).await {
                                pool.set_tracks(&key, info.clone()).await;
                                app_c.events.publish_stream_ready(
                                    &key.0,
                                    key.1.as_str(),
                                    &info.video_codec,
                                    info.width,
                                    info.height,
                                );
                            }
                            pool.phase(&key, "ready", Some(media.playback(&stream, "")))
                                .await;
                            ready = true;
                        }
                    } else {
                        misses += 1;
                        if (!ready && start.elapsed() >= Duration::from_secs(12))
                            || (ready && misses >= 3)
                        {
                            failure = "media_timeout";
                            break;
                        }
                    }
                    next = Instant::now()
                        + if ready {
                            Duration::from_secs(5)
                        } else {
                            Duration::from_millis(250)
                        };
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            pool.phase(&key, failure, None).await;
            match kind {
                ProxiedKind::Jt808 => {
                    app_c.jt808.stop_channel_live(&app_c.db, &key.0).await;
                    let _ = media.close(&stream).await;
                }
                ProxiedKind::Onvif | ProxiedKind::Vendor => {
                    let proxy = format!("__defaultVhost__/rtp/{stream}");
                    let _ = media.del_stream_proxy(&proxy).await;
                }
            }
            let mut all = pool.0.lock().await;
            if all.get(&key).is_some_and(|s| s.stream == stream) {
                all.remove(&key);
            }
        });
        Ok(lease)
    }
    async fn run_external(
        &self,
        key: SourceKey,
        stream: String,
        media: Media,
        is_proxy: bool,
        a: App,
    ) {
        let start = Instant::now();
        let mut next = start;
        let mut ready = false;
        let mut misses = 0;
        let mut failure = "closing";
        loop {
            if self.idle(&key).await {
                break;
            }
            let changed = self
                .0
                .lock()
                .await
                .get_mut(&key)
                .and_then(|s| s.changed.take());
            if changed.is_some() || Instant::now() >= next {
                if changed == Some(true) || media.online(&stream).await == Some(true) {
                    misses = 0;
                    if !ready {
                        self.phase(&key, "ready", Some(media.playback(&stream, "")))
                            .await;
                        ready = true;
                    }
                } else {
                    misses += 1;
                    if (!ready && start.elapsed() >= Duration::from_secs(12))
                        || (ready && misses >= 3)
                    {
                        failure = "media_timeout";
                        break;
                    }
                }
                next = Instant::now()
                    + if ready {
                        Duration::from_secs(5)
                    } else {
                        Duration::from_millis(250)
                    };
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        self.phase(&key, failure, None).await;
        if is_proxy {
            a.streams.on_proxy_live_stopped(&a, &key.0).await;
        }
        if failure != "closing" {
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        let mut all = self.0.lock().await;
        if all.get(&key).is_some_and(|s| s.stream == stream) {
            all.remove(&key);
        }
    }
    pub async fn renew_for_owner(
        &self,
        channel_id: &str,
        lease: &str,
        owner: &str,
    ) -> Result<Value, Code> {
        let mut all = self.0.lock().await;
        let now = Instant::now();
        let Some(((_, profile), src)) = all.iter_mut().find(|((ch, _), s)| {
            ch == channel_id
                && s.viewers
                    .get(lease)
                    .is_some_and(|v| v.owner == owner && v.until > now)
        }) else {
            return Err(Code::NOT_FOUND);
        };
        let profile_name = profile.as_str();
        let v = src.viewers.get_mut(lease).unwrap();
        v.until = now + TTL;
        let (url, ts_url, hls_url, fmp4_hls_url) = if src.phase == "ready" {
            let (flv_tok, ts_tok) = v.ws_token_pair(now);
            let ht = v.hls_token(now);
            let ws = src
                .media
                .as_ref()
                .map(|m| m.playback(&src.stream, &flv_tok))
                .or_else(|| src.url.clone());
            let ts = src
                .media
                .as_ref()
                .map(|m| m.ts_playback(&src.stream, &ts_tok));
            let hls = src.media.as_ref().map(|m| m.hls_playback(&src.stream, &ht));
            let fmp4 = src
                .media
                .as_ref()
                .map(|m| m.fmp4_hls_playback(&src.stream, &ht));
            (ws, ts, hls, fmp4)
        } else {
            (None, None, None, None)
        };
        Ok(json!({
            "state": src.phase,
            "progress": src.progress,
            "profile": profile_name,
            "url": url,
            "ts_url": ts_url,
            "hls_url": hls_url,
            "fmp4_hls_url": fmp4_hls_url,
            "video_codec": src.tracks.video_codec,
            "audio_codec": src.tracks.audio_codec,
            "width": src.tracks.width,
            "height": src.tracks.height,
            "fps": src.tracks.fps,
        }))
    }
    pub async fn offer_for_owner(
        &self,
        channel_id: &str,
        lease: &str,
        owner: &str,
        sdp: String,
    ) -> Result<Value, Code> {
        if sdp.len() > 65536 || !sdp.starts_with("v=0") || !sdp.contains("m=video ") {
            return Err(Code::BAD_REQUEST);
        }
        let (stream, media, play_token) = {
            let mut all = self.0.lock().await;
            let has_ready = all
                .iter()
                .any(|((ch, _), s)| ch == channel_id && s.phase == "ready");
            if !has_ready {
                return Err(Code::CONFLICT);
            }
            let now = Instant::now();
            let Some(src) = all
                .iter_mut()
                .filter(|((ch, _), s)| ch == channel_id && s.phase == "ready")
                .map(|(_, s)| s)
                .find(|s| {
                    s.viewers
                        .get(lease)
                        .is_some_and(|v| v.owner == owner && v.until > now)
                })
            else {
                return Err(Code::FORBIDDEN);
            };
            let play_token = src.viewers.get_mut(lease).unwrap().mint_token(now);
            (
                src.stream.clone(),
                src.media.clone().ok_or(Code::SERVICE_UNAVAILABLE)?,
                play_token,
            )
        };
        let (answer, session) = media
            .negotiate(&stream, &play_token, sdp)
            .await
            .ok_or(Code::BAD_GATEWAY)?;
        if !self.owns(channel_id, lease, owner).await {
            if let Some(sid) = session {
                let _ = media.kick(&sid).await;
            }
            return Err(Code::FORBIDDEN);
        }
        if let Some(sid) = session {
            self.attach_session(channel_id, lease, owner, &sid).await;
        }
        Ok(json!({"type":"answer","sdp":answer}))
    }
    pub async fn stop_for_owner(&self, channel_id: &str, lease: &str, owner: &str) {
        let mut kick = Vec::new();
        {
            let mut all = self.0.lock().await;
            for ((ch, _), s) in all.iter_mut() {
                if ch != channel_id {
                    continue;
                }
                if s.viewers.get(lease).is_some_and(|v| v.owner == owner)
                    && let Some(removed) = s.viewers.remove(lease)
                    && !removed.sessions.is_empty()
                    && let Some(media) = s.media.clone()
                {
                    kick.push((media, removed.sessions.into_iter().collect()));
                }
            }
        }
        kick_all(kick).await;
    }
}
pub async fn start(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<Start>,
) -> Result<Json<Value>, Code> {
    let id = p.channel_id;
    let profile = p.profile;
    let user = authorize(&a, &h, "live:play", &id).await?;
    let owner = token(&h)?;
    let lease = a
        .live
        .start_any_for_owner(&a, &id, profile, owner.as_str(), &user)
        .await?;
    Ok(Json(json!({"lease":lease,"profile":profile.as_str()})))
}
#[derive(Deserialize)]
pub struct Control {
    lease: String,
}
#[derive(Deserialize)]
pub struct Revoke {
    viewer: String,
}
#[derive(Deserialize)]
pub struct Offer {
    lease: String,
    sdp: String,
}
pub async fn list(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    let user = crate::auth::has_any_role_with_action(&a, &h, "live:play").await?;
    let owner = token(&h)?;
    let (visible_all, visible_channels) =
        crate::auth::allowed_channels_for_action(&a.db, &user, "live:play").await?;
    let global_user_mgr = authorize(&a, &h, "user:manage", "*").await.is_ok();
    let (dev_all, dev_channels) =
        crate::auth::allowed_channels_for_action(&a.db, &user, "device:add").await?;
    Ok(Json(Value::Array(
        a.live
            .list_filtered(
                owner.as_str(),
                &user,
                visible_all,
                &visible_channels,
                global_user_mgr || dev_all,
                &dev_channels,
            )
            .await,
    )))
}
pub async fn revoke(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<Revoke>,
) -> Result<Code, Code> {
    let caller = authorize(&a, &h, "live:play", &id).await?;
    let target_account = a.live.viewer_account(&id, &p.viewer).await;
    let is_self = target_account.as_deref() == Some(caller.as_str());
    if !is_self
        && authorize(&a, &h, "device:add", &id).await.is_err()
        && authorize(&a, &h, "user:manage", "*").await.is_err()
    {
        return Err(Code::FORBIDDEN);
    }
    if a.live.revoke_viewer(&id, &p.viewer).await {
        crate::audit::record(&a.db, &caller, "live.revoke", &id, &p.viewer).await;
        Ok(Code::NO_CONTENT)
    } else {
        Err(Code::NOT_FOUND)
    }
}
pub async fn offer(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<Offer>,
) -> Result<Json<Value>, Code> {
    authorize(&a, &h, "live:play", &id).await?;
    let owner = token(&h)?;
    a.live
        .offer_for_owner(&id, &p.lease, owner.as_str(), p.sdp)
        .await
        .map(Json)
}
pub async fn renew(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<Control>,
) -> Result<Json<Value>, Code> {
    let grant = authorize(&a, &h, "live:play", &id).await;
    let owner = token(&h)?;
    let mut kick = Vec::new();
    let result = {
        let mut all = a.live.0.lock().await;
        let now = Instant::now();
        let Some(((_, profile), src)) = all.iter_mut().find(|((ch, _), s)| {
            ch == &id
                && s.viewers
                    .get(&p.lease)
                    .is_some_and(|v| v.owner == owner.as_str() && v.until > now)
        }) else {
            return Err(Code::NOT_FOUND);
        };
        let profile_name = profile.as_str();
        if let Err(code) = grant {
            if let Some(removed) = src.viewers.remove(&p.lease)
                && !removed.sessions.is_empty()
                && let Some(media) = src.media.clone()
            {
                kick.push((media, removed.sessions.into_iter().collect()));
            }
            Err(code)
        } else {
            let v = src.viewers.get_mut(&p.lease).unwrap();
            v.until = now + TTL;
            let (url, ts_url, hls_url, fmp4_hls_url) = if src.phase == "ready" {
                let (flv_tok, ts_tok) = v.ws_token_pair(now);
                let ht = v.hls_token(now);
                let ws = src
                    .media
                    .as_ref()
                    .map(|m| m.playback(&src.stream, &flv_tok))
                    .or_else(|| src.url.clone());
                let ts = src
                    .media
                    .as_ref()
                    .map(|m| m.ts_playback(&src.stream, &ts_tok));
                let hls = src.media.as_ref().map(|m| m.hls_playback(&src.stream, &ht));
                let fmp4 = src
                    .media
                    .as_ref()
                    .map(|m| m.fmp4_hls_playback(&src.stream, &ht));
                (ws, ts, hls, fmp4)
            } else {
                (None, None, None, None)
            };
            Ok(json!({
                "state": src.phase,
                "progress": src.progress,
                "profile": profile_name,
                "url": url,
                "ts_url": ts_url,
                "hls_url": hls_url,
                "fmp4_hls_url": fmp4_hls_url,
                "video_codec": src.tracks.video_codec,
                "audio_codec": src.tracks.audio_codec,
                "width": src.tracks.width,
                "height": src.tracks.height,
                "fps": src.tracks.fps,
                "transcode_available": a.transcoder.available(),
            }))
        }
    };
    kick_all(kick).await;
    result.map(Json)
}
pub async fn stop(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<Control>,
) -> Result<Code, Code> {
    crate::account(&a, &h).await?;
    let owner = token(&h)?;
    a.live.stop_for_owner(&id, &p.lease, owner.as_str()).await;
    Ok(Code::NO_CONTENT)
}

#[cfg(test)]
impl Pool {
    pub async fn seed_ready_for_test(
        &self,
        channel: &str,
        owner: &str,
        account: &str,
        media: Media,
    ) -> (String, String) {
        let (lease, launch) = self
            .acquire(channel, Profile::Main, owner, account, "20000")
            .await
            .unwrap();
        let (stream, _) = launch.unwrap();
        let mut all = self.0.lock().await;
        let src = all.get_mut(&(channel.into(), Profile::Main)).unwrap();
        src.media = Some(media.clone());
        src.phase = "ready";
        src.url = Some(media.playback(&stream, ""));
        (lease, stream)
    }
    pub async fn seed_viewer_for_test(&self, channel: &str, owner: &str, account: &str) -> String {
        let (lease, other) = self
            .acquire(channel, Profile::Main, owner, account, "20000")
            .await
            .unwrap();
        assert!(other.is_none());
        lease
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::post};
    use tokio::{
        net::{TcpListener, UdpSocket},
        time::timeout,
    };
    async fn receive(ipc: &UdpSocket, method: &str) -> String {
        let mut buf = [0; 4096];
        let len = timeout(Duration::from_secs(3), ipc.recv(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let data = std::str::from_utf8(&buf[..len]).unwrap();
        assert!(data.starts_with(method), "{data}");
        data.to_owned()
    }
    fn response(request: &str, status: &str) -> String {
        let mut raw = format!("SIP/2.0 {status}\r\n");
        for name in ["Via:", "From:", "To:", "Call-ID:", "CSeq:"] {
            let line = request.lines().find(|s| s.starts_with(name)).unwrap();
            raw.push_str(line);
            if name == "To:" && !line.contains(";tag=") {
                raw.push_str(";tag=remote")
            }
            raw.push_str("\r\n")
        }
        raw.push_str("Content-Length: 0\r\n\r\n");
        raw
    }
    #[tokio::test]
    async fn allocate_invite_share_and_release() {
        let (state, ipc, task) = sip::tests::camera().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let media = Media::local(listener.local_addr().unwrap());
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let app = Router::new().route(
            "/index/api/{method}",
            post(move |Path(method): Path<String>, body: String| {
                let tx = tx.clone();
                async move {
                    tx.send((method.clone(), body)).await.unwrap();
                    Json(match method.as_str() {
                        "openRtpServer" => json!({"code":0,"port":30010}),
                        "isMediaOnline" => json!({"code":0,"online":true}),
                        "closeRtpServer" => json!({"code":0,"hit":1}),
                        _ => json!({"code":-1}),
                    })
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let pool = Pool::default();
        let key = ("channel".into(), Profile::Main);
        let (a, launch) = pool
            .acquire("channel", Profile::Main, "alice", "admin", "20000")
            .await
            .unwrap();
        let (b, other) = pool
            .acquire("channel", Profile::Main, "bob", "admin", "20000")
            .await
            .unwrap();
        assert_ne!(a, b);
        assert!(other.is_none());
        let (stream, ssrc) = launch.unwrap();
        let dialog = sip::Dialog::create(
            &state,
            "34020000001320000001",
            "34020000001320000010",
            &stream,
        )
        .await
        .unwrap();
        let worker = tokio::spawn({
            let p = pool.clone();
            let stream = stream.clone();
            let ssrc = ssrc.clone();
            async move {
                p.run(
                    ("channel".into(), Profile::Main),
                    stream,
                    ssrc,
                    media,
                    Vec::new(),
                    dialog,
                    None,
                )
                .await
            }
        });
        let invite = receive(&ipc, "INVITE ").await;
        let pending = pool.renew_for_owner("channel", &a, "alice").await.unwrap();
        assert_eq!(pending["progress"], "invite");
        assert_eq!(pending["state"], "starting");
        assert!(pending["url"].is_null());
        assert!(pool.renew_for_owner("channel", &a, "bob").await.is_err());
        assert!(invite.contains("m=video 30010 RTP/AVP 96"));
        assert!(invite.contains(&format!("y={ssrc}\r\n")));
        let (method, form) = rx.recv().await.unwrap();
        assert_eq!(method, "openRtpServer");
        assert!(form.contains(&stream) && form.contains("secret=test"));
        let ok = response(&invite, "200 OK");
        ipc.send(ok.as_bytes()).await.unwrap();
        let ack = receive(&ipc, "ACK ").await;
        assert!(ack.contains(";tag=remote"));
        ipc.send(ok.as_bytes()).await.unwrap();
        assert_eq!(receive(&ipc, "ACK ").await, ack);
        assert_eq!(rx.recv().await.unwrap().0, "isMediaOnline");
        assert_eq!(rx.recv().await.unwrap().0, "getMediaInfo");
        let ready = pool.renew_for_owner("channel", &b, "bob").await.unwrap();
        assert_eq!(ready["progress"], "media");
        pool.logout("alice").await;
        {
            let all = pool.0.lock().await;
            let source = &all[&key];
            assert_eq!(source.phase, "ready");
            assert!(
                source
                    .url
                    .as_ref()
                    .unwrap()
                    .ends_with(&format!("/rtp/{stream}.live.flv"))
            );
            assert_eq!(source.viewers.len(), 1);
        }
        pool.logout("bob").await;
        assert!(!pool.idle(&key).await);
        pool.0.lock().await.get_mut(&key).unwrap().empty_since =
            Some(Instant::now() - Duration::from_secs(11));
        let bye = receive(&ipc, "BYE ").await;
        ipc.send(response(&bye, "200 OK").as_bytes()).await.unwrap();
        timeout(Duration::from_secs(3), worker)
            .await
            .unwrap()
            .unwrap();
        let (method, form) = rx.recv().await.unwrap();
        assert_eq!(method, "closeRtpServer");
        assert!(form.contains(&stream));
        assert!(pool.0.lock().await.is_empty());
        task.abort();
        server.abort();
    }
    #[tokio::test]
    async fn hooks_cannot_grant_a_lease_or_match_a_previous_stream() {
        let pool = Pool::default();
        let key = ("a".into(), Profile::Main);
        let (lease, launch) = pool
            .acquire("a", Profile::Main, "viewer", "admin", "20000")
            .await
            .unwrap();
        let (stream, _) = launch.unwrap();
        pool.notify("wvp_old", true).await;
        assert!(pool.0.lock().await[&key].changed.is_none());
        pool.notify(&stream, true).await;
        assert_eq!(pool.0.lock().await[&key].changed, Some(true));
        assert!(!pool.owns("a", &lease, "viewer").await);
        pool.phase(&key, "ready", None).await;
        assert!(pool.owns("a", &lease, "viewer").await);
        assert!(!pool.owns("a", &lease, "other").await);
        pool.logout("viewer").await;
        assert!(!pool.owns("a", &lease, "viewer").await);
    }
    #[tokio::test]
    async fn play_token_is_single_use_and_revoke_kicks_only_target_viewer() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let media = Media::local(listener.local_addr().unwrap());
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let app = Router::new().route(
            "/index/api/kick_session",
            post(move |body: String| {
                let tx = tx.clone();
                async move {
                    tx.send(body).await.unwrap();
                    Json(json!({"code":0,"msg":"success"}))
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let pool = Pool::default();
        let key = ("ch1".into(), Profile::Main);
        let (lease_a, launch) = pool
            .acquire("ch1", Profile::Main, "alice-session", "alice", "20000")
            .await
            .unwrap();
        let (stream, _) = launch.unwrap();
        let (lease_b, other) = pool
            .acquire("ch1", Profile::Main, "bob-session", "bob", "20000")
            .await
            .unwrap();
        assert!(other.is_none());
        {
            let mut all = pool.0.lock().await;
            let src = all.get_mut(&key).unwrap();
            src.media = Some(media.clone());
            src.phase = "ready";
        }
        let tok_a = pool
            .issue_token("ch1", &lease_a, "alice-session")
            .await
            .unwrap();
        let tok_b = pool
            .issue_token("ch1", &lease_b, "bob-session")
            .await
            .unwrap();
        assert!(!pool.authorize_play("wvp_other", &tok_a, "sess-a").await);
        assert!(pool.authorize_play(&stream, &tok_a, "sess-a").await);
        // Single-use: replaying Alice's token must be rejected.
        assert!(!pool.authorize_play(&stream, &tok_a, "sess-attacker").await);
        assert!(pool.authorize_play(&stream, &tok_b, "sess-b").await);
        // Logging out Alice kicks only Alice's ZLM session; Bob stays connected.
        pool.logout("alice-session").await;
        let kicked = timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(kicked.contains("id=sess-a"));
        assert!(rx.try_recv().is_err());
        assert!(!pool.owns("ch1", &lease_a, "alice-session").await);
        assert!(pool.owns("ch1", &lease_b, "bob-session").await);
        // Detaching Bob via on_flow_report means stopping Bob does not kick a closed session.
        pool.detach_session(&stream, "sess-b").await;
        let listed = pool.list("bob-session").await;
        let viewer_id = listed[0]["viewers"][0]["id"].as_str().unwrap().to_owned();
        assert!(pool.revoke_viewer("ch1", &viewer_id).await);
        assert!(rx.try_recv().is_err());
        assert!(!pool.owns("ch1", &lease_b, "bob-session").await);
        server.abort();
    }
    #[tokio::test(start_paused = true)]
    async fn expired_leases_and_grace() {
        let pool = Pool::default();
        let key = ("channel".into(), Profile::Main);
        pool.acquire("channel", Profile::Main, "a", "admin", "20000")
            .await
            .unwrap();
        tokio::time::advance(TTL).await;
        assert!(!pool.idle(&key).await);
        assert!(
            pool.acquire("channel", Profile::Main, "b", "admin", "20000")
                .await
                .unwrap()
                .1
                .is_none()
        );
        tokio::time::advance(Duration::from_secs(11)).await;
        assert!(!pool.idle(&key).await);
        pool.logout("b").await;
        assert!(!pool.idle(&key).await);
        tokio::time::advance(Duration::from_secs(11)).await;
        assert!(pool.idle(&key).await);
        assert!(
            pool.acquire("channel", Profile::Main, "c", "admin", "20000")
                .await
                .is_err()
        );
    }
    #[tokio::test]
    async fn expired_viewer_is_kicked_while_other_viewer_continues() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let media = Media::local(listener.local_addr().unwrap());
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let app = Router::new().route(
            "/index/api/kick_session",
            post(move |body: String| {
                let tx = tx.clone();
                async move {
                    tx.send(body).await.unwrap();
                    Json(json!({"code":0,"msg":"success"}))
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let pool = Pool::default();
        let key = ("ch1".into(), Profile::Main);
        let (lease_a, launch) = pool
            .acquire("ch1", Profile::Main, "alice-tok", "alice", "20000")
            .await
            .unwrap();
        let (stream, _) = launch.unwrap();
        let (lease_b, _) = pool
            .acquire("ch1", Profile::Main, "bob-tok", "bob", "20000")
            .await
            .unwrap();
        {
            let mut all = pool.0.lock().await;
            let src = all.get_mut(&key).unwrap();
            src.media = Some(media);
            src.phase = "ready";
        }
        let tok_a = pool
            .issue_token("ch1", &lease_a, "alice-tok")
            .await
            .unwrap();
        let tok_b = pool.issue_token("ch1", &lease_b, "bob-tok").await.unwrap();
        assert!(pool.authorize_play(&stream, &tok_a, "sess-expired").await);
        assert!(pool.authorize_play(&stream, &tok_b, "sess-active").await);
        pool.0
            .lock()
            .await
            .get_mut(&key)
            .unwrap()
            .viewers
            .get_mut(&lease_a)
            .unwrap()
            .until = Instant::now() - Duration::from_secs(1);
        assert!(!pool.idle(&key).await);
        let kicked = timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(kicked.contains("id=sess-expired"));
        assert!(rx.try_recv().is_err());
        assert!(pool.owns("ch1", &lease_b, "bob-tok").await);
        server.abort();
    }
    #[tokio::test]
    async fn negative_and_late_invite_answers() {
        let (state, ipc, task) = sip::tests::camera().await;
        for late in [false, true] {
            let mut dialog = sip::Dialog::create(
                &state,
                "34020000001320000001",
                "34020000001320000010",
                &random(),
            )
            .await
            .unwrap();
            let worker = tokio::spawn(async move {
                let ok = dialog
                    .invite(
                        std::net::Ipv4Addr::LOCALHOST,
                        30100,
                        "0200000001",
                        RtpMode::Udp,
                        false,
                    )
                    .await
                    .established;
                assert!(!ok);
                dialog.finish(ok, true).await;
            });
            let invite = receive(&ipc, "INVITE ").await;
            if late {
                ipc.send(response(&invite, "100 Trying").as_bytes())
                    .await
                    .unwrap();
                let mut buf = [0; 2048];
                let len = timeout(Duration::from_secs(13), ipc.recv(&mut buf))
                    .await
                    .unwrap()
                    .unwrap();
                assert!(buf[..len].starts_with(b"CANCEL "));
                ipc.send(response(&invite, "200 OK").as_bytes())
                    .await
                    .unwrap();
                receive(&ipc, "ACK ").await;
                let bye = receive(&ipc, "BYE ").await;
                ipc.send(response(&bye, "200 OK").as_bytes()).await.unwrap();
            } else {
                ipc.send(response(&invite, "486 Busy Here").as_bytes())
                    .await
                    .unwrap();
                let ack = receive(&ipc, "ACK ").await;
                assert!(ack.contains("CSeq: 1 ACK"));
            }
            timeout(Duration::from_secs(4), worker)
                .await
                .unwrap()
                .unwrap();
        }
        task.abort();
    }
    #[tokio::test]
    async fn persist_and_recover_orphaned_dialog() {
        let db = DbPool::connect_sqlite_memory().await.unwrap();
        db.execute_raw(wvp_storage::SCHEMA_SQL).await.unwrap();
        // Non-WVP namespace entry must never be touched by recovery.
        wvp_storage::db::query(
            "INSERT INTO active_dialogs(call_id,channel_id,device_id,channel_code,stream_id,ssrc,rtp_port,from_header,to_header,remote_target,peer_addr,transport,cseq,established) VALUES('foreign','ch-x','34020000001320000001','34020000001320000010','other_stream','0200000099',30099,'<sip:a@b>;tag=1','<sip:c@b>;tag=2','sip:c@127.0.0.1:5060','127.0.0.1:5060','UDP',2,1)",
        )
        .execute(&db)
        .await
        .unwrap();

        let (state, ipc, task) = sip::tests::camera().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let media = Media::local(listener.local_addr().unwrap());
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let app = Router::new().route(
            "/index/api/{method}",
            post(move |Path(method): Path<String>, body: String| {
                let tx = tx.clone();
                async move {
                    tx.send((method.clone(), body)).await.unwrap();
                    Json(match method.as_str() {
                        "openRtpServer" => json!({"code":0,"port":30010}),
                        "isMediaOnline" => json!({"code":0,"online":true}),
                        "closeRtpServer" => json!({"code":0,"hit":1}),
                        _ => json!({"code":-1}),
                    })
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let pool = Pool::default();
        let (_, launch) = pool
            .acquire("channel", Profile::Main, "alice", "admin", "20000")
            .await
            .unwrap();
        let (stream, ssrc) = launch.unwrap();
        let dialog = sip::Dialog::create(
            &state,
            "34020000001320000001",
            "34020000001320000010",
            &stream,
        )
        .await
        .unwrap();
        let worker = tokio::spawn({
            let p = pool.clone();
            let stream = stream.clone();
            let ssrc = ssrc.clone();
            let db = db.clone();
            let media = media.clone();
            async move {
                p.run(
                    ("channel".into(), Profile::Main),
                    stream,
                    ssrc,
                    media,
                    Vec::new(),
                    dialog,
                    Some(db),
                )
                .await
            }
        });
        let invite = receive(&ipc, "INVITE ").await;
        assert_eq!(rx.recv().await.unwrap().0, "openRtpServer");
        ipc.send(response(&invite, "200 OK").as_bytes())
            .await
            .unwrap();
        let _ack = receive(&ipc, "ACK ").await;
        assert_eq!(rx.recv().await.unwrap().0, "isMediaOnline");
        assert_eq!(rx.recv().await.unwrap().0, "getMediaInfo");

        // Wait briefly for established dialog metadata to be persisted.
        let (established, to_header): (i64, String) = wvp_storage::db::query_as(
            "SELECT established,to_header FROM active_dialogs WHERE call_id=?",
        )
        .bind(&stream)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(established, 1);
        assert!(to_header.contains(";tag=remote"));

        // Simulate abrupt server crash without BYE or closeRtpServer.
        worker.abort();
        let _ = worker.await;

        // Fresh pool after restart recovers the orphaned dialog.
        let restarted = Pool::default();
        let recover_task = tokio::spawn({
            let restarted = restarted.clone();
            let db = db.clone();
            let state = state.clone();
            let media = media.clone();
            async move { restarted.recover(db, state, Some(media)).await }
        });
        let bye = receive(&ipc, "BYE ").await;
        assert!(bye.contains(&format!("Call-ID: {stream}\r\n")));
        assert!(bye.contains(";tag=remote"));
        assert!(bye.contains("CSeq: 2 BYE"));
        ipc.send(response(&bye, "200 OK").as_bytes()).await.unwrap();

        let reclaimed = timeout(Duration::from_secs(4), recover_task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reclaimed, 1);
        let mut closed = false;
        while let Ok((method, body)) = rx.try_recv() {
            if method == "closeRtpServer" && body.contains(&stream) {
                closed = true;
            }
        }
        assert!(closed, "expected closeRtpServer for {stream}");
        let remaining: Vec<String> =
            wvp_storage::db::query_scalar("SELECT call_id FROM active_dialogs ORDER BY call_id")
                .fetch_all(&db)
                .await
                .unwrap();
        assert_eq!(remaining, ["foreign"]);

        task.abort();
        server.abort();
    }
    #[tokio::test]
    async fn tcp_passive_invite_sdp_includes_setup_passive() {
        let (state, ipc, task) = sip::tests::camera().await;
        let mut dialog = sip::Dialog::create(
            &state,
            "34020000001320000001",
            "34020000001320000010",
            &random(),
        )
        .await
        .unwrap();
        let worker = tokio::spawn(async move {
            let ok = dialog
                .invite(
                    std::net::Ipv4Addr::LOCALHOST,
                    30020,
                    "0200000002",
                    RtpMode::TcpPassive,
                    false,
                )
                .await
                .established;
            assert!(ok);
            dialog.finish(ok, true).await;
        });
        let invite = receive(&ipc, "INVITE ").await;
        assert!(
            invite.contains("m=video 30020 TCP/RTP/AVP 96\r\n"),
            "{invite}"
        );
        assert!(invite.contains("a=setup:passive\r\n"), "{invite}");
        assert!(invite.contains("a=connection:new\r\n"), "{invite}");
        assert!(!invite.contains("a=streamnumber:"), "{invite}");
        assert!(invite.contains("y=0200000002\r\n"), "{invite}");
        ipc.send(response(&invite, "200 OK").as_bytes())
            .await
            .unwrap();
        receive(&ipc, "ACK ").await;
        let bye = receive(&ipc, "BYE ").await;
        ipc.send(response(&bye, "200 OK").as_bytes()).await.unwrap();
        timeout(Duration::from_secs(3), worker)
            .await
            .unwrap()
            .unwrap();
        task.abort();
    }
    #[tokio::test]
    async fn main_and_sub_profiles_isolate_sources_and_sub_sdp_sets_streamnumber() {
        let pool = Pool::default();
        let (lease_main_1, launch_main_1) = pool
            .acquire("ch1", Profile::Main, "u1", "alice", "20000")
            .await
            .unwrap();
        let (lease_main_2, launch_main_2) = pool
            .acquire("ch1", Profile::Main, "u2", "bob", "20000")
            .await
            .unwrap();
        let (lease_sub, launch_sub) = pool
            .acquire("ch1", Profile::Sub, "u3", "carol", "20000")
            .await
            .unwrap();
        assert!(launch_main_1.is_some());
        assert!(launch_main_2.is_none(), "same profile must share source");
        assert!(
            launch_sub.is_some(),
            "sub profile must open separate source"
        );
        assert_ne!(lease_main_1, lease_main_2);
        assert_ne!(lease_main_1, lease_sub);
        assert_ne!(
            launch_main_1.as_ref().unwrap().0,
            launch_sub.as_ref().unwrap().0
        );

        let (state, ipc, task) = sip::tests::camera().await;
        let mut dialog = sip::Dialog::create(
            &state,
            "34020000001320000001",
            "34020000001320000010",
            &random(),
        )
        .await
        .unwrap();
        let worker = tokio::spawn(async move {
            let ok = dialog
                .invite(
                    std::net::Ipv4Addr::LOCALHOST,
                    30030,
                    "0200000003",
                    RtpMode::Udp,
                    true,
                )
                .await
                .established;
            assert!(ok);
            dialog.finish(ok, true).await;
        });
        let invite = receive(&ipc, "INVITE ").await;
        assert!(invite.contains("a=streamnumber:1\r\n"), "{invite}");
        ipc.send(response(&invite, "200 OK").as_bytes())
            .await
            .unwrap();
        receive(&ipc, "ACK ").await;
        let bye = receive(&ipc, "BYE ").await;
        ipc.send(response(&bye, "200 OK").as_bytes()).await.unwrap();
        timeout(Duration::from_secs(3), worker)
            .await
            .unwrap()
            .unwrap();
        task.abort();
    }
    #[tokio::test]
    async fn tcp_active_invite_parses_200_sdp_and_calls_connect_rtp_server() {
        let (state, ipc, task) = sip::tests::camera().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let media = Media::local(listener.local_addr().unwrap())
            .with_overrides(Some(RtpMode::TcpActive), Some(true));
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let app = Router::new().route(
            "/index/api/{method}",
            post(move |Path(method): Path<String>, body: String| {
                let tx = tx.clone();
                async move {
                    tx.send((method.clone(), body)).await.unwrap();
                    Json(match method.as_str() {
                        "openRtpServer" => json!({"code":0,"port":30040}),
                        "connectRtpServer" => json!({"code":0}),
                        "isMediaOnline" => json!({"code":0,"online":true}),
                        "closeRtpServer" => json!({"code":0,"hit":1}),
                        _ => json!({"code":-1}),
                    })
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let pool = Pool::default();
        let key = ("ch-act".into(), Profile::Main);
        let (_lease, launch) = pool
            .acquire("ch-act", Profile::Main, "alice", "admin", "20000")
            .await
            .unwrap();
        let (stream, ssrc) = launch.unwrap();
        let dialog = sip::Dialog::create(
            &state,
            "34020000001320000001",
            "34020000001320000010",
            &stream,
        )
        .await
        .unwrap();
        let worker = tokio::spawn({
            let p = pool.clone();
            let stream = stream.clone();
            let ssrc = ssrc.clone();
            async move {
                p.run(key, stream, ssrc, media, Vec::new(), dialog, None)
                    .await
            }
        });

        let invite = receive(&ipc, "INVITE ").await;
        assert!(
            invite.contains("m=video 30040 TCP/RTP/AVP 96\r\n"),
            "{invite}"
        );
        assert!(invite.contains("a=setup:active\r\n"), "{invite}");
        let (m1, f1) = rx.recv().await.unwrap();
        assert_eq!(m1, "openRtpServer");
        assert!(f1.contains("tcp_mode=2"), "{f1}");

        // Device replies 200 OK with its listening passive TCP RTP address/port in SDP.
        let sdp = "v=0\r\no=34020000001320000001 0 0 IN IP4 127.0.0.1\r\ns=Play\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=video 45123 TCP/RTP/AVP 96\r\na=sendonly\r\na=setup:passive\r\n";
        let mut ok = String::from("SIP/2.0 200 OK\r\n");
        for name in ["Via:", "From:", "To:", "Call-ID:", "CSeq:"] {
            let line = invite.lines().find(|s| s.starts_with(name)).unwrap();
            ok.push_str(line);
            if name == "To:" && !line.contains(";tag=") {
                ok.push_str(";tag=devact");
            }
            ok.push_str("\r\n");
        }
        ok.push_str(&format!(
            "Content-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{sdp}",
            sdp.len()
        ));
        ipc.send(ok.as_bytes()).await.unwrap();
        receive(&ipc, "ACK ").await;

        let (m2, f2) = rx.recv().await.unwrap();
        assert_eq!(m2, "connectRtpServer");
        assert!(f2.contains("dst_url=127.0.0.1"), "{f2}");
        assert!(f2.contains("dst_port=45123"), "{f2}");
        assert_eq!(rx.recv().await.unwrap().0, "isMediaOnline");
        assert_eq!(rx.recv().await.unwrap().0, "getMediaInfo");

        pool.logout("alice").await;
        pool.0
            .lock()
            .await
            .get_mut(&("ch-act".into(), Profile::Main))
            .unwrap()
            .empty_since = Some(Instant::now() - Duration::from_secs(11));
        let bye = receive(&ipc, "BYE ").await;
        ipc.send(response(&bye, "200 OK").as_bytes()).await.unwrap();
        timeout(Duration::from_secs(3), worker)
            .await
            .unwrap()
            .unwrap();
        task.abort();
        server.abort();
    }
    #[tokio::test]
    async fn hls_window_binds_client_ip_and_rejects_after_revoke() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let media = Media::local(listener.local_addr().unwrap());
        let pool = Pool::default();
        let (lease, stream) = pool
            .seed_ready_for_test("ch-hls", "alice-sess", "alice", media)
            .await;
        let renewed = pool
            .renew_for_owner("ch-hls", &lease, "alice-sess")
            .await
            .unwrap();
        let hls_url = renewed["hls_url"].as_str().expect("missing hls_url");
        assert!(hls_url.contains(&format!("/rtp/{stream}/hls.m3u8?token=")));
        let hls_tok = hls_url.split_once("?token=").unwrap().1;

        // First HLS play from 10.0.0.5 succeeds and binds IP; repeated segment fetch from same IP succeeds.
        assert!(
            pool.authorize_play_request(&stream, hls_tok, "hls-1", "hls", "10.0.0.5")
                .await
        );
        assert!(
            pool.authorize_play_request(&stream, hls_tok, "hls-2", "hls", "10.0.0.5")
                .await
        );
        // Different client IP attempting to replay the HLS token must be rejected.
        assert!(
            !pool
                .authorize_play_request(&stream, hls_tok, "hls-evil", "hls", "10.0.0.99")
                .await
        );
        // After revoking / logging out the lease, subsequent HLS on_play is rejected immediately.
        pool.logout("alice-sess").await;
        assert!(
            !pool
                .authorize_play_request(&stream, hls_tok, "hls-3", "hls", "10.0.0.5")
                .await
        );
    }
}
