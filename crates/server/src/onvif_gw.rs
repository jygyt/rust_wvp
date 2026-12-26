//! ONVIF device discovery, enrollment into unified `channel_id` + virtual 20-digit GB IDs,
//! RTSP-to-ZLM media ingest, PTZ/Imaging/Device management, and Replay URI endpoints.

use crate::{App, Code, audit, auth, internal, stream, zlm::Media};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use wvp_storage::DbPool;
use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;
use wvp_adapter_onvif::{
    OnvifClient, UtcDateTime, WS_DISCOVERY_MULTICAST, discover as ws_discover,
    inject_rtsp_credentials,
};

#[derive(Default)]
struct Inner {
    #[cfg(test)]
    media_override: Option<Media>,
}

#[derive(Default, Clone)]
#[cfg_attr(not(test), allow(dead_code))]
pub struct OnvifPool(Arc<Mutex<Inner>>);

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn rand_hex16() -> String {
    format!("{:016x}", rand::random::<u64>())
}

fn rand_hex32() -> String {
    format!("{:032x}", rand::random::<u128>())
}

fn valid_http_xaddr(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() || s.len() > 300 {
        return false;
    }
    let Ok(u) = reqwest::Url::parse(s) else {
        return false;
    };
    matches!(u.scheme(), "http" | "https") && u.host_str().is_some()
}

fn virtual_gb_device_id(seed: u64) -> String {
    // 20-digit GB device code prefixed with 8200000000 for ONVIF gateways
    format!("8200000000{:010}", seed % 10_000_000_000)
}

fn virtual_gb_channel_code(dev_id: &str, idx: usize) -> String {
    let prefix = &dev_id[..10.min(dev_id.len())];
    format!("{prefix}132{:07}", (idx + 1) % 10_000_000)
}

impl OnvifPool {
    #[cfg(test)]
    pub async fn configure_media_for_test(&self, media: Media) {
        self.0.lock().await.media_override = Some(media);
    }

    async fn resolve_media(&self, a: &App) -> Option<Media> {
        #[cfg(test)]
        {
            if let Some(m) = self.0.lock().await.media_override.clone() {
                return Some(m);
            }
        }
        a.media.select_media(&a.db, &a.live, "lan", None, None).await
    }

    pub async fn ensure_stream_for_live(
        &self,
        a: &App,
        channel_id: &str,
    ) -> Result<(String, Media), Code> {
        let row: Option<(String, String, String, String)> = wvp_storage::db::query_as(
            "SELECT p.stream_id,p.rtsp_uri,d.username,d.password FROM onvif_profiles p JOIN onvif_devices d ON d.id=p.onvif_device_id WHERE p.channel_id=?",
        )
        .bind(channel_id)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?;
        let Some((stream_id, rtsp_uri, user, pass)) = row else {
            return Err(Code::NOT_FOUND);
        };
        if rtsp_uri.is_empty() {
            return Err(Code::CONFLICT);
        }
        let media = self
            .resolve_media(a)
            .await
            .ok_or(Code::SERVICE_UNAVAILABLE)?;
        let pull_url = inject_rtsp_credentials(&rtsp_uri, &user, &pass);
        if media
            .add_stream_proxy(&stream_id, &pull_url, 0, true, false)
            .await
            .is_none()
        {
            return Err(Code::BAD_GATEWAY);
        }
        Ok((stream_id, media))
    }
}

