//! Pure-Rust JT/T 808 (2013 & 2019) and JT/T 1078 binary protocol codecs.
use serde::{Deserialize, Serialize};

pub const MSG_TERM_GENERAL_ACK: u16 = 0x0001;
pub const MSG_HEARTBEAT: u16 = 0x0002;
pub const MSG_REGISTER: u16 = 0x0100;
pub const MSG_AUTH: u16 = 0x0102;
pub const MSG_LOCATION: u16 = 0x0200;
pub const MSG_RESOURCE_RESP: u16 = 0x1205;

pub const MSG_PLAT_GENERAL_ACK: u16 = 0x8001;
pub const MSG_REGISTER_RESP: u16 = 0x8100;
pub const MSG_LIVE_AV_REQ: u16 = 0x9101;
pub const MSG_LIVE_AV_CTRL: u16 = 0x9102;
pub const MSG_PLAYBACK_REQ: u16 = 0x9201;
pub const MSG_PLAYBACK_CTRL: u16 = 0x9202;
pub const MSG_QUERY_RESOURCES: u16 = 0x9205;
pub const MSG_FILE_UPLOAD_REQ: u16 = 0x9206;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub msg_id: u16,
    pub version_2019: bool,
    pub phone: String,
    pub seq: u16,
    pub body: Vec<u8>,
}

fn encode_bcd(digits: &str, bytes_len: usize) -> Vec<u8> {
    let want_chars = bytes_len * 2;
    let clean: String = digits.chars().filter(|c| c.is_ascii_digit()).collect();
    let padded = if clean.len() >= want_chars {
        clean[clean.len() - want_chars..].to_owned()
    } else {
        format!("{}{clean}", "0".repeat(want_chars - clean.len()))
    };
    let mut out = Vec::with_capacity(bytes_len);
    let b = padded.as_bytes();
    for i in (0..want_chars).step_by(2) {
        let hi = b[i] - b'0';
        let lo = b[i + 1] - b'0';
        out.push((hi << 4) | lo);
    }
    out
}

pub fn decode_bcd(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(char::from(b'0' + ((b >> 4) & 0x0f).min(9)));
        s.push(char::from(b'0' + (b & 0x0f).min(9)));
    }
    s
}

fn xor_checksum(data: &[u8]) -> u8 {
    data.iter().fold(0u8, |acc, &x| acc ^ x)
}

pub fn escape_frame(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + 8);
    out.push(0x7e);
    for &b in raw {
        match b {
            0x7e => {
                out.push(0x7d);
                out.push(0x02);
            }
            0x7d => {
                out.push(0x7d);
                out.push(0x01);
            }
            _ => out.push(b),
        }
    }
    out.push(0x7e);
    out
}

pub fn unescape_frame(framed: &[u8]) -> Result<Vec<u8>, &'static str> {
    if framed.len() < 4 || framed[0] != 0x7e || framed[framed.len() - 1] != 0x7e {
        return Err("missing 0x7e delimiters");
    }
    let inner = &framed[1..framed.len() - 1];
    let mut out = Vec::with_capacity(inner.len());
    let mut i = 0;
    while i < inner.len() {
        if inner[i] == 0x7d {
            i += 1;
            if i >= inner.len() {
                return Err("dangling escape byte");
            }
            match inner[i] {
                0x01 => out.push(0x7d),
                0x02 => out.push(0x7e),
                _ => return Err("invalid escape sequence"),
            }
        } else {
            out.push(inner[i]);
        }
        i += 1;
    }
    Ok(out)
}

/// Extracts one complete `0x7e ... 0x7e` JT/T 808 frame from a streaming TCP buffer.
pub fn extract_frame(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    let start = buf.iter().position(|&b| b == 0x7e)?;
    if start > 0 {
        buf.drain(..start);
    }
    // Skip consecutive 0x7e delimiters between back-to-back frames.
    while buf.len() >= 2 && buf[0] == 0x7e && buf[1] == 0x7e {
        buf.remove(0);
    }
    let end_rel = buf[1..].iter().position(|&b| b == 0x7e)?;
    let end = end_rel + 1;
    Some(buf.drain(..=end).collect())
}

