//! GB/T 28181 SIP protocol utilities: packet sanitization, PTZCmd codec, XML escaping, and time conversion.

pub mod gb2022;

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
            if matches!(
                lower.as_str(),
                "authorization" | "proxy-authorization" | "cookie" | "set-cookie"
            ) {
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

pub fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn declared_gb_charset(raw: &[u8], content_type: Option<&str>) -> Option<bool> {
    let parse_charset = |cs: &str| -> Option<bool> {
        let lower = cs.trim().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "gb2312" | "gbk" | "gb18030" | "gb_2312-80" | "csgb2312"
        ) {
            Some(true)
        } else if matches!(lower.as_str(), "utf-8" | "utf8") {
            Some(false)
        } else {
            None
        }
    };
    if let Some(ct) = content_type {
        let lower = ct.to_ascii_lowercase();
        if let Some(pos) = lower.find("charset=") {
            let cs = lower[pos + 8..]
                .trim()
                .trim_matches(|c| c == '"' || c == '\'')
                .split([';', ' ', '\t', '\r', '\n'])
                .next()
                .unwrap_or("");
            if let Some(res) = parse_charset(cs) {
                return Some(res);
            }
        }
    }
    let body_slice = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|off| &raw[off + 4..])
        .unwrap_or(raw);
    let head =
        String::from_utf8_lossy(&body_slice[..body_slice.len().min(256)]).to_ascii_lowercase();
    if let Some(xml_start) = head.find("<?xml")
        && let Some(xml_end) = head[xml_start..].find("?>")
    {
        let prolog = &head[xml_start..xml_start + xml_end];
        if let Some(enc_pos) = prolog.find("encoding") {
            let after = prolog[enc_pos + 8..].trim_start();
            if let Some(after_eq) = after.strip_prefix('=') {
                let val = after_eq.trim_start();
                let enc = if let Some(q @ ('"' | '\'')) = val.chars().next() {
                    val[1..].split(q).next().unwrap_or("")
                } else {
                    val.split_whitespace().next().unwrap_or("")
                };
                if let Some(res) = parse_charset(enc) {
                    return Some(res);
                }
            }
        }
    }
    None
}

fn looks_like_gb_misdecoded_as_utf8(s: &str) -> bool {
    let mut suspicious = 0usize;
    let mut cjk = 0usize;
    for ch in s.chars() {
        let cp = ch as u32;
        if (0x4E00..=0x9FFF).contains(&cp) {
            cjk += 1;
        } else if (0x00C0..=0x036F).contains(&cp) || (0x0400..=0x052F).contains(&cp) {
            suspicious += 1;
        }
    }
    suspicious > 0 && cjk == 0
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| (0x4E00..=0x9FFF).contains(&(c as u32)))
}

/// Decode a GB/T 28181 SIP/XML body with charset awareness:
/// honors explicit `GB2312`/`GBK`/`GB18030` declarations (in `Content-Type` or XML prolog)
/// BEFORE trying UTF-8, and rescues undeclared GB2312 payloads whose bytes coincidentally
/// form valid 2-byte UTF-8 Latin/diacritic sequences (e.g. `"前台"` = `C7 B0 CC A8` -> `"ǰ̨"`).
pub fn decode_sip_body<'a>(
    raw: &'a [u8],
    content_type: Option<&str>,
) -> Option<std::borrow::Cow<'a, str>> {
    match declared_gb_charset(raw, content_type) {
        Some(true) => {
            if let Some(decoded) =
                encoding_rs::GB18030.decode_without_bom_handling_and_without_replacement(raw)
            {
                return Some(decoded);
            }
            if let Ok(s) = std::str::from_utf8(raw) {
                return Some(std::borrow::Cow::Borrowed(s));
            }
            Some(encoding_rs::GB18030.decode(raw).0)
        }
        Some(false) => match std::str::from_utf8(raw) {
            Ok(s) => Some(std::borrow::Cow::Borrowed(s)),
            Err(_) => encoding_rs::GB18030.decode_without_bom_handling_and_without_replacement(raw),
        },
        None => match std::str::from_utf8(raw) {
            Ok(s) => {
                if looks_like_gb_misdecoded_as_utf8(s)
                    && let Some(gb) = encoding_rs::GB18030
                        .decode_without_bom_handling_and_without_replacement(raw)
                    && has_cjk(&gb)
                {
                    return Some(gb);
                }
                Some(std::borrow::Cow::Borrowed(s))
            }
            Err(_) => encoding_rs::GB18030.decode_without_bom_handling_and_without_replacement(raw),
        },
    }
}

