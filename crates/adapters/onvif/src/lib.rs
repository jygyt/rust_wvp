//! Pure-Rust ONVIF protocol adapter:
//! - WS-Discovery UDP multicast/unicast probe (`239.255.255.250:3702`)
//! - WS-Security UsernameToken PasswordDigest (`Base64(SHA1(nonce + created + password))`)
//! - SOAP 1.2 client for Device, Media/Media2, PTZ, Imaging, and Recording/Replay services.

use rand::RngCore;
use roxmltree::{Document, Node};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::net::UdpSocket;

pub const WS_DISCOVERY_MULTICAST: &str = "239.255.255.250:3702";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredDevice {
    pub endpoint_uuid: String,
    pub xaddrs: Vec<String>,
    pub scopes: Vec<String>,
    pub name: String,
    pub hardware: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub manufacturer: String,
    pub model: String,
    pub firmware: String,
    pub serial_number: String,
    pub hardware_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub media_xaddr: String,
    pub media2_xaddr: String,
    pub ptz_xaddr: String,
    pub imaging_xaddr: String,
    pub recording_xaddr: String,
    pub replay_xaddr: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaProfile {
    pub token: String,
    pub name: String,
    pub video_source_token: String,
    pub width: u32,
    pub height: u32,
    pub encoding: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnvifPreset {
    pub token: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingSummary {
    pub token: String,
    pub source_name: String,
}

#[derive(Clone, Copy, Debug)]
pub struct UtcDateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl UtcDateTime {
    pub fn from_unix_secs(secs: i64) -> Self {
        let days = secs.div_euclid(86_400);
        let tod = secs.rem_euclid(86_400);
        let hour = (tod / 3600) as u8;
        let minute = ((tod % 3600) / 60) as u8;
        let second = (tod % 60) as u8;
        // Howard Hinnant civil-from-days algorithm
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = (z - era * 146_097) as u64;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let mut y = yoe as i64 + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        if m <= 2 {
            y += 1;
        }
        Self {
            year: y as u16,
            month: m as u8,
            day: d as u8,
            hour,
            minute,
            second,
        }
    }

    pub fn to_unix_secs(self) -> i64 {
        let mut y = i64::from(self.year);
        let m = i64::from(self.month);
        if m <= 2 {
            y -= 1;
        }
        let era = y.div_euclid(400);
        let yoe = (y - era * 400) as u64;
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) as u64 + 2) / 5
            + u64::from(self.day)
            - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146_097 + doe as i64 - 719_468;
        days * 86_400
            + i64::from(self.hour) * 3600
            + i64::from(self.minute) * 60
            + i64::from(self.second)
    }

    pub fn now() -> Self {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        Self::from_unix_secs(secs)
    }

    pub fn now_with_offset(offset_secs: i64) -> Self {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
            .saturating_add(offset_secs);
        Self::from_unix_secs(secs)
    }

    pub fn to_iso_z(self) -> String {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

/// Pure-Rust FIPS 180-4 SHA-1 (used strictly for ONVIF WS-Security PasswordDigest).
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in msg.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC_u32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, h) in [h0, h1, h2, h3, h4].iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&h.to_be_bytes());
    }
    out
}

pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn wsse_password_digest(nonce: &[u8], created: &str, password: &str) -> String {
    let mut buf = Vec::with_capacity(nonce.len() + created.len() + password.len());
    buf.extend_from_slice(nonce);
    buf.extend_from_slice(created.as_bytes());
    buf.extend_from_slice(password.as_bytes());
    base64_encode(&sha1(&buf))
}

fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Pure-Rust RFC 1321 MD5 (used strictly for ONVIF HTTP Digest authentication on 401 challenges).
pub fn md5_hex(data: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20,
        5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    let mut a0: u32 = 0x6745_2301;
    let mut b0: u32 = 0xefcd_ab89;
    let mut c0: u32 = 0x98ba_dcfe;
    let mut d0: u32 = 0x1032_5476;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut m = [0u32; 16];
    for chunk in msg.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            m[i] = u32::from_le_bytes(*word);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = String::with_capacity(32);
    for w in [a0, b0, c0, d0] {
        for byte in w.to_le_bytes() {
            out.push_str(&format!("{byte:02x}"));
        }
    }
    out
}

fn extract_digest_param<'a>(header: &'a str, key: &str) -> Option<&'a str> {
    let rest = header
        .trim()
        .strip_prefix("Digest ")
        .or_else(|| header.trim().strip_prefix("digest "))?;
    for part in rest.split(',') {
        let part = part.trim();
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case(key) {
            return Some(v.trim().trim_matches('"'));
        }
    }
    None
}

pub fn build_http_digest_auth(
    www_authenticate: &str,
    method: &str,
    uri_path: &str,
    username: &str,
    password: &str,
) -> Option<String> {
    let realm = extract_digest_param(www_authenticate, "realm")?;
    let nonce = extract_digest_param(www_authenticate, "nonce")?;
    let qop = extract_digest_param(www_authenticate, "qop");
    let opaque = extract_digest_param(www_authenticate, "opaque");

    let ha1 = md5_hex(format!("{username}:{realm}:{password}").as_bytes());
    let ha2 = md5_hex(format!("{method}:{uri_path}").as_bytes());
    let has_auth_qop = qop.is_some_and(|q| q.split(',').any(|t| t.trim() == "auth"));
    let mut header = if has_auth_qop {
        let nc = "00000001";
        let cnonce = format!("{:016x}", rand::random::<u64>());
        let response = md5_hex(format!("{ha1}:{nonce}:{nc}:{cnonce}:auth:{ha2}").as_bytes());
        format!(
            "Digest username=\"{username}\", realm=\"{realm}\", nonce=\"{nonce}\", uri=\"{uri_path}\", qop=auth, nc={nc}, cnonce=\"{cnonce}\", response=\"{response}\""
        )
    } else {
        let response = md5_hex(format!("{ha1}:{nonce}:{ha2}").as_bytes());
        format!(
            "Digest username=\"{username}\", realm=\"{realm}\", nonce=\"{nonce}\", uri=\"{uri_path}\", response=\"{response}\""
        )
    };
    if let Some(op) = opaque
        && !op.is_empty()
    {
        header.push_str(&format!(", opaque=\"{op}\""));
    }
    Some(header)
}

