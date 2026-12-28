//! Multi-instance signaling cluster coordination and cross-instance reverse signaling forwarding.

use crate::{App, Code, auth, internal};
use axum::{Json, extract::State, http::HeaderMap};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;

pub const CLUSTER_KEY_HEADER: &str = "x-wvp-cluster-key";

#[derive(Clone, Debug)]
pub struct ClusterConfig {
    pub instance_id: String,
    pub advertise_addr: String,
    pub cluster_key: Option<String>,
}

impl Default for ClusterConfig {
    fn default() -> Self {
        Self {
            instance_id: "node-local".into(),
            advertise_addr: "127.0.0.1:18080".into(),
            cluster_key: None,
        }
    }
}

impl ClusterConfig {
    pub fn from_env() -> Self {
        let instance_id = std::env::var("WVP_INSTANCE_ID")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("node-{:08x}", rand::random::<u32>()));
        let advertise_addr = std::env::var("WVP_ADVERTISE_ADDR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "127.0.0.1:18080".into());
        let cluster_key = std::env::var("WVP_CLUSTER_KEY")
            .ok()
            .filter(|s| s.len() >= 16);
        Self {
            instance_id,
            advertise_addr,
            cluster_key,
        }
    }
}

pub fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ForwardRequest {
    pub device_id: String,
    pub lease_epoch: i64,
    pub command: String,
    #[serde(default)]
    pub payload: Value,
}

fn verify_cluster_key(cfg: &ClusterConfig, headers: &HeaderMap) -> bool {
    let Some(expected) = cfg.cluster_key.as_deref() else {
        return false;
    };
    let Some(supplied) = headers
        .get(CLUSTER_KEY_HEADER)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    supplied.len() == expected.len() && bool::from(supplied.as_bytes().ct_eq(expected.as_bytes()))
}

fn shared_cluster_client() -> reqwest::Client {
    #[cfg(test)]
    {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    }
    #[cfg(not(test))]
    {
        static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
        CLIENT
            .get_or_init(|| {
                reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(5))
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .unwrap_or_else(|_| reqwest::Client::new())
            })
            .clone()
    }
}

/// Forward a reverse signaling command to whichever instance owns `device_id` right now.
/// If this instance owns the device with a matching `lease_epoch`, executes locally.
pub async fn dispatch_to_owner(
    a: &App,
    device_id: &str,
    command: &str,
    payload: Value,
) -> Result<Value, Code> {
    let now = now_epoch();
    let Some(lease) = wvp_storage::cluster::resolve_device_owner(&a.db, device_id, now)
        .await
        .map_err(internal)?
    else {
        return Err(Code::CONFLICT);
    };
    if lease.owner_instance == a.cluster.instance_id {
        return execute_local(a, device_id, lease.lease_epoch, command, &payload).await;
    }
    let Some(ref key) = a.cluster.cluster_key else {
        return Err(Code::SERVICE_UNAVAILABLE);
    };
    let target = format!("http://{}/internal/cluster/forward", lease.owner_addr);
    let client = shared_cluster_client();
    let req_body = ForwardRequest {
        device_id: device_id.to_owned(),
        lease_epoch: lease.lease_epoch,
        command: command.to_owned(),
        payload,
    };
    let resp = client
        .post(&target)
        .header(CLUSTER_KEY_HEADER, key)
        .json(&req_body)
        .send()
        .await
        .map_err(|_| Code::BAD_GATEWAY)?;
    if !resp.status().is_success() {
        return Err(Code::from_u16(resp.status().as_u16()).unwrap_or(Code::BAD_GATEWAY));
    }
    resp.json::<Value>().await.map_err(|_| Code::BAD_GATEWAY)
}

async fn execute_local(
    a: &App,
    device_id: &str,
    expected_epoch: i64,
    command: &str,
    payload: &Value,
) -> Result<Value, Code> {
    let now = now_epoch();
    let current = wvp_storage::cluster::resolve_device_owner(&a.db, device_id, now)
        .await
        .map_err(internal)?;
    let Some(lease) = current else {
        return Err(Code::CONFLICT);
    };
    if lease.owner_instance != a.cluster.instance_id || lease.lease_epoch != expected_epoch {
        return Err(Code::CONFLICT);
    }
    match command {
        "catalog_sync" => {
            let queued = a.presence.write().await.request_sync(device_id);
            Ok(json!({
                "handled_by": a.cluster.instance_id,
                "lease_epoch": lease.lease_epoch,
                "stream_gen": lease.stream_gen,
                "queued": queued,
            }))
        }
        "device_info" => {
            let queued = a.presence.write().await.request_info(device_id);
            Ok(json!({
                "handled_by": a.cluster.instance_id,
                "lease_epoch": lease.lease_epoch,
                "stream_gen": lease.stream_gen,
                "queued": queued,
            }))
        }
        "status_update" => {
            let st = payload["status"].as_str().unwrap_or("ON");
            let reason = payload["reason"].as_str().unwrap_or("");
            let updated = wvp_storage::cluster::fenced_update_device_status(
                &a.db,
                device_id,
                expected_epoch,
                st,
                reason,
            )
            .await
            .map_err(internal)?;
            if !updated {
                return Err(Code::CONFLICT);
            }
            Ok(json!({
                "handled_by": a.cluster.instance_id,
                "lease_epoch": expected_epoch,
                "updated": true,
            }))
        }
        _ => Err(Code::BAD_REQUEST),
    }
}

pub async fn forward_handler(
    State(a): State<App>,
    headers: HeaderMap,
    Json(req): Json<ForwardRequest>,
) -> Result<Json<Value>, Code> {
    if !verify_cluster_key(&a.cluster, &headers) {
        return Err(Code::FORBIDDEN);
    }
    execute_local(
        &a,
        &req.device_id,
        req.lease_epoch,
        &req.command,
        &req.payload,
    )
    .await
    .map(Json)
}

pub async fn list_leases(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "device:list", "*").await?;
    let leases = wvp_storage::cluster::list_active_leases(&a.db, now_epoch())
        .await
        .map_err(internal)?;
    Ok(Json(json!({
        "instance_id": a.cluster.instance_id,
        "advertise_addr": a.cluster.advertise_addr,
        "leases": leases,
    })))
}

#[derive(Deserialize)]
pub struct DispatchInput {
    device_id: String,
    command: String,
    #[serde(default)]
    payload: Value,
}

pub async fn dispatch_route(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<DispatchInput>,
) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "device:add", &p.device_id).await?;
    dispatch_to_owner(&a, &p.device_id, &p.command, p.payload)
        .await
        .map(Json)
}
