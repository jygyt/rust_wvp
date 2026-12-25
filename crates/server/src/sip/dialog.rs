//! Direct device dialogs. All writes go through the registered transport.
use super::*;
use tokio::sync::mpsc;
type Output = mpsc::Sender<(Peer, String)>;
pub(super) struct Route {
    peer: Peer,
    tx: mpsc::Sender<Response>,
    tag: String,
}
pub(super) struct Response {
    code: u16,
    to: String,
    contact: Option<String>,
    method: String,
    body: String,
}
pub struct InviteOutcome {
    pub established: bool,
    pub remote_rtp: Option<(String, u16)>,
}
fn parse_sdp_endpoint(sdp: &str) -> Option<(String, u16)> {
    let mut ip: Option<String> = None;
    let mut port: Option<u16> = None;
    for raw in sdp.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("c=IN IP4 ") {
            let addr = rest.split('/').next().unwrap_or(rest).trim();
            if !addr.is_empty() {
                ip = Some(addr.to_owned());
            }
        } else if let Some(rest) = line.strip_prefix("m=video ")
            && let Some(p) = rest.split_whitespace().next()
            && let Ok(v) = p.parse::<u16>()
            && v > 0
        {
            port = Some(v);
        }
    }
    Some((ip?, port?))
}
impl Presence {
    pub(super) fn route(&self, peer: Peer, packet: &[u8]) -> Option<String> {
        let (headers, body) = std::str::from_utf8(packet).ok()?.split_once("\r\n\r\n")?;
        let mut lines = headers.split("\r\n");
        let first = lines.next()?;
        let mut h = HashMap::new();
        for line in lines {
            if line.contains(['\r', '\n', '\0']) {
                return None;
            }
            let (name, v) = line.split_once(':')?;
            h.insert(name.to_ascii_lowercase(), v.trim());
        }
        let Some(route) = self.routes.get(*h.get("call-id")?) else {
            if first.starts_with("BYE ")
                && let Some(bcast) = self.broadcast_calls.get(*h.get("call-id")?)
                && bcast.peer == peer
                && h.get("to").is_some_and(|t| t.ends_with(&bcast.local_tag))
            {
                let req = super::Request {
                    method: "BYE",
                    uri: "",
                    id: "",
                    body: "".into(),
                    seq: 0,
                    headers: h,
                };
                return Some(req.response(peer, "200 OK", ""));
            }
            return None;
        };
        if route.peer != peer {
            return None;
        }
        let to = h.get("to")?.to_string();
        let cseq = *h.get("cseq")?;
        if first.starts_with("BYE ") && cseq.ends_with(" BYE") && to.ends_with(&route.tag) {
            let req = super::Request {
                method: "BYE",
                uri: "",
                id: "",
                body: "".into(),
                seq: 0,
                headers: h,
            };
            let _ = route.tx.try_send(Response {
                code: 0,
                method: "BYE".into(),
                to,
                contact: None,
                body: String::new(),
            });
            return Some(req.response(peer, "200 OK", ""));
        }
        if !first.starts_with("SIP/2.0 ")
            || !h.get("from")?.ends_with(&route.tag)
            || !(cseq == "1 INVITE" || cseq.ends_with(" BYE") || cseq.ends_with(" INFO"))
        {
            return None;
        }
        let code = first.split_whitespace().nth(1)?.parse().ok()?;
        let contact = h.get("contact").and_then(|s| {
            let uri = s
                .split_once('<')
                .and_then(|(_, u)| u.split_once('>'))
                .map(|(u, _)| u)
                .unwrap_or(s);
            (uri.starts_with("sip:") && !uri.contains(' ')).then(|| uri.to_owned())
        });
        let _ = route.tx.try_send(Response {
            code,
            to,
            contact,
            method: cseq.split_once(' ')?.1.into(),
            body: body.to_owned(),
        });
        None
    }
}
pub struct Snapshot {
    pub call_id: String,
    pub device_id: String,
    pub channel_code: String,
    pub from_header: String,
    pub to_header: String,
    pub remote_target: String,
    pub peer_addr: String,
    pub transport: String,
    pub cseq: u32,
}
pub struct Dialog {
    state: Shared,
    output: Output,
    peer: Peer,
    device: String,
    channel: String,
    call: String,
    rx: mpsc::Receiver<Response>,
    local: String,
    platform: String,
    from: String,
    to: String,
    uri: String,
    target: String,
    cseq: u32,
    ack: Option<String>,
    ended: bool,
}
impl Dialog {
    pub async fn create(shared: &Shared, device: &str, channel: &str, call: &str) -> Option<Self> {
        let mut state = shared.write().await;
        let reg = state.devices.get(device)?.as_ref()?;
        if !reg.online(Instant::now()) {
            return None;
        }
        let peer = reg.peer;
        let (output, platform, realm, local) = state.sender.clone()?;
        let (tx, rx) = mpsc::channel(16);
        let tag = format!(";tag={:016x}", rand::random::<u64>());
        state.routes.insert(
            call.into(),
            Route {
                peer,
                tx,
                tag: tag.clone(),
            },
        );
        let uri = format!("sip:{channel}@{}", peer.addr);
        Some(Self {
            state: shared.clone(),
            output,
            peer,
            device: device.into(),
            channel: channel.into(),
            call: call.into(),
            rx,
            local,
            from: format!("<sip:{platform}@{realm}>{tag}"),
            to: format!("<sip:{channel}@{realm}>"),
            platform,
            uri: uri.clone(),
            target: uri,
            cseq: 1,
            ack: None,
            ended: false,
        })
    }
    pub fn snapshot(&self, established: bool) -> Snapshot {
        Snapshot {
            call_id: self.call.clone(),
            device_id: self.device.clone(),
            channel_code: self.channel.clone(),
            from_header: self.from.clone(),
            to_header: self.to.clone(),
            remote_target: self.target.clone(),
            peer_addr: self.peer.addr.to_string(),
            transport: self.peer.protocol().to_owned(),
            cseq: if established {
                self.cseq.max(2)
            } else {
                self.cseq
            },
        }
    }
    pub async fn recover_bye(shared: &Shared, record: &Snapshot) -> bool {
        let Some((_, raw_tag)) = record.from_header.rsplit_once(";tag=") else {
            return true;
        };
        let tag = format!(";tag={raw_tag}");
        let (output, local, peer, mut rx) = {
            let mut state = shared.write().await;
            let Some((output, _, _, local)) = state.sender.clone() else {
                return false;
            };
            let peer = if record.transport == "TCP" {
                let Some(reg) = state
                    .devices
                    .get(&record.device_id)
                    .and_then(Option::as_ref)
                    .filter(|r| r.peer.connection.is_some() && r.online(Instant::now()))
                else {
                    return true;
                };
                reg.peer
            } else {
                let Ok(addr) = record.peer_addr.parse() else {
                    return true;
                };
                Peer {
                    addr,
                    connection: None,
                }
            };
            let (tx, rx) = mpsc::channel(8);
            state.routes.insert(
                record.call_id.clone(),
                Route {
                    peer,
                    tx,
                    tag,
                },
            );
            (output, local, peer, rx)
        };
        let cseq = record.cseq.max(2);
        let proto = peer.protocol();
        let bye = format!(
            "BYE {} SIP/2.0\r\nVia: SIP/2.0/{proto} {local};branch=z9hG4bK{}RECOVER;rport\r\nMax-Forwards: 70\r\nFrom: {}\r\nTo: {}\r\nCall-ID: {}\r\nCSeq: {cseq} BYE\r\nContent-Length: 0\r\n\r\n",
            record.remote_target, record.call_id, record.from_header, record.to_header, record.call_id
        );
        let attempts: &[Duration] = if peer.connection.is_none() {
            &[
                Duration::from_millis(500),
                Duration::from_secs(1),
                Duration::from_millis(1500),
            ]
        } else {
            &[Duration::from_secs(2)]
        };
        'retry: for wait in attempts {
            if output.send((peer, bye.clone())).await.is_err() {
                break;
            }
            let deadline = Instant::now() + *wait;
            while let Ok(Some(r)) = tokio::time::timeout_at(deadline, rx.recv()).await {
                if r.method == "BYE" && (r.code == 0 || r.code >= 200) {
                    break 'retry;
                }
            }
        }
        shared.write().await.routes.remove(&record.call_id);
        true
    }
    pub async fn active(&self) -> bool {
        self.state
            .read()
            .await
            .devices
            .get(&self.device)
            .and_then(Option::as_ref)
            .is_some_and(|r| r.peer == self.peer && r.online(Instant::now()))
    }
    fn request(&self, method: &str, body: &str, ssrc: &str, original: bool) -> String {
        let Self {
            platform,
            channel,
            call,
            from,
            to,
            local,
            ..
        } = self;
        let uri = if original { &self.uri } else { &self.target };
        let proto = self.peer.protocol();
        let branch = if original { "INVITE" } else { method };
        let seq = if method == "BYE" {
            self.cseq.max(1).saturating_add(1)
        } else if method == "INFO" {
            self.cseq
        } else {
            1
        };
        let fields = if method == "INVITE" {
            format!(
                "Contact: <sip:{platform}@{local}>\r\nSubject: {channel}:{ssrc},{platform}:0\r\nContent-Type: application/sdp\r\n"
            )
        } else if method == "INFO" {
            "Content-Type: Application/MANSRTSP\r\n".to_owned()
        } else {
            String::new()
        };
        let len = body.len();
        format!(
            "{method} {uri} SIP/2.0\r\nVia: SIP/2.0/{proto} {local};branch=z9hG4bK{call}{branch}{seq};rport\r\nMax-Forwards: 70\r\nFrom: {from}\r\nTo: {to}\r\nCall-ID: {call}\r\nCSeq: {seq} {method}\r\n{fields}Content-Length: {len}\r\n\r\n{body}"
        )
    }
    async fn send(&self, raw: String) -> bool {
        self.output.send((self.peer, raw)).await.is_ok()
    }
    async fn answer(&mut self, r: Response) -> InviteOutcome {
        let ok = (200..300).contains(&r.code);
        let remote_rtp = if ok {
            parse_sdp_endpoint(&r.body)
        } else {
            None
        };
        self.to = r.to;
        if ok && let Some(target) = r.contact {
            self.target = target
        }
        let ack = self.request("ACK", "", "", !ok);
        self.ack = Some(ack.clone());
        InviteOutcome {
            established: self.send(ack).await && ok,
            remote_rtp,
        }
    }
    pub async fn invite(
        &mut self,
        ip: std::net::Ipv4Addr,
        port: u16,
        ssrc: &str,
        rtp_mode: crate::zlm::RtpMode,
        sub_stream: bool,
    ) -> InviteOutcome {
        let profile_attr = if sub_stream {
            "a=streamnumber:1\r\n"
        } else {
            ""
        };
        self.invite_sdp(ip, port, ssrc, rtp_mode, "Play", 0, 0, profile_attr)
            .await
    }
    #[allow(clippy::too_many_arguments)]
    pub async fn invite_record(
        &mut self,
        ip: std::net::Ipv4Addr,
        port: u16,
        ssrc: &str,
        rtp_mode: crate::zlm::RtpMode,
        is_download: bool,
        start_epoch: i64,
        end_epoch: i64,
        download_speed: u8,
    ) -> InviteOutcome {
        let (session_name, extra) = if is_download {
            (
                "Download",
                format!("a=downloadspeed:{}\r\n", download_speed.clamp(1, 8)),
            )
        } else {
            ("Playback", String::new())
        };
        self.invite_sdp(
            ip,
            port,
            ssrc,
            rtp_mode,
            session_name,
            start_epoch,
            end_epoch,
            &extra,
        )
        .await
    }
    #[allow(clippy::too_many_arguments)]
    async fn invite_sdp(
        &mut self,
        ip: std::net::Ipv4Addr,
        port: u16,
        ssrc: &str,
        rtp_mode: crate::zlm::RtpMode,
        session_name: &str,
        start_epoch: i64,
        end_epoch: i64,
        extra_attrs: &str,
    ) -> InviteOutcome {
        let (proto, tcp_attrs) = match rtp_mode {
            crate::zlm::RtpMode::Udp => ("RTP/AVP", ""),
            crate::zlm::RtpMode::TcpPassive => {
                ("TCP/RTP/AVP", "a=setup:passive\r\na=connection:new\r\n")
            }
            crate::zlm::RtpMode::TcpActive => {
                ("TCP/RTP/AVP", "a=setup:active\r\na=connection:new\r\n")
            }
        };
        let uri_attr = if session_name == "Play" {
            String::new()
        } else {
            format!("u={}:0\r\n", self.channel)
        };
        let body = format!(
            "v=0\r\no={} 0 0 IN IP4 {ip}\r\ns={session_name}\r\n{uri_attr}c=IN IP4 {ip}\r\nt={start_epoch} {end_epoch}\r\nm=video {port} {proto} 96\r\na=recvonly\r\na=rtpmap:96 PS/90000\r\n{tcp_attrs}{extra_attrs}y={ssrc}\r\n",
            self.platform
        );
        let request = self.request("INVITE", &body, ssrc, true);
        if !self.send(request.clone()).await {
            return InviteOutcome {
                established: false,
                remote_rtp: None,
            };
        }
        let start = Instant::now();
        let mut retry = Duration::from_millis(500);
        let mut provisional = false;
        loop {
            tokio::select! {
                _=tokio::time::sleep_until(start+Duration::from_secs(10))=>break,
                _=tokio::time::sleep(retry),if !provisional && self.peer.connection.is_none()=>{
                    self.send(request.clone()).await;retry=(retry*2).min(Duration::from_secs(4));
                }
                Some(r)=self.rx.recv()=>{
                    if r.method!="INVITE"{continue}
                    if r.code<200{provisional=true;continue}
                    return self.answer(r).await
                }
            }
        }
        if provisional {
            self.send(self.request("CANCEL", "", "", true)).await;
        }
        InviteOutcome {
            established: false,
            remote_rtp: None,
        }
    }
    pub async fn send_info(&mut self, body: &str) -> bool {
        self.cseq = self.cseq.saturating_add(1);
        let pkt = self.request("INFO", body, "", false);
        self.send(pkt).await
    }
    pub async fn poll(&mut self) -> bool {
        while let Ok(r) = self.rx.try_recv() {
            if r.code == 0 {
                self.ended = true;
                return false;
            }
            if r.method == "INVITE"
                && r.code >= 200
                && let Some(ack) = &self.ack
            {
                self.send(ack.clone()).await;
            }
        }
        self.active().await
    }
    pub async fn finish(mut self, established: bool, invited: bool) {
        let mut bye = established && !self.ended;
        let bye_pkt = if bye {
            let pkt = self.request("BYE", "", "", false);
            self.send(pkt.clone()).await;
            Some(pkt)
        } else {
            None
        };
        if invited && !self.ended {
            let end = Instant::now() + Duration::from_secs(if self.ack.is_some() { 2 } else { 22 });
            let mut retry_delay = Duration::from_millis(500);
            let mut next_bye_retry = Instant::now() + retry_delay;
            loop {
                tokio::select! {
                    _ = tokio::time::sleep_until(end) => break,
                    _ = tokio::time::sleep_until(next_bye_retry), if bye && self.peer.connection.is_none() => {
                        if let Some(ref pkt) = bye_pkt {
                            let _ = self.send(pkt.clone()).await;
                        }
                        retry_delay = (retry_delay * 2).min(Duration::from_secs(2));
                        next_bye_retry = Instant::now() + retry_delay;
                    }
                    msg = self.rx.recv() => {
                        let Some(r) = msg else { break; };
                        if r.method == "BYE" && (r.code == 0 || r.code >= 200) {
                            break;
                        }
                        if r.method != "INVITE" || r.code < 200 {
                            continue;
                        }
                        if let Some(ack) = &self.ack {
                            self.send(ack.clone()).await;
                        } else if self.answer(r).await.established && !bye {
                            let pkt = self.request("BYE", "", "", false);
                            self.send(pkt).await;
                            bye = true;
                        }
                    }
                }
            }
        }
        self.state.write().await.routes.remove(&self.call);
    }
}
