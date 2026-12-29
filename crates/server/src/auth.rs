use crate::{App, Code, internal, token};
use argon2::{
    Argon2, PasswordHash, PasswordHasher, PasswordVerifier,
    password_hash::{SaltString, rand_core::OsRng},
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, header},
};
use md5::{Digest as _, Md5};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::sync::Mutex;
use wvp_storage::DbPool;

const LOGIN_RATE_LIMIT: usize = 5;
const LOGIN_IP_RATE_LIMIT: usize = 30;
const LOGIN_RATE_WINDOW: Duration = Duration::from_secs(60);
const PUBLIC_SHARE_RATE_LIMIT: usize = 60;
const PUBLIC_SHARE_RATE_WINDOW: Duration = Duration::from_secs(60);
const MAX_RATE_LIMITER_KEYS: usize = 10_000;

fn prune_rate_map(
    map: &mut HashMap<String, Vec<Instant>>,
    now: Instant,
    window: Duration,
    max_keys: usize,
) {
    if map.len() < max_keys / 2 {
        return;
    }
    map.retain(|_, entries| {
        entries.retain(|&ts| now.duration_since(ts) < window);
        !entries.is_empty()
    });
    if map.len() >= max_keys {
        let mut by_latest: Vec<(String, Instant)> = map
            .iter()
            .filter_map(|(k, v)| v.iter().copied().max().map(|ts| (k.clone(), ts)))
            .collect();
        by_latest.sort_by_key(|(_, ts)| *ts);
        let remove_n = map.len().saturating_sub(max_keys.saturating_sub(1));
        for (k, _) in by_latest.into_iter().take(remove_n) {
            map.remove(&k);
        }
    }
}

pub fn client_ip_from_headers(h: &HeaderMap) -> String {
    if let Some(ip) = h
        .get("x-real-ip")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 64)
    {
        return ip.to_owned();
    }
    if let Some(xff) = h
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 64)
    {
        return xff.to_owned();
    }
    "direct".to_owned()
}

#[derive(Clone)]
pub struct LoginLimiter {
    inner: Arc<Mutex<HashMap<String, Vec<Instant>>>>,
    max_keys: usize,
}

impl Default for LoginLimiter {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            max_keys: MAX_RATE_LIMITER_KEYS,
        }
    }
}

impl LoginLimiter {
    #[cfg(test)]
    pub fn with_max_keys_for_test(max_keys: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            max_keys: max_keys.max(2),
        }
    }

    #[cfg(test)]
    pub async fn tracked_keys_for_test(&self) -> usize {
        self.inner.lock().await.len()
    }

    pub async fn check(&self, username: &str) -> Result<(), Code> {
        self.check_with_ip(username, None).await
    }

    pub async fn check_with_ip(&self, username: &str, ip: Option<&str>) -> Result<(), Code> {
        let now = Instant::now();
        let mut map = self.inner.lock().await;
        if let Some(entry) = map.get_mut(username) {
            entry.retain(|&ts| now.duration_since(ts) < LOGIN_RATE_WINDOW);
            if entry.len() >= LOGIN_RATE_LIMIT {
                return Err(Code::TOO_MANY_REQUESTS);
            }
            if entry.is_empty() {
                map.remove(username);
            }
        }
        if let Some(addr) = ip.filter(|s| !s.is_empty() && *s != "direct") {
            let ip_key = format!("ip:{addr}");
            if let Some(ip_entry) = map.get_mut(&ip_key) {
                ip_entry.retain(|&ts| now.duration_since(ts) < LOGIN_RATE_WINDOW);
                if ip_entry.len() >= LOGIN_IP_RATE_LIMIT {
                    return Err(Code::TOO_MANY_REQUESTS);
                }
                if ip_entry.is_empty() {
                    map.remove(&ip_key);
                }
            }
        }
        Ok(())
    }

    pub async fn record_failure(&self, username: &str) {
        self.record_failure_with_ip(username, None).await;
    }

    pub async fn record_failure_with_ip(&self, username: &str, ip: Option<&str>) {
        let now = Instant::now();
        let mut map = self.inner.lock().await;
        prune_rate_map(&mut map, now, LOGIN_RATE_WINDOW, self.max_keys);
        let entry = map.entry(username.to_owned()).or_default();
        entry.retain(|&ts| now.duration_since(ts) < LOGIN_RATE_WINDOW);
        entry.push(now);
        if let Some(addr) = ip.filter(|s| !s.is_empty() && *s != "direct") {
            prune_rate_map(&mut map, now, LOGIN_RATE_WINDOW, self.max_keys);
            let ip_key = format!("ip:{addr}");
            let ip_entry = map.entry(ip_key).or_default();
            ip_entry.retain(|&ts| now.duration_since(ts) < LOGIN_RATE_WINDOW);
            ip_entry.push(now);
        }
    }

    pub async fn clear(&self, username: &str) {
        self.inner.lock().await.remove(username);
    }
}

