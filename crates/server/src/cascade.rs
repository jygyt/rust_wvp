//! Multi-parent GB/T 28181 cascade (UDP/TCP REGISTER/Digest/Keepalive, virtual catalog &
//! (platform_id, mapped_code) mapping, live INVITE reusing local source via ZLM startSendRtp,
//! independent playback INVITE + MANSRTSP SIP INFO forwarding, PTZ/Broadcast forwarding,
//! SUBSCRIBE/NOTIFY pushes, and gatekeeper fixed port / IP rewrite).
use crate::{
    App, Code, audit, auth, internal,
    live::{Pool as LivePool, Profile},
    media_pool::MediaPool,
    sip,
    stream::StreamPool,
    zlm::Media,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::HeaderMap,
};
use digest_auth::{AuthContext, HttpMethod, WwwAuthenticateHeader};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, UdpSocket},
    sync::{Mutex, mpsc},
};
use wvp_cascade::{
    ParsedSip, RegisterEndpoint, build_message as build_cascade_message,
    build_register as build_cascade_register, decode_sip_bytes, detect_mapped_code_conflicts,
    extract_sip_frame, parse_parent_sdp, rand_hex16, sip_user_from,
};
use wvp_sip::{time::epoch_to_iso, xml_escape};
use wvp_storage::DbPool;

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn digits(s: &str, n: usize) -> bool {
    wvp_core::digits(s, n)
}

