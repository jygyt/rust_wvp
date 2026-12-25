use crate::{App, Code, authorize, internal, sip, token, zlm::Media};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{sync::Mutex, time::Instant};

struct Viewer {
    owner: String,
    until: Instant,
}
struct Source {
    media: Option<Media>,
    changed: Option<bool>,
    stream: String,
    ssrc: String,
    phase: &'static str,
    url: Option<String>,
    viewers: HashMap<String, Viewer>,
    empty_since: Option<Instant>,
}
#[derive(Default, Clone)]
pub struct Pool(Arc<Mutex<HashMap<String, Source>>>);
#[derive(Deserialize)]
pub struct Start {
    channel_id: String,
}
fn random() -> String {
    format!("{:032x}", rand::random::<u128>())
}
const TTL: Duration = Duration::from_secs(40);

impl Pool {
    pub async fn notify(&self, stream: &str, online: bool) {
        if let Some(s) = self
            .0
            .lock()
            .await
            .values_mut()
            .find(|s| s.stream == stream)
        {
            s.changed = Some(online);
        }
    }
    pub async fn owns(&self, id: &str, lease: &str, owner: &str) -> bool {
        self.0
            .lock()
            .await
            .get(id)
            .filter(|s| s.phase == "ready")
            .and_then(|s| s.viewers.get(lease))
            .is_some_and(|v| v.owner == owner && v.until > Instant::now())
    }
    pub async fn logout(&self, owner: &str) {
        for src in self.0.lock().await.values_mut() {
            src.viewers.retain(|_, v| v.owner != owner);
        }
    }
    async fn acquire(
        &self,
        channel: &str,
        owner: &str,
        domain: &str,
    ) -> Result<(String, Option<(String, String)>), Code> {
        let mut all = self.0.lock().await;
        let mut launch = None;
        if !all.contains_key(channel) {
            let stream = format!("wvp_{}", random());
            let start = rand::random::<u32>() % 10000;
            let ssrc = (0..10000)
                .map(|offset| format!("0{domain}{:04}", (start + offset) % 10000))
                .find(|n| !all.values().any(|s| s.ssrc == *n))
                .ok_or(Code::SERVICE_UNAVAILABLE)?;
            launch = Some((stream.clone(), ssrc.clone()));
            all.insert(
                channel.into(),
                Source {
                    media: None,
                    changed: None,
                    stream,
                    ssrc,
                    phase: "starting",
                    url: None,
                    viewers: HashMap::new(),
                    empty_since: None,
                },
            );
        }
        let src = all.get_mut(channel).unwrap();
        if !matches!(src.phase, "starting" | "ready") {
            return Err(Code::CONFLICT);
        }
        let lease = random();
        src.viewers.insert(
            lease.clone(),
            Viewer {
                owner: owner.into(),
                until: Instant::now() + TTL,
            },
        );
        src.empty_since = None;
        Ok((lease, launch))
    }
    async fn phase(&self, channel: &str, phase: &'static str, url: Option<String>) {
        if let Some(s) = self.0.lock().await.get_mut(channel) {
            s.phase = phase;
            s.url = url;
        }
    }
    async fn idle(&self, channel: &str) -> bool {
        let mut all = self.0.lock().await;
        let Some(s) = all.get_mut(channel) else {
            return true;
        };
        let now = Instant::now();
        s.viewers.retain(|_, v| v.until > now);
        if !s.viewers.is_empty() {
            return false;
        }
        if now.duration_since(*s.empty_since.get_or_insert(now)) < Duration::from_secs(10) {
            return false;
        }
        s.phase = "closing";
        s.url = None;
        true
    }
    async fn run(
        &self,
        channel: String,
        stream: String,
        ssrc: String,
        media: Media,
        mut dialog: sip::Dialog,
    ) {
        if let Some(s) = self.0.lock().await.get_mut(&channel) {
            s.media = Some(media.clone());
        }
        let port = media.open(&stream, &ssrc).await;
        let mut established = false;
        let mut failure = "rtp_error";
        if let Some(port) = port {
            established = dialog.invite(media.ip, port, &ssrc).await;
            failure = "sip_error";
        }
        if established {
            let start = Instant::now();
            let mut next = start;
            let mut ready = false;
            let mut misses = 0;
            loop {
                if self.idle(&channel).await {
                    failure = "closing";
                    break;
                }
                if !dialog.poll().await {
                    failure = "disconnected";
                    break;
                }
                let changed = self
                    .0
                    .lock()
                    .await
                    .get_mut(&channel)
                    .and_then(|s| s.changed.take());
                if changed.is_some() || Instant::now() >= next {
                    if changed == Some(true) || media.online(&stream).await == Some(true) {
                        misses = 0;
                        if !ready {
                            self.phase(&channel, "ready", Some(media.playback(&stream)))
                                .await;
                            ready = true;
                        }
                    } else {
                        misses += 1;
                        if (!ready && start.elapsed() >= Duration::from_secs(12))
                            || (ready && misses >= 3)
                        {
                            failure = "media_timeout";
                            break;
                        }
                    }
                    next = Instant::now()
                        + if ready {
                            Duration::from_secs(5)
                        } else {
                            Duration::from_millis(500)
                        };
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
        self.phase(&channel, failure, None).await;
        // Keep accepting late final responses after an INVITE timeout.
        let teardown = tokio::spawn(dialog.finish(established, port.is_some()));
        for attempt in 0..3 {
            if media.close(&stream).await {
                break;
            }
            if attempt == 2 {
                eprintln!("RTP close failed for {stream}");
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        if established {
            let _ = teardown.await;
        }
        if failure != "closing" {
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        let mut all = self.0.lock().await;
        if all.get(&channel).is_some_and(|s| s.stream == stream) {
            all.remove(&channel);
        }
    }
}
pub async fn start(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<Start>,
) -> Result<Json<Value>, Code> {
    let id = p.channel_id;
    authorize(&a, &h, "live:play", &id).await?;
    let owner = token(&h)?;
    let (device, code): (String, String) =
        sqlx::query_as("SELECT device_id,code FROM channels WHERE channel_id=?")
            .bind(&id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?
            .ok_or(Code::NOT_FOUND)?;
    let domain = a
        .presence
        .read()
        .await
        .ssrc_domain(&device)
        .ok_or(Code::CONFLICT)?;
    let media = Media::load().await.ok_or(Code::SERVICE_UNAVAILABLE)?;
    let (lease, launch) = a.live.acquire(&id, owner.as_str(), &domain).await?;
    if let Some((stream, ssrc)) = launch {
        tokio::spawn(async move {
            if let Some(dialog) = sip::Dialog::create(&a.presence, &device, &code, &stream).await {
                a.live.run(id, stream, ssrc, media, dialog).await;
            } else {
                a.live.0.lock().await.remove(&id);
            }
        });
    }
    Ok(Json(json!({"lease":lease})))
}
#[derive(Deserialize)]
pub struct Control {
    lease: String,
}
#[derive(Deserialize)]
pub struct Offer {
    lease: String,
    sdp: String,
}
pub async fn offer(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<Offer>,
) -> Result<Json<Value>, Code> {
    authorize(&a, &h, "live:play", &id).await?;
    let owner = token(&h)?;
    if p.sdp.len() > 65536 || !p.sdp.starts_with("v=0") || !p.sdp.contains("m=video ") {
        return Err(Code::BAD_REQUEST);
    }
    let (stream, media) = {
        let all = a.live.0.lock().await;
        let src = all
            .get(&id)
            .filter(|s| s.phase == "ready")
            .ok_or(Code::CONFLICT)?;
        if !src
            .viewers
            .get(&p.lease)
            .is_some_and(|v| v.owner == owner.as_str() && v.until > Instant::now())
        {
            return Err(Code::FORBIDDEN);
        }
        (
            src.stream.clone(),
            src.media.clone().ok_or(Code::SERVICE_UNAVAILABLE)?,
        )
    };
    let answer = media
        .negotiate(&stream, p.sdp)
        .await
        .ok_or(Code::BAD_GATEWAY)?;
    if !a.live.owns(&id, &p.lease, owner.as_str()).await {
        return Err(Code::FORBIDDEN);
    }
    Ok(Json(json!({"type":"answer","sdp":answer})))
}
pub async fn renew(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<Control>,
) -> Result<Json<Value>, Code> {
    let grant = authorize(&a, &h, "live:play", &id).await;
    let owner = token(&h)?;
    let mut all = a.live.0.lock().await;
    let src = all.get_mut(&id).ok_or(Code::NOT_FOUND)?;
    let v = src
        .viewers
        .get_mut(&p.lease)
        .filter(|v| v.owner == owner.as_str() && v.until > Instant::now())
        .ok_or(Code::NOT_FOUND)?;
    if let Err(code) = grant {
        src.viewers.remove(&p.lease);
        return Err(code);
    }
    v.until = Instant::now() + TTL;
    Ok(Json(json!({"state":src.phase,"url":src.url})))
}
pub async fn stop(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<Control>,
) -> Result<Code, Code> {
    crate::account(&a, &h).await?;
    let owner = token(&h)?;
    if let Some(s) = a.live.0.lock().await.get_mut(&id)
        && s.viewers
            .get(&p.lease)
            .is_some_and(|v| v.owner == owner.as_str())
    {
        s.viewers.remove(&p.lease);
    }
    Ok(Code::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::post};
    use tokio::{
        net::{TcpListener, UdpSocket},
        time::timeout,
    };
    async fn receive(ipc: &UdpSocket, method: &str) -> String {
        let mut buf = [0; 4096];
        let len = timeout(Duration::from_secs(3), ipc.recv(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let data = std::str::from_utf8(&buf[..len]).unwrap();
        assert!(data.starts_with(method), "{data}");
        data.to_owned()
    }
    fn response(request: &str, status: &str) -> String {
        let mut raw = format!("SIP/2.0 {status}\r\n");
        for name in ["Via:", "From:", "To:", "Call-ID:", "CSeq:"] {
            let line = request.lines().find(|s| s.starts_with(name)).unwrap();
            raw.push_str(line);
            if name == "To:" && !line.contains(";tag=") {
                raw.push_str(";tag=remote")
            }
            raw.push_str("\r\n")
        }
        raw.push_str("Content-Length: 0\r\n\r\n");
        raw
    }
    #[tokio::test]
    async fn allocate_invite_share_and_release() {
        let (state, ipc, task) = sip::tests::camera().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let media = Media::local(listener.local_addr().unwrap());
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let app = Router::new().route(
            "/index/api/{method}",
            post(move |Path(method): Path<String>, body: String| {
                let tx = tx.clone();
                async move {
                    tx.send((method.clone(), body)).await.unwrap();
                    Json(match method.as_str() {
                        "openRtpServer" => json!({"code":0,"port":30010}),
                        "isMediaOnline" => json!({"code":0,"online":true}),
                        "closeRtpServer" => json!({"code":0,"hit":1}),
                        _ => json!({"code":-1}),
                    })
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let pool = Pool::default();
        let (a, launch) = pool.acquire("channel", "alice", "20000").await.unwrap();
        let (b, other) = pool.acquire("channel", "bob", "20000").await.unwrap();
        assert_ne!(a, b);
        assert!(other.is_none());
        let (stream, ssrc) = launch.unwrap();
        let dialog = sip::Dialog::create(
            &state,
            "34020000001320000001",
            "34020000001320000010",
            &stream,
        )
        .await
        .unwrap();
        let worker = tokio::spawn({
            let p = pool.clone();
            let stream = stream.clone();
            let ssrc = ssrc.clone();
            async move { p.run("channel".into(), stream, ssrc, media, dialog).await }
        });
        let invite = receive(&ipc, "INVITE ").await;
        assert!(invite.contains("m=video 30010 RTP/AVP 96"));
        assert!(invite.contains(&format!("y={ssrc}\r\n")));
        let (method, form) = rx.recv().await.unwrap();
        assert_eq!(method, "openRtpServer");
        assert!(form.contains(&stream) && form.contains("secret=test"));
        let ok = response(&invite, "200 OK");
        ipc.send(ok.as_bytes()).await.unwrap();
        let ack = receive(&ipc, "ACK ").await;
        assert!(ack.contains(";tag=remote"));
        ipc.send(ok.as_bytes()).await.unwrap();
        assert_eq!(receive(&ipc, "ACK ").await, ack);
        assert_eq!(rx.recv().await.unwrap().0, "isMediaOnline");
        pool.logout("alice").await;
        {
            let all = pool.0.lock().await;
            let source = &all["channel"];
            assert_eq!(source.phase, "ready");
            assert!(
                source
                    .url
                    .as_ref()
                    .unwrap()
                    .ends_with(&format!("/rtp/{stream}.live.flv"))
            );
            assert_eq!(source.viewers.len(), 1);
        }
        pool.logout("bob").await;
        assert!(!pool.idle("channel").await);
        pool.0.lock().await.get_mut("channel").unwrap().empty_since =
            Some(Instant::now() - Duration::from_secs(11));
        let bye = receive(&ipc, "BYE ").await;
        ipc.send(response(&bye, "200 OK").as_bytes()).await.unwrap();
        timeout(Duration::from_secs(3), worker)
            .await
            .unwrap()
            .unwrap();
        let (method, form) = rx.recv().await.unwrap();
        assert_eq!(method, "closeRtpServer");
        assert!(form.contains(&stream));
        assert!(pool.0.lock().await.is_empty());
        task.abort();
        server.abort();
    }
    #[tokio::test]
    async fn hooks_cannot_grant_a_lease_or_match_a_previous_stream() {
        let pool = Pool::default();
        let (lease, launch) = pool.acquire("a", "viewer", "20000").await.unwrap();
        let (stream, _) = launch.unwrap();
        pool.notify("wvp_old", true).await;
        assert!(pool.0.lock().await["a"].changed.is_none());
        pool.notify(&stream, true).await;
        assert_eq!(pool.0.lock().await["a"].changed, Some(true));
        assert!(!pool.owns("a", &lease, "viewer").await);
        pool.phase("a", "ready", None).await;
        assert!(pool.owns("a", &lease, "viewer").await);
        assert!(!pool.owns("a", &lease, "other").await);
        pool.logout("viewer").await;
        assert!(!pool.owns("a", &lease, "viewer").await);
    }
    #[tokio::test(start_paused = true)]
    async fn expired_leases_and_grace() {
        let pool = Pool::default();
        pool.acquire("channel", "a", "20000").await.unwrap();
        tokio::time::advance(TTL).await;
        assert!(!pool.idle("channel").await);
        assert!(
            pool.acquire("channel", "b", "20000")
                .await
                .unwrap()
                .1
                .is_none()
        );
        tokio::time::advance(Duration::from_secs(11)).await;
        assert!(!pool.idle("channel").await);
        pool.logout("b").await;
        assert!(!pool.idle("channel").await);
        tokio::time::advance(Duration::from_secs(11)).await;
        assert!(pool.idle("channel").await);
        assert!(pool.acquire("channel", "c", "20000").await.is_err());
    }
    #[tokio::test]
    async fn negative_and_late_invite_answers() {
        let (state, ipc, task) = sip::tests::camera().await;
        for late in [false, true] {
            let mut dialog = sip::Dialog::create(
                &state,
                "34020000001320000001",
                "34020000001320000010",
                &random(),
            )
            .await
            .unwrap();
            let worker = tokio::spawn(async move {
                let ok = dialog
                    .invite(std::net::Ipv4Addr::LOCALHOST, 30100, "0200000001")
                    .await;
                assert!(!ok);
                dialog.finish(ok, true).await;
            });
            let invite = receive(&ipc, "INVITE ").await;
            if late {
                ipc.send(response(&invite, "100 Trying").as_bytes())
                    .await
                    .unwrap();
                let mut buf = [0; 2048];
                let len = timeout(Duration::from_secs(13), ipc.recv(&mut buf))
                    .await
                    .unwrap()
                    .unwrap();
                assert!(buf[..len].starts_with(b"CANCEL "));
                ipc.send(response(&invite, "200 OK").as_bytes())
                    .await
                    .unwrap();
                receive(&ipc, "ACK ").await;
                let bye = receive(&ipc, "BYE ").await;
                ipc.send(response(&bye, "200 OK").as_bytes()).await.unwrap();
            } else {
                ipc.send(response(&invite, "486 Busy Here").as_bytes())
                    .await
                    .unwrap();
                let ack = receive(&ipc, "ACK ").await;
                assert!(ack.contains("CSeq: 1 ACK"));
            }
            timeout(Duration::from_secs(4), worker)
                .await
                .unwrap()
                .unwrap();
        }
        task.abort();
    }
}
