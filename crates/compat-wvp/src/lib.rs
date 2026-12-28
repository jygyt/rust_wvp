//! Standalone legacy WVP-GB28181-Pro REST API compatibility layer (A13).
//!
//! Decouples legacy Header Token (`access-token`) authentication, WVP response
//! envelopes (`{ code, msg, data }`), PageHelper pagination (`PageInfo`), and
//! legacy `(deviceId, channelId, streamId) <-> (channel_id, lease)` translation
//! from `/api/v1` while delegating all RBAC and lease semantics to `CompatBackend`.

use async_trait::async_trait;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

pub const ACCESS_TOKEN_HEADER: &str = "access-token";

static REQ_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WvpResult<T> {
    pub code: i32,
    pub msg: String,
    pub data: Option<T>,
}

impl<T> WvpResult<T> {
    pub fn ok(data: T) -> Self {
        Self {
            code: 0,
            msg: "success".into(),
            data: Some(data),
        }
    }

    pub fn err(code: i32, msg: impl Into<String>) -> Self {
        Self {
            code,
            msg: msg.into(),
            data: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PageInfo<T> {
    pub total: usize,
    pub list: Vec<T>,
    pub page_num: usize,
    pub page_size: usize,
    pub size: usize,
    pub start_row: usize,
    pub end_row: usize,
    pub pages: usize,
    pub pre_page: usize,
    pub next_page: usize,
    pub is_first_page: bool,
    pub is_last_page: bool,
    pub has_previous_page: bool,
    pub has_next_page: bool,
}

pub fn paginate<T>(items: Vec<T>, page: usize, count: usize) -> PageInfo<T> {
    let total = items.len();
    let page_size = count.clamp(1, 200);
    let page_num = page.max(1);
    let pages = total.div_ceil(page_size);
    let start_idx = (page_num - 1).saturating_mul(page_size);
    let list: Vec<T> = if start_idx >= total {
        Vec::new()
    } else {
        items.into_iter().skip(start_idx).take(page_size).collect()
    };
    let size = list.len();
    let (start_row, end_row) = if size == 0 {
        (0, 0)
    } else {
        (start_idx + 1, start_idx + size)
    };
    let is_first_page = page_num == 1;
    let is_last_page = pages == 0 || page_num >= pages;
    let has_previous_page = page_num > 1 && pages > 0;
    let has_next_page = page_num < pages;
    let pre_page = if has_previous_page {
        (page_num - 1).min(pages)
    } else {
        0
    };
    let next_page = if has_next_page { page_num + 1 } else { 0 };
    PageInfo {
        total,
        list,
        page_num,
        page_size,
        size,
        start_row,
        end_row,
        pages,
        pre_page,
        next_page,
        is_first_page,
        is_last_page,
        has_previous_page,
        has_next_page,
    }
}

#[derive(Debug, Clone)]
pub struct CompatError {
    pub status: StatusCode,
    pub code: i32,
    pub msg: String,
}

impl CompatError {
    pub fn new(status: StatusCode, code: i32, msg: impl Into<String>) -> Self {
        Self {
            status,
            code,
            msg: msg.into(),
        }
    }

    pub fn from_status(status: StatusCode) -> Self {
        let (code, msg) = match status {
            StatusCode::BAD_REQUEST => (100, "请求参数错误"),
            StatusCode::UNAUTHORIZED => (401, "未登录或令牌无效"),
            StatusCode::FORBIDDEN => (403, "无权限访问该资源"),
            StatusCode::NOT_FOUND => (404, "目标资源不存在"),
            StatusCode::CONFLICT => (409, "资源状态冲突或设备离线"),
            StatusCode::BAD_GATEWAY => (502, "媒体节点响应异常"),
            StatusCode::SERVICE_UNAVAILABLE => (503, "媒体服务不可用"),
            _ => (500, "服务内部错误"),
        };
        Self::new(status, code, msg)
    }
}

impl IntoResponse for CompatError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(WvpResult::<Value>::err(self.code, self.msg)),
        )
            .into_response()
    }
}

pub fn extract_access_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(ACCESS_TOKEN_HEADER)?.to_str().ok()?.trim();
    if raw.is_empty() || raw.len() > 256 || !raw.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    Some(raw.to_owned())
}

fn clamp_speed(v: Option<u32>) -> u8 {
    v.unwrap_or(100).clamp(1, 255) as u8
}

pub fn translate_ptz_command(
    command: &str,
    horizon_speed: Option<u32>,
    vertical_speed: Option<u32>,
    zoom_speed: Option<u32>,
) -> Option<(&'static str, u8)> {
    let h = clamp_speed(horizon_speed);
    let v = clamp_speed(vertical_speed);
    let z = clamp_speed(zoom_speed);
    let hv = h.max(v);
    match command.trim().to_ascii_lowercase().as_str() {
        "left" => Some(("left", h)),
        "right" => Some(("right", h)),
        "up" => Some(("up", v)),
        "down" => Some(("down", v)),
        "upleft" | "up_left" | "up-left" => Some(("up-left", hv)),
        "upright" | "up_right" | "up-right" => Some(("up-right", hv)),
        "downleft" | "down_left" | "down-left" => Some(("down-left", hv)),
        "downright" | "down_right" | "down-right" => Some(("down-right", hv)),
        "zoomin" | "zoom_in" | "in" => Some(("in", z)),
        "zoomout" | "zoom_out" | "out" => Some(("out", z)),
        "stop" => Some(("stop", 0)),
        _ => None,
    }
}