fn valid_id(s: &str) -> bool {
    (2..=48).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[derive(Clone)]
struct PlatformCfg {
    id: String,
    name: String,
    server_id: String,
    server_domain: String,
    server_ip: String,
    server_port: u16,
    local_id: String,
    local_domain: String,
    username: String,
    password: String,
    transport: String,
    expires: u32,
    keepalive_interval: u32,
    charset: String,
    enabled: bool,
    gatekeeper_mode: bool,
    gatekeeper_ip: String,
    gatekeeper_port_min: u16,
    gatekeeper_port_max: u16,
}

impl PlatformCfg {
    fn from_row(r: &wvp_storage::DbRow) -> Self {
        Self {
            id: r.get("id"),
            name: r.get("name"),
            server_id: r.get("server_id"),
            server_domain: r.get("server_domain"),
            server_ip: r.get("server_ip"),
            server_port: r.get::<i64, _>("server_port").clamp(1, 65535) as u16,
            local_id: r.get("local_id"),
            local_domain: r.get("local_domain"),
            username: r.get("username"),
            password: r.get("password"),
            transport: r.get("transport"),
            expires: r.get::<i64, _>("expires").clamp(60, 86400) as u32,
            keepalive_interval: r.get::<i64, _>("keepalive_interval").clamp(5, 600) as u32,
            charset: r.get("charset"),
            enabled: r.get::<i64, _>("enabled") != 0,
            gatekeeper_mode: r.get::<i64, _>("gatekeeper_mode") != 0,
            gatekeeper_ip: r.get("gatekeeper_ip"),
            gatekeeper_port_min: r.get::<i64, _>("gatekeeper_port_min").clamp(1024, 65535) as u16,
            gatekeeper_port_max: r.get::<i64, _>("gatekeeper_port_max").clamp(1024, 65535) as u16,
        }
    }

    fn auth_user(&self) -> &str {
        if self.username.trim().is_empty() {
            &self.local_id
        } else {
            self.username.trim()
        }
    }

    fn advertise_ip(&self, local_addr: SocketAddr) -> String {
        if self.gatekeeper_mode && !self.gatekeeper_ip.trim().is_empty() {
            self.gatekeeper_ip.trim().to_owned()
        } else {
            local_addr.ip().to_string()
        }
    }
}

enum WorkerCmd {
    Reconnect,
    PushCatalog,
    StopSession(String),
    Shutdown,
}

enum PbCtrl {
    Info(String),
    Stop,
}

#[derive(Clone)]
struct ActivePush {
    id: String,
    platform_id: String,
    platform_name: String,
    channel_id: String,
    mapped_code: String,
    call_id: String,
    kind: &'static str, // "play" | "playback"
    stream_id: String,
    ssrc: String,
    dst_ip: String,
    dst_port: u16,
    src_port: Option<u16>,
    media: Media,
    pin_reason: Option<String>,
    cold_source_kind: Option<&'static str>,
    pb_tx: Option<mpsc::Sender<PbCtrl>>,
    last_info: String,
    started_at: i64,
}

#[derive(Default)]
struct Inner {
    workers: HashMap<String, mpsc::Sender<WorkerCmd>>,
    sessions: HashMap<String, ActivePush>,
    used_gk_ports: HashSet<(String, u16)>,
    #[cfg(test)]
    media_override: Option<Media>,
}

#[derive(Default, Clone)]
pub struct CascadePool(Arc<Mutex<Inner>>);

#[derive(Clone)]
struct WorkerCtx {
    app: App,
    db: DbPool,
    presence: sip::Shared,
    live: LivePool,
    media_pool: MediaPool,
    streams: StreamPool,
    cascade: CascadePool,
}

impl CascadePool {
    pub async fn active_session_count(&self) -> u64 {
        self.0.lock().await.sessions.len() as u64
    }
    #[cfg(test)]
    pub async fn configure_for_test(&self, media: Media) {
        self.0.lock().await.media_override = Some(media);
    }

    async fn resolve_media(&self, ctx: &WorkerCtx, zone: &str) -> Option<Media> {
        #[cfg(test)]
        {
            if let Some(m) = self.0.lock().await.media_override.clone() {
                return Some(m);
            }
        }
        ctx.media_pool
            .select_media(&ctx.db, &ctx.live, zone, None, None)
            .await
    }

    pub async fn start_all(&self, a: &App) {
        let Ok(rows) = wvp_storage::db::query("SELECT * FROM cascade_platforms WHERE enabled=1")
            .fetch_all(&a.db)
            .await
        else {
            return;
        };
        for r in rows {
            let cfg = PlatformCfg::from_row(&r);
            self.spawn_worker(a, cfg).await;
        }
    }

    async fn spawn_worker(&self, a: &App, cfg: PlatformCfg) {
        self.stop_worker(&cfg.id).await;
        if !cfg.enabled {
            return;
        }
        let (tx, rx) = mpsc::channel(32);
        self.0.lock().await.workers.insert(cfg.id.clone(), tx);
        let ctx = WorkerCtx {
            app: a.clone(),
            db: a.db.clone(),
            presence: a.presence.clone(),
            live: a.live.clone(),
            media_pool: a.media.clone(),
            streams: a.streams.clone(),
            cascade: self.clone(),
        };
        tokio::spawn(run_platform_worker(cfg, ctx, rx));
    }

    pub async fn push_catalog_for_platforms(&self, platform_ids: &[String]) {
        let txs: Vec<mpsc::Sender<WorkerCmd>> = {
            let inner = self.0.lock().await;
            platform_ids
                .iter()
                .filter_map(|pid| inner.workers.get(pid).cloned())
                .collect()
        };
        for tx in txs {
            let _ = tx.send(WorkerCmd::PushCatalog).await;
        }
    }

    async fn stop_worker(&self, platform_id: &str) {
        if let Some(tx) = self.0.lock().await.workers.remove(platform_id) {
            let _ = tx.send(WorkerCmd::Shutdown).await;
        }
    }

    #[cfg(test)]
    pub async fn shutdown_all(&self) {
        let txs: Vec<_> = {
            let mut inner = self.0.lock().await;
            inner.workers.drain().map(|(_, tx)| tx).collect()
        };
        for tx in txs {
            let _ = tx.send(WorkerCmd::Shutdown).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    async fn alloc_gatekeeper_port(&self, cfg: &PlatformCfg) -> Option<u16> {
        if !cfg.gatekeeper_mode {
            return None;
        }
        let mut inner = self.0.lock().await;
        for port in (cfg.gatekeeper_port_min..=cfg.gatekeeper_port_max).step_by(2) {
            if !inner.used_gk_ports.contains(&(cfg.id.clone(), port)) {
                inner.used_gk_ports.insert((cfg.id.clone(), port));
                return Some(port);
            }
        }
        for port in cfg.gatekeeper_port_min..=cfg.gatekeeper_port_max {
            if !inner.used_gk_ports.contains(&(cfg.id.clone(), port)) {
                inner.used_gk_ports.insert((cfg.id.clone(), port));
                return Some(port);
            }
        }
        None
    }

    async fn cleanup_session(&self, live: &LivePool, session: ActivePush) {
        let _ = session
            .media
            .stop_send_rtp(&session.stream_id, &session.ssrc)
            .await;
        if let Some(reason) = session.pin_reason {
            live.unpin_source(&session.channel_id, Profile::Main, &reason)
                .await;
        }
        if let Some(tx) = session.pb_tx {
            let _ = tx.send(PbCtrl::Stop).await;
        }
        if let Some(kind) = session.cold_source_kind {
            let still_used = {
                let inner = self.0.lock().await;
                inner
                    .sessions
                    .values()
                    .any(|s| s.stream_id == session.stream_id)
            };
            if !still_used && live.channel_for_stream(&session.stream_id).await.is_none() {
                match kind {
                    "onvif" | "vendor" => {
                        let proxy = format!("__defaultVhost__/rtp/{}", session.stream_id);
                        let _ = session.media.del_stream_proxy(&proxy).await;
                    }
                    "jt808" => {
                        let _ = session.media.close(&session.stream_id).await;
                    }
                    _ => {}
                }
            }
        }
        if let Some(port) = session.src_port {
            self.0
                .lock()
                .await
                .used_gk_ports
                .remove(&(session.platform_id, port));
        }
    }

    async fn cleanup_platform_sessions(&self, live: &LivePool, platform_id: &str) {
        let list: Vec<ActivePush> = {
            let mut inner = self.0.lock().await;
            let keys: Vec<String> = inner
                .sessions
                .iter()
                .filter(|(_, s)| s.platform_id == platform_id)
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter()
                .filter_map(|k| inner.sessions.remove(&k))
                .collect()
        };
        for s in list {
            self.cleanup_session(live, s).await;
        }
    }

    async fn cleanup_by_call_id(&self, live: &LivePool, platform_id: &str, call_id: &str) -> bool {
        let removed = {
            let mut inner = self.0.lock().await;
            let key = inner
                .sessions
                .iter()
                .find(|(_, s)| s.platform_id == platform_id && s.call_id == call_id)
                .map(|(k, _)| k.clone());
            key.and_then(|k| inner.sessions.remove(&k))
        };
        if let Some(s) = removed {
            self.cleanup_session(live, s).await;
            true
        } else {
            false
        }
    }

    async fn cleanup_by_id(&self, live: &LivePool, session_id: &str) -> bool {
        let removed = self.0.lock().await.sessions.remove(session_id);
        if let Some(s) = removed {
            self.cleanup_session(live, s).await;
            true
        } else {
            false
        }
    }

    async fn cleanup_channel_on_platform(
        &self,
        live: &LivePool,
        platform_id: &str,
        channel_id: &str,
    ) {
        let list: Vec<ActivePush> = {
            let mut inner = self.0.lock().await;
            let keys: Vec<String> = inner
                .sessions
                .iter()
                .filter(|(_, s)| s.platform_id == platform_id && s.channel_id == channel_id)
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter()
                .filter_map(|k| inner.sessions.remove(&k))
                .collect()
        };
        for s in list {
            self.cleanup_session(live, s).await;
        }
    }

    async fn forward_playback_info(&self, platform_id: &str, call_id: &str, body: &str) -> bool {
        let tx = {
            let mut inner = self.0.lock().await;
            let Some(sess) = inner.sessions.values_mut().find(|s| {
                s.platform_id == platform_id && s.call_id == call_id && s.kind == "playback"
            }) else {
                return false;
            };
            sess.last_info = body.lines().next().unwrap_or("").chars().take(80).collect();
            sess.pb_tx.clone()
        };
        if let Some(tx) = tx {
            tx.send(PbCtrl::Info(body.to_owned())).await.is_ok()
        } else {
            false
        }
    }
}

enum Transport {
    Udp(UdpSocket, SocketAddr),
    Tcp(TcpStream, Vec<u8>),
}

impl Transport {
    async fn connect(cfg: &PlatformCfg) -> Option<(Self, SocketAddr)> {
        let remote: SocketAddr = format!("{}:{}", cfg.server_ip, cfg.server_port)
            .parse()
            .ok()?;
        if cfg.transport.eq_ignore_ascii_case("TCP") {
            let stream = tokio::time::timeout(Duration::from_secs(4), TcpStream::connect(remote))
                .await
                .ok()?
                .ok()?;
            let local = stream.local_addr().ok()?;
            Some((Self::Tcp(stream, Vec::new()), local))
        } else {
            let bind_addr = if remote.ip().is_loopback() {
                "127.0.0.1:0"
            } else {
                "0.0.0.0:0"
            };
            let sock = UdpSocket::bind(bind_addr).await.ok()?;
            let local = sock.local_addr().ok()?;
            Some((Self::Udp(sock, remote), local))
        }
    }

    async fn send(&mut self, data: &str) -> bool {
        match self {
            Self::Udp(sock, remote) => sock.send_to(data.as_bytes(), *remote).await.is_ok(),
            Self::Tcp(stream, _) => stream.write_all(data.as_bytes()).await.is_ok(),
        }
    }

    async fn recv(&mut self) -> Option<String> {
        match self {
            Self::Udp(sock, _) => {
                let mut buf = [0u8; 16384];
                let (n, _) = sock.recv_from(&mut buf).await.ok()?;
                Some(decode_sip_bytes(&buf[..n]))
            }
            Self::Tcp(stream, pending) => loop {
                if let Some(msg) = extract_sip_frame(pending) {
                    return Some(msg);
                }
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.ok()?;
                if n == 0 {
                    return None;
                }
                pending.extend_from_slice(&buf[..n]);
                if pending.len() > 262_144 {
                    pending.clear();
                    return None;
                }
            },
        }
    }
}

fn build_register(
    cfg: &PlatformCfg,
    local_addr: SocketAddr,
    call_id: &str,
    from_tag: &str,
    cseq: u32,
    expires: u32,
    auth_header: Option<&str>,
) -> String {
    let adv = cfg.advertise_ip(local_addr);
    let ep = RegisterEndpoint {
        server_id: &cfg.server_id,
        server_domain: &cfg.server_domain,
        server_ip: &cfg.server_ip,
        server_port: cfg.server_port,
        local_id: &cfg.local_id,
        local_domain: &cfg.local_domain,
        transport: &cfg.transport,
        advertise_ip: &adv,
    };
    build_cascade_register(
        &ep,
        local_addr,
        call_id,
        from_tag,
        cseq,
        expires,
        auth_header,
    )
}

fn build_message(cfg: &PlatformCfg, local_addr: SocketAddr, cseq: u32, body: &str) -> String {
    let adv = cfg.advertise_ip(local_addr);
    let ep = RegisterEndpoint {
        server_id: &cfg.server_id,
        server_domain: &cfg.server_domain,
        server_ip: &cfg.server_ip,
        server_port: cfg.server_port,
        local_id: &cfg.local_id,
        local_domain: &cfg.local_domain,
        transport: &cfg.transport,
        advertise_ip: &adv,
    };
    build_cascade_message(&ep, local_addr, cseq, body)
}

fn xml_field<'a>(root: roxmltree::Node<'a, '_>, key: &str) -> Option<&'a str> {
    root.children()
        .find(|n| n.has_tag_name(key))?
        .text()
        .map(str::trim)
}

async fn update_platform_status(
    db: &DbPool,
    id: &str,
    status: &str,
    err: &str,
    reg_ts: Option<i64>,
    ka_ts: Option<i64>,
) {
    let _ = wvp_storage::db::query(
        "UPDATE cascade_platforms SET status=?,last_error=?,last_register=COALESCE(?,last_register),last_keepalive=COALESCE(?,last_keepalive),updated=CURRENT_TIMESTAMP WHERE id=?",
    )
    .bind(status)
    .bind(err)
    .bind(reg_ts)
    .bind(ka_ts)
    .bind(id)
    .execute(db)
    .await;
}

async fn build_catalog_xml(db: &DbPool, cfg: &PlatformCfg, sn: &str) -> String {
    let rows = wvp_storage::db::query(
        "SELECT cc.mapped_code,cc.mapped_name,cc.parent_group,cc.civil_code,c.name AS ch_name,c.status FROM cascade_channels cc JOIN channels c ON c.channel_id=cc.channel_id WHERE cc.platform_id=? ORDER BY cc.mapped_code",
    )
    .bind(&cfg.id)
    .fetch_all(db)
    .await
    .unwrap_or_default();
    let total = rows.len();
    let mut items = String::new();
    for r in rows {
        let code: String = r.get("mapped_code");
        let mapped_name: String = r.get("mapped_name");
        let ch_name: String = r.get("ch_name");
        let name = if mapped_name.trim().is_empty() {
            ch_name
        } else {
            mapped_name
        };
        let parent: String = r.get("parent_group");
        let parent_id = if parent.trim().is_empty() {
            cfg.local_id.as_str()
        } else {
            parent.trim()
        };
        let civil: String = r.get("civil_code");
        let status: String = r.get("status");
        let st = if status == "OFF" { "OFF" } else { "ON" };
        items.push_str(&format!(
            "<Item><DeviceID>{}</DeviceID><Name>{}</Name><Manufacturer>Rust-WVP</Manufacturer><Model>Cascade</Model><Owner>WVP</Owner><CivilCode>{}</CivilCode><Parental>0</Parental><ParentID>{}</ParentID><SafetyWay>0</SafetyWay><RegisterWay>1</RegisterWay><Secrecy>0</Secrecy><Status>{st}</Status></Item>",
            xml_escape(&code),
            xml_escape(&name),
            xml_escape(&civil),
            xml_escape(parent_id),
        ));
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"{}\"?>\r\n<Response><CmdType>Catalog</CmdType><SN>{sn}</SN><DeviceID>{}</DeviceID><SumNum>{total}</SumNum><DeviceList Num=\"{total}\">{items}</DeviceList></Response>\r\n",
        cfg.charset, cfg.local_id
    )
}

async fn run_platform_worker(
    cfg: PlatformCfg,
    ctx: WorkerCtx,
    mut cmd_rx: mpsc::Receiver<WorkerCmd>,
) {
    let mut cseq = 1u32;
    let reg_call_id = format!("reg-{}@wvp", rand_hex16());
    let reg_tag = rand_hex16();
    let mut ka_misses = 0u32;

    loop {
        update_platform_status(&ctx.db, &cfg.id, "registering", "", None, None).await;
        let Some((mut transport, local_addr)) = Transport::connect(&cfg).await else {
            update_platform_status(
                &ctx.db,
                &cfg.id,
                "error",
                "无法连接上级 SIP 地址",
                None,
                None,
            )
            .await;
            tokio::select! {
                cmd = cmd_rx.recv() => match cmd {
                    Some(WorkerCmd::Shutdown) | None => break,
                    _ => continue,
                },
                _ = tokio::time::sleep(Duration::from_secs(5)) => continue,
            }
        };

        let mut registered = false;
        let mut waiting_reg_cseq = cseq;
        let reg_pkt = build_register(
            &cfg,
            local_addr,
            &reg_call_id,
            &reg_tag,
            cseq,
            cfg.expires,
            None,
        );
        cseq += 1;
        let _ = transport.send(&reg_pkt).await;

        let ka_dur = Duration::from_secs(u64::from(cfg.keepalive_interval));
        let mut ka_tick = tokio::time::interval_at(tokio::time::Instant::now() + ka_dur, ka_dur);
        let mut reg_retry = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(5),
            Duration::from_secs(5),
        );
        let mut pending_ka_call: Option<String> = None;

        let reconnect_needed = loop {
            tokio::select! {
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(WorkerCmd::Shutdown) | None => {
                            if registered {
                                let dereg = build_register(&cfg, local_addr, &reg_call_id, &reg_tag, cseq, 0, None);
                                let _ = transport.send(&dereg).await;
                            }
                            ctx.cascade.cleanup_platform_sessions(&ctx.live, &cfg.id).await;
                            update_platform_status(&ctx.db, &cfg.id, "offline", "", None, None).await;
                            return;
                        }
                        Some(WorkerCmd::Reconnect) => {
                            registered = false;
                            waiting_reg_cseq = cseq;
                            let pkt = build_register(&cfg, local_addr, &reg_call_id, &reg_tag, cseq, cfg.expires, None);
                            cseq += 1;
                            let _ = transport.send(&pkt).await;
                        }
                        Some(WorkerCmd::PushCatalog) => {
                            let sn = (rand::random::<u32>() % 999_999 + 1).to_string();
                            let xml = build_catalog_xml(&ctx.db, &cfg, &sn).await;
                            let pkt = build_message(&cfg, local_addr, cseq, &xml);
                            cseq += 1;
                            let _ = transport.send(&pkt).await;
                        }
                        Some(WorkerCmd::StopSession(sid)) => {
                            let _ = ctx.cascade.cleanup_by_id(&ctx.live, &sid).await;
                        }
                    }
                }
                _ = reg_retry.tick(), if !registered => {
                    waiting_reg_cseq = cseq;
                    let pkt = build_register(&cfg, local_addr, &reg_call_id, &reg_tag, cseq, cfg.expires, None);
                    cseq += 1;
                    if !transport.send(&pkt).await {
                        break true;
                    }
                }
                _ = ka_tick.tick(), if registered => {
                    if pending_ka_call.is_some() {
                        ka_misses += 1;
                        if ka_misses >= 3 {
                            update_platform_status(&ctx.db, &cfg.id, "offline", "心跳超时，准备重连", None, None).await;
                            ctx.cascade.cleanup_platform_sessions(&ctx.live, &cfg.id).await;
                            break true;
                        }
                    }
                    let sn = rand::random::<u32>() % 999_999 + 1;
                    let body = format!(
                        "<?xml version=\"1.0\"?>\r\n<Notify><CmdType>Keepalive</CmdType><SN>{sn}</SN><DeviceID>{}</DeviceID><Status>OK</Status></Notify>\r\n",
                        cfg.local_id
                    );
                    let pkt = build_message(&cfg, local_addr, cseq, &body);
                    cseq += 1;
                    if let Some(p) = ParsedSip::parse(&pkt) {
                        pending_ka_call = Some(p.hdr("call-id").to_owned());
                    }
                    if !transport.send(&pkt).await {
                        break true;
                    }
                }
                incoming = transport.recv() => {
                    let Some(raw) = incoming else {
                        update_platform_status(&ctx.db, &cfg.id, "offline", "传输连接断开", None, None).await;
                        ctx.cascade.cleanup_platform_sessions(&ctx.live, &cfg.id).await;
                        break true;
                    };
                    let Some(msg) = ParsedSip::parse(&raw) else {
                        continue;
                    };
                    // Handle SIP responses from parent (REGISTER 401/200, Keepalive 200).
                    if msg.first.starts_with("SIP/2.0 ") {
                        let code: u16 = msg
                            .first
                            .split_whitespace()
                            .nth(1)
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(0);
                        let cseq_hdr = msg.hdr("cseq");
                        if cseq_hdr.ends_with(" REGISTER") {
                            if code == 401 {
                                let www = msg.hdr("www-authenticate");
                                let uri = format!(
                                    "sip:{}@{}:{}",
                                    cfg.server_id, cfg.server_ip, cfg.server_port
                                );
                                if let Ok(mut prompt) = WwwAuthenticateHeader::parse(www) {
                                    let mut actx = AuthContext::new(cfg.auth_user(), &cfg.password, &uri);
                                    actx.method = HttpMethod("REGISTER".into());
                                    if let Ok(auth_hdr) = prompt.respond(&actx) {
                                        let auth_s = auth_hdr.to_header_string();
                                        waiting_reg_cseq = cseq;
                                        let pkt = build_register(
                                            &cfg,
                                            local_addr,
                                            &reg_call_id,
                                            &reg_tag,
                                            cseq,
                                            cfg.expires,
                                            Some(&auth_s),
                                        );
                                        cseq += 1;
                                        let _ = transport.send(&pkt).await;
                                    }
                                }
                            } else if code == 200 && cseq_hdr.starts_with(&format!("{waiting_reg_cseq} ")) {
                                registered = true;
                                ka_misses = 0;
                                update_platform_status(&ctx.db, &cfg.id, "online", "", Some(now_epoch()), None).await;
                            } else if code >= 400 {
                                update_platform_status(
                                    &ctx.db,
                                    &cfg.id,
                                    "error",
                                    &format!("注册被拒 ({code})"),
                                    None,
                                    None,
                                )
                                .await;
                            }
                        } else if code == 200 && pending_ka_call.as_deref() == Some(msg.hdr("call-id")) {
                            pending_ka_call = None;
                            ka_misses = 0;
                            update_platform_status(&ctx.db, &cfg.id, "online", "", None, Some(now_epoch())).await;
                        }
                        continue;
                    }

                    // Handle inbound requests from parent platform (MESSAGE / SUBSCRIBE / INVITE / ACK / INFO / BYE).
                    let method = msg.first.split_whitespace().next().unwrap_or("");
                    match method {
                        "MESSAGE" => {
                            let ok = msg.response("200 OK", "", "");
                            let _ = transport.send(&ok).await;
                            if let Ok(xml) = roxmltree::Document::parse(msg.body) {
                                let root = xml.root_element();
                                let cmd_type = xml_field(root, "CmdType").unwrap_or("");
                                let sn = xml_field(root, "SN").unwrap_or("1");
                                match cmd_type {
                                    "Catalog" => {
                                        let body = build_catalog_xml(&ctx.db, &cfg, sn).await;
                                        let pkt = build_message(&cfg, local_addr, cseq, &body);
                                        cseq += 1;
                                        let _ = transport.send(&pkt).await;
                                    }
                                    "DeviceInfo" => {
                                        let ch_cnt: i64 = wvp_storage::db::query_scalar(
                                            "SELECT COUNT(*) FROM cascade_channels WHERE platform_id=?",
                                        )
                                        .bind(&cfg.id)
                                        .fetch_one(&ctx.db)
                                        .await
                                        .unwrap_or(0);
                                        let body = format!(
                                            "<?xml version=\"1.0\"?>\r\n<Response><CmdType>DeviceInfo</CmdType><SN>{sn}</SN><DeviceID>{}</DeviceID><Result>OK</Result><DeviceName>{}</DeviceName><Manufacturer>Rust-WVP</Manufacturer><Model>WVP-Cascade</Model><Firmware>0.1.0</Firmware><Channel>{ch_cnt}</Channel></Response>\r\n",
                                            cfg.local_id,
                                            xml_escape(&cfg.name)
                                        );
                                        let pkt = build_message(&cfg, local_addr, cseq, &body);
                                        cseq += 1;
                                        let _ = transport.send(&pkt).await;
                                    }
                                    "DeviceStatus" => {
                                        let body = format!(
                                            "<?xml version=\"1.0\"?>\r\n<Response><CmdType>DeviceStatus</CmdType><SN>{sn}</SN><DeviceID>{}</DeviceID><Result>OK</Result><Online>ONLINE</Online><Status>OK</Status></Response>\r\n",
                                            cfg.local_id
                                        );
                                        let pkt = build_message(&cfg, local_addr, cseq, &body);
                                        cseq += 1;
                                        let _ = transport.send(&pkt).await;
                                    }
                                    "RecordInfo" => {
                                        let mapped = xml_field(root, "DeviceID").unwrap_or("");
                                        let start_s = xml_field(root, "StartTime").unwrap_or("");
                                        let end_s = xml_field(root, "EndTime").unwrap_or("");
                                        let body = build_record_info_reply(&ctx, &cfg, sn, mapped, start_s, end_s).await;
                                        let pkt = build_message(&cfg, local_addr, cseq, &body);
                                        cseq += 1;
                                        let _ = transport.send(&pkt).await;
                                    }
                                    "DeviceControl" => {
                                        let mapped = xml_field(root, "DeviceID").unwrap_or("");
                                        if let Some(ptz_cmd) = xml_field(root, "PTZCmd") {
                                            forward_ptz(&ctx, &cfg.id, mapped, ptz_cmd).await;
                                        }
                                    }
                                    "Broadcast" => {
                                        let mapped = xml_field(root, "TargetID").unwrap_or("");
                                        forward_broadcast(&ctx, &cfg.id, mapped).await;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        "SUBSCRIBE" => {
                            let exp = msg.hdr("expires");
                            let exp_hdr = if exp.is_empty() {
                                "Expires: 3600\r\n".to_owned()
                            } else {
                                format!("Expires: {exp}\r\n")
                            };
                            let ok = msg.response("200 OK", &exp_hdr, "");
                            let _ = transport.send(&ok).await;
                        }
                        "INVITE" => {
                            let reply = handle_parent_invite(&ctx, &cfg, local_addr, &msg).await;
                            let _ = transport.send(&reply).await;
                        }
                        "ACK" => {}
                        "INFO" => {
                            let call_id = msg.hdr("call-id");
                            let ok = ctx
                                .cascade
                                .forward_playback_info(&cfg.id, call_id, msg.body)
                                .await;
                            let reply = msg.response(
                                if ok { "200 OK" } else { "481 Call/Transaction Does Not Exist" },
                                "",
                                "",
                            );
                            let _ = transport.send(&reply).await;
                        }
                        "BYE" => {
                            let call_id = msg.hdr("call-id");
                            let _ = ctx
                                .cascade
                                .cleanup_by_call_id(&ctx.live, &cfg.id, call_id)
                                .await;
                            let ok = msg.response("200 OK", "", "");
                            let _ = transport.send(&ok).await;
                        }
                        _ => {}
                    }
                }
            }
        };

        if !reconnect_needed {
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn resolve_mapped_channel(
    db: &DbPool,
    platform_id: &str,
    mapped_code: &str,
) -> Option<(String, String, String, String)> {
    wvp_storage::db::query_as(
        "SELECT c.channel_id,c.device_id,c.code,c.source_type FROM cascade_channels cc JOIN channels c ON c.channel_id=cc.channel_id WHERE cc.platform_id=? AND cc.mapped_code=?",
    )
    .bind(platform_id)
    .bind(mapped_code)
    .fetch_optional(db)
    .await
    .ok()
    .flatten()
}

async fn forward_ptz(ctx: &WorkerCtx, platform_id: &str, mapped_code: &str, ptz_cmd: &str) {
    let Some((ch_id, dev_id, ch_code, _)) =
        resolve_mapped_channel(&ctx.db, platform_id, mapped_code).await
    else {
        return;
    };
    if sip::ptz::forward_raw_cmd(&ctx.presence, &dev_id, &ch_code, ptz_cmd).await {
        audit::record(
            &ctx.db,
            &format!("cascade:{platform_id}"),
            "cascade.ptz.forward",
            &ch_id,
            ptz_cmd,
        )
        .await;
    }
}

async fn forward_broadcast(ctx: &WorkerCtx, platform_id: &str, mapped_code: &str) {
    let Some((ch_id, dev_id, ch_code, _)) =
        resolve_mapped_channel(&ctx.db, platform_id, mapped_code).await
    else {
        return;
    };
    let media_ip = ctx
        .cascade
        .resolve_media(ctx, "lan")
        .await
        .map(|m| m.ip)
        .unwrap_or(Ipv4Addr::LOCALHOST);
    if sip::talk::send_broadcast(&ctx.presence, &dev_id, &ch_code, media_ip, 30000)
        .await
        .is_ok()
    {
        audit::record(
            &ctx.db,
            &format!("cascade:{platform_id}"),
            "cascade.talk.forward",
            &ch_id,
            mapped_code,
        )
        .await;
    }
}

async fn build_record_info_reply(
    ctx: &WorkerCtx,
    cfg: &PlatformCfg,
    sn: &str,
    mapped_code: &str,
    start_s: &str,
    end_s: &str,
) -> String {
    let mut items_xml = String::new();
    let mut count = 0usize;
    if let Some((ch_id, dev_id, ch_code, _)) =
        resolve_mapped_channel(&ctx.db, &cfg.id, mapped_code).await
    {
        if let Ok((_, rx)) =
            sip::record::begin_query(&ctx.presence, &dev_id, &ch_code, start_s, end_s).await
            && let Ok(Ok(res)) = tokio::time::timeout(Duration::from_secs(4), rx).await
        {
            for it in res.items {
                count += 1;
                items_xml.push_str(&format!(
                    "<Item><DeviceID>{}</DeviceID><Name>{}</Name><FilePath>{}</FilePath><StartTime>{}</StartTime><EndTime>{}</EndTime><Secrecy>0</Secrecy><Type>{}</Type></Item>",
                    xml_escape(mapped_code),
                    xml_escape(&it.name),
                    xml_escape(&it.file_path),
                    xml_escape(&it.start_time),
                    xml_escape(&it.end_time),
                    xml_escape(&it.rec_type),
                ));
            }
        }
        if count == 0 {
            let s_ep = sip::record::iso_to_epoch(start_s);
            let e_ep = sip::record::iso_to_epoch(end_s);
            if let Ok(rows) = wvp_storage::db::query(
                "SELECT file_name,file_path,start_time,duration FROM cloud_records WHERE channel_id=?1 AND (?2 IS NULL OR start_time>=?2) AND (?3 IS NULL OR start_time<=?3) ORDER BY start_time ASC LIMIT 200",
            )
            .bind(&ch_id)
            .bind(s_ep)
            .bind(e_ep)
            .fetch_all(&ctx.db)
            .await
            {
                for r in rows {
                    let st: i64 = r.get("start_time");
                    let dur: i64 = r.get("duration");
                    count += 1;
                    items_xml.push_str(&format!(
                        "<Item><DeviceID>{}</DeviceID><Name>{}</Name><FilePath>{}</FilePath><StartTime>{}</StartTime><EndTime>{}</EndTime><Secrecy>0</Secrecy><Type>time</Type></Item>",
                        xml_escape(mapped_code),
                        xml_escape(&r.get::<String, _>("file_name")),
                        xml_escape(&r.get::<String, _>("file_path")),
                        epoch_to_iso(st),
                        epoch_to_iso(st + dur.max(1)),
                    ));
                }
            }
        }
    }
    format!(
        "<?xml version=\"1.0\"?>\r\n<Response><CmdType>RecordInfo</CmdType><SN>{sn}</SN><DeviceID>{}</DeviceID><SumNum>{count}</SumNum><RecordList Num=\"{count}\">{items_xml}</RecordList></Response>\r\n",
        xml_escape(mapped_code)
    )
}

async fn handle_parent_invite(
    ctx: &WorkerCtx,
    cfg: &PlatformCfg,
    local_addr: SocketAddr,
    msg: &ParsedSip<'_>,
) -> String {
    let uri = msg.first.split_whitespace().nth(1).unwrap_or("");
    let mapped_code = sip_user_from(uri)
        .or_else(|| sip_user_from(msg.hdr("to")))
        .unwrap_or("");
    let Some((channel_id, device_id, ch_code, source_type)) =
        resolve_mapped_channel(&ctx.db, &cfg.id, mapped_code).await
    else {
        return msg.response("404 Not Found", "", "");
    };
    let Some(sdp) = parse_parent_sdp(msg.body) else {
        return msg.response("400 Bad Request", "", "");
    };
    let call_id = msg.hdr("call-id").to_owned();
    let adv_ip = cfg.advertise_ip(local_addr);
    let zone = if cfg.gatekeeper_mode {
        "gatekeeper"
    } else {
        "lan"
    };
    let src_port = ctx.cascade.alloc_gatekeeper_port(cfg).await;

    if sdp.session_name.eq_ignore_ascii_case("Playback") {
        let Some(media) = ctx.cascade.resolve_media(ctx, zone).await else {
            return msg.response("503 Service Unavailable", "", "");
        };
        let pb_stream = format!("wvp_cpb_{}", rand_hex16());
        let down_ssrc = format!("120000{:04}", rand::random::<u16>() % 10000);
        let Some(rtp_port) = media.open(&pb_stream, &down_ssrc).await else {
            return msg.response("503 Service Unavailable", "", "");
        };
        let Some(mut dialog) =
            sip::Dialog::create(&ctx.presence, &device_id, &ch_code, &pb_stream).await
        else {
            let _ = media.close(&pb_stream).await;
            return msg.response("480 Temporarily Unavailable", "", "");
        };
        let outcome = dialog
            .invite_record(
                media.ip,
                rtp_port,
                &down_ssrc,
                media.rtp_mode,
                false,
                sdp.start_epoch,
                sdp.end_epoch,
                1,
            )
            .await;
        if !outcome.established {
            let _ = dialog.finish(false, true).await;
            let _ = media.close(&pb_stream).await;
            return msg.response("480 Temporarily Unavailable", "", "");
        }
        let Some(local_rtp) = media
            .start_send_rtp(
                &pb_stream,
                &sdp.ssrc,
                &sdp.dst_ip,
                sdp.dst_port,
                sdp.is_udp,
                src_port,
            )
            .await
        else {
            let _ = dialog.finish(true, true).await;
            let _ = media.close(&pb_stream).await;
            return msg.response("502 Bad Gateway", "", "");
        };

        let (pb_tx, mut pb_rx) = mpsc::channel::<PbCtrl>(16);
        let close_media = media.clone();
        let close_stream = pb_stream.clone();
        tokio::spawn(async move {
            while let Some(ctrl) = pb_rx.recv().await {
                match ctrl {
                    PbCtrl::Info(body) => {
                        let _ = dialog.send_info(&body).await;
                    }
                    PbCtrl::Stop => break,
                }
            }
            let _ = dialog.finish(true, true).await;
            let _ = close_media.close(&close_stream).await;
        });

        let sid = rand_hex16();
        ctx.cascade.0.lock().await.sessions.insert(
            sid.clone(),
            ActivePush {
                id: sid,
                platform_id: cfg.id.clone(),
                platform_name: cfg.name.clone(),
                channel_id,
                mapped_code: mapped_code.to_owned(),
                call_id,
                kind: "playback",
                stream_id: pb_stream,
                ssrc: sdp.ssrc.clone(),
                dst_ip: sdp.dst_ip,
                dst_port: sdp.dst_port,
                src_port,
                media,
                pin_reason: None,
                cold_source_kind: None,
                pb_tx: Some(pb_tx),
                last_info: String::new(),
                started_at: now_epoch(),
            },
        );

        let proto = if sdp.is_udp { "RTP/AVP" } else { "TCP/RTP/AVP" };
        let ans_sdp = format!(
            "v=0\r\no={} 0 0 IN IP4 {adv_ip}\r\ns=Playback\r\nc=IN IP4 {adv_ip}\r\nt={} {}\r\nm=video {local_rtp} {proto} 96\r\na=sendonly\r\na=rtpmap:96 PS/90000\r\ny={}\r\n",
            cfg.local_id, sdp.start_epoch, sdp.end_epoch, sdp.ssrc
        );
        let extra = format!(
            "Contact: <sip:{}@{adv_ip}:{}>\r\nContent-Type: APPLICATION/SDP\r\n",
            cfg.local_id,
            local_addr.port()
        );
        return msg.response("200 OK", &extra, &ans_sdp);
    }

    // Live Play: reuse existing local source stream if already active, otherwise cold-start by source_type!
    let pin_reason = format!("cascade:{}:{call_id}", cfg.id);
    let mut active_pin: Option<String> = None;
    let mut cold_source_kind: Option<&'static str> = None;
    let mut live_teardown_tx: Option<mpsc::Sender<PbCtrl>> = None;

    let source: (String, Media) = if let Some(existing) = ctx
        .live
        .pin_source_media(&channel_id, Profile::Main, &pin_reason)
        .await
    {
        active_pin = Some(pin_reason.clone());
        existing
    } else if source_type == "proxy" {
        let Ok((st, m, _)) = ctx
            .streams
            .ensure_proxy_for_live(&ctx.app, &channel_id)
            .await
        else {
            return msg.response("480 Temporarily Unavailable", "", "");
        };
        (st, m)
    } else if source_type == "push" {
        let Ok((st, m)) = ctx.streams.push_info_for_live(&ctx.app, &channel_id).await else {
            return msg.response("480 Temporarily Unavailable", "", "");
        };
        (st, m)
    } else if source_type == "onvif" {
        let Ok((st, m)) = ctx
            .app
            .onvif
            .ensure_stream_for_live(&ctx.app, &channel_id)
            .await
        else {
            return msg.response("480 Temporarily Unavailable", "", "");
        };
        cold_source_kind = Some("onvif");
        (st, m)
    } else if source_type == "vendor" {
        let Ok((st, m)) = ctx
            .app
            .vendor
            .ensure_stream_for_live(&ctx.app, &channel_id)
            .await
        else {
            return msg.response("480 Temporarily Unavailable", "", "");
        };
        cold_source_kind = Some("vendor");
        (st, m)
    } else if source_type == "jt808" {
        let Ok((st, m)) = ctx
            .app
            .jt808
            .start_channel_live(&ctx.app, &channel_id, false)
            .await
        else {
            return msg.response("480 Temporarily Unavailable", "", "");
        };
        cold_source_kind = Some("jt808");
        (st, m)
    } else {
        // Cold-start GB28181 / manual channel directly from device via SIP INVITE.
        let Some(media) = ctx.cascade.resolve_media(ctx, zone).await else {
            return msg.response("503 Service Unavailable", "", "");
        };
        let live_stream = format!("wvp_clv_{}", rand_hex16());
        let down_ssrc = format!("020000{:04}", rand::random::<u16>() % 10000);
        let Some(rtp_port) = media.open(&live_stream, &down_ssrc).await else {
            return msg.response("503 Service Unavailable", "", "");
        };
        let Some(mut dialog) =
            sip::Dialog::create(&ctx.presence, &device_id, &ch_code, &live_stream).await
        else {
            let _ = media.close(&live_stream).await;
            return msg.response("480 Temporarily Unavailable", "", "");
        };
        let outcome = dialog
            .invite(media.ip, rtp_port, &down_ssrc, media.rtp_mode, false)
            .await;
        if !outcome.established {
            let _ = dialog.finish(false, true).await;
            let _ = media.close(&live_stream).await;
            return msg.response("480 Temporarily Unavailable", "", "");
        }
        let (stop_tx, mut stop_rx) = mpsc::channel::<PbCtrl>(4);
        let close_media = media.clone();
        let close_stream = live_stream.clone();
        tokio::spawn(async move {
            while let Some(ctrl) = stop_rx.recv().await {
                if matches!(ctrl, PbCtrl::Stop) {
                    break;
                }
            }
            let _ = dialog.finish(true, true).await;
            let _ = close_media.close(&close_stream).await;
        });
        live_teardown_tx = Some(stop_tx);
        cold_source_kind = Some("gb28181");
        (live_stream, media)
    };

    let (stream_id, media) = source;
    let Some(local_rtp) = media
        .start_send_rtp(
            &stream_id,
            &sdp.ssrc,
            &sdp.dst_ip,
            sdp.dst_port,
            sdp.is_udp,
            src_port,
        )
        .await
    else {
        if let Some(ref r) = active_pin {
            ctx.live.unpin_source(&channel_id, Profile::Main, r).await;
        }
        if let Some(tx) = live_teardown_tx {
            let _ = tx.send(PbCtrl::Stop).await;
        }
        return msg.response("502 Bad Gateway", "", "");
    };

    let sid = rand_hex16();
    ctx.cascade.0.lock().await.sessions.insert(
        sid.clone(),
        ActivePush {
            id: sid,
            platform_id: cfg.id.clone(),
            platform_name: cfg.name.clone(),
            channel_id,
            mapped_code: mapped_code.to_owned(),
            call_id,
            kind: "play",
            stream_id,
            ssrc: sdp.ssrc.clone(),
            dst_ip: sdp.dst_ip,
            dst_port: sdp.dst_port,
            src_port,
            media,
            pin_reason: active_pin,
            cold_source_kind,
            pb_tx: live_teardown_tx,
            last_info: String::new(),
            started_at: now_epoch(),
        },
    );

    let proto = if sdp.is_udp { "RTP/AVP" } else { "TCP/RTP/AVP" };
    let ans_sdp = format!(
        "v=0\r\no={} 0 0 IN IP4 {adv_ip}\r\ns=Play\r\nc=IN IP4 {adv_ip}\r\nt=0 0\r\nm=video {local_rtp} {proto} 96\r\na=sendonly\r\na=rtpmap:96 PS/90000\r\ny={}\r\n",
        cfg.local_id, sdp.ssrc
    );
    let extra = format!(
        "Contact: <sip:{}@{adv_ip}:{}>\r\nContent-Type: APPLICATION/SDP\r\n",
        cfg.local_id,
        local_addr.port()
    );
    msg.response("200 OK", &extra, &ans_sdp)
}

// === REST API Handlers ===

#[derive(Deserialize, Default)]
pub struct CascadeListQuery {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    page: Option<usize>,
    #[serde(default)]
    page_size: Option<usize>,
}

pub async fn list_platforms(
    State(a): State<App>,
    h: HeaderMap,
    Query(pq): Query<CascadeListQuery>,
) -> Result<Json<Value>, Code> {
    auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let rows =
        wvp_storage::db::query("SELECT * FROM cascade_platforms ORDER BY created DESC, id DESC")
            .fetch_all(&a.db)
            .await
            .map_err(internal)?;
    let sessions = a.cascade.0.lock().await;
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
    let mut cnt_offline = 0usize;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let id: String = r.get("id");
        let name: String = r.get("name");
        let server_id: String = r.get("server_id");
        let server_ip: String = r.get("server_ip");
        let local_id: String = r.get("local_id");
        let status: String = r.get("status");
        let enabled = r.get::<i64, _>("enabled") != 0;
        cnt_total += 1;
        if status == "online" {
            cnt_online += 1;
        } else {
            cnt_offline += 1;
        }
        if !kw.is_empty()
            && !name.to_ascii_lowercase().contains(&kw)
            && !server_id.to_ascii_lowercase().contains(&kw)
            && !server_ip.to_ascii_lowercase().contains(&kw)
            && !local_id.to_ascii_lowercase().contains(&kw)
        {
            continue;
        }
        let status_ok = match status_f.as_str() {
            "" | "all" => true,
            "online" => status == "online",
            "offline" => status != "online" && enabled,
            "disabled" => !enabled,
            other => status == other,
        };
        if !status_ok {
            continue;
        }
        let ch_count: i64 = wvp_storage::db::query_scalar(
            "SELECT COUNT(*) FROM cascade_channels WHERE platform_id=?",
        )
        .bind(&id)
        .fetch_one(&a.db)
        .await
        .unwrap_or(0);
        let active_pushes = sessions
            .sessions
            .values()
            .filter(|s| s.platform_id == id)
            .count();
        out.push(json!({
            "id": id,
            "name": name,
            "server_id": server_id,
            "server_domain": r.get::<String, _>("server_domain"),
            "server_ip": server_ip,
            "server_port": r.get::<i64, _>("server_port"),
            "local_id": local_id,
            "local_domain": r.get::<String, _>("local_domain"),
            "username": r.get::<String, _>("username"),
            "has_password": !r.get::<String, _>("password").is_empty(),
            "transport": r.get::<String, _>("transport"),
            "expires": r.get::<i64, _>("expires"),
            "keepalive_interval": r.get::<i64, _>("keepalive_interval"),
            "charset": r.get::<String, _>("charset"),
            "enabled": enabled,
            "gatekeeper_mode": r.get::<i64, _>("gatekeeper_mode") != 0,
            "gatekeeper_ip": r.get::<String, _>("gatekeeper_ip"),
            "gatekeeper_port_min": r.get::<i64, _>("gatekeeper_port_min"),
            "gatekeeper_port_max": r.get::<i64, _>("gatekeeper_port_max"),
            "status": status,
            "last_register": r.get::<Option<i64>, _>("last_register"),
            "last_keepalive": r.get::<Option<i64>, _>("last_keepalive"),
            "last_error": r.get::<String, _>("last_error"),
            "channel_count": ch_count,
            "active_pushes": active_pushes,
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
                "offline": cnt_offline,
            }
        })));
    }
    Ok(Json(Value::Array(out)))
}

fn yes() -> bool {
    true
}
fn default_udp() -> String {
    "UDP".into()
}
fn default_expires() -> i64 {
    3600
}
fn default_ka() -> i64 {
    60
}
fn default_charset() -> String {
    "UTF-8".into()
}
fn default_gk_min() -> i64 {
    31000
}
fn default_gk_max() -> i64 {
    31100
}

#[derive(Deserialize)]
pub struct CreatePlatformInput {
    #[serde(default)]
    id: String,
    name: String,
    server_id: String,
    server_domain: String,
    server_ip: String,
    server_port: i64,
    local_id: String,
    local_domain: String,
    #[serde(default)]
    username: String,
    password: String,
    #[serde(default = "default_udp")]
    transport: String,
    #[serde(default = "default_expires")]
    expires: i64,
    #[serde(default = "default_ka")]
    keepalive_interval: i64,
    #[serde(default = "default_charset")]
    charset: String,
    #[serde(default = "yes")]
    enabled: bool,
    #[serde(default)]
    gatekeeper_mode: bool,
    #[serde(default)]
    gatekeeper_ip: String,
    #[serde(default = "default_gk_min")]
    gatekeeper_port_min: i64,
    #[serde(default = "default_gk_max")]
    gatekeeper_port_max: i64,
}

fn valid_ip_or_empty(s: &str) -> bool {
    s.is_empty() || s.parse::<Ipv4Addr>().is_ok()
}

pub async fn create_platform(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<CreatePlatformInput>,
) -> Result<(Code, Json<Value>), Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let id = if p.id.trim().is_empty() {
        format!("plat-{:08x}", rand::random::<u32>())
    } else {
        p.id.trim().to_owned()
    };
    let name = p.name.trim();
    let transport = p.transport.trim().to_ascii_uppercase();
    let charset = if p.charset.eq_ignore_ascii_case("GB2312") {
        "GB2312"
    } else {
        "UTF-8"
    };
    if !valid_id(&id)
        || !(1..=80).contains(&name.chars().count())
        || !digits(p.server_id.trim(), 20)
        || !digits(p.server_domain.trim(), 10)
        || p.server_ip.trim().parse::<Ipv4Addr>().is_err()
        || !(1..=65535).contains(&p.server_port)
        || !digits(p.local_id.trim(), 20)
        || !digits(p.local_domain.trim(), 10)
        || p.password.trim().is_empty()
        || !matches!(transport.as_str(), "UDP" | "TCP")
        || !(60..=86400).contains(&p.expires)
        || !(5..=600).contains(&p.keepalive_interval)
        || !valid_ip_or_empty(p.gatekeeper_ip.trim())
        || !(1024..=65535).contains(&p.gatekeeper_port_min)
        || !(1024..=65535).contains(&p.gatekeeper_port_max)
        || p.gatekeeper_port_min > p.gatekeeper_port_max
    {
        return Err(Code::BAD_REQUEST);
    }

    let ins = wvp_storage::db::query(
        "INSERT INTO cascade_platforms(id,name,server_id,server_domain,server_ip,server_port,local_id,local_domain,username,password,transport,expires,keepalive_interval,charset,enabled,gatekeeper_mode,gatekeeper_ip,gatekeeper_port_min,gatekeeper_port_max,status) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,'offline') ON CONFLICT DO NOTHING",
    )
    .bind(&id)
    .bind(name)
    .bind(p.server_id.trim())
    .bind(p.server_domain.trim())
    .bind(p.server_ip.trim())
    .bind(p.server_port)
    .bind(p.local_id.trim())
    .bind(p.local_domain.trim())
    .bind(p.username.trim())
    .bind(p.password.trim())
    .bind(&transport)
    .bind(p.expires)
    .bind(p.keepalive_interval)
    .bind(charset)
    .bind(i64::from(p.enabled))
    .bind(i64::from(p.gatekeeper_mode))
    .bind(p.gatekeeper_ip.trim())
    .bind(p.gatekeeper_port_min)
    .bind(p.gatekeeper_port_max)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    if ins.rows_affected() == 0 {
        return Err(Code::CONFLICT);
    }

    if let Ok(Some(row)) = wvp_storage::db::query("SELECT * FROM cascade_platforms WHERE id=?")
        .bind(&id)
        .fetch_optional(&a.db)
        .await
    {
        a.cascade
            .spawn_worker(&a, PlatformCfg::from_row(&row))
            .await;
    }
    audit::record(
        &a.db,
        &actor,
        "cascade.platform.add",
        &id,
        &format!(
            "server={} gatekeeper={}",
            p.server_id.trim(),
            p.gatekeeper_mode
        ),
    )
    .await;
    Ok((Code::CREATED, Json(json!({"id": id, "name": name}))))
}

#[derive(Deserialize)]
pub struct UpdatePlatformInput {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    server_id: Option<String>,
    #[serde(default)]
    server_domain: Option<String>,
    #[serde(default)]
    server_ip: Option<String>,
    #[serde(default)]
    server_port: Option<i64>,
    #[serde(default)]
    local_id: Option<String>,
    #[serde(default)]
    local_domain: Option<String>,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    transport: Option<String>,
    #[serde(default)]
    expires: Option<i64>,
    #[serde(default)]
    keepalive_interval: Option<i64>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    gatekeeper_mode: Option<bool>,
    #[serde(default)]
    gatekeeper_ip: Option<String>,
    #[serde(default)]
    gatekeeper_port_min: Option<i64>,
    #[serde(default)]
    gatekeeper_port_max: Option<i64>,
}

pub async fn update_platform(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<UpdatePlatformInput>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let row = wvp_storage::db::query("SELECT * FROM cascade_platforms WHERE id=?")
        .bind(&id)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)?;
    let cur = PlatformCfg::from_row(&row);

    let name = p
        .name
        .as_deref()
        .map(str::trim)
        .unwrap_or(&cur.name)
        .to_owned();
    let server_id = p
        .server_id
        .as_deref()
        .map(str::trim)
        .unwrap_or(&cur.server_id)
        .to_owned();
    let server_domain = p
        .server_domain
        .as_deref()
        .map(str::trim)
        .unwrap_or(&cur.server_domain)
        .to_owned();
    let server_ip = p
        .server_ip
        .as_deref()
        .map(str::trim)
        .unwrap_or(&cur.server_ip)
        .to_owned();
    let server_port = p.server_port.unwrap_or(i64::from(cur.server_port));
    let local_id = p
        .local_id
        .as_deref()
        .map(str::trim)
        .unwrap_or(&cur.local_id)
        .to_owned();
    let local_domain = p
        .local_domain
        .as_deref()
        .map(str::trim)
        .unwrap_or(&cur.local_domain)
        .to_owned();
    let username = p
        .username
        .as_deref()
        .map(str::trim)
        .unwrap_or(&cur.username)
        .to_owned();
    let password = match p.password.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => s.to_owned(),
        _ => cur.password.clone(),
    };
    let transport = p
        .transport
        .as_deref()
        .map(|s| s.trim().to_ascii_uppercase())
        .unwrap_or(cur.transport.clone());
    let expires = p.expires.unwrap_or(i64::from(cur.expires));
    let keepalive_interval = p
        .keepalive_interval
        .unwrap_or(i64::from(cur.keepalive_interval));
    let enabled = p.enabled.unwrap_or(cur.enabled);
    let gatekeeper_mode = p.gatekeeper_mode.unwrap_or(cur.gatekeeper_mode);
    let gatekeeper_ip = p
        .gatekeeper_ip
        .as_deref()
        .map(str::trim)
        .unwrap_or(&cur.gatekeeper_ip)
        .to_owned();
    let gatekeeper_port_min = p
        .gatekeeper_port_min
        .unwrap_or(i64::from(cur.gatekeeper_port_min));
    let gatekeeper_port_max = p
        .gatekeeper_port_max
        .unwrap_or(i64::from(cur.gatekeeper_port_max));

    if !(1..=80).contains(&name.chars().count())
        || !digits(&server_id, 20)
        || !digits(&server_domain, 10)
        || server_ip.parse::<Ipv4Addr>().is_err()
        || !(1..=65535).contains(&server_port)
        || !digits(&local_id, 20)
        || !digits(&local_domain, 10)
        || password.is_empty()
        || !matches!(transport.as_str(), "UDP" | "TCP")
        || !(60..=86400).contains(&expires)
        || !(5..=600).contains(&keepalive_interval)
        || !valid_ip_or_empty(&gatekeeper_ip)
        || !(1024..=65535).contains(&gatekeeper_port_min)
        || !(1024..=65535).contains(&gatekeeper_port_max)
        || gatekeeper_port_min > gatekeeper_port_max
    {
        return Err(Code::BAD_REQUEST);
    }

    wvp_storage::db::query(
        "UPDATE cascade_platforms SET name=?,server_id=?,server_domain=?,server_ip=?,server_port=?,local_id=?,local_domain=?,username=?,password=?,transport=?,expires=?,keepalive_interval=?,enabled=?,gatekeeper_mode=?,gatekeeper_ip=?,gatekeeper_port_min=?,gatekeeper_port_max=?,updated=CURRENT_TIMESTAMP WHERE id=?",
    )
    .bind(&name)
    .bind(&server_id)
    .bind(&server_domain)
    .bind(&server_ip)
    .bind(server_port)
    .bind(&local_id)
    .bind(&local_domain)
    .bind(&username)
    .bind(&password)
    .bind(&transport)
    .bind(expires)
    .bind(keepalive_interval)
    .bind(i64::from(enabled))
    .bind(i64::from(gatekeeper_mode))
    .bind(&gatekeeper_ip)
    .bind(gatekeeper_port_min)
    .bind(gatekeeper_port_max)
    .bind(&id)
    .execute(&a.db)
    .await
    .map_err(internal)?;

    if enabled {
        if let Ok(Some(updated_row)) =
            wvp_storage::db::query("SELECT * FROM cascade_platforms WHERE id=?")
                .bind(&id)
                .fetch_optional(&a.db)
                .await
        {
            a.cascade
                .spawn_worker(&a, PlatformCfg::from_row(&updated_row))
                .await;
        }
    } else {
        a.cascade.stop_worker(&id).await;
    }
    audit::record(
        &a.db,
        &actor,
        "cascade.platform.update",
        &id,
        &format!("enabled={enabled} gatekeeper={gatekeeper_mode}"),
    )
    .await;
    Ok(Code::OK)
}

pub async fn delete_platform(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    a.cascade.stop_worker(&id).await;
    a.cascade.cleanup_platform_sessions(&a.live, &id).await;
    let res = wvp_storage::db::query("DELETE FROM cascade_platforms WHERE id=?")
        .bind(&id)
        .execute(&a.db)
        .await
        .map_err(internal)?;
    if res.rows_affected() == 0 {
        return Err(Code::NOT_FOUND);
    }
    audit::record(&a.db, &actor, "cascade.platform.delete", &id, "").await;
    Ok(Code::NO_CONTENT)
}

pub async fn reconnect_platform(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let tx = a.cascade.0.lock().await.workers.get(&id).cloned();
    if let Some(tx) = tx {
        let _ = tx.send(WorkerCmd::Reconnect).await;
    } else {
        let row = wvp_storage::db::query("SELECT * FROM cascade_platforms WHERE id=?")
            .bind(&id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?
            .ok_or(Code::NOT_FOUND)?;
        a.cascade
            .spawn_worker(&a, PlatformCfg::from_row(&row))
            .await;
    }
    audit::record(&a.db, &actor, "cascade.platform.reconnect", &id, "").await;
    Ok(Code::ACCEPTED)
}

pub async fn push_catalog(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let tx = a.cascade.0.lock().await.workers.get(&id).cloned();
    let Some(tx) = tx else {
        return Err(Code::CONFLICT);
    };
    let _ = tx.send(WorkerCmd::PushCatalog).await;
    audit::record(&a.db, &actor, "cascade.catalog.push", &id, "").await;
    Ok(Code::ACCEPTED)
}

pub async fn list_platform_channels(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Code> {
    auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let rows = wvp_storage::db::query(
        "SELECT cc.id,cc.channel_id,cc.mapped_code,cc.mapped_name,cc.parent_group,cc.civil_code,c.name AS channel_name,c.code AS local_code,c.source_type,c.status FROM cascade_channels cc JOIN channels c ON c.channel_id=cc.channel_id WHERE cc.platform_id=? ORDER BY cc.mapped_code",
    )
    .bind(&id)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    Ok(Json(Value::Array(
        rows.into_iter()
            .map(|r| {
                json!({
                    "id": r.get::<String, _>("id"),
                    "channel_id": r.get::<String, _>("channel_id"),
                    "mapped_code": r.get::<String, _>("mapped_code"),
                    "mapped_name": r.get::<String, _>("mapped_name"),
                    "parent_group": r.get::<String, _>("parent_group"),
                    "civil_code": r.get::<String, _>("civil_code"),
                    "channel_name": r.get::<String, _>("channel_name"),
                    "local_code": r.get::<String, _>("local_code"),
                    "source_type": r.get::<String, _>("source_type"),
                    "status": r.get::<String, _>("status"),
                })
            })
            .collect(),
    )))
}

#[derive(Deserialize)]
pub struct ChannelMapItem {
    channel_id: String,
    mapped_code: String,
    #[serde(default)]
    mapped_name: String,
    #[serde(default)]
    parent_group: String,
    #[serde(default)]
    civil_code: String,
}

#[derive(Deserialize)]
pub struct SaveChannelsInput {
    items: Vec<ChannelMapItem>,
}

pub async fn save_platform_channels(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<SaveChannelsInput>,
) -> Result<(Code, Json<Value>), Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let exists: bool =
        wvp_storage::db::query_scalar("SELECT EXISTS(SELECT 1 FROM cascade_platforms WHERE id=?)")
            .bind(&id)
            .fetch_one(&a.db)
            .await
            .map_err(internal)?;
    if !exists {
        return Err(Code::NOT_FOUND);
    }

    let mut seen_chs = HashSet::new();
    for item in &p.items {
        let code = item.mapped_code.trim();
        if !digits(code, 20) || item.channel_id.trim().is_empty() {
            return Err(Code::BAD_REQUEST);
        }
        if !seen_chs.insert(item.channel_id.trim().to_owned()) {
            return Err(Code::BAD_REQUEST);
        }
    }
    let conflicts = detect_mapped_code_conflicts(p.items.iter().map(|i| i.mapped_code.as_str()));
    if !conflicts.is_empty() {
        return Ok((
            Code::CONFLICT,
            Json(json!({"error": "mapped_code_conflict", "conflicts": conflicts})),
        ));
    }

    let mut tx = a.db.begin().await.map_err(internal)?;
    wvp_storage::db::query("DELETE FROM cascade_channels WHERE platform_id=?")
        .bind(&id)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    for item in &p.items {
        let ch_exists: bool = wvp_storage::db::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM channels WHERE channel_id=?)",
        )
        .bind(item.channel_id.trim())
        .fetch_one(&mut tx)
        .await
        .map_err(internal)?;
        if !ch_exists {
            return Err(Code::BAD_REQUEST);
        }
        wvp_storage::db::query(
            "INSERT INTO cascade_channels(id,platform_id,channel_id,mapped_code,mapped_name,parent_group,civil_code) VALUES(?,?,?,?,?,?,?)",
        )
        .bind(rand_hex16())
        .bind(&id)
        .bind(item.channel_id.trim())
        .bind(item.mapped_code.trim())
        .bind(item.mapped_name.trim())
        .bind(item.parent_group.trim())
        .bind(item.civil_code.trim())
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    }
    tx.commit().await.map_err(internal)?;
    audit::record(
        &a.db,
        &actor,
        "cascade.channels.save",
        &id,
        &format!("count={}", p.items.len()),
    )
    .await;
    Ok((Code::OK, Json(json!({"saved": p.items.len()}))))
}

