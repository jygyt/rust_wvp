//! GB/T 28181 voice broadcast (MESSAGE + reverse INVITE) and vendor sendrecv INVITE helpers.
use super::*;
use crate::Code;
use tokio::sync::oneshot;

pub struct PendingBroadcast {
    pub media_ip: std::net::Ipv4Addr,
    pub recv_port: u16,
    pub expires: Instant,
    pub tx: oneshot::Sender<TalkTarget>,
}

pub struct TalkTarget {
    pub dst_ip: String,
    pub dst_port: u16,
    pub is_udp: bool,
    pub snapshot: DialogSnapshot,
}

pub(super) struct ActiveBroadcast {
    pub peer: Peer,
    pub local_tag: String,
}

pub(super) fn parse_audio_endpoint(sdp: &str) -> Option<(String, u16, bool)> {
    let mut ip: Option<String> = None;
    let mut port: Option<u16> = None;
    let mut is_udp = true;
    for raw in sdp.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("c=IN IP4 ") {
            let addr = rest.split('/').next().unwrap_or(rest).trim();
            if !addr.is_empty() {
                ip = Some(addr.to_owned());
            }
        } else if let Some(rest) = line.strip_prefix("m=audio ") {
            let mut parts = rest.split_whitespace();
            if let Some(p) = parts.next()
                && let Ok(v) = p.parse::<u16>()
                && v > 0
            {
                port = Some(v);
            }
            if let Some(proto) = parts.next() {
                is_udp = !proto.to_ascii_uppercase().contains("TCP");
            }
        }
    }
    Some((ip?, port?, is_udp))
}

pub async fn send_broadcast(
    state: &Shared,
    device: &str,
    channel: &str,
    media_ip: std::net::Ipv4Addr,
    recv_port: u16,
) -> Result<oneshot::Receiver<TalkTarget>, Code> {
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
        s.pending_broadcasts.insert(
            (device.to_owned(), channel.to_owned()),
            PendingBroadcast {
                media_ip,
                recv_port,
                expires: Instant::now() + Duration::from_secs(30),
                tx,
            },
        );
        (out, peer, platform, realm, local)
    };
    let sn = rand::random::<u32>() % 999_999 + 1;
    let tag = rand::random::<u64>();
    let body = format!(
        "<?xml version=\"1.0\"?>\r\n<Notify><CmdType>Broadcast</CmdType><SN>{sn}</SN><SourceID>{platform}</SourceID><TargetID>{channel}</TargetID></Notify>\r\n"
    );
    let protocol = peer.protocol();
    let remote = peer.addr;
    let len = body.len();
    let packet = format!(
        "MESSAGE sip:{channel}@{remote} SIP/2.0\r\nVia: SIP/2.0/{protocol} {local};branch=z9hG4bK{tag};rport\r\nMax-Forwards: 70\r\nFrom: <sip:{platform}@{realm}>;tag={tag}\r\nTo: <sip:{channel}@{realm}>\r\nCall-ID: {tag}@{local}\r\nCSeq: {sn} MESSAGE\r\nContent-Type: Application/MANSCDP+xml\r\nContent-Length: {len}\r\n\r\n{body}"
    );
    if sender.try_send((peer, packet)).is_err() {
        state
            .write()
            .await
            .pending_broadcasts
            .remove(&(device.to_owned(), channel.to_owned()));
        return Err(Code::SERVICE_UNAVAILABLE);
    }
    Ok(rx)
}

pub async fn cancel_broadcast(state: &Shared, device: &str, channel: &str) {
    state
        .write()
        .await
        .pending_broadcasts
        .remove(&(device.to_owned(), channel.to_owned()));
}

pub async fn send_bye(state: &Shared, snap: &DialogSnapshot) {
    state.write().await.broadcast_calls.remove(&snap.call_id);
    let _ = Dialog::recover_bye(state, snap).await;
}

