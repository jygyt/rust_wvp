use super::*;
use crate::{App, Code, authorize, internal, token};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use serde_json::{Value, json};
use sqlx::Row;

#[derive(Deserialize)]
pub struct Control {
    pub lease: String,
    direction: String,
    speed: u8,
}
fn finalize_cmd(mut bytes: [u8; 8]) -> String {
    bytes[7] = bytes[..7].iter().fold(0u8, |sum, x| sum.wrapping_add(*x));
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}
fn encode(direction: &str, speed: u8) -> Option<String> {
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
        bytes[4] = speed
    }
    if command & 12 != 0 {
        bytes[5] = speed
    }
    if command & 48 != 0 {
        bytes[6] = (speed >> 4).max(1) << 4
    }
    Some(finalize_cmd(bytes))
}
fn encode_preset(action: &str, preset_id: u8) -> Option<String> {
    if preset_id == 0 {
        return None;
    }
    let cmd = match action {
        "set" => 0x81,
        "call" => 0x82,
        "delete" => 0x83,
        _ => return None,
    };
    Some(finalize_cmd([0xa5, 0x0f, 0x01, cmd, 0x00, preset_id, 0x00, 0]))
}
fn encode_cruise(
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
            Some(finalize_cmd([0xa5, 0x0f, 0x01, 0x86, group_id, low, high, 0]))
        }
        "stay" => {
            let t = stay_secs.filter(|&v| (1..=4095).contains(&v))?;
            let low = (t & 0xff) as u8;
            let high = (((t >> 8) & 0x0f) as u8) << 4;
            Some(finalize_cmd([0xa5, 0x0f, 0x01, 0x87, group_id, low, high, 0]))
        }
        "start" => Some(finalize_cmd([0xa5, 0x0f, 0x01, 0x88, group_id, 0x00, 0x00, 0])),
        "stop" => encode("stop", 0),
        _ => None,
    }
}
fn encode_aux(action: &str, speed: u8, aux_id: u8) -> Option<String> {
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
fn xml_message(sender: &Signaling, peer: Peer, channel: &str, sn: u32, body: &str) -> String {
    let (_, platform, realm, local) = sender;
    let tag = rand::random::<u64>();
    let protocol = peer.protocol();
    let remote = peer.addr;
    let len = body.len();
    format!(
        "MESSAGE sip:{channel}@{remote} SIP/2.0\r\nVia: SIP/2.0/{protocol} {local};branch=z9hG4bK{tag};rport\r\nMax-Forwards: 70\r\nFrom: <sip:{platform}@{realm}>;tag={tag}\r\nTo: <sip:{channel}@{realm}>\r\nCall-ID: {tag}@{local}\r\nCSeq: {sn} MESSAGE\r\nContent-Type: Application/MANSCDP+xml\r\nContent-Length: {len}\r\n\r\n{body}"
    )
}
fn message(sender: &Signaling, peer: Peer, channel: &str, command: &str) -> String {
    let sn = rand::random::<u32>() % 999999 + 1;
    let body = format!(
        "<?xml version=\"1.0\"?>\r\n<Control><CmdType>DeviceControl</CmdType><SN>{sn}</SN><DeviceID>{channel}</DeviceID><PTZCmd>{command}</PTZCmd><Info><ControlPriority>5</ControlPriority></Info></Control>\r\n"
    );
    xml_message(sender, peer, channel, sn, &body)
}

pub async fn forward_raw_cmd(
    presence: &Shared,
    device: &str,
    channel: &str,
    ptz_cmd: &str,
) -> bool {
    let clean = ptz_cmd.trim();
    if clean.is_empty() || clean.len() > 32 || !clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let (sender, peer) = {
        let s = presence.read().await;
        let Some(Some(reg)) = s.devices.get(device) else {
            return false;
        };
        if !reg.online(Instant::now()) {
            return false;
        }
        let Some(sender) = s.sender.clone() else {
            return false;
        };
        (sender, reg.peer)
    };
    let pkt = message(&sender, peer, channel, clean);
    sender.0.send((peer, pkt)).await.is_ok()
}
async fn send_xml(state: &Shared, device: &str, channel: &str, sn: u32, body: &str) -> Result<(), Code> {
    let s = state.read().await;
    let peer = s
        .devices
        .get(device)
        .and_then(Option::as_ref)
        .filter(|r| r.online(Instant::now()))
        .ok_or(Code::CONFLICT)?
        .peer;
    let sender = s.sender.clone().ok_or(Code::CONFLICT)?;
    let packet = xml_message(&sender, peer, channel, sn, body);
    sender
        .0
        .try_send((peer, packet))
        .map_err(|_| Code::SERVICE_UNAVAILABLE)
}
async fn send_ptz_cmd(state: &Shared, device: &str, channel: &str, command: &str) -> Result<(), Code> {
    let sn = rand::random::<u32>() % 999999 + 1;
    let body = format!(
        "<?xml version=\"1.0\"?>\r\n<Control><CmdType>DeviceControl</CmdType><SN>{sn}</SN><DeviceID>{channel}</DeviceID><PTZCmd>{command}</PTZCmd><Info><ControlPriority>5</ControlPriority></Info></Control>\r\n"
    );
    send_xml(state, device, channel, sn, &body).await
}
async fn resolve_channel(db: &SqlitePool, channel_id: &str) -> Result<(String, String), Code> {
    sqlx::query_as("SELECT device_id,code FROM channels WHERE channel_id=?")
        .bind(channel_id)
        .fetch_optional(db)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)
}
async fn pulse(state: &Shared, device: &str, channel: &str, command: &str) -> Result<(), Code> {
    let mut s = state.write().await;
    let peer = s
        .devices
        .get(device)
        .and_then(Option::as_ref)
        .filter(|r| r.online(Instant::now()))
        .ok_or(Code::CONFLICT)?
        .peer;
    let sender = s.sender.clone().ok_or(Code::CONFLICT)?;
    let key = (device.to_owned(), channel.to_owned());
    let stop = encode("stop", 0).unwrap();
    if command != stop && s.moving.contains(&key) {
        return Err(Code::CONFLICT);
    }
    let out = sender.0.clone();
    let packet = message(&sender, peer, channel, command);
    if command == stop {
        out.try_send((peer, packet))
            .map_err(|_| Code::SERVICE_UNAVAILABLE)?;
        return Ok(());
    }
    // Reserve the stop slot first. Browser disconnects cannot cancel the watchdog.
    let permit = out
        .clone()
        .try_reserve_owned()
        .map_err(|_| Code::SERVICE_UNAVAILABLE)?;
    out.try_send((peer, packet))
        .map_err(|_| Code::SERVICE_UNAVAILABLE)?;
    s.moving.insert(key.clone());
    let stop_packet = message(&sender, peer, channel, &stop);
    let state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(350)).await;
        permit.send((peer, stop_packet.clone()));
        if peer.connection.is_none() {
            tokio::time::sleep(Duration::from_millis(80)).await;
            let _ = out.try_send((peer, stop_packet));
        }
        state.write().await.moving.remove(&key);
    });
    Ok(())
}
pub async fn control(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<Control>,
) -> Result<Code, Code> {
    let actor = authorize(&a, &h, "ptz:control", &id).await?;
    authorize(&a, &h, "live:play", &id).await?;
    let command = encode(&p.direction, p.speed).ok_or(Code::BAD_REQUEST)?;
    let (device, channel): (String, String) =
        sqlx::query_as("SELECT device_id,code FROM channels WHERE channel_id=?")
            .bind(&id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?
            .ok_or(Code::NOT_FOUND)?;
    if !a.live.owns(&id, &p.lease, token(&h)?.as_str()).await {
        return Err(Code::FORBIDDEN);
    }
    pulse(&a.presence, &device, &channel, &command).await?;
    crate::audit::record(
        &a.db,
        &actor,
        "ptz.control",
        &id,
        &format!("dir={} speed={}", p.direction, p.speed),
    )
    .await;
    Ok(Code::ACCEPTED)
}

fn xml_field<'a>(node: roxmltree::Node<'a, '_>, key: &str) -> Option<&'a str> {
    node.children()
        .find(|c| c.has_tag_name(key))?
        .text()
        .map(str::trim)
}

impl Registrar {
    pub(super) async fn receive_preset_query(
        &self,
        device_id: &str,
        body: &str,
    ) -> Option<&'static str> {
        let xml = roxmltree::Document::parse(body).ok()?;
        let root = xml.root_element();
        if !root.has_tag_name("Response") || xml_field(root, "CmdType")? != "PresetQuery" {
            return None;
        }
        let target_code = xml_field(root, "DeviceID")?;
        let channel_id: Option<String> = sqlx::query_scalar(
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
            None => {
                // Fallback when device replies with device_id instead of channel code on single-channel IPC.
                sqlx::query_scalar::<_, String>(
                    "SELECT channel_id FROM channels WHERE device_id=? ORDER BY code LIMIT 1",
                )
                .bind(device_id)
                .fetch_optional(&self.db)
                .await
                .ok()
                .flatten()?
            }
        };
        let list = root.children().find(|n| n.has_tag_name("PresetList"))?;
        let mut parsed = Vec::new();
        for item in list.children().filter(roxmltree::Node::is_element) {
            if !item.has_tag_name("Item") {
                continue;
            }
            let Some(pid) = xml_field(item, "PresetID").and_then(|s| s.parse::<u8>().ok()) else {
                continue;
            };
            if pid == 0 {
                continue;
            }
            let name: String = xml_field(item, "PresetName")
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(64).collect())
                .unwrap_or_else(|| format!("预置位 {pid}"));
            parsed.push((pid, name));
        }
        let Ok(mut tx) = self.db.begin().await else {
            return Some("500 Server Internal Error");
        };
        if sqlx::query("DELETE FROM channel_presets WHERE channel_id=?")
            .bind(&channel_id)
            .execute(&mut *tx)
            .await
            .is_err()
        {
            return Some("500 Server Internal Error");
        }
        for (pid, name) in parsed {
            if sqlx::query(
                "INSERT INTO channel_presets(channel_id,preset_id,name) VALUES(?,?,?) ON CONFLICT(channel_id,preset_id) DO UPDATE SET name=excluded.name,updated=CURRENT_TIMESTAMP",
            )
            .bind(&channel_id)
            .bind(i64::from(pid))
            .bind(name)
            .execute(&mut *tx)
            .await
            .is_err()
            {
                return Some("500 Server Internal Error");
            }
        }
        if tx.commit().await.is_err() {
            return Some("500 Server Internal Error");
        }
        Some("200 OK")
    }
}

