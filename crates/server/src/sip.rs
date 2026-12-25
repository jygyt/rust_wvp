//! Direct GB/T 28181 endpoints. One event loop owns SIP transactions.
mod alarm;
mod catalog;
mod dialog;
mod info;
pub mod ptz;
pub mod record;
pub mod settings;
pub mod talk;
pub use dialog::{Dialog, Snapshot as DialogSnapshot};
mod transport;
use digest_auth::{AuthContext, AuthorizationHeader, HttpMethod};
use serde::Deserialize;
use sqlx::SqlitePool;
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

fn redact_quoted_param(line: &str, key: &str) -> String {
    let lower = line.to_ascii_lowercase();
    let needle = format!("{key}=\"");
    let mut out = String::with_capacity(line.len());
    let mut cursor = 0;
    while let Some(pos) = lower[cursor..].find(&needle) {
        let start = cursor + pos + needle.len();
        out.push_str(&line[cursor..start]);
        if let Some(end_rel) = line[start..].find('"') {
            out.push_str("[REDACTED]\"");
            cursor = start + end_rel + 1;
        } else {
            out.push_str("[REDACTED]");
            return out;
        }
    }
    out.push_str(&line[cursor..]);
    out
}

fn redact_xml_tag(body: &str, tag: &str) -> String {
    let lower = body.to_ascii_lowercase();
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = String::with_capacity(body.len());
    let mut cursor = 0;
    while let Some(pos) = lower[cursor..].find(&open) {
        let content_start = cursor + pos + open.len();
        out.push_str(&body[cursor..content_start]);
        if let Some(end_rel) = lower[content_start..].find(&close) {
            out.push_str("[REDACTED]");
            out.push_str(&body[content_start + end_rel..content_start + end_rel + close.len()]);
            cursor = content_start + end_rel + close.len();
        } else {
            out.push_str("[REDACTED]");
            return out;
        }
    }
    out.push_str(&body[cursor..]);
    out
}

pub fn sanitize_sip(raw: &str) -> String {
    let (head, body) = match raw.split_once("\r\n\r\n") {
        Some((h, b)) => (h, Some(b)),
        None => match raw.split_once("\n\n") {
            Some((h, b)) => (h, Some(b)),
            None => (raw, None),
        },
    };
    let mut clean_head = Vec::new();
    for line in head.lines() {
        if let Some((name, _)) = line.split_once(':') {
            let lower = name.trim().to_ascii_lowercase();
            if matches!(lower.as_str(), "authorization" | "proxy-authorization" | "cookie" | "set-cookie") {
                clean_head.push(format!("{}: [REDACTED]", name.trim()));
                continue;
            }
            if matches!(lower.as_str(), "www-authenticate" | "proxy-authenticate") {
                let mut masked = redact_quoted_param(line, "nonce");
                masked = redact_quoted_param(&masked, "opaque");
                masked = redact_quoted_param(&masked, "response");
                clean_head.push(masked);
                continue;
            }
        }
        clean_head.push(line.to_owned());
    }
    let mut joined = clean_head.join("\r\n");
    if let Some(b) = body {
        let mut clean_body = redact_xml_tag(b, "password");
        clean_body = redact_xml_tag(&clean_body, "secret");
        clean_body = redact_xml_tag(&clean_body, "token");
        joined.push_str("\r\n\r\n");
        joined.push_str(&clean_body);
    }
    if joined.chars().count() > 2048 {
        let truncated: String = joined.chars().take(2048).collect();
        format!("{truncated}\n...[truncated]")
    } else {
        joined
    }
}