pub fn encode_packet(pkt: &Packet) -> Vec<u8> {
    let body_len = (pkt.body.len() & 0x03ff) as u16;
    let props = if pkt.version_2019 {
        body_len | (1 << 14)
    } else {
        body_len
    };
    let mut raw = Vec::with_capacity(20 + pkt.body.len());
    raw.extend_from_slice(&pkt.msg_id.to_be_bytes());
    raw.extend_from_slice(&props.to_be_bytes());
    if pkt.version_2019 {
        raw.push(1); // Protocol version = 1 (JT/T 808-2019)
        raw.extend_from_slice(&encode_bcd(&pkt.phone, 10));
    } else {
        raw.extend_from_slice(&encode_bcd(&pkt.phone, 6));
    }
    raw.extend_from_slice(&pkt.seq.to_be_bytes());
    raw.extend_from_slice(&pkt.body);
    let cksum = xor_checksum(&raw);
    raw.push(cksum);
    escape_frame(&raw)
}

pub fn decode_packet(framed: &[u8]) -> Result<Packet, &'static str> {
    let raw = unescape_frame(framed)?;
    if raw.len() < 13 {
        return Err("frame too short");
    }
    let expected = raw[raw.len() - 1];
    let payload = &raw[..raw.len() - 1];
    if xor_checksum(payload) != expected {
        return Err("checksum mismatch");
    }
    let msg_id = u16::from_be_bytes([payload[0], payload[1]]);
    let props = u16::from_be_bytes([payload[2], payload[3]]);
    let body_len = (props & 0x03ff) as usize;
    let version_2019 = (props & (1 << 14)) != 0;
    let multipacket = (props & (1 << 13)) != 0;

    let (phone, seq, mut offset) = if version_2019 {
        if payload.len() < 17 {
            return Err("2019 header truncated");
        }
        let phone = decode_bcd(&payload[5..15]);
        let seq = u16::from_be_bytes([payload[15], payload[16]]);
        (phone, seq, 17usize)
    } else {
        let phone = decode_bcd(&payload[4..10]);
        let seq = u16::from_be_bytes([payload[10], payload[11]]);
        (phone, seq, 12usize)
    };
    if multipacket {
        offset += 4;
    }
    if payload.len() < offset + body_len {
        return Err("body length overflow");
    }
    Ok(Packet {
        msg_id,
        version_2019,
        phone,
        seq,
        body: payload[offset..offset + body_len].to_vec(),
    })
}

pub fn encode_general_ack(ack_seq: u16, ack_msg_id: u16, result: u8) -> Vec<u8> {
    let mut b = Vec::with_capacity(5);
    b.extend_from_slice(&ack_seq.to_be_bytes());
    b.extend_from_slice(&ack_msg_id.to_be_bytes());
    b.push(result);
    b
}

pub fn encode_register_resp(ack_seq: u16, result: u8, auth_code: &str) -> Vec<u8> {
    let mut b = Vec::with_capacity(3 + auth_code.len());
    b.extend_from_slice(&ack_seq.to_be_bytes());
    b.push(result);
    if result == 0 {
        b.extend_from_slice(auth_code.as_bytes());
    }
    b
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisterReq {
    pub province_id: u16,
    pub city_id: u16,
    pub plate_color: u8,
    pub plate_no: String,
}

pub fn decode_register(body: &[u8], version_2019: bool) -> Result<RegisterReq, &'static str> {
    let fixed = if version_2019 { 67 } else { 37 };
    if body.len() < fixed {
        return Err("register body too short");
    }
    let province_id = u16::from_be_bytes([body[0], body[1]]);
    let city_id = u16::from_be_bytes([body[2], body[3]]);
    let plate_color = body[fixed - 1];
    let plate_no = String::from_utf8_lossy(&body[fixed..])
        .trim_end_matches('\0')
        .to_owned();
    Ok(RegisterReq {
        province_id,
        city_id,
        plate_color,
        plate_no,
    })
}

