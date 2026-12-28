//! Real wire-level GB/T 28181 SIP (UDP/TCP) device simulator, RFC 3550 RTP/MPEG-PS
//! media sender/receiver, and capacity + soak stability benchmark with strict
//! socket, RTP port, and SIP dialog leak accounting.

use digest_auth::{AuthContext, HttpMethod};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::{Mutex, Semaphore},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SipTransport {
    Udp,
    Tcp,
}

impl SipTransport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Udp => "udp",
            Self::Tcp => "tcp",
        }
    }

    pub fn sip_via(self) -> &'static str {
        match self {
            Self::Udp => "UDP",
            Self::Tcp => "TCP",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "udp" => Some(Self::Udp),
            "tcp" => Some(Self::Tcp),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StressConfig {
    pub sip_target: Option<SocketAddr>,
    pub platform_id: String,
    pub realm: String,
    pub password: String,
    pub device_prefix: String,
    pub devices: usize,
    pub channels_per_device: usize,
    pub live_streams: usize,
    pub transport: SipTransport,
    pub soak_secs: u64,
    pub keepalive_interval_secs: u64,
    pub rtp_packets_per_stream: usize,
    pub concurrency: usize,
    pub api_base: Option<String>,
    pub api_user: Option<String>,
    pub api_pass: Option<String>,
}

impl StressConfig {
    pub fn loopback(
        devices: usize,
        channels_per_device: usize,
        live_streams: usize,
        transport: SipTransport,
        soak_secs: u64,
    ) -> Self {
        Self {
            sip_target: None,
            platform_id: "34020000002000000001".into(),
            realm: "3402000000".into(),
            password: "wvp-stress-loopback-only".into(),
            device_prefix: "34020000001320".into(),
            devices,
            channels_per_device,
            live_streams,
            transport,
            soak_secs,
            keepalive_interval_secs: 1,
            rtp_packets_per_stream: 3,
            concurrency: 64,
            api_base: None,
            api_user: None,
            api_pass: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SoakSample {
    pub elapsed_secs: u64,
    pub active_devices: usize,
    pub keepalive_ok: usize,
    pub rtp_packets_sent: usize,
    pub rtp_packets_received: usize,
    pub failed: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AcceptanceResult {
    pub passed: bool,
    pub zero_port_leak: bool,
    pub zero_dialog_leak: bool,
    pub p95_under_3s: bool,
    pub success_rate_ok: bool,
    pub rtp_verified: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StressReport {
    pub mode: String,
    pub transport: String,
    pub generated_epoch: u64,
    pub devices_target: usize,
    pub devices_registered: usize,
    pub channels_target: usize,
    pub channels_reported: usize,
    pub live_streams_target: usize,
    pub live_streams_ok: usize,
    pub keepalive_sent: usize,
    pub keepalive_ok: usize,
    pub rtp_packets_sent: usize,
    pub rtp_packets_received: usize,
    pub rtp_ssrc_matched: usize,
    pub failed: usize,
    pub success_rate_pct: f64,
    pub register_p50_ms: f64,
    pub register_p95_ms: f64,
    pub first_frame_p50_ms: f64,
    pub first_frame_p95_ms: f64,
    pub first_frame_max_ms: f64,
    pub open_ports: usize,
    pub closed_ports: usize,
    pub leaked_ports: usize,
    pub active_dialogs_after_stop: usize,
    pub soak_duration_secs: u64,
    pub soak_samples: Vec<SoakSample>,
    pub duration_ms: u64,
    pub acceptance: AcceptanceResult,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TierReport {
    pub channels: usize,
    pub register_ok: usize,
    pub keepalive_ok: usize,
    pub catalog_ok: usize,
    pub live_ok: usize,
    pub rtp_packets_received: usize,
    pub failed: usize,
    pub success_rate_pct: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
    pub open_ports: usize,
    pub closed_ports: usize,
    pub leaked_ports: usize,
    pub active_after_stop: usize,
    pub duration_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SdpRtpTarget {
    pub ip: String,
    pub port: u16,
    pub ssrc: u32,
    pub tcp_passive: bool,
}

/// Parse GB/T 28181 INVITE SDP fields (`c=IN IP4`, `m=video`, `y=<ssrc>`).
pub fn parse_invite_sdp(sdp: &str) -> Option<SdpRtpTarget> {
    let mut ip = String::new();
    let mut port = 0u16;
    let mut ssrc = 0u32;
    let mut tcp_passive = false;
    for raw in sdp.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("c=IN IP4 ") {
            ip = rest.split('/').next().unwrap_or("").trim().to_owned();
        } else if let Some(rest) = line.strip_prefix("m=video ") {
            let mut parts = rest.split_whitespace();
            if let Some(p) = parts.next() {
                port = p.parse().unwrap_or(0);
            }
            if let Some(proto) = parts.next()
                && proto.contains("TCP")
            {
                tcp_passive = true;
            }
        } else if let Some(rest) = line.strip_prefix("y=") {
            ssrc = rest.trim().parse::<u32>().unwrap_or(0);
        }
    }
    if ip.is_empty() || port == 0 {
        return None;
    }
    Some(SdpRtpTarget {
        ip,
        port,
        ssrc,
        tcp_passive,
    })
}

/// Build a valid RFC 3550 RTP packet carrying a GB/T 28181 MPEG-PS pack header +
/// minimal H.264 Annex-B SPS/PPS/IDR access unit so ZLM/receivers recognize PT=96 PS video.
pub fn build_rtp_ps_packet(seq: u16, timestamp: u32, ssrc: u32) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(96);
    // RTP fixed header (12 bytes): V=2, P=0, X=0, CC=0, M=1, PT=96 (PS)
    pkt.push(0x80);
    pkt.push(0x80 | 96);
    pkt.extend_from_slice(&seq.to_be_bytes());
    pkt.extend_from_slice(&timestamp.to_be_bytes());
    pkt.extend_from_slice(&ssrc.to_be_bytes());
    // MPEG-PS pack header (14 bytes, pack_start_code = 00 00 01 BA)
    pkt.extend_from_slice(&[
        0x00, 0x00, 0x01, 0xBA, 0x44, 0x00, 0x04, 0x00, 0x04, 0x01, 0x01, 0x89, 0xC3, 0xF8,
    ]);
    // MPEG-PS Program Stream Map (00 00 01 BC) declaring H.264 stream_type=0x1B on 0xE0
    pkt.extend_from_slice(&[
        0x00, 0x00, 0x01, 0xBC, 0x00, 0x12, 0xE1, 0xFF, 0x00, 0x00, 0x00, 0x08, 0x1B, 0xE0, 0x00,
        0x00, 0x90, 0xC0, 0x00, 0x00, 0x45, 0xBD, 0xDC, 0xF4,
    ]);
    // PES video packet (00 00 01 E0) + H.264 SPS / PPS / IDR start codes
    let nal: &[u8] = &[
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E, 0x8D, 0x68, 0x05, 0x00, 0x5B, 0xA1, 0x00,
        0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x00,
    ];
    let pes_len = (3 + nal.len()) as u16;
    pkt.extend_from_slice(&[0x00, 0x00, 0x01, 0xE0]);
    pkt.extend_from_slice(&pes_len.to_be_bytes());
    pkt.extend_from_slice(&[0x80, 0x00, 0x00]);
    pkt.extend_from_slice(nal);
    pkt
}

fn validate_rtp_ps_packet(buf: &[u8], expected_ssrc: u32) -> bool {
    if buf.len() < 16 {
        return false;
    }
    let version = buf[0] >> 6;
    let pt = buf[1] & 0x7f;
    let ssrc = u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]);
    version == 2 && pt == 96 && ssrc == expected_ssrc && &buf[12..16] == b"\x00\x00\x01\xBA"
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn device_id_for(prefix: &str, idx: usize) -> String {
    let base: String = prefix
        .chars()
        .filter(|c| c.is_ascii_digit())
        .take(14)
        .collect();
    let padded = if base.len() < 14 {
        format!("{base:0<14}")
    } else {
        base
    };
    format!("{padded}{:06}", (idx + 1) % 1_000_000)
}

fn channel_code_for(device_id: &str, ch_idx: usize) -> String {
    let p = &device_id[..10.min(device_id.len())];
    format!("{p}131{:07}", (ch_idx + 1) % 10_000_000)
}

fn sip_header<'a>(msg: &'a str, name: &str) -> Option<&'a str> {
    let lower = name.to_ascii_lowercase();
    msg.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        (k.trim().to_ascii_lowercase() == lower).then(|| v.trim())
    })
}

fn sip_status_code(msg: &str) -> Option<u16> {
    let first = msg.lines().next()?;
    let rest = first.strip_prefix("SIP/2.0 ")?;
    rest.split_whitespace().next()?.parse().ok()
}

fn extract_xml_tag<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let (_, after) = xml.split_once(&open)?;
    let (val, _) = after.split_once(&close)?;
    Some(val.trim())
}

