//! Loopback callback, authenticated independently of browser sessions.
//! A trusted ingress injects the header after checking the ZLM source.
use crate::{App, Code};
use axum::{Json, extract::State, http::HeaderMap};
use serde::Deserialize;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

#[derive(Deserialize)]
pub struct Event {
    #[serde(rename = "mediaServerId")]
    node: String,
    app: String,
    stream: String,
    schema: String,
    vhost: String,
    regist: bool,
}
fn accepts(h: &HeaderMap, key: &str, node: &str, event: &Event) -> bool {
    key.len() >= 32
        && !node.is_empty()
        && event.node == node
        && h.get("x-wvp-hook")
            .is_some_and(|value| bool::from(key.as_bytes().ct_eq(value.as_bytes())))
}
pub async fn changed(
    State(a): State<App>,
    h: HeaderMap,
    Json(event): Json<Event>,
) -> Result<Json<Value>, Code> {
    let key = std::env::var("WVP_HOOK_KEY").unwrap_or_default();
    let node = std::env::var("WVP_HOOK_NODE").unwrap_or_default();
    if !accepts(&h, &key, &node, &event) {
        return Err(Code::FORBIDDEN);
    }
    if event.app == "rtp"
        && event.vhost == "__defaultVhost__"
        && event.schema == "rtmp"
        && event.stream.starts_with("wvp_")
    {
        a.live.notify(&event.stream, event.regist).await;
    }
    Ok(Json(json!({"code":0})))
}
#[test]
fn checks_independent_key_and_node() {
    let mut h = HeaderMap::new();
    let event = Event {
        node: "node".into(),
        app: "rtp".into(),
        vhost: "__defaultVhost__".into(),
        schema: "rtmp".into(),
        stream: "wvp_test".into(),
        regist: true,
    };
    let key = "a".repeat(32);
    assert!(!accepts(&h, &key, "node", &event));
    h.insert("x-wvp-hook", key.parse().unwrap());
    assert!(!accepts(&h, &key, "other", &event));
    assert!(!accepts(&h, &"b".repeat(32), "node", &event));
    assert!(accepts(&h, &key, "node", &event));
}