#[derive(Clone)]
pub struct PublicRateLimiter {
    inner: Arc<Mutex<HashMap<String, Vec<Instant>>>>,
    max_keys: usize,
}

impl Default for PublicRateLimiter {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            max_keys: MAX_RATE_LIMITER_KEYS,
        }
    }
}

impl PublicRateLimiter {
    #[cfg(test)]
    pub fn with_max_keys_for_test(max_keys: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            max_keys: max_keys.max(2),
        }
    }

    #[cfg(test)]
    pub async fn tracked_keys_for_test(&self) -> usize {
        self.inner.lock().await.len()
    }

    pub async fn check(&self, key: &str) -> Result<(), Code> {
        let now = Instant::now();
        let mut map = self.inner.lock().await;
        prune_rate_map(&mut map, now, PUBLIC_SHARE_RATE_WINDOW, self.max_keys);
        let entry = map.entry(key.to_owned()).or_default();
        entry.retain(|&ts| now.duration_since(ts) < PUBLIC_SHARE_RATE_WINDOW);
        if entry.len() >= PUBLIC_SHARE_RATE_LIMIT {
            return Err(Code::TOO_MANY_REQUESTS);
        }
        entry.push(now);
        Ok(())
    }
}

pub fn cookie_secure_flag() -> &'static str {
    let on = std::env::var("WVP_COOKIE_SECURE")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);
    if on { "; Secure" } else { "" }
}

pub const ACTIONS: &[&str] = &[
    "device:list",
    "device:add",
    "live:play",
    "ptz:control",
    "sip:configure",
    "user:manage",
];

fn valid_username(u: &str) -> bool {
    (3..=32).contains(&u.len())
        && u.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn valid_role_name(name: &str) -> bool {
    let trimmed = name.trim();
    let len = trimmed.chars().count();
    (2..=32).contains(&len)
        && trimmed == name
        && !name.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn digits20(s: &str) -> bool {
    s.len() == 20 && s.bytes().all(|b| b.is_ascii_digit())
}

async fn hash_password(password: String) -> Result<String, Code> {
    if !(12..=128).contains(&password.len()) {
        return Err(Code::BAD_REQUEST);
    }
    tokio::task::spawn_blocking(move || {
        Argon2::default()
            .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
            .map(|h| h.to_string())
            .map_err(internal)
    })
    .await
    .map_err(internal)?
}

async fn hash_password_unchecked_len(password: String) -> Result<String, Code> {
    tokio::task::spawn_blocking(move || {
        Argon2::default()
            .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
            .map(|h| h.to_string())
            .map_err(internal)
    })
    .await
    .map_err(internal)?
}

async fn verify_password(password: String, saved: String) -> Result<bool, Code> {
    if let Some(legacy) = saved.strip_prefix("legacy_upgrade$") {
        if password.is_empty() || password.len() > 128 {
            return Err(Code::BAD_REQUEST);
        }
        let ok = if let Some(expected) = legacy.strip_prefix("md5:") {
            let mut h = Md5::new();
            h.update(password.as_bytes());
            let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
            bool::from(
                hex.as_bytes()
                    .ct_eq(expected.trim().to_ascii_lowercase().as_bytes()),
            )
        } else if let Some(expected) = legacy.strip_prefix("sha256:") {
            let mut h = Sha256::new();
            h.update(password.as_bytes());
            let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
            bool::from(
                hex.as_bytes()
                    .ct_eq(expected.trim().to_ascii_lowercase().as_bytes()),
            )
        } else {
            false
        };
        return if ok {
            Ok(true)
        } else {
            Err(Code::UNAUTHORIZED)
        };
    }
    if password.is_empty() || password.len() > 128 {
        return Err(Code::BAD_REQUEST);
    }
    tokio::task::spawn_blocking(move || {
        let parsed = PasswordHash::new(&saved).map_err(internal)?;
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .map(|()| false)
            .map_err(|_| Code::UNAUTHORIZED)
    })
    .await
    .map_err(internal)?
}

async fn verify_and_upgrade_password(
    db: &DbPool,
    username: &str,
    password: String,
    saved: String,
) -> Result<(), Code> {
    let needs_upgrade = verify_password(password.clone(), saved).await?;
    if needs_upgrade {
        let new_hash = hash_password_unchecked_len(password).await?;
        let _ = wvp_storage::db::query("UPDATE users SET hash=? WHERE username=?")
            .bind(&new_hash)
            .bind(username)
            .execute(db)
            .await;
        crate::audit::record(
            db,
            username,
            "auth.password.upgraded",
            username,
            "legacy->argon2",
        )
        .await;
    }
    Ok(())
}

pub async fn sync_all_permissions(a: &App) -> Result<(), sqlx::Error> {
    let users: Vec<String> =
        wvp_storage::db::query_scalar("SELECT username FROM users WHERE disabled=0")
            .fetch_all(&a.db)
            .await?;
    for user in users {
        let actions = user_actions(&a.db, &user).await?;
        a.auth
            .manager
            .set_permissions(&user, actions)
            .await
            .map_err(|_| sqlx::Error::Protocol("Permission initialization failed".into()))?;
    }
    Ok(())
}

pub async fn user_actions(db: &DbPool, username: &str) -> Result<Vec<String>, sqlx::Error> {
    wvp_storage::db::query_scalar(
        "SELECT DISTINCT rp.action FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role JOIN users u ON u.username=ur.username WHERE u.username=? AND u.disabled=0 ORDER BY rp.action",
    )
    .bind(username)
    .fetch_all(db)
    .await
}

pub async fn user_roles(db: &DbPool, username: &str) -> Result<Vec<String>, sqlx::Error> {
    wvp_storage::db::query_scalar("SELECT role FROM user_roles WHERE username=? ORDER BY role")
        .bind(username)
        .fetch_all(db)
        .await
}

pub async fn allowed_channels_for_action(
    db: &DbPool,
    username: &str,
    action: &str,
) -> Result<(bool, HashSet<String>), Code> {
    let all: bool = wvp_storage::db::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND rp.action=? AND rs.scope='*')",
    )
    .bind(username)
    .bind(action)
    .fetch_one(db)
    .await
    .map_err(internal)?;
    if all {
        return Ok((true, HashSet::new()));
    }
    let ids: Vec<String> = wvp_storage::db::query_scalar(
        "SELECT c.channel_id FROM channels c WHERE EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND rp.action=? AND rs.scope IN (c.channel_id, c.device_id, 'device:' || c.device_id))",
    )
    .bind(username)
    .bind(action)
    .fetch_all(db)
    .await
    .map_err(internal)?;
    Ok((false, ids.into_iter().collect()))
}