pub fn decode_gb_or_utf8(raw: &[u8]) -> String {
    let ct = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .and_then(|off| std::str::from_utf8(&raw[..off]).ok())
        .and_then(|head| {
            head.split("\r\n").find_map(|line| {
                let (k, v) = line.split_once(':')?;
                let k = k.trim();
                (k.eq_ignore_ascii_case("content-type") || k.eq_ignore_ascii_case("c"))
                    .then_some(v.trim())
            })
        });
    decode_sip_body(raw, ct)
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_else(|| encoding_rs::GB18030.decode(raw).0.into_owned())
}

pub mod ptz {
    pub fn finalize_cmd(mut bytes: [u8; 8]) -> String {
        bytes[7] = bytes[..7].iter().fold(0u8, |sum, x| sum.wrapping_add(*x));
        bytes.iter().map(|b| format!("{b:02X}")).collect()
    }

    pub fn encode(direction: &str, speed: u8) -> Option<String> {
        let command = match direction {
            "left" => 2,
            "right" => 1,
            "up" => 8,
            "down" => 4,
            "up-left" => 10,
            "up-right" => 9,
            "down-left" => 6,
            "down-right" => 5,
            "in" => 16,
            "out" => 32,
            "stop" => 0,
            _ => return None,
        };
        let mut bytes = [0xa5u8, 0x0f, 1, command, 0, 0, 0, 0];
        if command & 3 != 0 {
            bytes[4] = speed;
        }
        if command & 12 != 0 {
            bytes[5] = speed;
        }
        if command & 48 != 0 {
            bytes[6] = (speed >> 4).max(1) << 4;
        }
        Some(finalize_cmd(bytes))
    }

    pub fn encode_preset(action: &str, preset_id: u8) -> Option<String> {
        if preset_id == 0 {
            return None;
        }
        let cmd = match action {
            "set" => 0x81,
            "call" => 0x82,
            "delete" => 0x83,
            _ => return None,
        };
        Some(finalize_cmd([
            0xa5, 0x0f, 0x01, cmd, 0x00, preset_id, 0x00, 0,
        ]))
    }

    pub fn encode_cruise(
        action: &str,
        group_id: u8,
        preset_id: Option<u8>,
        speed: Option<u16>,
        stay_secs: Option<u16>,
    ) -> Option<String> {
        match action {
            "add" => {
                let p = preset_id.filter(|&v| v > 0)?;
                Some(finalize_cmd([0xa5, 0x0f, 0x01, 0x84, group_id, p, 0x00, 0]))
            }
            "delete" => {
                let p = preset_id.unwrap_or(0);
                Some(finalize_cmd([0xa5, 0x0f, 0x01, 0x85, group_id, p, 0x00, 0]))
            }
            "speed" => {
                let s = speed.filter(|&v| (1..=4095).contains(&v))?;
                let low = (s & 0xff) as u8;
                let high = (((s >> 8) & 0x0f) as u8) << 4;
                Some(finalize_cmd([
                    0xa5, 0x0f, 0x01, 0x86, group_id, low, high, 0,
                ]))
            }
            "stay" => {
                let t = stay_secs.filter(|&v| (1..=4095).contains(&v))?;
                let low = (t & 0xff) as u8;
                let high = (((t >> 8) & 0x0f) as u8) << 4;
                Some(finalize_cmd([
                    0xa5, 0x0f, 0x01, 0x87, group_id, low, high, 0,
                ]))
            }
            "start" => Some(finalize_cmd([
                0xa5, 0x0f, 0x01, 0x88, group_id, 0x00, 0x00, 0,
            ])),
            "stop" => encode("stop", 0),
            _ => None,
        }
    }

    pub fn encode_aux(action: &str, speed: u8, aux_id: u8) -> Option<String> {
        let bytes = match action {
            "focus_far" => [0xa5, 0x0f, 0x01, 0x41, speed, 0x00, 0x00, 0],
            "focus_near" => [0xa5, 0x0f, 0x01, 0x42, speed, 0x00, 0x00, 0],
            "iris_in" => [0xa5, 0x0f, 0x01, 0x44, 0x00, speed, 0x00, 0],
            "iris_out" => [0xa5, 0x0f, 0x01, 0x48, 0x00, speed, 0x00, 0],
            "fi_stop" => [0xa5, 0x0f, 0x01, 0x40, 0x00, 0x00, 0x00, 0],
            "wiper_on" => [0xa5, 0x0f, 0x01, 0x8c, aux_id.max(1), 0x00, 0x00, 0],
            "wiper_off" => [0xa5, 0x0f, 0x01, 0x8d, aux_id.max(1), 0x00, 0x00, 0],
            _ => return None,
        };
        Some(finalize_cmd(bytes))
    }
}

