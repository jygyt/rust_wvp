//! Direct GB/T 28181 endpoints. One event loop owns SIP transactions.
mod alarm;
mod catalog;
mod dialog;
pub mod gb2022;
mod info;
pub mod ptz;
pub mod record;
pub mod settings;
pub mod talk;
pub use dialog::{Dialog, Snapshot as DialogSnapshot};
mod transport;
use digest_auth::{AuthContext, AuthorizationHeader, HttpMethod};
use serde::Deserialize;
use wvp_storage::DbPool;
use std::{
    collections::{HashMap, VecDeque},
    net::SocketAddrV4,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use tokio::{net::UdpSocket, sync::RwLock, time::Instant};

const TRACE_LIMIT: usize = 64;

#[derive(Clone, serde::Serialize)]
pub struct TraceEntry {
    pub time_ms: u64,
    pub dir: &'static str,
    pub transport: &'static str,
    pub peer: String,
    pub summary: String,
    pub raw: String,
}

pub use wvp_sip::sanitize_sip;

fn default_true() -> bool {
    true
}
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Config {
    listen: SocketAddrV4,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    extern_ip: Option<std::net::Ipv4Addr>,
    #[serde(default)]
    tcp: bool,
    #[serde(default = "default_true")]
    auto_sync_info: bool,
    platform_id: String,
    realm: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_password: Option<String>,
    #[serde(default)]
    passwords: HashMap<String, String>,
}
fn digits(v: &str, n: usize) -> bool {
    v.len() == n && v.bytes().all(|b| b.is_ascii_digit())
}
impl Config {
    fn advertise_addr(&self) -> SocketAddrV4 {
        SocketAddrV4::new(
            self.extern_ip.unwrap_or(*self.listen.ip()),
            self.listen.port(),
        )
    }
    fn has_default_password(&self) -> bool {
        self.default_password
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty())
    }
    fn validate(&self) -> std::io::Result<()> {
        if !digits(&self.platform_id, 20)
            || !digits(&self.realm, 10)
            || self.listen.port() == 0
            || self
                .extern_ip
                .is_some_and(|ip| ip.is_unspecified() || ip.is_multicast())
            || self
                .passwords
                .iter()
                .any(|(k, p)| !digits(k, 20) || p.trim().is_empty())
        {
            return Err(std::io::Error::other(
                "Invalid SIP platform_id, realm, port or device credentials",
            ));
        }
        Ok(())
    }
}
struct Registration {
    peer: Peer,
    expires: Instant,
    seen: Instant,
    last_message: Option<(String, u32)>,
}
impl Registration {
    fn online(&self, now: Instant) -> bool {
        now < self.expires && now.duration_since(self.seen) < Duration::from_secs(180)
    }
}
type Signaling = (
    tokio::sync::mpsc::Sender<(Peer, String)>,
    String,
    String,
    String,
);
#[derive(Default)]
pub struct Presence {
    moving: std::collections::HashSet<(String, String)>,
    sender: Option<Signaling>,
    listening: Option<(SocketAddrV4, bool)>,
    routes: HashMap<String, dialog::Route>,
    pending_broadcasts: HashMap<(String, String), talk::PendingBroadcast>,
    broadcast_calls: HashMap<String, talk::ActiveBroadcast>,
    record_queries: HashMap<(String, u32), record::RecordBatch>,
    sync: HashMap<String, &'static str>,
    info_queue: std::collections::HashSet<String>,
    subscribe_queue: std::collections::HashSet<String>,
    subscribed: HashMap<String, bool>,
    alarm_subscribe_queue: std::collections::HashSet<String>,
    alarm_subscribed: HashMap<String, bool>,
    position_subscribe_queue: HashMap<String, u32>,
    position_subscribed: HashMap<String, bool>,
    alarm_ctx: Option<(crate::alarm::AlarmPool, crate::live::Pool)>,
    metrics: Option<wvp_core::obs::Metrics>,
    events: Option<crate::events::EventBus>,
    devices: HashMap<String, Option<Registration>>,
    live_passwords: HashMap<String, String>,
    live_default_password: Option<String>,
    traces: HashMap<String, VecDeque<TraceEntry>>,
}
impl Presence {
    pub fn listening_info(&self) -> Option<(String, bool)> {
        self.listening.map(|(a, tcp)| (a.to_string(), tcp))
    }
    pub fn remove_device(&mut self, id: &str) {
        self.live_passwords.remove(id);
        self.devices.remove(id);
        self.sync.remove(id);
        self.subscribed.remove(id);
        self.alarm_subscribed.remove(id);
        self.position_subscribed.remove(id);
        self.traces.remove(id);
    }
    pub fn record_trace(
        &mut self,
        device_id: &str,
        dir: &'static str,
        transport: &'static str,
        peer: &str,
        raw: &str,
    ) {
        let clean = sanitize_sip(raw);
        let summary = clean
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(120)
            .collect();
        let time_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        const MAX_TRACE_DEVICES: usize = 2048;
        if !self.traces.contains_key(device_id) && self.traces.len() >= MAX_TRACE_DEVICES {
            let evict_key = self
                .traces
                .keys()
                .find(|k| !self.devices.contains_key(*k))
                .or_else(|| self.traces.keys().next())
                .cloned();
            if let Some(k) = evict_key {
                self.traces.remove(&k);
            }
        }
        let q = self.traces.entry(device_id.to_owned()).or_default();
        if q.len() >= TRACE_LIMIT {
            q.pop_front();
        }
        q.push_back(TraceEntry {
            time_ms,
            dir,
            transport,
            peer: peer.to_owned(),
            summary,
            raw: clean,
        });
    }
    pub fn traces(&self, device_id: &str) -> Vec<TraceEntry> {
        self.traces
            .get(device_id)
            .map(|q| q.iter().rev().cloned().collect())
            .unwrap_or_default()
    }
    fn device_for_peer(&self, peer: Peer, packet: &str) -> Option<String> {
        if let Some((id, _)) = self
            .devices
            .iter()
            .find(|(_, r)| r.as_ref().is_some_and(|reg| reg.peer == peer))
        {
            return Some(id.clone());
        }
        for line in packet.lines().take(16) {
            if let Some((k, v)) = line.split_once(':') {
                let lower = k.trim().to_ascii_lowercase();
                if matches!(lower.as_str(), "from" | "to")
                    && let Some(u) = sip_user(v.trim())
                    && digits(u, 20)
                    && self.devices.contains_key(u)
                {
                    return Some(u.to_owned());
                }
            }
        }
        None
    }
    pub fn active_platform_id(&self) -> Option<&str> {
        self.sender
            .as_ref()
            .map(|(_, pid, _, _)| pid.as_str())
            .filter(|s| !s.is_empty())
    }
    pub fn ssrc_domain(&self, device: &str) -> Option<String> {
        if self.status(device) != "online" {
            return None;
        }
        self.sender.as_ref()?.2.get(3..8).map(str::to_owned)
    }
    pub fn sync_status(&self, id: &str) -> &'static str {
        self.sync.get(id).copied().unwrap_or("idle")
    }
    pub fn request_sync(&mut self, id: &str) -> bool {
        if self.status(id) != "online" {
            return false;
        }
        if self.sync_status(id) != "syncing" {
            self.sync.insert(id.into(), "queued");
        }
        true
    }
    pub fn request_info(&mut self, id: &str) -> bool {
        if self.status(id) != "online" {
            return false;
        }
        self.info_queue.insert(id.into());
        true
    }
    pub fn request_subscribe(&mut self, id: &str) -> bool {
        if self.status(id) != "online" {
            return false;
        }
        self.subscribe_queue.insert(id.into());
        true
    }
    pub fn is_subscribed(&self, id: &str) -> bool {
        self.status(id) == "online" && self.subscribed.get(id).copied().unwrap_or(false)
    }
    pub fn attach_alarm_ctx(
        &mut self,
        alarms: crate::alarm::AlarmPool,
        live: crate::live::Pool,
    ) {
        self.alarm_ctx = Some((alarms, live));
    }
    pub fn attach_metrics(&mut self, metrics: wvp_core::obs::Metrics) {
        self.metrics = Some(metrics);
    }
    pub fn attach_events(&mut self, events: crate::events::EventBus) {
        self.events = Some(events);
    }
    pub fn request_alarm_subscribe(&mut self, id: &str) -> bool {
        if self.status(id) != "online" {
            return false;
        }
        self.alarm_subscribe_queue.insert(id.into());
        true
    }
    pub fn is_alarm_subscribed(&self, id: &str) -> bool {
        self.status(id) == "online" && self.alarm_subscribed.get(id).copied().unwrap_or(false)
    }
    pub fn request_position_subscribe(&mut self, id: &str, interval: u32) -> bool {
        if self.status(id) != "online" {
            return false;
        }
        self.position_subscribe_queue
            .insert(id.into(), interval.clamp(1, 3600));
        true
    }
    pub fn is_position_subscribed(&self, id: &str) -> bool {
        self.status(id) == "online" && self.position_subscribed.get(id).copied().unwrap_or(false)
    }
    pub fn record_queries_cleanup(&mut self, device: &str, sn: u32) {
        self.record_queries.remove(&(device.to_owned(), sn));
    }
    pub fn transport(&self, id: &str) -> Option<&'static str> {
        self.devices.get(id)?.as_ref().map(|r| r.peer.protocol())
    }
    pub fn status(&self, id: &str) -> &'static str {
        match self.devices.get(id) {
            None => {
                if self
                    .live_default_password
                    .as_deref()
                    .is_some_and(|p| !p.trim().is_empty())
                {
                    "pending"
                } else {
                    "unconfigured"
                }
            }
            Some(None) => "pending",
            Some(Some(r)) if r.online(Instant::now()) => "online",
            _ => "offline",
        }
    }
    #[cfg(test)]
    pub fn seed_udp_device_for_test(
        &mut self,
        device_id: &str,
        dev_addr: std::net::SocketAddr,
        local_addr: std::net::SocketAddr,
        platform_id: &str,
        realm: &str,
        out_tx: tokio::sync::mpsc::Sender<(std::net::SocketAddr, String)>,
    ) {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Peer, String)>(64);
        tokio::spawn(async move {
            while let Some((peer, pkt)) = rx.recv().await {
                if out_tx.send((peer.addr, pkt)).await.is_err() {
                    break;
                }
            }
        });
        self.sender = Some((
            tx,
            platform_id.to_owned(),
            realm.to_owned(),
            local_addr.to_string(),
        ));
        let now = Instant::now();
        self.devices.insert(
            device_id.to_owned(),
            Some(Registration {
                peer: Peer {
                    addr: dev_addr,
                    connection: None,
                },
                expires: now + Duration::from_secs(3600),
                seen: now,
                last_message: None,
            }),
        );
    }
    #[cfg(test)]
    pub fn deliver_response_for_test(&self, packet: &str) {
        let peers: Vec<Peer> = self
            .devices
            .values()
            .filter_map(|r| r.as_ref().map(|reg| reg.peer))
            .collect();
        for peer in peers {
            let _ = self.route(peer, packet.as_bytes());
        }
    }
}
pub type Shared = Arc<RwLock<Presence>>;
pub async fn start(db: DbPool, presence: Shared) -> std::io::Result<()> {
    let bytes = match std::fs::read("data/sip.json") {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let cfg: Config = serde_json::from_slice(&bytes)
        .map_err(|_| std::io::Error::other("Invalid data/sip.json"))?;
    cfg.validate()?;
    let (socket, tcp) = bind(&cfg).await?;
    let server = Registrar::new(cfg, db, presence).await;
    tokio::spawn(server.run(socket, tcp));
    Ok(())
}
async fn bind(cfg: &Config) -> std::io::Result<(UdpSocket, Option<tokio::net::TcpListener>)> {
    let socket = UdpSocket::bind(cfg.listen).await?;
    let tcp = if cfg.tcp {
        Some(tokio::net::TcpListener::bind(cfg.listen).await?)
    } else {
        None
    };
    Ok((socket, tcp))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Peer {
    addr: std::net::SocketAddr,
    connection: Option<u64>,
}
impl Peer {
    fn protocol(self) -> &'static str {
        if self.connection.is_some() {
            "TCP"
        } else {
            "UDP"
        }
    }
}
struct Challenge {
    nonce: String,
    until: Instant,
    peer: Peer,
}
const MAX_SIP_CHALLENGES: usize = 8192;
const MAX_SIP_CACHED_REPLIES: usize = 8192;

pub(crate) fn prune_expiring<V>(
    map: &mut HashMap<String, V>,
    now: Instant,
    max_entries: usize,
    until_fn: impl Fn(&V) -> Instant,
) {
    if map.len() < max_entries / 2 {
        return;
    }
    map.retain(|_, v| until_fn(v) > now);
    if map.len() >= max_entries {
        let mut by_exp: Vec<(String, Instant)> =
            map.iter().map(|(k, v)| (k.clone(), until_fn(v))).collect();
        by_exp.sort_by_key(|(_, exp)| *exp);
        let drop_n = map.len().saturating_sub(max_entries.saturating_sub(1));
        for (k, _) in by_exp.into_iter().take(drop_n) {
            map.remove(&k);
        }
    }
}

struct Cached {
    packet: Vec<u8>,
    peer: Peer,
    until: Instant,
    reply: String,
}
struct Registrar {
    cfg: Config,
    db: DbPool,
    presence: Shared,
    outbox: tokio::sync::mpsc::Receiver<(Peer, String)>,
    catalogs: HashMap<String, catalog::Batch>,
    challenges: HashMap<String, Challenge>,
    replies: HashMap<String, Cached>,
}
impl Registrar {
    async fn new(cfg: Config, db: DbPool, presence: Shared) -> Self {
        let (sender, outbox) = tokio::sync::mpsc::channel(512);
        {
            let mut state = presence.write().await;
            state.listening = Some((cfg.listen, cfg.tcp));
            state.devices = cfg.passwords.keys().map(|k| (k.clone(), None)).collect();
            state.live_passwords = cfg.passwords.clone();
            state.live_default_password = cfg.default_password.clone();
            state.sender = Some((
                sender,
                cfg.platform_id.clone(),
                cfg.realm.clone(),
                cfg.advertise_addr().to_string(),
            ));
        }
        Self {
            cfg,
            db,
            presence,
            outbox,
            catalogs: HashMap::new(),
            challenges: HashMap::new(),
            replies: HashMap::new(),
        }
    }
    async fn process(&mut self, packet: &[u8], peer: Peer) -> Option<String> {
        let started = Instant::now();
        let out = self.process_inner(packet, peer).await;
        if let Some(ref resp) = out
            && let Some(m) = self.presence.read().await.metrics.clone()
        {
            let ok = resp.starts_with("SIP/2.0 2") || resp.starts_with("SIP/2.0 401");
            m.record_sip_tx(ok, started.elapsed().as_millis() as u64);
        }
        out
    }
    fn request_uri_matches(&self, method: &str, uri: &str) -> bool {
        let low = uri.trim().to_ascii_lowercase();
        let Some(rest) = low.strip_prefix("sip:") else {
            return false;
        };
        let rest_no_params = rest.split(';').next().unwrap_or(rest);
        if let Some((user, _host)) = rest_no_params.split_once('@') {
            return user == self.cfg.platform_id || (method == "REGISTER" && user == self.cfg.realm);
        }
        // Hikvision / Dahua cameras frequently send `REGISTER sip:<realm>` or `REGISTER sip:<ip>:5060` without `@`.
        let host_only = rest_no_params.split(':').next().unwrap_or(rest_no_params);
        if host_only == self.cfg.realm || host_only == self.cfg.platform_id {
            return true;
        }
        if host_only == self.cfg.listen.ip().to_string() {
            return true;
        }
        if let Some(ext) = self.cfg.extern_ip
            && host_only == ext.to_string()
        {
            return true;
        }
        false
    }
    async fn process_inner(&mut self, packet: &[u8], peer: Peer) -> Option<String> {
        let Some(req) = Request::parse(packet) else {
            let first_line = std::str::from_utf8(packet)
                .ok()
                .and_then(|s| s.lines().next())
                .unwrap_or("<non-utf8>")
                .chars()
                .take(120)
                .collect::<String>();
            tracing::warn!(peer = %peer.addr, proto = peer.protocol(), first_line = %first_line, "sip_packet_parse_dropped");
            return None;
        };
        let via_prefix = format!("sip/2.0/{} ", peer.protocol().to_ascii_lowercase());
        if !req.headers["via"].to_ascii_lowercase().starts_with(&via_prefix) {
            tracing::warn!(peer = %peer.addr, proto = peer.protocol(), "sip_via_protocol_mismatch");
            return None;
        }
        let id = req.id;
        let now = Instant::now();
        let reply = |code, fields: &str| req.response(peer, code, fields);
        if !self.request_uri_matches(req.method, req.uri) {
            tracing::warn!(peer = %peer.addr, device = %id, method = %req.method, uri = %req.uri, expected = %self.cfg.platform_id, "sip_uri_not_found");
            return Some(reply("404 Not Found", ""));
        }
        if req.method == "INVITE" || req.method == "ACK" {
            let state = self.presence.read().await;
            let Some(Some(reg)) = state.devices.get(id) else {
                return if req.method == "ACK" {
                    None
                } else {
                    Some(reply("403 Forbidden", ""))
                };
            };
            if reg.peer != peer || !reg.online(now) {
                return if req.method == "ACK" {
                    None
                } else {
                    Some(reply("403 Forbidden", ""))
                };
            }
            drop(state);
            if req.method == "ACK" {
                return None;
            }
            return Some(self.receive_broadcast_invite(id, &req, peer).await);
        }
        if req.method == "MESSAGE" || req.method == "NOTIFY" {
            let mut state = self.presence.write().await;
            let Some(Some(reg)) = state.devices.get_mut(id) else {
                return Some(reply("403 Forbidden", ""));
            };
            if reg.peer != peer || !reg.online(now) {
                return Some(reply("403 Forbidden", ""));
            }
            if req.method == "NOTIFY" {
                drop(state);
                if let Some(code) = self.receive_notify(id, &req.body).await {
                    return Some(reply(code, ""));
                }
                if let Some(code) = self.receive_alarm_or_position(id, &req.body).await {
                    return Some(reply(code, ""));
                }
                if let Some(code) = self.receive_gb2022_response(id, &req.body).await {
                    return Some(reply(code, ""));
                }
                return Some(reply("400 Bad Request", ""));
            }
            if !keepalive(&req.body, id) {
                drop(state);
                if let Some(code) = self.receive_catalog(id, &req.body).await {
                    return Some(reply(code, ""));
                }
                if let Some(code) = self.receive_alarm_or_position(id, &req.body).await {
                    return Some(reply(code, ""));
                }
                if let Some(code) = self.receive_info_or_status(id, &req.body).await {
                    return Some(reply(code, ""));
                }
                if let Some(code) = self.receive_preset_query(id, &req.body).await {
                    return Some(reply(code, ""));
                }
                if let Some(code) = self.receive_record_info(id, &req.body).await {
                    return Some(reply(code, ""));
                }
                if let Some(code) = self.receive_gb2022_response(id, &req.body).await {
                    return Some(reply(code, ""));
                }
                return Some(reply("400 Bad Request", ""));
            }
            let seq = (req.headers["call-id"].to_owned(), req.seq);
            if !reg
                .last_message
                .as_ref()
                .is_some_and(|(c, s)| c == &seq.0 && *s >= seq.1)
            {
                reg.seen = now;
                reg.last_message = Some(seq);
            }
            return Some(reply("200 OK", ""));
        }
        if let Some(last) = self.replies.get(id)
            && last.peer == peer
            && last.until > now
            && last.packet == packet
        {
            return Some(last.reply.clone());
        }
        let (per_dev_pw, default_pw) = {
            let state = self.presence.read().await;
            (
                state.live_passwords.get(id).cloned(),
                state
                    .live_default_password
                    .clone()
                    .filter(|s| !s.trim().is_empty()),
            )
        };
        let dev_flags: Option<(i64,)> =
            match wvp_storage::db::query_as("SELECT gb35114_enabled FROM devices WHERE id=?")
                .bind(id)
                .fetch_optional(&self.db)
                .await
            {
                Ok(r) => r,
                Err(_) => return Some(reply("503 Service Unavailable", "")),
            };
        let (device_exists, gb35114_enabled) = match dev_flags {
            Some((flag,)) => (true, flag),
            None => (false, 0),
        };
        let password = per_dev_pw.or(default_pw.clone());
        let allow_auto_enroll = !device_exists && default_pw.is_some();
        if !device_exists && !allow_auto_enroll {
            tracing::warn!(peer = %peer.addr, device = %id, "sip_register_rejected_unknown_device");
            return Some(reply("403 Forbidden", ""));
        }
        if gb35114_enabled == 0 && password.is_none() {
            tracing::warn!(peer = %peer.addr, device = %id, "sip_register_rejected_no_password");
            return Some(reply("403 Forbidden", ""));
        }
        let contact = req.headers.get("contact").copied().unwrap_or("*");
        let expires = contact
            .split(';')
            .find_map(|s| {
                let t = s.trim();
                t.strip_prefix("expires=")
                    .or_else(|| t.strip_prefix("Expires="))
            })
            .or(req.headers.get("expires").copied())
            .unwrap_or("3600");
        let Ok(ttl) = expires.trim().parse::<u32>() else {
            return Some(reply("400 Bad Request", ""));
        };
        let ttl = ttl.min(3600);
        if (contact != "*" || ttl != 0)
            && let Some(cu) = sip_user(contact)
            && cu != id
        {
            return Some(reply("400 Bad Request", ""));
        }
        let mut gb35114_reply_headers = String::new();
        let valid = if gb35114_enabled != 0 {
            if let (Some(auth_raw), Some(c)) =
                (req.headers.get("authorization").copied(), self.challenges.get(id))
                && c.until > now
                && c.peer.addr.ip() == peer.addr.ip()
            {
                match verify_gb35114_register_auth(
                    &self.db,
                    &self.cfg.platform_id,
                    id,
                    auth_raw,
                    &c.nonce,
                )
                .await
                {
                    Some((sign2, srv_serial)) => {
                        gb35114_reply_headers = format!(
                            "X-GB35114-Sign2: {sign2}\r\nX-GB35114-Server-Serial: {srv_serial}\r\n"
                        );
                        true
                    }
                    None => false,
                }
            } else {
                false
            }
        } else {
            let Some(ref password) = password else {
                return Some(reply("403 Forbidden", ""));
            };
            let auth = req
                .headers
                .get("authorization")
                .and_then(|s| AuthorizationHeader::parse(s).ok());
            match (auth, self.challenges.get(id)) {
                (Some(mut a), Some(c))
                    if c.until > now
                        && c.peer.addr.ip() == peer.addr.ip()
                        && a.nonce == c.nonce
                        && a.realm == self.cfg.realm
                        && a.username == id
                        && a.uri.to_ascii_lowercase().starts_with("sip:")
                        && a.algorithm.to_string().eq_ignore_ascii_case("MD5")
                        && (a.qop.is_none()
                            || (a.qop == Some(digest_auth::Qop::AUTH)
                                && a.cnonce.is_some()
                                && a.nc > 0))
                        && !a.userhash =>
                {
                    let expected = a.response.clone();
                    let digest_uri = a.uri.clone();
                    a.digest(&context(id, password, &digest_uri));
                    bool::from(expected.as_bytes().ct_eq(a.response.as_bytes()))
                }
                _ => false,
            }
        };
        let response = if valid {
            self.challenges.remove(id);
            if allow_auto_enroll {
                let auto_name = format!("国标设备-{}", &id[id.len().saturating_sub(6)..]);
                let _ = wvp_storage::db::query(
                    "INSERT OR IGNORE INTO devices(id,name,source_type) VALUES(?,?,'gb28181')",
                )
                .bind(id)
                .bind(&auto_name)
                .execute(&self.db)
                .await;
                tracing::info!(peer = %peer.addr, device = %id, name = %auto_name, "sip_device_auto_enrolled");
            }
            tracing::info!(peer = %peer.addr, proto = peer.protocol(), device = %id, ttl = ttl, "sip_register_ok");
            let mut state = self.presence.write().await;
            let changed = state
                .devices
                .get(id)
                .and_then(Option::as_ref)
                .is_none_or(|r| r.peer != peer || !r.online(now));
            if changed || ttl == 0 {
                self.catalogs.remove(id);
                state
                    .sync
                    .insert(id.to_owned(), if ttl == 0 { "idle" } else { "queued" });
                if ttl == 0 {
                    state.subscribed.remove(id);
                    state.alarm_subscribed.remove(id);
                    state.position_subscribed.remove(id);
                    state.info_queue.remove(id);
                    state.subscribe_queue.remove(id);
                    state.alarm_subscribe_queue.remove(id);
                    state.position_subscribe_queue.remove(id);
                } else if self.cfg.auto_sync_info {
                    state.info_queue.insert(id.to_owned());
                }
            }
            state.devices.insert(
                id.to_owned(),
                Some(Registration {
                    peer,
                    expires: now + Duration::from_secs(ttl.into()),
                    seen: now,
                    last_message: None,
                }),
            );
            let ev_bus = state.events.clone();
            let dev_sync = state.sync.get(id).copied().unwrap_or("idle");
            drop(state);
            if let Some(bus) = ev_bus {
                bus.publish_device_changed(
                    id,
                    if ttl == 0 { "offline" } else { "register" },
                    Some(if ttl == 0 { "offline" } else { "online" }),
                    Some(peer.protocol()),
                    Some(dev_sync),
                );
            }
            let peer_ver = req
                .headers
                .get("x-gb-ver")
                .or_else(|| req.headers.get("user-agent"))
                .copied();
            let neg_ver = wvp_sip::gb2022::negotiate_gb_version(
                wvp_sip::gb2022::GbVersion::V2022,
                peer_ver,
            );
            let _ = wvp_storage::db::query("UPDATE devices SET gb_version=? WHERE id=?")
                .bind(neg_ver.as_str())
                .bind(id)
                .execute(&self.db)
                .await;
            let mut fields = format!("Expires: {ttl}\r\nDate: {}\r\n", info::date_header());
            if let Some(xv) = neg_ver.x_gb_ver_header() {
                fields.push_str(&format!("X-GB-Ver: {xv}\r\n"));
            }
            if !gb35114_reply_headers.is_empty() {
                fields.push_str(&gb35114_reply_headers);
            }
            if ttl > 0 {
                fields.push_str(&format!(
                    "Contact: {};expires={ttl}\r\n",
                    contact.split(";expires=").next()?
                ))
            }
            reply("200 OK", &fields)
        } else {
            let nonce = format!("{:032x}", rand::random::<u128>());
            let fields = if gb35114_enabled != 0 {
                format!(
                    "WWW-Authenticate: Capability algorithm=\"SM2\", random1=\"{nonce}\"\r\n"
                )
            } else {
                format!(
                    "WWW-Authenticate: Digest realm=\"{}\", nonce=\"{nonce}\", algorithm=MD5\r\n",
                    self.cfg.realm
                )
            };
            prune_expiring(&mut self.challenges, now, MAX_SIP_CHALLENGES, |c| c.until);
            self.challenges.insert(
                id.to_owned(),
                Challenge {
                    nonce,
                    until: now + Duration::from_secs(60),
                    peer,
                },
            );
            tracing::info!(peer = %peer.addr, proto = peer.protocol(), device = %id, has_auth = req.headers.contains_key("authorization"), "sip_register_challenge_401");
            reply("401 Unauthorized", &fields)
        };
        prune_expiring(&mut self.replies, now, MAX_SIP_CACHED_REPLIES, |c| c.until);
        self.replies.insert(
            id.to_owned(),
            Cached {
                packet: packet.to_vec(),
                peer,
                until: now + Duration::from_secs(32),
                reply: response.clone(),
            },
        );
        Some(response)
    }
}
fn context<'a>(id: &'a str, password: &'a str, uri: &'a str) -> AuthContext<'a> {
    let mut ctx = AuthContext::new(id, password, uri);
    ctx.method = HttpMethod("REGISTER".into());
    ctx
}
fn sip_user(field: &str) -> Option<&str> {
    let uri = field.split_once('<').map_or(field, |(_, s)| s);
    let uri = uri.split_once('>').map_or(uri, |(s, _)| s).trim();
    let rest = uri
        .strip_prefix("sip:")
        .or_else(|| uri.strip_prefix("SIP:"))?;
    let before_at = rest.split_once('@')?.0;
    Some(before_at.trim())
}
struct Request<'a> {
    method: &'a str,
    uri: &'a str,
    id: &'a str,
    headers: HashMap<String, &'a str>,
    body: std::borrow::Cow<'a, str>,
    seq: u32,
}
impl<'a> Request<'a> {
    fn parse(packet: &'a [u8]) -> Option<Self> {
        let offset = packet.windows(4).position(|b| b == b"\r\n\r\n")?;
        let head = std::str::from_utf8(&packet[..offset]).ok()?;
        let mut raw = &packet[offset + 4..];
        let mut lines = head.split("\r\n");
        let start_line = lines.next()?.trim();
        let mut parts = start_line.split_whitespace();
        let method = parts.next()?;
        let uri = parts.next()?;
        let version = parts.next()?;
        if !version.eq_ignore_ascii_case("SIP/2.0") || parts.next().is_some() {
            return None;
        }
        if !matches!(method, "REGISTER" | "MESSAGE" | "NOTIFY" | "INVITE" | "ACK") {
            return None;
        }
        let mut headers: HashMap<String, &'a str> = HashMap::new();
        for line in lines {
            if line.is_empty() {
                continue;
            }
            if line.contains(['\r', '\n', '\0']) {
                return None;
            }
            let (name, v) = line.split_once(':')?;
            let key = match name.trim().to_ascii_lowercase().as_str() {
                "v" => "via".to_owned(),
                "f" => "from".to_owned(),
                "t" => "to".to_owned(),
                "i" => "call-id".to_owned(),
                "m" => "contact".to_owned(),
                "l" => "content-length".to_owned(),
                "c" => "content-type".to_owned(),
                other => other.to_owned(),
            };
            let val = v.trim();
            // Reject duplicate security-critical headers; allow multiple Via / Allow / Supported headers (common on Hikvision/proxy paths).
            if headers.contains_key(&key) {
                if matches!(
                    key.as_str(),
                    "from" | "to" | "call-id" | "cseq" | "content-length" | "authorization"
                ) {
                    return None;
                }
                continue;
            }
            headers.insert(key, val);
        }
        // Trim trailing NUL padding common in some IPC UDP stacks; clamp body to declared Content-Length when present.
        while raw.ends_with(b"\0") {
            raw = &raw[..raw.len() - 1];
        }
        if let Some(cl_raw) = headers.get("content-length") {
            let declared = cl_raw.parse::<usize>().ok()?;
            if raw.len() < declared {
                return None;
            }
            if raw.len() > declared {
                raw = &raw[..declared];
            }
        }
        let body = match std::str::from_utf8(raw) {
            Ok(s) => std::borrow::Cow::Borrowed(s),
            Err(_) => {
                encoding_rs::GB18030.decode_without_bom_handling_and_without_replacement(raw)?
            }
        };
        if headers.get("via").is_none_or(|v| v.is_empty())
            || headers.get("call-id").is_none_or(|v| v.is_empty())
        {
            return None;
        }
        let mut cseq_parts = headers.get("cseq")?.split_whitespace();
        let seq = cseq_parts.next()?;
        let m = cseq_parts.next()?;
        let id = sip_user(headers.get("from")?)?;
        if !digits(id, 20)
            || method != m
            || (method == "REGISTER" && sip_user(headers.get("to")?)? != id)
        {
            return None;
        }
        headers.get("to")?;
        Some(Self {
            method,
            uri,
            id,
            headers,
            body,
            seq: seq.parse().ok()?,
        })
    }
    fn response(&self, peer: Peer, code: &str, fields: &str) -> String {
        let h = &self.headers;
        let mut via = h["via"]
            .split(';')
            .filter(|v| *v != "rport" && !v.starts_with("rport=") && !v.starts_with("received="))
            .collect::<Vec<_>>()
            .join(";");
        via.push_str(&format!(";received={}", peer.addr.ip()));
        if h["via"].contains(";rport") {
            via.push_str(&format!(";rport={}", peer.addr.port()))
        }
        let tag = if h["to"].contains(";tag=") {
            ""
        } else {
            ";tag=wvp"
        };
        format!(
            "SIP/2.0 {code}\r\nVia: {via}\r\nFrom: {}\r\nTo: {}{tag}\r\nCall-ID: {}\r\nCSeq: {}\r\n{fields}Content-Length: 0\r\n\r\n",
            h["from"], h["to"], h["call-id"], h["cseq"]
        )
    }
}
fn keepalive(body: &str, id: &str) -> bool {
    let Ok(xml) = roxmltree::Document::parse(body) else {
        return false;
    };
    let root = xml.root_element();
    let field = |name: &str| {
        root.children()
            .find(|n| n.has_tag_name(name))
            .and_then(|n| n.text())
            .map(str::trim)
    };
    root.has_tag_name("Notify")
        && field("CmdType") == Some("Keepalive")
        && field("DeviceID") == Some(id)
        && field("Status") == Some("OK")
}

