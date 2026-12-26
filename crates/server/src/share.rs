use crate::{App, Code, audit, auth, internal, live::Profile};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use wvp_storage::DbPool;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn parse_profile(s: &str) -> Profile {
    if s == "sub" {
        Profile::Sub
    } else {
        Profile::Main
    }
}

fn owner_for(share_id: &str) -> String {
    format!("share:{share_id}")
}

#[derive(Deserialize)]
pub struct CreateShare {
    channel_id: String,
    #[serde(default)]
    profile: Profile,
    #[serde(default)]
    label: String,
    #[serde(default)]
    ttl_secs: Option<u64>,
}

pub async fn create(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<CreateShare>,
) -> Result<(Code, Json<Value>), Code> {
    let actor = auth::authorize(&a, &h, "live:play", &p.channel_id).await?;
    let ttl = p.ttl_secs.unwrap_or(3600);
    if !(60..=604_800).contains(&ttl) || p.label.chars().count() > 80 {
        return Err(Code::BAD_REQUEST);
    }
    let exists: bool =
        wvp_storage::db::query_scalar("SELECT EXISTS(SELECT 1 FROM channels WHERE channel_id=?)")
            .bind(&p.channel_id)
            .fetch_one(&a.db)
            .await
            .map_err(internal)?;
    if !exists {
        return Err(Code::NOT_FOUND);
    }
    let id = format!("{:016x}", rand::random::<u64>());
    let secret = format!("{:032x}", rand::random::<u128>());
    let expires_at = now_epoch().saturating_add(ttl as i64);
    wvp_storage::db::query(
        "INSERT INTO share_tokens(id,token,channel_id,profile,label,created_by,expires_at,revoked) VALUES(?,?,?,?,?,?,?,0)",
    )
    .bind(&id)
    .bind(&secret)
    .bind(&p.channel_id)
    .bind(p.profile.as_str())
    .bind(p.label.trim())
    .bind(&actor)
    .bind(expires_at)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(
        &a.db,
        &actor,
        "share.create",
        &p.channel_id,
        &format!("id={id} profile={} ttl={ttl}s", p.profile.as_str()),
    )
    .await;
    Ok((
        Code::CREATED,
        Json(json!({
            "id": id,
            "token": secret,
            "channel_id": p.channel_id,
            "profile": p.profile.as_str(),
            "label": p.label.trim(),
            "expires_at": expires_at,
            "url": format!("/?share={secret}"),
        })),
    ))
}

pub async fn list(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "live:play").await?;
    let is_mgr = auth::authorize(&a, &h, "user:manage", "*").await.is_ok();
    let (all_ch, allowed_ch) =
        auth::allowed_channels_for_action(&a.db, &user, "live:play").await?;
    let rows = wvp_storage::db::query(
        "SELECT s.id,s.channel_id,c.name AS channel_name,s.profile,s.label,s.created_by,s.expires_at,s.revoked,s.created FROM share_tokens s LEFT JOIN channels c ON c.channel_id=s.channel_id ORDER BY s.created DESC, s.id DESC LIMIT 200",
    )
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let now = now_epoch();
    let mut out = Vec::new();
    for r in rows {
        let ch: String = r.get("channel_id");
        let creator: String = r.get("created_by");
        if !is_mgr && creator != user && !(all_ch || allowed_ch.contains(&ch)) {
            continue;
        }
        let id: String = r.get("id");
        let expires_at: i64 = r.get("expires_at");
        let revoked: i64 = r.get("revoked");
        let active_viewers = a.live.count_viewers_by_owner(&owner_for(&id)).await;
        out.push(json!({
            "id": id,
            "channel_id": ch,
            "channel_name": r.get::<Option<String>, _>("channel_name").unwrap_or_default(),
            "profile": r.get::<String, _>("profile"),
            "label": r.get::<String, _>("label"),
            "created_by": creator,
            "expires_at": expires_at,
            "revoked": revoked != 0,
            "expired": expires_at <= now,
            "active_viewers": active_viewers,
            "created": r.get::<String, _>("created"),
        }));
    }
    Ok(Json(Value::Array(out)))
}