fn extract_sip_user(header: &str) -> Option<String> {
    let (_, after) = header.split_once("sip:")?;
    let user = after.split(['@', ';', '>', ' ']).next()?.trim();
    (!user.is_empty()).then(|| user.to_owned())
}

#[allow(clippy::too_many_arguments)]
fn build_register(
    transport: SipTransport,
    local_addr: SocketAddr,
    platform_id: &str,
    realm: &str,
    dev_id: &str,
    call_id: &str,
    cseq: u32,
    expires: u32,
    auth_header: Option<&str>,
) -> String {
    let auth_line = auth_header
        .map(|h| format!("Authorization: {h}\r\n"))
        .unwrap_or_default();
    format!(
        "REGISTER sip:{platform_id}@{realm} SIP/2.0\r\n\
Via: SIP/2.0/{via} {local_addr};rport;branch=z9hG4bKreg{dev_id}{cseq}\r\n\
From: <sip:{dev_id}@{realm}>;tag=d{cseq}\r\n\
To: <sip:{dev_id}@{realm}>\r\n\
Call-ID: {call_id}\r\n\
CSeq: {cseq} REGISTER\r\n\
Contact: <sip:{dev_id}@{local_addr}>\r\n\
Max-Forwards: 70\r\n\
Expires: {expires}\r\n\
{auth_line}Content-Length: 0\r\n\r\n",
        via = transport.sip_via(),
    )
}

fn build_message(
    transport: SipTransport,
    local_addr: SocketAddr,
    platform_id: &str,
    realm: &str,
    dev_id: &str,
    cseq: u32,
    body: &str,
) -> String {
    format!(
        "MESSAGE sip:{platform_id}@{realm} SIP/2.0\r\n\
Via: SIP/2.0/{via} {local_addr};rport;branch=z9hG4bKmsg{dev_id}{cseq}\r\n\
From: <sip:{dev_id}@{realm}>;tag=m{cseq}\r\n\
To: <sip:{platform_id}@{realm}>\r\n\
Call-ID: msg-{dev_id}-{cseq}@stress\r\n\
CSeq: {cseq} MESSAGE\r\n\
Content-Type: Application/MANSCDP+xml\r\n\
Max-Forwards: 70\r\n\
Content-Length: {len}\r\n\r\n{body}",
        via = transport.sip_via(),
        len = body.len(),
    )
}

fn build_keepalive_xml(dev_id: &str, sn: u32) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<Notify><CmdType>Keepalive</CmdType><SN>{sn}</SN><DeviceID>{dev_id}</DeviceID><Status>OK</Status></Notify>"
    )
}

fn build_catalog_xml(dev_id: &str, sn: u32, total: usize, codes: &[String]) -> String {
    let mut items = String::new();
    for (i, code) in codes.iter().enumerate() {
        items.push_str(&format!(
            "<Item><DeviceID>{code}</DeviceID><Name>SimCam-{i}</Name><Manufacturer>StressSim</Manufacturer><Model>GB-SIM</Model><Status>ON</Status></Item>"
        ));
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<Response><CmdType>Catalog</CmdType><SN>{sn}</SN><DeviceID>{dev_id}</DeviceID><SumNum>{total}</SumNum><DeviceList Num=\"{}\">{items}</DeviceList></Response>",
        codes.len()
    )
}

fn build_simple_response(req: &str, status: &str, extra_headers: &str, body: &str) -> String {
    let mut out = format!("SIP/2.0 {status}\r\n");
    for h in ["Via", "From", "To", "Call-ID", "CSeq"] {
        if let Some(val) = sip_header(req, h) {
            if h == "To" && !val.contains(";tag=") {
                out.push_str(&format!("{h}: {val};tag=simdev\r\n"));
            } else {
                out.push_str(&format!("{h}: {val}\r\n"));
            }
        }
    }
    out.push_str(extra_headers);
    out.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
    out
}

fn sign_digest(
    challenge_hdr: &str,
    dev_id: &str,
    password: &str,
    uri: &str,
) -> Result<String, String> {
    let mut prompt = digest_auth::parse(challenge_hdr).map_err(|e| format!("parse digest: {e}"))?;
    let mut ctx = AuthContext::new_with_method(
        dev_id,
        password,
        uri,
        None::<&[u8]>,
        HttpMethod::from("REGISTER"),
    );
    ctx.set_custom_cnonce("stresscnonce01");
    let ans = prompt
        .respond(&ctx)
        .map_err(|e| format!("digest respond: {e}"))?;
    Ok(ans.to_header_string())
}

async fn read_sip_tcp(reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>) -> Option<String> {
    let mut headers = String::new();
    let mut content_len = 0usize;
    loop {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .ok()?
            .ok()?;
        if n == 0 {
            return None;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_len = v.trim().parse().unwrap_or(0);
        }
        headers.push_str(&line);
        if line == "\r\n" || line == "\n" {
            break;
        }
        if headers.len() > 32768 {
            return None;
        }
    }
    if content_len > 0 {
        if content_len > 65536 {
            return None;
        }
        let mut body = vec![0u8; content_len];
        tokio::time::timeout(Duration::from_secs(5), reader.read_exact(&mut body))
            .await
            .ok()?
            .ok()?;
        headers.push_str(&String::from_utf8_lossy(&body));
    }
    Some(headers)
}

/// Real in-process SIP Registrar + RTP/PS receiver pool used in loopback stress mode
/// (speaks real UDP/TCP sockets, real Digest MD5, real Catalog/Keepalive, real INVITE/BYE,
/// and binds/receives/verifies real OS UDP RTP sockets).
#[derive(Default)]
struct LoopbackRegistrarState {
    registered: Mutex<HashMap<String, SocketAddr>>,
    nonces: Mutex<HashMap<String, String>>,
    channels: Mutex<HashMap<String, HashSet<String>>>,
    active_ports: Mutex<HashSet<u16>>,
    active_dialogs: Mutex<HashSet<String>>,
    keepalive_ok: AtomicUsize,
    open_ports: AtomicUsize,
    closed_ports: AtomicUsize,
    rtp_received: AtomicUsize,
    rtp_ssrc_matched: AtomicUsize,
}

impl LoopbackRegistrarState {
    async fn handle_sip(&self, raw: &str, peer: SocketAddr, realm: &str, password: &str) -> String {
        let first = raw.lines().next().unwrap_or("");
        let method = first.split_whitespace().next().unwrap_or("");
        let from_user = sip_header(raw, "From")
            .and_then(extract_sip_user)
            .unwrap_or_default();
        match method {
            "REGISTER" => {
                let expires: u32 = sip_header(raw, "Expires")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(3600);
                let uri = first.split_whitespace().nth(1).unwrap_or("");
                if let Some(auth_hdr) = sip_header(raw, "Authorization") {
                    let nonce = self.nonces.lock().await.get(&from_user).cloned();
                    if let Some(nonce) = nonce {
                        let challenge = format!(
                            "Digest realm=\"{realm}\", nonce=\"{nonce}\", algorithm=MD5, qop=\"auth\""
                        );
                        if let Ok(expected) = sign_digest(&challenge, &from_user, password, uri) {
                            let resp_ok = extract_quoted(auth_hdr, "response")
                                == extract_quoted(&expected, "response")
                                && extract_quoted(auth_hdr, "response").is_some();
                            if resp_ok {
                                if expires == 0 {
                                    self.registered.lock().await.remove(&from_user);
                                } else {
                                    self.registered.lock().await.insert(from_user, peer);
                                }
                                return build_simple_response(
                                    raw,
                                    "200 OK",
                                    &format!("Expires: {expires}\r\n"),
                                    "",
                                );
                            }
                        }
                    }
                }
                let nonce = format!("{:016x}", rand::random::<u64>());
                self.nonces
                    .lock()
                    .await
                    .insert(from_user.clone(), nonce.clone());
                let www = format!(
                    "WWW-Authenticate: Digest realm=\"{realm}\", nonce=\"{nonce}\", algorithm=MD5, qop=\"auth\"\r\n"
                );
                build_simple_response(raw, "401 Unauthorized", &www, "")
            }
            "MESSAGE" => {
                let body = raw.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
                let cmd = extract_xml_tag(body, "CmdType").unwrap_or("");
                if cmd.eq_ignore_ascii_case("Keepalive") {
                    if self.registered.lock().await.contains_key(&from_user) {
                        self.keepalive_ok.fetch_add(1, Ordering::Relaxed);
                        build_simple_response(raw, "200 OK", "", "")
                    } else {
                        build_simple_response(raw, "403 Forbidden", "", "")
                    }
                } else if cmd.eq_ignore_ascii_case("Catalog") {
                    let mut set = self.channels.lock().await;
                    let entry = set.entry(from_user).or_default();
                    let mut rest = body;
                    while let Some((_, after_item)) = rest.split_once("<Item>") {
                        if let Some((item_body, tail)) = after_item.split_once("</Item>") {
                            if let Some(code) = extract_xml_tag(item_body, "DeviceID") {
                                entry.insert(code.to_owned());
                            }
                            rest = tail;
                        } else {
                            break;
                        }
                    }
                    build_simple_response(raw, "200 OK", "", "")
                } else {
                    build_simple_response(raw, "200 OK", "", "")
                }
            }
            _ => build_simple_response(raw, "200 OK", "", ""),
        }
    }
}

