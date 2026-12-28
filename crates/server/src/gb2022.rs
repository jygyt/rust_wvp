//! REST API endpoints for GB/T 28181-2022 extensions:
//! precise PTZ, snapshot upload, OSD overlay, privacy masking, image flip,
//! and main/sub video encoding configuration read/write.

use crate::{App, Code, audit, auth, internal, sip};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use wvp_sip::gb2022::{
    self, DeviceAlarmConfig, DeviceRecordConfig, DeviceUpgradeRequest, MaskConfig, OsdConfig,
    SmartTrackConfig, SnapShotConfig, VideoEncodeProfile,
};

fn next_sn() -> u32 {
    rand::random::<u32>() % 999_999 + 1
}

async fn resolve_channel(
    db: &wvp_storage::DbPool,
    channel_id: &str,
) -> Result<(String, String), Code> {
    wvp_storage::db::query_as("SELECT device_id,code FROM channels WHERE channel_id=?")
        .bind(channel_id)
        .fetch_optional(db)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)
}

async fn ensure_cfg_row(db: &wvp_storage::DbPool, channel_id: &str) -> Result<(), Code> {
    wvp_storage::db::query("INSERT OR IGNORE INTO channel_gb2022_configs(channel_id) VALUES(?)")
        .bind(channel_id)
        .execute(db)
        .await
        .map_err(internal)?;
    Ok(())
}

pub async fn get_config(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "device:list", &channel_id).await?;
    let ch_row = wvp_storage::db::query(
        "SELECT c.channel_id,c.device_id,c.code,c.name,c.ptz_type,c.resolution,c.ext_2022_json,d.gb_version FROM channels c JOIN devices d ON d.id=c.device_id WHERE c.channel_id=?",
    )
    .bind(&channel_id)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?
    .ok_or(Code::NOT_FOUND)?;
    let cfg_row = wvp_storage::db::query(
        "SELECT encode_json,osd_json,mask_json,flip_mode,ptz_pan,ptz_tilt,ptz_zoom,last_snapshot_url,last_snapshot_at,updated FROM channel_gb2022_configs WHERE channel_id=?",
    )
    .bind(&channel_id)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?;

    let ext_raw: String = ch_row.get("ext_2022_json");
    let ext: Value = serde_json::from_str(&ext_raw).unwrap_or_else(|_| json!({}));

    let (encode, osd, mask, flip_mode, ptz_pos, last_snap_url, last_snap_at, updated) =
        match cfg_row {
            Some(r) => {
                let enc: Value = serde_json::from_str(&r.get::<String, _>("encode_json"))
                    .unwrap_or_else(|_| json!({}));
                let osd: Value = serde_json::from_str(&r.get::<String, _>("osd_json"))
                    .unwrap_or_else(|_| json!({}));
                let mask: Value = serde_json::from_str(&r.get::<String, _>("mask_json"))
                    .unwrap_or_else(|_| json!({}));
                let pan: Option<f64> = r.get("ptz_pan");
                let tilt: Option<f64> = r.get("ptz_tilt");
                let zoom: Option<f64> = r.get("ptz_zoom");
                let pos = match (pan, tilt, zoom) {
                    (Some(p), Some(t), Some(z)) => json!({"pan": p, "tilt": t, "zoom": z}),
                    _ => Value::Null,
                };
                (
                    enc,
                    osd,
                    mask,
                    r.get::<String, _>("flip_mode"),
                    pos,
                    r.get::<String, _>("last_snapshot_url"),
                    r.get::<Option<String>, _>("last_snapshot_at"),
                    r.get::<Option<String>, _>("updated"),
                )
            }
            None => (
                json!({}),
                json!({}),
                json!({}),
                "none".into(),
                Value::Null,
                String::new(),
                None,
                None,
            ),
        };

    Ok(Json(json!({
        "channel_id": channel_id,
        "device_id": ch_row.get::<String, _>("device_id"),
        "code": ch_row.get::<String, _>("code"),
        "name": ch_row.get::<String, _>("name"),
        "gb_version": ch_row.get::<String, _>("gb_version"),
        "ptz_type": ch_row.get::<i64, _>("ptz_type"),
        "resolution": ch_row.get::<String, _>("resolution"),
        "ext_2022": ext,
        "encode": encode,
        "osd": osd,
        "mask": mask,
        "flip_mode": flip_mode,
        "ptz_position": ptz_pos,
        "last_snapshot_url": last_snap_url,
        "last_snapshot_at": last_snap_at,
        "updated": updated,
    })))
}

