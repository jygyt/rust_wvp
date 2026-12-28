//! GB/T 28181-2022 SIP MESSAGE outbound senders and inbound response read-back parser.
use super::*;
use crate::Code;
use roxmltree::Node;
use wvp_sip::gb2022;

fn xml_text<'a>(node: Node<'a, '_>, key: &str) -> Option<&'a str> {
    node.children()
        .find(|c| c.has_tag_name(key))?
        .text()
        .map(str::trim)
}

pub async fn send_xml(
    state: &Shared,
    device: &str,
    channel_code: &str,
    sn: u32,
    body: &str,
) -> Result<(), Code> {
    let s = state.read().await;
    let peer = s
        .devices
        .get(device)
        .and_then(Option::as_ref)
        .filter(|r| r.online(Instant::now()))
        .ok_or(Code::CONFLICT)?
        .peer;
    let (out, platform, realm, local) = s.sender.clone().ok_or(Code::CONFLICT)?;
    let tag = rand::random::<u64>();
    let protocol = peer.protocol();
    let remote = peer.addr;
    let len = body.len();
    let packet = format!(
        "MESSAGE sip:{channel_code}@{remote} SIP/2.0\r\nVia: SIP/2.0/{protocol} {local};branch=z9hG4bK{tag};rport\r\nMax-Forwards: 70\r\nFrom: <sip:{platform}@{realm}>;tag={tag}\r\nTo: <sip:{channel_code}@{realm}>\r\nCall-ID: {tag}@{local}\r\nCSeq: {sn} MESSAGE\r\nContent-Type: Application/MANSCDP+xml\r\nContent-Length: {len}\r\n\r\n{body}"
    );
    out.try_send((peer, packet))
        .map_err(|_| Code::SERVICE_UNAVAILABLE)
}

impl Registrar {
    pub(super) async fn receive_gb2022_response(
        &self,
        device_id: &str,
        body: &str,
    ) -> Option<&'static str> {
        let doc = roxmltree::Document::parse(body).ok()?;
        let root = doc.root_element();
        if !(root.has_tag_name("Response") || root.has_tag_name("Notify")) {
            return None;
        }
        let cmd = xml_text(root, "CmdType")?;
        if !matches!(
            cmd,
            "PTZPosition" | "ConfigDownload" | "DeviceConfig" | "DeviceUpgrade"
        ) {
            return None;
        }

        // Device-level 2022 ops responses/notifications (Upgrade / SDCardStatus / RecordPlanOpt / AlarmParamOpt)
        if cmd == "DeviceUpgrade" {
            let notif = gb2022::parse_upgrade_notify_xml(body)?;
            let _ = wvp_storage::db::query(
                "INSERT OR IGNORE INTO device_gb2022_ops(device_id) VALUES(?)",
            )
            .bind(device_id)
            .execute(&self.db)
            .await;
            let _ = wvp_storage::db::query(
                "UPDATE device_gb2022_ops SET upgrade_status=?,upgrade_progress=?,upgrade_message=?,updated=CURRENT_TIMESTAMP WHERE device_id=?",
            )
            .bind(&notif.status)
            .bind(i64::from(notif.progress))
            .bind(&notif.message)
            .bind(device_id)
            .execute(&self.db)
            .await;
            return Some("200 OK");
        }

