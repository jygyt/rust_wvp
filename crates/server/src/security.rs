//! GB 35114 Class-A GM/T certificate authority, mutual authentication challenge/verify,
//! VKEK key negotiation, device-level GB 35114/SGCC-B toggles, and SGCC B-interface sync.

use crate::{App, Code, audit, auth, internal};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;
use wvp_adapter_gb35114::{
    crypto::{hex_decode, probe_hsm_provider},
    gb35114::{
        AuthProof, GmCert, generate_nonce_hex, issue_device_cert, issue_root_ca, issue_vkek,
        verify_and_countersign,
    },
    sgcc_b::{build_resource_ack_xml, parse_resource_push_xml},
};

async fn active_platform_id(a: &App) -> String {
    if let Some(pid) = a.presence.read().await.active_platform_id() {
        return pid.to_owned();
    }
    a.settings.platform_id().await
}

#[derive(Default, Clone)]
pub struct SecurityState(Arc<Mutex<HashMap<String, (String, i64)>>>);

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn rand_id(prefix: &str) -> String {
    format!("{prefix}-{:016x}", rand::random::<u64>())
}

async fn load_cert_with_priv(
    db: &wvp_storage::DbPool,
    role: &str,
) -> Result<Option<(GmCert, String)>, Code> {
    let row: Option<(String, String)> = wvp_storage::db::query_as(
        "SELECT cert_json,priv_hex FROM gm_certificates WHERE role=? AND status='active' ORDER BY created DESC, id DESC LIMIT 1",
    )
    .bind(role)
    .fetch_optional(db)
    .await
    .map_err(internal)?;
    let Some((json_str, priv_hex)) = row else {
        return Ok(None);
    };
    let cert: GmCert = serde_json::from_str(&json_str).map_err(internal)?;
    Ok(Some((cert, priv_hex)))
}

pub async fn status(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let rows = wvp_storage::db::query(
        "SELECT id,role,device_id,subject,issuer,serial,pub_hex,is_ca,not_before,not_after,status,created FROM gm_certificates ORDER BY created DESC, id DESC",
    )
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let now = now_epoch();
    let mut root_ca = Value::Null;
    let mut platform_cert = Value::Null;
    let mut device_certs = Vec::new();
    for r in rows {
        let role: String = r.get("role");
        let not_before: i64 = r.get("not_before");
        let not_after: i64 = r.get("not_after");
        let valid_now = now >= not_before && now <= not_after;
        let obj = json!({
            "id": r.get::<String, _>("id"),
            "role": role,
            "device_id": r.get::<String, _>("device_id"),
            "subject": r.get::<String, _>("subject"),
            "issuer": r.get::<String, _>("issuer"),
            "serial": r.get::<String, _>("serial"),
            "pub_hex": r.get::<String, _>("pub_hex"),
            "is_ca": r.get::<i64, _>("is_ca") != 0,
            "not_before": not_before,
            "not_after": not_after,
            "valid_now": valid_now,
            "status": r.get::<String, _>("status"),
            "created": r.get::<String, _>("created"),
        });
        match role.as_str() {
            "root_ca" if root_ca.is_null() => root_ca = obj,
            "platform" if platform_cert.is_null() => platform_cert = obj,
            "device" => device_certs.push(obj),
            _ => {}
        }
    }
    let vkek_count: i64 = wvp_storage::db::query_scalar("SELECT COUNT(*) FROM gm_vkek_keys")
        .fetch_one(&a.db)
        .await
        .unwrap_or(0);
    let sgcc_count: i64 = wvp_storage::db::query_scalar("SELECT COUNT(*) FROM sgcc_b_resources")
        .fetch_one(&a.db)
        .await
        .unwrap_or(0);
    let hsm_path = std::env::var("WVP_GM_HSM_LIB").unwrap_or_default();
    let provider = probe_hsm_provider(&hsm_path);
    Ok(Json(json!({
        "provider": provider,
        "root_ca": root_ca,
        "platform_cert": platform_cert,
        "device_certs": device_certs,
        "vkek_count": vkek_count,
        "sgcc_resource_count": sgcc_count,
    })))
}

#[derive(Deserialize, Default)]
pub struct InitCaInput {
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub ttl_days: Option<i64>,
}