async fn sync_and_reconcile_user(a: &App, username: &str) -> Result<(), Code> {
    let actions = user_actions(&a.db, username).await.map_err(internal)?;
    a.auth
        .manager
        .set_permissions(username, actions.clone())
        .await
        .map_err(internal)?;
    let has_play = actions.iter().any(|x| x == "live:play");
    let has_ptz = actions.iter().any(|x| x == "ptz:control");
    if !has_play {
        a.live.revoke_account(username).await;
        a.record.revoke_account(username).await;
        a.talk.revoke_account(&a.presence, username).await;
    } else {
        let (allow_all_play, play_channels) =
            allowed_channels_for_action(&a.db, username, "live:play").await?;
        a.live
            .reconcile_account(username, allow_all_play, &play_channels)
            .await;
        a.record
            .reconcile_account(username, allow_all_play, &play_channels)
            .await;
        if !has_ptz {
            a.talk.revoke_account(&a.presence, username).await;
        } else {
            let (allow_all_ptz, ptz_channels) =
                allowed_channels_for_action(&a.db, username, "ptz:control").await?;
            a.talk
                .reconcile_account(
                    &a.presence,
                    username,
                    allow_all_play,
                    &play_channels,
                    allow_all_ptz,
                    &ptz_channels,
                )
                .await;
        }
    }
    a.events.notify_auth_changed(username);
    Ok(())
}

pub async fn account_with_token(
    a: &App,
    t: &sa_token_plugin_axum::TokenValue,
) -> Result<String, Code> {
    let info = a
        .auth
        .manager
        .load_and_touch(t)
        .await
        .map_err(|_| Code::UNAUTHORIZED)?;
    let username = info.login_id.to_string();
    let active: bool = wvp_storage::db::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM users WHERE username=? AND disabled=0)",
    )
    .bind(&username)
    .fetch_one(&a.db)
    .await
    .map_err(internal)?;
    if active {
        Ok(username)
    } else {
        Err(Code::UNAUTHORIZED)
    }
}

pub async fn account(a: &App, h: &HeaderMap) -> Result<String, Code> {
    let t = token(h)?;
    account_with_token(a, &t).await
}

pub async fn has_any_role_with_action_with_token(
    a: &App,
    t: &sa_token_plugin_axum::TokenValue,
    action: &str,
) -> Result<String, Code> {
    let user = account_with_token(a, t).await?;
    let allowed = a
        .auth
        .manager
        .get_permissions(&user)
        .await
        .map_err(internal)?;
    if !allowed.iter().any(|v| v == action) {
        return Err(Code::FORBIDDEN);
    }
    let has: bool = wvp_storage::db::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND rp.action=?)",
    )
    .bind(&user)
    .bind(action)
    .fetch_one(&a.db)
    .await
    .map_err(internal)?;
    if has { Ok(user) } else { Err(Code::FORBIDDEN) }
}

pub async fn has_any_role_with_action(
    a: &App,
    h: &HeaderMap,
    action: &str,
) -> Result<String, Code> {
    let t = token(h)?;
    has_any_role_with_action_with_token(a, &t, action).await
}

