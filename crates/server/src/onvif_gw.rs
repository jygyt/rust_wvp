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

fn default_zone() -> String {
    "lan".into()
}

fn normalize_xaddr_key(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_ascii_lowercase()
}

fn parse_discovery_target(raw: &str) -> Option<SocketAddr> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(sa) = s.parse::<SocketAddr>() {
        return Some(sa);
    }
    let ip: std::net::Ipv4Addr = s.parse().ok()?;
    Some(SocketAddr::from((ip, 3702)))
}

impl OnvifPool {
    #[cfg(test)]
    pub async fn configure_media_for_test(&self, media: Media) {
        self.0.lock().await.media_override = Some(media);
    }

    async fn resolve_candidates(&self, a: &App, zone: &str) -> Vec<Media> {
        #[cfg(test)]
        {
            if let Some(m) = self.0.lock().await.media_override.clone() {
                return vec![m];
            }
        }
        a.media.select_candidates(a, zone, None, None).await
    }

    pub async fn ensure_stream_for_live(
        &self,
        a: &App,
        channel_id: &str,
    ) -> Result<(String, Media), Code> {
        let row: Option<(String, String, String, String, String)> = wvp_storage::db::query_as(
            "SELECT p.stream_id,p.rtsp_uri,d.username,d.password,d.network_zone FROM onvif_profiles p JOIN onvif_devices d ON d.id=p.onvif_device_id WHERE p.channel_id=?",
        )
        .bind(channel_id)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?;
        let Some((stream_id, rtsp_uri, user, pass, zone)) = row else {
            return Err(Code::NOT_FOUND);
        };
        if rtsp_uri.is_empty() {
            return Err(Code::CONFLICT);
        }
        let candidates = self.resolve_candidates(a, &zone).await;
        if candidates.is_empty() {
            return Err(Code::SERVICE_UNAVAILABLE);
        }
        let pull_url = inject_rtsp_credentials(&rtsp_uri, &user, &pass);
        for media in candidates {
            let _slot = a.media.reserve(media.node_id());
            if media
                .add_stream_proxy(&stream_id, &pull_url, 0, true, false)
                .await
                .is_some()
            {
                return Ok((stream_id, media));
            }
        }
        Err(Code::BAD_GATEWAY)
    }
}

#[derive(Deserialize)]
pub struct CreateRelayInput {
    pub name: String,
    pub target: String,
    #[serde(default = "default_zone")]
    pub network_zone: String,
    #[serde(default)]
    pub note: String,
}

pub async fn list_relays(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let rows = wvp_storage::db::query(
        "SELECT id,name,target,network_zone,note,created,updated FROM onvif_relays ORDER BY created DESC, id DESC",
    )
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let out: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.get::<String, _>("id"),
                "name": r.get::<String, _>("name"),
                "target": r.get::<String, _>("target"),
                "network_zone": r.get::<String, _>("network_zone"),
                "note": r.get::<String, _>("note"),
                "created": r.get::<String, _>("created"),
                "updated": r.get::<String, _>("updated"),
            })
        })
        .collect();
    Ok(Json(Value::Array(out)))
}

pub async fn create_relay(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<CreateRelayInput>,
) -> Result<(Code, Json<Value>), Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let name = p.name.trim();
    let zone = p.network_zone.trim();
    let note = p.note.trim();
    let Some(parsed_target) = parse_discovery_target(&p.target) else {
        return Err(Code::BAD_REQUEST);
    };
    if !(1..=80).contains(&name.chars().count())
        || !crate::media_pool::valid_zone(zone)
        || note.chars().count() > 200
    {
        return Err(Code::BAD_REQUEST);
    }
    let id = format!("relay-{}", rand_hex16());
    let target = parsed_target.to_string();
    let res = wvp_storage::db::query(
        "INSERT INTO onvif_relays(id,name,target,network_zone,note) VALUES(?,?,?,?,?) ON CONFLICT(target) DO NOTHING",
    )
    .bind(&id)
    .bind(name)
    .bind(&target)
    .bind(zone)
    .bind(note)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    if res.rows_affected() == 0 {
        return Err(Code::CONFLICT);
    }
    audit::record(
        &a.db,
        &actor,
        "onvif.relay.add",
        &id,
        &format!("target={target} zone={zone}"),
    )
    .await;
    Ok((
        Code::CREATED,
        Json(json!({
            "id": id,
            "name": name,
            "target": target,
            "network_zone": zone,
            "note": note,
        })),
    ))
}

