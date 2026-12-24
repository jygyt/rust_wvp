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
}
impl Presence {
    pub(super) fn route(&self, peer: Peer, packet: &[u8]) -> Option<String> {
        let (headers, _) = std::str::from_utf8(packet).ok()?.split_once("\r\n\r\n")?;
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
        let route = self.routes.get(*h.get("call-id")?)?;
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
            });
            return Some(req.response(peer, "200 OK", ""));
        }
        if !first.starts_with("SIP/2.0 ")
            || !h.get("from")?.ends_with(&route.tag)
            || !matches!(cseq, "1 INVITE" | "2 BYE")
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
        });
        None
    }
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
            ack: None,
            ended: false,
        })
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
        let seq = if method == "BYE" { 2 } else { 1 };
        let fields = if method == "INVITE" {
            format!(
                "Contact: <sip:{platform}@{local}>\r\nSubject: {channel}:{ssrc},{platform}:0\r\nContent-Type: application/sdp\r\n"
            )
        } else {
            String::new()
        };
        let len = body.len();
        format!(
            "{method} {uri} SIP/2.0\r\nVia: SIP/2.0/{proto} {local};branch=z9hG4bK{call}{branch};rport\r\nMax-Forwards: 70\r\nFrom: {from}\r\nTo: {to}\r\nCall-ID: {call}\r\nCSeq: {seq} {method}\r\n{fields}Content-Length: {len}\r\n\r\n{body}"
        )
    }
    async fn send(&self, raw: String) -> bool {
        self.output.send((self.peer, raw)).await.is_ok()
    }
    async fn answer(&mut self, r: Response) -> bool {
        let ok = (200..300).contains(&r.code);
        self.to = r.to;
        if ok && let Some(target) = r.contact {
            self.target = target
        }
        let ack = self.request("ACK", "", "", !ok);
        self.ack = Some(ack.clone());
        self.send(ack).await && ok
    }
    pub async fn invite(&mut self, ip: std::net::Ipv4Addr, port: u16, ssrc: &str) -> bool {
        let body = format!(
            "v=0\r\no={} 0 0 IN IP4 {ip}\r\ns=Play\r\nc=IN IP4 {ip}\r\nt=0 0\r\nm=video {port} RTP/AVP 96\r\na=recvonly\r\na=rtpmap:96 PS/90000\r\ny={ssrc}\r\n",
            self.platform
        );
        let request = self.request("INVITE", &body, ssrc, true);
        if !self.send(request.clone()).await {
            return false;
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
        false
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
        if bye {
            self.send(self.request("BYE", "", "", false)).await;
        }
        if invited && !self.ended {
            let end = Instant::now() + Duration::from_secs(if self.ack.is_some() { 2 } else { 22 });
            while let Ok(Some(r)) = tokio::time::timeout_at(end, self.rx.recv()).await {
                if r.method == "BYE" && (r.code == 0 || r.code >= 200) {
                    break;
                }
                if r.method != "INVITE" || r.code < 200 {
                    continue;
                }
                if let Some(ack) = &self.ack {
                    self.send(ack.clone()).await;
                } else if self.answer(r).await && !bye {
                    self.send(self.request("BYE", "", "", false)).await;
                    bye = true;
                }
            }
        }
        self.state.write().await.routes.remove(&self.call);
    }
}