pub async fn authorize_with_token(
    a: &App,
    t: &sa_token_plugin_axum::TokenValue,
    action: &str,
    scope: &str,
) -> Result<String, Code> {
    let user = account_with_token(a, t).await?;
    let allowed = a
        .auth
        .manager
        .get_permissions(&user)
        .await
        .map_err(internal)?;
    if !allowed.iter().any(|v| v == action) {
        return Err(Code::FORBIDDEN);
    }
    let granted: bool = if scope == "*" {
        wvp_storage::db::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND rp.action=? AND rs.scope='*')",
        )
        .bind(&user)
        .bind(action)
        .fetch_one(&a.db)
        .await
        .map_err(internal)?
    } else {
        let parent_dev: Option<String> =
            wvp_storage::db::query_scalar("SELECT device_id FROM channels WHERE channel_id=?")
                .bind(scope)
                .fetch_optional(&a.db)
                .await
                .map_err(internal)?;
        wvp_storage::db::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=?1 AND rp.action=?2 AND (rs.scope IN ('*', ?3, 'device:' || ?3) OR (?4 IS NOT NULL AND rs.scope IN (?4, 'device:' || ?4))))",
        )
        .bind(&user)
        .bind(action)
        .bind(scope)
        .bind(parent_dev.as_deref())
        .fetch_one(&a.db)
        .await
        .map_err(internal)?
    };
    if granted {
        Ok(user)
    } else {
        Err(Code::FORBIDDEN)
    }
}

pub async fn authorize(a: &App, h: &HeaderMap, action: &str, scope: &str) -> Result<String, Code> {
    let t = token(h)?;
    authorize_with_token(a, &t, action, scope).await
}

pub async fn login_issue_token(
    a: &App,
    username: &str,
    password: &str,
) -> Result<(String, Vec<String>, Vec<String>), Code> {
    let username = username.trim();
    if !valid_username(username) {
        return Err(Code::BAD_REQUEST);
    }
    a.login_limiter.check(username).await?;
    let row: Option<(String, i64)> =
        wvp_storage::db::query_as("SELECT hash,disabled FROM users WHERE username=?")
            .bind(username)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?;
    let Some((saved, disabled)) = row else {
        a.login_limiter.record_failure(username).await;
        return Err(Code::UNAUTHORIZED);
    };
    if let Err(code) =
        verify_and_upgrade_password(&a.db, username, password.to_owned(), saved).await
    {
        if code == Code::UNAUTHORIZED {
            a.login_limiter.record_failure(username).await;
        }
        return Err(code);
    }
    if disabled != 0 {
        return Err(Code::FORBIDDEN);
    }
    a.login_limiter.clear(username).await;
    let actions = user_actions(&a.db, username).await.map_err(internal)?;
    let roles = user_roles(&a.db, username).await.map_err(internal)?;
    a.auth
        .manager
        .set_permissions(username, actions.clone())
        .await
        .map_err(internal)?;
    let t = a.auth.manager.login(username).await.map_err(internal)?;
    crate::audit::record(&a.db, username, "auth.login", username, "compat-token").await;
    Ok((t.as_str().to_owned(), roles, actions))
}

pub async fn me(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    let setup: bool = wvp_storage::db::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM users)")
        .fetch_one(&a.db)
        .await
        .map_err(internal)?;
    let user = account(&a, &h).await.ok();
    let (permissions, roles) = if let Some(u) = &user {
        (
            user_actions(&a.db, u).await.map_err(internal)?,
            user_roles(&a.db, u).await.map_err(internal)?,
        )
    } else {
        (Vec::new(), Vec::new())
    };
    Ok(Json(json!({
        "setup": setup,
        "user": user,
        "permissions": permissions,
        "roles": roles,
    })))
}

#[derive(Deserialize)]
pub struct Login {
    #[serde(default)]
    username: Option<String>,
    password: String,
    #[serde(default)]
    setup: bool,
}