pub fn parse_soap_fault(xml: &str) -> Option<(String, String)> {
    let doc = Document::parse(xml).ok()?;
    let fault = doc
        .root_element()
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("Fault"))?;
    let subcode = fault
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("Subcode"))
        .and_then(|s| find_descendant_text(s, "Value"))
        .unwrap_or("")
        .to_owned();
    let reason = fault
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("Reason"))
        .and_then(|r| find_descendant_text(r, "Text"))
        .or_else(|| find_descendant_text(fault, "faultstring"))
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect::<String>();
    if subcode.is_empty() && reason.is_empty() {
        None
    } else {
        Some((subcode, reason))
    }
}

pub fn build_wsse_header_at(username: &str, password: &str, dt: UtcDateTime) -> String {
    if username.is_empty() {
        return String::new();
    }
    let mut nonce = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let created = dt.to_iso_z();
    let digest = wsse_password_digest(&nonce, &created, password);
    let nonce_b64 = base64_encode(&nonce);
    format!(
        r#"<s:Header><Security s:mustUnderstand="1" xmlns="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd"><UsernameToken><Username>{}</Username><Password Type="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-username-token-profile-1.0#PasswordDigest">{digest}</Password><Nonce EncodingType="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-soap-message-security-1.0#Base64Binary">{nonce_b64}</Nonce><Created xmlns="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-utility-1.0.xsd">{created}</Created></UsernameToken></Security></s:Header>"#,
        xml_escape(username)
    )
}

pub fn build_wsse_header(username: &str, password: &str) -> String {
    build_wsse_header_at(username, password, UtcDateTime::now())
}

pub fn build_ws_discovery_probe(message_id: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><e:Envelope xmlns:e="http://www.w3.org/2003/05/soap-envelope" xmlns:w="http://schemas.xmlsoap.org/ws/2004/08/addressing" xmlns:d="http://schemas.xmlsoap.org/ws/2005/04/discovery" xmlns:dn="http://www.onvif.org/ver10/network/wsdl"><e:Header><w:MessageID>uuid:{}</w:MessageID><w:To e:mustUnderstand="true">urn:schemas-xmlsoap-org:ws:2005:04:discovery</w:To><w:Action a:mustUnderstand="true" xmlns:a="http://www.w3.org/2003/05/soap-envelope">http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe</w:Action></e:Header><e:Body><d:Probe><d:Types>dn:NetworkVideoTransmitter</d:Types></d:Probe></e:Body></e:Envelope>"#,
        xml_escape(message_id)
    )
}

fn find_descendant_text<'a>(node: Node<'a, '_>, local_name: &str) -> Option<&'a str> {
    node.descendants()
        .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case(local_name))
        .and_then(|n| n.text())
        .map(str::trim)
}

fn find_child_text<'a>(node: Node<'a, '_>, local_name: &str) -> Option<&'a str> {
    node.children()
        .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case(local_name))
        .and_then(|n| n.text())
        .map(str::trim)
}

pub fn parse_probe_match(xml: &str) -> Option<DiscoveredDevice> {
    let doc = Document::parse(xml).ok()?;
    let root = doc.root_element();
    let pm = root
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("ProbeMatch"))?;
    let endpoint_uuid = find_descendant_text(pm, "Address")
        .unwrap_or_default()
        .to_owned();
    let xaddrs: Vec<String> = find_descendant_text(pm, "XAddrs")
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    if xaddrs.is_empty() {
        return None;
    }
    let scopes: Vec<String> = find_descendant_text(pm, "Scopes")
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let mut name = String::new();
    let mut hardware = String::new();
    for s in &scopes {
        if let Some(v) = s.strip_prefix("onvif://www.onvif.org/name/") {
            name = v.replace("%20", " ");
        } else if let Some(v) = s.strip_prefix("onvif://www.onvif.org/hardware/") {
            hardware = v.replace("%20", " ");
        }
    }
    Some(DiscoveredDevice {
        endpoint_uuid,
        xaddrs,
        scopes,
        name,
        hardware,
    })
}

pub async fn discover(
    target: SocketAddr,
    timeout: Duration,
) -> Result<Vec<DiscoveredDevice>, String> {
    let bind_addr: SocketAddr = if target.is_ipv4() {
        "0.0.0.0:0".parse().unwrap()
    } else {
        "[::]:0".parse().unwrap()
    };
    let sock = UdpSocket::bind(bind_addr)
        .await
        .map_err(|e| format!("WS-Discovery UDP bind failed: {e}"))?;
    let msg_id = format!("{:032x}", rand::random::<u128>());
    let probe = build_ws_discovery_probe(&msg_id);
    sock.send_to(probe.as_bytes(), target)
        .await
        .map_err(|e| format!("WS-Discovery UDP send failed: {e}"))?;

    let deadline = tokio::time::Instant::now() + timeout;
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut buf = [0u8; 8192];
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let remain = deadline.saturating_duration_since(now);
        match tokio::time::timeout(remain, sock.recv_from(&mut buf)).await {
            Ok(Ok((n, _))) => {
                if let Ok(text) = std::str::from_utf8(&buf[..n])
                    && let Some(dev) = parse_probe_match(text)
                {
                    let key = if !dev.endpoint_uuid.is_empty() {
                        dev.endpoint_uuid.clone()
                    } else {
                        dev.xaddrs.first().cloned().unwrap_or_default()
                    };
                    if seen.insert(key) {
                        found.push(dev);
                    }
                }
            }
            _ => break,
        }
    }
    Ok(found)
}

