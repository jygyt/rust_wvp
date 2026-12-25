//! H.265 transcode worker abstraction and client fallback policy.
use crate::{App, Code, auth};
use async_trait::async_trait;
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Codec {
    H264,
    H265,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FallbackAction {
    Direct,
    SwitchToH264Substream,
    TranscodeToH264,
    ClientSoftDecode,
    Unsupported,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct PlaybackCapabilities {
    pub hevc_supported: bool,
    pub has_h264_substream: bool,
    pub transcode_available: bool,
    pub allow_wasm_fallback: bool,
}

/// Ordered H.265 playback fallback decision aligned with `docs/architecture.md`:
/// 1) Direct play when H.264 or browser supports HEVC;
/// 2) Switch to H.264 substream;
/// 3) Dispatch isolated FFmpeg transcode worker;
/// 4) Optional client WASM/WebCodecs soft decode;
/// 5) Report unsupported.
pub fn decide_h265_fallback(codec: Codec, caps: &PlaybackCapabilities) -> FallbackAction {
    if codec != Codec::H265 || caps.hevc_supported {
        return FallbackAction::Direct;
    }
    if caps.has_h264_substream {
        FallbackAction::SwitchToH264Substream
    } else if caps.transcode_available {
        FallbackAction::TranscodeToH264
    } else if caps.allow_wasm_fallback {
        FallbackAction::ClientSoftDecode
    } else {
        FallbackAction::Unsupported
    }
}

#[derive(Clone, Debug, Serialize)]
#[allow(dead_code)]
pub struct TranscodeJob {
    pub job_id: String,
    pub source_stream: String,
    pub output_stream: String,
    pub target_codec: Codec,
}

#[async_trait]
#[allow(dead_code)]
pub trait TranscodeWorker: Send + Sync {
    fn name(&self) -> &'static str;
    fn available(&self) -> bool;
    async fn start_job(&self, source_stream: &str, target_codec: Codec) -> Result<TranscodeJob, String>;
    async fn stop_job(&self, job_id: &str) -> Result<(), String>;
}

pub struct NoopTranscodeWorker;

#[async_trait]
impl TranscodeWorker for NoopTranscodeWorker {
    fn name(&self) -> &'static str {
        "noop"
    }
    fn available(&self) -> bool {
        false
    }
    async fn start_job(&self, _source_stream: &str, _target_codec: Codec) -> Result<TranscodeJob, String> {
        Err("FFmpeg transcode worker is not configured".into())
    }
    async fn stop_job(&self, _job_id: &str) -> Result<(), String> {
        Ok(())
    }
}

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