        let mut handled_ops = false;
        if let Some(cards) = gb2022::parse_sd_status_xml(body)
            && let Ok(raw) = serde_json::to_string(&cards)
        {
            let _ = wvp_storage::db::query(
                "INSERT OR IGNORE INTO device_gb2022_ops(device_id) VALUES(?)",
            )
            .bind(device_id)
            .execute(&self.db)
            .await;
            let _ = wvp_storage::db::query(
                "UPDATE device_gb2022_ops SET sd_cards_json=?,updated=CURRENT_TIMESTAMP WHERE device_id=?",
            )
            .bind(raw)
            .bind(device_id)
            .execute(&self.db)
            .await;
            handled_ops = true;
        }
        if let Some(rec) = gb2022::parse_device_record_config_xml(body)
            && let Ok(raw) = serde_json::to_string(&rec)
        {
            let _ = wvp_storage::db::query(
                "INSERT OR IGNORE INTO device_gb2022_ops(device_id) VALUES(?)",
            )
            .bind(device_id)
            .execute(&self.db)
            .await;
            let _ = wvp_storage::db::query(
                "UPDATE device_gb2022_ops SET device_record_json=?,updated=CURRENT_TIMESTAMP WHERE device_id=?",
            )
            .bind(raw)
            .bind(device_id)
            .execute(&self.db)
            .await;
            handled_ops = true;
        }
        if let Some(alm) = gb2022::parse_device_alarm_config_xml(body)
            && let Ok(raw) = serde_json::to_string(&alm)
        {
            let _ = wvp_storage::db::query(
                "INSERT OR IGNORE INTO device_gb2022_ops(device_id) VALUES(?)",
            )
            .bind(device_id)
            .execute(&self.db)
            .await;
            let _ = wvp_storage::db::query(
                "UPDATE device_gb2022_ops SET device_alarm_json=?,updated=CURRENT_TIMESTAMP WHERE device_id=?",
            )
            .bind(raw)
            .bind(device_id)
            .execute(&self.db)
            .await;
            handled_ops = true;
        }
        if handled_ops {
            return Some("200 OK");
        }

        let target_code = xml_text(root, "DeviceID").unwrap_or(device_id);
        let channel_id: Option<String> = wvp_storage::db::query_scalar(
            "SELECT channel_id FROM channels WHERE device_id=? AND code=? LIMIT 1",
        )
        .bind(device_id)
        .bind(target_code)
        .fetch_optional(&self.db)
        .await
        .ok()
        .flatten();
        let channel_id = match channel_id {
            Some(c) => c,
            None => wvp_storage::db::query_scalar::<String>(
                "SELECT channel_id FROM channels WHERE device_id=? ORDER BY code LIMIT 1",
            )
            .bind(device_id)
            .fetch_optional(&self.db)
            .await
            .ok()
            .flatten()?,
        };

        let _ = wvp_storage::db::query(
            "INSERT OR IGNORE INTO channel_gb2022_configs(channel_id) VALUES(?)",
        )
        .bind(&channel_id)
        .execute(&self.db)
        .await;

        if cmd == "PTZPosition" {
            let pos = gb2022::parse_ptz_position_xml(body)?;
            let _ = wvp_storage::db::query(
                "UPDATE channel_gb2022_configs SET ptz_pan=?,ptz_tilt=?,ptz_zoom=?,updated=CURRENT_TIMESTAMP WHERE channel_id=?",
            )
            .bind(pos.pan)
            .bind(pos.tilt)
            .bind(pos.zoom)
            .bind(&channel_id)
            .execute(&self.db)
            .await;
            return Some("200 OK");
        }

        if let Some(enc) = gb2022::parse_video_encode_xml(body)
            && let Ok(raw) = serde_json::to_string(&enc)
        {
            let _ = wvp_storage::db::query(
                "UPDATE channel_gb2022_configs SET encode_json=?,updated=CURRENT_TIMESTAMP WHERE channel_id=?",
            )
            .bind(raw)
            .bind(&channel_id)
            .execute(&self.db)
            .await;
        }
        if let Some(osd) = gb2022::parse_osd_config_xml(body)
            && let Ok(raw) = serde_json::to_string(&osd)
        {
            let _ = wvp_storage::db::query(
                "UPDATE channel_gb2022_configs SET osd_json=?,updated=CURRENT_TIMESTAMP WHERE channel_id=?",
            )
            .bind(raw)
            .bind(&channel_id)
            .execute(&self.db)
            .await;
        }
        if let Some(mask) = gb2022::parse_mask_config_xml(body)
            && let Ok(raw) = serde_json::to_string(&mask)
        {
            let _ = wvp_storage::db::query(
                "UPDATE channel_gb2022_configs SET mask_json=?,updated=CURRENT_TIMESTAMP WHERE channel_id=?",
            )
            .bind(raw)
            .bind(&channel_id)
            .execute(&self.db)
            .await;
        }
        if let Some(flip) = gb2022::parse_image_flip_xml(body) {
            let _ = wvp_storage::db::query(
                "UPDATE channel_gb2022_configs SET flip_mode=?,updated=CURRENT_TIMESTAMP WHERE channel_id=?",
            )
            .bind(flip)
            .bind(&channel_id)
            .execute(&self.db)
            .await;
        }
        Some("200 OK")
    }
}
