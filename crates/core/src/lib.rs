//! Core domain primitives, transcode fallback policy, tracing redaction, and Prometheus metrics.
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

pub mod obs;

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    #[default]
    Main,
    Sub,
}

impl Profile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Sub => "sub",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RtpMode {
    #[default]
    Udp,
    TcpPassive,
    TcpActive,
}

impl RtpMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "udp" => Some(Self::Udp),
            "tcp_passive" => Some(Self::TcpPassive),
            "tcp_active" => Some(Self::TcpActive),
            _ => None,
        }
    }
}

pub fn digits(v: &str, n: usize) -> bool {
    v.len() == n && v.bytes().all(|b| b.is_ascii_digit())
}

pub mod transcode {
    use super::*;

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
    pub struct TranscodeJob {
        pub job_id: String,
        pub source_stream: String,
        pub output_stream: String,
        pub target_codec: Codec,
    }

    #[async_trait]
    pub trait TranscodeWorker: Send + Sync {
        fn name(&self) -> &'static str;
        fn available(&self) -> bool;
        async fn start_job(
            &self,
            source_stream: &str,
            target_codec: Codec,
        ) -> Result<TranscodeJob, String>;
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
        async fn start_job(
            &self,
            _source_stream: &str,
            _target_codec: Codec,
        ) -> Result<TranscodeJob, String> {
            Err("FFmpeg transcode worker is not configured".into())
        }
        async fn stop_job(&self, _job_id: &str) -> Result<(), String> {
            Ok(())
        }
    }
}
