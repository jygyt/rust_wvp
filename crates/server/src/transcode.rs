//! HTTP endpoint for H.265 transcode worker fallback policy (domain types live in `wvp_core::transcode`).
use crate::{App, Code, auth};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
pub use wvp_core::transcode::*;

#[derive(Deserialize)]
pub struct PolicyQuery {
    #[serde(default)]
    codec: Option<Codec>,
    #[serde(default)]
    hevc: bool,
    #[serde(default = "yes")]
    substream: bool,
    #[serde(default)]
    wasm: bool,
}

fn yes() -> bool {
    true
}

pub async fn policy(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<PolicyQuery>,
) -> Result<Json<Value>, Code> {
    auth::account(&a, &h).await?;
    let available = a.transcoder.available();
    let caps = PlaybackCapabilities {
        hevc_supported: q.hevc,
        has_h264_substream: q.substream,
        transcode_available: available,
        allow_wasm_fallback: q.wasm,
    };
    let action = decide_h265_fallback(q.codec.unwrap_or(Codec::H265), &caps);
    Ok(Json(json!({
        "worker": a.transcoder.name(),
        "available": available,
        "recommended_action": action,
        "fallback_order": [
            "switch_to_h264_substream",
            "transcode_to_h264",
            "client_soft_decode"
        ],
        "hls_window_secs": 30
    })))
}