fn parse_capability_params(auth_raw: &str) -> Option<HashMap<String, String>> {
    let rest = auth_raw.trim().strip_prefix("Capability")?.trim();
    let mut map = HashMap::new();
    for part in rest.split(',') {
        let Some((k, v)) = part.trim().split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim().trim_matches('"').to_owned();
        if !key.is_empty() && !val.is_empty() {
            map.insert(key, val);
        }
    }
    Some(map)
}

async fn verify_gb35114_register_auth(
    db: &DbPool,
    platform_id: &str,
    device_id: &str,
    auth_raw: &str,
    expected_random1: &str,
) -> Option<(String, String)> {
    use wvp_adapter_gb35114::gb35114::{AuthProof, GmCert, verify_and_countersign};
    let params = parse_capability_params(auth_raw)?;
    if !params
        .get("algorithm")
        .is_some_and(|a| a.eq_ignore_ascii_case("SM2"))
    {
        return None;
    }
    let random1 = params.get("random1")?.clone();
    let random2 = params.get("random2")?.clone();
    let sign1 = params.get("sign1")?.clone();
    let serial = params.get("serial").cloned().unwrap_or_default();

    let (ca_json,): (String,) = wvp_storage::db::query_as(
        "SELECT cert_json FROM gm_certificates WHERE role='root_ca' AND status='active' ORDER BY created DESC, id DESC LIMIT 1",
    )
    .fetch_optional(db)
    .await
    .ok()??;
    let (srv_json, srv_priv): (String, String) = wvp_storage::db::query_as(
        "SELECT cert_json,priv_hex FROM gm_certificates WHERE role='platform' AND status='active' ORDER BY created DESC, id DESC LIMIT 1",
    )
    .fetch_optional(db)
    .await
    .ok()??;
    let (dev_json,): (String,) = if serial.is_empty() {
        wvp_storage::db::query_as(
            "SELECT cert_json FROM gm_certificates WHERE role='device' AND device_id=? AND status='active' ORDER BY created DESC, id DESC LIMIT 1",
        )
        .bind(device_id)
        .fetch_optional(db)
        .await
        .ok()??
    } else {
        wvp_storage::db::query_as(
            "SELECT cert_json FROM gm_certificates WHERE role='device' AND device_id=? AND serial=? AND status='active' LIMIT 1",
        )
        .bind(device_id)
        .bind(&serial)
        .fetch_optional(db)
        .await
        .ok()??
    };

    let ca: GmCert = serde_json::from_str(&ca_json).ok()?;
    let srv: GmCert = serde_json::from_str(&srv_json).ok()?;
    let dev: GmCert = serde_json::from_str(&dev_json).ok()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let proof = AuthProof {
        device_id: device_id.to_owned(),
        server_id: platform_id.to_owned(),
        random1,
        random2,
        cert: dev,
        sign1,
    };
    let reply = verify_and_countersign(
        &ca,
        platform_id,
        &srv,
        &srv_priv,
        &proof,
        expected_random1,
        now,
    )
    .ok()?;
    Some((reply.sign2, reply.server_cert.serial))
}

#[cfg(test)]
pub(crate) mod tests;
