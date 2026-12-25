use super::*;
use crate::{App, Code, authorize, internal, token};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};

#[derive(Deserialize)]
pub struct Control {
    pub lease: String,
    direction: String,
    speed: u8,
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
    bytes[7] = bytes[..7].iter().fold(0u8, |sum, x| sum.wrapping_add(*x));
    Some(bytes.iter().map(|b| format!("{b:02X}")).collect())
}
fn message(sender: &Signaling, peer: Peer, channel: &str, command: &str) -> String {
    let (_, platform, realm, local) = sender;
    let sn = rand::random::<u32>() % 999999 + 1;
    let tag = rand::random::<u64>();
    let body = format!(
        "<?xml version=\"1.0\"?>\r\n<Control><CmdType>DeviceControl</CmdType><SN>{sn}</SN><DeviceID>{channel}</DeviceID><PTZCmd>{command}</PTZCmd><Info><ControlPriority>5</ControlPriority></Info></Control>\r\n"
    );
    let protocol = peer.protocol();
    let remote = peer.addr;
    let len = body.len();
    format!(
        "MESSAGE sip:{channel}@{remote} SIP/2.0\r\nVia: SIP/2.0/{protocol} {local};branch=z9hG4bK{tag};rport\r\nMax-Forwards: 70\r\nFrom: <sip:{platform}@{realm}>;tag={tag}\r\nTo: <sip:{channel}@{realm}>\r\nCall-ID: {tag}@{local}\r\nCSeq: {sn} MESSAGE\r\nContent-Type: Application/MANSCDP+xml\r\nContent-Length: {len}\r\n\r\n{body}"
    )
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
}
