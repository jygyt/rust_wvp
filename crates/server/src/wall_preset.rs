//! Per-account persistent live-wall presets with strict RBAC re-verification on restore.
use crate::{App, Code, audit, auth, internal};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

fn valid_layout(n: i64) -> bool {
    matches!(n, 1 | 4 | 9 | 16)
}

fn valid_profile_policy(s: &str) -> bool {
    matches!(s, "auto" | "main" | "sub")
}

fn valid_proto(s: &str) -> bool {
    matches!(s, "rtc" | "flv" | "ts" | "hls")
}

pub async fn list(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "live:play").await?;
    let rows = wvp_storage::db::query(
        "SELECT id,name,layout,profile_policy,proto,slots_json,created,updated FROM wall_presets WHERE username=? ORDER BY updated DESC, id DESC",
    )
    .bind(&user)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let slots_raw: String = r.get("slots_json");
            let slots: HashMap<String, String> =
                serde_json::from_str(&slots_raw).unwrap_or_default();
            json!({
                "id": r.get::<String, _>("id"),
                "name": r.get::<String, _>("name"),
                "layout": r.get::<i64, _>("layout"),
                "profile_policy": r.get::<String, _>("profile_policy"),
                "proto": r.get::<String, _>("proto"),
                "slot_count": slots.len(),
                "slots": slots,
                "created": r.get::<String, _>("created"),
                "updated": r.get::<String, _>("updated"),
            })
        })
        .collect();
    Ok(Json(Value::Array(items)))
}

#[derive(Deserialize)]
pub struct SavePresetInput {
    name: String,
    #[serde(default = "default_layout")]
    layout: i64,
    #[serde(default = "default_policy")]
    profile_policy: String,
    #[serde(default = "default_proto")]
    proto: String,
    #[serde(default)]
    slots: HashMap<String, String>,
}

fn default_layout() -> i64 {
    4
}
fn default_policy() -> String {
    "auto".into()
}
fn default_proto() -> String {
    "flv".into()
}

pub async fn save(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<SavePresetInput>,
) -> Result<(Code, Json<Value>), Code> {
    let user = auth::has_any_role_with_action(&a, &h, "live:play").await?;
    let name = p.name.trim();
    let name_len = name.chars().count();
    if !(1..=48).contains(&name_len)
        || name.chars().any(char::is_control)
        || !valid_layout(p.layout)
        || !valid_profile_policy(p.profile_policy.trim())
        || !valid_proto(p.proto.trim())
    {
        return Err(Code::BAD_REQUEST);
    }

    let mut clean_slots: BTreeMap<String, String> = BTreeMap::new();
    for (slot_key, ch_id) in &p.slots {
        let Ok(idx) = slot_key.parse::<i64>() else {
            return Err(Code::BAD_REQUEST);
        };
        if idx < 0 || idx >= p.layout {
            continue;
        }
        let cid = ch_id.trim();
        if cid.is_empty() {
            continue;
        }
        // Verify caller has same-role live:play permission on every channel saved into the preset.
        auth::authorize(&a, &h, "live:play", cid).await?;
        let exists: bool =
            wvp_storage::db::query_scalar("SELECT EXISTS(SELECT 1 FROM channels WHERE channel_id=?)")
                .bind(cid)
                .fetch_one(&a.db)
                .await
                .map_err(internal)?;
        if !exists {
            return Err(Code::NOT_FOUND);
        }
        clean_slots.insert(idx.to_string(), cid.to_owned());
    }

    let slots_json = serde_json::to_string(&clean_slots).map_err(internal)?;
    let existing_id: Option<String> =
        wvp_storage::db::query_scalar("SELECT id FROM wall_presets WHERE username=? AND name=?")
            .bind(&user)
            .bind(name)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?;
    let id = existing_id.unwrap_or_else(|| format!("{:016x}", rand::random::<u64>()));

    wvp_storage::db::query(
        "INSERT INTO wall_presets(id,username,name,layout,profile_policy,proto,slots_json) VALUES(?,?,?,?,?,?,?) ON CONFLICT(username,name) DO UPDATE SET layout=excluded.layout,profile_policy=excluded.profile_policy,proto=excluded.proto,slots_json=excluded.slots_json,updated=CURRENT_TIMESTAMP",
    )
    .bind(&id)
    .bind(&user)
    .bind(name)
    .bind(p.layout)
    .bind(p.profile_policy.trim())
    .bind(p.proto.trim())
    .bind(&slots_json)
    .execute(&a.db)
    .await
    .map_err(internal)?;

    audit::record(
        &a.db,
        &user,
        "wall.preset.save",
        name,
        &format!("layout={} slots={}", p.layout, clean_slots.len()),
    )
    .await;

    Ok((
        Code::CREATED,
        Json(json!({
            "id": id,
            "name": name,
            "layout": p.layout,
            "profile_policy": p.profile_policy.trim(),
            "proto": p.proto.trim(),
            "slots": clean_slots,
            "slot_count": clean_slots.len(),
        })),
    ))
}