#[derive(Deserialize)]
pub struct QueryInput {
    #[serde(default)]
    pub kind: String,
}

pub async fn query_device(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<QueryInput>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", &channel_id).await?;
    let (dev, code) = resolve_channel(&a.db, &channel_id).await?;
    let kind = if p.kind.trim().is_empty() {
        "all"
    } else {
        p.kind.trim()
    };
    let sn = next_sn();
    match kind {
        "ptz_position" => {
            let xml = gb2022::build_ptz_position_query(&code, sn);
            sip::gb2022::send_xml(&a.presence, &dev, &code, sn, &xml).await?;
        }
        "encode" | "VideoParamOpt" => {
            let xml = gb2022::build_config_download_xml(&code, sn, "VideoParamOpt");
            sip::gb2022::send_xml(&a.presence, &dev, &code, sn, &xml).await?;
        }
        "osd" | "OSDConfig" => {
            let xml = gb2022::build_config_download_xml(&code, sn, "OSDConfig");
            sip::gb2022::send_xml(&a.presence, &dev, &code, sn, &xml).await?;
        }
        "mask" | "MaskConfig" => {
            let xml = gb2022::build_config_download_xml(&code, sn, "MaskConfig");
            sip::gb2022::send_xml(&a.presence, &dev, &code, sn, &xml).await?;
        }
        "flip" | "ImageFlip" => {
            let xml = gb2022::build_config_download_xml(&code, sn, "ImageFlip");
            sip::gb2022::send_xml(&a.presence, &dev, &code, sn, &xml).await?;
        }
        "all" => {
            for cfg_type in ["VideoParamOpt", "OSDConfig", "MaskConfig", "ImageFlip"] {
                let s = next_sn();
                let xml = gb2022::build_config_download_xml(&code, s, cfg_type);
                sip::gb2022::send_xml(&a.presence, &dev, &code, s, &xml).await?;
            }
            let s = next_sn();
            let xml = gb2022::build_ptz_position_query(&code, s);
            sip::gb2022::send_xml(&a.presence, &dev, &code, s, &xml).await?;
        }
        _ => return Err(Code::BAD_REQUEST),
    }
    audit::record(&a.db, &actor, "gb2022.query", &channel_id, kind).await;
    Ok(Code::ACCEPTED)
}

#[derive(Deserialize)]
pub struct PrecisePtzInput {
    pub mode: String,
    pub pan: f64,
    pub tilt: f64,
    pub zoom: f64,
    #[serde(default = "default_speed")]
    pub speed: u8,
}
fn default_speed() -> u8 {
    64
}

pub async fn ptz_precise(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<PrecisePtzInput>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "ptz:control", &channel_id).await?;
    let (dev, code) = resolve_channel(&a.db, &channel_id).await?;
    let sn = next_sn();
    let xml = gb2022::build_precise_ptz_xml(&code, sn, &p.mode, p.pan, p.tilt, p.zoom, p.speed)
        .ok_or(Code::BAD_REQUEST)?;
    sip::gb2022::send_xml(&a.presence, &dev, &code, sn, &xml).await?;
    audit::record(
        &a.db,
        &actor,
        "gb2022.ptz_precise",
        &channel_id,
        &format!(
            "mode={} p={:.1} t={:.1} z={:.1}",
            p.mode, p.pan, p.tilt, p.zoom
        ),
    )
    .await;
    Ok(Code::ACCEPTED)
}

pub async fn snapshot(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<SnapShotConfig>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "live:play", &channel_id).await?;
    let (dev, code) = resolve_channel(&a.db, &channel_id).await?;
    let sn = next_sn();
    let xml = gb2022::build_snapshot_xml(&code, sn, &p).ok_or(Code::BAD_REQUEST)?;
    sip::gb2022::send_xml(&a.presence, &dev, &code, sn, &xml).await?;
    ensure_cfg_row(&a.db, &channel_id).await?;
    wvp_storage::db::query(
        "UPDATE channel_gb2022_configs SET last_snapshot_url=?,last_snapshot_at=CURRENT_TIMESTAMP,updated=CURRENT_TIMESTAMP WHERE channel_id=?",
    )
    .bind(p.upload_url.trim())
    .bind(&channel_id)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(
        &a.db,
        &actor,
        "gb2022.snapshot",
        &channel_id,
        &format!("num={} interval={}", p.snap_num, p.interval),
    )
    .await;
    Ok(Code::ACCEPTED)
}

