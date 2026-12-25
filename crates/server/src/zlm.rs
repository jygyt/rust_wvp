//! Media server control. Never forward ZLM configuration or errors to the browser.
use reqwest::{Client, Url, redirect::Policy};
use serde::{Deserialize, Serialize};
use std::{path::Path, time::Duration};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    url: String,
    secret: String,
    #[serde(default)]
    allow_plain_http: bool,
    #[serde(default)]
    rtp_ip: Option<std::net::Ipv4Addr>,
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
    let Ok(client) = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(8))
        .build()
    else {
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
    base: Url,
    client: Client,
    secret: String,
    pub ip: std::net::Ipv4Addr,
}
impl Media {
    pub async fn load() -> Option<Self> {
        let cfg: Config =
            serde_json::from_slice(&tokio::fs::read("data/zlm.json").await.ok()?).ok()?;
        Self::new(cfg)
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
        let client = Client::builder()
            .timeout(Duration::from_secs(4))
            .no_proxy()
            .redirect(Policy::none())
            .build()
            .ok()?;
        Some(Self {
            base,
            client,
            ip,
            secret: cfg.secret,
        })
    }
    #[cfg(test)]
    pub fn local(address: std::net::SocketAddr) -> Self {
        assert!(address.ip().is_loopback());
        Self::new(Config {
            url: format!("http://{address}"),
            secret: "test".into(),
            allow_plain_http: true,
            rtp_ip: None,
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
        let json = self
            .call(
                "openRtpServer",
                &[
                    ("port", "0"),
                    ("tcp_mode", "0"),
                    ("stream_id", stream),
                    ("ssrc", ssrc),
                ],
            )
            .await?;
        u16::try_from(json["port"].as_u64()?)
            .ok()
            .filter(|p| *p > 0)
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
    pub async fn negotiate(&self, stream: &str, sdp: String) -> Option<String> {
        let mut url = self.base.join("index/api/webrtc").ok()?;
        url.query_pairs_mut()
            .append_pair("app", "rtp")
            .append_pair("stream", stream)
            .append_pair("type", "play");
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
        Some(answer["sdp"].as_str()?.to_owned())
    }
    pub fn playback(&self, stream: &str) -> String {
        let mut url = self.base.clone();
        let _ = url.set_scheme(if self.base.scheme() == "https" {
            "wss"
        } else {
            "ws"
        });
        url.set_path(&format!("rtp/{stream}.live.flv"));
        url.to_string()
    }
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
                assert_eq!(uri.query(), Some("app=rtp&stream=wvp_sample&type=play"));
                assert_eq!(body, "v=0\r\nm=video 9");
                Json(json!({"code":0,"type":"answer","sdp":"v=0"}))
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        assert_eq!(
            node.negotiate("wvp_sample", "v=0\r\nm=video 9".into())
                .await
                .as_deref(),
            Some("v=0")
        );
        task.abort();
    }
}