pub async fn login(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<Login>,
) -> Result<([(header::HeaderName, String); 1], Code), Code> {
    let client_ip = client_ip_from_headers(&h);
    let username = p
        .username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("admin")
        .to_owned();
    if !valid_username(&username) {
        return Err(Code::BAD_REQUEST);
    }
    let has_any: bool = wvp_storage::db::query_scalar("SELECT EXISTS(SELECT 1 FROM users)")
        .fetch_one(&a.db)
        .await
        .map_err(internal)?;
    if (!has_any) != p.setup {
        return Err(Code::CONFLICT);
    }
    if p.setup {
        if username != "admin" {
            return Err(Code::BAD_REQUEST);
        }
        let hash = hash_password(p.password).await?;
        let mut tx = a.db.begin().await.map_err(internal)?;
        wvp_storage::db::query("INSERT INTO users(username,hash,disabled) VALUES('admin',?,0)")
            .bind(&hash)
            .execute(&mut tx)
            .await
            .map_err(|_| Code::CONFLICT)?;
        wvp_storage::db::query("INSERT OR IGNORE INTO admins VALUES(1,?)")
            .bind(&hash)
            .execute(&mut tx)
            .await
            .map_err(internal)?;
        wvp_storage::db::query(
            "INSERT OR IGNORE INTO roles(name,description) VALUES('administrator','内置系统管理员')",
        )
        .execute(&mut tx)
        .await
        .map_err(internal)?;
        wvp_storage::db::query(
            "INSERT OR IGNORE INTO user_roles(username,role) VALUES('admin','administrator')",
        )
        .execute(&mut tx)
        .await
        .map_err(internal)?;
        for action in ACTIONS {
            wvp_storage::db::query(
                "INSERT OR IGNORE INTO role_permissions(role,action) VALUES('administrator',?)",
            )
            .bind(action)
            .execute(&mut tx)
            .await
            .map_err(internal)?;
        }
        wvp_storage::db::query(
            "INSERT OR IGNORE INTO role_channel_scopes(role,scope) VALUES('administrator','*')",
        )
        .execute(&mut tx)
        .await
        .map_err(internal)?;
        tx.commit().await.map_err(internal)?;
    } else {
        a.login_limiter
            .check_with_ip(&username, Some(&client_ip))
            .await?;
        let row: Option<(String, i64)> =
            wvp_storage::db::query_as("SELECT hash,disabled FROM users WHERE username=?")
                .bind(&username)
                .fetch_optional(&a.db)
                .await
                .map_err(internal)?;
        let Some((saved, disabled)) = row else {
            a.login_limiter
                .record_failure_with_ip(&username, Some(&client_ip))
                .await;
            return Err(Code::UNAUTHORIZED);
        };
        if let Err(code) = verify_and_upgrade_password(&a.db, &username, p.password, saved).await {
            if code == Code::UNAUTHORIZED {
                a.login_limiter
                    .record_failure_with_ip(&username, Some(&client_ip))
                    .await;
            }
            return Err(code);
        }
        if disabled != 0 {
            return Err(Code::FORBIDDEN);
        }
        a.login_limiter.clear(&username).await;
    }
    let actions = user_actions(&a.db, &username).await.map_err(internal)?;
    a.auth
        .manager
        .set_permissions(&username, actions)
        .await
        .map_err(internal)?;
    let t = a.auth.manager.login(&username).await.map_err(internal)?;
    crate::audit::record(
        &a.db,
        &username,
        "auth.login",
        &username,
        if p.setup { "setup" } else { "password" },
    )
    .await;
    Ok((
        [(
            header::SET_COOKIE,
            format!(
                "wvp={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=86400{}",
                t.as_str(),
                cookie_secure_flag()
            ),
        )],
        Code::NO_CONTENT,
    ))
}

#[derive(Deserialize)]
pub struct SelfPasswordChange {
    current_password: String,
    new_password: String,
}

pub async fn change_my_password(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<SelfPasswordChange>,
) -> Result<Code, Code> {
    let username = account(&a, &h).await?;
    if p.current_password == p.new_password {
        return Err(Code::BAD_REQUEST);
    }
    let row: Option<(String, i64)> =
        wvp_storage::db::query_as("SELECT hash,disabled FROM users WHERE username=?")
            .bind(&username)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?;
    let Some((saved, disabled)) = row else {
        return Err(Code::UNAUTHORIZED);
    };
    if disabled != 0 {
        return Err(Code::FORBIDDEN);
    }
    let ok = verify_password(p.current_password, saved).await.is_ok();
    if !ok {
        return Err(Code::UNAUTHORIZED);
    }
    let new_hash = hash_password(p.new_password).await?;
    wvp_storage::db::query("UPDATE users SET hash=? WHERE username=?")
        .bind(&new_hash)
        .bind(&username)
        .execute(&a.db)
        .await
        .map_err(internal)?;
    if username == "admin" {
        let _ = wvp_storage::db::query("UPDATE admins SET hash=? WHERE id=1")
            .bind(&new_hash)
            .execute(&a.db)
            .await;
    }
    crate::audit::record(&a.db, &username, "auth.password.change", &username, "self").await;
    Ok(Code::NO_CONTENT)
}

async fn validate_scopes(db: &DbPool, scopes: &[String]) -> Result<Vec<String>, Code> {
    if scopes.iter().any(|s| s == "*") {
        return Ok(vec!["*".into()]);
    }
    let mut normalized = Vec::new();
    let mut seen = HashSet::new();
    for raw in scopes {
        let s = raw.trim();
        if s.is_empty() {
            return Err(Code::BAD_REQUEST);
        }
        if let Some(dev) = s.strip_prefix("device:") {
            if !digits20(dev) {
                return Err(Code::BAD_REQUEST);
            }
            let exists: bool =
                wvp_storage::db::query_scalar("SELECT EXISTS(SELECT 1 FROM devices WHERE id=?)")
                    .bind(dev)
                    .fetch_one(db)
                    .await
                    .map_err(internal)?;
            if !exists {
                return Err(Code::BAD_REQUEST);
            }
            let key = format!("device:{dev}");
            if seen.insert(key.clone()) {
                normalized.push(key);
            }
        } else {
            let exists: bool = wvp_storage::db::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM channels WHERE channel_id=?)",
            )
            .bind(s)
            .fetch_one(db)
            .await
            .map_err(internal)?;
            if !exists {
                return Err(Code::BAD_REQUEST);
            }
            if seen.insert(s.to_owned()) {
                normalized.push(s.to_owned());
            }
        }
    }
    Ok(normalized)
}