pub async fn save_encode(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<VideoEncodeProfile>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", &channel_id).await?;
    let (dev, code) = resolve_channel(&a.db, &channel_id).await?;
    let sn = next_sn();
    let xml = gb2022::build_video_encode_xml(&code, sn, &p).ok_or(Code::BAD_REQUEST)?;
    sip::gb2022::send_xml(&a.presence, &dev, &code, sn, &xml).await?;
    ensure_cfg_row(&a.db, &channel_id).await?;
    let raw = serde_json::to_string(&p).map_err(internal)?;
    wvp_storage::db::query(
        "UPDATE channel_gb2022_configs SET encode_json=?,updated=CURRENT_TIMESTAMP WHERE channel_id=?",
    )
    .bind(raw)
    .bind(&channel_id)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(
        &a.db,
        &actor,
        "gb2022.encode.save",
        &channel_id,
        &format!(
            "main={} {}x{}@{}",
            p.main.codec, p.main.width, p.main.height, p.main.fps
        ),
    )
    .await;
    Ok(Code::ACCEPTED)
}

pub async fn save_osd(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<OsdConfig>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", &channel_id).await?;
    let (dev, code) = resolve_channel(&a.db, &channel_id).await?;
    let sn = next_sn();
    let xml = gb2022::build_osd_config_xml(&code, sn, &p).ok_or(Code::BAD_REQUEST)?;
    sip::gb2022::send_xml(&a.presence, &dev, &code, sn, &xml).await?;
    ensure_cfg_row(&a.db, &channel_id).await?;
    let raw = serde_json::to_string(&p).map_err(internal)?;
    wvp_storage::db::query(
        "UPDATE channel_gb2022_configs SET osd_json=?,updated=CURRENT_TIMESTAMP WHERE channel_id=?",
    )
    .bind(raw)
    .bind(&channel_id)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(
        &a.db,
        &actor,
        "gb2022.osd.save",
        &channel_id,
        &format!("show_time={} items={}", p.show_time, p.items.len()),
    )
    .await;
    Ok(Code::ACCEPTED)
}

pub async fn save_mask(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<MaskConfig>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", &channel_id).await?;
    let (dev, code) = resolve_channel(&a.db, &channel_id).await?;
    let sn = next_sn();
    let xml = gb2022::build_mask_config_xml(&code, sn, &p).ok_or(Code::BAD_REQUEST)?;
    sip::gb2022::send_xml(&a.presence, &dev, &code, sn, &xml).await?;
    ensure_cfg_row(&a.db, &channel_id).await?;
    let raw = serde_json::to_string(&p).map_err(internal)?;
    wvp_storage::db::query(
        "UPDATE channel_gb2022_configs SET mask_json=?,updated=CURRENT_TIMESTAMP WHERE channel_id=?",
    )
    .bind(raw)
    .bind(&channel_id)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(
        &a.db,
        &actor,
        "gb2022.mask.save",
        &channel_id,
        &format!("enabled={} areas={}", p.enabled, p.areas.len()),
    )
    .await;
    Ok(Code::ACCEPTED)
}

#[derive(Deserialize)]
pub struct FlipInput {
    pub mode: String,
}

pub async fn save_flip(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<FlipInput>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", &channel_id).await?;
    let (dev, code) = resolve_channel(&a.db, &channel_id).await?;
    let sn = next_sn();
    let xml = gb2022::build_image_flip_xml(&code, sn, &p.mode).ok_or(Code::BAD_REQUEST)?;
    sip::gb2022::send_xml(&a.presence, &dev, &code, sn, &xml).await?;
    ensure_cfg_row(&a.db, &channel_id).await?;
    let norm = p.mode.trim().to_ascii_lowercase();
    wvp_storage::db::query(
        "UPDATE channel_gb2022_configs SET flip_mode=?,updated=CURRENT_TIMESTAMP WHERE channel_id=?",
    )
    .bind(&norm)
    .bind(&channel_id)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(&a.db, &actor, "gb2022.flip.save", &channel_id, &norm).await;
    Ok(Code::ACCEPTED)
}