impl Registrar {
    pub(super) async fn receive_broadcast_invite(
        &self,
        device_id: &str,
        req: &Request<'_>,
        peer: Peer,
    ) -> String {
        let reply = |code, fields: &str, body: &str| {
            let h = &req.headers;
            let mut via = h["via"]
                .split(';')
                .filter(|v| {
                    *v != "rport" && !v.starts_with("rport=") && !v.starts_with("received=")
                })
                .collect::<Vec<_>>()
                .join(";");
            via.push_str(&format!(";received={}", peer.addr.ip()));
            if h["via"].contains(";rport") {
                via.push_str(&format!(";rport={}", peer.addr.port()));
            }
            let tag = if h["to"].contains(";tag=") {
                String::new()
            } else {
                ";tag=wvptalk".to_owned()
            };
            let len = body.len();
            format!(
                "SIP/2.0 {code}\r\nVia: {via}\r\nFrom: {}\r\nTo: {}{tag}\r\nCall-ID: {}\r\nCSeq: {}\r\n{fields}Content-Length: {len}\r\n\r\n{body}",
                h["from"], h["to"], h["call-id"], h["cseq"]
            )
        };

        let Some((dst_ip, dst_port, is_udp)) = parse_audio_endpoint(&req.body) else {
            return reply("400 Bad Request", "", "");
        };
        let now = Instant::now();
        let target_channel = req
            .headers
            .get("subject")
            .and_then(|s| s.split(':').next())
            .map(str::trim)
            .filter(|s| digits(s, 20))
            .map(str::to_owned);

        let pending = {
            let mut s = self.presence.write().await;
            s.pending_broadcasts.retain(|_, p| p.expires > now);
            let matched_key = target_channel
                .as_ref()
                .map(|ch| (device_id.to_owned(), ch.clone()))
                .filter(|k| s.pending_broadcasts.contains_key(k))
                .or_else(|| {
                    s.pending_broadcasts
                        .keys()
                        .find(|(d, _)| d == device_id)
                        .cloned()
                });
            matched_key.and_then(|k| s.pending_broadcasts.remove(&k).map(|p| (k.1, p)))
        };
        let Some((channel_code, pending)) = pending else {
            return reply("486 Busy Here", "", "");
        };

        let call_id = req.headers["call-id"].to_owned();
        let to_header = if req.headers["to"].contains(";tag=") {
            req.headers["to"].to_owned()
        } else {
            format!("{};tag=wvptalk", req.headers["to"])
        };
        let from_header = req.headers["from"].to_owned();
        let remote_target = req
            .headers
            .get("contact")
            .and_then(|s| {
                let u = s
                    .split_once('<')
                    .and_then(|(_, rest)| rest.split_once('>'))
                    .map(|(u, _)| u)
                    .unwrap_or(s);
                u.starts_with("sip:").then(|| u.to_owned())
            })
            .unwrap_or_else(|| format!("sip:{device_id}@{}", peer.addr));

        self.presence.write().await.broadcast_calls.insert(
            call_id.clone(),
            ActiveBroadcast {
                peer,
                local_tag: ";tag=wvptalk".into(),
            },
        );

        let _ = pending.tx.send(TalkTarget {
            dst_ip,
            dst_port,
            is_udp,
            snapshot: DialogSnapshot {
                call_id,
                device_id: device_id.to_owned(),
                channel_code,
                from_header: to_header,
                to_header: from_header,
                remote_target,
                peer_addr: peer.addr.to_string(),
                transport: peer.protocol().to_owned(),
                cseq: req.seq.saturating_add(1),
            },
        });

        let sdp = format!(
            "v=0\r\no={} 0 0 IN IP4 {}\r\ns=Broadcast\r\nc=IN IP4 {}\r\nt=0 0\r\nm=audio {} RTP/AVP 8\r\na=rtpmap:8 PCMA/8000\r\na=sendrecv\r\n",
            self.cfg.platform_id, pending.media_ip, pending.media_ip, pending.recv_port
        );
        reply(
            "200 OK",
            &format!(
                "Contact: <sip:{}@{}>\r\nContent-Type: application/sdp\r\n",
                self.cfg.platform_id, self.cfg.listen
            ),
            &sdp,
        )
    }
}
