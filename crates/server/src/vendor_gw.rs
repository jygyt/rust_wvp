//! Hikvision ISUP/EHome CMS gateway and isolated-process Hikvision/Dahua SDK adapter integration.
//! Maps vendor devices & channels into virtual 20-digit GB IDs (`8300000000...`) and unified `channel_id`.

use crate::{App, Code, audit, auth, internal, stream, zlm::Media};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::{Path as StdPath, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;
use wvp_adapter_vendor_sdk::{
    ffi::VendorChannelMeta,
    ipc::{WorkerHealth, WorkerSupervisor},
    isup::IsupCmsServer,
};

struct RuntimeEntry {
    supervisor: Option<WorkerSupervisor>,
    isup: Option<(SocketAddr, IsupCmsServer)>,
}

#[derive(Default)]
struct Inner {
    runtimes: HashMap<String, RuntimeEntry>,
    worker_bin_override: Option<PathBuf>,
    #[cfg(test)]
    media_override: Option<Media>,
}

#[derive(Default, Clone)]
pub struct VendorPool(Arc<Mutex<Inner>>);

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

fn virtual_gb_device_id(seed: u64) -> String {
    format!("8300000000{:010}", seed % 10_000_000_000)
}

fn virtual_gb_channel_code(dev_id: &str, channel_no: u32) -> String {
    let prefix = &dev_id[..10.min(dev_id.len())];
    format!("{prefix}132{:07}", channel_no % 10_000_000)
}

fn valid_vendor(v: &str) -> bool {
    matches!(v, "hikvision_isup" | "hikvision_sdk" | "dahua_sdk")
}

fn resolve_worker_bin(override_path: Option<&PathBuf>) -> Option<PathBuf> {
    if let Some(p) = override_path
        && p.is_file()
    {
        return Some(p.clone());
    }
    if let Ok(env_p) = std::env::var("WVP_VENDOR_WORKER_BIN") {
        let p = PathBuf::from(env_p.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let bin_name = if cfg!(windows) {
        "wvp-vendor-worker.exe"
    } else {
        "wvp-vendor-worker"
    };
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(bin_name);
        if sibling.is_file() {
            return Some(sibling);
        }
        if let Some(grandparent) = dir.parent() {
            let up = grandparent.join(bin_name);
            if up.is_file() {
                return Some(up);
            }
        }
    }
    for rel in [
        format!("target/debug/{bin_name}"),
        format!("target/release/{bin_name}"),
        format!("../../target/debug/{bin_name}"),
        format!("../../target/release/{bin_name}"),
    ] {
        let p = StdPath::new(&rel);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    None
}

fn stopped_health(vendor: &str, lib_path: &str, status: &str, last_error: &str) -> WorkerHealth {
    WorkerHealth {
        vendor: vendor.to_owned(),
        lib_path: lib_path.to_owned(),
        status: status.to_owned(),
        pid: None,
        restart_count: 0,
        last_error: last_error.to_owned(),
    }
}

impl VendorPool {
    #[cfg(test)]
    pub async fn configure_for_test(&self, worker_bin: PathBuf, media: Media) {
        let mut inner = self.0.lock().await;
        inner.worker_bin_override = Some(worker_bin);
        inner.media_override = Some(media);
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

    async fn start_runtime(
        &self,
        gw_id: &str,
        vendor: &str,
        listen_addr: &str,
        ehome_key: &str,
        lib_path: &str,
    ) -> Result<(WorkerHealth, Option<SocketAddr>), String> {
        let worker_bin = {
            let inner = self.0.lock().await;
            resolve_worker_bin(inner.worker_bin_override.as_ref())
        };
        let isup = if vendor == "hikvision_isup" {
            let addr_str = if listen_addr.trim().is_empty() {
                "127.0.0.1:0"
            } else {
                listen_addr.trim()
            };
            let srv = IsupCmsServer::default();
            let bound = srv.start_tcp(addr_str, ehome_key.to_owned()).await?;
            Some((bound, srv))
        } else {
            None
        };
        let isup_addr = isup.as_ref().map(|(a, _)| *a);
        let supervisor = worker_bin.map(|bin| WorkerSupervisor::new(vendor, lib_path, bin));
        let health = if let Some(ref sup) = supervisor {
            match sup.ensure_running().await {
                Ok(_) => sup.health().await,
                Err(e) => stopped_health(vendor, lib_path, "error", &e),
            }
        } else {
            stopped_health(vendor, lib_path, "worker_binary_missing", "wvp-vendor-worker not found")
        };

        let old = self.0.lock().await.runtimes.insert(
            gw_id.to_owned(),
            RuntimeEntry { supervisor, isup },
        );
        if let Some(entry) = old {
            if let Some(sup) = entry.supervisor {
                sup.shutdown().await;
            }
            if let Some((_, srv)) = entry.isup {
                srv.stop().await;
            }
        }
        Ok((health, isup_addr))
    }

    async fn stop_runtime(&self, gw_id: &str) {
        let old = self.0.lock().await.runtimes.remove(gw_id);
        if let Some(entry) = old {
            if let Some(sup) = entry.supervisor {
                sup.shutdown().await;
            }
            if let Some((_, srv)) = entry.isup {
                srv.stop().await;
            }
        }
    }

    pub async fn shutdown_all(&self) {
        let entries: Vec<RuntimeEntry> = {
            let mut inner = self.0.lock().await;
            inner.runtimes.drain().map(|(_, e)| e).collect()
        };
        for entry in entries {
            if let Some(sup) = entry.supervisor {
                sup.shutdown().await;
            }
            if let Some((_, srv)) = entry.isup {
                srv.stop().await;
            }
        }
    }

    async fn supervisor_for(&self, gw_id: &str) -> Option<WorkerSupervisor> {
        self.0
            .lock()
            .await
            .runtimes
            .get(gw_id)
            .and_then(|e| e.supervisor.clone())
    }

    async fn isup_for(&self, gw_id: &str) -> Option<(SocketAddr, IsupCmsServer)> {
        self.0
            .lock()
            .await
            .runtimes
            .get(gw_id)
            .and_then(|e| e.isup.clone())
    }

    pub async fn start_all(&self, db: &wvp_storage::DbPool) {
        let Ok(rows) = wvp_storage::db::query(
            "SELECT id,vendor,listen_addr,ehome_key,lib_path FROM vendor_gateways WHERE enabled=1",
        )
        .fetch_all(db)
        .await
        else {
            return;
        };
        for r in rows {
            let id: String = r.get("id");
            let vendor: String = r.get("vendor");
            let listen_addr: String = r.get("listen_addr");
            let ehome_key: String = r.get("ehome_key");
            let lib_path: String = r.get("lib_path");
            if let Err(e) = self
                .start_runtime(&id, &vendor, &listen_addr, &ehome_key, &lib_path)
                .await
            {
                eprintln!("vendor gateway {id} start failed: {e}");
            }
        }
    }

    pub async fn ensure_stream_for_live(
        &self,
        a: &App,
        channel_id: &str,
    ) -> Result<(String, Media), Code> {
        let row: Option<(String, String, String, String, i64, String)> = wvp_storage::db::query_as(
            "SELECT c.stream_id,d.gateway_id,g.vendor,d.device_code,c.channel_no,d.gb_device_id FROM vendor_channels c JOIN vendor_devices d ON d.id=c.vendor_device_id JOIN vendor_gateways g ON g.id=d.gateway_id WHERE c.channel_id=?",
        )
        .bind(channel_id)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?;
        let Some((stream_id, gw_id, vendor, device_code, channel_no, gb_device_id)) = row else {
            return Err(Code::NOT_FOUND);
        };
        let rtsp_url = if vendor == "hikvision_isup"
            && let Some((_, srv)) = self.isup_for(&gw_id).await
            && srv
                .send_live_start(&device_code, channel_no as u32, "127.0.0.1", 10000)
                .await
                .is_ok()
        {
            format!("rtsp://127.0.0.1:554/isup/{device_code}/ch{channel_no}/main")
        } else if let Some(sup) = self.supervisor_for(&gw_id).await {
            let res = sup
                .call(
                    "live_start",
                    json!({"device_code": device_code, "channel_no": channel_no}),
                )
                .await
                .map_err(|_| Code::BAD_GATEWAY)?;
            res["rtsp_url"].as_str().unwrap_or("").to_owned()
        } else {
            return Err(Code::SERVICE_UNAVAILABLE);
        };
        if rtsp_url.is_empty() {
            return Err(Code::BAD_GATEWAY);
        }
        let zone: String =
            wvp_storage::db::query_scalar("SELECT network_zone FROM devices WHERE id=?")
                .bind(&gb_device_id)
                .fetch_optional(&a.db)
                .await
                .map_err(internal)?
                .unwrap_or_else(|| "lan".into());
        let candidates = self.resolve_candidates(a, &zone).await;
        if candidates.is_empty() {
            return Err(Code::SERVICE_UNAVAILABLE);
        }
        for media in candidates {
            let _slot = a.media.reserve(media.node_id());
            if media
                .add_stream_proxy(&stream_id, &rtsp_url, 0, true, false)
                .await
                .is_some()
            {
                return Ok((stream_id, media));
            }
        }
        Err(Code::BAD_GATEWAY)
    }
}

pub async fn list_gateways(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let rows = wvp_storage::db::query(
        "SELECT id,name,vendor,listen_addr,ehome_key,lib_path,enabled,created FROM vendor_gateways ORDER BY created DESC, id DESC",
    )
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let id: String = r.get("id");
        let vendor: String = r.get("vendor");
        let lib_path: String = r.get("lib_path");
        let ehome_key: String = r.get("ehome_key");
        let dev_count: i64 =
            wvp_storage::db::query_scalar("SELECT COUNT(*) FROM vendor_devices WHERE gateway_id=?")
                .bind(&id)
                .fetch_one(&a.db)
                .await
                .unwrap_or(0);
        let ch_count: i64 = wvp_storage::db::query_scalar(
            "SELECT COUNT(*) FROM vendor_channels c JOIN vendor_devices d ON d.id=c.vendor_device_id WHERE d.gateway_id=?",
        )
        .bind(&id)
        .fetch_one(&a.db)
        .await
        .unwrap_or(0);
        let sup = a.vendor.supervisor_for(&id).await;
        let health = if let Some(s) = sup.as_ref() {
            s.health().await
        } else {
            stopped_health(&vendor, &lib_path, "stopped", "")
        };
        let plugin_mode = if let Some(s) = sup.as_ref() {
            s.call("plugin_probe", json!({}))
                .await
                .ok()
                .and_then(|v| v["mode"].as_str().map(str::to_owned))
                .unwrap_or_else(|| "mock_driver".into())
        } else {
            "mock_driver".into()
        };
        let (isup_listen_addr, isup_online_devices, alarms_count) =
            if let Some((addr, srv)) = a.vendor.isup_for(&id).await {
                (
                    Some(addr.to_string()),
                    srv.list_devices().await.len(),
                    srv.list_alarms().await.len(),
                )
            } else {
                (None, 0, 0)
            };
        out.push(json!({
            "id": id,
            "name": r.get::<String, _>("name"),
            "vendor": vendor,
            "listen_addr": r.get::<String, _>("listen_addr"),
            "isup_listen_addr": isup_listen_addr,
            "isup_online_devices": isup_online_devices,
            "alarms_count": alarms_count,
            "has_ehome_key": !ehome_key.is_empty(),
            "lib_path": lib_path,
            "plugin_mode": plugin_mode,
            "enabled": r.get::<i64, _>("enabled") != 0,
            "device_count": dev_count,
            "channel_count": ch_count,
            "worker_health": health,
            "created": r.get::<String, _>("created"),
        }));
    }
    Ok(Json(Value::Array(out)))
}

#[derive(Deserialize)]
pub struct CreateGatewayInput {
    pub name: String,
    pub vendor: String,
    #[serde(default)]
    pub listen_addr: String,
    #[serde(default)]
    pub ehome_key: String,
    #[serde(default)]
    pub lib_path: String,
}

pub async fn create_gateway(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<CreateGatewayInput>,
) -> Result<(Code, Json<Value>), Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let name = p.name.trim();
    let vendor = p.vendor.trim();
    if name.is_empty()
        || name.len() > 80
        || !valid_vendor(vendor)
        || p.ehome_key.len() > 128
        || p.lib_path.len() > 300
    {
        return Err(Code::BAD_REQUEST);
    }
    let id = format!("vgw-{}", rand_hex16());
    let listen_addr = p.listen_addr.trim();
    let lib_path = p.lib_path.trim();
    let (health, isup_addr) = a
        .vendor
        .start_runtime(&id, vendor, listen_addr, &p.ehome_key, lib_path)
        .await
        .map_err(|_| Code::BAD_GATEWAY)?;
    let stored_listen = isup_addr
        .map(|addr| addr.to_string())
        .unwrap_or_else(|| listen_addr.to_owned());
    wvp_storage::db::query(
        "INSERT INTO vendor_gateways(id,name,vendor,listen_addr,ehome_key,lib_path,enabled) VALUES(?,?,?,?,?,?,1)",
    )
    .bind(&id)
    .bind(name)
    .bind(vendor)
    .bind(&stored_listen)
    .bind(&p.ehome_key)
    .bind(lib_path)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(
        &a.db,
        &actor,
        "vendor.gateway.add",
        &id,
        &format!("vendor={vendor} name={name}"),
    )
    .await;
    Ok((
        Code::CREATED,
        Json(json!({
            "id": id,
            "name": name,
            "vendor": vendor,
            "listen_addr": stored_listen,
            "isup_listen_addr": isup_addr.map(|x| x.to_string()),
            "has_ehome_key": !p.ehome_key.is_empty(),
            "lib_path": lib_path,
            "worker_health": health,
        })),
    ))
}

pub async fn delete_gateway(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let exists: Option<String> =
        wvp_storage::db::query_scalar("SELECT id FROM vendor_gateways WHERE id=?")
            .bind(&id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?;
    if exists.is_none() {
        return Err(Code::NOT_FOUND);
    }
    a.vendor.stop_runtime(&id).await;
    let gb_devs: Vec<String> =
        wvp_storage::db::query_scalar("SELECT gb_device_id FROM vendor_devices WHERE gateway_id=?")
            .bind(&id)
            .fetch_all(&a.db)
            .await
            .map_err(internal)?;
    let ch_ids: Vec<String> = wvp_storage::db::query_scalar(
        "SELECT c.channel_id FROM vendor_channels c JOIN vendor_devices d ON d.id=c.vendor_device_id WHERE d.gateway_id=?",
    )
    .bind(&id)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    for ch in &ch_ids {
        a.live.revoke_channel(ch).await;
    }
    let mut tx = a.db.begin().await.map_err(internal)?;
    wvp_storage::db::query("DELETE FROM vendor_gateways WHERE id=?")
        .bind(&id)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    for gb in &gb_devs {
        wvp_storage::db::query("DELETE FROM channels WHERE device_id=?")
            .bind(gb)
            .execute(&mut tx)
            .await
            .map_err(internal)?;
        wvp_storage::db::query("DELETE FROM devices WHERE id=?")
            .bind(gb)
            .execute(&mut tx)
            .await
            .map_err(internal)?;
    }
    tx.commit().await.map_err(internal)?;
    audit::record(&a.db, &actor, "vendor.gateway.delete", &id, "").await;
    Ok(Code::NO_CONTENT)
}

pub async fn gateway_health(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Code> {
    auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let row: Option<(String, String)> =
        wvp_storage::db::query_as("SELECT vendor,lib_path FROM vendor_gateways WHERE id=?")
            .bind(&id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?;
    let Some((vendor, lib_path)) = row else {
        return Err(Code::NOT_FOUND);
    };
    let health = if let Some(sup) = a.vendor.supervisor_for(&id).await {
        sup.health().await
    } else {
        stopped_health(&vendor, &lib_path, "stopped", "")
    };
    let (isup_listen_addr, isup_devices, alarms) =
        if let Some((addr, srv)) = a.vendor.isup_for(&id).await {
            let mut al = srv.list_alarms().await;
            if al.len() > 50 {
                al = al.split_off(al.len() - 50);
            }
            (Some(addr.to_string()), srv.list_devices().await, al)
        } else {
            (None, Vec::new(), Vec::new())
        };
    Ok(Json(json!({
        "worker_health": health,
        "isup_listen_addr": isup_listen_addr,
        "isup_devices": isup_devices,
        "alarms": alarms,
    })))
}

pub async fn restart_gateway(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let row: Option<(String, String, String, String)> = wvp_storage::db::query_as(
        "SELECT vendor,listen_addr,ehome_key,lib_path FROM vendor_gateways WHERE id=?",
    )
    .bind(&id)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?;
    let Some((vendor, listen_addr, ehome_key, lib_path)) = row else {
        return Err(Code::NOT_FOUND);
    };
    let health = if let Some(sup) = a.vendor.supervisor_for(&id).await {
        sup.restart().await.map_err(|_| Code::BAD_GATEWAY)?;
        sup.health().await
    } else {
        a.vendor
            .start_runtime(&id, &vendor, &listen_addr, &ehome_key, &lib_path)
            .await
            .map_err(|_| Code::BAD_GATEWAY)?
            .0
    };
    audit::record(&a.db, &actor, "vendor.gateway.restart", &id, "").await;
    Ok(Json(json!({"worker_health": health})))
}

pub async fn crash_test_gateway(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let Some(sup) = a.vendor.supervisor_for(&id).await else {
        return Err(Code::NOT_FOUND);
    };
    let _ = sup.call("crash_test", json!({})).await;
    let pong = sup
        .call("ping", json!({}))
        .await
        .map_err(|_| Code::BAD_GATEWAY)?;
    let health = sup.health().await;
    audit::record(
        &a.db,
        &actor,
        "vendor.gateway.crash_test",
        &id,
        &format!("restart_count={}", health.restart_count),
    )
    .await;
    Ok(Json(json!({
        "isolated": true,
        "recovered": pong["status"] == "ok",
        "worker_health": health,
    })))
}

#[derive(Deserialize, Default)]
pub struct SyncInput {
    #[serde(default)]
    pub device_code: String,
    #[serde(default)]
    pub name: String,
}

async fn upsert_vendor_device(
    db: &wvp_storage::DbPool,
    gw_id: &str,
    device_code: &str,
    dev_name: &str,
    model: &str,
    channels: &[VendorChannelMeta],
) -> Result<Value, Code> {
    let existing: Option<(String, String)> = wvp_storage::db::query_as(
        "SELECT id,gb_device_id FROM vendor_devices WHERE gateway_id=? AND device_code=?",
    )
    .bind(gw_id)
    .bind(device_code)
    .fetch_optional(db)
    .await
    .map_err(internal)?;
    let (vdev_id, gb_dev_id) = match existing {
        Some(pair) => pair,
        None => {
            let vid = format!("vdev-{}", rand_hex16());
            let gb = virtual_gb_device_id(rand::random::<u64>());
            wvp_storage::db::query(
                "INSERT INTO devices(id,name,model,max_channels,source_type,network_zone) VALUES(?,?,?,?,'vendor','lan')",
            )
            .bind(&gb)
            .bind(dev_name)
            .bind(model)
            .bind(channels.len() as i64)
            .execute(db)
            .await
            .map_err(internal)?;
            wvp_storage::db::query(
                "INSERT INTO vendor_devices(id,gateway_id,device_code,name,model,gb_device_id,status,last_seen) VALUES(?,?,?,?,?,?,'online',?)",
            )
            .bind(&vid)
            .bind(gw_id)
            .bind(device_code)
            .bind(dev_name)
            .bind(model)
            .bind(&gb)
            .bind(now_epoch())
            .execute(db)
            .await
            .map_err(internal)?;
            (vid, gb)
        }
    };
    wvp_storage::db::query("UPDATE vendor_devices SET last_seen=?,status='online' WHERE id=?")
        .bind(now_epoch())
        .bind(&vdev_id)
        .execute(db)
        .await
        .map_err(internal)?;

    let mut ch_out = Vec::with_capacity(channels.len());
    for ch in channels {
        let existing_ch: Option<(String, String, String)> = wvp_storage::db::query_as(
            "SELECT id,channel_id,stream_id FROM vendor_channels WHERE vendor_device_id=? AND channel_no=?",
        )
        .bind(&vdev_id)
        .bind(i64::from(ch.channel_no))
        .fetch_optional(db)
        .await
        .map_err(internal)?;
        let st_str = if ch.online { "ON" } else { "OFF" };
        let (vc_id, ch_id, stream_id) = match existing_ch {
            Some((vid, cid, sid)) => {
                wvp_storage::db::query("UPDATE vendor_channels SET name=?,online=? WHERE id=?")
                    .bind(&ch.name)
                    .bind(if ch.online { 1i64 } else { 0i64 })
                    .bind(&vid)
                    .execute(db)
                    .await
                    .map_err(internal)?;
                wvp_storage::db::query("UPDATE channels SET name=?,status=? WHERE channel_id=?")
                    .bind(&ch.name)
                    .bind(st_str)
                    .bind(&cid)
                    .execute(db)
                    .await
                    .map_err(internal)?;
                (vid, cid, sid)
            }
            None => {
                let vid = rand_hex16();
                let cid = rand_hex32();
                let sid = format!("wvp_vendor_{vid}");
                let code = virtual_gb_channel_code(&gb_dev_id, ch.channel_no);
                wvp_storage::db::query(
                    "INSERT INTO channels(channel_id,device_id,code,name,parent,civil_code,business_group,source_type,status,revision) VALUES(?,?,?,?,?,'','','vendor',?,1)",
                )
                .bind(&cid)
                .bind(&gb_dev_id)
                .bind(&code)
                .bind(&ch.name)
                .bind(&gb_dev_id)
                .bind(st_str)
                .execute(db)
                .await
                .map_err(internal)?;
                wvp_storage::db::query(
                    "INSERT INTO vendor_channels(id,vendor_device_id,channel_id,channel_no,name,stream_id,online) VALUES(?,?,?,?,?,?,?)",
                )
                .bind(&vid)
                .bind(&vdev_id)
                .bind(&cid)
                .bind(i64::from(ch.channel_no))
                .bind(&ch.name)
                .bind(&sid)
                .bind(if ch.online { 1i64 } else { 0i64 })
                .execute(db)
                .await
                .map_err(internal)?;
                (vid, cid, sid)
            }
        };
        ch_out.push(json!({
            "id": vc_id,
            "channel_id": ch_id,
            "channel_no": ch.channel_no,
            "name": ch.name,
            "stream_id": stream_id,
            "online": ch.online,
        }));
    }
    Ok(json!({
        "id": vdev_id,
        "device_code": device_code,
        "name": dev_name,
        "model": model,
        "gb_device_id": gb_dev_id,
        "channels": ch_out,
    }))
}

pub async fn sync_gateway(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<SyncInput>>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let vendor: Option<String> =
        wvp_storage::db::query_scalar("SELECT vendor FROM vendor_gateways WHERE id=?")
            .bind(&id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?;
    let Some(vendor) = vendor else {
        return Err(Code::NOT_FOUND);
    };
    let input = body.map(|b| b.0).unwrap_or_default();
    let mut synced = Vec::new();

    if vendor == "hikvision_isup"
        && let Some((_, srv)) = a.vendor.isup_for(&id).await
    {
        for dev in srv.list_devices().await {
            let channels = if dev.channels.is_empty() {
                vec![VendorChannelMeta {
                    channel_no: 1,
                    name: format!("{} 通道 1", dev.device_code),
                    online: true,
                }]
            } else {
                dev.channels
            };
            synced.push(
                upsert_vendor_device(
                    &a.db,
                    &id,
                    &dev.device_code,
                    &dev.device_code,
                    &dev.model,
                    &channels,
                )
                .await?,
            );
        }
    }

    if synced.is_empty() {
        let code = if input.device_code.trim().is_empty() {
            match vendor.as_str() {
                "hikvision_isup" => "HK-ISUP-01",
                "hikvision_sdk" => "HK-NVR-01",
                _ => "DH-NVR-01",
            }
        } else {
            input.device_code.trim()
        };
        let Some(sup) = a.vendor.supervisor_for(&id).await else {
            return Err(Code::SERVICE_UNAVAILABLE);
        };
        let cat = sup
            .call("catalog", json!({"device_code": code}))
            .await
            .map_err(|_| Code::BAD_GATEWAY)?;
        let channels: Vec<VendorChannelMeta> = cat
            .get("channels")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let name = if input.name.trim().is_empty() {
            code.to_owned()
        } else {
            input.name.trim().to_owned()
        };
        synced.push(upsert_vendor_device(&a.db, &id, code, &name, &vendor, &channels).await?);
    }

    audit::record(
        &a.db,
        &actor,
        "vendor.gateway.sync",
        &id,
        &format!("devices={}", synced.len()),
    )
    .await;
    Ok(Json(json!({"devices": synced})))
}

#[derive(Deserialize, Default)]
pub struct VendorListQuery {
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
    axum::extract::Query(pq): axum::extract::Query<VendorListQuery>,
) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let (all_ch, allowed) = auth::allowed_channels_for_action(&a.db, &user, "device:list").await?;
    let rows = wvp_storage::db::query(
        "SELECT d.id,d.gateway_id,g.name AS gateway_name,g.vendor,d.device_code,d.name,d.model,d.gb_device_id,d.status,d.last_seen FROM vendor_devices d JOIN vendor_gateways g ON g.id=d.gateway_id ORDER BY d.id DESC",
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
        let vid: String = r.get("id");
        let ch_rows = wvp_storage::db::query(
            "SELECT id,channel_id,channel_no,name,stream_id,online FROM vendor_channels WHERE vendor_device_id=? ORDER BY channel_no ASC",
        )
        .bind(&vid)
        .fetch_all(&a.db)
        .await
        .map_err(internal)?;
        let mut channels = Vec::new();
        for cr in ch_rows {
            let ch_id: String = cr.get("channel_id");
            if !(all_ch || allowed.contains(&ch_id)) {
                continue;
            }
            channels.push(json!({
                "id": cr.get::<String, _>("id"),
                "channel_id": ch_id,
                "channel_no": cr.get::<i64, _>("channel_no"),
                "name": cr.get::<String, _>("name"),
                "stream_id": cr.get::<String, _>("stream_id"),
                "online": cr.get::<i64, _>("online") != 0,
            }));
        }
        if !all_ch && channels.is_empty() {
            continue;
        }
        let gateway_name: String = r.get("gateway_name");
        let vendor: String = r.get("vendor");
        let device_code: String = r.get("device_code");
        let name: String = r.get("name");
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
            && !device_code.to_ascii_lowercase().contains(&kw)
            && !gateway_name.to_ascii_lowercase().contains(&kw)
            && !vendor.to_ascii_lowercase().contains(&kw)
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
            "id": vid,
            "gateway_id": r.get::<String, _>("gateway_id"),
            "gateway_name": gateway_name,
            "vendor": vendor,
            "device_code": device_code,
            "name": name,
            "model": model,
            "gb_device_id": gb_device_id,
            "status": status,
            "last_seen": r.get::<Option<i64>, _>("last_seen"),
            "channels": channels,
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
pub struct PtzInput {
    pub cmd: String,
}

pub async fn ptz_control(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<PtzInput>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "ptz:control", &channel_id).await?;
    let row: Option<(String, String, String, i64)> = wvp_storage::db::query_as(
        "SELECT d.gateway_id,g.vendor,d.device_code,c.channel_no FROM vendor_channels c JOIN vendor_devices d ON d.id=c.vendor_device_id JOIN vendor_gateways g ON g.id=d.gateway_id WHERE c.channel_id=?",
    )
    .bind(&channel_id)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?;
    let Some((gw_id, vendor, device_code, channel_no)) = row else {
        return Err(Code::NOT_FOUND);
    };
    let via = if vendor == "hikvision_isup"
        && let Some((_, srv)) = a.vendor.isup_for(&gw_id).await
        && srv
            .send_ptz_control(&device_code, channel_no as u32, &p.cmd)
            .await
            .is_ok()
    {
        "isup_tcp"
    } else if let Some(sup) = a.vendor.supervisor_for(&gw_id).await {
        sup.call(
            "ptz",
            json!({"device_code": device_code, "channel_no": channel_no, "cmd": p.cmd}),
        )
        .await
        .map_err(|_| Code::BAD_REQUEST)?;
        "worker_ipc"
    } else {
        return Err(Code::SERVICE_UNAVAILABLE);
    };
    audit::record(&a.db, &actor, "vendor.ptz", &channel_id, &p.cmd).await;
    Ok(Json(json!({"ok": true, "via": via})))
}

pub async fn ai_ptz_move(a: &App, channel_id: &str, cmd: &str) -> Result<String, String> {
    let row: Option<(String, String, String, i64)> = wvp_storage::db::query_as(
        "SELECT d.gateway_id,g.vendor,d.device_code,c.channel_no FROM vendor_channels c JOIN vendor_devices d ON d.id=c.vendor_device_id JOIN vendor_gateways g ON g.id=d.gateway_id WHERE c.channel_id=?",
    )
    .bind(channel_id)
    .fetch_optional(&a.db)
    .await
    .map_err(|e| e.to_string())?;
    let Some((gw_id, vendor, device_code, channel_no)) = row else {
        return Err("vendor channel not found".into());
    };
    if vendor == "hikvision_isup"
        && let Some((_, srv)) = a.vendor.isup_for(&gw_id).await
        && srv
            .send_ptz_control(&device_code, channel_no as u32, cmd)
            .await
            .is_ok()
    {
        return Ok("isup_tcp".into());
    }
    if let Some(sup) = a.vendor.supervisor_for(&gw_id).await {
        sup.call(
            "ptz",
            json!({"device_code": device_code, "channel_no": channel_no, "cmd": cmd}),
        )
        .await?;
        return Ok("worker_ipc".into());
    }
    Err("vendor gateway offline".into())
}

#[derive(Deserialize)]
pub struct PlaybackInput {
    pub start_time: String,
    pub end_time: String,
}

pub async fn playback_start(
    State(a): State<App>,
    h: HeaderMap,
    Path(channel_id): Path<String>,
    Json(p): Json<PlaybackInput>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "live:play", &channel_id).await?;
    let row: Option<(String, String, String, i64)> = wvp_storage::db::query_as(
        "SELECT d.gateway_id,g.vendor,d.device_code,c.channel_no FROM vendor_channels c JOIN vendor_devices d ON d.id=c.vendor_device_id JOIN vendor_gateways g ON g.id=d.gateway_id WHERE c.channel_id=?",
    )
    .bind(&channel_id)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?;
    let Some((gw_id, vendor, device_code, channel_no)) = row else {
        return Err(Code::NOT_FOUND);
    };
    let (rtsp_url, via) = if vendor == "hikvision_isup"
        && let Some((_, srv)) = a.vendor.isup_for(&gw_id).await
        && srv
            .send_playback_start(&device_code, channel_no as u32, &p.start_time, &p.end_time)
            .await
            .is_ok()
    {
        (
            format!(
                "rtsp://127.0.0.1:554/isup/{device_code}/ch{channel_no}/playback?start={}&end={}",
                p.start_time.trim(),
                p.end_time.trim()
            ),
            "isup_tcp",
        )
    } else if let Some(sup) = a.vendor.supervisor_for(&gw_id).await {
        let res = sup
            .call(
                "playback_start",
                json!({
                    "device_code": device_code,
                    "channel_no": channel_no,
                    "start_time": p.start_time,
                    "end_time": p.end_time,
                }),
            )
            .await
            .map_err(|_| Code::BAD_REQUEST)?;
        (
            res["rtsp_url"].as_str().unwrap_or("").to_owned(),
            "worker_ipc",
        )
    } else {
        return Err(Code::SERVICE_UNAVAILABLE);
    };
    audit::record(&a.db, &actor, "vendor.playback", &channel_id, via).await;
    Ok(Json(json!({
        "rtsp_url": stream::redact_url(&rtsp_url),
        "via": via,
    })))
}