async fn ensure_ops_row(db: &wvp_storage::DbPool, device_id: &str) -> Result<(), Code> {
    let exists: bool =
        wvp_storage::db::query_scalar("SELECT EXISTS(SELECT 1 FROM devices WHERE id=?)")
            .bind(device_id)
            .fetch_one(db)
            .await
            .map_err(internal)?;
    if !exists {
        return Err(Code::NOT_FOUND);
    }
    wvp_storage::db::query("INSERT OR IGNORE INTO device_gb2022_ops(device_id) VALUES(?)")
        .bind(device_id)
        .execute(db)
        .await
        .map_err(internal)?;
    Ok(())
}

pub async fn get_ops(
    State(a): State<App>,
    h: HeaderMap,
    Path(device_id): Path<String>,
) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "device:list", &device_id).await?;
    ensure_ops_row(&a.db, &device_id).await?;
    let r = wvp_storage::db::query(
        "SELECT smart_track_json,sd_cards_json,upgrade_status,upgrade_version,upgrade_progress,upgrade_message,device_record_json,device_alarm_json,updated FROM device_gb2022_ops WHERE device_id=?",
    )
    .bind(&device_id)
    .fetch_one(&a.db)
    .await
    .map_err(internal)?;
    let parse_json = |col: &str, fallback: Value| {
        serde_json::from_str::<Value>(&r.get::<String, _>(col)).unwrap_or(fallback)
    };
    Ok(Json(json!({
        "device_id": device_id,
        "smart_track": parse_json("smart_track_json", json!({})),
        "sd_cards": parse_json("sd_cards_json", json!([])),
        "upgrade": {
            "status": r.get::<String, _>("upgrade_status"),
            "version": r.get::<String, _>("upgrade_version"),
            "progress": r.get::<i64, _>("upgrade_progress"),
            "message": r.get::<String, _>("upgrade_message"),
        },
        "device_record": parse_json("device_record_json", json!({})),
        "device_alarm": parse_json("device_alarm_json", json!({})),
        "updated": r.get::<String, _>("updated"),
    })))
}

pub async fn query_ops(
    State(a): State<App>,
    h: HeaderMap,
    Path(device_id): Path<String>,
    Json(p): Json<QueryInput>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", &device_id).await?;
    ensure_ops_row(&a.db, &device_id).await?;
    let kind = if p.kind.trim().is_empty() {
        "all"
    } else {
        p.kind.trim()
    };
    let types: &[&str] = match kind {
        "sd" | "SDCardStatus" => &["SDCardStatus"],
        "record" | "RecordPlanOpt" => &["RecordPlanOpt"],
        "alarm" | "AlarmParamOpt" => &["AlarmParamOpt"],
        "all" => &["SDCardStatus", "RecordPlanOpt", "AlarmParamOpt"],
        _ => return Err(Code::BAD_REQUEST),
    };
    for t in types {
        let sn = next_sn();
        let xml = gb2022::build_config_download_xml(&device_id, sn, t);
        sip::gb2022::send_xml(&a.presence, &device_id, &device_id, sn, &xml).await?;
    }
    audit::record(&a.db, &actor, "gb2022.ops.query", &device_id, kind).await;
    Ok(Code::ACCEPTED)
}

pub async fn smart_track(
    State(a): State<App>,
    h: HeaderMap,
    Path(device_id): Path<String>,
    Json(p): Json<SmartTrackConfig>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "ptz:control", &device_id).await?;
    ensure_ops_row(&a.db, &device_id).await?;
    let sn = next_sn();
    let xml = gb2022::build_smart_track_xml(&device_id, sn, &p).ok_or(Code::BAD_REQUEST)?;
    sip::gb2022::send_xml(&a.presence, &device_id, &device_id, sn, &xml).await?;
    let raw = serde_json::to_string(&p).map_err(internal)?;
    wvp_storage::db::query(
        "UPDATE device_gb2022_ops SET smart_track_json=?,updated=CURRENT_TIMESTAMP WHERE device_id=?",
    )
    .bind(raw)
    .bind(&device_id)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(&a.db, &actor, "gb2022.ops.smart_track", &device_id, &p.mode).await;
    Ok(Code::ACCEPTED)
}