pub mod time {
    fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
        let y = if m <= 2 { y - 1 } else { y };
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = (y - era * 400) as u64;
        let m = m as u64;
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (d as u64) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + (doe as i64) - 719_468
    }

    pub fn iso_to_epoch(raw: &str) -> Option<i64> {
        let s = raw.trim().trim_end_matches('Z');
        let (date, time) = s.split_once('T').or_else(|| s.split_once(' '))?;
        let time = time.split('.').next().unwrap_or(time);
        let mut dp = date.split('-');
        let y: i64 = dp.next()?.parse().ok()?;
        let m: u32 = dp.next()?.parse().ok()?;
        let d: u32 = dp.next()?.parse().ok()?;
        if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
            return None;
        }
        let mut tp = time.split(':');
        let h: i64 = tp.next()?.parse().ok()?;
        let min: i64 = tp.next()?.parse().ok()?;
        let sec: i64 = tp.next()?.parse().ok()?;
        if !(0..=23).contains(&h) || !(0..=59).contains(&min) || !(0..=59).contains(&sec) {
            return None;
        }
        Some(days_from_civil(y, m, d) * 86_400 + h * 3600 + min * 60 + sec)
    }

    pub fn epoch_to_iso(epoch: i64) -> String {
        let days = epoch.div_euclid(86_400);
        let secs = epoch.rem_euclid(86_400);
        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = (z - era * 146_097) as u64;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let y = yoe as i64 + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = if m <= 2 { y + 1 } else { y };
        let h = secs / 3600;
        let min = (secs % 3600) / 60;
        let s = secs % 60;
        format!("{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_ptz_and_iso_roundtrip() {
        let cleaned = sanitize_sip(
            "REGISTER sip:x SIP/2.0\r\nAuthorization: Digest response=\"secret\"\r\n\r\n<Password>p1</Password>",
        );
        assert!(
            !cleaned.contains("secret") && !cleaned.contains("p1"),
            "{cleaned}"
        );
        assert_eq!(
            ptz::encode("right", 32).as_deref(),
            Some("A50F0101200000D6")
        );
        let ep = time::iso_to_epoch("2026-12-25T10:30:00").unwrap();
        assert_eq!(time::epoch_to_iso(ep), "2026-12-25T10:30:00");
    }

    #[test]
    fn gb2312_utf8_collision_decodes_clean_chinese() {
        // Real camera case: "前台" in GB2312 is C7 B0 CC A8, which is ALSO valid UTF-8 ("ǰ̨")!
        let mut declared = b"<?xml version=\"1.0\" encoding=\"GB2312\"?><Response><Name>".to_vec();
        declared.extend_from_slice(&[0xC7, 0xB0, 0xCC, 0xA8]);
        declared.extend_from_slice(b"</Name></Response>");
        assert!(
            std::str::from_utf8(&declared).is_ok(),
            "precondition: bytes collide with UTF-8"
        );
        let decoded = decode_sip_body(&declared, None).unwrap();
        assert!(decoded.contains("<Name>前台</Name>"), "got: {decoded}");

        // Even without explicit encoding attribute in XML prolog, rescue GB2312 collision -> CJK.
        let mut undeclared = b"<?xml version=\"1.0\"?><Response><Name>".to_vec();
        undeclared.extend_from_slice(&[0xC7, 0xB0, 0xCC, 0xA8]);
        undeclared.extend_from_slice(b"</Name></Response>");
        let decoded2 = decode_sip_body(&undeclared, None).unwrap();
        assert!(decoded2.contains("<Name>前台</Name>"), "got: {decoded2}");

        // Explicit UTF-8 with Latin diacritics MUST remain UTF-8 untouched.
        let utf8_latin =
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Response><Name>Café</Name></Response>";
        assert_eq!(
            decode_sip_body(utf8_latin.as_bytes(), None).unwrap(),
            utf8_latin
        );
        // UTF-8 Chinese stays UTF-8 untouched.
        let utf8_zh = "<?xml version=\"1.0\"?><Response><Name>东门通道</Name></Response>";
        assert_eq!(decode_sip_body(utf8_zh.as_bytes(), None).unwrap(), utf8_zh);
    }
}
