//! GB/T 28181 Alarm and MobilePosition SUBSCRIBE builders & NOTIFY/MESSAGE parsers.
use super::*;
use roxmltree::Node;

fn text<'a>(node: Node<'a, '_>, key: &str) -> Option<&'a str> {
    node.children()
        .find(|c| c.has_tag_name(key))?
        .text()
        .map(str::trim)
}

pub(super) fn alarm_subscribe_packet(cfg: &Config, peer: Peer, id: &str) -> String {
    let sn = rand::random::<u32>() % 999_999 + 1;
    let body = format!(
        "<?xml version=\"1.0\"?>\r\n<Query><CmdType>Alarm</CmdType><SN>{sn}</SN><DeviceID>{id}</DeviceID><StartAlarmPriority>0</StartAlarmPriority><EndAlarmPriority>0</EndAlarmPriority><AlarmMethod>0</AlarmMethod></Query>\r\n"
    );
    let tag = rand::random::<u64>();
    let from = &cfg.platform_id;
    let realm = &cfg.realm;
    let local = cfg.listen;
    let protocol = peer.protocol();
    let remote = peer.addr;
    let len = body.len();
    format!(
        "SUBSCRIBE sip:{id}@{remote} SIP/2.0\r\nVia: SIP/2.0/{protocol} {local};branch=z9hG4bK{tag};rport\r\nMax-Forwards: 70\r\nFrom: <sip:{from}@{realm}>;tag={tag}\r\nTo: <sip:{id}@{realm}>\r\nCall-ID: {tag}@{local}\r\nCSeq: {sn} SUBSCRIBE\r\nContact: <sip:{from}@{local}>\r\nEvent: Alarm;id={sn}\r\nExpires: 3600\r\nContent-Type: Application/MANSCDP+xml\r\nContent-Length: {len}\r\n\r\n{body}"
    )
}

pub(super) fn position_subscribe_packet(
    cfg: &Config,
    peer: Peer,
    id: &str,
    interval: u32,
) -> String {
    let sn = rand::random::<u32>() % 999_999 + 1;
    let body = format!(
        "<?xml version=\"1.0\"?>\r\n<Query><CmdType>MobilePosition</CmdType><SN>{sn}</SN><DeviceID>{id}</DeviceID><Interval>{interval}</Interval></Query>\r\n"
    );
    let tag = rand::random::<u64>();
    let from = &cfg.platform_id;
    let realm = &cfg.realm;
    let local = cfg.listen;
    let protocol = peer.protocol();
    let remote = peer.addr;
    let len = body.len();
    format!(
        "SUBSCRIBE sip:{id}@{remote} SIP/2.0\r\nVia: SIP/2.0/{protocol} {local};branch=z9hG4bK{tag};rport\r\nMax-Forwards: 70\r\nFrom: <sip:{from}@{realm}>;tag={tag}\r\nTo: <sip:{id}@{realm}>\r\nCall-ID: {tag}@{local}\r\nCSeq: {sn} SUBSCRIBE\r\nContact: <sip:{from}@{local}>\r\nEvent: MobilePosition;id={sn}\r\nExpires: 3600\r\nContent-Type: Application/MANSCDP+xml\r\nContent-Length: {len}\r\n\r\n{body}"
    )
}

impl Registrar {
    pub(super) async fn receive_alarm_or_position(
        &self,
        id: &str,
        body: &str,
    ) -> Option<&'static str> {
        let xml = roxmltree::Document::parse(body).ok()?;
        let root = xml.root_element();
        if !root.has_tag_name("Notify") {
            return None;
        }
        match text(root, "CmdType")? {
            "Alarm" => {
                let target_code = text(root, "DeviceID").unwrap_or(id).to_owned();
                let alarm_time = text(root, "AlarmTime").unwrap_or_default().to_owned();
                let alarm_epoch = crate::alarm::parse_time_epoch(&alarm_time);
                let info_type = root
                    .children()
                    .find(|n| n.has_tag_name("Info"))
                    .and_then(|n| text(n, "AlarmType"))
                    .unwrap_or_default()
                    .to_owned();
                let ev = crate::alarm::AlarmEvent {
                    device_id: id.to_owned(),
                    channel_code: target_code,
                    alarm_time,
                    alarm_epoch,
                    alarm_priority: text(root, "AlarmPriority").unwrap_or("1").to_owned(),
                    alarm_method: text(root, "AlarmMethod").unwrap_or("1").to_owned(),
                    alarm_type: info_type,
                    description: text(root, "AlarmDescription")
                        .unwrap_or_default()
                        .chars()
                        .take(256)
                        .collect(),
                    longitude: text(root, "Longitude").and_then(|v| v.parse().ok()),
                    latitude: text(root, "Latitude").and_then(|v| v.parse().ok()),
                };
                let ctx = self.presence.read().await.alarm_ctx.clone();
                if let Some((pool, live)) = ctx {
                    let _ = pool.ingest_alarm(&self.db, &live, ev).await;
                } else {
                    let _ = crate::alarm::ingest_alarm_plain(&self.db, ev).await;
                }
                Some("200 OK")
            }
            "MobilePosition" => {
                let target_code = text(root, "DeviceID").unwrap_or(id).to_owned();
                let Some(lng) = text(root, "Longitude").and_then(|v| v.parse::<f64>().ok()) else {
                    return Some("400 Bad Request");
                };
                let Some(lat) = text(root, "Latitude").and_then(|v| v.parse::<f64>().ok()) else {
                    return Some("400 Bad Request");
                };
                let recorded_at = text(root, "Time").unwrap_or_default().to_owned();
                let recorded_epoch = crate::alarm::parse_time_epoch(&recorded_at);
                let ok = crate::alarm::ingest_position(
                    &self.db,
                    crate::alarm::PositionEvent {
                        device_id: id.to_owned(),
                        channel_code: target_code,
                        longitude: lng,
                        latitude: lat,
                        speed: text(root, "Speed")
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(0.0),
                        direction: text(root, "Direction")
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(0.0),
                        altitude: text(root, "Altitude")
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(0.0),
                        recorded_at,
                        recorded_epoch,
                    },
                )
                .await;
                Some(if ok { "200 OK" } else { "400 Bad Request" })
            }
            _ => None,
        }
    }
}
