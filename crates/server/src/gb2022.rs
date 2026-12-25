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
use sqlx::Row;
use wvp_sip::gb2022::{self, MaskConfig, OsdConfig, SnapShotConfig, VideoEncodeProfile};

fn next_sn() -> u32 {
    rand::random::<u32>() % 999_999 + 1
}

async fn resolve_channel(db: &sqlx::SqlitePool, channel_id: &str) -> Result<(String, String), Code> {
    sqlx::query_as("SELECT device_id,code FROM channels WHERE channel_id=?")
        .bind(channel_id)
        .fetch_optional(db)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)
}

async fn ensure_cfg_row(db: &sqlx::SqlitePool, channel_id: &str) -> Result<(), Code> {
    sqlx::query("INSERT OR IGNORE INTO channel_gb2022_configs(channel_id) VALUES(?)")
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
    let ch_row = sqlx::query(
        "SELECT c.channel_id,c.device_id,c.code,c.name,c.ptz_type,c.resolution,c.ext_2022_json,d.gb_version FROM channels c JOIN devices d ON d.id=c.device_id WHERE c.channel_id=?",
    )
    .bind(&channel_id)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?
    .ok_or(Code::NOT_FOUND)?;
    let cfg_row = sqlx::query(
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
                let enc: Value =
                    serde_json::from_str(&r.get::<String, _>("encode_json")).unwrap_or_else(|_| json!({}));
                let osd: Value =
                    serde_json::from_str(&r.get::<String, _>("osd_json")).unwrap_or_else(|_| json!({}));
                let mask: Value =
                    serde_json::from_str(&r.get::<String, _>("mask_json")).unwrap_or_else(|_| json!({}));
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
        &format!("mode={} p={:.1} t={:.1} z={:.1}", p.mode, p.pan, p.tilt, p.zoom),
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
    sqlx::query(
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
    sqlx::query(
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
        &format!("main={} {}x{}@{}", p.main.codec, p.main.width, p.main.height, p.main.fps),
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
    sqlx::query(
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
    sqlx::query(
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
    sqlx::query(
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