pub async fn list_roles(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    authorize(&a, &h, "user:manage", "*").await?;
    let roles: Vec<(String, String)> =
        wvp_storage::db::query_as("SELECT name,description FROM roles ORDER BY CASE WHEN name='administrator' THEN 0 ELSE 1 END, name")
            .fetch_all(&a.db)
            .await
            .map_err(internal)?;
    let mut out = Vec::with_capacity(roles.len());
    for (name, description) in roles {
        let actions: Vec<String> = wvp_storage::db::query_scalar(
            "SELECT action FROM role_permissions WHERE role=? ORDER BY action",
        )
        .bind(&name)
        .fetch_all(&a.db)
        .await
        .map_err(internal)?;
        let scopes: Vec<String> = wvp_storage::db::query_scalar(
            "SELECT scope FROM role_channel_scopes WHERE role=? ORDER BY scope",
        )
        .bind(&name)
        .fetch_all(&a.db)
        .await
        .map_err(internal)?;
        let users: Vec<String> = wvp_storage::db::query_scalar(
            "SELECT username FROM user_roles WHERE role=? ORDER BY username",
        )
        .bind(&name)
        .fetch_all(&a.db)
        .await
        .map_err(internal)?;
        out.push(json!({
            "name": name,
            "description": description,
            "builtin": name == "administrator",
            "actions": actions,
            "scopes": scopes,
            "users": users,
        }));
    }
    Ok(Json(Value::Array(out)))
}

#[derive(Deserialize)]
pub struct RoleInput {
    name: String,
    #[serde(default)]
    description: String,
    actions: Vec<String>,
    scopes: Vec<String>,
}

pub async fn save_role(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<RoleInput>,
) -> Result<Code, Code> {
    let actor = authorize(&a, &h, "user:manage", "*").await?;
    if p.name == "administrator" {
        return Err(Code::FORBIDDEN);
    }
    if !valid_role_name(&p.name) || p.description.chars().count() > 120 {
        return Err(Code::BAD_REQUEST);
    }
    let mut actions = Vec::new();
    let mut seen_actions = HashSet::new();
    for act in &p.actions {
        if !ACTIONS.contains(&act.as_str()) {
            return Err(Code::BAD_REQUEST);
        }
        if seen_actions.insert(act.clone()) {
            actions.push(act.clone());
        }
    }
    let scopes = validate_scopes(&a.db, &p.scopes).await?;
    let mut tx = a.db.begin().await.map_err(internal)?;
    wvp_storage::db::query(
        "INSERT INTO roles(name,description) VALUES(?,?) ON CONFLICT(name) DO UPDATE SET description=excluded.description",
    )
    .bind(&p.name)
    .bind(p.description.trim())
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    wvp_storage::db::query("DELETE FROM role_permissions WHERE role=?")
        .bind(&p.name)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    for act in &actions {
        wvp_storage::db::query("INSERT INTO role_permissions(role,action) VALUES(?,?)")
            .bind(&p.name)
            .bind(act)
            .execute(&mut tx)
            .await
            .map_err(internal)?;
    }
    wvp_storage::db::query("DELETE FROM role_channel_scopes WHERE role=?")
        .bind(&p.name)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    for scope in &scopes {
        wvp_storage::db::query("INSERT INTO role_channel_scopes(role,scope) VALUES(?,?)")
            .bind(&p.name)
            .bind(scope)
            .execute(&mut tx)
            .await
            .map_err(internal)?;
    }
    tx.commit().await.map_err(internal)?;

    let affected: Vec<String> =
        wvp_storage::db::query_scalar("SELECT username FROM user_roles WHERE role=?")
            .bind(&p.name)
            .fetch_all(&a.db)
            .await
            .map_err(internal)?;
    for user in affected {
        sync_and_reconcile_user(&a, &user).await?;
    }
    crate::audit::record(
        &a.db,
        &actor,
        "rbac.role.save",
        &p.name,
        &format!("actions={} scopes={}", actions.len(), scopes.len()),
    )
    .await;
    Ok(Code::OK)
}