#[derive(Deserialize)]
pub struct SdManageInput {
    pub slot: u8,
    pub action: String,
}

pub async fn sd_manage(
    State(a): State<App>,
    h: HeaderMap,
    Path(device_id): Path<String>,
    Json(p): Json<SdManageInput>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", &device_id).await?;
    ensure_ops_row(&a.db, &device_id).await?;
    let sn = next_sn();
    let xml =
        gb2022::build_sd_manage_xml(&device_id, sn, p.slot, &p.action).ok_or(Code::BAD_REQUEST)?;
    sip::gb2022::send_xml(&a.presence, &device_id, &device_id, sn, &xml).await?;
    audit::record(
        &a.db,
        &actor,
        "gb2022.ops.sd_manage",
        &device_id,
        &format!("slot={} action={}", p.slot, p.action),
    )
    .await;
    Ok(Code::ACCEPTED)
}

pub async fn device_upgrade(
    State(a): State<App>,
    h: HeaderMap,
    Path(device_id): Path<String>,
    Json(p): Json<DeviceUpgradeRequest>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", &device_id).await?;
    ensure_ops_row(&a.db, &device_id).await?;
    let sn = next_sn();
    let xml = gb2022::build_device_upgrade_xml(&device_id, sn, &p).ok_or(Code::BAD_REQUEST)?;
    sip::gb2022::send_xml(&a.presence, &device_id, &device_id, sn, &xml).await?;
    wvp_storage::db::query(
        "UPDATE device_gb2022_ops SET upgrade_status='queued',upgrade_version=?,upgrade_progress=0,upgrade_message='已下发升级信令',updated=CURRENT_TIMESTAMP WHERE device_id=?",
    )
    .bind(p.firmware_version.trim())
    .bind(&device_id)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(
        &a.db,
        &actor,
        "gb2022.ops.upgrade",
        &device_id,
        p.firmware_version.trim(),
    )
    .await;
    Ok(Code::ACCEPTED)
}

pub async fn save_device_record(
    State(a): State<App>,
    h: HeaderMap,
    Path(device_id): Path<String>,
    Json(p): Json<DeviceRecordConfig>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", &device_id).await?;
    ensure_ops_row(&a.db, &device_id).await?;
    let sn = next_sn();
    let xml =
        gb2022::build_device_record_config_xml(&device_id, sn, &p).ok_or(Code::BAD_REQUEST)?;
    sip::gb2022::send_xml(&a.presence, &device_id, &device_id, sn, &xml).await?;
    let raw = serde_json::to_string(&p).map_err(internal)?;
    wvp_storage::db::query(
        "UPDATE device_gb2022_ops SET device_record_json=?,updated=CURRENT_TIMESTAMP WHERE device_id=?",
    )
    .bind(raw)
    .bind(&device_id)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(
        &a.db,
        &actor,
        "gb2022.ops.record_config",
        &device_id,
        &format!("enabled={} days={}", p.enabled, p.retention_days),
    )
    .await;
    Ok(Code::ACCEPTED)
}

pub async fn save_device_alarm(
    State(a): State<App>,
    h: HeaderMap,
    Path(device_id): Path<String>,
    Json(p): Json<DeviceAlarmConfig>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", &device_id).await?;
    ensure_ops_row(&a.db, &device_id).await?;
    let sn = next_sn();
    let xml = gb2022::build_device_alarm_config_xml(&device_id, sn, &p).ok_or(Code::BAD_REQUEST)?;
    sip::gb2022::send_xml(&a.presence, &device_id, &device_id, sn, &xml).await?;
    let raw = serde_json::to_string(&p).map_err(internal)?;
    wvp_storage::db::query(
        "UPDATE device_gb2022_ops SET device_alarm_json=?,updated=CURRENT_TIMESTAMP WHERE device_id=?",
    )
    .bind(raw)
    .bind(&device_id)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(
        &a.db,
        &actor,
        "gb2022.ops.alarm_config",
        &device_id,
        &format!("enabled={} sens={}", p.enabled, p.sensitivity),
    )
    .await;
    Ok(Code::ACCEPTED)
}