pub fn normalize_wvp_time(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() != 19 {
        return None;
    }
    let b = s.as_bytes();
    let sep_ok = b[4] == b'-'
        && b[7] == b'-'
        && (b[10] == b'T' || b[10] == b' ')
        && b[13] == b':'
        && b[16] == b':';
    if !sep_ok {
        return None;
    }
    let digits_idx = [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18];
    if !digits_idx.iter().all(|&i| b[i].is_ascii_digit()) {
        return None;
    }
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    let hour: u32 = s[11..13].parse().ok()?;
    let min: u32 = s[14..16].parse().ok()?;
    let sec: u32 = s[17..19].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    Some(format!("{}T{}", &s[..10], &s[11..19]))
}

#[derive(Debug, Clone)]
pub struct LoginSession {
    pub username: String,
    pub access_token: String,
    pub roles: Vec<String>,
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedChannel {
    pub channel_id: String,
    pub device_id: String,
    pub code: String,
}

#[derive(Debug, Clone)]
pub struct StreamInfo {
    pub channel_id: String,
    pub lease_id: String,
    pub stream: String,
    pub ssrc: String,
    pub state: String,
    pub ws_flv: Option<String>,
    pub hls: Option<String>,
    pub flv: Option<String>,
}

impl StreamInfo {
    fn into_wvp_json(self, device_id: &str, channel_code: &str) -> Value {
        json!({
            "app": "rtp",
            "stream": self.stream,
            "deviceID": device_id,
            "channelId": channel_code,
            "internalChannelId": self.channel_id,
            "leaseId": self.lease_id,
            "ssrc": self.ssrc,
            "state": self.state,
            "status": self.state == "ready",
            "flv": self.flv,
            "ws_flv": self.ws_flv,
            "hls": self.hls,
        })
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DeviceFilter {
    pub query: Option<String>,
    pub status: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ChannelFilter {
    pub query: Option<String>,
    pub online: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum LeaseKey {
    Live {
        owner: String,
        device_id: String,
        channel_code: String,
    },
    Playback {
        owner: String,
        device_id: String,
        channel_code: String,
        stream_id: String,
    },
}

#[derive(Debug, Clone)]
pub struct LeaseEntry {
    pub channel_id: String,
    pub lease_id: String,
    pub stream: String,
}

/// Decoupled registry translating legacy WVP identifiers to `/api/v1` leases.
#[derive(Default, Clone)]
pub struct LeaseRegistry(Arc<Mutex<HashMap<LeaseKey, LeaseEntry>>>);

impl LeaseRegistry {
    pub fn record_live(&self, owner: &str, device_id: &str, channel_code: &str, entry: LeaseEntry) {
        if let Ok(mut map) = self.0.lock() {
            map.insert(
                LeaseKey::Live {
                    owner: owner.to_owned(),
                    device_id: device_id.to_owned(),
                    channel_code: channel_code.to_owned(),
                },
                entry,
            );
        }
    }

    pub fn get_live(&self, owner: &str, device_id: &str, channel_code: &str) -> Option<LeaseEntry> {
        self.0
            .lock()
            .ok()?
            .get(&LeaseKey::Live {
                owner: owner.to_owned(),
                device_id: device_id.to_owned(),
                channel_code: channel_code.to_owned(),
            })
            .cloned()
    }

    pub fn take_live(
        &self,
        owner: &str,
        device_id: &str,
        channel_code: &str,
    ) -> Option<LeaseEntry> {
        self.0.lock().ok()?.remove(&LeaseKey::Live {
            owner: owner.to_owned(),
            device_id: device_id.to_owned(),
            channel_code: channel_code.to_owned(),
        })
    }

    pub fn record_playback(
        &self,
        owner: &str,
        device_id: &str,
        channel_code: &str,
        stream_id: &str,
        entry: LeaseEntry,
    ) {
        if let Ok(mut map) = self.0.lock() {
            map.insert(
                LeaseKey::Playback {
                    owner: owner.to_owned(),
                    device_id: device_id.to_owned(),
                    channel_code: channel_code.to_owned(),
                    stream_id: stream_id.to_owned(),
                },
                entry,
            );
        }
    }

    pub fn take_playback(
        &self,
        owner: &str,
        device_id: &str,
        channel_code: &str,
        stream_id: &str,
    ) -> Option<LeaseEntry> {
        self.0.lock().ok()?.remove(&LeaseKey::Playback {
            owner: owner.to_owned(),
            device_id: device_id.to_owned(),
            channel_code: channel_code.to_owned(),
            stream_id: stream_id.to_owned(),
        })
    }

    pub fn clear_owner(&self, owner: &str) -> usize {
        let Ok(mut map) = self.0.lock() else {
            return 0;
        };
        let before = map.len();
        map.retain(|k, _| match k {
            LeaseKey::Live { owner: o, .. } | LeaseKey::Playback { owner: o, .. } => o != owner,
        });
        before - map.len()
    }
}

#[async_trait]
pub trait CompatBackend: Send + Sync + 'static {
    async fn login(&self, username: &str, password: &str) -> Result<LoginSession, CompatError>;
    async fn logout(&self, token: &str) -> Result<(), CompatError>;

    async fn list_devices(
        &self,
        token: &str,
        filter: DeviceFilter,
    ) -> Result<Vec<Value>, CompatError>;
    async fn list_device_channels(
        &self,
        token: &str,
        device_id: &str,
        filter: ChannelFilter,
    ) -> Result<Vec<Value>, CompatError>;

    async fn resolve_channel(
        &self,
        token: &str,
        device_id: &str,
        channel_code: &str,
        action: &str,
    ) -> Result<ResolvedChannel, CompatError>;

    async fn start_live(
        &self,
        token: &str,
        channel_id: &str,
        sub_stream: bool,
    ) -> Result<StreamInfo, CompatError>;
    async fn stop_live(
        &self,
        token: &str,
        channel_id: &str,
        lease_id: &str,
    ) -> Result<(), CompatError>;

    async fn ptz_control(
        &self,
        token: &str,
        channel_id: &str,
        lease_id: &str,
        direction: &str,
        speed: u8,
    ) -> Result<(), CompatError>;

    async fn query_records(
        &self,
        token: &str,
        channel_id: &str,
        start_time: &str,
        end_time: &str,
    ) -> Result<Value, CompatError>;
    async fn start_playback(
        &self,
        token: &str,
        channel_id: &str,
        start_time: &str,
        end_time: &str,
    ) -> Result<StreamInfo, CompatError>;
    async fn stop_playback(
        &self,
        token: &str,
        channel_id: &str,
        lease_id: &str,
    ) -> Result<(), CompatError>;
    async fn start_download(
        &self,
        token: &str,
        channel_id: &str,
        start_time: &str,
        end_time: &str,
        speed: u8,
    ) -> Result<Value, CompatError>;

    async fn list_proxies(
        &self,
        token: &str,
        query: Option<&str>,
    ) -> Result<Vec<Value>, CompatError>;
    async fn list_push(&self, token: &str, query: Option<&str>) -> Result<Vec<Value>, CompatError>;
    async fn list_platforms(&self, token: &str) -> Result<Vec<Value>, CompatError>;
    async fn list_media_servers(&self, token: &str) -> Result<Vec<Value>, CompatError>;
}

struct CompatState<B> {
    backend: Arc<B>,
    leases: LeaseRegistry,
}

impl<B> Clone for CompatState<B> {
    fn clone(&self) -> Self {
        Self {
            backend: self.backend.clone(),
            leases: self.leases.clone(),
        }
    }
}

fn require_token(headers: &HeaderMap) -> Result<String, CompatError> {
    extract_access_token(headers).ok_or_else(|| CompatError::from_status(StatusCode::UNAUTHORIZED))
}

#[derive(Deserialize)]
struct LoginParams {
    username: Option<String>,
    password: Option<String>,
}

fn login_response(session: LoginSession) -> Response {
    let role_name = session.roles.first().cloned().unwrap_or_default();
    let token = session.access_token.clone();
    let payload = WvpResult::ok(json!({
        "id": 1,
        "username": session.username,
        "accessToken": session.access_token,
        "role": { "id": 1, "name": role_name },
        "roles": session.roles,
        "permissions": session.permissions,
    }));
    let mut res = (StatusCode::OK, Json(payload)).into_response();
    if let Ok(val) = HeaderValue::from_str(&token) {
        res.headers_mut().insert(ACCESS_TOKEN_HEADER, val);
    }
    res
}

async fn login_get<B: CompatBackend>(
    State(st): State<CompatState<B>>,
    Query(q): Query<LoginParams>,
) -> Result<Response, CompatError> {
    let username = q.username.as_deref().unwrap_or("").trim();
    let password = q.password.as_deref().unwrap_or("");
    if username.is_empty() || password.is_empty() {
        return Err(CompatError::new(
            StatusCode::BAD_REQUEST,
            100,
            "用户名或密码不能为空",
        ));
    }
    let session = st.backend.login(username, password).await?;
    Ok(login_response(session))
}

async fn login_post<B: CompatBackend>(
    State(st): State<CompatState<B>>,
    Query(q): Query<LoginParams>,
    body: Bytes,
) -> Result<Response, CompatError> {
    let parsed: Option<LoginParams> =
        if body.is_empty() {
            None
        } else {
            Some(serde_json::from_slice(&body).map_err(|_| {
                CompatError::new(StatusCode::BAD_REQUEST, 100, "登录请求体格式错误")
            })?)
        };
    let username = parsed
        .as_ref()
        .and_then(|p| p.username.as_deref())
        .or(q.username.as_deref())
        .unwrap_or("")
        .trim();
    let password = parsed
        .as_ref()
        .and_then(|p| p.password.as_deref())
        .or(q.password.as_deref())
        .unwrap_or("");
    if username.is_empty() || password.is_empty() {
        return Err(CompatError::new(
            StatusCode::BAD_REQUEST,
            100,
            "用户名或密码不能为空",
        ));
    }
    let session = st.backend.login(username, password).await?;
    Ok(login_response(session))
}

async fn logout<B: CompatBackend>(
    State(st): State<CompatState<B>>,
    headers: HeaderMap,
) -> Result<Json<WvpResult<Value>>, CompatError> {
    let token = require_token(&headers)?;
    st.leases.clear_owner(&token);
    st.backend.logout(&token).await?;
    Ok(Json(WvpResult::ok(Value::Null)))
}

#[derive(Deserialize)]
struct PageQuery {
    #[serde(default = "default_page")]
    page: usize,
    #[serde(default = "default_count")]
    count: usize,
    query: Option<String>,
    status: Option<bool>,
    online: Option<bool>,
}
fn default_page() -> usize {
    1
}
fn default_count() -> usize {
    15
}

async fn list_devices<B: CompatBackend>(
    State(st): State<CompatState<B>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> Result<Json<WvpResult<PageInfo<Value>>>, CompatError> {
    let token = require_token(&headers)?;
    let items = st
        .backend
        .list_devices(
            &token,
            DeviceFilter {
                query: q.query,
                status: q.status,
            },
        )
        .await?;
    Ok(Json(WvpResult::ok(paginate(items, q.page, q.count))))
}

async fn list_device_channels<B: CompatBackend>(
    State(st): State<CompatState<B>>,
    headers: HeaderMap,
    Path(device_id): Path<String>,
    Query(q): Query<PageQuery>,
) -> Result<Json<WvpResult<PageInfo<Value>>>, CompatError> {
    let token = require_token(&headers)?;
    let items = st
        .backend
        .list_device_channels(
            &token,
            &device_id,
            ChannelFilter {
                query: q.query,
                online: q.online,
            },
        )
        .await?;
    Ok(Json(WvpResult::ok(paginate(items, q.page, q.count))))
}

#[derive(Deserialize)]
struct PlayQuery {
    #[serde(default)]
    stream: Option<String>,
}

async fn play_start<B: CompatBackend>(
    State(st): State<CompatState<B>>,
    headers: HeaderMap,
    Path((device_id, channel_code)): Path<(String, String)>,
    Query(q): Query<PlayQuery>,
) -> Result<Json<WvpResult<Value>>, CompatError> {
    let token = require_token(&headers)?;
    let ch = st
        .backend
        .resolve_channel(&token, &device_id, &channel_code, "live:play")
        .await?;
    let sub_stream = matches!(
        q.stream.as_deref().map(str::trim),
        Some("sub" | "1" | "SUB")
    );
    let info = st
        .backend
        .start_live(&token, &ch.channel_id, sub_stream)
        .await?;
    st.leases.record_live(
        &token,
        &ch.device_id,
        &ch.code,
        LeaseEntry {
            channel_id: ch.channel_id.clone(),
            lease_id: info.lease_id.clone(),
            stream: info.stream.clone(),
        },
    );
    Ok(Json(WvpResult::ok(
        info.into_wvp_json(&ch.device_id, &ch.code),
    )))
}

async fn play_stop<B: CompatBackend>(
    State(st): State<CompatState<B>>,
    headers: HeaderMap,
    Path((device_id, channel_code)): Path<(String, String)>,
) -> Result<Json<WvpResult<Value>>, CompatError> {
    let token = require_token(&headers)?;
    if let Some(entry) = st.leases.take_live(&token, &device_id, &channel_code) {
        st.backend
            .stop_live(&token, &entry.channel_id, &entry.lease_id)
            .await?;
    }
    Ok(Json(WvpResult::ok(Value::Null)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PtzQuery {
    command: String,
    horizon_speed: Option<u32>,
    vertical_speed: Option<u32>,
    zoom_speed: Option<u32>,
}

async fn ptz_control<B: CompatBackend>(
    State(st): State<CompatState<B>>,
    headers: HeaderMap,
    Path((device_id, channel_code)): Path<(String, String)>,
    Query(q): Query<PtzQuery>,
) -> Result<Json<WvpResult<Value>>, CompatError> {
    let token = require_token(&headers)?;
    let (direction, speed) =
        translate_ptz_command(&q.command, q.horizon_speed, q.vertical_speed, q.zoom_speed)
            .ok_or_else(|| CompatError::new(StatusCode::BAD_REQUEST, 100, "不支持的云台指令"))?;
    let ch = st
        .backend
        .resolve_channel(&token, &device_id, &channel_code, "ptz:control")
        .await?;
    let entry = st
        .leases
        .get_live(&token, &ch.device_id, &ch.code)
        .ok_or_else(|| {
            CompatError::new(
                StatusCode::FORBIDDEN,
                403,
                "云台控制前请先通过当前令牌发起实时点播租约",
            )
        })?;
    st.backend
        .ptz_control(&token, &entry.channel_id, &entry.lease_id, direction, speed)
        .await?;
    Ok(Json(WvpResult::ok(Value::Null)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordTimeQuery {
    start_time: String,
    end_time: String,
    download_speed: Option<u8>,
}

async fn record_query<B: CompatBackend>(
    State(st): State<CompatState<B>>,
    headers: HeaderMap,
    Path((device_id, channel_code)): Path<(String, String)>,
    Query(q): Query<RecordTimeQuery>,
) -> Result<Json<WvpResult<Value>>, CompatError> {
    let token = require_token(&headers)?;
    let start = normalize_wvp_time(&q.start_time)
        .ok_or_else(|| CompatError::new(StatusCode::BAD_REQUEST, 100, "startTime 格式错误"))?;
    let end = normalize_wvp_time(&q.end_time)
        .ok_or_else(|| CompatError::new(StatusCode::BAD_REQUEST, 100, "endTime 格式错误"))?;
    let ch = st
        .backend
        .resolve_channel(&token, &device_id, &channel_code, "live:play")
        .await?;
    let res = st
        .backend
        .query_records(&token, &ch.channel_id, &start, &end)
        .await?;
    Ok(Json(WvpResult::ok(res)))
}

async fn playback_start<B: CompatBackend>(
    State(st): State<CompatState<B>>,
    headers: HeaderMap,
    Path((device_id, channel_code)): Path<(String, String)>,
    Query(q): Query<RecordTimeQuery>,
) -> Result<Json<WvpResult<Value>>, CompatError> {
    let token = require_token(&headers)?;
    let start = normalize_wvp_time(&q.start_time)
        .ok_or_else(|| CompatError::new(StatusCode::BAD_REQUEST, 100, "startTime 格式错误"))?;
    let end = normalize_wvp_time(&q.end_time)
        .ok_or_else(|| CompatError::new(StatusCode::BAD_REQUEST, 100, "endTime 格式错误"))?;
    let ch = st
        .backend
        .resolve_channel(&token, &device_id, &channel_code, "live:play")
        .await?;
    let info = st
        .backend
        .start_playback(&token, &ch.channel_id, &start, &end)
        .await?;
    st.leases.record_playback(
        &token,
        &ch.device_id,
        &ch.code,
        &info.stream,
        LeaseEntry {
            channel_id: ch.channel_id.clone(),
            lease_id: info.lease_id.clone(),
            stream: info.stream.clone(),
        },
    );
    Ok(Json(WvpResult::ok(
        info.into_wvp_json(&ch.device_id, &ch.code),
    )))
}

async fn playback_stop<B: CompatBackend>(
    State(st): State<CompatState<B>>,
    headers: HeaderMap,
    Path((device_id, channel_code, stream_id)): Path<(String, String, String)>,
) -> Result<Json<WvpResult<Value>>, CompatError> {
    let token = require_token(&headers)?;
    if let Some(entry) = st
        .leases
        .take_playback(&token, &device_id, &channel_code, &stream_id)
    {
        st.backend
            .stop_playback(&token, &entry.channel_id, &entry.lease_id)
            .await?;
    }
    Ok(Json(WvpResult::ok(Value::Null)))
}

async fn download_start<B: CompatBackend>(
    State(st): State<CompatState<B>>,
    headers: HeaderMap,
    Path((device_id, channel_code)): Path<(String, String)>,
    Query(q): Query<RecordTimeQuery>,
) -> Result<Json<WvpResult<Value>>, CompatError> {
    let token = require_token(&headers)?;
    let start = normalize_wvp_time(&q.start_time)
        .ok_or_else(|| CompatError::new(StatusCode::BAD_REQUEST, 100, "startTime 格式错误"))?;
    let end = normalize_wvp_time(&q.end_time)
        .ok_or_else(|| CompatError::new(StatusCode::BAD_REQUEST, 100, "endTime 格式错误"))?;
    let speed = q.download_speed.unwrap_or(4);
    if !(1..=8).contains(&speed) {
        return Err(CompatError::new(
            StatusCode::BAD_REQUEST,
            100,
            "downloadSpeed 需在 1..=8 之间",
        ));
    }
    let ch = st
        .backend
        .resolve_channel(&token, &device_id, &channel_code, "live:play")
        .await?;
    let res = st
        .backend
        .start_download(&token, &ch.channel_id, &start, &end, speed)
        .await?;
    Ok(Json(WvpResult::ok(res)))
}

async fn list_proxies<B: CompatBackend>(
    State(st): State<CompatState<B>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> Result<Json<WvpResult<PageInfo<Value>>>, CompatError> {
    let token = require_token(&headers)?;
    let items = st.backend.list_proxies(&token, q.query.as_deref()).await?;
    Ok(Json(WvpResult::ok(paginate(items, q.page, q.count))))
}

async fn list_push<B: CompatBackend>(
    State(st): State<CompatState<B>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> Result<Json<WvpResult<PageInfo<Value>>>, CompatError> {
    let token = require_token(&headers)?;
    let items = st.backend.list_push(&token, q.query.as_deref()).await?;
    Ok(Json(WvpResult::ok(paginate(items, q.page, q.count))))
}

async fn list_platforms<B: CompatBackend>(
    State(st): State<CompatState<B>>,
    headers: HeaderMap,
    Path((count, page)): Path<(usize, usize)>,
) -> Result<Json<WvpResult<PageInfo<Value>>>, CompatError> {
    let token = require_token(&headers)?;
    let items = st.backend.list_platforms(&token).await?;
    Ok(Json(WvpResult::ok(paginate(items, page, count))))
}

async fn list_media_servers<B: CompatBackend>(
    State(st): State<CompatState<B>>,
    headers: HeaderMap,
) -> Result<Json<WvpResult<Vec<Value>>>, CompatError> {
    let token = require_token(&headers)?;
    let items = st.backend.list_media_servers(&token).await?;
    Ok(Json(WvpResult::ok(items)))
}

async fn compat_headers(req: Request, next: Next) -> Response {
    let req_id = req
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_graphic()))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("compat-{:016x}", REQ_SEQ.fetch_add(1, Ordering::Relaxed)));
    let mut res = next.run(req).await;
    if let Ok(v) = HeaderValue::from_str(&req_id) {
        res.headers_mut().insert("x-request-id", v);
    }
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

pub fn router<B: CompatBackend>(backend: Arc<B>) -> Router {
    let state = CompatState {
        backend,
        leases: LeaseRegistry::default(),
    };
    Router::new()
        .route("/api/user/login", get(login_get::<B>).post(login_post::<B>))
        .route("/api/user/logout", get(logout::<B>).post(logout::<B>))
        .route("/api/device/query/devices", get(list_devices::<B>))
        .route(
            "/api/device/query/devices/{device_id}/channels",
            get(list_device_channels::<B>),
        )
        .route(
            "/api/play/start/{device_id}/{channel_id}",
            get(play_start::<B>),
        )
        .route(
            "/api/play/stop/{device_id}/{channel_id}",
            get(play_stop::<B>),
        )
        .route(
            "/api/ptz/control/{device_id}/{channel_id}",
            post(ptz_control::<B>),
        )
        .route(
            "/api/gb_record/query/{device_id}/{channel_id}",
            get(record_query::<B>),
        )
        .route(
            "/api/playback/start/{device_id}/{channel_id}",
            get(playback_start::<B>),
        )
        .route(
            "/api/playback/stop/{device_id}/{channel_id}/{stream_id}",
            get(playback_stop::<B>),
        )
        .route(
            "/api/gb_record/download/start/{device_id}/{channel_id}",
            get(download_start::<B>),
        )
        .route("/api/proxy/list", get(list_proxies::<B>))
        .route("/api/push/list", get(list_push::<B>))
        .route(
            "/api/platform/query/{count}/{page}",
            get(list_platforms::<B>),
        )
        .route(
            "/api/server/media_server/list",
            get(list_media_servers::<B>),
        )
        .layer(middleware::from_fn(compat_headers))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;

    #[derive(Default)]
    struct MockBackend {
        stopped_live: Arc<Mutex<Vec<(String, String)>>>,
        stopped_pb: Arc<Mutex<Vec<(String, String)>>>,
        last_ptz: Arc<Mutex<Option<(String, String, u8)>>>,
        logged_out: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl CompatBackend for MockBackend {
        async fn login(&self, username: &str, password: &str) -> Result<LoginSession, CompatError> {
            if username == "admin" && password == "secret-123456" {
                Ok(LoginSession {
                    username: username.into(),
                    access_token: "tok-test-1".into(),
                    roles: vec!["administrator".into()],
                    permissions: vec!["device:list".into(), "live:play".into()],
                })
            } else {
                Err(CompatError::from_status(StatusCode::UNAUTHORIZED))
            }
        }

        async fn logout(&self, token: &str) -> Result<(), CompatError> {
            if token != "tok-test-1" {
                return Err(CompatError::from_status(StatusCode::UNAUTHORIZED));
            }
            self.logged_out.lock().unwrap().push(token.into());
            Ok(())
        }

        async fn list_devices(
            &self,
            token: &str,
            _filter: DeviceFilter,
        ) -> Result<Vec<Value>, CompatError> {
            if token != "tok-test-1" {
                return Err(CompatError::from_status(StatusCode::UNAUTHORIZED));
            }
            Ok((1..=5)
                .map(|i| json!({"deviceId": format!("3402000000132000000{i}"), "name": format!("D{i}"), "onLine": i % 2 == 1}))
                .collect())
        }

        async fn list_device_channels(
            &self,
            token: &str,
            device_id: &str,
            _filter: ChannelFilter,
        ) -> Result<Vec<Value>, CompatError> {
            if token != "tok-test-1" {
                return Err(CompatError::from_status(StatusCode::UNAUTHORIZED));
            }
            Ok((1..=3)
                .map(|i| json!({"deviceId": device_id, "channelId": format!("3402000000132000010{i}"), "name": format!("CH{i}")}))
                .collect())
        }

        async fn resolve_channel(
            &self,
            token: &str,
            device_id: &str,
            channel_code: &str,
            _action: &str,
        ) -> Result<ResolvedChannel, CompatError> {
            if token != "tok-test-1" {
                return Err(CompatError::from_status(StatusCode::UNAUTHORIZED));
            }
            if channel_code.ends_with("999") {
                return Err(CompatError::from_status(StatusCode::FORBIDDEN));
            }
            Ok(ResolvedChannel {
                channel_id: "ch-internal-1".into(),
                device_id: device_id.into(),
                code: channel_code.into(),
            })
        }

        async fn start_live(
            &self,
            _token: &str,
            channel_id: &str,
            _sub_stream: bool,
        ) -> Result<StreamInfo, CompatError> {
            Ok(StreamInfo {
                channel_id: channel_id.into(),
                lease_id: "lease-live-1".into(),
                stream: "wvp_live_1".into(),
                ssrc: "0200000001".into(),
                state: "ready".into(),
                ws_flv: Some("ws://127.0.0.1:8080/rtp/wvp_live_1.live.flv?token=t1".into()),
                hls: Some("http://127.0.0.1:8080/rtp/wvp_live_1/hls.m3u8?token=t1".into()),
                flv: Some("http://127.0.0.1:8080/rtp/wvp_live_1.live.flv?token=t1".into()),
            })
        }

        async fn stop_live(
            &self,
            _token: &str,
            channel_id: &str,
            lease_id: &str,
        ) -> Result<(), CompatError> {
            self.stopped_live
                .lock()
                .unwrap()
                .push((channel_id.into(), lease_id.into()));
            Ok(())
        }

        async fn ptz_control(
            &self,
            _token: &str,
            channel_id: &str,
            _lease_id: &str,
            direction: &str,
            speed: u8,
        ) -> Result<(), CompatError> {
            *self.last_ptz.lock().unwrap() = Some((channel_id.into(), direction.into(), speed));
            Ok(())
        }

        async fn query_records(
            &self,
            _token: &str,
            _channel_id: &str,
            start_time: &str,
            end_time: &str,
        ) -> Result<Value, CompatError> {
            Ok(json!({
                "name": "CH1",
                "deviceId": "34020000001320000101",
                "sumNum": 1,
                "recordList": [{
                    "deviceId": "34020000001320000101",
                    "startTime": start_time,
                    "endTime": end_time,
                    "fileSize": 1024
                }]
            }))
        }

        async fn start_playback(
            &self,
            _token: &str,
            channel_id: &str,
            _start_time: &str,
            _end_time: &str,
        ) -> Result<StreamInfo, CompatError> {
            Ok(StreamInfo {
                channel_id: channel_id.into(),
                lease_id: "lease-pb-1".into(),
                stream: "wvp_pb_1".into(),
                ssrc: "1200000001".into(),
                state: "starting".into(),
                ws_flv: None,
                hls: None,
                flv: None,
            })
        }

        async fn stop_playback(
            &self,
            _token: &str,
            channel_id: &str,
            lease_id: &str,
        ) -> Result<(), CompatError> {
            self.stopped_pb
                .lock()
                .unwrap()
                .push((channel_id.into(), lease_id.into()));
            Ok(())
        }

        async fn start_download(
            &self,
            _token: &str,
            _channel_id: &str,
            _start_time: &str,
            _end_time: &str,
            speed: u8,
        ) -> Result<Value, CompatError> {
            Ok(json!({"id": "dl-1", "stream": "wvp_dl_1", "speed": speed, "status": "downloading"}))
        }

        async fn list_proxies(
            &self,
            _token: &str,
            _query: Option<&str>,
        ) -> Result<Vec<Value>, CompatError> {
            Ok(vec![
                json!({"name": "p1", "app": "rtp", "stream": "wvp_proxy_1", "url": "rtsp://***:***@127.0.0.1/live"}),
            ])
        }

        async fn list_push(
            &self,
            _token: &str,
            _query: Option<&str>,
        ) -> Result<Vec<Value>, CompatError> {
            Ok(vec![
                json!({"name": "u1", "app": "rtp", "stream": "wvp_push_cam1", "pushIng": true}),
            ])
        }

        async fn list_platforms(&self, _token: &str) -> Result<Vec<Value>, CompatError> {
            Ok(vec![
                json!({"serverGBId": "34020000002000000099", "name": "UP1", "status": true}),
            ])
        }

        async fn list_media_servers(&self, _token: &str) -> Result<Vec<Value>, CompatError> {
            Ok(vec![
                json!({"id": "zlm-1", "ip": "127.0.0.1", "status": true}),
            ])
        }
    }

    async fn call(
        app: &Router,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value, HeaderMap) {
        let mut req = Request::builder().method(method).uri(uri);
        if let Some(t) = token {
            req = req.header(ACCESS_TOKEN_HEADER, t);
        }
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let req = req
            .body(Body::from(body.map(|v| v.to_string()).unwrap_or_default()))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
        let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, json, headers)
    }

    #[test]
    fn helpers_paginate_ptz_time_and_token() {
        let page = paginate(vec![1, 2, 3, 4, 5], 2, 2);
        assert_eq!(page.total, 5);
        assert_eq!(page.page_num, 2);
        assert_eq!(page.page_size, 2);
        assert_eq!(page.pages, 3);
        assert_eq!(page.list, vec![3, 4]);
        assert_eq!(page.start_row, 3);
        assert_eq!(page.end_row, 4);
        assert!(page.has_previous_page && page.has_next_page);
        assert!(!page.is_first_page && !page.is_last_page);

        assert_eq!(
            translate_ptz_command("left", Some(128), None, None),
            Some(("left", 128))
        );
        assert_eq!(
            translate_ptz_command("STOP", Some(100), None, None),
            Some(("stop", 0))
        );
        assert_eq!(
            translate_ptz_command("zoomIn", None, None, Some(50)),
            Some(("in", 50))
        );
        assert_eq!(translate_ptz_command("bogus", None, None, None), None);

        assert_eq!(
            normalize_wvp_time("2026-12-25 08:00:00"),
            Some("2026-12-25T08:00:00".into())
        );
        assert_eq!(
            normalize_wvp_time("2026-12-25T08:00:00"),
            Some("2026-12-25T08:00:00".into())
        );
        assert_eq!(normalize_wvp_time("invalid"), None);
        assert_eq!(normalize_wvp_time("2026-13-01 00:00:00"), None);

        let mut h = HeaderMap::new();
        h.insert("access-token", "  abc-123  ".parse().unwrap());
        assert_eq!(extract_access_token(&h), Some("abc-123".into()));
    }

    #[tokio::test]
    async fn whitelist_routes_contract() {
        let mock = Arc::new(MockBackend::default());
        let app = router(mock.clone());

        // Missing access-token -> 401 WVP envelope
        let (st, body, headers) = call(
            &app,
            "GET",
            "/api/device/query/devices?page=1&count=2",
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        assert_eq!(body["code"], 401);
        assert!(body["data"].is_null());
        assert_eq!(headers.get(header::CACHE_CONTROL).unwrap(), "no-store");
        assert!(headers.get("x-request-id").is_some());

        // Login via POST JSON (no X-WVP CSRF header required)
        let (st, body, headers) = call(
            &app,
            "POST",
            "/api/user/login",
            None,
            Some(json!({"username":"admin","password":"secret-123456"})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["code"], 0);
        assert_eq!(body["data"]["accessToken"], "tok-test-1");
        assert_eq!(headers.get(ACCESS_TOKEN_HEADER).unwrap(), "tok-test-1");

        // Login via GET query params also supported
        let (st, body, _) = call(
            &app,
            "GET",
            "/api/user/login?username=admin&password=secret-123456",
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["data"]["accessToken"], "tok-test-1");

        // Devices pagination
        let (st, body, _) = call(
            &app,
            "GET",
            "/api/device/query/devices?page=2&count=2",
            Some("tok-test-1"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["data"]["total"], 5);
        assert_eq!(body["data"]["pageNum"], 2);
        assert_eq!(body["data"]["list"].as_array().unwrap().len(), 2);

        // Device channels pagination
        let (st, body, _) = call(
            &app,
            "GET",
            "/api/device/query/devices/34020000001320000001/channels?page=1&count=2",
            Some("tok-test-1"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["data"]["total"], 3);
        assert_eq!(body["data"]["list"].as_array().unwrap().len(), 2);

        // Forbidden channel returns 403 WVP envelope
        let (st, body, _) = call(
            &app,
            "GET",
            "/api/play/start/34020000001320000001/34020000001320000999",
            Some("tok-test-1"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert_eq!(body["code"], 403);

        // PTZ without active lease returns 403
        let (st, body, _) = call(
            &app,
            "POST",
            "/api/ptz/control/34020000001320000001/34020000001320000101?command=right&horizonSpeed=80",
            Some("tok-test-1"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert_eq!(body["code"], 403);

        // Live play -> PTZ -> stop maps to internal lease
        let (st, body, _) = call(
            &app,
            "GET",
            "/api/play/start/34020000001320000001/34020000001320000101",
            Some("tok-test-1"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["data"]["stream"], "wvp_live_1");
        assert_eq!(body["data"]["leaseId"], "lease-live-1");

        let (st, _, _) = call(
            &app,
            "POST",
            "/api/ptz/control/34020000001320000001/34020000001320000101?command=right&horizonSpeed=80",
            Some("tok-test-1"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(
            *mock.last_ptz.lock().unwrap(),
            Some(("ch-internal-1".into(), "right".into(), 80))
        );

        let (st, _, _) = call(
            &app,
            "GET",
            "/api/play/stop/34020000001320000001/34020000001320000101",
            Some("tok-test-1"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(
            *mock.stopped_live.lock().unwrap(),
            vec![("ch-internal-1".into(), "lease-live-1".into())]
        );

        // Record query / playback start+stop / download
        let (st, body, _) = call(
            &app,
            "GET",
            "/api/gb_record/query/34020000001320000001/34020000001320000101?startTime=2026-12-25%2000:00:00&endTime=2026-12-25%2023:59:59",
            Some("tok-test-1"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["data"]["sumNum"], 1);

        let (st, body, _) = call(
            &app,
            "GET",
            "/api/playback/start/34020000001320000001/34020000001320000101?startTime=2026-12-25%2001:00:00&endTime=2026-12-25%2002:00:00",
            Some("tok-test-1"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["data"]["stream"], "wvp_pb_1");

        let (st, _, _) = call(
            &app,
            "GET",
            "/api/playback/stop/34020000001320000001/34020000001320000101/wvp_pb_1",
            Some("tok-test-1"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(
            *mock.stopped_pb.lock().unwrap(),
            vec![("ch-internal-1".into(), "lease-pb-1".into())]
        );

        let (st, body, _) = call(
            &app,
            "GET",
            "/api/gb_record/download/start/34020000001320000001/34020000001320000101?startTime=2026-12-25%2001:00:00&endTime=2026-12-25%2002:00:00&downloadSpeed=4",
            Some("tok-test-1"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["data"]["speed"], 4);

        // Invalid download speed -> 400 WVP envelope
        let (st, body, _) = call(
            &app,
            "GET",
            "/api/gb_record/download/start/34020000001320000001/34020000001320000101?startTime=2026-12-25%2001:00:00&endTime=2026-12-25%2002:00:00&downloadSpeed=99",
            Some("tok-test-1"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_eq!(body["code"], 100);

        // Proxy / Push / Platform / Media server
        let (st, body, _) = call(
            &app,
            "GET",
            "/api/proxy/list?page=1&count=15",
            Some("tok-test-1"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["data"]["total"], 1);

        let (st, body, _) = call(
            &app,
            "GET",
            "/api/push/list?page=1&count=15",
            Some("tok-test-1"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["data"]["total"], 1);

        let (st, body, _) = call(
            &app,
            "GET",
            "/api/platform/query/15/1",
            Some("tok-test-1"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["data"]["total"], 1);

        let (st, body, _) = call(
            &app,
            "GET",
            "/api/server/media_server/list",
            Some("tok-test-1"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["data"].as_array().unwrap().len(), 1);

        // Logout clears compat lease registry and calls backend logout
        let (st, _, _) = call(&app, "POST", "/api/user/logout", Some("tok-test-1"), None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(
            *mock.logged_out.lock().unwrap(),
            vec!["tok-test-1".to_string()]
        );
    }
}