#[derive(Deserialize)]
pub struct DiscoverInput {
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

pub async fn discover_route(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<DiscoverInput>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let target: SocketAddr = p
        .target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(WS_DISCOVERY_MULTICAST)
        .parse()
        .map_err(|_| Code::BAD_REQUEST)?;
    let timeout = Duration::from_millis(p.timeout_ms.unwrap_or(1200).clamp(150, 5000));
    let devices = ws_discover(target, timeout)
        .await
        .map_err(|_| Code::BAD_GATEWAY)?;
    audit::record(
        &a.db,
        &actor,
        "onvif.discover",
        &target.to_string(),
        &format!("found={}", devices.len()),
    )
    .await;
    Ok(Json(json!({"devices": devices})))
}

#[derive(Deserialize, Default)]
pub struct OnvifListQuery {
    #[serde(default)]
    pub page: Option<usize>,
    #[serde(default)]
    pub page_size: Option<usize>,
    #[serde(default)]
    pub q: String,
    #[serde(default)]
    pub status: String,
}

pub async fn list_devices(
    State(a): State<App>,
    h: HeaderMap,
    axum::extract::Query(pq): axum::extract::Query<OnvifListQuery>,
) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let (all_ch, allowed) = auth::allowed_channels_for_action(&a.db, &user, "device:list").await?;
    let rows = wvp_storage::db::query(
        "SELECT id,name,xaddr,username,manufacturer,model,firmware,serial_number,gb_device_id,status,last_seen,created FROM onvif_devices ORDER BY created DESC, id DESC",
    )
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let kw = pq.q.trim().to_ascii_lowercase();
    let st_f = pq.status.trim().to_ascii_lowercase();
    let mut cnt_total = 0usize;
    let mut cnt_online = 0usize;
    let mut cnt_offline = 0usize;
    let mut out = Vec::new();
    for r in rows {
        let id: String = r.get("id");
        let prof_rows = wvp_storage::db::query(
            "SELECT id,channel_id,profile_token,video_source_token,name,rtsp_uri,stream_id,width,height,encoding FROM onvif_profiles WHERE onvif_device_id=? ORDER BY id ASC",
        )
        .bind(&id)
        .fetch_all(&a.db)
        .await
        .map_err(internal)?;
        let mut profiles = Vec::new();
        for pr in prof_rows {
            let ch_id: String = pr.get("channel_id");
            if !(all_ch || allowed.contains(&ch_id)) {
                continue;
            }
            let rtsp_raw: String = pr.get("rtsp_uri");
            profiles.push(json!({
                "id": pr.get::<String, _>("id"),
                "channel_id": ch_id,
                "profile_token": pr.get::<String, _>("profile_token"),
                "video_source_token": pr.get::<String, _>("video_source_token"),
                "name": pr.get::<String, _>("name"),
                "rtsp_uri": stream::redact_url(&rtsp_raw),
                "stream_id": pr.get::<String, _>("stream_id"),
                "width": pr.get::<i64, _>("width"),
                "height": pr.get::<i64, _>("height"),
                "encoding": pr.get::<String, _>("encoding"),
            }));
        }
        if !all_ch && profiles.is_empty() {
            continue;
        }
        let name: String = r.get("name");
        let xaddr: String = r.get("xaddr");
        let manufacturer: String = r.get("manufacturer");
        let model: String = r.get("model");
        let gb_device_id: String = r.get("gb_device_id");
        let status: String = r.get("status");
        cnt_total += 1;
        if status == "online" {
            cnt_online += 1;
        } else {
            cnt_offline += 1;
        }
        if !kw.is_empty()
            && !name.to_ascii_lowercase().contains(&kw)
            && !xaddr.to_ascii_lowercase().contains(&kw)
            && !manufacturer.to_ascii_lowercase().contains(&kw)
            && !model.to_ascii_lowercase().contains(&kw)
            && !gb_device_id.to_ascii_lowercase().contains(&kw)
        {
            continue;
        }
        if !st_f.is_empty() && st_f != "all" {
            let ok = if st_f == "online" {
                status == "online"
            } else {
                status != "online"
            };
            if !ok {
                continue;
            }
        }
        out.push(json!({
            "id": id,
            "name": name,
            "xaddr": xaddr,
            "username": r.get::<String, _>("username"),
            "manufacturer": manufacturer,
            "model": model,
            "firmware": r.get::<String, _>("firmware"),
            "serial_number": r.get::<String, _>("serial_number"),
            "gb_device_id": gb_device_id,
            "status": status,
            "last_seen": r.get::<Option<i64>, _>("last_seen"),
            "created": r.get::<String, _>("created"),
            "profiles": profiles,
        }));
    }
    if pq.page.is_some() || pq.page_size.is_some() {
        let total = out.len();
        let page_size = pq.page_size.unwrap_or(25).clamp(1, 200);
        let page = pq.page.unwrap_or(1).max(1);
        let start = (page - 1).saturating_mul(page_size).min(total);
        let end = (start + page_size).min(total);
        let slice = out.drain(start..end).collect::<Vec<_>>();
        return Ok(Json(json!({
            "items": slice,
            "total": total,
            "page": page,
            "page_size": page_size,
            "counts": {
                "total": cnt_total,
                "online": cnt_online,
                "offline": cnt_offline,
            }
        })));
    }
    Ok(Json(Value::Array(out)))
}