pub fn inject_rtsp_credentials(uri: &str, username: &str, password: &str) -> String {
    if username.is_empty() {
        return uri.to_owned();
    }
    let Ok(mut parsed) = reqwest::Url::parse(uri) else {
        return uri.to_owned();
    };
    if parsed.username().is_empty() && parsed.password().is_none() {
        let _ = parsed.set_username(username);
        if !password.is_empty() {
            let _ = parsed.set_password(Some(password));
        }
    }
    parsed.to_string()
}

#[derive(Clone)]
pub struct OnvifClient {
    pub xaddr: String,
    pub username: String,
    pub password: String,
    clock_offset_secs: Arc<AtomicI64>,
    http: reqwest::Client,
}

impl OnvifClient {
    pub fn new(
        xaddr: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(6))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            xaddr: xaddr.into(),
            username: username.into(),
            password: password.into(),
            clock_offset_secs: Arc::new(AtomicI64::new(0)),
            http,
        }
    }

    pub fn clock_offset_secs(&self) -> i64 {
        self.clock_offset_secs.load(Ordering::Relaxed)
    }

    /// Query unauthenticated `GetSystemDateAndTime` and calibrate WS-Security `Created`
    /// clock skew against the camera's UTC clock (required by Hikvision/Dahua ONVIF).
    pub async fn sync_clock(&self) -> Option<i64> {
        let envelope = r#"<?xml version="1.0" encoding="UTF-8"?><s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tds="http://www.onvif.org/ver10/device/wsdl"><s:Body><tds:GetSystemDateAndTime/></s:Body></s:Envelope>"#;
        let resp = self
            .http
            .post(&self.xaddr)
            .header("Content-Type", "application/soap+xml; charset=utf-8")
            .body(envelope)
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let xml = resp.text().await.ok()?;
        let doc = Document::parse(&xml).ok()?;
        let utc = doc
            .root_element()
            .descendants()
            .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("UTCDateTime"))?;
        let dt = UtcDateTime {
            year: find_descendant_text(utc, "Year")?.parse().ok()?,
            month: find_descendant_text(utc, "Month")?.parse().ok()?,
            day: find_descendant_text(utc, "Day")?.parse().ok()?,
            hour: find_descendant_text(utc, "Hour")?.parse().ok()?,
            minute: find_descendant_text(utc, "Minute")?.parse().ok()?,
            second: find_descendant_text(utc, "Second")?.parse().ok()?,
        };
        let local_secs = UtcDateTime::now().to_unix_secs();
        let offset = dt.to_unix_secs().saturating_sub(local_secs);
        self.clock_offset_secs.store(offset, Ordering::Relaxed);
        Some(offset)
    }

    fn build_envelope(&self, body_xml: &str) -> String {
        let dt = UtcDateTime::now_with_offset(self.clock_offset_secs());
        let wsse = build_wsse_header_at(&self.username, &self.password, dt);
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tds="http://www.onvif.org/ver10/device/wsdl" xmlns:trt="http://www.onvif.org/ver10/media/wsdl" xmlns:tr2="http://www.onvif.org/ver20/media/wsdl" xmlns:tptz="http://www.onvif.org/ver20/ptz/wsdl" xmlns:timg="http://www.onvif.org/ver20/imaging/wsdl" xmlns:trc="http://www.onvif.org/ver10/recording/wsdl" xmlns:trp="http://www.onvif.org/ver10/replay/wsdl" xmlns:tt="http://www.onvif.org/ver10/schema">{wsse}<s:Body>{body_xml}</s:Body></s:Envelope>"#
        )
    }

    async fn soap_post(&self, endpoint: &str, body_xml: &str) -> Result<String, String> {
        let target = if endpoint.trim().is_empty() {
            self.xaddr.as_str()
        } else {
            endpoint.trim()
        };
        let envelope = self.build_envelope(body_xml);
        let resp = self
            .http
            .post(target)
            .header("Content-Type", "application/soap+xml; charset=utf-8")
            .body(envelope)
            .send()
            .await
            .map_err(|e| format!("ONVIF SOAP request failed: {e}"))?;
        let mut status = resp.status();
        let www_auth = resp
            .headers()
            .get(reqwest::header::WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let mut text = resp
            .text()
            .await
            .map_err(|e| format!("ONVIF SOAP response read failed: {e}"))?;

        // Automatic single-shot HTTP Digest retry for Hikvision/Dahua devices enforcing HTTP Digest.
        if status.as_u16() == 401
            && !self.username.is_empty()
            && let Some(ref challenge) = www_auth
            && let Ok(parsed_url) = reqwest::Url::parse(target)
        {
            let mut uri_path = parsed_url.path().to_owned();
            if let Some(q) = parsed_url.query() {
                uri_path.push('?');
                uri_path.push_str(q);
            }
            if let Some(auth_header) = build_http_digest_auth(
                challenge,
                "POST",
                &uri_path,
                &self.username,
                &self.password,
            ) {
                let retry_env = self.build_envelope(body_xml);
                let retry = self
                    .http
                    .post(target)
                    .header("Content-Type", "application/soap+xml; charset=utf-8")
                    .header(reqwest::header::AUTHORIZATION, auth_header)
                    .body(retry_env)
                    .send()
                    .await
                    .map_err(|e| format!("ONVIF SOAP digest retry failed: {e}"))?;
                status = retry.status();
                text = retry
                    .text()
                    .await
                    .map_err(|e| format!("ONVIF SOAP digest response read failed: {e}"))?;
            }
        }

        if !status.is_success() {
            if let Some((subcode, reason)) = parse_soap_fault(&text) {
                let detail = if !subcode.is_empty() && !reason.is_empty() {
                    format!("{subcode}: {reason}")
                } else if !reason.is_empty() {
                    reason
                } else {
                    subcode
                };
                return Err(format!("ONVIF HTTP {}: {detail}", status.as_u16()));
            }
            return Err(format!(
                "ONVIF HTTP {}: {}",
                status.as_u16(),
                text.chars().take(160).collect::<String>()
            ));
        }
        if let Some((subcode, reason)) = parse_soap_fault(&text) {
            let detail = if !subcode.is_empty() && !reason.is_empty() {
                format!("{subcode}: {reason}")
            } else {
                format!("{subcode}{reason}")
            };
            return Err(format!("ONVIF SOAP Fault: {detail}"));
        }
        Ok(text)
    }

    pub async fn get_device_information(&self) -> Result<DeviceInfo, String> {
        let xml = self
            .soap_post(&self.xaddr, "<tds:GetDeviceInformation/>")
            .await?;
        let doc = Document::parse(&xml).map_err(|e| format!("Invalid XML: {e}"))?;
        let root = doc.root_element();
        Ok(DeviceInfo {
            manufacturer: find_descendant_text(root, "Manufacturer")
                .unwrap_or_default()
                .to_owned(),
            model: find_descendant_text(root, "Model")
                .unwrap_or_default()
                .to_owned(),
            firmware: find_descendant_text(root, "FirmwareVersion")
                .unwrap_or_default()
                .to_owned(),
            serial_number: find_descendant_text(root, "SerialNumber")
                .unwrap_or_default()
                .to_owned(),
            hardware_id: find_descendant_text(root, "HardwareId")
                .unwrap_or_default()
                .to_owned(),
        })
    }

    pub async fn get_capabilities(&self) -> Result<Capabilities, String> {
        let xml = self
            .soap_post(
                &self.xaddr,
                "<tds:GetCapabilities><tds:Category>All</tds:Category></tds:GetCapabilities>",
            )
            .await?;
        let doc = Document::parse(&xml).map_err(|e| format!("Invalid XML: {e}"))?;
        let root = doc.root_element();
        let xaddr_of = |tag: &str| {
            root.descendants()
                .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case(tag))
                .and_then(|n| find_child_text(n, "XAddr"))
                .unwrap_or_default()
                .to_owned()
        };
        Ok(Capabilities {
            media_xaddr: xaddr_of("Media"),
            media2_xaddr: xaddr_of("Media2"),
            ptz_xaddr: xaddr_of("PTZ"),
            imaging_xaddr: xaddr_of("Imaging"),
            recording_xaddr: xaddr_of("Recording"),
            replay_xaddr: xaddr_of("Replay"),
        })
    }

    pub async fn set_system_date_and_time(&self, dt: UtcDateTime) -> Result<(), String> {
        let body = format!(
            "<tds:SetSystemDateAndTime><tds:DateTimeType>Manual</tds:DateTimeType><tds:DaylightSavings>false</tds:DaylightSavings><tds:UTCDateTime><tt:Time><tt:Hour>{}</tt:Hour><tt:Minute>{}</tt:Minute><tt:Second>{}</tt:Second></tt:Time><tt:Date><tt:Year>{}</tt:Year><tt:Month>{}</tt:Month><tt:Day>{}</tt:Day></tt:Date></tds:UTCDateTime></tds:SetSystemDateAndTime>",
            dt.hour, dt.minute, dt.second, dt.year, dt.month, dt.day
        );
        self.soap_post(&self.xaddr, &body).await?;
        Ok(())
    }

    pub async fn system_reboot(&self) -> Result<String, String> {
        let xml = self.soap_post(&self.xaddr, "<tds:SystemReboot/>").await?;
        let doc = Document::parse(&xml).map_err(|e| format!("Invalid XML: {e}"))?;
        Ok(find_descendant_text(doc.root_element(), "Message")
            .unwrap_or("OK")
            .to_owned())
    }

    pub async fn set_system_factory_default(&self, hard: bool) -> Result<(), String> {
        let mode = if hard { "Hard" } else { "Soft" };
        let body = format!(
            "<tds:SetSystemFactoryDefault><tds:FactoryDefault>{mode}</tds:FactoryDefault></tds:SetSystemFactoryDefault>"
        );
        self.soap_post(&self.xaddr, &body).await?;
        Ok(())
    }

    pub async fn get_profiles(
        &self,
        media_xaddr: &str,
        use_media2: bool,
    ) -> Result<Vec<MediaProfile>, String> {
        let body = if use_media2 {
            "<tr2:GetProfiles><tr2:Type>All</tr2:Type></tr2:GetProfiles>"
        } else {
            "<trt:GetProfiles/>"
        };
        let xml = self.soap_post(media_xaddr, body).await?;
        let doc = Document::parse(&xml).map_err(|e| format!("Invalid XML: {e}"))?;
        let mut out = Vec::new();
        for node in doc
            .root_element()
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("Profiles"))
        {
            let token = node.attribute("token").unwrap_or_default().to_owned();
            if token.is_empty() {
                continue;
            }
            let name = find_child_text(node, "Name")
                .unwrap_or(token.as_str())
                .to_owned();
            let video_source_token = find_descendant_text(node, "SourceToken")
                .unwrap_or_default()
                .to_owned();
            let width = find_descendant_text(node, "Width")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let height = find_descendant_text(node, "Height")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let encoding = find_descendant_text(node, "Encoding")
                .unwrap_or_default()
                .to_owned();
            out.push(MediaProfile {
                token,
                name,
                video_source_token,
                width,
                height,
                encoding,
            });
        }
        Ok(out)
    }

    pub async fn get_stream_uri(
        &self,
        media_xaddr: &str,
        profile_token: &str,
        use_media2: bool,
    ) -> Result<String, String> {
        let tok = xml_escape(profile_token);
        let body = if use_media2 {
            format!(
                "<tr2:GetStreamUri><tr2:Protocol>RTSP</tr2:Protocol><tr2:ProfileToken>{tok}</tr2:ProfileToken></tr2:GetStreamUri>"
            )
        } else {
            format!(
                "<trt:GetStreamUri><trt:StreamSetup><tt:Stream>RTP-Unicast</tt:Stream><tt:Transport><tt:Protocol>RTSP</tt:Protocol></tt:Transport></trt:StreamSetup><trt:ProfileToken>{tok}</trt:ProfileToken></trt:GetStreamUri>"
            )
        };
        let xml = self.soap_post(media_xaddr, &body).await?;
        let doc = Document::parse(&xml).map_err(|e| format!("Invalid XML: {e}"))?;
        find_descendant_text(doc.root_element(), "Uri")
            .map(str::to_owned)
            .ok_or_else(|| "ONVIF GetStreamUri missing <Uri>".into())
    }

    pub async fn ptz_continuous_move(
        &self,
        ptz_xaddr: &str,
        profile_token: &str,
        pan: f32,
        tilt: f32,
        zoom: f32,
    ) -> Result<(), String> {
        let body = format!(
            r#"<tptz:ContinuousMove><tptz:ProfileToken>{}</tptz:ProfileToken><tptz:Velocity><tt:PanTilt x="{:.3}" y="{:.3}"/><tt:Zoom x="{:.3}"/></tptz:Velocity></tptz:ContinuousMove>"#,
            xml_escape(profile_token),
            pan.clamp(-1.0, 1.0),
            tilt.clamp(-1.0, 1.0),
            zoom.clamp(-1.0, 1.0)
        );
        self.soap_post(ptz_xaddr, &body).await?;
        Ok(())
    }

    pub async fn ptz_absolute_move(
        &self,
        ptz_xaddr: &str,
        profile_token: &str,
        pan: f32,
        tilt: f32,
        zoom: f32,
    ) -> Result<(), String> {
        let body = format!(
            r#"<tptz:AbsoluteMove><tptz:ProfileToken>{}</tptz:ProfileToken><tptz:Position><tt:PanTilt x="{:.3}" y="{:.3}"/><tt:Zoom x="{:.3}"/></tptz:Position></tptz:AbsoluteMove>"#,
            xml_escape(profile_token),
            pan.clamp(-1.0, 1.0),
            tilt.clamp(-1.0, 1.0),
            zoom.clamp(0.0, 1.0)
        );
        self.soap_post(ptz_xaddr, &body).await?;
        Ok(())
    }

    pub async fn ptz_relative_move(
        &self,
        ptz_xaddr: &str,
        profile_token: &str,
        pan: f32,
        tilt: f32,
        zoom: f32,
    ) -> Result<(), String> {
        let body = format!(
            r#"<tptz:RelativeMove><tptz:ProfileToken>{}</tptz:ProfileToken><tptz:Translation><tt:PanTilt x="{:.3}" y="{:.3}"/><tt:Zoom x="{:.3}"/></tptz:Translation></tptz:RelativeMove>"#,
            xml_escape(profile_token),
            pan.clamp(-1.0, 1.0),
            tilt.clamp(-1.0, 1.0),
            zoom.clamp(-1.0, 1.0)
        );
        self.soap_post(ptz_xaddr, &body).await?;
        Ok(())
    }

    pub async fn ptz_stop(&self, ptz_xaddr: &str, profile_token: &str) -> Result<(), String> {
        let body = format!(
            "<tptz:Stop><tptz:ProfileToken>{}</tptz:ProfileToken><tptz:PanTilt>true</tptz:PanTilt><tptz:Zoom>true</tptz:Zoom></tptz:Stop>",
            xml_escape(profile_token)
        );
        self.soap_post(ptz_xaddr, &body).await?;
        Ok(())
    }

    pub async fn ptz_get_presets(
        &self,
        ptz_xaddr: &str,
        profile_token: &str,
    ) -> Result<Vec<OnvifPreset>, String> {
        let body = format!(
            "<tptz:GetPresets><tptz:ProfileToken>{}</tptz:ProfileToken></tptz:GetPresets>",
            xml_escape(profile_token)
        );
        let xml = self.soap_post(ptz_xaddr, &body).await?;
        let doc = Document::parse(&xml).map_err(|e| format!("Invalid XML: {e}"))?;
        let mut out = Vec::new();
        for node in doc
            .root_element()
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("Preset"))
        {
            if let Some(tok) = node.attribute("token") {
                out.push(OnvifPreset {
                    token: tok.to_owned(),
                    name: find_child_text(node, "Name").unwrap_or(tok).to_owned(),
                });
            }
        }
        Ok(out)
    }

    pub async fn ptz_goto_preset(
        &self,
        ptz_xaddr: &str,
        profile_token: &str,
        preset_token: &str,
    ) -> Result<(), String> {
        let body = format!(
            "<tptz:GotoPreset><tptz:ProfileToken>{}</tptz:ProfileToken><tptz:PresetToken>{}</tptz:PresetToken></tptz:GotoPreset>",
            xml_escape(profile_token),
            xml_escape(preset_token)
        );
        self.soap_post(ptz_xaddr, &body).await?;
        Ok(())
    }

    pub async fn ptz_set_preset(
        &self,
        ptz_xaddr: &str,
        profile_token: &str,
        name: &str,
    ) -> Result<String, String> {
        let body = format!(
            "<tptz:SetPreset><tptz:ProfileToken>{}</tptz:ProfileToken><tptz:PresetName>{}</tptz:PresetName></tptz:SetPreset>",
            xml_escape(profile_token),
            xml_escape(name)
        );
        let xml = self.soap_post(ptz_xaddr, &body).await?;
        let doc = Document::parse(&xml).map_err(|e| format!("Invalid XML: {e}"))?;
        Ok(find_descendant_text(doc.root_element(), "PresetToken")
            .unwrap_or_default()
            .to_owned())
    }

    pub async fn ptz_remove_preset(
        &self,
        ptz_xaddr: &str,
        profile_token: &str,
        preset_token: &str,
    ) -> Result<(), String> {
        let body = format!(
            "<tptz:RemovePreset><tptz:ProfileToken>{}</tptz:ProfileToken><tptz:PresetToken>{}</tptz:PresetToken></tptz:RemovePreset>",
            xml_escape(profile_token),
            xml_escape(preset_token)
        );
        self.soap_post(ptz_xaddr, &body).await?;
        Ok(())
    }

    pub async fn imaging_move_focus(
        &self,
        imaging_xaddr: &str,
        video_source_token: &str,
        speed: f32,
    ) -> Result<(), String> {
        let body = format!(
            "<timg:Move><timg:VideoSourceToken>{}</timg:VideoSourceToken><timg:Focus><tt:Continuous><tt:Speed>{:.3}</tt:Speed></tt:Continuous></timg:Focus></timg:Move>",
            xml_escape(video_source_token),
            speed.clamp(-1.0, 1.0)
        );
        self.soap_post(imaging_xaddr, &body).await?;
        Ok(())
    }

    pub async fn imaging_stop_focus(
        &self,
        imaging_xaddr: &str,
        video_source_token: &str,
    ) -> Result<(), String> {
        let body = format!(
            "<timg:Stop><timg:VideoSourceToken>{}</timg:VideoSourceToken></timg:Stop>",
            xml_escape(video_source_token)
        );
        self.soap_post(imaging_xaddr, &body).await?;
        Ok(())
    }

    pub async fn imaging_set_iris(
        &self,
        imaging_xaddr: &str,
        video_source_token: &str,
        iris: f32,
    ) -> Result<(), String> {
        let body = format!(
            "<timg:SetImagingSettings><timg:VideoSourceToken>{}</timg:VideoSourceToken><timg:ImagingSettings><tt:Exposure><tt:Mode>MANUAL</tt:Mode><tt:Iris>{:.2}</tt:Iris></tt:Exposure></timg:ImagingSettings></timg:SetImagingSettings>",
            xml_escape(video_source_token),
            iris.clamp(-20.0, 20.0)
        );
        self.soap_post(imaging_xaddr, &body).await?;
        Ok(())
    }

    pub async fn get_recordings(&self, rec_xaddr: &str) -> Result<Vec<RecordingSummary>, String> {
        let xml = self
            .soap_post(rec_xaddr, "<trc:GetRecordings/>")
            .await?;
        let doc = Document::parse(&xml).map_err(|e| format!("Invalid XML: {e}"))?;
        let mut out = Vec::new();
        for node in doc
            .root_element()
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("RecordingItem"))
        {
            if let Some(tok) = find_descendant_text(node, "RecordingToken") {
                out.push(RecordingSummary {
                    token: tok.to_owned(),
                    source_name: find_descendant_text(node, "Name")
                        .unwrap_or(tok)
                        .to_owned(),
                });
            }
        }
        Ok(out)
    }

    pub async fn get_replay_uri(
        &self,
        replay_xaddr: &str,
        recording_token: &str,
    ) -> Result<String, String> {
        let body = format!(
            "<trp:GetReplayUri><trp:StreamSetup><tt:Stream>RTP-Unicast</tt:Stream><tt:Transport><tt:Protocol>RTSP</tt:Protocol></tt:Transport></trp:StreamSetup><trp:RecordingToken>{}</trp:RecordingToken></trp:GetReplayUri>",
            xml_escape(recording_token)
        );
        let xml = self.soap_post(replay_xaddr, &body).await?;
        let doc = Document::parse(&xml).map_err(|e| format!("Invalid XML: {e}"))?;
        find_descendant_text(doc.root_element(), "Uri")
            .map(str::to_owned)
            .ok_or_else(|| "ONVIF GetReplayUri missing <Uri>".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::post};
    use tokio::net::{TcpListener, UdpSocket};

    #[test]
    fn wsse_sha1_and_discovery_parser() {
        // FIPS 180-4 test vector: SHA1("abc") = a9993e364706816aba3e25717850c26c9cd0d89d
        let h = sha1(b"abc");
        let hex: String = h.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
        let d = wsse_password_digest(b"nonce123", "2026-12-25T00:00:00Z", "admin123");
        assert!(!d.is_empty());

        let xml = r#"<Envelope xmlns="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://schemas.xmlsoap.org/ws/2005/04/discovery" xmlns:a="http://schemas.xmlsoap.org/ws/2004/08/addressing"><Body><d:ProbeMatches><d:ProbeMatch><a:EndpointReference><a:Address>urn:uuid:cam-101</a:Address></a:EndpointReference><d:Scopes>onvif://www.onvif.org/name/FrontCam onvif://www.onvif.org/hardware/IPC-200</d:Scopes><d:XAddrs>http://192.168.1.50/onvif/device_service</d:XAddrs></d:ProbeMatch></d:ProbeMatches></Body></Envelope>"#;
        let dev = parse_probe_match(xml).unwrap();
        assert_eq!(dev.endpoint_uuid, "urn:uuid:cam-101");
        assert_eq!(dev.xaddrs, vec!["http://192.168.1.50/onvif/device_service"]);
        assert_eq!(dev.name, "FrontCam");
        assert_eq!(dev.hardware, "IPC-200");
        assert_eq!(
            inject_rtsp_credentials("rtsp://127.0.0.1:554/s1", "admin", "pw"),
            "rtsp://admin:pw@127.0.0.1:554/s1"
        );
    }

    #[tokio::test]
    async fn loopback_ws_discovery_and_full_soap_stack() {
        // 1. Loopback UDP WS-Discovery responder
        let responder = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let resp_addr = responder.local_addr().unwrap();
        let srv_udp = tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            if let Ok((n, src)) = responder.recv_from(&mut buf).await {
                let req = std::str::from_utf8(&buf[..n]).unwrap_or("");
                if req.contains("NetworkVideoTransmitter") {
                    let reply = r#"<?xml version="1.0" encoding="UTF-8"?><s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://schemas.xmlsoap.org/ws/2005/04/discovery" xmlns:a="http://schemas.xmlsoap.org/ws/2004/08/addressing"><s:Body><d:ProbeMatches><d:ProbeMatch><a:EndpointReference><a:Address>urn:uuid:mock-ipc-1</a:Address></a:EndpointReference><d:Scopes>onvif://www.onvif.org/name/LabCam</d:Scopes><d:XAddrs>http://127.0.0.1:8000/onvif/device_service</d:XAddrs></d:ProbeMatch></d:ProbeMatches></s:Body></s:Envelope>"#;
                    let _ = responder.send_to(reply.as_bytes(), src).await;
                }
            }
        });
        let found = discover(resp_addr, Duration::from_millis(400)).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "LabCam");
        srv_udp.abort();

        // 2. Loopback HTTP ONVIF SOAP service
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let base_c = base.clone();
        let soap_app = Router::new().route(
            "/onvif/service",
            post(move |body: String| {
                let b = base_c.clone();
                async move {
                    assert!(body.contains("PasswordDigest"));
                    if body.contains("GetDeviceInformation") {
                        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetDeviceInformationResponse><Manufacturer>MockOnvif</Manufacturer><Model>IPC-Pro</Model><FirmwareVersion>V2.1</FirmwareVersion><SerialNumber>SN12345</SerialNumber><HardwareId>HW1</HardwareId></GetDeviceInformationResponse></s:Body></s:Envelope>"#.to_owned()
                    } else if body.contains("GetCapabilities") {
                        format!(
                            r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetCapabilitiesResponse><Capabilities><Media><XAddr>{b}/onvif/service</XAddr></Media><PTZ><XAddr>{b}/onvif/service</XAddr></PTZ><Imaging><XAddr>{b}/onvif/service</XAddr></Imaging><Extension><Recording><XAddr>{b}/onvif/service</XAddr></Recording><Replay><XAddr>{b}/onvif/service</XAddr></Replay></Extension></Capabilities></GetCapabilitiesResponse></s:Body></s:Envelope>"#
                        )
                    } else if body.contains("GetProfiles") {
                        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetProfilesResponse><Profiles token="prof_main"><Name>MainStream</Name><VideoSourceConfiguration><SourceToken>vs_1</SourceToken></VideoSourceConfiguration><VideoEncoderConfiguration><Encoding>H264</Encoding><Resolution><Width>1920</Width><Height>1080</Height></Resolution></VideoEncoderConfiguration></Profiles></GetProfilesResponse></s:Body></s:Envelope>"#.to_owned()
                    } else if body.contains("GetStreamUri") {
                        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetStreamUriResponse><MediaUri><Uri>rtsp://127.0.0.1:554/stream1</Uri></MediaUri></GetStreamUriResponse></s:Body></s:Envelope>"#.to_owned()
                    } else if body.contains("GetPresets") {
                        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetPresetsResponse><Preset token="p1"><Name>Gate</Name></Preset></GetPresetsResponse></s:Body></s:Envelope>"#.to_owned()
                    } else if body.contains("SetPreset") {
                        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><SetPresetResponse><PresetToken>p2</PresetToken></SetPresetResponse></s:Body></s:Envelope>"#.to_owned()
                    } else if body.contains("SystemReboot") {
                        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><SystemRebootResponse><Message>Rebooting</Message></SystemRebootResponse></s:Body></s:Envelope>"#.to_owned()
                    } else if body.contains("GetRecordings") {
                        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetRecordingsResponse><RecordingItem><RecordingToken>rec_1</RecordingToken><Configuration><Source><Name>Track1</Name></Source></Configuration></RecordingItem></GetRecordingsResponse></s:Body></s:Envelope>"#.to_owned()
                    } else if body.contains("GetReplayUri") {
                        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><GetReplayUriResponse><Uri>rtsp://127.0.0.1:554/replay/rec_1</Uri></GetReplayUriResponse></s:Body></s:Envelope>"#.to_owned()
                    } else {
                        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><Ok/></s:Body></s:Envelope>"#.to_owned()
                    }
                }
            }),
        );
        let srv_http = tokio::spawn(async move {
            let _ = axum::serve(listener, soap_app).await;
        });

        let svc = format!("{base}/onvif/service");
        let client = OnvifClient::new(&svc, "admin", "Pass12345");
        let info = client.get_device_information().await.unwrap();
        assert_eq!(info.manufacturer, "MockOnvif");
        let caps = client.get_capabilities().await.unwrap();
        assert_eq!(caps.ptz_xaddr, svc);
        let profiles = client.get_profiles(&caps.media_xaddr, false).await.unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].width, 1920);
        let rtsp = client
            .get_stream_uri(&caps.media_xaddr, &profiles[0].token, false)
            .await
            .unwrap();
        assert_eq!(rtsp, "rtsp://127.0.0.1:554/stream1");
        client
            .ptz_continuous_move(&caps.ptz_xaddr, &profiles[0].token, 0.5, 0.0, 0.0)
            .await
            .unwrap();
        client
            .ptz_absolute_move(&caps.ptz_xaddr, &profiles[0].token, 0.2, 0.1, 0.5)
            .await
            .unwrap();
        client
            .ptz_relative_move(&caps.ptz_xaddr, &profiles[0].token, 0.1, -0.1, 0.0)
            .await
            .unwrap();
        client.ptz_stop(&caps.ptz_xaddr, &profiles[0].token).await.unwrap();
        assert_eq!(
            client
                .ptz_get_presets(&caps.ptz_xaddr, &profiles[0].token)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            client
                .ptz_set_preset(&caps.ptz_xaddr, &profiles[0].token, "Lobby")
                .await
                .unwrap(),
            "p2"
        );
        client
            .ptz_goto_preset(&caps.ptz_xaddr, &profiles[0].token, "p1")
            .await
            .unwrap();
        client
            .ptz_remove_preset(&caps.ptz_xaddr, &profiles[0].token, "p1")
            .await
            .unwrap();
        client
            .imaging_move_focus(&caps.imaging_xaddr, &profiles[0].video_source_token, 0.4)
            .await
            .unwrap();
        client
            .imaging_stop_focus(&caps.imaging_xaddr, &profiles[0].video_source_token)
            .await
            .unwrap();
        client
            .imaging_set_iris(&caps.imaging_xaddr, &profiles[0].video_source_token, -2.0)
            .await
            .unwrap();
        client
            .set_system_date_and_time(UtcDateTime {
                year: 2026,
                month: 12,
                day: 25,
                hour: 4,
                minute: 0,
                second: 0,
            })
            .await
            .unwrap();
        assert_eq!(client.system_reboot().await.unwrap(), "Rebooting");
        client.set_system_factory_default(false).await.unwrap();
        assert_eq!(
            client.get_recordings(&caps.recording_xaddr).await.unwrap()[0].token,
            "rec_1"
        );
        assert!(
            client
                .get_replay_uri(&caps.replay_xaddr, "rec_1")
                .await
                .unwrap()
                .contains("replay/rec_1")
        );

        srv_http.abort();
    }

    #[tokio::test]
    async fn soap_fault_clock_skew_and_http_digest_roundtrip() {
        use axum::{
            Router,
            http::{HeaderMap, StatusCode, header},
            routing::post,
        };

        // 1. RFC 1321 MD5 test vectors & SOAP Fault parser (exact Hikvision locked fault).
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        let hik_fault = r#"<env:Envelope xmlns:env="http://www.w3.org/2003/05/soap-envelope" xmlns:ter="http://www.onvif.org/ver10/error"><env:Body><env:Fault><env:Code><env:Value>env:Sender</env:Value><env:Subcode><env:Value>ter:NotAuthorized</env:Value></env:Subcode></env:Code><env:Reason><env:Text xml:lang="en">The device is locked because of entering wrong username/password many times.Please try it after 30 minutes!</env:Text></env:Reason></env:Fault></env:Body></env:Envelope>"#;
        let (sub, reason) = parse_soap_fault(hik_fault).unwrap();
        assert_eq!(sub, "ter:NotAuthorized");
        assert!(reason.contains("locked"));

        // 2. Mock ONVIF camera requiring BOTH +8h clock skew alignment AND HTTP 401 Digest auth!
        let skewed_dt = UtcDateTime::now_with_offset(8 * 3600);
        let skewed_prefix = skewed_dt.to_iso_z()[..13].to_owned();
        let realm = "IP Camera(TEST)";
        let nonce = "abcdef0123456789";

        let app = Router::new().route(
            "/onvif/device_service",
            post({
                let skewed_prefix = skewed_prefix.clone();
                move |headers: HeaderMap, body: String| {
                    let skewed_prefix = skewed_prefix.clone();
                    async move {
                        if body.contains("GetSystemDateAndTime") {
                            let xml = format!(
                                r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tds="http://www.onvif.org/ver10/device/wsdl" xmlns:tt="http://www.onvif.org/ver10/schema"><s:Body><tds:GetSystemDateAndTimeResponse><tds:SystemDateAndTime><tt:UTCDateTime><tt:Time><tt:Hour>{}</tt:Hour><tt:Minute>{}</tt:Minute><tt:Second>{}</tt:Second></tt:Time><tt:Date><tt:Year>{}</tt:Year><tt:Month>{}</tt:Month><tt:Day>{}</tt:Day></tt:Date></tt:UTCDateTime></tds:SystemDateAndTime></tds:GetSystemDateAndTimeResponse></s:Body></s:Envelope>"#,
                                skewed_dt.hour,
                                skewed_dt.minute,
                                skewed_dt.second,
                                skewed_dt.year,
                                skewed_dt.month,
                                skewed_dt.day
                            );
                            return (StatusCode::OK, HeaderMap::new(), xml);
                        }
                        let Some(auth) = headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                        else {
                            let mut resp_h = HeaderMap::new();
                            resp_h.insert(
                                header::WWW_AUTHENTICATE,
                                format!(r#"Digest qop="auth", realm="{realm}", nonce="{nonce}""#)
                                    .parse()
                                    .unwrap(),
                            );
                            return (StatusCode::UNAUTHORIZED, resp_h, "401 Unauthorized".into());
                        };
                        assert!(auth.starts_with("Digest "), "{auth}");
                        assert!(auth.contains(r#"username="admin""#), "{auth}");
                        assert!(auth.contains(r#"uri="/onvif/device_service""#), "{auth}");
                        assert!(
                            body.contains(&skewed_prefix),
                            "WS-Security Created must match calibrated camera clock {skewed_prefix}: {body}"
                        );
                        (
                            StatusCode::OK,
                            HeaderMap::new(),
                            r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tds="http://www.onvif.org/ver10/device/wsdl"><s:Body><tds:GetDeviceInformationResponse><tds:Manufacturer>HIKVISION</tds:Manufacturer><tds:Model>DS-2CD3386FWDV3-LS</tds:Model><tds:FirmwareVersion>V5.7</tds:FirmwareVersion><tds:SerialNumber>SN01</tds:SerialNumber><tds:HardwareId>HW1</tds:HardwareId></tds:GetDeviceInformationResponse></s:Body></s:Envelope>"#.into(),
                        )
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let client = OnvifClient::new(
            format!("http://{addr}/onvif/device_service"),
            "admin",
            "hk123456",
        );
        let offset = client.sync_clock().await.expect("clock sync must succeed");
        assert!((offset - 8 * 3600).abs() <= 5, "unexpected offset {offset}");

        let info = client.get_device_information().await.unwrap();
        assert_eq!(info.manufacturer, "HIKVISION");
        assert_eq!(info.model, "DS-2CD3386FWDV3-LS");

        srv.abort();
    }
}
