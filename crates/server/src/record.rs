//! GB/T 28181 device RecordInfo search, independent Playback/Download sessions, and MANSRTSP INFO control.
use crate::{
    App, Code, audit, auth, internal, sip, token,
    zlm::{Media, RtpMode},
};
use axum::{
    Json,
    extract::{Path, Query, State},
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
use tokio::{
    sync::{Mutex, mpsc},
    time::Instant,
};
use wvp_storage::DbPool;

const PB_TTL: Duration = Duration::from_secs(60);

enum SessionCmd {
    Info(String),
    Stop,
}

struct PlaybackSession {
    channel_id: String,
    owner: String,
    account: String,
    stream: String,
    ssrc: String,
    phase: &'static str,
    paused: bool,
    scale: f64,
    keyframe_only: bool,
    media: Option<Media>,
    expires: Instant,
    tokens: Vec<(String, Instant)>,
    sessions: HashSet<String>,
    cmd_tx: mpsc::Sender<SessionCmd>,
}

struct DownloadSession {
    channel_id: String,
    stream: String,
    account: String,
    media: Option<Media>,
    cmd_tx: mpsc::Sender<SessionCmd>,
}

#[derive(Default)]
struct Inner {
    playbacks: HashMap<String, PlaybackSession>,
    downloads: HashMap<String, DownloadSession>,
    #[cfg(test)]
    media_override: Option<Media>,
}

#[derive(Default, Clone)]
pub struct RecordPool(Arc<Mutex<Inner>>);

fn rand_hex() -> String {
    format!("{:032x}", rand::random::<u128>())
}

#[allow(clippy::too_many_arguments)]
async fn save_record_dialog(
    db: &DbPool,
    channel: &str,
    stream: &str,
    ssrc: &str,
    port: u16,
    kind: &str,
    zlm_node: &str,
    snap: &sip::DialogSnapshot,
) {
    let _ = wvp_storage::db::query(
        "INSERT INTO active_dialogs(call_id,channel_id,device_id,channel_code,stream_id,ssrc,rtp_port,from_header,to_header,remote_target,peer_addr,transport,cseq,established,session_kind,zlm_node) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,0,?,?) ON CONFLICT(call_id) DO UPDATE SET channel_id=excluded.channel_id,device_id=excluded.device_id,channel_code=excluded.channel_code,stream_id=excluded.stream_id,ssrc=excluded.ssrc,rtp_port=excluded.rtp_port,from_header=excluded.from_header,to_header=excluded.to_header,remote_target=excluded.remote_target,peer_addr=excluded.peer_addr,transport=excluded.transport,cseq=excluded.cseq,established=0,session_kind=excluded.session_kind,zlm_node=excluded.zlm_node,updated=CURRENT_TIMESTAMP",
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
    .bind(kind)
    .bind(zlm_node)
    .execute(db)
    .await;
}

impl RecordPool {
    #[cfg(test)]
    pub async fn set_media_override_for_test(&self, media: Media) {
        self.0.lock().await.media_override = Some(media);
    }

    async fn resolve_candidates(
        &self,
        a: &App,
        zone: &str,
        rtp_mode: Option<RtpMode>,
        strict: Option<bool>,
    ) -> Vec<Media> {
        #[cfg(test)]
        {
            if let Some(m) = self.0.lock().await.media_override.clone() {
                return vec![m.with_overrides(rtp_mode, strict)];
            }
        }
        a.media.select_candidates(a, zone, rtp_mode, strict).await
    }

    pub async fn active_count_by_node(&self) -> HashMap<String, usize> {
        let mut counts = HashMap::new();
        let inner = self.0.lock().await;
        for s in inner.playbacks.values() {
            if let Some(ref m) = s.media
                && !m.node_id().is_empty()
            {
                *counts.entry(m.node_id().to_owned()).or_insert(0) += 1;
            }
        }
        for d in inner.downloads.values() {
            if let Some(ref m) = d.media
                && !m.node_id().is_empty()
            {
                *counts.entry(m.node_id().to_owned()).or_insert(0) += 1;
            }
        }
        counts
    }

    pub async fn has_stream(&self, stream: &str) -> bool {
        let inner = self.0.lock().await;
        inner.playbacks.values().any(|s| s.stream == stream)
            || inner.downloads.values().any(|d| d.stream == stream)
    }

    pub async fn sessions_for_node(&self, node_id: &str) -> Vec<Value> {
        if node_id.is_empty() {
            return Vec::new();
        }
        let inner = self.0.lock().await;
        let mut out = Vec::new();
        for s in inner.playbacks.values() {
            if s.media.as_ref().is_some_and(|m| m.node_id() == node_id) {
                out.push(json!({
                    "kind": "playback",
                    "channel_id": s.channel_id,
                    "stream_id": s.stream,
                    "account": s.account,
                    "phase": s.phase,
                    "paused": s.paused,
                    "scale": s.scale,
                }));
            }
        }
        for (task_id, d) in &inner.downloads {
            if d.media.as_ref().is_some_and(|m| m.node_id() == node_id) {
                out.push(json!({
                    "kind": "download",
                    "task_id": task_id,
                    "channel_id": d.channel_id,
                    "stream_id": d.stream,
                    "account": d.account,
                    "status": "downloading",
                }));
            }
        }
        out
    }

    pub async fn evict_node(&self, node_id: &str) -> usize {
        if node_id.is_empty() {
            return 0;
        }
        let (removed_pb, removed_dl) = {
            let mut inner = self.0.lock().await;
            let pb_keys: Vec<String> = inner
                .playbacks
                .iter()
                .filter(|(_, s)| s.media.as_ref().is_some_and(|m| m.node_id() == node_id))
                .map(|(k, _)| k.clone())
                .collect();
            let pbs: Vec<PlaybackSession> = pb_keys
                .into_iter()
                .filter_map(|k| inner.playbacks.remove(&k))
                .collect();
            let dl_keys: Vec<String> = inner
                .downloads
                .iter()
                .filter(|(_, d)| d.media.as_ref().is_some_and(|m| m.node_id() == node_id))
                .map(|(k, _)| k.clone())
                .collect();
            let dls: Vec<DownloadSession> = dl_keys
                .into_iter()
                .filter_map(|k| inner.downloads.remove(&k))
                .collect();
            (pbs, dls)
        };
        let dl_count = removed_dl.len();
        for d in removed_dl {
            let _ = d.cmd_tx.send(SessionCmd::Stop).await;
        }
        Self::kick_and_stop(removed_pb).await + dl_count
    }

    pub async fn authorize_play_request(
        &self,
        stream: &str,
        play_token: &str,
        session_id: &str,
    ) -> bool {
        let mut inner = self.0.lock().await;
        let now = Instant::now();
        let Some(s) = inner
            .playbacks
            .values_mut()
            .find(|s| s.stream == stream && s.expires > now && s.phase == "ready")
        else {
            return false;
        };
        s.tokens.retain(|(_, exp)| *exp > now);
        if let Some(pos) = s
            .tokens
            .iter()
            .position(|(t, _)| bool::from(t.as_bytes().ct_eq(play_token.as_bytes())))
        {
            s.tokens.remove(pos);
            if !session_id.is_empty() {
                s.sessions.insert(session_id.to_owned());
            }
            true
        } else {
            false
        }
    }

    async fn kick_and_stop(removed: Vec<PlaybackSession>) -> usize {
        let count = removed.len();
        for s in removed {
            let _ = s.cmd_tx.send(SessionCmd::Stop).await;
            if let Some(media) = s.media {
                for sid in s.sessions {
                    let _ = media.kick(&sid).await;
                }
            }
        }
        count
    }

    pub async fn logout(&self, owner: &str) -> usize {
        let removed: Vec<PlaybackSession> = {
            let mut inner = self.0.lock().await;
            let keys: Vec<String> = inner
                .playbacks
                .iter()
                .filter(|(_, s)| s.owner == owner)
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter()
                .filter_map(|k| inner.playbacks.remove(&k))
                .collect()
        };
        Self::kick_and_stop(removed).await
    }

    pub async fn revoke_account(&self, account: &str) -> usize {
        let removed: Vec<PlaybackSession> = {
            let mut inner = self.0.lock().await;
            let keys: Vec<String> = inner
                .playbacks
                .iter()
                .filter(|(_, s)| s.account == account)
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter()
                .filter_map(|k| inner.playbacks.remove(&k))
                .collect()
        };
        Self::kick_and_stop(removed).await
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
        let removed: Vec<PlaybackSession> = {
            let mut inner = self.0.lock().await;
            let keys: Vec<String> = inner
                .playbacks
                .iter()
                .filter(|(_, s)| s.account == account && !allowed_channels.contains(&s.channel_id))
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter()
                .filter_map(|k| inner.playbacks.remove(&k))
                .collect()
        };
        Self::kick_and_stop(removed).await
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub async fn insert_ready_playback_for_test(
        &self,
        lease: &str,
        channel_id: &str,
        owner: &str,
        account: &str,
        stream: &str,
        session_id: &str,
        media: Media,
    ) {
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<SessionCmd>(4);
        tokio::spawn(async move {
            let _ = cmd_rx.recv().await;
        });
        let mut sessions = HashSet::new();
        if !session_id.is_empty() {
            sessions.insert(session_id.to_owned());
        }
        self.0.lock().await.playbacks.insert(
            lease.to_owned(),
            PlaybackSession {
                channel_id: channel_id.to_owned(),
                owner: owner.to_owned(),
                account: account.to_owned(),
                stream: stream.to_owned(),
                ssrc: "1200000001".into(),
                phase: "ready",
                paused: false,
                scale: 1.0,
                keyframe_only: false,
                media: Some(media),
                expires: Instant::now() + PB_TTL,
                tokens: Vec::new(),
                sessions,
                cmd_tx,
            },
        );
    }

    #[cfg(test)]
    pub async fn has_playback_for_test(&self, lease: &str) -> bool {
        self.0.lock().await.playbacks.contains_key(lease)
    }
}

#[derive(Deserialize)]
pub struct QueryInput {
    start_time: String,
    end_time: String,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

pub(crate) async fn query_records_internal(
    a: &App,
    channel_id: &str,
    start_time: &str,
    end_time: &str,
    timeout_ms: Option<u64>,
) -> Result<Value, Code> {
    let (device_id, code): (String, String) =
        wvp_storage::db::query_as("SELECT device_id,code FROM channels WHERE channel_id=?")
            .bind(channel_id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?
            .ok_or(Code::NOT_FOUND)?;
    let (sn, rx) =
        sip::record::begin_query(&a.presence, &device_id, &code, start_time, end_time).await?;
    let wait = Duration::from_millis(timeout_ms.unwrap_or(10_000).clamp(500, 30_000));
    match tokio::time::timeout(wait, rx).await {
        Ok(Ok(res)) => Ok(json!({
            "sn": sn,
            "items": res.items,
            "complete": res.complete,
            "partial": res.partial,
            "total": res.total,
        })),
        _ => {
            a.presence
                .write()
                .await
                .record_queries_cleanup(&device_id, sn);
            Ok(json!({
                "sn": sn,
                "items": [],
                "complete": false,
                "partial": false,
                "total": 0,
            }))
        }
    }
}

pub async fn query_records(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<QueryInput>,
) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "live:play", &channel_id).await?;
    query_records_internal(&a, &channel_id, &p.start_time, &p.end_time, p.timeout_ms)
        .await
        .map(Json)
}

#[derive(Deserialize)]
pub struct PlaybackStart {
    start_time: String,
    end_time: String,
}

pub(crate) async fn playback_start_internal(
    a: &App,
    actor: &str,
    owner: &str,
    channel_id: &str,
    start_time: &str,
    end_time: &str,
) -> Result<Value, Code> {
    let start_epoch = sip::record::iso_to_epoch(start_time).ok_or(Code::BAD_REQUEST)?;
    let end_epoch = sip::record::iso_to_epoch(end_time).ok_or(Code::BAD_REQUEST)?;
    if end_epoch <= start_epoch {
        return Err(Code::BAD_REQUEST);
    }
    let (device_id, code): (String, String) =
        wvp_storage::db::query_as("SELECT device_id,code FROM channels WHERE channel_id=?")
            .bind(channel_id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?
            .ok_or(Code::NOT_FOUND)?;
    let domain = a
        .presence
        .read()
        .await
        .ssrc_domain(&device_id)
        .ok_or(Code::CONFLICT)?;
    let (dev_rtp_mode, dev_strict_ssrc, dev_zone): (String, Option<i64>, String) =
        wvp_storage::db::query_as(
            "SELECT rtp_mode,strict_ssrc,network_zone FROM devices WHERE id=?",
        )
        .bind(&device_id)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?
        .unwrap_or_else(|| (String::new(), None, "lan".into()));
    let _admission = a.media.admission.lock().await;
    let candidates = a
        .record
        .resolve_candidates(
            a,
            &dev_zone,
            RtpMode::parse(&dev_rtp_mode),
            dev_strict_ssrc.map(|v| v != 0),
        )
        .await;
    let Some(first_media) = candidates.first().cloned() else {
        return Err(Code::SERVICE_UNAVAILABLE);
    };
    let _slot = a.media.reserve(first_media.node_id());

    let stream = format!("wvp_pb_{}", rand_hex());
    let ssrc = format!("1{domain}{:04}", rand::random::<u32>() % 10000);
    let lease = rand_hex();
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<SessionCmd>(16);

    a.record.0.lock().await.playbacks.insert(
        lease.clone(),
        PlaybackSession {
            channel_id: channel_id.to_owned(),
            owner: owner.to_owned(),
            account: actor.to_owned(),
            stream: stream.clone(),
            ssrc: ssrc.clone(),
            phase: "starting",
            paused: false,
            scale: 1.0,
            keyframe_only: false,
            media: Some(first_media.clone()),
            expires: Instant::now() + PB_TTL,
            tokens: Vec::new(),
            sessions: HashSet::new(),
            cmd_tx,
        },
    );
    drop(_slot);
    drop(_admission);

    let pool = a.record.clone();
    let media_pool = a.media.clone();
    let db = a.db.clone();
    let presence = a.presence.clone();
    let lease_c = lease.clone();
    let stream_c = stream.clone();
    let ssrc_c = ssrc.clone();
    let ch_c = channel_id.to_owned();

    tokio::spawn(async move {
        let Some(mut dialog) = sip::Dialog::create(&presence, &device_id, &code, &stream_c).await
        else {
            if let Some(s) = pool.0.lock().await.playbacks.get_mut(&lease_c) {
                s.phase = "sip_error";
            }
            return;
        };
        let mut chosen_media = first_media;
        let mut port = None;
        for cand in candidates {
            let _resv = media_pool.reserve(cand.node_id());
            if let Some(p) = cand.open(&stream_c, &ssrc_c).await {
                chosen_media = cand;
                port = Some(p);
                if let Some(s) = pool.0.lock().await.playbacks.get_mut(&lease_c) {
                    s.media = Some(chosen_media.clone());
                }
                break;
            }
        }
        let media = chosen_media;
        let mut established = false;
        let mut failure = "rtp_error";
        if let Some(port) = port {
            save_record_dialog(
                &db,
                &ch_c,
                &stream_c,
                &ssrc_c,
                port,
                "playback",
                media.node_id(),
                &dialog.snapshot(false),
            )
            .await;
            let outcome = dialog
                .invite_record(
                    media.ip,
                    port,
                    &ssrc_c,
                    media.rtp_mode,
                    false,
                    start_epoch,
                    end_epoch,
                    1,
                )
                .await;
            established = outcome.established;
            if established {
                let snap = dialog.snapshot(true);
                let _ = wvp_storage::db::query(
                    "UPDATE active_dialogs SET to_header=?,remote_target=?,cseq=?,established=1,updated=CURRENT_TIMESTAMP WHERE call_id=?",
                )
                .bind(&snap.to_header)
                .bind(&snap.remote_target)
                .bind(i64::from(snap.cseq))
                .bind(&snap.call_id)
                .execute(&db)
                .await;
                if media.rtp_mode == RtpMode::TcpActive {
                    if let Some((dst_ip, dst_port)) = outcome.remote_rtp {
                        if !media.connect_rtp(&stream_c, &dst_ip, dst_port).await {
                            established = false;
                        }
                    } else {
                        established = false;
                    }
                }
            } else {
                failure = "sip_error";
            }
        }
        if established {
            let mut ready = false;
            let mut next = Instant::now();
            let start = Instant::now();
            loop {
                tokio::select! {
                    cmd = cmd_rx.recv() => {
                        match cmd {
                            Some(SessionCmd::Info(body)) => {
                                let _ = dialog.send_info(&body).await;
                            }
                            Some(SessionCmd::Stop) | None => {
                                failure = "closing";
                                break;
                            }
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_millis(120)) => {
                        let expired = pool.0.lock().await.playbacks.get(&lease_c).is_none_or(|s| s.expires <= Instant::now());
                        if expired {
                            failure = "closing";
                            break;
                        }
                        if !dialog.poll().await {
                            failure = "disconnected";
                            break;
                        }
                        if Instant::now() >= next {
                            if media.online(&stream_c).await == Some(true) {
                                if !ready {
                                    ready = true;
                                    if let Some(s) = pool.0.lock().await.playbacks.get_mut(&lease_c) {
                                        s.phase = "ready";
                                    }
                                }
                                next = Instant::now() + Duration::from_secs(5);
                            } else if !ready && start.elapsed() >= Duration::from_secs(15) {
                                failure = "media_timeout";
                                break;
                            } else {
                                next = Instant::now() + Duration::from_millis(400);
                            }
                        }
                    }
                }
            }
        }
        if let Some(s) = pool.0.lock().await.playbacks.get_mut(&lease_c) {
            s.phase = failure;
        }
        dialog.finish(established, port.is_some()).await;
        if port.is_some() {
            let _ = media.close(&stream_c).await;
            let _ = wvp_storage::db::query("DELETE FROM active_dialogs WHERE call_id=?")
                .bind(&stream_c)
                .execute(&db)
                .await;
        }
        pool.0.lock().await.playbacks.remove(&lease_c);
    });

    audit::record(
        &a.db,
        actor,
        "record.playback.start",
        channel_id,
        &format!("stream={stream} range={start_time}..{end_time}"),
    )
    .await;

    Ok(json!({
        "lease": lease,
        "stream": stream,
        "ssrc": ssrc,
        "start_epoch": start_epoch,
        "end_epoch": end_epoch,
    }))
}

pub async fn playback_start(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<PlaybackStart>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "live:play", &channel_id).await?;
    let owner = token(&h)?;
    playback_start_internal(
        &a,
        &actor,
        owner.as_str(),
        &channel_id,
        &p.start_time,
        &p.end_time,
    )
    .await
    .map(Json)
}

#[derive(Deserialize)]
pub struct LeaseOnly {
    lease: String,
}

pub async fn playback_renew(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<LeaseOnly>,
) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "live:play", &channel_id).await?;
    let owner = token(&h)?;
    let mut inner = a.record.0.lock().await;
    let now = Instant::now();
    let Some(s) = inner.playbacks.get_mut(&p.lease) else {
        return Err(Code::NOT_FOUND);
    };
    if s.channel_id != channel_id || s.owner != owner.as_str() {
        return Err(Code::FORBIDDEN);
    }
    s.expires = now + PB_TTL;
    let (url, hls_url) = if s.phase == "ready" {
        let tok = rand_hex();
        s.tokens.push((tok.clone(), now + Duration::from_secs(30)));
        let ws = s.media.as_ref().map(|m| m.playback(&s.stream, &tok));
        let hls = s.media.as_ref().map(|m| m.hls_playback(&s.stream, &tok));
        (ws, hls)
    } else {
        (None, None)
    };
    Ok(Json(json!({
        "state": s.phase,
        "url": url,
        "hls_url": hls_url,
        "paused": s.paused,
        "scale": s.scale,
        "keyframe_only": s.keyframe_only,
        "ssrc": s.ssrc,
    })))
}

#[derive(Deserialize)]
pub struct PlaybackControlInput {
    lease: String,
    action: String,
    #[serde(default)]
    scale: Option<f64>,
    #[serde(default)]
    offset_secs: Option<u64>,
}

pub async fn playback_control(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<PlaybackControlInput>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "live:play", &channel_id).await?;
    let owner = token(&h)?;
    let cmd_tx = {
        let mut inner = a.record.0.lock().await;
        let Some(s) = inner.playbacks.get_mut(&p.lease) else {
            return Err(Code::NOT_FOUND);
        };
        if s.channel_id != channel_id || s.owner != owner.as_str() {
            return Err(Code::FORBIDDEN);
        }
        let body = sip::record::format_mansrtsp(&p.action, p.scale, p.offset_secs, 1)?;
        match p.action.as_str() {
            "pause" => s.paused = true,
            "play" => {
                s.paused = false;
                s.keyframe_only = false;
            }
            "scale" => {
                s.paused = false;
                s.scale = p.scale.unwrap_or(1.0);
                s.keyframe_only = false;
            }
            "reverse" => {
                s.paused = false;
                s.scale = p.scale.unwrap_or(-1.0);
                s.keyframe_only = false;
            }
            "keyframe" => {
                s.paused = false;
                s.scale = p.scale.unwrap_or(4.0);
                s.keyframe_only = true;
            }
            "seek" => s.paused = false,
            _ => {}
        }
        s.expires = Instant::now() + PB_TTL;
        let _ = body;
        s.cmd_tx.clone()
    };
    let body = sip::record::format_mansrtsp(&p.action, p.scale, p.offset_secs, 2)?;
    cmd_tx
        .send(SessionCmd::Info(body))
        .await
        .map_err(|_| Code::CONFLICT)?;
    audit::record(
        &a.db,
        &actor,
        "record.playback.control",
        &channel_id,
        &format!("action={}", p.action),
    )
    .await;
    Ok(Code::ACCEPTED)
}

pub(crate) async fn playback_stop_internal(
    a: &App,
    caller: &str,
    owner: &str,
    channel_id: &str,
    lease: &str,
) {
    let target = {
        let inner = a.record.0.lock().await;
        inner
            .playbacks
            .get(lease)
            .filter(|s| s.channel_id == channel_id && s.owner == owner)
            .map(|s| s.cmd_tx.clone())
    };
    if let Some(tx) = target {
        let _ = tx.send(SessionCmd::Stop).await;
        audit::record(&a.db, caller, "record.playback.stop", channel_id, "").await;
    }
}

pub async fn playback_stop(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<LeaseOnly>,
) -> Result<Code, Code> {
    let caller = auth::account(&a, &h).await?;
    let owner = token(&h)?;
    playback_stop_internal(&a, &caller, owner.as_str(), &channel_id, &p.lease).await;
    Ok(Code::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct DownloadStartInput {
    start_time: String,
    end_time: String,
    #[serde(default = "default_dl_speed")]
    speed: u8,
    #[serde(default)]
    file_size: i64,
}
fn default_dl_speed() -> u8 {
    4
}

pub(crate) async fn download_start_internal(
    a: &App,
    actor: &str,
    channel_id: &str,
    start_time: &str,
    end_time: &str,
    speed: u8,
    file_size: i64,
) -> Result<Value, Code> {
    let start_epoch = sip::record::iso_to_epoch(start_time).ok_or(Code::BAD_REQUEST)?;
    let end_epoch = sip::record::iso_to_epoch(end_time).ok_or(Code::BAD_REQUEST)?;
    if end_epoch <= start_epoch || !(1..=8).contains(&speed) {
        return Err(Code::BAD_REQUEST);
    }
    let (device_id, code): (String, String) =
        wvp_storage::db::query_as("SELECT device_id,code FROM channels WHERE channel_id=?")
            .bind(channel_id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?
            .ok_or(Code::NOT_FOUND)?;
    let domain = a
        .presence
        .read()
        .await
        .ssrc_domain(&device_id)
        .ok_or(Code::CONFLICT)?;
    let (dev_rtp_mode, dev_strict_ssrc, dev_zone): (String, Option<i64>, String) =
        wvp_storage::db::query_as(
            "SELECT rtp_mode,strict_ssrc,network_zone FROM devices WHERE id=?",
        )
        .bind(&device_id)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?
        .unwrap_or_else(|| (String::new(), None, "lan".into()));
    let _admission = a.media.admission.lock().await;
    let candidates = a
        .record
        .resolve_candidates(
            a,
            &dev_zone,
            RtpMode::parse(&dev_rtp_mode),
            dev_strict_ssrc.map(|v| v != 0),
        )
        .await;
    let Some(first_media) = candidates.first().cloned() else {
        return Err(Code::SERVICE_UNAVAILABLE);
    };
    let _slot = a.media.reserve(first_media.node_id());

    let task_id = format!("{:016x}", rand::random::<u64>());
    let stream = format!("wvp_dl_{}", rand_hex());
    let ssrc = format!("1{domain}{:04}", rand::random::<u32>() % 10000);
    wvp_storage::db::query(
        "INSERT INTO download_tasks(id,channel_id,device_id,stream_id,ssrc,start_time,end_time,speed,status,progress,file_size,created_by) VALUES(?,?,?,?,?,?,?,?,'downloading',0,?,?)",
    )
    .bind(&task_id)
    .bind(channel_id)
    .bind(&device_id)
    .bind(&stream)
    .bind(&ssrc)
    .bind(start_time)
    .bind(end_time)
    .bind(i64::from(speed))
    .bind(file_size.max(0))
    .bind(actor)
    .execute(&a.db)
    .await
    .map_err(internal)?;

    let (cmd_tx, mut cmd_rx) = mpsc::channel::<SessionCmd>(8);
    a.record.0.lock().await.downloads.insert(
        task_id.clone(),
        DownloadSession {
            channel_id: channel_id.to_owned(),
            stream: stream.clone(),
            account: actor.to_owned(),
            media: Some(first_media.clone()),
            cmd_tx,
        },
    );
    drop(_slot);
    drop(_admission);

    let pool = a.record.clone();
    let media_pool = a.media.clone();
    let db = a.db.clone();
    let presence = a.presence.clone();
    let tid = task_id.clone();
    let st = stream.clone();
    let ssrc_c = ssrc.clone();
    let ch_c = channel_id.to_owned();
    tokio::spawn(async move {
        let Some(mut dialog) = sip::Dialog::create(&presence, &device_id, &code, &st).await else {
            let _ = wvp_storage::db::query(
                "UPDATE download_tasks SET status='failed',error='device_offline',updated=CURRENT_TIMESTAMP WHERE id=?",
            )
            .bind(&tid)
            .execute(&db)
            .await;
            pool.0.lock().await.downloads.remove(&tid);
            return;
        };
        let mut chosen_media = first_media;
        let mut port = None;
        for cand in candidates {
            let _resv = media_pool.reserve(cand.node_id());
            if let Some(p) = cand.open(&st, &ssrc_c).await {
                chosen_media = cand;
                port = Some(p);
                if let Some(d) = pool.0.lock().await.downloads.get_mut(&tid) {
                    d.media = Some(chosen_media.clone());
                }
                break;
            }
        }
        let media = chosen_media;
        let mut established = false;
        if let Some(port) = port {
            save_record_dialog(
                &db,
                &ch_c,
                &st,
                &ssrc_c,
                port,
                "download",
                media.node_id(),
                &dialog.snapshot(false),
            )
            .await;
            let outcome = dialog
                .invite_record(
                    media.ip,
                    port,
                    &ssrc_c,
                    media.rtp_mode,
                    true,
                    start_epoch,
                    end_epoch,
                    speed,
                )
                .await;
            established = outcome.established;
            if established {
                let snap = dialog.snapshot(true);
                let _ = wvp_storage::db::query(
                    "UPDATE active_dialogs SET to_header=?,remote_target=?,cseq=?,established=1,updated=CURRENT_TIMESTAMP WHERE call_id=?",
                )
                .bind(&snap.to_header)
                .bind(&snap.remote_target)
                .bind(i64::from(snap.cseq))
                .bind(&snap.call_id)
                .execute(&db)
                .await;
            }
        }
        let mut final_status = if established { "completed" } else { "failed" };
        if established {
            loop {
                tokio::select! {
                    cmd = cmd_rx.recv() => {
                        if matches!(cmd, Some(SessionCmd::Stop) | None) {
                            final_status = "cancelled";
                            break;
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_millis(500)) => {
                        if !dialog.poll().await {
                            break;
                        }
                    }
                }
            }
        }
        dialog.finish(established, port.is_some()).await;
        if port.is_some() {
            let _ = media.close(&st).await;
            let _ = wvp_storage::db::query("DELETE FROM active_dialogs WHERE call_id=?")
                .bind(&st)
                .execute(&db)
                .await;
        }
        let _ = wvp_storage::db::query(
            "UPDATE download_tasks SET status=?,progress=CASE WHEN ?='completed' THEN 100 ELSE progress END,updated=CURRENT_TIMESTAMP WHERE id=? AND status<>'cancelled'",
        )
        .bind(final_status)
        .bind(final_status)
        .bind(&tid)
        .execute(&db)
        .await;
        pool.0.lock().await.downloads.remove(&tid);
    });

    audit::record(
        &a.db,
        actor,
        "record.download.start",
        channel_id,
        &format!("task={task_id} speed={speed}x"),
    )
    .await;

    Ok(json!({
        "id": task_id,
        "channel_id": channel_id,
        "stream": stream,
        "ssrc": ssrc,
        "speed": speed,
        "status": "downloading",
    }))
}

pub async fn download_start(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<DownloadStartInput>,
) -> Result<(Code, Json<Value>), Code> {
    let actor = auth::authorize(&a, &h, "live:play", &channel_id).await?;
    let res = download_start_internal(
        &a,
        &actor,
        &channel_id,
        &p.start_time,
        &p.end_time,
        p.speed,
        p.file_size,
    )
    .await?;
    Ok((Code::CREATED, Json(res)))
}

#[derive(Deserialize, Default)]
pub struct DownloadListQuery {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    page: Option<usize>,
    #[serde(default)]
    page_size: Option<usize>,
}

pub async fn download_list(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<DownloadListQuery>,
) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "live:play").await?;
    let is_mgr = auth::authorize(&a, &h, "user:manage", "*").await.is_ok();
    let (all_ch, allowed_ch) = auth::allowed_channels_for_action(&a.db, &user, "live:play").await?;
    let paginated = q.page.is_some() || q.page_size.is_some();
    let kw =
        q.q.as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
    let status_f = q
        .status
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s != "all");
    let sql = if paginated {
        "SELECT d.id,d.channel_id,c.name AS channel_name,d.start_time,d.end_time,d.speed,d.status,d.progress,d.file_size,d.created_by,d.error,d.created FROM download_tasks d LEFT JOIN channels c ON c.channel_id=d.channel_id ORDER BY d.created DESC, d.id DESC"
    } else {
        "SELECT d.id,d.channel_id,c.name AS channel_name,d.start_time,d.end_time,d.speed,d.status,d.progress,d.file_size,d.created_by,d.error,d.created FROM download_tasks d LEFT JOIN channels c ON c.channel_id=d.channel_id ORDER BY d.created DESC, d.id DESC LIMIT 100"
    };
    let rows = wvp_storage::db::query(sql)
        .fetch_all(&a.db)
        .await
        .map_err(internal)?;
    let mut out = Vec::new();
    for r in rows {
        let ch: String = r.get("channel_id");
        let creator: String = r.get("created_by");
        if !is_mgr && creator != user && !(all_ch || allowed_ch.contains(&ch)) {
            continue;
        }
        let ch_name = r
            .get::<Option<String>, _>("channel_name")
            .unwrap_or_default();
        let st: String = r.get("status");
        let err: String = r.get("error");
        if let Some(ref sf) = status_f
            && st.to_ascii_lowercase() != *sf
        {
            continue;
        }
        if !kw.is_empty()
            && !ch_name.to_ascii_lowercase().contains(&kw)
            && !ch.to_ascii_lowercase().contains(&kw)
            && !creator.to_ascii_lowercase().contains(&kw)
            && !err.to_ascii_lowercase().contains(&kw)
        {
            continue;
        }
        out.push(json!({
            "id": r.get::<String, _>("id"),
            "channel_id": ch,
            "channel_name": ch_name,
            "start_time": r.get::<String, _>("start_time"),
            "end_time": r.get::<String, _>("end_time"),
            "speed": r.get::<i64, _>("speed"),
            "status": st,
            "progress": r.get::<f64, _>("progress"),
            "file_size": r.get::<i64, _>("file_size"),
            "created_by": creator,
            "error": err,
            "created": r.get::<String, _>("created"),
        }));
    }
    if paginated {
        let total = out.len();
        let page_size = q.page_size.unwrap_or(25).clamp(1, 200);
        let page = q.page.unwrap_or(1).max(1);
        let start = (page - 1).saturating_mul(page_size).min(total);
        let end = (start + page_size).min(total);
        let slice = out.drain(start..end).collect::<Vec<_>>();
        return Ok(Json(json!({
            "items": slice,
            "total": total,
            "page": page,
            "page_size": page_size,
        })));
    }
    Ok(Json(Value::Array(out)))
}

pub async fn download_cancel(
    State(a): State<App>,
    h: HeaderMap,
    Path(task_id): Path<String>,
) -> Result<Code, Code> {
    let caller = auth::account(&a, &h).await?;
    let row: Option<(String, String)> =
        wvp_storage::db::query_as("SELECT channel_id,created_by FROM download_tasks WHERE id=?")
            .bind(&task_id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?;
    let Some((ch, creator)) = row else {
        return Err(Code::NOT_FOUND);
    };
    let ok = (creator == caller && auth::authorize(&a, &h, "live:play", &ch).await.is_ok())
        || auth::authorize(&a, &h, "user:manage", "*").await.is_ok()
        || auth::authorize(&a, &h, "device:add", &ch).await.is_ok();
    if !ok {
        return Err(Code::FORBIDDEN);
    }
    wvp_storage::db::query(
        "UPDATE download_tasks SET status='cancelled',updated=CURRENT_TIMESTAMP WHERE id=?",
    )
    .bind(&task_id)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    let tx = a
        .record
        .0
        .lock()
        .await
        .downloads
        .get(&task_id)
        .map(|d| d.cmd_tx.clone());
    if let Some(tx) = tx {
        let _ = tx.send(SessionCmd::Stop).await;
    }
    audit::record(&a.db, &caller, "record.download.cancel", &task_id, &ch).await;
    Ok(Code::NO_CONTENT)
}