pub async fn delete(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Code, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "live:play").await?;
    let row: Option<String> =
        wvp_storage::db::query_scalar("SELECT name FROM wall_presets WHERE id=? AND username=?")
            .bind(&id)
            .bind(&user)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?;
    let Some(name) = row else {
        return Err(Code::NOT_FOUND);
    };
    wvp_storage::db::query("DELETE FROM wall_presets WHERE id=? AND username=?")
        .bind(&id)
        .bind(&user)
        .execute(&a.db)
        .await
        .map_err(internal)?;
    audit::record(&a.db, &user, "wall.preset.delete", &name, &id).await;
    Ok(Code::NO_CONTENT)
}

pub async fn restore(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "live:play").await?;
    let row = wvp_storage::db::query(
        "SELECT id,name,layout,profile_policy,proto,slots_json FROM wall_presets WHERE id=? AND username=?",
    )
    .bind(&id)
    .bind(&user)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?;
    let Some(r) = row else {
        return Err(Code::NOT_FOUND);
    };

    let name: String = r.get("name");
    let layout: i64 = r.get("layout");
    let profile_policy: String = r.get("profile_policy");
    let proto: String = r.get("proto");
    let slots_raw: String = r.get("slots_json");
    let saved_slots: BTreeMap<String, String> =
        serde_json::from_str(&slots_raw).unwrap_or_default();

    let mut restored: BTreeMap<String, String> = BTreeMap::new();
    let mut denied: Vec<Value> = Vec::new();
    let mut missing: Vec<Value> = Vec::new();

    for (slot_key, ch_id) in saved_slots {
        let Ok(slot_idx) = slot_key.parse::<i64>() else {
            continue;
        };
        if slot_idx < 0 || slot_idx >= layout {
            continue;
        }
        let exists: bool =
            wvp_storage::db::query_scalar("SELECT EXISTS(SELECT 1 FROM channels WHERE channel_id=?)")
                .bind(&ch_id)
                .fetch_one(&a.db)
                .await
                .map_err(internal)?;
        if !exists {
            missing.push(json!({"slot": slot_idx, "channel_id": ch_id}));
            continue;
        }
        // Re-verify same-role live:play permission at restore time!
        if auth::authorize(&a, &h, "live:play", &ch_id).await.is_err() {
            denied.push(json!({
                "slot": slot_idx,
                "channel_id": ch_id,
                "reason": "permission_revoked",
            }));
            continue;
        }
        restored.insert(slot_idx.to_string(), ch_id);
    }

    audit::record(
        &a.db,
        &user,
        "wall.preset.restore",
        &name,
        &format!(
            "restored={} denied={} missing={}",
            restored.len(),
            denied.len(),
            missing.len()
        ),
    )
    .await;

    Ok(Json(json!({
        "id": id,
        "name": name,
        "layout": layout,
        "profile_policy": profile_policy,
        "proto": proto,
        "restored": restored,
        "denied": denied,
        "missing": missing,
    })))
}