pub fn encode_register_for_sim(
    province_id: u16,
    city_id: u16,
    plate_color: u8,
    plate_no: &str,
    version_2019: bool,
) -> Vec<u8> {
    let fixed = if version_2019 { 67 } else { 37 };
    let mut b = vec![0u8; fixed];
    b[0..2].copy_from_slice(&province_id.to_be_bytes());
    b[2..4].copy_from_slice(&city_id.to_be_bytes());
    b[fixed - 1] = plate_color;
    b.extend_from_slice(plate_no.as_bytes());
    b
}

#[derive(Clone, Debug, PartialEq)]
pub struct LocationReport {
    pub alarm_flags: u32,
    pub status_flags: u32,
    pub latitude: f64,
    pub longitude: f64,
    pub altitude: f64,
    pub speed_kmh: f64,
    pub direction: f64,
    pub recorded_at: String,
}

pub fn decode_location(body: &[u8]) -> Result<LocationReport, &'static str> {
    if body.len() < 28 {
        return Err("location body < 28 bytes");
    }
    let alarm_flags = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
    let status_flags = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
    let mut lat = u32::from_be_bytes([body[8], body[9], body[10], body[11]]) as f64 / 1_000_000.0;
    let mut lng = u32::from_be_bytes([body[12], body[13], body[14], body[15]]) as f64 / 1_000_000.0;
    if (status_flags & (1 << 2)) != 0 {
        lat = -lat;
    }
    if (status_flags & (1 << 3)) != 0 {
        lng = -lng;
    }
    let altitude = u16::from_be_bytes([body[16], body[17]]) as f64;
    let speed_kmh = u16::from_be_bytes([body[18], body[19]]) as f64 / 10.0;
    let direction = u16::from_be_bytes([body[20], body[21]]) as f64;
    let bcd = decode_bcd(&body[22..28]);
    let recorded_at = format!(
        "20{}-{}-{}T{}:{}:{}",
        &bcd[0..2],
        &bcd[2..4],
        &bcd[4..6],
        &bcd[6..8],
        &bcd[8..10],
        &bcd[10..12]
    );
    Ok(LocationReport {
        alarm_flags,
        status_flags,
        latitude: lat,
        longitude: lng,
        altitude,
        speed_kmh,
        direction,
        recorded_at,
    })
}

pub fn encode_location(loc: &LocationReport, yymmddhhmmss: &str) -> Vec<u8> {
    let mut b = Vec::with_capacity(28);
    b.extend_from_slice(&loc.alarm_flags.to_be_bytes());
    let mut st = loc.status_flags;
    if loc.latitude < 0.0 {
        st |= 1 << 2;
    }
    if loc.longitude < 0.0 {
        st |= 1 << 3;
    }
    b.extend_from_slice(&st.to_be_bytes());
    b.extend_from_slice(&((loc.latitude.abs() * 1_000_000.0).round() as u32).to_be_bytes());
    b.extend_from_slice(&((loc.longitude.abs() * 1_000_000.0).round() as u32).to_be_bytes());
    b.extend_from_slice(&(loc.altitude.round() as u16).to_be_bytes());
    b.extend_from_slice(&((loc.speed_kmh * 10.0).round() as u16).to_be_bytes());
    b.extend_from_slice(&(loc.direction.round() as u16).to_be_bytes());
    b.extend_from_slice(&encode_bcd(yymmddhhmmss, 6));
    b
}

/// 0x9101 Real-time AV Transfer Request.
pub fn encode_live_av_req(
    server_ip: &str,
    tcp_port: u16,
    udp_port: u16,
    channel: u8,
    data_type: u8,
    stream_type: u8,
) -> Vec<u8> {
    let ip = server_ip.as_bytes();
    let mut b = Vec::with_capacity(8 + ip.len());
    b.push(ip.len() as u8);
    b.extend_from_slice(ip);
    b.extend_from_slice(&tcp_port.to_be_bytes());
    b.extend_from_slice(&udp_port.to_be_bytes());
    b.push(channel);
    b.push(data_type);
    b.push(stream_type);
    b
}

/// 0x9102 Real-time AV Transfer Control.
pub fn encode_live_av_ctrl(channel: u8, cmd: u8, close_type: u8, switch_stream: u8) -> Vec<u8> {
    vec![channel, cmd, close_type, switch_stream]
}