pub async fn list_presets(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Code> {
    authorize(&a, &h, "ptz:control", &id).await?;
    let _ = resolve_channel(&a.db, &id).await?;
    let rows = sqlx::query(
        "SELECT preset_id,name,updated FROM channel_presets WHERE channel_id=? ORDER BY preset_id ASC",
    )
    .bind(&id)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    Ok(Json(Value::Array(
        rows.into_iter()
            .map(|r| {
                json!({
                    "preset_id": r.get::<i64, _>("preset_id"),
                    "name": r.get::<String, _>("name"),
                    "updated": r.get::<String, _>("updated"),
                })
            })
            .collect(),
    )))
}

pub async fn query_presets(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Code, Code> {
    let actor = authorize(&a, &h, "ptz:control", &id).await?;
    let (device, channel) = resolve_channel(&a.db, &id).await?;
    let sn = rand::random::<u32>() % 999999 + 1;
    let body = format!(
        "<?xml version=\"1.0\"?>\r\n<Query><CmdType>PresetQuery</CmdType><SN>{sn}</SN><DeviceID>{channel}</DeviceID></Query>\r\n"
    );
    send_xml(&a.presence, &device, &channel, sn, &body).await?;
    crate::audit::record(&a.db, &actor, "ptz.preset.query", &id, &channel).await;
    Ok(Code::ACCEPTED)
}

#[derive(Deserialize)]
pub struct PresetInput {
    action: String,
    preset_id: u8,
    #[serde(default)]
    name: Option<String>,
}

pub async fn preset_action(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<PresetInput>,
) -> Result<Code, Code> {
    let actor = authorize(&a, &h, "ptz:control", &id).await?;
    if p.preset_id == 0 {
        return Err(Code::BAD_REQUEST);
    }
    let (device, channel) = resolve_channel(&a.db, &id).await?;
    if p.action == "rename" {
        let name = p.name.as_deref().unwrap_or("").trim();
        if !(1..=64).contains(&name.chars().count()) {
            return Err(Code::BAD_REQUEST);
        }
        sqlx::query(
            "INSERT INTO channel_presets(channel_id,preset_id,name) VALUES(?,?,?) ON CONFLICT(channel_id,preset_id) DO UPDATE SET name=excluded.name,updated=CURRENT_TIMESTAMP",
        )
        .bind(&id)
        .bind(i64::from(p.preset_id))
        .bind(name)
        .execute(&a.db)
        .await
        .map_err(internal)?;
        crate::audit::record(
            &a.db,
            &actor,
            "ptz.preset.rename",
            &id,
            &format!("preset={} name={name}", p.preset_id),
        )
        .await;
        return Ok(Code::OK);
    }
    let cmd = encode_preset(&p.action, p.preset_id).ok_or(Code::BAD_REQUEST)?;
    send_ptz_cmd(&a.presence, &device, &channel, &cmd).await?;
    if p.action == "set" {
        let name = p
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(64).collect::<String>())
            .unwrap_or_else(|| format!("预置位 {}", p.preset_id));
        sqlx::query(
            "INSERT INTO channel_presets(channel_id,preset_id,name) VALUES(?,?,?) ON CONFLICT(channel_id,preset_id) DO UPDATE SET name=excluded.name,updated=CURRENT_TIMESTAMP",
        )
        .bind(&id)
        .bind(i64::from(p.preset_id))
        .bind(&name)
        .execute(&a.db)
        .await
        .map_err(internal)?;
    } else if p.action == "delete" {
        sqlx::query("DELETE FROM channel_presets WHERE channel_id=? AND preset_id=?")
            .bind(&id)
            .bind(i64::from(p.preset_id))
            .execute(&a.db)
            .await
            .map_err(internal)?;
    }
    crate::audit::record(
        &a.db,
        &actor,
        &format!("ptz.preset.{}", p.action),
        &id,
        &format!("preset={}", p.preset_id),
    )
    .await;
    Ok(Code::ACCEPTED)
}

#[derive(Deserialize)]
pub struct CruiseInput {
    action: String,
    group_id: u8,
    #[serde(default)]
    preset_id: Option<u8>,
    #[serde(default)]
    speed: Option<u16>,
    #[serde(default)]
    stay_secs: Option<u16>,
}

pub async fn cruise_action(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<CruiseInput>,
) -> Result<Code, Code> {
    let actor = authorize(&a, &h, "ptz:control", &id).await?;
    let cmd = encode_cruise(&p.action, p.group_id, p.preset_id, p.speed, p.stay_secs)
        .ok_or(Code::BAD_REQUEST)?;
    let (device, channel) = resolve_channel(&a.db, &id).await?;
    send_ptz_cmd(&a.presence, &device, &channel, &cmd).await?;
    crate::audit::record(
        &a.db,
        &actor,
        &format!("ptz.cruise.{}", p.action),
        &id,
        &format!("group={}", p.group_id),
    )
    .await;
    Ok(Code::ACCEPTED)
}

#[derive(Deserialize)]
pub struct HomeInput {
    enabled: bool,
    #[serde(default = "default_reset_time")]
    reset_time: u16,
    #[serde(default = "default_home_preset")]
    preset_id: u8,
}
fn default_reset_time() -> u16 {
    60
}
fn default_home_preset() -> u8 {
    1
}

pub async fn home_position(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<HomeInput>,
) -> Result<Code, Code> {
    let actor = authorize(&a, &h, "ptz:control", &id).await?;
    if p.enabled && p.preset_id == 0 {
        return Err(Code::BAD_REQUEST);
    }
    let (device, channel) = resolve_channel(&a.db, &id).await?;
    let sn = rand::random::<u32>() % 999999 + 1;
    let enabled = u8::from(p.enabled);
    let body = format!(
        "<?xml version=\"1.0\"?>\r\n<Control><CmdType>DeviceControl</CmdType><SN>{sn}</SN><DeviceID>{channel}</DeviceID><HomePosition><Enabled>{enabled}</Enabled><ResetTime>{}</ResetTime><PresetIndex>{}</PresetIndex></HomePosition></Control>\r\n",
        p.reset_time, p.preset_id
    );
    send_xml(&a.presence, &device, &channel, sn, &body).await?;
    crate::audit::record(
        &a.db,
        &actor,
        "ptz.home",
        &id,
        &format!(
            "enabled={} reset={}s preset={}",
            p.enabled, p.reset_time, p.preset_id
        ),
    )
    .await;
    Ok(Code::ACCEPTED)
}

#[derive(Deserialize)]
pub struct AuxInput {
    action: String,
    #[serde(default = "default_aux_speed")]
    speed: u8,
    #[serde(default = "default_aux_id")]
    aux_id: u8,
}
fn default_aux_speed() -> u8 {
    64
}
fn default_aux_id() -> u8 {
    1
}

pub async fn aux_control(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<AuxInput>,
) -> Result<Code, Code> {
    let actor = authorize(&a, &h, "ptz:control", &id).await?;
    let cmd = encode_aux(&p.action, p.speed, p.aux_id).ok_or(Code::BAD_REQUEST)?;
    let (device, channel) = resolve_channel(&a.db, &id).await?;
    let is_fi_continuous = matches!(
        p.action.as_str(),
        "focus_near" | "focus_far" | "iris_in" | "iris_out"
    );
    send_ptz_cmd(&a.presence, &device, &channel, &cmd).await?;
    if is_fi_continuous {
        let stop_cmd = encode_aux("fi_stop", 0, 1).unwrap();
        let presence = a.presence.clone();
        let dev = device.clone();
        let ch = channel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(350)).await;
            let _ = send_ptz_cmd(&presence, &dev, &ch, &stop_cmd).await;
        });
    }
    crate::audit::record(
        &a.db,
        &actor,
        "ptz.aux",
        &id,
        &format!("action={} speed={}", p.action, p.speed),
    )
    .await;
    Ok(Code::ACCEPTED)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn pulse_stops_without_browser() {
        assert_eq!(encode("stop", 0).unwrap(), "A50F0100000000B5");
        assert_eq!(encode("right", 32).unwrap(), "A50F0101200000D6");
        assert!(encode("invalid", 20).is_none());
        let (state, ipc, server) = super::super::tests::camera().await;
        let send = || {
            pulse(
                &state,
                "34020000001320000001",
                "34020000001320000010",
                "A50F0101200000D6",
            )
        };
        send().await.unwrap();
        assert_eq!(send().await, Err(Code::CONFLICT));
        for command in ["A50F0101200000D6", "A50F0100000000B5"] {
            let mut buf = [0; 2048];
            let n = tokio::time::timeout(Duration::from_secs(2), ipc.recv(&mut buf))
                .await
                .unwrap()
                .unwrap();
            assert!(
                std::str::from_utf8(&buf[..n])
                    .unwrap()
                    .contains(&format!("<PTZCmd>{command}</PTZCmd>"))
            );
        }
        server.abort();
    }

    #[test]
    fn t04_ptz_cmd_encoding_for_preset_cruise_and_aux() {
        // Preset set/call/delete: 0x81 / 0x82 / 0x83
        assert_eq!(encode_preset("set", 5).unwrap(), "A50F01810005003B");
        assert_eq!(encode_preset("call", 5).unwrap(), "A50F01820005003C");
        assert_eq!(encode_preset("delete", 5).unwrap(), "A50F01830005003D");
        assert!(encode_preset("set", 0).is_none());

        // Cruise 0x84..0x88 & stop
        assert_eq!(
            encode_cruise("add", 1, Some(3), None, None).unwrap(),
            "A50F01840103003D"
        );
        assert_eq!(
            encode_cruise("delete", 1, Some(3), None, None).unwrap(),
            "A50F01850103003E"
        );
        assert_eq!(
            encode_cruise("speed", 1, None, Some(0x123), None).unwrap(),
            "A50F01860123106F"
        );
        assert_eq!(
            encode_cruise("stay", 1, None, None, Some(15)).unwrap(),
            "A50F0187010F004C"
        );
        assert_eq!(
            encode_cruise("start", 1, None, None, None).unwrap(),
            "A50F01880100003E"
        );
        assert_eq!(
            encode_cruise("stop", 1, None, None, None).unwrap(),
            "A50F0100000000B5"
        );

        // Focus / Iris / Wiper
        assert_eq!(encode_aux("focus_near", 0x20, 1).unwrap(), "A50F014220000017");
        assert_eq!(encode_aux("focus_far", 0x20, 1).unwrap(), "A50F014120000016");
        assert_eq!(encode_aux("iris_in", 0x10, 1).unwrap(), "A50F014400100009");
        assert_eq!(encode_aux("iris_out", 0x10, 1).unwrap(), "A50F01480010000D");
        assert_eq!(encode_aux("fi_stop", 0, 1).unwrap(), "A50F0140000000F5");
        assert_eq!(encode_aux("wiper_on", 0, 1).unwrap(), "A50F018C01000042");
        assert_eq!(encode_aux("wiper_off", 0, 1).unwrap(), "A50F018D01000043");
    }
}