pub async fn init_ca(
    State(a): State<App>,
    h: HeaderMap,
    body: Option<Json<InitCaInput>>,
) -> Result<(Code, Json<Value>), Code> {
    let actor = auth::authorize(&a, &h, "user:manage", "*").await?;
    let input = body.map(|b| b.0).unwrap_or_default();
    let subject = if input.subject.trim().is_empty() {
        "CN=Rust-WVP-SM2-Root-CA"
    } else {
        input.subject.trim()
    };
    let ttl_secs = input.ttl_days.unwrap_or(3650).clamp(1, 7300) * 86400;
    let now = now_epoch();
    let platform_id = active_platform_id(&a).await;
    let (ca, ca_kp) = issue_root_ca(subject, now - 60, ttl_secs).map_err(internal)?;
    let (srv, srv_kp) = issue_device_cert(
        &ca,
        &ca_kp.priv_hex,
        &platform_id,
        "CN=Rust-WVP-GB35114-Platform",
        false,
        now - 60,
        365 * 86400,
    )
    .map_err(internal)?;
    let ca_json = serde_json::to_string(&ca).map_err(internal)?;
    let srv_json = serde_json::to_string(&srv).map_err(internal)?;

    let mut tx = a.db.begin().await.map_err(internal)?;
    wvp_storage::db::query("UPDATE gm_certificates SET status='revoked' WHERE role IN ('root_ca','platform') AND status='active'")
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    wvp_storage::db::query(
        "INSERT INTO gm_certificates(id,role,device_id,subject,issuer,serial,pub_hex,priv_hex,cert_json,is_ca,not_before,not_after,status) VALUES(?,?,?,?,?,?,?,?,?,1,?,?,'active')",
    )
    .bind(rand_id("ca"))
    .bind("root_ca")
    .bind(&ca.device_id)
    .bind(&ca.subject)
    .bind(&ca.issuer)
    .bind(&ca.serial)
    .bind(&ca.pub_hex)
    .bind(&ca_kp.priv_hex)
    .bind(&ca_json)
    .bind(ca.not_before)
    .bind(ca.not_after)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    wvp_storage::db::query(
        "INSERT INTO gm_certificates(id,role,device_id,subject,issuer,serial,pub_hex,priv_hex,cert_json,is_ca,not_before,not_after,status) VALUES(?,?,?,?,?,?,?,?,?,0,?,?,'active')",
    )
    .bind(rand_id("plat"))
    .bind("platform")
    .bind(&srv.device_id)
    .bind(&srv.subject)
    .bind(&srv.issuer)
    .bind(&srv.serial)
    .bind(&srv.pub_hex)
    .bind(&srv_kp.priv_hex)
    .bind(&srv_json)
    .bind(srv.not_before)
    .bind(srv.not_after)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    audit::record(&a.db, &actor, "security.ca.init", subject, &ca.serial).await;
    Ok((
        Code::CREATED,
        Json(json!({
            "root_ca": ca,
            "platform_cert": srv,
        })),
    ))
}

#[derive(Deserialize)]
pub struct IssueCertInput {
    pub device_id: String,
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub ttl_secs: Option<i64>,
    #[serde(default)]
    pub not_before_offset: Option<i64>,
}

pub async fn issue_cert(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<IssueCertInput>,
) -> Result<(Code, Json<Value>), Code> {
    let actor = auth::authorize(&a, &h, "user:manage", "*").await?;
    let dev_id = p.device_id.trim();
    if dev_id.is_empty() || dev_id.len() > 64 {
        return Err(Code::BAD_REQUEST);
    }
    let Some((ca, ca_priv)) = load_cert_with_priv(&a.db, "root_ca").await? else {
        return Err(Code::CONFLICT);
    };
    let subject = if p.subject.trim().is_empty() {
        format!("CN={dev_id}")
    } else {
        p.subject.trim().to_owned()
    };
    let now = now_epoch();
    let nb = now + p.not_before_offset.unwrap_or(-60);
    let ttl = p.ttl_secs.unwrap_or(86400 * 365).clamp(60, 86400 * 3650);
    let (cert, dev_kp) = issue_device_cert(&ca, &ca_priv, dev_id, &subject, false, nb, ttl)
        .map_err(internal)?;
    let cert_json = serde_json::to_string(&cert).map_err(internal)?;
    let id = rand_id("dcert");
    wvp_storage::db::query(
        "INSERT INTO gm_certificates(id,role,device_id,subject,issuer,serial,pub_hex,priv_hex,cert_json,is_ca,not_before,not_after,status) VALUES(?,?,?,?,?,?,?,?,?,0,?,?,'active')",
    )
    .bind(&id)
    .bind("device")
    .bind(&cert.device_id)
    .bind(&cert.subject)
    .bind(&cert.issuer)
    .bind(&cert.serial)
    .bind(&cert.pub_hex)
    .bind(&dev_kp.priv_hex)
    .bind(&cert_json)
    .bind(cert.not_before)
    .bind(cert.not_after)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(&a.db, &actor, "security.cert.issue", dev_id, &cert.serial).await;
    Ok((
        Code::CREATED,
        Json(json!({
            "id": id,
            "cert": cert,
            // Returned only once at issuance so operators/simulators can provision the device.
            "device_priv_hex": dev_kp.priv_hex,
        })),
    ))
}