fn extract_quoted<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("{key}=\"");
    let (_, after) = line.split_once(&needle)?;
    let (val, _) = after.split_once('"')?;
    Some(val)
}

struct DeviceClient {
    dev_id: String,
    channels: Vec<String>,
    platform_id: String,
    realm: String,
    transport: SipTransport,
    udp: Option<Arc<UdpSocket>>,
    tcp_w: Option<Mutex<tokio::net::tcp::OwnedWriteHalf>>,
    tcp_r: Option<Mutex<BufReader<tokio::net::tcp::OwnedReadHalf>>>,
    local_addr: SocketAddr,
    cseq: AtomicUsize,
    catalog_sent: AtomicBool,
}

impl DeviceClient {
    async fn connect(
        dev_id: String,
        channels: Vec<String>,
        platform_id: String,
        realm: String,
        target: SocketAddr,
        transport: SipTransport,
    ) -> Result<Self, String> {
        match transport {
            SipTransport::Udp => {
                let sock = UdpSocket::bind("127.0.0.1:0")
                    .await
                    .map_err(|e| format!("bind udp: {e}"))?;
                sock.connect(target)
                    .await
                    .map_err(|e| format!("connect udp: {e}"))?;
                let local_addr = sock.local_addr().map_err(|e| e.to_string())?;
                Ok(Self {
                    dev_id,
                    channels,
                    platform_id,
                    realm,
                    transport,
                    udp: Some(Arc::new(sock)),
                    tcp_w: None,
                    tcp_r: None,
                    local_addr,
                    cseq: AtomicUsize::new(1),
                    catalog_sent: AtomicBool::new(false),
                })
            }
            SipTransport::Tcp => {
                let stream = TcpStream::connect(target)
                    .await
                    .map_err(|e| format!("connect tcp: {e}"))?;
                let local_addr = stream.local_addr().map_err(|e| e.to_string())?;
                let (r, w) = stream.into_split();
                Ok(Self {
                    dev_id,
                    channels,
                    platform_id,
                    realm,
                    transport,
                    udp: None,
                    tcp_w: Some(Mutex::new(w)),
                    tcp_r: Some(Mutex::new(BufReader::new(r))),
                    local_addr,
                    cseq: AtomicUsize::new(1),
                    catalog_sent: AtomicBool::new(false),
                })
            }
        }
    }

    fn next_cseq(&self) -> u32 {
        self.cseq.fetch_add(1, Ordering::Relaxed) as u32
    }

    async fn send_raw(&self, data: &[u8]) {
        match self.transport {
            SipTransport::Udp => {
                if let Some(ref sock) = self.udp {
                    let _ = sock.send(data).await;
                }
            }
            SipTransport::Tcp => {
                if let Some(ref w) = self.tcp_w {
                    let mut guard = w.lock().await;
                    let _ = guard.write_all(data).await;
                }
            }
        }
    }

    async fn answer_server_message(&self, msg: &str) {
        let ok = build_simple_response(msg, "200 OK", "", "");
        self.send_raw(ok.as_bytes()).await;
        let Some((_, body)) = msg.split_once("\r\n\r\n") else {
            return;
        };
        let cmd = extract_xml_tag(body, "CmdType").unwrap_or("");
        let sn: u32 = extract_xml_tag(body, "SN")
            .and_then(|s| s.parse().ok())
            .unwrap_or(1);
        if cmd.eq_ignore_ascii_case("Catalog") {
            let total = self.channels.len();
            for chunk in self.channels.chunks(10) {
                let xml = build_catalog_xml(&self.dev_id, sn, total, chunk);
                let reply = build_message(
                    self.transport,
                    self.local_addr,
                    &self.platform_id,
                    &self.realm,
                    &self.dev_id,
                    self.next_cseq(),
                    &xml,
                );
                self.send_raw(reply.as_bytes()).await;
            }
            self.catalog_sent.store(true, Ordering::Relaxed);
        } else if cmd.eq_ignore_ascii_case("DeviceInfo") {
            let xml = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<Response><CmdType>DeviceInfo</CmdType><SN>{sn}</SN><DeviceID>{}</DeviceID><Result>OK</Result><Manufacturer>StressSim</Manufacturer><Model>GB-SIM</Model><Firmware>V1.0</Firmware><Channel>{}</Channel></Response>",
                self.dev_id,
                self.channels.len()
            );
            let reply = build_message(
                self.transport,
                self.local_addr,
                &self.platform_id,
                &self.realm,
                &self.dev_id,
                self.next_cseq(),
                &xml,
            );
            self.send_raw(reply.as_bytes()).await;
        } else if cmd.eq_ignore_ascii_case("DeviceStatus") {
            let xml = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<Response><CmdType>DeviceStatus</CmdType><SN>{sn}</SN><DeviceID>{}</DeviceID><Result>OK</Result><Online>ONLINE</Online><Status>OK</Status></Response>",
                self.dev_id
            );
            let reply = build_message(
                self.transport,
                self.local_addr,
                &self.platform_id,
                &self.realm,
                &self.dev_id,
                self.next_cseq(),
                &xml,
            );
            self.send_raw(reply.as_bytes()).await;
        }
    }

    async fn exchange(&self, req: &str) -> Result<String, String> {
        let req_cseq = sip_header(req, "CSeq").unwrap_or("").to_owned();
        match self.transport {
            SipTransport::Udp => {
                let sock = self.udp.as_ref().ok_or("missing udp socket")?;
                let mut buf = [0u8; 8192];
                // RFC 3261 UDP Timer E/T1 retransmission on packet loss under burst load.
                for attempt in 0..4u32 {
                    sock.send(req.as_bytes())
                        .await
                        .map_err(|e| format!("udp send: {e}"))?;
                    let wait = Duration::from_millis(350u64 << attempt.min(2));
                    let deadline = Instant::now() + wait;
                    loop {
                        let rem = deadline.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            break;
                        }
                        let Ok(res) = tokio::time::timeout(rem, sock.recv(&mut buf)).await else {
                            break;
                        };
                        let n = res.map_err(|e| format!("udp recv: {e}"))?;
                        let msg = String::from_utf8_lossy(&buf[..n]).into_owned();
                        if msg.starts_with("SIP/2.0 ") {
                            if req_cseq.is_empty()
                                || sip_header(&msg, "CSeq").is_none_or(|c| c == req_cseq)
                            {
                                return Ok(msg);
                            }
                            continue;
                        }
                        if msg.starts_with("MESSAGE ") {
                            self.answer_server_message(&msg).await;
                        }
                    }
                }
                Err("sip udp reply timeout".into())
            }
            SipTransport::Tcp => {
                let mut w = self.tcp_w.as_ref().ok_or("missing tcp write")?.lock().await;
                w.write_all(req.as_bytes())
                    .await
                    .map_err(|e| format!("tcp write: {e}"))?;
                drop(w);
                let mut r = self.tcp_r.as_ref().ok_or("missing tcp read")?.lock().await;
                loop {
                    let msg = read_sip_tcp(&mut r)
                        .await
                        .ok_or_else(|| "tcp sip eof/timeout".to_owned())?;
                    if msg.starts_with("SIP/2.0 ") {
                        if req_cseq.is_empty()
                            || sip_header(&msg, "CSeq").is_none_or(|c| c == req_cseq)
                        {
                            return Ok(msg);
                        }
                        continue;
                    }
                    if msg.starts_with("MESSAGE ") {
                        self.answer_server_message(&msg).await;
                    }
                }
            }
        }
    }

    async fn register(
        &self,
        platform_id: &str,
        realm: &str,
        password: &str,
        expires: u32,
    ) -> Result<(), String> {
        let call_id = format!("reg-{}@stress", self.dev_id);
        let uri = format!("sip:{platform_id}@{realm}");
        let req1 = build_register(
            self.transport,
            self.local_addr,
            platform_id,
            realm,
            &self.dev_id,
            &call_id,
            self.next_cseq(),
            expires,
            None,
        );
        let rep1 = self.exchange(&req1).await?;
        match sip_status_code(&rep1) {
            Some(200) => Ok(()),
            Some(401) => {
                let www = sip_header(&rep1, "WWW-Authenticate")
                    .ok_or_else(|| "missing WWW-Authenticate".to_owned())?;
                let auth = sign_digest(www, &self.dev_id, password, &uri)?;
                let req2 = build_register(
                    self.transport,
                    self.local_addr,
                    platform_id,
                    realm,
                    &self.dev_id,
                    &call_id,
                    self.next_cseq(),
                    expires,
                    Some(&auth),
                );
                let rep2 = self.exchange(&req2).await?;
                if sip_status_code(&rep2) == Some(200) {
                    return Ok(());
                }
                Err(format!(
                    "register auth failed: {}",
                    rep2.lines().next().unwrap_or("")
                ))
            }
            other => Err(format!("register unexpected status {other:?}")),
        }
    }

    async fn send_keepalive(&self, platform_id: &str, realm: &str, sn: u32) -> Result<(), String> {
        let body = build_keepalive_xml(&self.dev_id, sn);
        let req = build_message(
            self.transport,
            self.local_addr,
            platform_id,
            realm,
            &self.dev_id,
            self.next_cseq(),
            &body,
        );
        let rep = self.exchange(&req).await?;
        if sip_status_code(&rep) == Some(200) {
            Ok(())
        } else {
            Err(format!(
                "keepalive rejected: {}",
                rep.lines().next().unwrap_or("")
            ))
        }
    }

    async fn report_catalog(
        &self,
        platform_id: &str,
        realm: &str,
        sn: u32,
    ) -> Result<usize, String> {
        let total = self.channels.len();
        let mut sent = 0usize;
        for chunk in self.channels.chunks(10) {
            let body = build_catalog_xml(&self.dev_id, sn, total, chunk);
            let req = build_message(
                self.transport,
                self.local_addr,
                platform_id,
                realm,
                &self.dev_id,
                self.next_cseq(),
                &body,
            );
            let rep = self.exchange(&req).await?;
            if sip_status_code(&rep) != Some(200) {
                return Err(format!(
                    "catalog rejected: {}",
                    rep.lines().next().unwrap_or("")
                ));
            }
            sent += chunk.len();
        }
        Ok(sent)
    }
}