#[derive(Deserialize)]
pub struct EnrollInput {
    pub xaddr: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
}

fn format_onvif_soap_error(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("locked") {
        return format!(
            "摄像机 ONVIF 账户因多次密码错误已被锁定（重启摄像机可立即解除，或等待锁定解除后核对设备 Web 端「网络 → 高级配置 → 集成协议 → ONVIF」中的独立账户密码）。原始错误：{raw}"
        );
    }
    if lower.contains("notauthorized") || lower.contains("http 401") || lower.contains("unauthorized")
    {
        return format!(
            "摄像机 ONVIF 鉴权失败：请确认设备 Web 端「集成协议」已启用 ONVIF，并核对 ONVIF 独立账户与密码（部分海康/大华机型 ONVIF 密码与 Web 登录密码独立）。原始错误：{raw}"
        );
    }
    if lower.contains("timed out") || lower.contains("connect") {
        return format!("无法连接摄像机 ONVIF 服务，请检查网络可达性与端口。原始错误：{raw}");
    }
    format!("连接摄像机 ONVIF SOAP 服务失败：{raw}")
}

pub async fn enroll_device(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<EnrollInput>,
) -> Result<(Code, Json<Value>), (Code, Json<Value>)> {
    let err = |code: Code, msg: String| (code, Json(json!({ "error": msg })));
    let actor = auth::authorize(&a, &h, "device:add", "*")
        .await
        .map_err(|c| err(c, "当前账户没有设备接入权限".into()))?;
    let xaddr = p.xaddr.trim();
    if !valid_http_xaddr(xaddr) || p.username.len() > 128 || p.password.len() > 128 {
        return Err(err(Code::BAD_REQUEST, "请输入有效的 http/https ONVIF XAddr".into()));
    }
    let client = OnvifClient::new(xaddr, p.username.trim(), &p.password);
    let _ = client.sync_clock().await;
    let info = client.get_device_information().await.map_err(|e| {
        tracing::warn!(xaddr = %xaddr, error = %e, "onvif_enroll_get_device_info_failed");
        err(Code::BAD_GATEWAY, format_onvif_soap_error(&e))
    })?;
    let caps = client.get_capabilities().await.map_err(|e| {
        tracing::warn!(xaddr = %xaddr, error = %e, "onvif_enroll_get_capabilities_failed");
        err(Code::BAD_GATEWAY, format_onvif_soap_error(&e))
    })?;
    let (media_ep, use_m2) = if !caps.media2_xaddr.is_empty() {
        (caps.media2_xaddr.clone(), true)
    } else if !caps.media_xaddr.is_empty() {
        (caps.media_xaddr.clone(), false)
    } else {
        (xaddr.to_owned(), false)
    };
    let profiles = client.get_profiles(&media_ep, use_m2).await.map_err(|e| {
        tracing::warn!(xaddr = %xaddr, error = %e, "onvif_enroll_get_profiles_failed");
        err(Code::BAD_GATEWAY, format_onvif_soap_error(&e))
    })?;
    if profiles.is_empty() {
        return Err(err(
            Code::UNPROCESSABLE_ENTITY,
            "摄像机未返回任何 ONVIF Media Profile".into(),
        ));
    }

    let mut profile_uris = Vec::with_capacity(profiles.len());
    for pr in &profiles {
        let uri = client
            .get_stream_uri(&media_ep, &pr.token, use_m2)
            .await
            .unwrap_or_default();
        profile_uris.push(uri);
    }

    let id = format!("onvif-{}", rand_hex16());
    let gb_dev_id = virtual_gb_device_id(rand::random::<u64>());
    let display_name = if !p.name.trim().is_empty() {
        p.name.trim().to_owned()
    } else if !info.model.is_empty() {
        format!("{} {}", info.manufacturer, info.model).trim().to_owned()
    } else {
        id.clone()
    };
    let now = now_epoch();

    let mut tx = a
        .db
        .begin()
        .await
        .map_err(|e| err(internal(e), "数据库事务开启失败".into()))?;
    let ins = wvp_storage::db::query(
        "INSERT INTO onvif_devices(id,name,xaddr,username,password,manufacturer,model,firmware,serial_number,media_xaddr,ptz_xaddr,imaging_xaddr,recording_xaddr,replay_xaddr,gb_device_id,status,last_seen) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,'online',?) ON CONFLICT(xaddr) DO NOTHING",
    )
    .bind(&id)
    .bind(&display_name)
    .bind(xaddr)
    .bind(p.username.trim())
    .bind(&p.password)
    .bind(&info.manufacturer)
    .bind(&info.model)
    .bind(&info.firmware)
    .bind(&info.serial_number)
    .bind(&media_ep)
    .bind(&caps.ptz_xaddr)
    .bind(&caps.imaging_xaddr)
    .bind(&caps.recording_xaddr)
    .bind(&caps.replay_xaddr)
    .bind(&gb_dev_id)
    .bind(now)
    .execute(&mut tx)
    .await
    .map_err(|e| err(internal(e), "写入 ONVIF 设备失败".into()))?;
    if ins.rows_affected() == 0 {
        return Err(err(Code::CONFLICT, "该 ONVIF 服务地址已接入".into()));
    }
    wvp_storage::db::query(
        "INSERT INTO devices(id,name,manufacturer,model,firmware,max_channels,source_type,network_zone) VALUES(?,?,?,?,?,?,'onvif','lan')",
    )
    .bind(&gb_dev_id)
    .bind(&display_name)
    .bind(&info.manufacturer)
    .bind(&info.model)
    .bind(&info.firmware)
    .bind(profiles.len() as i64)
    .execute(&mut tx)
    .await
    .map_err(|e| err(internal(e), "写入虚拟设备失败".into()))?;

    let mut created_profiles = Vec::new();
    for (idx, (pr, uri)) in profiles.iter().zip(profile_uris.iter()).enumerate() {
        let pid = rand_hex16();
        let ch_id = rand_hex32();
        let code = virtual_gb_channel_code(&gb_dev_id, idx);
        let stream_id = format!("wvp_onvif_{pid}");
        let ch_name = format!("{display_name}-{}", pr.name);
        wvp_storage::db::query(
            "INSERT INTO channels(channel_id,device_id,code,name,parent,civil_code,business_group,source_type,status,revision) VALUES(?,?,?,?,?,'','','onvif','ON',1)",
        )
        .bind(&ch_id)
        .bind(&gb_dev_id)
        .bind(&code)
        .bind(&ch_name)
        .bind(&gb_dev_id)
        .execute(&mut tx)
        .await
        .map_err(|e| err(internal(e), "写入 ONVIF 通道失败".into()))?;
        wvp_storage::db::query(
            "INSERT INTO onvif_profiles(id,onvif_device_id,channel_id,profile_token,video_source_token,name,rtsp_uri,stream_id,width,height,encoding) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
        )
        .bind(&pid)
        .bind(&id)
        .bind(&ch_id)
        .bind(&pr.token)
        .bind(&pr.video_source_token)
        .bind(&pr.name)
        .bind(uri)
        .bind(&stream_id)
        .bind(i64::from(pr.width))
        .bind(i64::from(pr.height))
        .bind(&pr.encoding)
        .execute(&mut tx)
        .await
        .map_err(|e| err(internal(e), "写入 ONVIF Profile 失败".into()))?;
        created_profiles.push(json!({
            "id": pid,
            "channel_id": ch_id,
            "code": code,
            "profile_token": pr.token,
            "name": pr.name,
            "stream_id": stream_id,
            "rtsp_uri": stream::redact_url(uri),
        }));
    }
    tx.commit()
        .await
        .map_err(|e| err(internal(e), "提交 ONVIF 设备事务失败".into()))?;

    audit::record(
        &a.db,
        &actor,
        "onvif.device.add",
        &id,
        &format!("xaddr={xaddr} profiles={}", created_profiles.len()),
    )
    .await;
    Ok((
        Code::CREATED,
        Json(json!({
            "id": id,
            "name": display_name,
            "gb_device_id": gb_dev_id,
            "manufacturer": info.manufacturer,
            "model": info.model,
            "firmware": info.firmware,
            "profiles": created_profiles,
        })),
    ))
}