#[derive(Deserialize)]
pub struct DeviceSecurityConfig {
    #[serde(default)]
    pub gb35114_enabled: Option<bool>,
    #[serde(default)]
    pub sgcc_b_enabled: Option<bool>,
}

pub async fn update_device_security(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<DeviceSecurityConfig>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "device:add", &id).await?;
    let row: Option<(i64, i64)> =
        wvp_storage::db::query_as("SELECT gb35114_enabled,sgcc_b_enabled FROM devices WHERE id=?")
            .bind(&id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?;
    let Some((cur_gb, cur_sg)) = row else {
        return Err(Code::NOT_FOUND);
    };
    let gb = p.gb35114_enabled.map(i64::from).unwrap_or(cur_gb);
    let sg = p.sgcc_b_enabled.map(i64::from).unwrap_or(cur_sg);
    wvp_storage::db::query("UPDATE devices SET gb35114_enabled=?,sgcc_b_enabled=? WHERE id=?")
        .bind(gb)
        .bind(sg)
        .bind(&id)
        .execute(&a.db)
        .await
        .map_err(internal)?;
    audit::record(
        &a.db,
        &actor,
        "security.device.config",
        &id,
        &format!("gb35114={gb} sgcc_b={sg}"),
    )
    .await;
    Ok(Json(json!({
        "id": id,
        "gb35114_enabled": gb != 0,
        "sgcc_b_enabled": sg != 0,
    })))
}

#[derive(Deserialize)]
pub struct ChallengeInput {
    pub device_id: String,
}

pub async fn gb35114_challenge(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<ChallengeInput>,
) -> Result<Json<Value>, Code> {
    auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let dev_id = p.device_id.trim();
    if dev_id.is_empty() {
        return Err(Code::BAD_REQUEST);
    }
    let random1 = generate_nonce_hex();
    let expires = now_epoch() + 120;
    a.security
        .0
        .lock()
        .await
        .insert(dev_id.to_owned(), (random1.clone(), expires));
    let platform_id = active_platform_id(&a).await;
    Ok(Json(json!({
        "device_id": dev_id,
        "server_id": platform_id,
        "algorithm": "SM2",
        "random1": random1,
        "expires_at": expires,
    })))
}

pub async fn gb35114_verify(
    State(a): State<App>,
    h: HeaderMap,
    Json(proof): Json<AuthProof>,
) -> Result<Json<Value>, Code> {
    let actor = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let Some((ca, _)) = load_cert_with_priv(&a.db, "root_ca").await? else {
        return Err(Code::CONFLICT);
    };
    let Some((srv_cert, srv_priv)) = load_cert_with_priv(&a.db, "platform").await? else {
        return Err(Code::CONFLICT);
    };
    let now = now_epoch();
    let challenge = a.security.0.lock().await.remove(&proof.device_id);
    let Some((expected_r1, exp)) = challenge else {
        return Err(Code::UNAUTHORIZED);
    };
    if now > exp {
        return Err(Code::UNAUTHORIZED);
    }
    let platform_id = active_platform_id(&a).await;
    let reply = verify_and_countersign(
        &ca,
        &platform_id,
        &srv_cert,
        &srv_priv,
        &proof,
        &expected_r1,
        now,
    )
    .map_err(|e| {
        eprintln!("GB35114 auth rejected for {}: {e}", proof.device_id);
        Code::UNAUTHORIZED
    })?;
    audit::record(
        &a.db,
        &actor,
        "security.gb35114.verify",
        &proof.device_id,
        "ok",
    )
    .await;
    Ok(Json(json!({
        "authenticated": true,
        "reply": reply,
    })))
}

