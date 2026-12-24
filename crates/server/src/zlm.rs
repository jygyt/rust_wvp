//! Read-only media server probe. Never forward ZLM configuration or errors to the browser.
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
}