/// 0x9205 Query Terminal Resource List.
pub fn encode_query_resources(
    channel: u8,
    start_yymmddhhmmss: &str,
    end_yymmddhhmmss: &str,
    media_type: u8,
    stream_type: u8,
    storage_type: u8,
) -> Vec<u8> {
    let mut b = Vec::with_capacity(24);
    b.push(channel);
    b.extend_from_slice(&encode_bcd(start_yymmddhhmmss, 6));
    b.extend_from_slice(&encode_bcd(end_yymmddhhmmss, 6));
    b.extend_from_slice(&0u64.to_be_bytes()); // alarm flags mask
    b.push(media_type);
    b.push(stream_type);
    b.push(storage_type);
    b
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceItem {
    pub channel: u8,
    pub start_time: String,
    pub end_time: String,
    pub alarm_flags: u64,
    pub media_type: u8,
    pub stream_type: u8,
    pub storage_type: u8,
    pub file_size: u32,
}

pub fn encode_resource_resp(ack_seq: u16, items: &[ResourceItem]) -> Vec<u8> {
    let mut b = Vec::with_capacity(6 + items.len() * 28);
    b.extend_from_slice(&ack_seq.to_be_bytes());
    b.extend_from_slice(&(items.len() as u32).to_be_bytes());
    for it in items {
        b.push(it.channel);
        b.extend_from_slice(&encode_bcd(iso_to_yymmdd(&it.start_time).as_str(), 6));
        b.extend_from_slice(&encode_bcd(iso_to_yymmdd(&it.end_time).as_str(), 6));
        b.extend_from_slice(&it.alarm_flags.to_be_bytes());
        b.push(it.media_type);
        b.push(it.stream_type);
        b.push(it.storage_type);
        b.extend_from_slice(&it.file_size.to_be_bytes());
    }
    b
}

pub fn decode_resource_resp(body: &[u8]) -> Result<(u16, Vec<ResourceItem>), &'static str> {
    if body.len() < 6 {
        return Err("0x1205 body too short");
    }
    let ack_seq = u16::from_be_bytes([body[0], body[1]]);
    let count = u32::from_be_bytes([body[2], body[3], body[4], body[5]]) as usize;
    let mut items = Vec::with_capacity(count.min(256));
    let mut off = 6usize;
    for _ in 0..count {
        if off + 28 > body.len() {
            break;
        }
        let ch = body[off];
        let s_bcd = decode_bcd(&body[off + 1..off + 7]);
        let e_bcd = decode_bcd(&body[off + 7..off + 13]);
        let alarm_flags = u64::from_be_bytes(body[off + 13..off + 21].try_into().unwrap());
        let media_type = body[off + 21];
        let stream_type = body[off + 22];
        let storage_type = body[off + 23];
        let file_size = u32::from_be_bytes(body[off + 24..off + 28].try_into().unwrap());
        items.push(ResourceItem {
            channel: ch,
            start_time: format!(
                "20{}-{}-{}T{}:{}:{}",
                &s_bcd[0..2],
                &s_bcd[2..4],
                &s_bcd[4..6],
                &s_bcd[6..8],
                &s_bcd[8..10],
                &s_bcd[10..12]
            ),
            end_time: format!(
                "20{}-{}-{}T{}:{}:{}",
                &e_bcd[0..2],
                &e_bcd[2..4],
                &e_bcd[4..6],
                &e_bcd[6..8],
                &e_bcd[8..10],
                &e_bcd[10..12]
            ),
            alarm_flags,
            media_type,
            stream_type,
            storage_type,
            file_size,
        });
        off += 28;
    }
    Ok((ack_seq, items))
}

