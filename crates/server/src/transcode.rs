//! H.265 -> H.264 FFmpeg transcode worker pool and fallback policy endpoints.
use crate::{App, Code, auth, token};
use async_trait::async_trait;
use axum::{
    Json,
    extract::{Path, Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, path::PathBuf, process::Stdio, sync::Arc};
use tokio::{
    process::{Child, Command},
    sync::Mutex,
};
pub use wvp_core::transcode::*;

struct RunningJob {
    job: TranscodeJob,
    push_token: String,
    last_error: Arc<Mutex<Option<String>>>,
    child: Option<Child>,
}

#[derive(Clone)]
pub struct FfmpegTranscodeWorker {
    bin: Option<PathBuf>,
    hwaccel: String,
    max_jobs: usize,
    jobs: Arc<Mutex<HashMap<String, RunningJob>>>,
}

fn find_ffmpeg_bin() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("WVP_FFMPEG_BIN") {
        let p = PathBuf::from(raw.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let exe_name = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(exe_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

impl FfmpegTranscodeWorker {
    pub fn from_env() -> Self {
        let bin = find_ffmpeg_bin();
        let hwaccel = std::env::var("WVP_FFMPEG_HWACCEL")
            .unwrap_or_else(|_| "none".into())
            .trim()
            .to_ascii_lowercase();
        let max_jobs = std::env::var("WVP_TRANSCODE_MAX")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(4)
            .clamp(1, 32);
        Self {
            bin,
            hwaccel,
            max_jobs,
            jobs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn start_stream_transcode(
        &self,
        source_stream: &str,
        source_url: &str,
        target_rtmp_base: &str,
    ) -> Result<TranscodeJob, String> {
        let Some(bin) = &self.bin else {
            return Err("ffmpeg binary not found; set WVP_FFMPEG_BIN or install ffmpeg".into());
        };
        let output_stream = format!("{source_stream}_h264");
        let mut jobs = self.jobs.lock().await;
        // Prune exited children
        jobs.retain(|_, rj| {
            rj.child
                .as_mut()
                .map(|c| matches!(c.try_wait(), Ok(None)))
                .unwrap_or(false)
        });
        if let Some(existing) = jobs.get(&output_stream) {
            return Ok(existing.job.clone());
        }
        if jobs.len() >= self.max_jobs {
            return Err(format!(
                "transcode worker pool at capacity ({})",
                self.max_jobs
            ));
        }

        let push_token = format!("{:032x}", rand::random::<u128>());
        let sep = if target_rtmp_base.contains('?') {
            "&"
        } else {
            "?"
        };
        let target_rtmp_url = format!("{target_rtmp_base}{sep}token={push_token}");

        let mut cmd = Command::new(bin);
        cmd.arg("-loglevel").arg("error");
        match self.hwaccel.as_str() {
            "nvenc" | "cuda" => {
                cmd.args(["-hwaccel", "cuda"]);
            }
            "vaapi" => {
                cmd.args(["-hwaccel", "vaapi"]);
            }
            "qsv" => {
                cmd.args(["-hwaccel", "qsv"]);
            }
            _ => {}
        }
        cmd.args([
            "-fflags",
            "nobuffer",
            "-flags",
            "low_delay",
            "-i",
            source_url,
        ]);
        let vcodec = match self.hwaccel.as_str() {
            "nvenc" | "cuda" => "h264_nvenc",
            "vaapi" => "h264_vaapi",
            "qsv" => "h264_qsv",
            _ => "libx264",
        };
        cmd.args(["-c:v", vcodec]);
        if vcodec == "libx264" {
            cmd.args([
                "-preset",
                "veryfast",
                "-tune",
                "zerolatency",
                "-pix_fmt",
                "yuv420p",
            ]);
        }
        cmd.args(["-c:a", "aac", "-ar", "44100", "-f", "flv", &target_rtmp_url])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn ffmpeg transcode: {e}"))?;
        let last_error = Arc::new(Mutex::new(None::<String>));
        if let Some(stderr) = child.stderr.take() {
            let err_slot = last_error.clone();
            let stream_tag = output_stream.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncBufReadExt, BufReader};
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let clean: String =
                        line.chars().filter(|c| !c.is_control()).take(240).collect();
                    if !clean.is_empty() {
                        tracing::warn!(stream = %stream_tag, ffmpeg_stderr = %clean, "ffmpeg_transcode_stderr");
                        *err_slot.lock().await = Some(clean);
                    }
                }
            });
        }
        let job = TranscodeJob {
            job_id: output_stream.clone(),
            source_stream: source_stream.to_owned(),
            output_stream: output_stream.clone(),
            target_codec: Codec::H264,
        };
        jobs.insert(
            output_stream,
            RunningJob {
                job: job.clone(),
                push_token,
                last_error,
                child: Some(child),
            },
        );
        Ok(job)
    }

    /// Returns `Some(true)` if `stream` has an active FFmpeg job and `supplied` matches its secret
    /// push token, `Some(false)` if active but token mismatches/missing, or `None` if unmanaged.
    pub async fn verify_push_token(&self, stream: &str, supplied: Option<&str>) -> Option<bool> {
        use subtle::ConstantTimeEq;
        let jobs = self.jobs.lock().await;
        let rj = jobs.get(stream)?;
        Some(supplied.is_some_and(|tok| bool::from(rj.push_token.as_bytes().ct_eq(tok.as_bytes()))))
    }

    pub async fn last_error(&self, job_id: &str) -> Option<String> {
        let slot = self
            .jobs
            .lock()
            .await
            .get(job_id)
            .map(|rj| rj.last_error.clone())?;
        slot.lock().await.clone()
    }

    #[cfg(test)]
    pub async fn register_test_token(&self, stream: &str, push_token: &str) {
        let mut jobs = self.jobs.lock().await;
        jobs.insert(
            stream.to_owned(),
            RunningJob {
                job: TranscodeJob {
                    job_id: stream.to_owned(),
                    source_stream: stream.strip_suffix("_h264").unwrap_or(stream).to_owned(),
                    output_stream: stream.to_owned(),
                    target_codec: Codec::H264,
                },
                push_token: push_token.to_owned(),
                last_error: Arc::new(Mutex::new(None)),
                child: None,
            },
        );
    }

    pub async fn is_job_alive(&self, job_id: &str) -> bool {
        let mut jobs = self.jobs.lock().await;
        let Some(rj) = jobs.get_mut(job_id) else {
            return false;
        };
        rj.child
            .as_mut()
            .map(|c| matches!(c.try_wait(), Ok(None)))
            .unwrap_or(false)
    }

    pub async fn reap_orphan_jobs(&self, live: &crate::live::Pool) -> usize {
        let mut to_kill = Vec::new();
        {
            let mut jobs = self.jobs.lock().await;
            let keys: Vec<(String, String)> = jobs
                .iter()
                .map(|(k, rj)| (k.clone(), rj.job.source_stream.clone()))
                .collect();
            for (job_id, src) in keys {
                let alive = jobs
                    .get_mut(&job_id)
                    .and_then(|rj| rj.child.as_mut())
                    .is_some_and(|c| matches!(c.try_wait(), Ok(None)));
                if (!alive || !live.has_stream(&src).await)
                    && let Some(rj) = jobs.remove(&job_id)
                {
                    to_kill.push(rj);
                }
            }
        }
        let count = to_kill.len();
        for mut rj in to_kill {
            if let Some(mut c) = rj.child.take() {
                let _ = c.kill().await;
                let _ = c.wait().await;
            }
        }
        count
    }

    pub async fn shutdown_all(&self) {
        let mut jobs = self.jobs.lock().await;
        for (_, mut rj) in jobs.drain() {
            if let Some(mut c) = rj.child.take() {
                let _ = c.kill().await;
                let _ = c.wait().await;
            }
        }
    }
}

#[async_trait]
impl TranscodeWorker for FfmpegTranscodeWorker {
    fn name(&self) -> &'static str {
        if self.bin.is_some() { "ffmpeg" } else { "noop" }
    }

    fn available(&self) -> bool {
        self.bin.is_some()
    }

    async fn start_job(
        &self,
        source_stream: &str,
        target_codec: Codec,
    ) -> Result<TranscodeJob, String> {
        if self.bin.is_none() {
            return Err("FFmpeg transcode worker is not configured".into());
        }
        Ok(TranscodeJob {
            job_id: format!("{source_stream}_h264"),
            source_stream: source_stream.to_owned(),
            output_stream: format!("{source_stream}_h264"),
            target_codec,
        })
    }

    async fn stop_job(&self, job_id: &str) -> Result<(), String> {
        if let Some(mut rj) = self.jobs.lock().await.remove(job_id)
            && let Some(mut c) = rj.child.take()
        {
            let _ = c.kill().await;
            let _ = c.wait().await;
        }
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

#[derive(Deserialize)]
pub struct TranscodeReq {
    pub lease: String,
}

pub async fn start_live_transcode(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<TranscodeReq>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "live:play", &channel_id).await?;
    let owner = token(&h)?;
    let (stream, media, flv_tok, ts_tok) = a
        .live
        .transcode_source_for_owner(&channel_id, &p.lease, owner.as_str())
        .await?;
    let output_stream = format!("{stream}_h264");
    let source_url = media.local_stream_url(&stream);
    let target_base = media.local_stream_url(&output_stream);
    let job = a
        .ffmpeg
        .start_stream_transcode(&stream, &source_url, &target_base)
        .await
        .map_err(|_| Code::SERVICE_UNAVAILABLE)?;

    // Wait briefly for FFmpeg to publish `{stream}_h264` onto ZLM before handing URLs to browser
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(6);
    loop {
        if media.online(&job.output_stream).await == Some(true) {
            break;
        }
        if !a.ffmpeg.is_job_alive(&job.job_id).await {
            if let Some(err_msg) = a.ffmpeg.last_error(&job.job_id).await {
                tracing::warn!(stream = %job.output_stream, error = %err_msg, "ffmpeg_transcode_exited_early");
            }
            return Err(Code::BAD_GATEWAY);
        }
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }

    crate::audit::record(
        &a.db,
        &actor,
        "live.transcode.h264",
        &channel_id,
        &job.output_stream,
    )
    .await;
    Ok(Json(json!({
        "job_id": job.job_id,
        "output_stream": job.output_stream,
        "video_codec": "H264",
        "url": media.playback(&job.output_stream, &flv_tok),
        "ts_url": media.ts_playback(&job.output_stream, &ts_tok),
    })))
}