pub async fn delete_role(
    State(a): State<App>,
    h: HeaderMap,
    Path(name): Path<String>,
) -> Result<Code, Code> {
    let actor = authorize(&a, &h, "user:manage", "*").await?;
    if name == "administrator" {
        return Err(Code::FORBIDDEN);
    }
    let affected: Vec<String> =
        wvp_storage::db::query_scalar("SELECT username FROM user_roles WHERE role=?")
            .bind(&name)
            .fetch_all(&a.db)
            .await
            .map_err(internal)?;
    let mut tx = a.db.begin().await.map_err(internal)?;
    wvp_storage::db::query("DELETE FROM role_permissions WHERE role=?")
        .bind(&name)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    wvp_storage::db::query("DELETE FROM role_channel_scopes WHERE role=?")
        .bind(&name)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    wvp_storage::db::query("DELETE FROM user_roles WHERE role=?")
        .bind(&name)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    let removed = wvp_storage::db::query("DELETE FROM roles WHERE name=?")
        .bind(&name)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    if removed.rows_affected() == 0 {
        return Err(Code::NOT_FOUND);
    }
    for user in affected {
        sync_and_reconcile_user(&a, &user).await?;
    }
    crate::audit::record(&a.db, &actor, "rbac.role.delete", &name, "").await;
    Ok(Code::NO_CONTENT)
}

#[derive(Deserialize, Default)]
pub struct UserListQuery {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    page: Option<usize>,
    #[serde(default)]
    page_size: Option<usize>,
}

pub async fn list_users(
    State(a): State<App>,
    h: HeaderMap,
    Query(pq): Query<UserListQuery>,
) -> Result<Json<Value>, Code> {
    authorize(&a, &h, "user:manage", "*").await?;
    let rows: Vec<(String, i64, String)> = wvp_storage::db::query_as(
        "SELECT username,disabled,created FROM users ORDER BY CASE WHEN username='admin' THEN 0 ELSE 1 END, username",
    )
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let kw =
        pq.q.as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
    let status_f = pq
        .status
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let mut cnt_total = 0usize;
    let mut cnt_active = 0usize;
    let mut cnt_disabled = 0usize;
    let mut out = Vec::with_capacity(rows.len());
    for (username, disabled, created) in rows {
        let is_disabled = disabled != 0;
        cnt_total += 1;
        if is_disabled {
            cnt_disabled += 1;
        } else {
            cnt_active += 1;
        }
        let roles = user_roles(&a.db, &username).await.map_err(internal)?;
        if !kw.is_empty()
            && !username.to_ascii_lowercase().contains(&kw)
            && !roles.iter().any(|r| r.to_ascii_lowercase().contains(&kw))
        {
            continue;
        }
        let status_ok = match status_f.as_str() {
            "" | "all" => true,
            "active" => !is_disabled,
            "disabled" => is_disabled,
            _ => true,
        };
        if !status_ok {
            continue;
        }
        let sessions = a
            .auth
            .manager
            .get_all_tokens_by_login_id("login", &username)
            .await
            .map(|t| t.len())
            .unwrap_or(0);
        out.push(json!({
            "username": username,
            "builtin": username == "admin",
            "disabled": is_disabled,
            "created": created,
            "roles": roles,
            "sessions": sessions,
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
                "active": cnt_active,
                "disabled": cnt_disabled,
            }
        })));
    }
    Ok(Json(Value::Array(out)))
}

#[derive(Deserialize)]
pub struct CreateUser {
    username: String,
    password: String,
    #[serde(default)]
    roles: Vec<String>,
}

async fn ensure_roles_exist(db: &DbPool, roles: &[String]) -> Result<Vec<String>, Code> {
    let mut unique = Vec::new();
    let mut seen = HashSet::new();
    for r in roles {
        let exists: bool =
            wvp_storage::db::query_scalar("SELECT EXISTS(SELECT 1 FROM roles WHERE name=?)")
                .bind(r)
                .fetch_one(db)
                .await
                .map_err(internal)?;
        if !exists {
            return Err(Code::BAD_REQUEST);
        }
        if seen.insert(r.clone()) {
            unique.push(r.clone());
        }
    }
    Ok(unique)
}

pub async fn create_user(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<CreateUser>,
) -> Result<Code, Code> {
    let actor = authorize(&a, &h, "user:manage", "*").await?;
    if !valid_username(&p.username) {
        return Err(Code::BAD_REQUEST);
    }
    let roles = ensure_roles_exist(&a.db, &p.roles).await?;
    let hash = hash_password(p.password).await?;
    let mut tx = a.db.begin().await.map_err(internal)?;
    let ins = wvp_storage::db::query(
        "INSERT INTO users(username,hash,disabled) VALUES(?,?,0) ON CONFLICT DO NOTHING",
    )
    .bind(&p.username)
    .bind(hash)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    if ins.rows_affected() == 0 {
        return Err(Code::CONFLICT);
    }
    for r in &roles {
        wvp_storage::db::query("INSERT INTO user_roles(username,role) VALUES(?,?)")
            .bind(&p.username)
            .bind(r)
            .execute(&mut tx)
            .await
            .map_err(internal)?;
    }
    tx.commit().await.map_err(internal)?;
    sync_and_reconcile_user(&a, &p.username).await?;
    crate::audit::record(
        &a.db,
        &actor,
        "rbac.user.create",
        &p.username,
        &roles.join(","),
    )
    .await;
    Ok(Code::CREATED)
}

