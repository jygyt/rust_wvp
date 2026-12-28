//! Media server control. Never forward ZLM configuration or errors to the browser.
use reqwest::{Client, Url, redirect::Policy};
use serde::{Deserialize, Serialize};
use std::{path::Path, time::Duration};
pub use wvp_core::RtpMode;

fn build_probe_client() -> Option<Client> {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(8))
        .build()
        .ok()
}

fn build_media_client() -> Option<Client> {
    Client::builder()
        .timeout(Duration::from_secs(4))
        .no_proxy()
        .redirect(Policy::none())
        .build()
        .ok()
}

fn shared_probe_client() -> Option<Client> {
    #[cfg(test)]
    {
        build_probe_client()
    }
    #[cfg(not(test))]
    {
        static CLIENT: std::sync::OnceLock<Option<Client>> = std::sync::OnceLock::new();
        CLIENT.get_or_init(build_probe_client).clone()
    }
}

fn shared_media_client() -> Option<Client> {
    #[cfg(test)]
    {
        build_media_client()
    }
    #[cfg(not(test))]
    {
        static CLIENT: std::sync::OnceLock<Option<Client>> = std::sync::OnceLock::new();
        CLIENT.get_or_init(build_media_client).clone()
    }
}
fn yes() -> bool {
    true
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyConfig {
    pub url: String,
    pub secret: String,
    #[serde(default)]
    pub allow_plain_http: bool,
    #[serde(default)]
    pub rtp_ip: Option<std::net::Ipv4Addr>,
    #[serde(default)]
    pub rtp_mode: RtpMode,
    #[serde(default = "yes")]
    pub strict_ssrc: bool,
}
type Config = LegacyConfig;

pub fn parse_legacy_config(bytes: &[u8]) -> Option<LegacyConfig> {
    serde_json::from_slice::<LegacyConfig>(bytes).ok()
}

#[derive(Serialize)]
pub struct Health {
    pub status: &'static str,
    endpoint: Option<String>,
    node_id: Option<String>,
}

#[derive(Deserialize)]
struct Reply {
    code: i32,
    #[serde(default)]
    data: Vec<Node>,
}
#[derive(Deserialize)]
struct Node {
    #[serde(rename = "general.mediaServerId")]
    id: Option<String>,
}

pub async fn check() -> Health {
    let path = Path::new("data/zlm.json");
    let status = match tokio::fs::read(path).await {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "unconfigured",
        Ok(bytes) => {
            if let Ok(config) = serde_json::from_slice::<Config>(&bytes) {
                return probe(config).await;
            } else {
                "invalid"
            }
        }
        Err(_) => "invalid",
    };
    Health {
        status,
        endpoint: None,
        node_id: None,
    }
}

async fn probe(cfg: Config) -> Health {
    let mut result = Health {
        status: "invalid",
        endpoint: None,
        node_id: None,
    };
    let Ok(mut url) = Url::parse(&cfg.url) else {
        return result;
    };
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
        || cfg.secret.trim().is_empty()
    {
        return result;
    }
    result.endpoint = Some(url.origin().ascii_serialization());
    if url.scheme() == "http" && !cfg.allow_plain_http {
        result.status = "http_blocked";
        return result;
    }
    url.set_path("/index/api/getServerConfig");
    let Some(client) = shared_probe_client() else {
        return result;
    };
    let reply = client
        .post(url)
        .form(&[("secret", &cfg.secret)])
        .send()
        .await;
    result.status = match reply {
        Err(e) if e.is_timeout() => "timeout",
        Err(_) => "unreachable",
        Ok(r) if matches!(r.status().as_u16(), 401 | 403) => "denied",
        Ok(r) if !r.status().is_success() => "http_error",
        Ok(r) => match r.json::<Reply>().await {
            Ok(payload) if payload.code == -100 => "denied",
            Ok(payload) if payload.code == 0 && !payload.data.is_empty() => {
                result.node_id = payload
                    .data
                    .into_iter()
                    .next()
                    .and_then(|n| n.id)
                    .filter(|id| !id.contains(&cfg.secret));
                "online"
            }
            _ => "unexpected",
        },
    };
    result
}

#[derive(Clone)]
pub struct Media {
    node_id: String,
    base: Url,
    play_base: Url,
    client: Client,
    secret: String,
    pub ip: std::net::Ipv4Addr,
    pub rtp_mode: RtpMode,
    strict_ssrc: bool,
    webrtc_ice_ip: Option<String>,
}
impl Media {
    pub async fn load() -> Option<Self> {
        let cfg: Config =
            serde_json::from_slice(&tokio::fs::read("data/zlm.json").await.ok()?).ok()?;
        Self::new(cfg)
    }
    pub fn from_config(
        url: &str,
        secret: &str,
        allow_plain_http: bool,
        rtp_ip: Option<std::net::Ipv4Addr>,
        rtp_mode: RtpMode,
        strict_ssrc: bool,
    ) -> Option<Self> {
        Self::new(Config {
            url: url.to_owned(),
            secret: secret.to_owned(),
            allow_plain_http,
            rtp_ip,
            rtp_mode,
            strict_ssrc,
        })
    }
    fn new(cfg: Config) -> Option<Self> {
        let base = Url::parse(&cfg.url).ok()?;
        if !(base.scheme() == "https" || (base.scheme() == "http" && cfg.allow_plain_http))
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
            || base.path() != "/"
            || cfg.secret.trim().is_empty()
        {
            return None;
        }
        let ip = cfg.rtp_ip.or_else(|| base.host_str()?.parse().ok())?;
        let client = shared_media_client()?;
        let play_base = base.clone();
        Some(Self {
            node_id: String::new(),
            base,
            play_base,
            client,
            ip,
            rtp_mode: cfg.rtp_mode,
            strict_ssrc: cfg.strict_ssrc,
            secret: cfg.secret,
            webrtc_ice_ip: None,
        })
    }
    pub fn node_id(&self) -> &str {
        &self.node_id
    }
    pub fn with_network_endpoints(
        mut self,
        node_id: String,
        sdp_ip: std::net::Ipv4Addr,
        play_base_url: Option<&str>,
        webrtc_ice_ip: Option<String>,
    ) -> Self {
        self.node_id = node_id;
        self.ip = sdp_ip;
        if let Some(raw) = play_base_url.map(str::trim).filter(|s| !s.is_empty())
            && let Ok(u) = Url::parse(raw)
            && matches!(u.scheme(), "http" | "https")
            && u.host_str().is_some()
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
        {
            self.play_base = u;
        }
        self.webrtc_ice_ip = webrtc_ice_ip
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        self
    }
    pub fn with_overrides(mut self, rtp_mode: Option<RtpMode>, strict_ssrc: Option<bool>) -> Self {
        if let Some(mode) = rtp_mode {
            self.rtp_mode = mode;
        }
        if let Some(strict) = strict_ssrc {
            self.strict_ssrc = strict;
        }
        self
    }
    pub fn local(address: std::net::SocketAddr) -> Self {
        assert!(address.ip().is_loopback());
        Self::new(Config {
            url: format!("http://{address}"),
            secret: "test".into(),
            allow_plain_http: true,
            rtp_ip: None,
            rtp_mode: RtpMode::Udp,
            strict_ssrc: true,
        })
        .unwrap()
    }
    async fn call(&self, method: &str, args: &[(&str, &str)]) -> Option<serde_json::Value> {
        let mut params = args.to_vec();
        params.push(("secret", &self.secret));
        let url = self.base.join(&format!("index/api/{method}")).ok()?;
        let res = self.client.post(url).form(&params).send().await.ok()?;
        if !res.status().is_success() {
            return None;
        }
        let json: serde_json::Value = res.json().await.ok()?;
        (json["code"] == 0).then_some(json)
    }
    pub async fn open(&self, stream: &str, ssrc: &str) -> Option<u16> {
        let tcp_mode = match self.rtp_mode {
            RtpMode::Udp => "0",
            RtpMode::TcpPassive => "1",
            RtpMode::TcpActive => "2",
        };
        let mut params = vec![("port", "0"), ("tcp_mode", tcp_mode), ("stream_id", stream)];
        if self.strict_ssrc {
            params.push(("ssrc", ssrc));
        }
        let json = self.call("openRtpServer", &params).await?;
        u16::try_from(json["port"].as_u64()?)
            .ok()
            .filter(|p| *p > 0)
    }
    pub async fn connect_rtp(&self, stream: &str, dst_url: &str, dst_port: u16) -> bool {
        let port = dst_port.to_string();
        self.call(
            "connectRtpServer",
            &[
                ("stream_id", stream),
                ("dst_url", dst_url),
                ("dst_port", &port),
            ],
        )
        .await
        .is_some()
    }
    pub async fn online(&self, stream: &str) -> Option<bool> {
        self.call(
            "isMediaOnline",
            &[
                ("schema", "rtmp"),
                ("app", "rtp"),
                ("vhost", "__defaultVhost__"),
                ("stream", stream),
            ],
        )
        .await?["online"]
            .as_bool()
    }
    pub async fn close(&self, stream: &str) -> bool {
        self.call("closeRtpServer", &[("stream_id", stream)])
            .await
            .is_some()
    }
    pub async fn kick(&self, id: &str) -> bool {
        self.call("kick_session", &[("id", id)]).await.is_some()
    }
    pub async fn start_send_rtp_talk(
        &self,
        stream: &str,
        ssrc: &str,
        dst_url: &str,
        dst_port: u16,
        is_udp: bool,
    ) -> bool {
        let port = dst_port.to_string();
        let udp = if is_udp { "1" } else { "0" };
        self.call(
            "startSendRtpTalk",
            &[
                ("vhost", "__defaultVhost__"),
                ("app", "rtp"),
                ("stream", stream),
                ("ssrc", ssrc),
                ("dst_url", dst_url),
                ("dst_port", &port),
                ("is_udp", udp),
                ("only_audio", "1"),
            ],
        )
        .await
        .is_some()
    }
    pub async fn stop_send_rtp(&self, stream: &str, ssrc: &str) -> bool {
        self.call(
            "stopSendRtp",
            &[
                ("vhost", "__defaultVhost__"),
                ("app", "rtp"),
                ("stream", stream),
                ("ssrc", ssrc),
            ],
        )
        .await
        .is_some()
    }
    pub async fn start_send_rtp(
        &self,
        stream: &str,
        ssrc: &str,
        dst_url: &str,
        dst_port: u16,
        is_udp: bool,
        src_port: Option<u16>,
    ) -> Option<u16> {
        let port = dst_port.to_string();
        let udp = if is_udp { "1" } else { "0" };
        let sp = src_port.unwrap_or(0).to_string();
        let json = self
            .call(
                "startSendRtp",
                &[
                    ("vhost", "__defaultVhost__"),
                    ("app", "rtp"),
                    ("stream", stream),
                    ("ssrc", ssrc),
                    ("dst_url", dst_url),
                    ("dst_port", &port),
                    ("is_udp", udp),
                    ("src_port", &sp),
                ],
            )
            .await?;
        let local_port = json["local_port"]
            .as_u64()
            .and_then(|v| u16::try_from(v).ok())
            .filter(|&p| p > 0)
            .or(src_port)
            .unwrap_or(30000);
        Some(local_port)
    }
    pub async fn recording(&self, stream: &str) -> Option<bool> {
        self.call(
            "isRecording",
            &[
                ("type", "1"),
                ("vhost", "__defaultVhost__"),
                ("app", "rtp"),
                ("stream", stream),
            ],
        )
        .await?["status"]
            .as_bool()
    }
    pub async fn start_record(&self, stream: &str, max_second: u32) -> bool {
        let secs = max_second.clamp(10, 3600).to_string();
        self.call(
            "startRecord",
            &[
                ("type", "1"),
                ("vhost", "__defaultVhost__"),
                ("app", "rtp"),
                ("stream", stream),
                ("max_second", &secs),
            ],
        )
        .await
        .is_some_and(|v| v["result"].as_bool().unwrap_or(true))
    }
    pub async fn stop_record(&self, stream: &str) -> bool {
        self.call(
            "stopRecord",
            &[
                ("type", "1"),
                ("vhost", "__defaultVhost__"),
                ("app", "rtp"),
                ("stream", stream),
            ],
        )
        .await
        .is_some_and(|v| v["result"].as_bool().unwrap_or(true))
    }
    pub async fn add_stream_proxy(
        &self,
        stream_id: &str,
        url: &str,
        rtp_type: i64,
        enable_hls: bool,
        enable_mp4: bool,
    ) -> Option<String> {
        let rtp = match rtp_type {
            1 => "1",
            2 => "2",
            _ => "0",
        };
        let hls = if enable_hls { "1" } else { "0" };
        let mp4 = if enable_mp4 { "1" } else { "0" };
        let json = self
            .call(
                "addStreamProxy",
                &[
                    ("vhost", "__defaultVhost__"),
                    ("app", "rtp"),
                    ("stream", stream_id),
                    ("url", url),
                    ("rtp_type", rtp),
                    ("enable_hls", hls),
                    ("enable_mp4", mp4),
                    ("enable_audio", "1"),
                    ("retry_count", "3"),
                ],
            )
            .await?;
        let key = json["data"]["key"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("__defaultVhost__/rtp/{stream_id}"));
        Some(key)
    }
    pub async fn del_stream_proxy(&self, key: &str) -> bool {
        self.call("delStreamProxy", &[("key", key)])
            .await
            .is_some_and(|v| v["data"]["flag"] != false && v["result"] != false)
    }
    pub fn rtmp_push_url(&self, stream_id: &str, token: &str) -> String {
        format!("rtmp://{}:1935/rtp/{stream_id}?token={token}", self.ip)
    }
    pub fn rtsp_push_url(&self, stream_id: &str, token: &str) -> String {
        format!("rtsp://{}:554/rtp/{stream_id}?token={token}", self.ip)
    }
    pub fn local_stream_url(&self, stream: &str) -> String {
        let host = self.base.host_str().unwrap_or("127.0.0.1");
        format!("rtmp://{host}:1935/rtp/{stream}")
    }
    pub async fn get_snap(
        &self,
        stream_url: &str,
        timeout_sec: u32,
        expire_sec: u32,
    ) -> Option<Vec<u8>> {
        let url = self.base.join("index/api/getSnap").ok()?;
        let t = timeout_sec.clamp(1, 30).to_string();
        let e = expire_sec.clamp(0, 60).to_string();
        let res = self
            .client
            .post(url)
            .form(&[
                ("secret", self.secret.as_str()),
                ("url", stream_url),
                ("timeout_sec", &t),
                ("expire_sec", &e),
            ])
            .send()
            .await
            .ok()?;
        if !res.status().is_success() {
            return None;
        }
        let ct = res
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ct.contains("json") || ct.contains("text/") {
            return None;
        }
        let bytes = res.bytes().await.ok()?;
        if bytes.is_empty() || bytes.len() > 4 * 1024 * 1024 {
            return None;
        }
        Some(bytes.to_vec())
    }
    async fn negotiate_typed(
        &self,
        stream: &str,
        token: &str,
        sdp: String,
        kind: &str,
    ) -> Option<(String, Option<String>)> {
        let mut url = self.base.join("index/api/webrtc").ok()?;
        url.query_pairs_mut()
            .append_pair("app", "rtp")
            .append_pair("stream", stream)
            .append_pair("type", kind)
            .append_pair("token", token);
        let res = self
            .client
            .post(url)
            .header("Content-Type", "application/sdp")
            .body(sdp)
            .send()
            .await
            .ok()?;
        if !res.status().is_success() {
            return None;
        }
        let answer: serde_json::Value = res.json().await.ok()?;
        if answer["code"] != 0 || answer["type"] != "answer" {
            return None;
        }
        let raw_sdp = answer["sdp"].as_str()?;
        let sdp = match &self.webrtc_ice_ip {
            Some(ice_ip) => rewrite_sdp_ice(raw_sdp, ice_ip),
            None => raw_sdp.to_owned(),
        };
        let session = answer["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Some((sdp, session))
    }
    pub async fn get_server_config(&self) -> Option<serde_json::Value> {
        let json = self.call("getServerConfig", &[]).await?;
        json["data"].as_array()?.first().cloned()
    }
    pub async fn set_server_config(&self, params: &[(&str, &str)]) -> Option<i64> {
        let json = self.call("setServerConfig", params).await?;
        Some(json["changed"].as_i64().unwrap_or(0))
    }
    pub async fn get_media_list(&self) -> Option<Vec<serde_json::Value>> {
        let json = self.call("getMediaList", &[]).await?;
        Some(json["data"].as_array().cloned().unwrap_or_default())
    }
    pub async fn list_rtp_server(&self) -> Option<usize> {
        let json = self.call("listRtpServer", &[]).await?;
        Some(json["data"].as_array().map_or(0, Vec::len))
    }
    pub async fn media_info(&self, stream: &str) -> Option<MediaTrackInfo> {
        let json = self
            .call(
                "getMediaInfo",
                &[
                    ("schema", "rtmp"),
                    ("vhost", "__defaultVhost__"),
                    ("app", "rtp"),
                    ("stream", stream),
                ],
            )
            .await?;
        let tracks = json["tracks"].as_array()?;
        Some(parse_tracks(tracks))
    }
    pub async fn negotiate(
        &self,
        stream: &str,
        play_token: &str,
        sdp: String,
    ) -> Option<(String, Option<String>)> {
        self.negotiate_typed(stream, play_token, sdp, "play").await
    }
    pub async fn negotiate_push(
        &self,
        stream: &str,
        talk_token: &str,
        sdp: String,
    ) -> Option<(String, Option<String>)> {
        self.negotiate_typed(stream, talk_token, sdp, "push").await
    }
    pub fn playback(&self, stream: &str, play_token: &str) -> String {
        let mut url = self.play_base.clone();
        let _ = url.set_scheme(if self.play_base.scheme() == "https" {
            "wss"
        } else {
            "ws"
        });
        url.set_path(&format!("rtp/{stream}.live.flv"));
        if !play_token.is_empty() {
            url.query_pairs_mut().append_pair("token", play_token);
        }
        url.to_string()
    }
    pub fn ts_playback(&self, stream: &str, play_token: &str) -> String {
        let mut url = self.play_base.clone();
        let _ = url.set_scheme(if self.play_base.scheme() == "https" {
            "wss"
        } else {
            "ws"
        });
        url.set_path(&format!("rtp/{stream}.live.ts"));
        if !play_token.is_empty() {
            url.query_pairs_mut().append_pair("token", play_token);
        }
        url.to_string()
    }
    pub fn hls_playback(&self, stream: &str, hls_token: &str) -> String {
        let mut url = self.play_base.clone();
        url.set_path(&format!("rtp/{stream}/hls.m3u8"));
        if !hls_token.is_empty() {
            url.query_pairs_mut().append_pair("token", hls_token);
        }
        url.to_string()
    }
    pub fn fmp4_hls_playback(&self, stream: &str, hls_token: &str) -> String {
        let mut url = self.play_base.clone();
        url.set_path(&format!("rtp/{stream}/hls.fmp4.m3u8"));
        if !hls_token.is_empty() {
            url.query_pairs_mut().append_pair("token", hls_token);
        }
        url.to_string()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MediaTrackInfo {
    pub video_codec: String,
    pub audio_codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: f32,
}

pub fn normalize_video_codec(codec_id: Option<i64>, name: Option<&str>) -> String {
    if let Some(raw) = name {
        let u = raw.trim().to_ascii_uppercase();
        if u.contains("265") || u.contains("HEVC") || u.contains("HVC") {
            return "H265".into();
        }
        if u.contains("264") || u.contains("AVC") {
            return "H264".into();
        }
    }
    match codec_id {
        Some(0) => "H264".into(),
        Some(1) => "H265".into(),
        _ => String::new(),
    }
}

pub fn parse_tracks(tracks: &[serde_json::Value]) -> MediaTrackInfo {
    let mut info = MediaTrackInfo::default();
    for tr in tracks {
        let codec_type = tr["codec_type"].as_i64().unwrap_or(-1);
        let codec_id = tr["codec_id"].as_i64();
        let name = tr["codec_id_name"].as_str();
        if codec_type == 0 {
            let vc = normalize_video_codec(codec_id, name);
            if !vc.is_empty() {
                info.video_codec = vc;
            }
            if let Some(w) = tr["width"].as_u64() {
                info.width = w as u32;
            }
            if let Some(h) = tr["height"].as_u64() {
                info.height = h as u32;
            }
            if let Some(f) = tr["fps"].as_f64() {
                info.fps = f as f32;
            }
        } else if codec_type == 1 && info.audio_codec.is_empty() {
            info.audio_codec = name
                .map(|s| s.trim().to_ascii_uppercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| match codec_id {
                    Some(2) => "AAC".into(),
                    Some(3) => "PCMA".into(),
                    Some(4) => "PCMU".into(),
                    Some(5) => "OPUS".into(),
                    _ => String::new(),
                });
        }
    }
    info
}

pub fn rewrite_sdp_ice(sdp: &str, ice_ip: &str) -> String {
    let sep = if sdp.contains("\r\n") { "\r\n" } else { "\n" };
    let trailing = sdp.ends_with('\n');
    let mut lines: Vec<String> = Vec::new();
    for line in sdp.lines() {
        if line.starts_with("c=IN IP4 ") {
            lines.push(format!("c=IN IP4 {ice_ip}"));
        } else if line.starts_with("a=candidate:") {
            let mut parts: Vec<&str> = line.split(' ').collect();
            if parts.len() >= 6 {
                parts[4] = ice_ip;
                lines.push(parts.join(" "));
            } else {
                lines.push(line.to_owned());
            }
        } else {
            lines.push(line.to_owned());
        }
    }
    let mut out = lines.join(sep);
    if trailing {
        out.push_str(sep);
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, response::Redirect, routing::post};
    use serde_json::json;
    #[tokio::test]
    async fn authenticated_probe() {
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let app=Router::new().route("/index/api/getServerConfig",post(|body:String|async move{
            use axum::response::IntoResponse;
            match body.as_str(){
                "secret=example%26secret"=>Json(json!({"code":0,"data":[{"general.mediaServerId":"local","api.secret":"example&secret","other":"hidden"}]})).into_response(),
                "secret=redirect"=>Redirect::temporary("/private").into_response(),
                _=>Json(json!({"code":-100,"msg":"Please login first"})).into_response(),
            }
        })).route("/private",post(||async{Json(json!({"code":0,"data":[{}]}))}));
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        let cfg = |secret: &str, allow| Config {
            url: format!("http://{addr}"),
            secret: secret.into(),
            allow_plain_http: allow,
            rtp_ip: None,
            rtp_mode: RtpMode::Udp,
            strict_ssrc: true,
        };
        assert_eq!(
            probe(cfg("example&secret", false)).await.status,
            "http_blocked"
        );
        assert_eq!(probe(cfg("wrong", true)).await.status, "denied");
        assert_eq!(probe(cfg("redirect", true)).await.status, "http_error");
        let result = probe(cfg("example&secret", true)).await;
        assert_eq!(result.status, "online");
        assert_eq!(result.node_id.as_deref(), Some("local"));
        let text = serde_json::to_string(&result).unwrap();
        assert!(!text.contains("secret") && !text.contains("hidden"));
        server.abort();
    }

    #[tokio::test]
    async fn rtc_offer_is_scoped_to_play() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let node = Media::local(listener.local_addr().unwrap());
        let app = Router::new().route(
            "/index/api/webrtc",
            post(|uri: axum::http::Uri, body: String| async move {
                assert_eq!(
                    uri.query(),
                    Some("app=rtp&stream=wvp_sample&type=play&token=tok123")
                );
                assert_eq!(body, "v=0\r\nm=video 9");
                Json(json!({"code":0,"type":"answer","id":"rtc-42","sdp":"v=0"}))
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        assert_eq!(
            node.negotiate("wvp_sample", "tok123", "v=0\r\nm=video 9".into())
                .await,
            Some(("v=0".into(), Some("rtc-42".into())))
        );
        task.abort();
    }

    #[tokio::test]
    async fn kick_session_and_tokenized_playback_url() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let node = Media::local(listener.local_addr().unwrap());
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let app = Router::new().route(
            "/index/api/kick_session",
            post(move |body: String| {
                let tx = tx.clone();
                async move {
                    tx.send(body).await.unwrap();
                    Json(json!({"code":0,"msg":"success"}))
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        assert!(
            node.playback("wvp_demo", "abc123")
                .ends_with("/rtp/wvp_demo.live.flv?token=abc123")
        );
        assert!(node.kick("sess-7").await);
        let form = rx.recv().await.unwrap();
        assert!(form.contains("id=sess-7") && form.contains("secret=test"));
        task.abort();
    }

    #[tokio::test]
    async fn open_rtp_server_supports_tcp_passive_and_relaxed_ssrc() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let app = Router::new().route(
            "/index/api/openRtpServer",
            post(move |body: String| {
                let tx = tx.clone();
                async move {
                    tx.send(body).await.unwrap();
                    Json(json!({"code":0,"port":30020}))
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cfg: Config = serde_json::from_value(json!({
            "url": format!("http://{addr}"),
            "secret": "test",
            "allow_plain_http": true,
            "rtp_mode": "tcp_passive",
            "strict_ssrc": false
        }))
        .unwrap();
        let node = Media::new(cfg).unwrap();
        assert_eq!(node.rtp_mode, RtpMode::TcpPassive);
        assert_eq!(node.open("wvp_tcp", "0200000001").await, Some(30020));
        let form = rx.recv().await.unwrap();
        assert!(form.contains("tcp_mode=1"), "{form}");
        assert!(!form.contains("ssrc="), "{form}");
        task.abort();
    }

    #[tokio::test]
    async fn tcp_active_open_connect_and_hls_url() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let app = Router::new().route(
            "/index/api/{method}",
            post(
                move |axum::extract::Path(method): axum::extract::Path<String>, body: String| {
                    let tx = tx.clone();
                    async move {
                        tx.send((method.clone(), body)).await.unwrap();
                        Json(match method.as_str() {
                            "openRtpServer" => json!({"code":0,"port":30032}),
                            "connectRtpServer" => json!({"code":0}),
                            _ => json!({"code":-1}),
                        })
                    }
                },
            ),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let node = Media::local(addr).with_overrides(Some(RtpMode::TcpActive), Some(false));
        assert_eq!(node.rtp_mode, RtpMode::TcpActive);
        assert_eq!(node.open("wvp_act", "0200000010").await, Some(30032));
        let (m1, f1) = rx.recv().await.unwrap();
        assert_eq!(m1, "openRtpServer");
        assert!(f1.contains("tcp_mode=2"), "{f1}");
        assert!(!f1.contains("ssrc="), "{f1}");
        assert!(node.connect_rtp("wvp_act", "127.0.0.1", 41002).await);
        let (m2, f2) = rx.recv().await.unwrap();
        assert_eq!(m2, "connectRtpServer");
        assert!(f2.contains("stream_id=wvp_act"), "{f2}");
        assert!(f2.contains("dst_url=127.0.0.1"), "{f2}");
        assert!(f2.contains("dst_port=41002"), "{f2}");
        assert!(
            node.hls_playback("wvp_act", "hlstok99")
                .ends_with("/rtp/wvp_act/hls.m3u8?token=hlstok99")
        );
        task.abort();
    }

    #[tokio::test]
    async fn t05_talk_push_webrtc_and_send_rtp_talk() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let app = Router::new()
            .route(
                "/index/api/webrtc",
                post(|uri: axum::http::Uri, body: String| async move {
                    assert_eq!(
                        uri.query(),
                        Some("app=rtp&stream=wvp_talk_1&type=push&token=ttok-1")
                    );
                    assert!(body.contains("m=audio"));
                    Json(json!({"code":0,"type":"answer","id":"rtc-push-1","sdp":"v=0\r\nm=audio 9"}))
                }),
            )
            .route(
                "/index/api/{method}",
                post(
                    move |axum::extract::Path(method): axum::extract::Path<String>, body: String| {
                        let tx = tx.clone();
                        async move {
                            tx.send((method.clone(), body)).await.unwrap();
                            Json(json!({"code":0}))
                        }
                    },
                ),
            );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let node = Media::local(addr);
        assert_eq!(
            node.negotiate_push("wvp_talk_1", "ttok-1", "v=0\r\nm=audio 9".into())
                .await,
            Some(("v=0\r\nm=audio 9".into(), Some("rtc-push-1".into())))
        );
        assert!(
            node.start_send_rtp_talk("wvp_talk_1", "0200000099", "127.0.0.1", 42000, true)
                .await
        );
        let (m1, f1) = rx.recv().await.unwrap();
        assert_eq!(m1, "startSendRtpTalk");
        assert!(f1.contains("stream=wvp_talk_1"), "{f1}");
        assert!(f1.contains("dst_url=127.0.0.1"), "{f1}");
        assert!(f1.contains("dst_port=42000"), "{f1}");
        assert!(f1.contains("only_audio=1"), "{f1}");
        assert!(node.stop_send_rtp("wvp_talk_1", "0200000099").await);
        let (m2, f2) = rx.recv().await.unwrap();
        assert_eq!(m2, "stopSendRtp");
        assert!(f2.contains("stream=wvp_talk_1"), "{f2}");
        task.abort();
    }

    #[tokio::test]
    async fn t07_start_and_stop_mp4_record_calls_zlm() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let app = Router::new().route(
            "/index/api/{method}",
            post(
                move |axum::extract::Path(method): axum::extract::Path<String>, body: String| {
                    let tx = tx.clone();
                    async move {
                        tx.send((method.clone(), body)).await.unwrap();
                        Json(json!({"code":0,"result":true}))
                    }
                },
            ),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let node = Media::local(addr);
        assert!(node.start_record("wvp_rec_1", 300).await);
        let (m1, f1) = rx.recv().await.unwrap();
        assert_eq!(m1, "startRecord");
        assert!(
            f1.contains("type=1") && f1.contains("stream=wvp_rec_1"),
            "{f1}"
        );
        assert!(node.stop_record("wvp_rec_1").await);
        let (m2, f2) = rx.recv().await.unwrap();
        assert_eq!(m2, "stopRecord");
        assert!(
            f2.contains("type=1") && f2.contains("stream=wvp_rec_1"),
            "{f2}"
        );
        task.abort();
    }

    #[tokio::test]
    async fn t08_zlm_add_and_del_stream_proxy() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let app = Router::new().route(
            "/index/api/{method}",
            post(
                move |axum::extract::Path(method): axum::extract::Path<String>, body: String| {
                    let tx = tx.clone();
                    async move {
                        tx.send((method.clone(), body)).await.unwrap();
                        Json(match method.as_str() {
                            "addStreamProxy" => {
                                json!({"code":0,"data":{"key":"__defaultVhost__/rtp/wvp_proxy_1"}})
                            }
                            "delStreamProxy" => json!({"code":0,"data":{"flag":true}}),
                            _ => json!({"code":-1}),
                        })
                    }
                },
            ),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let node = Media::local(addr);
        let key = node
            .add_stream_proxy("wvp_proxy_1", "rtsp://127.0.0.1:8554/cam1", 0, true, false)
            .await;
        assert_eq!(key.as_deref(), Some("__defaultVhost__/rtp/wvp_proxy_1"));
        let (m1, f1) = rx.recv().await.unwrap();
        assert_eq!(m1, "addStreamProxy");
        assert!(f1.contains("stream=wvp_proxy_1"), "{f1}");
        assert!(f1.contains("app=rtp"), "{f1}");
        assert!(f1.contains("rtp_type=0"), "{f1}");
        assert!(f1.contains("enable_hls=1"), "{f1}");
        assert!(f1.contains("enable_mp4=0"), "{f1}");
        assert!(
            node.del_stream_proxy("__defaultVhost__/rtp/wvp_proxy_1")
                .await
        );
        let (m2, f2) = rx.recv().await.unwrap();
        assert_eq!(m2, "delStreamProxy");
        assert!(
            f2.contains("key=__defaultVhost__%2Frtp%2Fwvp_proxy_1"),
            "{f2}"
        );
        task.abort();
    }

    #[tokio::test]
    async fn t09_zlm_get_snap_returns_image_bytes() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/index/api/getSnap",
            post(|body: String| async move {
                assert!(body.contains("secret=test"), "{body}");
                assert!(body.contains("wvp_snap_1"), "{body}");
                (
                    [(axum::http::header::CONTENT_TYPE, "image/jpeg")],
                    vec![0xFFu8, 0xD8, 0xFF, 0xE0, 0x01, 0x02],
                )
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let node = Media::local(addr);
        let bytes = node
            .get_snap("rtmp://127.0.0.1:1935/rtp/wvp_snap_1", 5, 5)
            .await;
        assert_eq!(
            bytes.as_deref(),
            Some(&[0xFFu8, 0xD8, 0xFF, 0xE0, 0x01, 0x02][..])
        );
        task.abort();
    }

    #[tokio::test]
    async fn t10_zlm_telemetry_set_config_and_sdp_ice_rewrite() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let app = Router::new()
            .route(
                "/index/api/webrtc",
                post(|| async {
                    Json(json!({
                        "code": 0,
                        "type": "answer",
                        "id": "rtc-wan-1",
                        "sdp": "v=0\r\no=- 1 1 IN IP4 10.0.0.10\r\nc=IN IP4 10.0.0.10\r\nm=video 8000 UDP/TLS/RTP/SAVPF 96\r\na=candidate:1 1 udp 2122260223 10.0.0.10 8000 typ host\r\n"
                    }))
                }),
            )
            .route(
                "/index/api/{method}",
                post(
                    move |axum::extract::Path(method): axum::extract::Path<String>, body: String| {
                        let tx = tx.clone();
                        async move {
                            let _ = tx.send((method.clone(), body)).await;
                            Json(match method.as_str() {
                                "getServerConfig" => json!({"code":0,"data":[{"general.mediaServerId":"zlm-node-1"}]}),
                                "setServerConfig" => json!({"code":0,"changed":5}),
                                "getMediaList" => json!({"code":0,"data":[
                                    {"stream":"wvp_1","bytesSpeed":250000},
                                    {"stream":"wvp_2","bytesSpeed":500000}
                                ]}),
                                "listRtpServer" => json!({"code":0,"data":[{"stream_id":"wvp_1","port":30002}]}),
                                _ => json!({"code":0}),
                            })
                        }
                    },
                ),
            );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let node = Media::local(addr).with_network_endpoints(
            "node-1".into(),
            "203.0.113.10".parse().unwrap(),
            Some("https://wan.example.com:8443"),
            Some("203.0.113.10".into()),
        );
        assert_eq!(node.node_id(), "node-1");
        assert_eq!(node.ip.to_string(), "203.0.113.10");
        assert!(
            node.playback("wvp_x", "tk1")
                .starts_with("wss://wan.example.com:8443/rtp/wvp_x.live.flv?token=tk1")
        );
        assert!(
            node.hls_playback("wvp_x", "tk2")
                .starts_with("https://wan.example.com:8443/rtp/wvp_x/hls.m3u8?token=tk2")
        );
        let (sdp, _) = node
            .negotiate("wvp_x", "tk1", "v=0\r\nm=video 9".into())
            .await
            .unwrap();
        assert!(sdp.contains("c=IN IP4 203.0.113.10"), "{sdp}");
        assert!(sdp.contains(" 203.0.113.10 8000 typ host"), "{sdp}");

        assert_eq!(
            node.set_server_config(&[("general.wait_track_ready_ms", "1000")])
                .await,
            Some(5)
        );
        let (m, f) = rx.recv().await.unwrap();
        assert_eq!(m, "setServerConfig");
        assert!(f.contains("general.wait_track_ready_ms=1000"), "{f}");

        let list = node.get_media_list().await.unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(node.list_rtp_server().await, Some(1));
        task.abort();
    }

    #[tokio::test]
    async fn t11_zlm_start_send_rtp_supports_fixed_gatekeeper_src_port() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let app = Router::new().route(
            "/index/api/startSendRtp",
            post(move |body: String| {
                let tx = tx.clone();
                async move {
                    tx.send(body).await.unwrap();
                    Json(json!({"code":0,"local_port":31004}))
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let node = Media::local(addr);
        let port = node
            .start_send_rtp(
                "wvp_live_1",
                "0200001234",
                "127.0.0.1",
                40000,
                true,
                Some(31004),
            )
            .await;
        assert_eq!(port, Some(31004));
        let form = rx.recv().await.unwrap();
        assert!(form.contains("stream=wvp_live_1"), "{form}");
        assert!(form.contains("ssrc=0200001234"), "{form}");
        assert!(form.contains("dst_port=40000"), "{form}");
        assert!(form.contains("src_port=31004"), "{form}");
        task.abort();
    }

    #[tokio::test]
    async fn media_info_parses_h264_h265_and_builds_ts_fmp4_urls() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/index/api/getMediaInfo",
            post(|| async {
                Json(json!({
                    "code": 0,
                    "tracks": [
                        {"codec_id": 1, "codec_id_name": "H265", "codec_type": 0, "width": 2560, "height": 1440, "fps": 25.0},
                        {"codec_id": 3, "codec_id_name": "PCMA", "codec_type": 1}
                    ]
                }))
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let node = Media::local(addr);
        let info = node.media_info("wvp_hevc_1").await.unwrap();
        assert_eq!(info.video_codec, "H265");
        assert_eq!(info.audio_codec, "PCMA");
        assert_eq!(info.width, 2560);
        assert_eq!(info.height, 1440);
        assert!(
            node.ts_playback("wvp_hevc_1", "tok1")
                .ends_with("/rtp/wvp_hevc_1.live.ts?token=tok1")
        );
        assert!(
            node.fmp4_hls_playback("wvp_hevc_1", "tok2")
                .ends_with("/rtp/wvp_hevc_1/hls.fmp4.m3u8?token=tok2")
        );
        assert_eq!(normalize_video_codec(Some(0), Some("H264")), "H264");
        assert_eq!(normalize_video_codec(Some(1), Some("HEVC")), "H265");
        task.abort();
    }
}