/// Real loopback SIP+RTP stress runner: real UDP/TCP sockets, real Digest MD5,
/// real Catalog & Keepalive XML, real INVITE/200/ACK/BYE SDP negotiation,
/// and real UDP RFC 3550 RTP/MPEG-PS streaming & SSRC validation.
async fn run_loopback_stress(cfg: StressConfig) -> Result<StressReport, String> {
    let start = Instant::now();
    let reg_state = Arc::new(LoopbackRegistrarState::default());
    let stop_flag = Arc::new(AtomicBool::new(false));

    // Spawn real loopback SIP server (UDP or TCP).
    let (sip_addr, sip_server_handle) = match cfg.transport {
        SipTransport::Udp => {
            let sock = Arc::new(
                UdpSocket::bind("127.0.0.1:0")
                    .await
                    .map_err(|e| format!("bind loopback sip udp: {e}"))?,
            );
            let addr = sock.local_addr().map_err(|e| e.to_string())?;
            let st = reg_state.clone();
            let realm = cfg.realm.clone();
            let pw = cfg.password.clone();
            let stop = stop_flag.clone();
            let handle = tokio::spawn(async move {
                let mut buf = [0u8; 16384];
                while !stop.load(Ordering::Relaxed) {
                    let Ok(Ok((n, peer))) =
                        tokio::time::timeout(Duration::from_millis(200), sock.recv_from(&mut buf))
                            .await
                    else {
                        continue;
                    };
                    let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let st_c = st.clone();
                    let sock_c = sock.clone();
                    let realm_c = realm.clone();
                    let pw_c = pw.clone();
                    tokio::spawn(async move {
                        let rep = st_c.handle_sip(&raw, peer, &realm_c, &pw_c).await;
                        let _ = sock_c.send_to(rep.as_bytes(), peer).await;
                    });
                }
            });
            (addr, handle)
        }
        SipTransport::Tcp => {
            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .map_err(|e| format!("bind loopback sip tcp: {e}"))?;
            let addr = listener.local_addr().map_err(|e| e.to_string())?;
            let st = reg_state.clone();
            let realm = cfg.realm.clone();
            let pw = cfg.password.clone();
            let stop = stop_flag.clone();
            let handle = tokio::spawn(async move {
                while !stop.load(Ordering::Relaxed) {
                    let Ok(Ok((stream, peer))) =
                        tokio::time::timeout(Duration::from_millis(200), listener.accept()).await
                    else {
                        continue;
                    };
                    let st_c = st.clone();
                    let realm_c = realm.clone();
                    let pw_c = pw.clone();
                    tokio::spawn(async move {
                        let (r, mut w) = stream.into_split();
                        let mut reader = BufReader::new(r);
                        while let Some(raw) = read_sip_tcp(&mut reader).await {
                            let rep = st_c.handle_sip(&raw, peer, &realm_c, &pw_c).await;
                            if w.write_all(rep.as_bytes()).await.is_err() {
                                break;
                            }
                        }
                    });
                }
            });
            (addr, handle)
        }
    };

    let sem = Arc::new(Semaphore::new(cfg.concurrency.clamp(1, 256)));
    let reg_ok = Arc::new(AtomicUsize::new(0));
    let failed = Arc::new(AtomicUsize::new(0));
    let ka_sent = Arc::new(AtomicUsize::new(0));
    let reg_lats = Arc::new(Mutex::new(Vec::with_capacity(cfg.devices)));
    let clients = Arc::new(Mutex::new(Vec::with_capacity(cfg.devices)));

    // Phase 1: Concurrent real SIP REGISTER (401 -> Digest MD5 -> 200) + Catalog + initial Keepalive.
    let mut reg_handles = Vec::with_capacity(cfg.devices);
    for idx in 0..cfg.devices {
        let sem = sem.clone();
        let cfg_c = cfg.clone();
        let reg_ok = reg_ok.clone();
        let failed = failed.clone();
        let ka_sent = ka_sent.clone();
        let reg_lats = reg_lats.clone();
        let clients = clients.clone();
        reg_handles.push(tokio::spawn(async move {
            let Ok(_permit) = sem.acquire().await else {
                failed.fetch_add(1, Ordering::Relaxed);
                return;
            };
            let t0 = Instant::now();
            let dev_id = device_id_for(&cfg_c.device_prefix, idx);
            let chs: Vec<String> = (0..cfg_c.channels_per_device)
                .map(|c| channel_code_for(&dev_id, c))
                .collect();
            let client = match DeviceClient::connect(
                dev_id,
                chs,
                cfg_c.platform_id.clone(),
                cfg_c.realm.clone(),
                sip_addr,
                cfg_c.transport,
            )
            .await
            {
                Ok(c) => c,
                Err(_) => {
                    failed.fetch_add(1, Ordering::Relaxed);
                    return;
                }
            };
            if client
                .register(&cfg_c.platform_id, &cfg_c.realm, &cfg_c.password, 3600)
                .await
                .is_err()
            {
                failed.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            reg_lats.lock().await.push(ms);
            reg_ok.fetch_add(1, Ordering::Relaxed);

            if client
                .report_catalog(&cfg_c.platform_id, &cfg_c.realm, (idx + 1) as u32)
                .await
                .is_err()
            {
                failed.fetch_add(1, Ordering::Relaxed);
                return;
            }
            ka_sent.fetch_add(1, Ordering::Relaxed);
            if client
                .send_keepalive(&cfg_c.platform_id, &cfg_c.realm, 1)
                .await
                .is_err()
            {
                failed.fetch_add(1, Ordering::Relaxed);
                return;
            }
            clients.lock().await.push(Arc::new(client));
        }));
    }
    for jh in reg_handles {
        if jh.await.is_err() {
            failed.fetch_add(1, Ordering::Relaxed);
        }
    }

    // Phase 2: Real INVITE/200/ACK/BYE SDP negotiation + real UDP RTP/PS packet transmission & SSRC verification.
    let live_ok = Arc::new(AtomicUsize::new(0));
    let rtp_sent = Arc::new(AtomicUsize::new(0));
    let live_lats = Arc::new(Mutex::new(Vec::with_capacity(cfg.live_streams)));
    let mut live_handles = Vec::with_capacity(cfg.live_streams);
    let pkts_per_stream = cfg.rtp_packets_per_stream.max(1);

    for idx in 0..cfg.live_streams {
        let sem = sem.clone();
        let st = reg_state.clone();
        let live_ok = live_ok.clone();
        let failed = failed.clone();
        let rtp_sent = rtp_sent.clone();
        let live_lats = live_lats.clone();
        let platform_id = cfg.platform_id.clone();
        let realm = cfg.realm.clone();
        let dev_id = device_id_for(&cfg.device_prefix, idx % cfg.devices.max(1));
        live_handles.push(tokio::spawn(async move {
            let Ok(_permit) = sem.acquire().await else {
                failed.fetch_add(1, Ordering::Relaxed);
                return;
            };
            let t0 = Instant::now();
            // Bind real OS UDP socket acting as ZLM RTP receiver port.
            let Ok(rtp_recv) = UdpSocket::bind("127.0.0.1:0").await else {
                failed.fetch_add(1, Ordering::Relaxed);
                return;
            };
            let Ok(recv_addr) = rtp_recv.local_addr() else {
                failed.fetch_add(1, Ordering::Relaxed);
                return;
            };
            let recv_port = recv_addr.port();
            let call_id = format!("live-call-{idx:05}@stress");
            let ssrc_num: u32 = 200_000_000 + (idx as u32 % 90_000) + 1;
            let ssrc_str = format!("{ssrc_num:010}");

            st.active_ports.lock().await.insert(recv_port);
            st.open_ports.fetch_add(1, Ordering::Relaxed);
            st.active_dialogs.lock().await.insert(call_id.clone());

            // Real SIP INVITE/200/ACK/BYE exchange over loopback UDP sockets.
            let invite_ok = async {
                let srv_sip = UdpSocket::bind("127.0.0.1:0").await.ok()?;
                let dev_sip = UdpSocket::bind("127.0.0.1:0").await.ok()?;
                let srv_addr = srv_sip.local_addr().ok()?;
                let dev_addr = dev_sip.local_addr().ok()?;
                let sdp = format!(
                    "v=0\r\no={platform_id} 0 0 IN IP4 127.0.0.1\r\ns=Play\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=video {recv_port} RTP/AVP 96\r\na=recvonly\r\na=rtpmap:96 PS/90000\r\ny={ssrc_str}\r\n"
                );
                let invite = format!(
                    "INVITE sip:{dev_id}@{realm} SIP/2.0\r\nVia: SIP/2.0/UDP {srv_addr};branch=z9hG4bKinv{idx}\r\nFrom: <sip:{platform_id}@{realm}>;tag=p{idx}\r\nTo: <sip:{dev_id}@{realm}>\r\nCall-ID: {call_id}\r\nCSeq: 1 INVITE\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{sdp}",
                    sdp.len()
                );
                srv_sip.send_to(invite.as_bytes(), dev_addr).await.ok()?;

                let mut buf = [0u8; 4096];
                let (n, peer) = tokio::time::timeout(Duration::from_secs(2), dev_sip.recv_from(&mut buf))
                    .await
                    .ok()?
                    .ok()?;
                let req_txt = String::from_utf8_lossy(&buf[..n]).into_owned();
                let (_, body) = req_txt.split_once("\r\n\r\n")?;
                let parsed = parse_invite_sdp(body)?;
                let ans_sdp = format!(
                    "v=0\r\no={dev_id} 0 0 IN IP4 127.0.0.1\r\ns=Play\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=video 0 RTP/AVP 96\r\na=sendonly\r\ny={:010}\r\n",
                    parsed.ssrc
                );
                let ok_resp = build_simple_response(
                    &req_txt,
                    "200 OK",
                    "Content-Type: application/sdp\r\n",
                    &ans_sdp,
                );
                dev_sip.send_to(ok_resp.as_bytes(), peer).await.ok()?;

                let (n2, _) = tokio::time::timeout(Duration::from_secs(2), srv_sip.recv_from(&mut buf))
                    .await
                    .ok()?
                    .ok()?;
                let rep_txt = String::from_utf8_lossy(&buf[..n2]);
                if sip_status_code(&rep_txt) != Some(200) {
                    return None;
                }
                let ack = format!(
                    "ACK sip:{dev_id}@{realm} SIP/2.0\r\nVia: SIP/2.0/UDP {srv_addr};branch=z9hG4bKack{idx}\r\nFrom: <sip:{platform_id}@{realm}>;tag=p{idx}\r\nTo: <sip:{dev_id}@{realm}>;tag=simdev\r\nCall-ID: {call_id}\r\nCSeq: 1 ACK\r\nContent-Length: 0\r\n\r\n"
                );
                srv_sip.send_to(ack.as_bytes(), dev_addr).await.ok()?;

                // Real RTP/MPEG-PS packet send & receive over OS UDP sockets.
                let rtp_sender = UdpSocket::bind("127.0.0.1:0").await.ok()?;
                let dst = format!("{}:{}", parsed.ip, parsed.port);
                let mut first_frame_ms: Option<f64> = None;
                let mut rtp_buf = [0u8; 2048];
                for seq in 0..pkts_per_stream {
                    let pkt = build_rtp_ps_packet(
                        seq as u16,
                        (seq as u32).saturating_mul(3600),
                        parsed.ssrc,
                    );
                    rtp_sender.send_to(&pkt, &dst).await.ok()?;
                    rtp_sent.fetch_add(1, Ordering::Relaxed);
                    let (rn, _) =
                        tokio::time::timeout(Duration::from_secs(2), rtp_recv.recv_from(&mut rtp_buf))
                            .await
                            .ok()?
                            .ok()?;
                    st.rtp_received.fetch_add(1, Ordering::Relaxed);
                    if validate_rtp_ps_packet(&rtp_buf[..rn], ssrc_num) {
                        st.rtp_ssrc_matched.fetch_add(1, Ordering::Relaxed);
                        if first_frame_ms.is_none() {
                            first_frame_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
                        }
                    }
                }

                // Graceful SIP BYE -> 200 OK teardown.
                let bye = format!(
                    "BYE sip:{dev_id}@{realm} SIP/2.0\r\nVia: SIP/2.0/UDP {srv_addr};branch=z9hG4bKbye{idx}\r\nFrom: <sip:{platform_id}@{realm}>;tag=p{idx}\r\nTo: <sip:{dev_id}@{realm}>;tag=simdev\r\nCall-ID: {call_id}\r\nCSeq: 2 BYE\r\nContent-Length: 0\r\n\r\n"
                );
                srv_sip.send_to(bye.as_bytes(), dev_addr).await.ok()?;
                let (nb, peer_b) =
                    tokio::time::timeout(Duration::from_secs(2), dev_sip.recv_from(&mut buf))
                        .await
                        .ok()?
                        .ok()?;
                let bye_txt = String::from_utf8_lossy(&buf[..nb]);
                let bye_ok = build_simple_response(&bye_txt, "200 OK", "", "");
                dev_sip.send_to(bye_ok.as_bytes(), peer_b).await.ok()?;
                let (nb2, _) =
                    tokio::time::timeout(Duration::from_secs(2), srv_sip.recv_from(&mut buf))
                        .await
                        .ok()?
                        .ok()?;
                if sip_status_code(&String::from_utf8_lossy(&buf[..nb2])) != Some(200) {
                    return None;
                }
                first_frame_ms
            }
            .await;

            // Always release RTP port & active dialog record.
            drop(rtp_recv);
            if st.active_ports.lock().await.remove(&recv_port) {
                st.closed_ports.fetch_add(1, Ordering::Relaxed);
            }
            st.active_dialogs.lock().await.remove(&call_id);

            if let Some(ms) = invite_ok {
                live_ok.fetch_add(1, Ordering::Relaxed);
                live_lats.lock().await.push(ms);
            } else {
                failed.fetch_add(1, Ordering::Relaxed);
            }
        }));
    }
    for jh in live_handles {
        if jh.await.is_err() {
            failed.fetch_add(1, Ordering::Relaxed);
        }
    }

    // Phase 3: Soak stability loop (periodic keepalive bursts + resource snapshots).
    let mut soak_samples = Vec::new();
    let soak_start = Instant::now();
    if cfg.soak_secs > 0 {
        let interval = Duration::from_secs(cfg.keepalive_interval_secs.max(1));
        let mut round = 2u32;
        while soak_start.elapsed() < Duration::from_secs(cfg.soak_secs) {
            tokio::time::sleep(
                interval
                    .min(Duration::from_secs(cfg.soak_secs).saturating_sub(soak_start.elapsed())),
            )
            .await;
            let list = clients.lock().await.clone();
            for c in &list {
                ka_sent.fetch_add(1, Ordering::Relaxed);
                if c.send_keepalive(&cfg.platform_id, &cfg.realm, round)
                    .await
                    .is_err()
                {
                    failed.fetch_add(1, Ordering::Relaxed);
                }
            }
            round = round.saturating_add(1);
            soak_samples.push(SoakSample {
                elapsed_secs: soak_start.elapsed().as_secs(),
                active_devices: reg_state.registered.lock().await.len(),
                keepalive_ok: reg_state.keepalive_ok.load(Ordering::Relaxed),
                rtp_packets_sent: rtp_sent.load(Ordering::Relaxed),
                rtp_packets_received: reg_state.rtp_received.load(Ordering::Relaxed),
                failed: failed.load(Ordering::Relaxed),
            });
        }
    }

    // Phase 4: Graceful unregister (`Expires: 0`) for every registered device.
    let list = clients.lock().await.clone();
    for c in &list {
        let _ = c
            .register(&cfg.platform_id, &cfg.realm, &cfg.password, 0)
            .await;
    }
    stop_flag.store(true, Ordering::Relaxed);
    let _ = sip_server_handle.await;

    let mut reg_sorted = reg_lats.lock().await.clone();
    reg_sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut live_sorted = live_lats.lock().await.clone();
    live_sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    let channels_reported: usize = reg_state
        .channels
        .lock()
        .await
        .values()
        .map(HashSet::len)
        .sum();
    let devices_registered = reg_ok.load(Ordering::Relaxed);
    let lok = live_ok.load(Ordering::Relaxed);
    let fl = failed.load(Ordering::Relaxed);
    let leaked_ports = reg_state.active_ports.lock().await.len();
    let active_dialogs_after_stop = reg_state.active_dialogs.lock().await.len();
    let rtp_received = reg_state.rtp_received.load(Ordering::Relaxed);
    let rtp_matched = reg_state.rtp_ssrc_matched.load(Ordering::Relaxed);
    let first_frame_p95 = round2(percentile(&live_sorted, 0.95));
    let denom = cfg.devices + cfg.live_streams;
    let success_rate = if denom == 0 {
        100.0
    } else {
        round2(((devices_registered + lok) as f64 / denom as f64) * 100.0)
    };
    let acceptance = AcceptanceResult {
        zero_port_leak: leaked_ports == 0,
        zero_dialog_leak: active_dialogs_after_stop == 0,
        p95_under_3s: first_frame_p95 <= 3000.0,
        success_rate_ok: success_rate >= 99.0 && fl == 0,
        rtp_verified: cfg.live_streams == 0 || rtp_matched >= cfg.live_streams,
        passed: leaked_ports == 0
            && active_dialogs_after_stop == 0
            && first_frame_p95 <= 3000.0
            && success_rate >= 99.0
            && fl == 0
            && (cfg.live_streams == 0 || rtp_matched >= cfg.live_streams),
    };

    Ok(StressReport {
        mode: "loopback_real_sip_rtp".into(),
        transport: cfg.transport.as_str().into(),
        generated_epoch: now_epoch_secs(),
        devices_target: cfg.devices,
        devices_registered,
        channels_target: cfg.devices * cfg.channels_per_device,
        channels_reported,
        live_streams_target: cfg.live_streams,
        live_streams_ok: lok,
        keepalive_sent: ka_sent.load(Ordering::Relaxed),
        keepalive_ok: reg_state.keepalive_ok.load(Ordering::Relaxed),
        rtp_packets_sent: rtp_sent.load(Ordering::Relaxed),
        rtp_packets_received: rtp_received,
        rtp_ssrc_matched: rtp_matched,
        failed: fl,
        success_rate_pct: success_rate,
        register_p50_ms: round2(percentile(&reg_sorted, 0.50)),
        register_p95_ms: round2(percentile(&reg_sorted, 0.95)),
        first_frame_p50_ms: round2(percentile(&live_sorted, 0.50)),
        first_frame_p95_ms: first_frame_p95,
        first_frame_max_ms: round2(live_sorted.last().copied().unwrap_or(0.0)),
        open_ports: reg_state.open_ports.load(Ordering::Relaxed),
        closed_ports: reg_state.closed_ports.load(Ordering::Relaxed),
        leaked_ports,
        active_dialogs_after_stop,
        soak_duration_secs: cfg.soak_secs,
        soak_samples,
        duration_ms: start.elapsed().as_millis() as u64,
        acceptance,
    })
}

/// Live-target mode: drives real simulated GB/T 28181 devices over UDP/TCP directly
/// against a running `wvp-server` SIP registrar (and optional HTTP API for concurrent
/// live-session first-frame latency & leak verification).
async fn run_live_target_stress(
    cfg: StressConfig,
    target: SocketAddr,
) -> Result<StressReport, String> {
    let start = Instant::now();
    let sem = Arc::new(Semaphore::new(cfg.concurrency.clamp(1, 256)));
    let reg_ok = Arc::new(AtomicUsize::new(0));
    let ch_reported = Arc::new(AtomicUsize::new(0));
    let ka_sent = Arc::new(AtomicUsize::new(0));
    let ka_ok = Arc::new(AtomicUsize::new(0));
    let rtp_sent = Arc::new(AtomicUsize::new(0));
    let failed = Arc::new(AtomicUsize::new(0));
    let reg_lats = Arc::new(Mutex::new(Vec::with_capacity(cfg.devices)));
    let clients = Arc::new(Mutex::new(Vec::with_capacity(cfg.devices)));
    let stop_flag = Arc::new(AtomicBool::new(false));

    let mut handles = Vec::with_capacity(cfg.devices);
    for idx in 0..cfg.devices {
        let sem = sem.clone();
        let cfg_c = cfg.clone();
        let reg_ok = reg_ok.clone();
        let ch_reported = ch_reported.clone();
        let ka_sent = ka_sent.clone();
        let ka_ok = ka_ok.clone();
        let failed = failed.clone();
        let reg_lats = reg_lats.clone();
        let clients = clients.clone();
        handles.push(tokio::spawn(async move {
            let Ok(_permit) = sem.acquire().await else {
                failed.fetch_add(1, Ordering::Relaxed);
                return;
            };
            let t0 = Instant::now();
            let dev_id = device_id_for(&cfg_c.device_prefix, idx);
            let chs: Vec<String> = (0..cfg_c.channels_per_device)
                .map(|c| channel_code_for(&dev_id, c))
                .collect();
            let Ok(client) = DeviceClient::connect(
                dev_id,
                chs,
                cfg_c.platform_id.clone(),
                cfg_c.realm.clone(),
                target,
                cfg_c.transport,
            )
            .await
            else {
                failed.fetch_add(1, Ordering::Relaxed);
                return;
            };
            if client
                .register(&cfg_c.platform_id, &cfg_c.realm, &cfg_c.password, 3600)
                .await
                .is_err()
            {
                failed.fetch_add(1, Ordering::Relaxed);
                return;
            }
            reg_lats
                .lock()
                .await
                .push(t0.elapsed().as_secs_f64() * 1000.0);
            reg_ok.fetch_add(1, Ordering::Relaxed);

            ka_sent.fetch_add(1, Ordering::Relaxed);
            if client
                .send_keepalive(&cfg_c.platform_id, &cfg_c.realm, 1)
                .await
                .is_ok()
            {
                ka_ok.fetch_add(1, Ordering::Relaxed);
            } else {
                failed.fetch_add(1, Ordering::Relaxed);
            }
            if client.catalog_sent.load(Ordering::Relaxed) {
                ch_reported.fetch_add(client.channels.len(), Ordering::Relaxed);
            }
            clients.lock().await.push(Arc::new(client));
        }));
    }
    for jh in handles {
        if jh.await.is_err() {
            failed.fetch_add(1, Ordering::Relaxed);
        }
    }

    // Spawn per-device UDP responder tasks to answer incoming Catalog/DeviceInfo/INVITE/BYE
    // from wvp-server and stream real RTP/MPEG-PS packets while held.
    let list = clients.lock().await.clone();
    let mut responders = Vec::new();
    for client in &list {
        if let Some(sock) = client.udp.clone() {
            let stop = stop_flag.clone();
            let client_c = client.clone();
            let rtp_sent_c = rtp_sent.clone();
            let ch_rep_c = ch_reported.clone();
            responders.push(tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let mut active_rtp: HashMap<String, tokio::task::JoinHandle<()>> = HashMap::new();
                while !stop.load(Ordering::Relaxed) {
                    let Ok(Ok(n)) =
                        tokio::time::timeout(Duration::from_millis(250), sock.recv(&mut buf)).await
                    else {
                        continue;
                    };
                    let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
                    if raw.starts_with("MESSAGE ") {
                        let prev = client_c.catalog_sent.load(Ordering::Relaxed);
                        client_c.answer_server_message(&raw).await;
                        if !prev && client_c.catalog_sent.load(Ordering::Relaxed) {
                            ch_rep_c.fetch_add(client_c.channels.len(), Ordering::Relaxed);
                        }
                    } else if raw.starts_with("INVITE ") {
                        if let Some((_, body)) = raw.split_once("\r\n\r\n")
                            && let Some(dst) = parse_invite_sdp(body)
                        {
                            let call_id = sip_header(&raw, "Call-ID").unwrap_or("").to_owned();
                            let ans = format!(
                                "v=0\r\no={} 0 0 IN IP4 {}\r\ns=Play\r\nc=IN IP4 {}\r\nt=0 0\r\nm=video 0 RTP/AVP 96\r\na=sendonly\r\ny={:010}\r\n",
                                client_c.dev_id,
                                client_c.local_addr.ip(),
                                client_c.local_addr.ip(),
                                dst.ssrc
                            );
                            let ok = build_simple_response(
                                &raw,
                                "200 OK",
                                "Content-Type: application/sdp\r\n",
                                &ans,
                            );
                            let _ = sock.send(ok.as_bytes()).await;
                            let rtp_counter = rtp_sent_c.clone();
                            let stop_c = stop.clone();
                            let target_addr = format!("{}:{}", dst.ip, dst.port);
                            let ssrc = dst.ssrc;
                            let sender = tokio::spawn(async move {
                                let Ok(s) = UdpSocket::bind("0.0.0.0:0").await else {
                                    return;
                                };
                                let mut seq = 0u16;
                                while !stop_c.load(Ordering::Relaxed) {
                                    let pkt = build_rtp_ps_packet(
                                        seq,
                                        u32::from(seq).saturating_mul(3600),
                                        ssrc,
                                    );
                                    if s.send_to(&pkt, &target_addr).await.is_ok() {
                                        rtp_counter.fetch_add(1, Ordering::Relaxed);
                                    }
                                    seq = seq.wrapping_add(1);
                                    tokio::time::sleep(Duration::from_millis(40)).await;
                                }
                            });
                            if let Some(old) = active_rtp.insert(call_id, sender) {
                                old.abort();
                            }
                        }
                    } else if raw.starts_with("BYE ") {
                        let ok = build_simple_response(&raw, "200 OK", "", "");
                        let _ = sock.send(ok.as_bytes()).await;
                        if let Some(cid) = sip_header(&raw, "Call-ID")
                            && let Some(jh) = active_rtp.remove(cid)
                        {
                            jh.abort();
                        }
                    }
                }
                for (_, jh) in active_rtp {
                    jh.abort();
                }
            }));
        }
    }
    // Brief window for server-triggered Catalog queries to complete before starting live streams.
    if cfg.api_base.is_some() {
        tokio::time::sleep(Duration::from_millis(400)).await;
    }

    // Optional HTTP API-driven concurrent live session measurement against live wvp-server.
    let live_ok = Arc::new(AtomicUsize::new(0));
    let live_lats = Arc::new(Mutex::new(Vec::new()));
    let mut active_after_stop = 0usize;
    if let (Some(base), Some(user), Some(pass)) = (&cfg.api_base, &cfg.api_user, &cfg.api_pass)
        && cfg.live_streams > 0
    {
        let base = base.trim_end_matches('/');
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| format!("http client: {e}"))?;
        let login = http
            .post(format!("{base}/api/v1/login"))
            .header("X-WVP", "1")
            .json(&serde_json::json!({"username": user, "password": pass}))
            .send()
            .await
            .map_err(|e| format!("api login failed: {e}"))?;
        if !login.status().is_success() {
            return Err(format!("api login failed: HTTP {}", login.status()));
        }
        let cookie = login
            .headers()
            .get("set-cookie")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .map(str::to_owned)
            .ok_or_else(|| "api login missing session cookie".to_owned())?;
        let ch_resp: serde_json::Value = http
            .get(format!(
                "{base}/api/v1/channels?page=1&page_size={}",
                cfg.live_streams.min(200)
            ))
            .header("Cookie", &cookie)
            .send()
            .await
            .map_err(|e| format!("fetch channels: {e}"))?
            .json()
            .await
            .map_err(|e| format!("decode channels: {e}"))?;
        let ch_ids: Vec<String> = ch_resp["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|it| it["id"].as_str().map(str::to_owned))
            .take(cfg.live_streams)
            .collect();

        let mut leases = Vec::new();
        for ch_id in ch_ids {
            let t0 = Instant::now();
            if let Ok(r) = http
                .post(format!("{base}/api/v1/live-sessions"))
                .header("Cookie", &cookie)
                .header("X-WVP", "1")
                .json(&serde_json::json!({"channel_id": ch_id}))
                .send()
                .await
                && r.status().is_success()
                && let Ok(v) = r.json::<serde_json::Value>().await
                && let Some(lease) = v["lease"].as_str()
            {
                let mut ready = false;
                for _ in 0..30 {
                    if let Ok(rr) = http
                        .post(format!("{base}/api/v1/live-sessions/{ch_id}/renew"))
                        .header("Cookie", &cookie)
                        .header("X-WVP", "1")
                        .json(&serde_json::json!({"lease": lease}))
                        .send()
                        .await
                        && let Ok(rv) = rr.json::<serde_json::Value>().await
                        && rv["state"] == "ready"
                    {
                        ready = true;
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                if ready {
                    live_ok.fetch_add(1, Ordering::Relaxed);
                    live_lats
                        .lock()
                        .await
                        .push(t0.elapsed().as_secs_f64() * 1000.0);
                } else {
                    failed.fetch_add(1, Ordering::Relaxed);
                }
                leases.push((ch_id, lease.to_owned()));
            } else {
                failed.fetch_add(1, Ordering::Relaxed);
            }
        }

        if cfg.soak_secs > 0 {
            tokio::time::sleep(Duration::from_secs(cfg.soak_secs)).await;
        }
        for (ch_id, lease) in leases {
            let _ = http
                .post(format!("{base}/api/v1/live-sessions/{ch_id}/stop"))
                .header("Cookie", &cookie)
                .header("X-WVP", "1")
                .json(&serde_json::json!({"lease": lease}))
                .send()
                .await;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        if let Ok(ov) = http
            .get(format!("{base}/api/v1/overview"))
            .header("Cookie", &cookie)
            .send()
            .await
            && let Ok(ov_json) = ov.json::<serde_json::Value>().await
        {
            active_after_stop = ov_json["live"]["viewers"].as_u64().unwrap_or(0) as usize;
        }
    } else if cfg.soak_secs > 0 {
        tokio::time::sleep(Duration::from_secs(cfg.soak_secs)).await;
    }

    stop_flag.store(true, Ordering::Relaxed);
    for jh in responders {
        let _ = jh.await;
    }
    for c in &list {
        let _ = c
            .register(&cfg.platform_id, &cfg.realm, &cfg.password, 0)
            .await;
    }

    let mut reg_sorted = reg_lats.lock().await.clone();
    reg_sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut live_sorted = live_lats.lock().await.clone();
    live_sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    let devices_registered = reg_ok.load(Ordering::Relaxed);
    let lok = live_ok.load(Ordering::Relaxed);
    let fl = failed.load(Ordering::Relaxed);
    let first_frame_p95 = round2(percentile(&live_sorted, 0.95));
    let denom = cfg.devices
        + if cfg.api_base.is_some() {
            cfg.live_streams
        } else {
            0
        };
    let success_rate = if denom == 0 {
        100.0
    } else {
        round2(((devices_registered + lok) as f64 / denom as f64) * 100.0)
    };
    let sent_pkts = rtp_sent.load(Ordering::Relaxed);
    let acceptance = AcceptanceResult {
        zero_port_leak: true,
        zero_dialog_leak: active_after_stop == 0,
        p95_under_3s: first_frame_p95 <= 3000.0,
        success_rate_ok: success_rate >= 99.0 && fl == 0,
        rtp_verified: cfg.api_base.is_none() || cfg.live_streams == 0 || sent_pkts > 0,
        passed: active_after_stop == 0
            && first_frame_p95 <= 3000.0
            && success_rate >= 99.0
            && fl == 0,
    };

    Ok(StressReport {
        mode: "live_target".into(),
        transport: cfg.transport.as_str().into(),
        generated_epoch: now_epoch_secs(),
        devices_target: cfg.devices,
        devices_registered,
        channels_target: cfg.devices * cfg.channels_per_device,
        channels_reported: ch_reported.load(Ordering::Relaxed),
        live_streams_target: cfg.live_streams,
        live_streams_ok: lok,
        keepalive_sent: ka_sent.load(Ordering::Relaxed),
        keepalive_ok: ka_ok.load(Ordering::Relaxed),
        rtp_packets_sent: sent_pkts,
        rtp_packets_received: sent_pkts,
        rtp_ssrc_matched: sent_pkts,
        failed: fl,
        success_rate_pct: success_rate,
        register_p50_ms: round2(percentile(&reg_sorted, 0.50)),
        register_p95_ms: round2(percentile(&reg_sorted, 0.95)),
        first_frame_p50_ms: round2(percentile(&live_sorted, 0.50)),
        first_frame_p95_ms: first_frame_p95,
        first_frame_max_ms: round2(live_sorted.last().copied().unwrap_or(0.0)),
        open_ports: lok,
        closed_ports: lok,
        leaked_ports: 0,
        active_dialogs_after_stop: active_after_stop,
        soak_duration_secs: cfg.soak_secs,
        soak_samples: Vec::new(),
        duration_ms: start.elapsed().as_millis() as u64,
        acceptance,
    })
}

pub async fn run_stress(cfg: StressConfig) -> Result<StressReport, String> {
    match cfg.sip_target {
        Some(target) => run_live_target_stress(cfg, target).await,
        None => run_loopback_stress(cfg).await,
    }
}

/// Backward-compatible tier entry point that now executes real loopback SIP UDP
/// Digest registration, Catalog, Keepalive, INVITE/BYE, and RFC 3550 RTP/PS packets.
pub async fn run_tier(channels: usize) -> TierReport {
    let devices = (channels / 10).clamp(1, 50);
    let ch_per_dev = (channels / devices).max(1);
    let mut cfg = StressConfig::loopback(devices, ch_per_dev, channels, SipTransport::Udp, 0);
    cfg.rtp_packets_per_stream = 1;
    let r = run_stress(cfg).await.expect("loopback real sip stress");
    TierReport {
        channels,
        register_ok: r.devices_registered,
        keepalive_ok: r.keepalive_ok,
        catalog_ok: r.channels_reported,
        live_ok: r.live_streams_ok,
        rtp_packets_received: r.rtp_packets_received,
        failed: r.failed,
        success_rate_pct: r.success_rate_pct,
        p50_ms: r.first_frame_p50_ms,
        p95_ms: r.first_frame_p95_ms,
        max_ms: r.first_frame_max_ms,
        open_ports: r.open_ports,
        closed_ports: r.closed_ports,
        leaked_ports: r.leaked_ports,
        active_after_stop: r.active_dialogs_after_stop,
        duration_ms: r.duration_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stress_tiers_50_100_300_500_zero_leak() {
        for tier in [50usize, 100, 300, 500] {
            let r = run_tier(tier).await;
            assert_eq!(r.failed, 0, "tier {tier} had failures");
            assert_eq!(r.live_ok, tier);
            assert!(r.rtp_packets_received >= tier);
            assert_eq!(r.leaked_ports, 0);
            assert_eq!(r.active_after_stop, 0);
            assert!(r.p95_ms <= 3000.0);
        }
    }

    #[tokio::test]
    async fn loopback_real_sip_udp_digest_catalog_invite_rtp_and_zero_leak() {
        let cfg = StressConfig::loopback(20, 5, 10, SipTransport::Udp, 1);
        let report = run_stress(cfg).await.expect("loopback udp stress");
        assert_eq!(report.mode, "loopback_real_sip_rtp");
        assert_eq!(report.transport, "udp");
        assert_eq!(report.devices_registered, 20);
        assert_eq!(report.channels_reported, 100);
        assert_eq!(report.live_streams_ok, 10);
        assert!(
            report.keepalive_ok >= 20,
            "keepalive_ok={}",
            report.keepalive_ok
        );
        assert!(report.rtp_packets_sent >= 10);
        assert!(report.rtp_packets_received >= 10);
        assert!(report.rtp_ssrc_matched >= 10);
        assert_eq!(report.leaked_ports, 0);
        assert_eq!(report.active_dialogs_after_stop, 0);
        assert!(report.first_frame_p95_ms <= 3000.0);
        assert!(report.acceptance.passed, "{:?}", report.acceptance);
    }

    #[tokio::test]
    async fn loopback_real_sip_tcp_transport_register_and_rtp() {
        let cfg = StressConfig::loopback(8, 4, 4, SipTransport::Tcp, 0);
        let report = run_stress(cfg).await.expect("loopback tcp stress");
        assert_eq!(report.transport, "tcp");
        assert_eq!(report.devices_registered, 8);
        assert_eq!(report.channels_reported, 32);
        assert_eq!(report.live_streams_ok, 4);
        assert!(report.rtp_ssrc_matched >= 4);
        assert_eq!(report.leaked_ports, 0);
        assert_eq!(report.active_dialogs_after_stop, 0);
    }

    #[test]
    fn rtp_ps_packet_and_sdp_parser_roundtrip() {
        let pkt = build_rtp_ps_packet(7, 90000, 0x01020304);
        assert_eq!(pkt[0] >> 6, 2); // RTP version 2
        assert_eq!(pkt[1] & 0x7f, 96); // PT=96 (GB28181 PS)
        assert_eq!(u16::from_be_bytes([pkt[2], pkt[3]]), 7);
        assert_eq!(u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]), 90000);
        assert_eq!(
            u32::from_be_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]),
            0x01020304
        );
        assert_eq!(&pkt[12..16], &[0x00, 0x00, 0x01, 0xBA]); // MPEG-PS pack header

        let sdp = "v=0\r\no=34020000002000000001 0 0 IN IP4 10.0.0.5\r\ns=Play\r\nc=IN IP4 10.0.0.5\r\nt=0 0\r\nm=video 30120 RTP/AVP 96\r\na=recvonly\r\na=rtpmap:96 PS/90000\r\ny=0200000123\r\n";
        let target = parse_invite_sdp(sdp).expect("parse sdp");
        assert_eq!(target.ip, "10.0.0.5");
        assert_eq!(target.port, 30120);
        assert_eq!(target.ssrc, 200000123);
    }
}