/// 0x9201 Remote Playback Request.
#[allow(clippy::too_many_arguments)]
pub fn encode_playback_req(
    server_ip: &str,
    tcp_port: u16,
    udp_port: u16,
    channel: u8,
    media_type: u8,
    stream_type: u8,
    storage_type: u8,
    playback_mode: u8,
    fast_rate: u8,
    start_iso: &str,
    end_iso: &str,
) -> Vec<u8> {
    let ip = server_ip.as_bytes();
    let mut b = Vec::with_capacity(24 + ip.len());
    b.push(ip.len() as u8);
    b.extend_from_slice(ip);
    b.extend_from_slice(&tcp_port.to_be_bytes());
    b.extend_from_slice(&udp_port.to_be_bytes());
    b.push(channel);
    b.push(media_type);
    b.push(stream_type);
    b.push(storage_type);
    b.push(playback_mode);
    b.push(fast_rate);
    b.extend_from_slice(&encode_bcd(&iso_to_yymmdd(start_iso), 6));
    b.extend_from_slice(&encode_bcd(&iso_to_yymmdd(end_iso), 6));
    b
}

/// 0x9202 Remote Playback Control.
pub fn encode_playback_ctrl(channel: u8, ctrl: u8, fast_rate: u8, drag_iso: &str) -> Vec<u8> {
    let mut b = Vec::with_capacity(9);
    b.push(channel);
    b.push(ctrl);
    b.push(fast_rate);
    b.extend_from_slice(&encode_bcd(&iso_to_yymmdd(drag_iso), 6));
    b
}

/// 0x9206 File Upload Instruction.
#[allow(clippy::too_many_arguments)]
pub fn encode_file_upload_req(
    ftp_ip: &str,
    ftp_port: u16,
    user: &str,
    pass: &str,
    path: &str,
    channel: u8,
    start_iso: &str,
    end_iso: &str,
) -> Vec<u8> {
    let mut b = Vec::new();
    let push_str = |buf: &mut Vec<u8>, s: &str| {
        let bytes = s.as_bytes();
        buf.push(bytes.len().min(255) as u8);
        buf.extend_from_slice(&bytes[..bytes.len().min(255)]);
    };
    push_str(&mut b, ftp_ip);
    b.extend_from_slice(&ftp_port.to_be_bytes());
    push_str(&mut b, user);
    push_str(&mut b, pass);
    push_str(&mut b, path);
    b.push(channel);
    b.extend_from_slice(&encode_bcd(&iso_to_yymmdd(start_iso), 6));
    b.extend_from_slice(&encode_bcd(&iso_to_yymmdd(end_iso), 6));
    b.extend_from_slice(&0u64.to_be_bytes());
    b.push(0); // media_type = all
    b.push(0); // stream_type = all
    b.push(0); // storage_type = all
    b.push(0x07); // wifi/lan/3g conditions
    b
}

pub fn iso_to_yymmdd(iso: &str) -> String {
    let digits: String = iso.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 14 {
        digits[2..14].to_owned()
    } else if digits.len() >= 12 {
        digits[..12].to_owned()
    } else {
        "260101000000".into()
    }
}

/// JT/T 1078 RTP media packet header & payload parser (magic `0x30 0x31 0x63 0x64`).
pub mod rtp1078 {
    use super::decode_bcd;

    pub const MAGIC: [u8; 4] = [0x30, 0x31, 0x63, 0x64];

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Jt1078Packet {
        pub sim: String,
        pub channel: u8,
        pub payload_type: u8,
        pub seq: u16,
        pub data_type: u8, // 0=I, 1=P, 2=B, 3=Audio, 4=Transparent
        pub subpacket_flag: u8,
        pub timestamp_ms: u64,
        pub payload: Vec<u8>,
    }