pub async fn delete_relay(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let res = wvp_storage::db::query("DELETE FROM onvif_relays WHERE id=?")
        .bind(&id)
        .execute(&a.db)
        .await
        .map_err(internal)?;
    if res.rows_affected() == 0 {
        return Err(Code::NOT_FOUND);
    }
    audit::record(&a.db, &actor, "onvif.relay.delete", &id, "").await;
    Ok(Code::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct DiscoverInput {
    #[serde(default)]
    pub relay_id: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub network_zone: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

pub async fn discover_route(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<DiscoverInput>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let (target_raw, resolved_zone) = if let Some(rid) = p
        .relay_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let row: Option<(String, String)> =
            wvp_storage::db::query_as("SELECT target,network_zone FROM onvif_relays WHERE id=?")
                .bind(rid)
                .fetch_optional(&a.db)
                .await
                .map_err(internal)?;
        let Some((t, z)) = row else {
            return Err(Code::NOT_FOUND);
        };
        (Some(t), z)
    } else {
        let z = p
            .network_zone
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("lan")
            .to_owned();
        if !crate::media_pool::valid_zone(&z) {
            return Err(Code::BAD_REQUEST);
        }
        (p.target.clone(), z)
    };
    let target: SocketAddr = match target_raw.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => parse_discovery_target(raw).ok_or(Code::BAD_REQUEST)?,
        None => WS_DISCOVERY_MULTICAST.parse().map_err(|_| Code::BAD_REQUEST)?,
    };
    let timeout = Duration::from_millis(p.timeout_ms.unwrap_or(1200).clamp(150, 5000));
    let devices = ws_discover(target, timeout)
        .await
        .map_err(|_| Code::BAD_GATEWAY)?;

    // Annotate duplicate/already-enrolled cameras in one batch query.
    let existing_rows: Vec<(String, String, String)> =
        wvp_storage::db::query_as("SELECT id,name,xaddr FROM onvif_devices")
            .fetch_all(&a.db)
            .await
            .map_err(internal)?;
    let existing_map: std::collections::HashMap<String, (String, String)> = existing_rows
        .into_iter()
        .map(|(id, name, xa)| (normalize_xaddr_key(&xa), (id, name)))
        .collect();
    let annotated: Vec<Value> = devices
        .iter()
        .map(|d| {
            let matched = d
                .xaddrs
                .iter()
                .find_map(|xa| existing_map.get(&normalize_xaddr_key(xa)));
            json!({
                "endpoint_uuid": d.endpoint_uuid,
                "xaddrs": d.xaddrs,
                "scopes": d.scopes,
                "name": d.name,
                "hardware": d.hardware,
                "already_enrolled": matched.is_some(),
                "existing_device_id": matched.map(|(id, _)| id.as_str()),
                "existing_name": matched.map(|(_, name)| name.as_str()),
            })
        })
        .collect();

    audit::record(
        &a.db,
        &actor,
        "onvif.discover",
        &target.to_string(),
        &format!("zone={resolved_zone} found={}", devices.len()),
    )
    .await;
    Ok(Json(json!({
        "target": target.to_string(),
        "network_zone": resolved_zone,
        "devices": annotated,
    })))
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
    #[serde(default)]
    pub network_zone: String,
}

pub async fn list_devices(
    State(a): State<App>,
    h: HeaderMap,
    axum::extract::Query(pq): axum::extract::Query<OnvifListQuery>,
) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let (all_ch, allowed) = auth::allowed_channels_for_action(&a.db, &user, "device:list").await?;
    let rows = wvp_storage::db::query(
        "SELECT id,name,xaddr,username,manufacturer,model,firmware,serial_number,gb_device_id,network_zone,status,last_seen,created FROM onvif_devices ORDER BY created DESC, id DESC",
    )
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    // Batch-load all profiles in a single query to avoid N+1 per-device round-trips.
    let all_prof_rows = wvp_storage::db::query(
        "SELECT id,onvif_device_id,channel_id,profile_token,video_source_token,name,rtsp_uri,stream_id,width,height,encoding FROM onvif_profiles ORDER BY id ASC",
    )
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let mut profiles_by_dev: std::collections::HashMap<String, Vec<Value>> =
        std::collections::HashMap::new();
    for pr in all_prof_rows {
        let ch_id: String = pr.get("channel_id");
        if !(all_ch || allowed.contains(&ch_id)) {
            continue;
        }
        let dev_id: String = pr.get("onvif_device_id");
        let rtsp_raw: String = pr.get("rtsp_uri");
        profiles_by_dev.entry(dev_id).or_default().push(json!({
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
    let kw = pq.q.trim().to_ascii_lowercase();
    let st_f = pq.status.trim().to_ascii_lowercase();
    let zone_f = pq.network_zone.trim().to_ascii_lowercase();
    let mut cnt_total = 0usize;
    let mut cnt_online = 0usize;
    let mut cnt_offline = 0usize;
    let mut out = Vec::new();
    for r in rows {
        let id: String = r.get("id");
        let profiles = profiles_by_dev.remove(&id).unwrap_or_default();
        if !all_ch && profiles.is_empty() {
            continue;
        }
        let name: String = r.get("name");
        let xaddr: String = r.get("xaddr");
        let manufacturer: String = r.get("manufacturer");
        let model: String = r.get("model");
        let gb_device_id: String = r.get("gb_device_id");
        let network_zone: String = r.get("network_zone");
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
            && !network_zone.to_ascii_lowercase().contains(&kw)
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
        if !zone_f.is_empty() && zone_f != "all" && network_zone.to_ascii_lowercase() != zone_f {
            continue;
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
            "network_zone": network_zone,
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
    #[serde(default = "default_zone")]
    pub network_zone: String,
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

async fn enroll_one(a: &App, p: &EnrollInput) -> Result<Value, (Code, String)> {
    let xaddr = p.xaddr.trim();
    let zone = p.network_zone.trim();
    if !valid_http_xaddr(xaddr) || p.username.len() > 128 || p.password.len() > 128 {
        return Err((
            Code::BAD_REQUEST,
            "请输入有效的 http/https ONVIF XAddr".into(),
        ));
    }
    if !crate::media_pool::valid_zone(zone) {
        return Err((
            Code::BAD_REQUEST,
            "网络区域格式无效（仅支持小写字母、数字、-、_，如 lan、zone-a）".into(),
        ));
    }
    let client = OnvifClient::new(xaddr, p.username.trim(), &p.password);
    let _ = client.sync_clock().await;
    let info = client.get_device_information().await.map_err(|e| {
        tracing::warn!(xaddr = %xaddr, error = %e, "onvif_enroll_get_device_info_failed");
        (Code::BAD_GATEWAY, format_onvif_soap_error(&e))
    })?;
    let caps = client.get_capabilities().await.map_err(|e| {
        tracing::warn!(xaddr = %xaddr, error = %e, "onvif_enroll_get_capabilities_failed");
        (Code::BAD_GATEWAY, format_onvif_soap_error(&e))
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
        (Code::BAD_GATEWAY, format_onvif_soap_error(&e))
    })?;
    if profiles.is_empty() {
        return Err((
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
        .map_err(|e| (internal(e), "数据库事务开启失败".into()))?;
    let ins = wvp_storage::db::query(
        "INSERT INTO onvif_devices(id,name,xaddr,username,password,manufacturer,model,firmware,serial_number,media_xaddr,ptz_xaddr,imaging_xaddr,recording_xaddr,replay_xaddr,gb_device_id,network_zone,status,last_seen) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,'online',?) ON CONFLICT(xaddr) DO NOTHING",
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
    .bind(zone)
    .bind(now)
    .execute(&mut tx)
    .await
    .map_err(|e| (internal(e), "写入 ONVIF 设备失败".into()))?;
    if ins.rows_affected() == 0 {
        return Err((Code::CONFLICT, "该 ONVIF 服务地址已接入".into()));
    }
    wvp_storage::db::query(
        "INSERT INTO devices(id,name,manufacturer,model,firmware,max_channels,source_type,network_zone) VALUES(?,?,?,?,?,?,'onvif',?)",
    )
    .bind(&gb_dev_id)
    .bind(&display_name)
    .bind(&info.manufacturer)
    .bind(&info.model)
    .bind(&info.firmware)
    .bind(profiles.len() as i64)
    .bind(zone)
    .execute(&mut tx)
    .await
    .map_err(|e| (internal(e), "写入虚拟设备失败".into()))?;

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
        .map_err(|e| (internal(e), "写入 ONVIF 通道失败".into()))?;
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
        .map_err(|e| (internal(e), "写入 ONVIF Profile 失败".into()))?;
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
        .map_err(|e| (internal(e), "提交 ONVIF 设备事务失败".into()))?;

    Ok(json!({
        "id": id,
        "name": display_name,
        "gb_device_id": gb_dev_id,
        "network_zone": zone,
        "manufacturer": info.manufacturer,
        "model": info.model,
        "firmware": info.firmware,
        "profiles": created_profiles,
    }))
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
    let created = enroll_one(&a, &p)
        .await
        .map_err(|(code, msg)| err(code, msg))?;
    let id = created["id"].as_str().unwrap_or("");
    let profiles_len = created["profiles"].as_array().map_or(0, Vec::len);
    audit::record(
        &a.db,
        &actor,
        "onvif.device.add",
        id,
        &format!(
            "xaddr={} zone={} profiles={profiles_len}",
            p.xaddr.trim(),
            p.network_zone.trim()
        ),
    )
    .await;
    Ok((Code::CREATED, Json(created)))
}

#[derive(Deserialize)]
pub struct BatchEnrollItem {
    pub xaddr: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub network_zone: Option<String>,
}

#[derive(Deserialize)]
pub struct BatchEnrollInput {
    pub items: Vec<BatchEnrollItem>,
    #[serde(default)]
    pub default_username: String,
    #[serde(default)]
    pub default_password: String,
    #[serde(default = "default_zone")]
    pub default_network_zone: String,
}

pub async fn batch_enroll(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<BatchEnrollInput>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    if p.items.is_empty()
        || p.items.len() > 50
        || !crate::media_pool::valid_zone(p.default_network_zone.trim())
    {
        return Err(Code::BAD_REQUEST);
    }
    let existing_rows: Vec<(String, String)> =
        wvp_storage::db::query_as("SELECT id,xaddr FROM onvif_devices")
            .fetch_all(&a.db)
            .await
            .map_err(internal)?;
    let mut existing: std::collections::HashMap<String, String> = existing_rows
        .into_iter()
        .map(|(id, xa)| (normalize_xaddr_key(&xa), id))
        .collect();

    let mut enrolled = 0usize;
    let mut duplicate = 0usize;
    let mut failed = 0usize;
    let mut results = Vec::with_capacity(p.items.len());
    for item in &p.items {
        let key = normalize_xaddr_key(&item.xaddr);
        if let Some(eid) = existing.get(&key) {
            duplicate += 1;
            results.push(json!({
                "xaddr": item.xaddr.trim(),
                "ok": true,
                "status": "duplicate",
                "existing_device_id": eid,
            }));
            continue;
        }
        let input = EnrollInput {
            xaddr: item.xaddr.clone(),
            name: item.name.clone(),
            username: item
                .username
                .clone()
                .unwrap_or_else(|| p.default_username.clone()),
            password: item
                .password
                .clone()
                .unwrap_or_else(|| p.default_password.clone()),
            network_zone: item
                .network_zone
                .clone()
                .unwrap_or_else(|| p.default_network_zone.clone()),
        };
        match enroll_one(&a, &input).await {
            Ok(val) => {
                enrolled += 1;
                if let Some(id) = val["id"].as_str() {
                    existing.insert(key, id.to_owned());
                }
                results.push(json!({
                    "xaddr": item.xaddr.trim(),
                    "ok": true,
                    "status": "enrolled",
                    "id": val["id"],
                    "name": val["name"],
                    "network_zone": val["network_zone"],
                    "profiles": val["profiles"].as_array().map_or(0, Vec::len),
                }));
            }
            Err((Code::CONFLICT, msg)) => {
                duplicate += 1;
                results.push(json!({
                    "xaddr": item.xaddr.trim(),
                    "ok": true,
                    "status": "duplicate",
                    "error": msg,
                }));
            }
            Err((_, msg)) => {
                failed += 1;
                results.push(json!({
                    "xaddr": item.xaddr.trim(),
                    "ok": false,
                    "status": "failed",
                    "error": msg,
                }));
            }
        }
    }
    audit::record(
        &a.db,
        &actor,
        "onvif.device.batch_add",
        &p.default_network_zone,
        &format!(
            "total={} enrolled={} duplicate={} failed={}",
            p.items.len(),
            enrolled,
            duplicate,
            failed
        ),
    )
    .await;
    Ok(Json(json!({
        "total": p.items.len(),
        "enrolled": enrolled,
        "duplicate": duplicate,
        "failed": failed,
        "results": results,
    })))
}

#[derive(Deserialize)]
pub struct UpdateOnvifDeviceInput {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub network_zone: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
}

pub async fn update_device(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<UpdateOnvifDeviceInput>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let row: Option<(String, String, String, String, String)> = wvp_storage::db::query_as(
        "SELECT name,gb_device_id,network_zone,username,password FROM onvif_devices WHERE id=?",
    )
    .bind(&id)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?;
    let Some((cur_name, gb_dev_id, cur_zone, cur_user, cur_pass)) = row else {
        return Err(Code::NOT_FOUND);
    };
    let next_name = match p.name {
        Some(n) => {
            let t = n.trim();
            if !(1..=80).contains(&t.chars().count()) {
                return Err(Code::BAD_REQUEST);
            }
            t.to_owned()
        }
        None => cur_name,
    };
    let next_zone = match p.network_zone {
        Some(z) => {
            let t = z.trim();
            if !crate::media_pool::valid_zone(t) {
                return Err(Code::BAD_REQUEST);
            }
            t.to_owned()
        }
        None => cur_zone.clone(),
    };
    let next_user = match p.username {
        Some(u) => {
            if u.len() > 128 {
                return Err(Code::BAD_REQUEST);
            }
            u.trim().to_owned()
        }
        None => cur_user,
    };
    let next_pass = match p.password {
        Some(pw) if !pw.is_empty() => {
            if pw.len() > 128 {
                return Err(Code::BAD_REQUEST);
            }
            pw
        }
        _ => cur_pass,
    };

    let mut tx = a.db.begin().await.map_err(internal)?;
    wvp_storage::db::query(
        "UPDATE onvif_devices SET name=?,network_zone=?,username=?,password=?,updated=CURRENT_TIMESTAMP WHERE id=?",
    )
    .bind(&next_name)
    .bind(&next_zone)
    .bind(&next_user)
    .bind(&next_pass)
    .bind(&id)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    wvp_storage::db::query("UPDATE devices SET name=?,network_zone=? WHERE id=?")
        .bind(&next_name)
        .bind(&next_zone)
        .bind(&gb_dev_id)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    tx.commit().await.map_err(internal)?;

    if next_zone != cur_zone {
        let ch_ids: Vec<String> = wvp_storage::db::query_scalar(
            "SELECT channel_id FROM onvif_profiles WHERE onvif_device_id=?",
        )
        .bind(&id)
        .fetch_all(&a.db)
        .await
        .unwrap_or_default();
        for ch in ch_ids {
            a.live.evict_channel(&ch).await;
        }
    }
    audit::record(
        &a.db,
        &actor,
        "onvif.device.update",
        &id,
        &format!("zone={next_zone}"),
    )
    .await;
    Ok(Code::OK)
}

#[derive(Deserialize)]
pub struct DiagnoseInput {
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub xaddr: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub network_zone: Option<String>,
    #[serde(default)]
    pub relay_id: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

pub async fn diagnose_route(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<DiagnoseInput>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let (xaddr, username, password, mut zone) = if let Some(did) = p
        .device_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let row: Option<(String, String, String, String)> = wvp_storage::db::query_as(
            "SELECT xaddr,username,password,network_zone FROM onvif_devices WHERE id=?",
        )
        .bind(did)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?;
        let Some((xa, u, pw, z)) = row else {
            return Err(Code::NOT_FOUND);
        };
        (xa, u, pw, p.network_zone.clone().unwrap_or(z))
    } else {
        (
            p.xaddr.clone().unwrap_or_default().trim().to_owned(),
            p.username.clone().unwrap_or_default().trim().to_owned(),
            p.password.clone().unwrap_or_default(),
            p.network_zone
                .clone()
                .unwrap_or_else(|| "lan".into())
                .trim()
                .to_owned(),
        )
    };
    if !valid_http_xaddr(&xaddr) || !crate::media_pool::valid_zone(&zone) {
        return Err(Code::BAD_REQUEST);
    }

    // Stage 1: Discovery check (optional if target or relay_id provided).
    let disc_target = if let Some(rid) = p
        .relay_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some((t, rz)) = wvp_storage::db::query_as::<(String, String)>(
            "SELECT target,network_zone FROM onvif_relays WHERE id=?",
        )
        .bind(rid)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?
        {
            if p.network_zone.is_none() {
                zone = rz;
            }
            parse_discovery_target(&t)
        } else {
            return Err(Code::NOT_FOUND);
        }
    } else {
        p.target
            .as_deref()
            .and_then(parse_discovery_target)
    };

    let discovery_stage = if let Some(target) = disc_target {
        let timeout = Duration::from_millis(p.timeout_ms.unwrap_or(1500).clamp(150, 5000));
        match ws_discover(target, timeout).await {
            Ok(list) => {
                let norm = normalize_xaddr_key(&xaddr);
                let matched = list
                    .iter()
                    .any(|d| d.xaddrs.iter().any(|xa| normalize_xaddr_key(xa) == norm));
                json!({
                    "ok": !list.is_empty(),
                    "skipped": false,
                    "target": target.to_string(),
                    "found": list.len(),
                    "matched_xaddr": matched,
                    "detail": if matched {
                        format!("通过 {} 发现 {} 台设备，已匹配目标地址", target, list.len())
                    } else if !list.is_empty() {
                        format!("通过 {} 发现 {} 台设备，但未匹配目标 XAddr", target, list.len())
                    } else {
                        format!("向 {} 探测未收到响应，请检查 UDP 3702/代理端口及组播路由", target)
                    }
                })
            }
            Err(e) => json!({
                "ok": false,
                "skipped": false,
                "target": target.to_string(),
                "found": 0,
                "matched_xaddr": false,
                "detail": format!("发现探测失败：{e}")
            }),
        }
    } else {
        json!({
            "ok": true,
            "skipped": true,
            "detail": "未指定发现目标，直接检测 ONVIF SOAP 登录与拉流"
        })
    };

    // Stage 2: ONVIF SOAP authentication + capabilities + stream URI.
    let client = OnvifClient::new(&xaddr, &username, &password);
    let _ = client.sync_clock().await;
    let mut rtsp_uri = String::new();
    let auth_stage = match client.get_device_information().await {
        Err(e) => json!({
            "ok": false,
            "detail": format_onvif_soap_error(&e),
        }),
        Ok(info) => match client.get_capabilities().await {
            Err(e) => json!({
                "ok": false,
                "manufacturer": info.manufacturer,
                "model": info.model,
                "detail": format_onvif_soap_error(&e),
            }),
            Ok(caps) => {
                let (media_ep, use_m2) = if !caps.media2_xaddr.is_empty() {
                    (caps.media2_xaddr.clone(), true)
                } else if !caps.media_xaddr.is_empty() {
                    (caps.media_xaddr.clone(), false)
                } else {
                    (xaddr.clone(), false)
                };
                match client.get_profiles(&media_ep, use_m2).await {
                    Err(e) => json!({
                        "ok": false,
                        "manufacturer": info.manufacturer,
                        "model": info.model,
                        "detail": format_onvif_soap_error(&e),
                    }),
                    Ok(profiles) if profiles.is_empty() => json!({
                        "ok": false,
                        "manufacturer": info.manufacturer,
                        "model": info.model,
                        "profiles": 0,
                        "detail": "摄像机登录成功但未返回任何 ONVIF Media Profile",
                    }),
                    Ok(profiles) => {
                        rtsp_uri = client
                            .get_stream_uri(&media_ep, &profiles[0].token, use_m2)
                            .await
                            .unwrap_or_default();
                        json!({
                            "ok": !rtsp_uri.is_empty(),
                            "manufacturer": info.manufacturer,
                            "model": info.model,
                            "firmware": info.firmware,
                            "profiles": profiles.len(),
                            "rtsp_uri": stream::redact_url(&rtsp_uri),
                            "detail": if rtsp_uri.is_empty() {
                                "ONVIF 登录成功，但 GetStreamUri 未返回 RTSP 地址".to_owned()
                            } else {
                                format!("ONVIF 登录与取流地址成功（{} {}，{} 个 Profile）", info.manufacturer, info.model, profiles.len())
                            }
                        })
                    }
                }
            }
        },
    };

    // Stage 3: ZLM node selection in requested network_zone.
    let route_res = a.media.select_route_for_app(&a, &zone, None).await;
    let media_opt = a
        .onvif
        .resolve_candidates(&a, &zone)
        .await
        .into_iter()
        .next();
    let media_route_stage = match (&route_res, &media_opt) {
        (Some((_, r)), _) => json!({
            "ok": true,
            "requested_zone": zone,
            "node_id": r.node_id,
            "node_name": r.node_name,
            "zone_matched": r.zone_matched,
            "sdp_ip": r.sdp_ip.to_string(),
            "play_base_url": r.play_base_url,
            "detail": if r.zone_matched {
                format!("已匹配区域「{}」的媒体节点「{}」", zone, r.node_name)
            } else {
                format!("区域「{}」无可用健康节点，已跨区回退至「{}」", zone, r.node_name)
            }
        }),
        (None, Some(m)) => json!({
            "ok": true,
            "requested_zone": zone,
            "node_id": m.node_id(),
            "zone_matched": false,
            "detail": "使用默认单节点 ZLM 配置"
        }),
        (None, None) => json!({
            "ok": false,
            "requested_zone": zone,
            "zone_matched": false,
            "detail": format!("区域「{}」及全局均无可用健康媒体节点", zone)
        }),
    };

    // Stage 4: Temporary RTSP pull on the selected ZLM node, always cleaned up afterward.
    let rtsp_stage = if rtsp_uri.is_empty() {
        json!({
            "ok": false,
            "skipped": true,
            "detail": "前置 ONVIF 登录或获取 RTSP 地址失败，跳过拉流检测"
        })
    } else if let Some(media) = media_opt {
        let diag_stream = format!("wvp_diag_{}", rand_hex16());
        let pull_url = inject_rtsp_credentials(&rtsp_uri, &username, &password);
        let started = std::time::Instant::now();
        let _slot = a.media.reserve(media.node_id());
        if let Some(proxy_key) = media
            .add_stream_proxy(&diag_stream, &pull_url, 0, false, false)
            .await
        {
            let mut online = false;
            for _ in 0..8 {
                if media.online(&diag_stream).await == Some(true) {
                    online = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            let info = if online {
                media.media_info(&diag_stream).await
            } else {
                None
            };
            let latency_ms = started.elapsed().as_millis() as u64;
            let _ = media.del_stream_proxy(&proxy_key).await;
            if online {
                let vc = info
                    .as_ref()
                    .map(|i| i.video_codec.clone())
                    .unwrap_or_default();
                let ac = info
                    .as_ref()
                    .map(|i| i.audio_codec.clone())
                    .unwrap_or_default();
                let w = info.as_ref().map_or(0, |i| i.width);
                let h_px = info.as_ref().map_or(0, |i| i.height);
                let browser_hint = if vc.eq_ignore_ascii_case("H265") || vc.eq_ignore_ascii_case("HEVC")
                {
                    "检测到 H.265/HEVC，建议使用现代浏览器 MSE/WebCodecs 或开启转码"
                } else {
                    "视频编码可直接支持浏览器 WebRTC / WS-FLV 首帧出图"
                };
                json!({
                    "ok": true,
                    "node_id": media.node_id(),
                    "latency_ms": latency_ms,
                    "video_codec": vc,
                    "audio_codec": ac,
                    "width": w,
                    "height": h_px,
                    "browser_hint": browser_hint,
                    "detail": format!("ZLM 节点成功拉通 RTSP 流（耗时 {latency_ms}ms），已自动清理诊断流")
                })
            } else {
                json!({
                    "ok": false,
                    "node_id": media.node_id(),
                    "latency_ms": latency_ms,
                    "detail": "ZLM 已建立拉流代理但在等待窗口内未收到流上线，请检查 ZLM 至摄像机 554 端口网络及 RTSP 鉴权"
                })
            }
        } else {
            json!({
                "ok": false,
                "node_id": media.node_id(),
                "detail": "选定 ZLM 节点拒绝或无法执行 addStreamProxy，请检查节点连通性"
            })
        }
    } else {
        json!({
            "ok": false,
            "skipped": true,
            "detail": "无可用健康媒体节点，跳过 RTSP 拉流检测"
        })
    };

    let overall_ok = auth_stage["ok"].as_bool().unwrap_or(false)
        && media_route_stage["ok"].as_bool().unwrap_or(false)
        && rtsp_stage["ok"].as_bool().unwrap_or(false);
    audit::record(
        &a.db,
        &actor,
        "onvif.diagnose",
        &xaddr,
        &format!("zone={zone} ok={overall_ok}"),
    )
    .await;
    Ok(Json(json!({
        "ok": overall_ok,
        "xaddr": xaddr,
        "network_zone": zone,
        "stages": {
            "discovery": discovery_stage,
            "auth": auth_stage,
            "media_route": media_route_stage,
            "rtsp_pull": rtsp_stage,
        }
    })))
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
