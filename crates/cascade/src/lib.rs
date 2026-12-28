//! GB/T 28181 multi-parent cascade protocol primitives: SIP framing, SDP parsing,
//! REGISTER/MESSAGE builders with gatekeeper address rewriting, and mapped code conflict checks.
use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
};

pub fn rand_hex16() -> String {
    format!("{:016x}", rand::random::<u64>())
}

pub fn decode_sip_bytes(raw: &[u8]) -> String {
    wvp_sip::decode_gb_or_utf8(raw)
}

pub fn extract_sip_frame(buf: &mut Vec<u8>) -> Option<String> {
    let end = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&buf[..end]).ok()?;
    let cl: usize = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse().ok())
                .flatten()
        })
        .unwrap_or(0);
    let total = end + 4 + cl;
    if buf.len() < total {
        return None;
    }
    let frame: Vec<u8> = buf.drain(..total).collect();
    Some(decode_sip_bytes(&frame))
}

pub struct ParsedSip<'a> {
    pub first: &'a str,
    pub headers: HashMap<String, &'a str>,
    pub body: &'a str,
}

impl<'a> ParsedSip<'a> {
    pub fn parse(raw: &'a str) -> Option<Self> {
        let (head, body) = raw
            .split_once("\r\n\r\n")
            .or_else(|| raw.split_once("\n\n"))
            .unwrap_or((raw, ""));
        let mut lines = head.lines();
        let first = lines.next()?.trim();
        let mut headers = HashMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim());
            }
        }
        Some(Self {
            first,
            headers,
            body,
        })
    }

    pub fn hdr(&self, key: &str) -> &str {
        self.headers.get(key).copied().unwrap_or("")
    }

    pub fn response(&self, status: &str, extra: &str, body: &str) -> String {
        let to = self.hdr("to");
        let tag = if to.contains(";tag=") { "" } else { ";tag=wvp" };
        format!(
            "SIP/2.0 {status}\r\nVia: {}\r\nFrom: {}\r\nTo: {to}{tag}\r\nCall-ID: {}\r\nCSeq: {}\r\n{extra}Content-Length: {}\r\n\r\n{body}",
            self.hdr("via"),
            self.hdr("from"),
            self.hdr("call-id"),
            self.hdr("cseq"),
            body.len()
        )
    }
}

pub fn sip_user_from(uri_or_hdr: &str) -> Option<&str> {
    let s = uri_or_hdr.split_once('<').map_or(uri_or_hdr, |(_, r)| r);
    let after = s.strip_prefix("sip:")?;
    Some(after.split_once('@')?.0)
}

pub struct ParsedSdp {
    pub session_name: String,
    pub dst_ip: String,
    pub dst_port: u16,
    pub is_udp: bool,
    pub ssrc: String,
    pub start_epoch: i64,
    pub end_epoch: i64,
}

pub fn parse_parent_sdp(sdp: &str) -> Option<ParsedSdp> {
    let mut session_name = "Play".to_owned();
    let mut dst_ip = String::new();
    let mut dst_port = 0u16;
    let mut is_udp = true;
    let mut ssrc = String::new();
    let mut start_epoch = 0i64;
    let mut end_epoch = 0i64;

    for line in sdp.lines().map(str::trim) {
        if let Some(s) = line.strip_prefix("s=") {
            session_name = s.trim().to_owned();
        } else if let Some(c) = line.strip_prefix("c=IN IP4 ") {
            dst_ip = c.split('/').next().unwrap_or(c).trim().to_owned();
        } else if let Some(m) = line.strip_prefix("m=video ") {
            let mut parts = m.split_whitespace();
            dst_port = parts.next()?.parse().ok()?;
            if let Some(proto) = parts.next() {
                is_udp = !proto.to_ascii_uppercase().contains("TCP");
            }
        } else if let Some(y) = line.strip_prefix("y=") {
            ssrc = y.trim().to_owned();
        } else if let Some(t) = line.strip_prefix("t=") {
            let mut parts = t.split_whitespace();
            start_epoch = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            end_epoch = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        }
    }
    if dst_ip.is_empty() || dst_port == 0 {
        return None;
    }
    if ssrc.is_empty() {
        let prefix = if session_name.eq_ignore_ascii_case("Playback") {
            '1'
        } else {
            '0'
        };
        ssrc = format!("{prefix}20000{:04}", rand::random::<u16>() % 10000);
    }
    Some(ParsedSdp {
        session_name,
        dst_ip,
        dst_port,
        is_udp,
        ssrc,
        start_epoch,
        end_epoch,
    })
}

pub struct RegisterEndpoint<'a> {
    pub server_id: &'a str,
    pub server_domain: &'a str,
    pub server_ip: &'a str,
    pub server_port: u16,
    pub local_id: &'a str,
    pub local_domain: &'a str,
    pub transport: &'a str,
    pub advertise_ip: &'a str,
}

/// Attach `X-GB-Ver: 3.0` to a REGISTER message when negotiating GB/T 28181-2022.
pub fn attach_gb_ver_header(packet: String, gb_version: &str) -> String {
    if gb_version == "2022" || gb_version == "3.0" {
        packet.replacen("Content-Length: 0", "X-GB-Ver: 3.0\r\nContent-Length: 0", 1)
    } else {
        packet
    }
}