pub async fn delete_device(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let gb_dev_id: Option<String> =
        wvp_storage::db::query_scalar("SELECT gb_device_id FROM onvif_devices WHERE id=?")
            .bind(&id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?;
    let Some(gb_dev_id) = gb_dev_id else {
        return Err(Code::NOT_FOUND);
    };
    let ch_ids: Vec<String> =
        wvp_storage::db::query_scalar("SELECT channel_id FROM onvif_profiles WHERE onvif_device_id=?")
            .bind(&id)
            .fetch_all(&a.db)
            .await
            .map_err(internal)?;
    for ch in &ch_ids {
        a.live.revoke_channel(ch).await;
    }
    let mut tx = a.db.begin().await.map_err(internal)?;
    wvp_storage::db::query("DELETE FROM onvif_devices WHERE id=?")
        .bind(&id)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    wvp_storage::db::query("DELETE FROM channels WHERE device_id=?")
        .bind(&gb_dev_id)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    wvp_storage::db::query("DELETE FROM devices WHERE id=?")
        .bind(&gb_dev_id)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    audit::record(&a.db, &actor, "onvif.device.delete", &id, "").await;
    Ok(Code::NO_CONTENT)
}

async fn load_device_client(db: &DbPool, id: &str) -> Result<OnvifClient, Code> {
    let row: Option<(String, String, String)> =
        wvp_storage::db::query_as("SELECT xaddr,username,password FROM onvif_devices WHERE id=?")
            .bind(id)
            .fetch_optional(db)
            .await
            .map_err(internal)?;
    let Some((xaddr, user, pass)) = row else {
        return Err(Code::NOT_FOUND);
    };
    Ok(OnvifClient::new(xaddr, user, pass))
}

pub async fn sync_time(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let client = load_device_client(&a.db, &id).await?;
    client
        .set_system_date_and_time(UtcDateTime::now())
        .await
        .map_err(|_| Code::BAD_GATEWAY)?;
    audit::record(&a.db, &actor, "onvif.device.sync_time", &id, "").await;
    Ok(Code::OK)
}

pub async fn reboot(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let client = load_device_client(&a.db, &id).await?;
    let msg = client.system_reboot().await.map_err(|_| Code::BAD_GATEWAY)?;
    audit::record(&a.db, &actor, "onvif.device.reboot", &id, &msg).await;
    Ok(Json(json!({"message": msg})))
}

#[derive(Deserialize)]
pub struct ResetInput {
    #[serde(default)]
    pub hard: bool,
    #[serde(default)]
    pub confirm: bool,
}

pub async fn factory_reset(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<ResetInput>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    if !p.confirm {
        return Err(Code::BAD_REQUEST);
    }
    let client = load_device_client(&a.db, &id).await?;
    client
        .set_system_factory_default(p.hard)
        .await
        .map_err(|_| Code::BAD_GATEWAY)?;
    audit::record(
        &a.db,
        &actor,
        "onvif.device.reset",
        &id,
        if p.hard { "hard" } else { "soft" },
    )
    .await;
    Ok(Code::OK)
}

#[derive(Deserialize)]
pub struct PtzInput {
    pub action: String,
    #[serde(default)]
    pub pan: f32,
    #[serde(default)]
    pub tilt: f32,
    #[serde(default)]
    pub zoom: f32,
    #[serde(default)]
    pub preset_token: String,
    #[serde(default)]
    pub preset_name: String,
}

pub async fn ptz_control(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<PtzInput>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "ptz:control", &channel_id).await?;
    let row: Option<(String, String, String, String, String)> = wvp_storage::db::query_as(
        "SELECT d.xaddr,d.username,d.password,d.ptz_xaddr,p.profile_token FROM onvif_profiles p JOIN onvif_devices d ON d.id=p.onvif_device_id WHERE p.channel_id=?",
    )
    .bind(&channel_id)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?;
    let Some((xaddr, user, pass, ptz_ep, token)) = row else {
        return Err(Code::NOT_FOUND);
    };
    let client = OnvifClient::new(xaddr, user, pass);
    let mut result = json!({"ok": true});
    match p.action.trim() {
        "continuous" => client
            .ptz_continuous_move(&ptz_ep, &token, p.pan, p.tilt, p.zoom)
            .await
            .map_err(|_| Code::BAD_GATEWAY)?,
        "absolute" => client
            .ptz_absolute_move(&ptz_ep, &token, p.pan, p.tilt, p.zoom)
            .await
            .map_err(|_| Code::BAD_GATEWAY)?,
        "relative" => client
            .ptz_relative_move(&ptz_ep, &token, p.pan, p.tilt, p.zoom)
            .await
            .map_err(|_| Code::BAD_GATEWAY)?,
        "stop" => client
            .ptz_stop(&ptz_ep, &token)
            .await
            .map_err(|_| Code::BAD_GATEWAY)?,
        "presets" => {
            let list = client
                .ptz_get_presets(&ptz_ep, &token)
                .await
                .map_err(|_| Code::BAD_GATEWAY)?;
            result = json!({"presets": list});
        }
        "preset_goto" => client
            .ptz_goto_preset(&ptz_ep, &token, &p.preset_token)
            .await
            .map_err(|_| Code::BAD_GATEWAY)?,
        "preset_set" => {
            let tok = client
                .ptz_set_preset(&ptz_ep, &token, &p.preset_name)
                .await
                .map_err(|_| Code::BAD_GATEWAY)?;
            result = json!({"preset_token": tok});
        }
        "preset_remove" => client
            .ptz_remove_preset(&ptz_ep, &token, &p.preset_token)
            .await
            .map_err(|_| Code::BAD_GATEWAY)?,
        _ => return Err(Code::BAD_REQUEST),
    }
    audit::record(&a.db, &actor, "onvif.ptz", &channel_id, &p.action).await;
    Ok(Json(result))
}