#[derive(Deserialize)]
pub struct VkekInput {
    pub device_id: String,
    pub channel_id: String,
    #[serde(default)]
    pub kek_hex: String,
}

pub async fn negotiate_vkek(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<VkekInput>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let Some((_, srv_priv)) = load_cert_with_priv(&a.db, "platform").await? else {
        return Err(Code::CONFLICT);
    };
    let kek: [u8; 16] = if p.kek_hex.trim().is_empty() {
        rand::random::<[u8; 16]>()
    } else {
        hex_decode(&p.kek_hex)
            .map_err(|_| Code::BAD_REQUEST)?
            .try_into()
            .map_err(|_| Code::BAD_REQUEST)?
    };
    let prev_ver: i64 = wvp_storage::db::query_scalar(
        "SELECT COALESCE(MAX(key_version), 0) FROM gm_vkek_keys WHERE device_id=? AND channel_id=?",
    )
    .bind(p.device_id.trim())
    .bind(p.channel_id.trim())
    .fetch_one(&a.db)
    .await
    .unwrap_or(0);
    let next_ver = (prev_ver + 1) as u32;
    let expires_at = now_epoch() + 86400;
    let (env, _) = issue_vkek(
        p.device_id.trim(),
        p.channel_id.trim(),
        next_ver,
        &kek,
        &srv_priv,
        expires_at,
    )
    .map_err(internal)?;
    let id = rand_id("vkek");
    wvp_storage::db::query(
        "INSERT INTO gm_vkek_keys(id,device_id,channel_id,key_version,iv_hex,wrapped_hex,sig_hex,expires_at) VALUES(?,?,?,?,?,?,?,?)",
    )
    .bind(&id)
    .bind(&env.device_id)
    .bind(&env.channel_id)
    .bind(i64::from(env.key_version))
    .bind(&env.iv_hex)
    .bind(&env.wrapped_hex)
    .bind(&env.sig_hex)
    .bind(env.expires_at)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(
        &a.db,
        &actor,
        "security.vkek.negotiate",
        &env.device_id,
        &format!("channel={} v{}", env.channel_id, env.key_version),
    )
    .await;
    Ok(Json(json!({
        "id": id,
        "envelope": env,
    })))
}

#[derive(Deserialize)]
pub struct SgccSyncInput {
    pub xml: String,
    #[serde(default)]
    pub device_id: String,
}

pub async fn sgcc_b_sync(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<SgccSyncInput>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let items = parse_resource_push_xml(&p.xml).map_err(|_| Code::BAD_REQUEST)?;
    for it in &items {
        let id = rand_id("sgcc");
        wvp_storage::db::query(
            "INSERT INTO sgcc_b_resources(id,res_code,parent_code,res_name,res_type,status,device_id) VALUES(?,?,?,?,?,?,?) ON CONFLICT(res_code) DO UPDATE SET parent_code=excluded.parent_code,res_name=excluded.res_name,res_type=excluded.res_type,status=excluded.status,device_id=excluded.device_id,updated=CURRENT_TIMESTAMP",
        )
        .bind(&id)
        .bind(&it.res_code)
        .bind(&it.parent_code)
        .bind(&it.res_name)
        .bind(&it.res_type)
        .bind(&it.status)
        .bind(p.device_id.trim())
        .execute(&a.db)
        .await
        .map_err(internal)?;
    }
    audit::record(
        &a.db,
        &actor,
        "security.sgcc_b.sync",
        p.device_id.trim(),
        &format!("count={}", items.len()),
    )
    .await;
    Ok(Json(json!({
        "count": items.len(),
        "ack_xml": build_resource_ack_xml(items.len(), true),
        "resources": items,
    })))
}

pub async fn sgcc_b_resources(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let rows = wvp_storage::db::query(
        "SELECT id,res_code,parent_code,res_name,res_type,status,device_id,updated FROM sgcc_b_resources ORDER BY res_code ASC",
    )
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    Ok(Json(Value::Array(
        rows.into_iter()
            .map(|r| {
                json!({
                    "id": r.get::<String, _>("id"),
                    "res_code": r.get::<String, _>("res_code"),
                    "parent_code": r.get::<String, _>("parent_code"),
                    "res_name": r.get::<String, _>("res_name"),
                    "res_type": r.get::<String, _>("res_type"),
                    "status": r.get::<String, _>("status"),
                    "device_id": r.get::<String, _>("device_id"),
                    "updated": r.get::<String, _>("updated"),
                })
            })
            .collect(),
    )))
}
