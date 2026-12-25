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
    pub fn now() -> Self {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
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

pub fn build_wsse_header(username: &str, password: &str) -> String {
    if username.is_empty() {
        return String::new();
    }
    let mut nonce = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let created = UtcDateTime::now().to_iso_z();
    let digest = wsse_password_digest(&nonce, &created, password);
    let nonce_b64 = base64_encode(&nonce);
    format!(
        r#"<s:Header><Security s:mustUnderstand="1" xmlns="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd"><UsernameToken><Username>{}</Username><Password Type="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-username-token-profile-1.0#PasswordDigest">{digest}</Password><Nonce EncodingType="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-soap-message-security-1.0#Base64Binary">{nonce_b64}</Nonce><Created xmlns="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-utility-1.0.xsd">{created}</Created></UsernameToken></Security></s:Header>"#,
        xml_escape(username)
    )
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
            http,
        }
    }

    async fn soap_post(&self, endpoint: &str, body_xml: &str) -> Result<String, String> {
        let target = if endpoint.trim().is_empty() {
            self.xaddr.as_str()
        } else {
            endpoint.trim()
        };
        let wsse = build_wsse_header(&self.username, &self.password);
        let envelope = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tds="http://www.onvif.org/ver10/device/wsdl" xmlns:trt="http://www.onvif.org/ver10/media/wsdl" xmlns:tr2="http://www.onvif.org/ver20/media/wsdl" xmlns:tptz="http://www.onvif.org/ver20/ptz/wsdl" xmlns:timg="http://www.onvif.org/ver20/imaging/wsdl" xmlns:trc="http://www.onvif.org/ver10/recording/wsdl" xmlns:trp="http://www.onvif.org/ver10/replay/wsdl" xmlns:tt="http://www.onvif.org/ver10/schema">{wsse}<s:Body>{body_xml}</s:Body></s:Envelope>"#
        );
        let resp = self
            .http
            .post(target)
            .header("Content-Type", "application/soap+xml; charset=utf-8")
            .body(envelope)
            .send()
            .await
            .map_err(|e| format!("ONVIF SOAP request failed: {e}"))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("ONVIF SOAP response read failed: {e}"))?;
        if !status.is_success() {
            return Err(format!("ONVIF HTTP {}: {}", status.as_u16(), text.chars().take(160).collect::<String>()));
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
}