pub async fn ai_ptz_move(a: &App, channel_id: &str, dir: &str) -> Result<(), String> {
    let row: Option<(String, String, String, String, String)> = wvp_storage::db::query_as(
        "SELECT d.xaddr,d.username,d.password,d.ptz_xaddr,p.profile_token FROM onvif_profiles p JOIN onvif_devices d ON d.id=p.onvif_device_id WHERE p.channel_id=?",
    )
    .bind(channel_id)
    .fetch_optional(&a.db)
    .await
    .map_err(|e| e.to_string())?;
    let Some((xaddr, user, pass, ptz_ep, token)) = row else {
        return Err("onvif channel not found".into());
    };
    let (pan, tilt, zoom) = match dir.trim().to_ascii_lowercase().as_str() {
        "left" => (-0.5f32, 0.0, 0.0),
        "right" => (0.5, 0.0, 0.0),
        "up" => (0.0, 0.5, 0.0),
        "down" => (0.0, -0.5, 0.0),
        "in" | "zoom_in" => (0.0, 0.0, 0.5),
        "out" | "zoom_out" => (0.0, 0.0, -0.5),
        "stop" => (0.0, 0.0, 0.0),
        other => return Err(format!("unsupported direction: {other}")),
    };
    let client = OnvifClient::new(xaddr, user, pass);
    if pan == 0.0 && tilt == 0.0 && zoom == 0.0 {
        client.ptz_stop(&ptz_ep, &token).await
    } else {
        client.ptz_continuous_move(&ptz_ep, &token, pan, tilt, zoom).await
    }
}

