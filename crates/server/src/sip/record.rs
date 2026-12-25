//! GB/T 28181 RecordInfo batched search and MANSRTSP SIP INFO formatting.
use super::*;
use crate::Code;
use roxmltree::Node;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

pub use wvp_sip::time::iso_to_epoch;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecordItem {
    pub device_id: String,
    pub name: String,
    pub file_path: String,
    pub start_time: String,
    pub end_time: String,
    pub start_epoch: i64,
    pub end_epoch: i64,
    pub rec_type: String,
    pub file_size: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct RecordQueryResult {
    pub items: Vec<RecordItem>,
    pub complete: bool,
    pub partial: bool,
    pub total: usize,
}

pub(super) struct RecordBatch {
    last: Instant,
    start: Instant,
    total: Option<usize>,
    items: HashMap<(String, String, String), RecordItem>,
    tx: Option<oneshot::Sender<RecordQueryResult>>,
}

impl RecordBatch {
    fn resolve(&mut self, complete: bool) {
        let Some(tx) = self.tx.take() else {
            return;
        };
        let mut items: Vec<RecordItem> = self.items.values().cloned().collect();
        items.sort_by_key(|i| (i.start_epoch, i.end_epoch));
        let total = self.total.unwrap_or(items.len());
        let partial = !complete && !items.is_empty();
        let _ = tx.send(RecordQueryResult {
            items,
            complete,
            partial,
            total,
        });
    }
}

pub async fn begin_query(
    state: &Shared,
    device: &str,
    channel: &str,
    start_time: &str,
    end_time: &str,
) -> Result<(u32, oneshot::Receiver<RecordQueryResult>), Code> {
    let start_epoch = iso_to_epoch(start_time).ok_or(Code::BAD_REQUEST)?;
    let end_epoch = iso_to_epoch(end_time).ok_or(Code::BAD_REQUEST)?;
    if end_epoch <= start_epoch {
        return Err(Code::BAD_REQUEST);
    }
    let sn = rand::random::<u32>() % 999_999 + 1;
    let (tx, rx) = oneshot::channel();
    let (sender, peer, platform, realm, local) = {
        let mut s = state.write().await;
        let reg = s
            .devices
            .get(device)
            .and_then(Option::as_ref)
            .filter(|r| r.online(Instant::now()))
            .ok_or(Code::CONFLICT)?;
        let peer = reg.peer;
        let (out, platform, realm, local) = s.sender.clone().ok_or(Code::CONFLICT)?;
        let now = Instant::now();
        s.record_queries.insert(
            (device.to_owned(), sn),
            RecordBatch {
                last: now,
                start: now,
                total: None,
                items: HashMap::new(),
                tx: Some(tx),
            },
        );
        (out, peer, platform, realm, local)
    };
    let tag = rand::random::<u64>();
    let body = format!(
        "<?xml version=\"1.0\"?>\r\n<Query><CmdType>RecordInfo</CmdType><SN>{sn}</SN><DeviceID>{channel}</DeviceID><StartTime>{start_time}</StartTime><EndTime>{end_time}</EndTime><Secrecy>0</Secrecy><Type>all</Type></Query>\r\n"
    );
    let protocol = peer.protocol();
    let remote = peer.addr;
    let len = body.len();
    let packet = format!(
        "MESSAGE sip:{channel}@{remote} SIP/2.0\r\nVia: SIP/2.0/{protocol} {local};branch=z9hG4bK{tag};rport\r\nMax-Forwards: 70\r\nFrom: <sip:{platform}@{realm}>;tag={tag}\r\nTo: <sip:{channel}@{realm}>\r\nCall-ID: {tag}@{local}\r\nCSeq: {sn} MESSAGE\r\nContent-Type: Application/MANSCDP+xml\r\nContent-Length: {len}\r\n\r\n{body}"
    );
    if sender.try_send((peer, packet)).is_err() {
        state.write().await.record_queries.remove(&(device.to_owned(), sn));
        return Err(Code::SERVICE_UNAVAILABLE);
    }
    Ok((sn, rx))
}

fn xml_text<'a>(node: Node<'a, '_>, key: &str) -> Option<&'a str> {
    node.children()
        .find(|c| c.has_tag_name(key))?
        .text()
        .map(str::trim)
}

impl Registrar {
    pub(super) async fn receive_record_info(
        &self,
        device_id: &str,
        body: &str,
    ) -> Option<&'static str> {
        let xml = roxmltree::Document::parse(body).ok()?;
        let root = xml.root_element();
        if !root.has_tag_name("Response") || xml_text(root, "CmdType")? != "RecordInfo" {
            return None;
        }
        let sn = xml_text(root, "SN")?.parse::<u32>().ok()?;
        let total = xml_text(root, "SumNum")?.parse::<usize>().ok()?;
        if total > 10_000 {
            return Some("413 Request Entity Too Large");
        }
        let mut parsed = Vec::new();
        if let Some(list) = root.children().find(|n| n.has_tag_name("RecordList")) {
            for node in list.children().filter(Node::is_element) {
                if !node.has_tag_name("Item") {
                    continue;
                }
                let start_time = xml_text(node, "StartTime").unwrap_or_default().to_owned();
                let end_time = xml_text(node, "EndTime").unwrap_or_default().to_owned();
                let start_epoch = iso_to_epoch(&start_time).unwrap_or(0);
                let end_epoch = iso_to_epoch(&end_time).unwrap_or(0);
                let file_path = xml_text(node, "FilePath").unwrap_or_default().to_owned();
                let item = RecordItem {
                    device_id: xml_text(node, "DeviceID")
                        .unwrap_or(device_id)
                        .to_owned(),
                    name: xml_text(node, "Name").unwrap_or_default().to_owned(),
                    file_path,
                    start_time,
                    end_time,
                    start_epoch,
                    end_epoch,
                    rec_type: xml_text(node, "Type").unwrap_or("all").to_owned(),
                    file_size: xml_text(node, "FileSize")
                        .and_then(|s| s.parse::<i64>().ok())
                        .unwrap_or(0),
                };
                parsed.push(item);
            }
        }
        let mut s = self.presence.write().await;
        let key = (device_id.to_owned(), sn);
        let Some(batch) = s.record_queries.get_mut(&key) else {
            return Some("200 OK");
        };
        batch.total.get_or_insert(total);
        let now = Instant::now();
        for item in parsed {
            let dedup = (
                item.start_time.clone(),
                item.end_time.clone(),
                item.file_path.clone(),
            );
            if batch.items.insert(dedup, item).is_none() {
                batch.last = now;
            }
        }
        if batch.items.len() >= total {
            batch.resolve(true);
            s.record_queries.remove(&key);
        }
        Some("200 OK")
    }
}

