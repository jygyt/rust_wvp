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
    #[serde(default)]
    tracks: Vec<Value>,
}
#[derive(Deserialize)]
pub struct PlayEvent {
    #[serde(rename = "mediaServerId")]
    node: String,
    app: String,
    stream: String,
    vhost: String,
    #[serde(default)]
    schema: String,
    #[serde(default)]
    ip: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    params: String,
}
#[derive(Deserialize)]
pub struct FlowEvent {
    #[serde(rename = "mediaServerId")]
    node: String,
    app: String,
    stream: String,
    vhost: String,
    #[serde(default)]
    id: String,
    #[serde(default, rename = "isPlayer")]
    is_player: bool,
}
#[derive(Deserialize)]
pub struct NoneReaderEvent {
    #[serde(rename = "mediaServerId")]
    node: String,
}
#[derive(Deserialize)]
pub struct PublishEvent {
    #[serde(rename = "mediaServerId")]
    node: String,
    app: String,
    stream: String,
    vhost: String,
    #[serde(default)]
    params: String,
}
#[derive(Deserialize)]
pub struct RecordMp4Event {
    #[serde(rename = "mediaServerId")]
    node: String,
    app: String,
    stream: String,
    vhost: String,
    file_name: String,
    file_path: String,
    #[serde(default)]
    file_size: i64,
    #[serde(default)]
    start_time: i64,
    #[serde(default)]
    time_len: f64,
    #[serde(default)]
    record_tag: String,
    #[serde(default)]
    storage_type: String,
    #[serde(default)]
    s3_endpoint: String,
    #[serde(default)]
    s3_public_endpoint: String,
    #[serde(default)]
    s3_bucket: String,
    #[serde(default)]
    s3_region: String,
    #[serde(default)]
    s3_object_key: String,
}
fn accepts(h: &HeaderMap, key: &str, node: &str, actual: &str) -> bool {
    key.len() >= 32
        && !node.is_empty()
        && actual == node
        && h.get("x-wvp-hook")
            .is_some_and(|value| bool::from(key.as_bytes().ct_eq(value.as_bytes())))
}
async fn verify(a: &App, h: &HeaderMap, actual: &str) -> Result<(), Code> {
    let Some((key, node)) = a.hook.as_ref() else {
        return Err(Code::FORBIDDEN);
    };
    if accepts(h, key, node, actual) {
        return Ok(());
    }
    if key.len() >= 32
        && !actual.is_empty()
        && h.get("x-wvp-hook")
            .is_some_and(|value| bool::from(key.as_bytes().ct_eq(value.as_bytes())))
        && a.media.is_registered_hook_node(&a.db, actual).await
    {
        return Ok(());
    }
    Err(Code::FORBIDDEN)
}
fn param<'a>(params: &'a str, key: &str) -> Option<&'a str> {
    params
        .strip_prefix('?')
        .unwrap_or(params)
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(k, v)| (k == key && !v.is_empty()).then_some(v))
}
fn managed(app: &str, vhost: &str, stream: &str) -> bool {
    app == "rtp" && vhost == "__defaultVhost__" && stream.starts_with("wvp_")
}
pub async fn changed(
    State(a): State<App>,
    h: HeaderMap,
    Json(event): Json<Event>,
) -> Result<Json<Value>, Code> {
    verify(&a, &h, &event.node).await?;
    if managed(&event.app, &event.vhost, &event.stream) && event.schema == "rtmp" {
        let track_info = if !event.tracks.is_empty() {
            Some(crate::zlm::parse_tracks(&event.tracks))
        } else {
            None
        };
        if let Some((ch_id, profile, vc, w, h_px)) = a
            .live
            .notify_with_tracks(&event.stream, event.regist, track_info)
            .await
            && event.regist
        {
            a.events.publish_stream_ready(&ch_id, profile, &vc, w, h_px);
        }
        let node_id = a
            .media
            .resolve_hook_node_id(&a.db, &event.node)
            .await
            .unwrap_or_default();
        a.streams
            .on_stream_changed(&a.db, &event.stream, event.regist, &node_id)
            .await;
    }
    Ok(Json(json!({"code":0})))
}
pub async fn play(
    State(a): State<App>,
    h: HeaderMap,
    Json(event): Json<PlayEvent>,
) -> Result<Json<Value>, Code> {
    verify(&a, &h, &event.node).await?;
    if !managed(&event.app, &event.vhost, &event.stream) {
        return Ok(Json(json!({"code":0,"msg":"success"})));
    }
    let allowed = match param(&event.params, "token") {
        Some(tok) => {
            if event.stream.starts_with("wvp_pb_") {
                a.record
                    .authorize_play_request(&event.stream, tok, &event.id)
                    .await
            } else {
                a.live
                    .authorize_play_request(&event.stream, tok, &event.id, &event.schema, &event.ip)
                    .await
            }
        }
        None => false,
    };
    if allowed {
        Ok(Json(json!({"code":0,"msg":"success"})))
    } else {
        Ok(Json(json!({"code":401,"msg":"unauthorized"})))
    }
}
pub async fn flow_report(
    State(a): State<App>,
    h: HeaderMap,
    Json(event): Json<FlowEvent>,
) -> Result<Json<Value>, Code> {
    verify(&a, &h, &event.node).await?;
    if event.is_player && !event.id.is_empty() && managed(&event.app, &event.vhost, &event.stream) {
        a.live.detach_session(&event.stream, &event.id).await;
    }
    Ok(Json(json!({"code":0,"msg":"success"})))
}
pub async fn none_reader(
    State(a): State<App>,
    h: HeaderMap,
    Json(event): Json<NoneReaderEvent>,
) -> Result<Json<Value>, Code> {
    verify(&a, &h, &event.node).await?;
    Ok(Json(json!({"code":0,"close":false})))
}
pub async fn publish(
    State(a): State<App>,
    h: HeaderMap,
    Json(event): Json<PublishEvent>,
) -> Result<Json<Value>, Code> {
    verify(&a, &h, &event.node).await?;
    if event.app == "rtp" && event.vhost == "__defaultVhost__" {
        if event.stream.starts_with("wvp_talk_") {
            let allowed = match param(&event.params, "token") {
                Some(tok) => a.talk.authorize_publish(&event.stream, tok).await,
                None => false,
            };
            return Ok(if allowed {
                Json(json!({"code":0,"msg":"success"}))
            } else {
                Json(json!({"code":401,"msg":"unauthorized"}))
            });
        }
        if event.stream.starts_with("wvp_push_") {
            let supplied = param(&event.params, "token").or_else(|| param(&event.params, "key"));
            let node_id = a
                .media
                .resolve_hook_node_id(&a.db, &event.node)
                .await
                .unwrap_or_default();
            let allowed = match supplied {
                Some(tok) => {
                    a.streams
                        .authorize_publish(&a.db, &a.live, &event.stream, tok, &node_id)
                        .await
                }
                None => false,
            };
            return Ok(if allowed {
                Json(json!({"code":0,"msg":"success"}))
            } else {
                Json(json!({"code":401,"msg":"unauthorized"}))
            });
        }
        if event.stream.starts_with("wvp_proxy_") {
            let allowed = a.streams.has_enabled_proxy(&a.db, &event.stream).await;
            return Ok(if allowed {
                Json(json!({"code":0,"msg":"success"}))
            } else {
                Json(json!({"code":401,"msg":"unauthorized"}))
            });
        }
        if event.stream.starts_with("wvp_") {
            if event.stream.ends_with("_h264") {
                let supplied = param(&event.params, "token");
                if let Some(token_ok) = a.ffmpeg.verify_push_token(&event.stream, supplied).await {
                    return Ok(if token_ok {
                        Json(json!({"code":0,"msg":"success"}))
                    } else {
                        Json(json!({"code":401,"msg":"unauthorized"}))
                    });
                }
            }
            let base = event.stream.strip_suffix("_h264").unwrap_or(&event.stream);
            let allowed = a.live.has_stream(&event.stream).await || a.live.has_stream(base).await;
            return Ok(if allowed {
                Json(json!({"code":0,"msg":"success"}))
            } else {
                Json(json!({"code":401,"msg":"unauthorized"}))
            });
        }
    }
    Ok(Json(json!({"code":401,"msg":"unauthorized"})))
}
pub async fn record_mp4(
    State(a): State<App>,
    h: HeaderMap,
    Json(event): Json<RecordMp4Event>,
) -> Result<Json<Value>, Code> {
    verify(&a, &h, &event.node).await?;
    if managed(&event.app, &event.vhost, &event.stream) {
        let duration = if event.time_len.is_finite() && event.time_len > 0.0 {
            event.time_len.round() as i64
        } else {
            0
        };
        let ok = a
            .cloud_record
            .ingest_mp4(
                &a.db,
                &a.live,
                crate::cloud_record::Mp4File {
                    node: &event.node,
                    stream: &event.stream,
                    file_name: &event.file_name,
                    file_path: &event.file_path,
                    file_size: event.file_size,
                    start_time: event.start_time,
                    duration,
                    record_tag: &event.record_tag,
                    storage_type: &event.storage_type,
                    s3_endpoint: &event.s3_endpoint,
                    s3_public_endpoint: &event.s3_public_endpoint,
                    s3_bucket: &event.s3_bucket,
                    s3_region: &event.s3_region,
                    s3_object_key: &event.s3_object_key,
                },
            )
            .await;
        if !ok {
            a.metrics.record_write_error();
        }
    }
    Ok(Json(json!({"code":0,"msg":"success"})))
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
        tracks: Vec::new(),
    };
    let key = "a".repeat(32);
    assert!(!accepts(&h, &key, "node", &event.node));
    h.insert("x-wvp-hook", key.parse().unwrap());
    assert!(!accepts(&h, &key, "other", &event.node));
    assert!(!accepts(&h, &"b".repeat(32), "node", &event.node));
    assert!(accepts(&h, &key, "node", &event.node));
}

#[test]
fn parses_play_token_from_zlm_params() {
    assert_eq!(param("token=deadbeef", "token"), Some("deadbeef"));
    assert_eq!(param("?foo=1&token=cafe01&bar=2", "token"), Some("cafe01"));
    assert_eq!(param("foo=1&bar=2", "token"), None);
    assert_eq!(param("token=", "token"), None);
}