fn default_true() -> bool {
    true
}
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Config {
    listen: SocketAddrV4,
    #[serde(default)]
    tcp: bool,
    #[serde(default = "default_true")]
    auto_sync_info: bool,
    platform_id: String,
    realm: String,
    passwords: HashMap<String, String>,
}
fn digits(v: &str, n: usize) -> bool {
    v.len() == n && v.bytes().all(|b| b.is_ascii_digit())
}
impl Config {
    fn validate(&self) -> std::io::Result<()> {
        if !digits(&self.platform_id, 20)
            || !digits(&self.realm, 10)
            || self.listen.port() == 0
            || self.passwords.is_empty()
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
    devices: HashMap<String, Option<Registration>>,
    traces: HashMap<String, VecDeque<TraceEntry>>,
}
impl Presence {
    pub fn listening_info(&self) -> Option<(String, bool)> {
        self.listening.map(|(a, tcp)| (a.to_string(), tcp))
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
            None => "unconfigured",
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
pub async fn start(db: SqlitePool, presence: Shared) -> std::io::Result<()> {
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
struct Cached {
    packet: Vec<u8>,
    peer: Peer,
    until: Instant,
    reply: String,
}
struct Registrar {
    cfg: Config,
    db: SqlitePool,
    presence: Shared,
    outbox: tokio::sync::mpsc::Receiver<(Peer, String)>,
    catalogs: HashMap<String, catalog::Batch>,
    challenges: HashMap<String, Challenge>,
    replies: HashMap<String, Cached>,
}
impl Registrar {
    async fn new(cfg: Config, db: SqlitePool, presence: Shared) -> Self {
        let (sender, outbox) = tokio::sync::mpsc::channel(512);
        {
            let mut state = presence.write().await;
            state.listening = Some((cfg.listen, cfg.tcp));
            state.devices = cfg.passwords.keys().map(|k| (k.clone(), None)).collect();
            state.sender = Some((
                sender,
                cfg.platform_id.clone(),
                cfg.realm.clone(),
                cfg.listen.to_string(),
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
        let req = Request::parse(packet)?;
        if !req.headers["via"].starts_with(&format!("SIP/2.0/{} ", peer.protocol())) {
            return None;
        }
        let id = req.id;
        let now = Instant::now();
        let reply = |code, fields: &str| req.response(peer, code, fields);
        if req.uri.split_once('@')?.0 != format!("sip:{}", self.cfg.platform_id) {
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
        let Some(password) = self.cfg.passwords.get(id) else {
            return Some(reply("403 Forbidden", ""));
        };
        if let Some(last) = self.replies.get(id)
            && last.peer == peer
            && last.until > now
            && last.packet == packet
        {
            return Some(last.reply.clone());
        }
        let known: bool =
            match sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM devices WHERE id=?)")
                .bind(id)
                .fetch_one(&self.db)
                .await
            {
                Ok(b) => b,
                Err(_) => return Some(reply("503 Service Unavailable", "")),
            };
        if !known {
            return Some(reply("403 Forbidden", ""));
        }
        let contact = *req.headers.get("contact")?;
        let expires = contact
            .split(';')
            .find_map(|s| s.trim().strip_prefix("expires="))
            .or(req.headers.get("expires").copied())
            .unwrap_or("3600");
        let Ok(ttl) = expires.parse::<u32>() else {
            return Some(reply("400 Bad Request", ""));
        };
        let ttl = ttl.min(3600);
        if (contact != "*" || ttl != 0) && sip_user(contact) != Some(id) {
            return Some(reply("400 Bad Request", ""));
        }
        let auth = req
            .headers
            .get("authorization")
            .and_then(|s| AuthorizationHeader::parse(s).ok());
        let valid = match (auth, self.challenges.get(id)) {
            (Some(mut a), Some(c))
                if c.until > now
                    && c.peer == peer
                    && a.nonce == c.nonce
                    && a.realm == self.cfg.realm
                    && a.username == id
                    && a.uri == req.uri
                    && a.algorithm.to_string() == "MD5"
                    && a.qop.is_none()
                    && !a.userhash =>
            {
                let expected = a.response.clone();
                a.digest(&context(id, password, req.uri));
                bool::from(expected.as_bytes().ct_eq(a.response.as_bytes()))
            }
            _ => false,
        };
        let response = if valid {
            self.challenges.remove(id);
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
            let mut fields = format!("Expires: {ttl}\r\nDate: {}\r\n", info::date_header());
            if ttl > 0 {
                fields.push_str(&format!(
                    "Contact: {};expires={ttl}\r\n",
                    contact.split(";expires=").next()?
                ))
            }
            reply("200 OK", &fields)
        } else {
            let nonce = format!("{:032x}", rand::random::<u128>());
            let fields = format!(
                "WWW-Authenticate: Digest realm=\"{}\", nonce=\"{nonce}\", algorithm=MD5\r\n",
                self.cfg.realm
            );
            self.challenges.insert(
                id.to_owned(),
                Challenge {
                    nonce,
                    until: now + Duration::from_secs(60),
                    peer,
                },
            );
            reply("401 Unauthorized", &fields)
        };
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
    Some(uri.strip_prefix("sip:")?.split_once('@')?.0)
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
        let raw = &packet[offset + 4..];
        let body = match std::str::from_utf8(raw) {
            Ok(s) => std::borrow::Cow::Borrowed(s),
            Err(_) => {
                encoding_rs::GB18030.decode_without_bom_handling_and_without_replacement(raw)?
            }
        };
        let mut lines = head.split("\r\n");
        let (method, uri) = lines.next()?.strip_suffix(" SIP/2.0")?.split_once(' ')?;
        if !matches!(method, "REGISTER" | "MESSAGE" | "NOTIFY" | "INVITE" | "ACK") {
            return None;
        }
        // Preserve the exact request URI for Digest and the original header values for replies.
        rsip::Request::try_from(packet).ok()?;
        let mut headers = HashMap::new();
        for line in lines {
            if line.contains(['\r', '\n', '\0']) {
                return None;
            }
            let (name, v) = line.split_once(':')?;
            if headers
                .insert(name.trim().to_ascii_lowercase(), v.trim())
                .is_some()
            {
                return None;
            }
        }
        if headers.get("content-length")?.parse::<usize>().ok()? != raw.len()
            || headers.get("via")?.is_empty()
            || headers.get("call-id")?.is_empty()
        {
            return None;
        }
        let (seq, m) = headers.get("cseq")?.split_once(' ')?;
        let id = sip_user(headers.get("from")?)?;
        if !digits(id, 20)
            || method != m.trim()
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

#[cfg(test)]
pub(crate) mod tests;