pub async fn ai_preset_goto(a: &App, channel_id: &str, preset: u8) -> Result<(), String> {
    let row: Option<(String, String, String, String, String)> = wvp_storage::db::query_as(
        "SELECT d.xaddr,d.username,d.password,d.ptz_xaddr,p.profile_token FROM onvif_profiles p JOIN onvif_devices d ON d.id=p.onvif_device_id WHERE p.channel_id=?",
    )
    .bind(channel_id)
    .fetch_optional(&a.db)
    .await
    .map_err(|e| e.to_string())?;
    let Some((xaddr, user, pass, ptz_ep, token)) = row else {
        return Err("onvif channel not found".into());
    };
    let client = OnvifClient::new(xaddr, user, pass);
    client.ptz_goto_preset(&ptz_ep, &token, &preset.to_string()).await
}

#[derive(Deserialize)]
pub struct ImagingInput {
    pub action: String,
    #[serde(default)]
    pub value: f32,
}

pub async fn imaging_control(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<ImagingInput>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "ptz:control", &channel_id).await?;
    let row: Option<(String, String, String, String, String)> = wvp_storage::db::query_as(
        "SELECT d.xaddr,d.username,d.password,d.imaging_xaddr,p.video_source_token FROM onvif_profiles p JOIN onvif_devices d ON d.id=p.onvif_device_id WHERE p.channel_id=?",
    )
    .bind(&channel_id)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?;
    let Some((xaddr, user, pass, img_ep, vs_tok)) = row else {
        return Err(Code::NOT_FOUND);
    };
    let client = OnvifClient::new(xaddr, user, pass);
    match p.action.trim() {
        "focus_move" => client
            .imaging_move_focus(&img_ep, &vs_tok, p.value)
            .await
            .map_err(|_| Code::BAD_GATEWAY)?,
        "focus_stop" => client
            .imaging_stop_focus(&img_ep, &vs_tok)
            .await
            .map_err(|_| Code::BAD_GATEWAY)?,
        "iris" => client
            .imaging_set_iris(&img_ep, &vs_tok, p.value)
            .await
            .map_err(|_| Code::BAD_GATEWAY)?,
        _ => return Err(Code::BAD_REQUEST),
    }
    audit::record(&a.db, &actor, "onvif.imaging", &channel_id, &p.action).await;
    Ok(Code::OK)
}

pub async fn list_replay(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "live:play", &channel_id).await?;
    let row: Option<(String, String, String, String, String)> = wvp_storage::db::query_as(
        "SELECT d.xaddr,d.username,d.password,d.recording_xaddr,d.replay_xaddr FROM onvif_profiles p JOIN onvif_devices d ON d.id=p.onvif_device_id WHERE p.channel_id=?",
    )
    .bind(&channel_id)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?;
    let Some((xaddr, user, pass, rec_ep, rep_ep)) = row else {
        return Err(Code::NOT_FOUND);
    };
    let client = OnvifClient::new(xaddr, user, pass);
    let recs = client
        .get_recordings(&rec_ep)
        .await
        .map_err(|_| Code::BAD_GATEWAY)?;
    let mut out = Vec::with_capacity(recs.len());
    for rec in recs {
        let uri = client
            .get_replay_uri(&rep_ep, &rec.token)
            .await
            .unwrap_or_default();
        out.push(json!({
            "token": rec.token,
            "source_name": rec.source_name,
            "replay_uri": stream::redact_url(&uri),
        }));
    }
    Ok(Json(json!({"recordings": out})))
}
