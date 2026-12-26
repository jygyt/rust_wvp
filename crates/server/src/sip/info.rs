use super::*;
use roxmltree::Node;

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (y + i64::from(m <= 2), m, d)
}

/// Returns GB/T 28181 ISO-8601 UTC timestamp for the SIP `Date` header.
pub(super) fn date_header() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs() as i64;
    let days = total_secs.div_euclid(86_400);
    let sod = total_secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = sod / 3600;
    let minute = (sod % 3600) / 60;
    let second = sod % 60;
    let millis = dur.subsec_millis();
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}")
}

fn text<'a>(node: Node<'a, '_>, key: &str) -> Option<&'a str> {
    node.children()
        .find(|c| c.has_tag_name(key))?
        .text()
        .map(str::trim)
}

pub(super) fn query_packet(config: &Config, peer: Peer, id: &str, cmd: &str) -> String {
    let sn = rand::random::<u32>() % 999_999 + 1;
    let body = format!(
        "<?xml version=\"1.0\"?>\r\n<Query><CmdType>{cmd}</CmdType><SN>{sn}</SN><DeviceID>{id}</DeviceID></Query>\r\n"
    );
    let tag = rand::random::<u64>();
    let from = &config.platform_id;
    let realm = &config.realm;
    let local = config.listen;
    let protocol = peer.protocol();
    let remote = peer.addr;
    let len = body.len();
    format!(
        "MESSAGE sip:{id}@{remote} SIP/2.0\r\nVia: SIP/2.0/{protocol} {local};branch=z9hG4bK{tag};rport\r\nMax-Forwards: 70\r\nFrom: <sip:{from}@{realm}>;tag={tag}\r\nTo: <sip:{id}@{realm}>\r\nCall-ID: {tag}@{local}\r\nCSeq: {sn} MESSAGE\r\nContent-Type: Application/MANSCDP+xml\r\nContent-Length: {len}\r\n\r\n{body}"
    )
}

impl Registrar {
    pub(super) async fn receive_info_or_status(
        &self,
        id: &str,
        body: &str,
    ) -> Option<&'static str> {
        let xml = roxmltree::Document::parse(body).ok()?;
        let root = xml.root_element();
        if !root.has_tag_name("Response") || text(root, "DeviceID")? != id {
            return None;
        }
        match text(root, "CmdType")? {
            "DeviceInfo" => {
                if text(root, "Result").is_some_and(|r| !r.eq_ignore_ascii_case("OK")) {
                    return Some("200 OK");
                }
                let manufacturer: String = text(root, "Manufacturer")
                    .unwrap_or_default()
                    .chars()
                    .take(80)
                    .collect();
                let model: String = text(root, "Model")
                    .unwrap_or_default()
                    .chars()
                    .take(80)
                    .collect();
                let firmware: String = text(root, "Firmware")
                    .unwrap_or_default()
                    .chars()
                    .take(80)
                    .collect();
                let max_channels: i64 = text(root, "Channel")
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(0)
                    .clamp(0, 100_000);
                let ok = wvp_storage::db::query(
                    "UPDATE devices SET manufacturer=?,model=?,firmware=?,max_channels=?,info_updated=CURRENT_TIMESTAMP WHERE id=?",
                )
                .bind(manufacturer)
                .bind(model)
                .bind(firmware)
                .bind(max_channels)
                .bind(id)
                .execute(&self.db)
                .await
                .is_ok();
                Some(if ok {
                    "200 OK"
                } else {
                    "500 Server Internal Error"
                })
            }
            "DeviceStatus" => {
                let status: String = text(root, "Status")
                    .or_else(|| text(root, "Online"))
                    .unwrap_or_default()
                    .chars()
                    .take(32)
                    .collect();
                let reason: String = text(root, "Reason")
                    .unwrap_or_default()
                    .chars()
                    .take(120)
                    .collect();
                let ok = wvp_storage::db::query(
                    "UPDATE devices SET device_status=?,device_reason=?,status_updated=CURRENT_TIMESTAMP WHERE id=?",
                )
                .bind(status)
                .bind(reason)
                .bind(id)
                .execute(&self.db)
                .await
                .is_ok();
                Some(if ok {
                    "200 OK"
                } else {
                    "500 Server Internal Error"
                })
            }
            _ => None,
        }
    }
}