pub async fn delete_platform_channel(
    State(a): State<App>,
    h: HeaderMap,
    Path((id, channel_id)): Path<(String, String)>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    a.cascade
        .cleanup_channel_on_platform(&a.live, &id, &channel_id)
        .await;
    let res =
        wvp_storage::db::query("DELETE FROM cascade_channels WHERE platform_id=? AND channel_id=?")
            .bind(&id)
            .bind(&channel_id)
            .execute(&a.db)
            .await
            .map_err(internal)?;
    if res.rows_affected() == 0 {
        return Err(Code::NOT_FOUND);
    }
    audit::record(&a.db, &actor, "cascade.channel.delete", &id, &channel_id).await;
    Ok(Code::NO_CONTENT)
}

pub async fn list_sessions(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let inner = a.cascade.0.lock().await;
    let mut items: Vec<&ActivePush> = inner.sessions.values().collect();
    items.sort_by_key(|s| std::cmp::Reverse(s.started_at));
    Ok(Json(Value::Array(
        items
            .into_iter()
            .map(|s| {
                json!({
                    "id": s.id,
                    "platform_id": s.platform_id,
                    "platform_name": s.platform_name,
                    "channel_id": s.channel_id,
                    "mapped_code": s.mapped_code,
                    "call_id": s.call_id,
                    "kind": s.kind,
                    "stream_id": s.stream_id,
                    "ssrc": s.ssrc,
                    "dst_ip": s.dst_ip,
                    "dst_port": s.dst_port,
                    "src_port": s.src_port,
                    "last_info": s.last_info,
                    "started_at": s.started_at,
                })
            })
            .collect(),
    )))
}

pub async fn stop_session(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let platform_id = a
        .cascade
        .0
        .lock()
        .await
        .sessions
        .get(&id)
        .map(|s| s.platform_id.clone());
    if let Some(pid) = platform_id {
        if let Some(tx) = a.cascade.0.lock().await.workers.get(&pid).cloned() {
            let _ = tx.send(WorkerCmd::StopSession(id.clone())).await;
        } else {
            let _ = a.cascade.cleanup_by_id(&a.live, &id).await;
        }
        audit::record(&a.db, &actor, "cascade.session.stop", &id, &pid).await;
        Ok(Code::NO_CONTENT)
    } else {
        Err(Code::NOT_FOUND)
    }
}