pub async fn revoke(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Code, Code> {
    let caller = auth::account(&a, &h).await?;
    let row: Option<(String, String)> =
        wvp_storage::db::query_as("SELECT channel_id,created_by FROM share_tokens WHERE id=?")
            .bind(&id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?;
    let Some((channel_id, created_by)) = row else {
        return Err(Code::NOT_FOUND);
    };
    let can = (created_by == caller && auth::authorize(&a, &h, "live:play", &channel_id).await.is_ok())
        || auth::authorize(&a, &h, "user:manage", "*").await.is_ok()
        || auth::authorize(&a, &h, "device:add", &channel_id).await.is_ok();
    if !can {
        return Err(Code::FORBIDDEN);
    }
    wvp_storage::db::query("UPDATE share_tokens SET revoked=1 WHERE id=?")
        .bind(&id)
        .execute(&a.db)
        .await
        .map_err(internal)?;
    a.live.logout(&owner_for(&id)).await;
    audit::record(&a.db, &caller, "share.revoke", &id, &channel_id).await;
    Ok(Code::NO_CONTENT)
}

struct ActiveShare {
    id: String,
    channel_id: String,
    channel_name: String,
    profile: Profile,
    label: String,
    expires_at: i64,
}

async fn lookup_active(db: &DbPool, share_token: &str) -> Result<ActiveShare, Code> {
    if share_token.len() != 32 || !share_token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Code::UNAUTHORIZED);
    }
    let row = wvp_storage::db::query(
        "SELECT s.id,s.channel_id,c.name AS channel_name,s.profile,s.label,s.expires_at,s.revoked FROM share_tokens s JOIN channels c ON c.channel_id=s.channel_id WHERE s.token=?",
    )
    .bind(share_token)
    .fetch_optional(db)
    .await
    .map_err(internal)?
    .ok_or(Code::UNAUTHORIZED)?;
    let revoked: i64 = row.get("revoked");
    let expires_at: i64 = row.get("expires_at");
    if revoked != 0 || expires_at <= now_epoch() {
        return Err(Code::UNAUTHORIZED);
    }
    Ok(ActiveShare {
        id: row.get("id"),
        channel_id: row.get("channel_id"),
        channel_name: row.get("channel_name"),
        profile: parse_profile(&row.get::<String, _>("profile")),
        label: row.get("label"),
        expires_at,
    })
}

#[derive(Deserialize)]
pub struct PublicStart {
    token: String,
}

pub async fn public_start(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<PublicStart>,
) -> Result<Json<Value>, Code> {
    a.public_limiter
        .check(&auth::client_ip_from_headers(&h))
        .await?;
    let share = lookup_active(&a.db, &p.token).await?;
    let owner = owner_for(&share.id);
    let lease = a
        .live
        .start_any_for_owner(
            &a,
            &share.channel_id,
            share.profile,
            &owner,
            &owner,
        )
        .await?;
    Ok(Json(json!({
        "lease": lease,
        "channel_id": share.channel_id,
        "channel_name": share.channel_name,
        "profile": share.profile.as_str(),
        "label": share.label,
        "expires_at": share.expires_at,
    })))
}

#[derive(Deserialize)]
pub struct PublicLease {
    token: String,
    lease: String,
}

pub async fn public_renew(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<PublicLease>,
) -> Result<Json<Value>, Code> {
    a.public_limiter
        .check(&auth::client_ip_from_headers(&h))
        .await?;
    let share = lookup_active(&a.db, &p.token).await?;
    let owner = owner_for(&share.id);
    let res = a
        .live
        .renew_for_owner(&share.channel_id, &p.lease, &owner)
        .await?;
    Ok(Json(res))
}

#[derive(Deserialize)]
pub struct PublicOffer {
    token: String,
    lease: String,
    sdp: String,
}

pub async fn public_offer(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<PublicOffer>,
) -> Result<Json<Value>, Code> {
    a.public_limiter
        .check(&auth::client_ip_from_headers(&h))
        .await?;
    let share = lookup_active(&a.db, &p.token).await?;
    let owner = owner_for(&share.id);
    let res = a
        .live
        .offer_for_owner(&share.channel_id, &p.lease, &owner, p.sdp)
        .await?;
    Ok(Json(res))
}

pub async fn public_stop(
    State(a): State<App>,
    Json(p): Json<PublicLease>,
) -> Result<Code, Code> {
    if p.token.len() != 32 || !p.token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(Code::NO_CONTENT);
    }
    if let Some((id, channel_id)) =
        wvp_storage::db::query_as::<(String, String)>("SELECT id,channel_id FROM share_tokens WHERE token=?")
            .bind(&p.token)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?
    {
        a.live
            .stop_for_owner(&channel_id, &p.lease, &owner_for(&id))
            .await;
    }
    Ok(Code::NO_CONTENT)
}

pub async fn count_active(
    db: &DbPool,
    visible_all: bool,
    visible_channels: &std::collections::HashSet<String>,
) -> usize {
    let now = now_epoch();
    let Ok(channels) = wvp_storage::db::query_scalar::<String>(
        "SELECT channel_id FROM share_tokens WHERE revoked=0 AND expires_at>?",
    )
    .bind(now)
    .fetch_all(db)
    .await
    else {
        return 0;
    };
    if visible_all {
        channels.len()
    } else {
        channels
            .into_iter()
            .filter(|c| visible_channels.contains(c))
            .count()
    }
}