    pub fn encode_video_packet(
        sim: &str,
        channel: u8,
        payload_type: u8,
        seq: u16,
        is_keyframe: bool,
        timestamp_ms: u64,
        payload: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(30 + payload.len());
        out.extend_from_slice(&MAGIC);
        out.push(0x81); // V=2, P=0, X=0, CC=1
        out.push(0x80 | (payload_type & 0x7f)); // M=1, PT
        out.extend_from_slice(&seq.to_be_bytes());
        out.extend_from_slice(&super::encode_bcd(sim, 6));
        out.push(channel);
        let data_type: u8 = if is_keyframe { 0 } else { 1 };
        out.push(data_type << 4); // atomic subpacket (0x00)
        out.extend_from_slice(&timestamp_ms.to_be_bytes());
        out.extend_from_slice(&40u16.to_be_bytes()); // last I-frame interval
        out.extend_from_slice(&40u16.to_be_bytes()); // last frame interval
        out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    pub fn extract_packet(buf: &mut Vec<u8>) -> Option<Jt1078Packet> {
        let pos = buf.windows(4).position(|w| w == MAGIC)?;
        if pos > 0 {
            buf.drain(..pos);
        }
        if buf.len() < 18 {
            return None;
        }
        let payload_type = buf[5] & 0x7f;
        let seq = u16::from_be_bytes([buf[6], buf[7]]);
        let sim = decode_bcd(&buf[8..14]);
        let channel = buf[14];
        let data_type = (buf[15] >> 4) & 0x0f;
        let subpacket_flag = buf[15] & 0x0f;

        let (header_len, timestamp_ms) = match data_type {
            0..=2 => {
                // Video: 8-byte timestamp + 2 last I + 2 last frame + 2 body len = 30 bytes header
                if buf.len() < 30 {
                    return None;
                }
                let ts = u64::from_be_bytes(buf[16..24].try_into().unwrap());
                (30usize, ts)
            }
            3 => {
                // Audio: 8-byte timestamp + 2 body len = 26 bytes header
                if buf.len() < 26 {
                    return None;
                }
                let ts = u64::from_be_bytes(buf[16..24].try_into().unwrap());
                (26usize, ts)
            }
            _ => {
                // Transparent: 2 body len = 18 bytes header
                (18usize, 0)
            }
        };
        let body_len = u16::from_be_bytes([buf[header_len - 2], buf[header_len - 1]]) as usize;
        if buf.len() < header_len + body_len {
            return None;
        }
        let frame: Vec<u8> = buf.drain(..header_len + body_len).collect();
        Some(Jt1078Packet {
            sim,
            channel,
            payload_type,
            seq,
            data_type,
            subpacket_flag,
            timestamp_ms,
            payload: frame[header_len..].to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jt808_2013_2019_escape_location_and_1078_roundtrip() {
        // 2019 packet with escape bytes (0x7e and 0x7d) in body!
        let pkt = Packet {
            msg_id: MSG_AUTH,
            version_2019: true,
            phone: "013800138000".into(),
            seq: 7,
            body: vec![0x7e, 0x7d, b'O', b'K'],
        };
        let wire = encode_packet(&pkt);
        let mut stream = wire.clone();
        let frame = extract_frame(&mut stream).unwrap();
        let dec = decode_packet(&frame).unwrap();
        assert_eq!(dec.msg_id, MSG_AUTH);
        assert!(dec.version_2019);
        assert_eq!(dec.phone, "00000000013800138000");
        assert_eq!(dec.body, vec![0x7e, 0x7d, b'O', b'K']);

        // 2013 location report roundtrip.
        let loc = LocationReport {
            alarm_flags: 1,
            status_flags: 2,
            latitude: 39.90923,
            longitude: 116.397428,
            altitude: 42.0,
            speed_kmh: 55.5,
            direction: 90.0,
            recorded_at: "2026-12-25T10:30:00".into(),
        };
        let loc_body = encode_location(&loc, "261225103000");
        let loc_dec = decode_location(&loc_body).unwrap();
        assert_eq!(loc_dec.alarm_flags, 1);
        assert!((loc_dec.latitude - 39.90923).abs() < 1e-5);
        assert!((loc_dec.longitude - 116.397428).abs() < 1e-5);
        assert_eq!(loc_dec.recorded_at, "2026-12-25T10:30:00");

        // JT/T 1078 video RTP extraction.
        let mut rtp_buf = rtp1078::encode_video_packet(
            "013800138000",
            1,
            98,
            12,
            true,
            123456,
            &[0, 0, 0, 1, 0x67],
        );
        let rtp = rtp1078::extract_packet(&mut rtp_buf).unwrap();
        assert_eq!(rtp.sim, "013800138000");
        assert_eq!(rtp.channel, 1);
        assert_eq!(rtp.payload_type, 98);
        assert_eq!(rtp.data_type, 0);
        assert_eq!(rtp.payload, vec![0, 0, 0, 1, 0x67]);
    }
}