pub fn build_register(
    ep: &RegisterEndpoint<'_>,
    local_addr: SocketAddr,
    call_id: &str,
    from_tag: &str,
    cseq: u32,
    expires: u32,
    auth_header: Option<&str>,
) -> String {
    let proto = if ep.transport.eq_ignore_ascii_case("TCP") {
        "TCP"
    } else {
        "UDP"
    };
    let adv_ip = ep.advertise_ip;
    let local_port = local_addr.port();
    let uri = format!("sip:{}@{}:{}", ep.server_id, ep.server_ip, ep.server_port);
    let branch = format!("z9hG4bK{}", rand_hex16());
    let auth_line = auth_header
        .map(|a| format!("Authorization: {a}\r\n"))
        .unwrap_or_default();
    format!(
        "REGISTER {uri} SIP/2.0\r\nVia: SIP/2.0/{proto} {adv_ip}:{local_port};rport;branch={branch}\r\nMax-Forwards: 70\r\nFrom: <sip:{}@{}>;tag={from_tag}\r\nTo: <sip:{}@{}>\r\nCall-ID: {call_id}\r\nCSeq: {cseq} REGISTER\r\nContact: <sip:{}@{adv_ip}:{local_port}>\r\nExpires: {expires}\r\n{auth_line}Content-Length: 0\r\n\r\n",
        ep.local_id, ep.local_domain, ep.local_id, ep.local_domain, ep.local_id
    )
}

pub fn build_message(
    ep: &RegisterEndpoint<'_>,
    local_addr: SocketAddr,
    cseq: u32,
    body: &str,
) -> String {
    let proto = if ep.transport.eq_ignore_ascii_case("TCP") {
        "TCP"
    } else {
        "UDP"
    };
    let adv_ip = ep.advertise_ip;
    let local_port = local_addr.port();
    let uri = format!("sip:{}@{}:{}", ep.server_id, ep.server_ip, ep.server_port);
    let branch = format!("z9hG4bK{}", rand_hex16());
    let tag = rand_hex16();
    let call_id = format!("{}@{adv_ip}", rand_hex16());
    format!(
        "MESSAGE {uri} SIP/2.0\r\nVia: SIP/2.0/{proto} {adv_ip}:{local_port};rport;branch={branch}\r\nMax-Forwards: 70\r\nFrom: <sip:{}@{}>;tag={tag}\r\nTo: <sip:{}@{}>\r\nCall-ID: {call_id}\r\nCSeq: {cseq} MESSAGE\r\nContent-Type: Application/MANSCDP+xml\r\nContent-Length: {}\r\n\r\n{body}",
        ep.local_id,
        ep.local_domain,
        ep.server_id,
        ep.server_domain,
        body.len()
    )
}

/// Detects duplicate 20-digit mapped codes within a parent platform's channel authorization list.
pub fn detect_mapped_code_conflicts<'a>(codes: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut conflicts = Vec::new();
    for raw in codes {
        let code = raw.trim();
        if !code.is_empty() && !seen.insert(code) {
            conflicts.push(code.to_owned());
        }
    }
    conflicts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing_sdp_gatekeeper_and_conflicts() {
        let mut buf = b"SIP/2.0 200 OK\r\nContent-Length: 4\r\n\r\ntestEXTRA".to_vec();
        assert_eq!(
            extract_sip_frame(&mut buf).as_deref(),
            Some("SIP/2.0 200 OK\r\nContent-Length: 4\r\n\r\ntest")
        );
        assert_eq!(&buf, b"EXTRA");

        let sdp = parse_parent_sdp(
            "v=0\r\ns=Playback\r\nc=IN IP4 10.1.2.3\r\nt=100 200\r\nm=video 40000 TCP/RTP/AVP 96\r\ny=1100000001\r\n",
        )
        .unwrap();
        assert_eq!(sdp.session_name, "Playback");
        assert!(!sdp.is_udp);
        assert_eq!(sdp.dst_port, 40000);
        assert_eq!(sdp.start_epoch, 100);

        let ep = RegisterEndpoint {
            server_id: "11000000002000000001",
            server_domain: "1100000000",
            server_ip: "127.0.0.1",
            server_port: 5060,
            local_id: "34020000002000000001",
            local_domain: "3402000000",
            transport: "UDP",
            advertise_ip: "192.168.88.10",
        };
        let reg = build_register(
            &ep,
            "127.0.0.1:5061".parse().unwrap(),
            "c1",
            "t1",
            1,
            3600,
            None,
        );
        assert!(reg.contains("Contact: <sip:34020000002000000001@192.168.88.10:5061>"));
        let reg22 = attach_gb_ver_header(reg.clone(), "2022");
        assert!(reg22.contains("X-GB-Ver: 3.0"));
        assert!(!reg.contains("X-GB-Ver:"));

        let dups = detect_mapped_code_conflicts(["34020000001320000001", "34020000001320000001"]);
        assert_eq!(dups, vec!["34020000001320000001"]);
    }
}