#[derive(Deserialize)]
pub struct UpdateAccess {
    roles: Vec<String>,
    #[serde(default)]
    disabled: bool,
    #[serde(default)]
    password: Option<String>,
}

pub async fn update_user_access(
    State(a): State<App>,
    h: HeaderMap,
    Path(username): Path<String>,
    Json(p): Json<UpdateAccess>,
) -> Result<Code, Code> {
    let actor = authorize(&a, &h, "user:manage", "*").await?;
    if username == "admin" && (p.disabled || !p.roles.iter().any(|r| r == "administrator")) {
        return Err(Code::BAD_REQUEST);
    }
    let exists: bool =
        wvp_storage::db::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE username=?)")
            .bind(&username)
            .fetch_one(&a.db)
            .await
            .map_err(internal)?;
    if !exists {
        return Err(Code::NOT_FOUND);
    }
    let roles = ensure_roles_exist(&a.db, &p.roles).await?;
    let new_hash = match p.password.filter(|s| !s.is_empty()) {
        Some(pw) => Some(hash_password(pw).await?),
        None => None,
    };
    let mut tx = a.db.begin().await.map_err(internal)?;
    if let Some(hash) = &new_hash {
        wvp_storage::db::query("UPDATE users SET hash=?,disabled=? WHERE username=?")
            .bind(hash)
            .bind(i64::from(p.disabled))
            .bind(&username)
            .execute(&mut tx)
            .await
            .map_err(internal)?;
    } else {
        wvp_storage::db::query("UPDATE users SET disabled=? WHERE username=?")
            .bind(i64::from(p.disabled))
            .bind(&username)
            .execute(&mut tx)
            .await
            .map_err(internal)?;
    }
    wvp_storage::db::query("DELETE FROM user_roles WHERE username=?")
        .bind(&username)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    for r in &roles {
        wvp_storage::db::query("INSERT INTO user_roles(username,role) VALUES(?,?)")
            .bind(&username)
            .bind(r)
            .execute(&mut tx)
            .await
            .map_err(internal)?;
    }
    tx.commit().await.map_err(internal)?;

    if p.disabled {
        let kicked = a.auth.manager.kick_out("login", &username).await;
        a.live.revoke_account(&username).await;
        a.record.revoke_account(&username).await;
        a.talk.revoke_account(&a.presence, &username).await;
        let cleared = a.auth.manager.set_permissions(&username, Vec::new()).await;
        a.events.notify_auth_changed(&username);
        if kicked.is_err() || cleared.is_err() {
            crate::audit::record(
                &a.db,
                &actor,
                "rbac.user.disable_partial",
                &username,
                &format!(
                    "kick_ok={} permissions_cleared={}",
                    kicked.is_ok(),
                    cleared.is_ok()
                ),
            )
            .await;
            return Err(Code::SERVICE_UNAVAILABLE);
        }
    } else {
        sync_and_reconcile_user(&a, &username).await?;
    }
    crate::audit::record(
        &a.db,
        &actor,
        "rbac.user.update",
        &username,
        &format!(
            "disabled={} roles={} password_reset={}",
            p.disabled,
            roles.join(","),
            new_hash.is_some()
        ),
    )
    .await;
    Ok(Code::NO_CONTENT)
}

pub async fn kick_user(
    State(a): State<App>,
    h: HeaderMap,
    Path(username): Path<String>,
) -> Result<Json<Value>, Code> {
    let caller = authorize(&a, &h, "user:manage", "*").await?;
    if username == caller {
        return Err(Code::BAD_REQUEST);
    }
    let exists: bool =
        wvp_storage::db::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE username=?)")
            .bind(&username)
            .fetch_one(&a.db)
            .await
            .map_err(internal)?;
    if !exists {
        return Err(Code::NOT_FOUND);
    }
    let kicked = a.auth.manager.kick_out("login", &username).await;
    let revoked = a.live.revoke_account(&username).await;
    let revoked_playbacks = a.record.revoke_account(&username).await;
    a.talk.revoke_account(&a.presence, &username).await;
    a.events.notify_auth_changed(&username);
    if kicked.is_err() {
        crate::audit::record(
            &a.db,
            &caller,
            "rbac.user.kick_failed",
            &username,
            "session revocation failed",
        )
        .await;
        return Err(Code::SERVICE_UNAVAILABLE);
    }
    crate::audit::record(
        &a.db,
        &caller,
        "rbac.user.kick",
        &username,
        &format!("revoked_leases={revoked} revoked_playbacks={revoked_playbacks}"),
    )
    .await;
    Ok(Json(json!({
        "revoked_leases": revoked,
        "revoked_playbacks": revoked_playbacks,
    })))
}