pub(super) fn flush_expired_queries(state: &mut Presence, now: Instant) {
    let expired: Vec<(String, u32)> = state
        .record_queries
        .iter()
        .filter(|(_, b)| {
            now.duration_since(b.last) >= Duration::from_secs(8)
                || now.duration_since(b.start) >= Duration::from_secs(60)
        })
        .map(|(k, _)| k.clone())
        .collect();
    for key in expired {
        if let Some(mut b) = state.record_queries.remove(&key) {
            b.resolve(false);
        }
    }
}

pub fn format_mansrtsp(
    action: &str,
    scale: Option<f64>,
    offset_secs: Option<u64>,
    cseq: u32,
) -> Result<String, Code> {
    match action {
        "pause" => Ok(format!(
            "PAUSE MANSRTSP/1.0\r\nCSeq: {cseq}\r\nPauseTime: now\r\n"
        )),
        "play" => Ok(format!(
            "PLAY MANSRTSP/1.0\r\nCSeq: {cseq}\r\nRange: npt=now-\r\n"
        )),
        "scale" => {
            let s = scale.ok_or(Code::BAD_REQUEST)?;
            let ok = s.is_finite()
                && ((0.5..=4.0).contains(&s) || (-4.0..=-1.0).contains(&s));
            if !ok {
                return Err(Code::BAD_REQUEST);
            }
            Ok(format!(
                "PLAY MANSRTSP/1.0\r\nCSeq: {cseq}\r\nScale: {s:.1}\r\n"
            ))
        }
        "reverse" => {
            let s = scale.unwrap_or(-1.0);
            if !s.is_finite() || !(-4.0..=-1.0).contains(&s) {
                return Err(Code::BAD_REQUEST);
            }
            Ok(format!(
                "PLAY MANSRTSP/1.0\r\nCSeq: {cseq}\r\nScale: {s:.1}\r\n"
            ))
        }
        "keyframe" => {
            let s = scale.unwrap_or(4.0);
            let ok = s.is_finite()
                && ((1.0..=8.0).contains(&s) || (-4.0..=-1.0).contains(&s));
            if !ok {
                return Err(Code::BAD_REQUEST);
            }
            Ok(format!(
                "PLAY MANSRTSP/1.0\r\nCSeq: {cseq}\r\nScale: {s:.1}\r\nX-Keyframe-Only: 1\r\n"
            ))
        }
        "seek" => {
            let off = offset_secs.ok_or(Code::BAD_REQUEST)?;
            Ok(format!(
                "PLAY MANSRTSP/1.0\r\nCSeq: {cseq}\r\nRange: npt={off}-\r\n"
            ))
        }
        _ => Err(Code::BAD_REQUEST),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t19_mansrtsp_supports_reverse_negative_scale_and_keyframe() {
        let rev = format_mansrtsp("scale", Some(-2.0), None, 3).unwrap();
        assert!(rev.contains("Scale: -2.0"));
        assert!(format_mansrtsp("scale", Some(-5.0), None, 3).is_err());
        assert!(format_mansrtsp("scale", Some(0.0), None, 3).is_err());
        let rev_cmd = format_mansrtsp("reverse", Some(-1.0), None, 4).unwrap();
        assert!(rev_cmd.contains("Scale: -1.0"));
        let kf = format_mansrtsp("keyframe", Some(4.0), None, 5).unwrap();
        assert!(kf.contains("X-Keyframe-Only: 1"));
    }
}
