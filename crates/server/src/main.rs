mod audit;
mod auth;
mod hook;
mod live;
mod share;
mod sip;
mod store;
mod zlm;
use auth::{account, authorize};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode as Code, header},
    middleware,
    routing::{get, post},
};
use sa_token_plugin_axum::{SaTokenState, TokenStyle, TokenValue};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::sync::Arc;

#[derive(Clone)]
struct App {
    db: SqlitePool,
    auth: SaTokenState,
    presence: sip::Shared,
    live: live::Pool,
    settings: Arc<sip::settings::Settings>,
    hook: Option<(String, String)>,
}
fn internal(e: impl std::fmt::Display) -> Code {
    eprintln!("{e}");
    Code::INTERNAL_SERVER_ERROR
}
async fn init(url: &str) -> Result<App, sqlx::Error> {
    let db = SqlitePool::connect(url).await?;
    sqlx::raw_sql(include_str!("schema.sql"))
        .execute(&db)
        .await?;
    let auth = SaTokenState::builder()
        .storage(Arc::new(store::Store(db.clone())))
        .timeout(86400)
        .token_style(TokenStyle::Random64)
        .build();
    let hook = match (
        std::env::var("WVP_HOOK_KEY"),
        std::env::var("WVP_HOOK_NODE"),
    ) {
        (Ok(k), Ok(n)) if k.len() >= 32 && !n.is_empty() => Some((k, n)),
        _ => None,
    };
    let app = App {
        db,
        auth,
        presence: Default::default(),
        settings: Arc::new(sip::settings::Settings::new("data/sip.json".into())),
        live: Default::default(),
        hook,
    };
    auth::sync_all_permissions(&app).await?;
    Ok(app)
}
fn token(h: &HeaderMap) -> Result<TokenValue, Code> {
    h.get(header::COOKIE)
        .and_then(|c| c.to_str().ok())
        .and_then(|s| s.split(';').find_map(|p| p.trim().strip_prefix("wvp=")))
        .map(TokenValue::new)
        .ok_or(Code::UNAUTHORIZED)
}
async fn logout(
    State(a): State<App>,
    h: HeaderMap,
) -> Result<[(header::HeaderName, &'static str); 1], Code> {
    let actor = account(&a, &h).await.ok();
    a.live.logout(token(&h)?.as_str()).await;
    a.auth.manager.logout(&token(&h)?).await.map_err(internal)?;
    if let Some(u) = actor {
        audit::record(&a.db, &u, "auth.logout", &u, "").await;
    }
    Ok([(
        header::SET_COOKIE,
        "wvp=; Max-Age=0; Path=/; HttpOnly; SameSite=Strict",
    )])
}
async fn devices(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT d.id,d.name,d.created FROM devices d WHERE EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list' JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND (rs.scope IN ('*', d.id, 'device:' || d.id) OR EXISTS(SELECT 1 FROM channels c WHERE c.device_id=d.id AND c.channel_id=rs.scope))) ORDER BY d.rowid DESC",
    )
    .bind(&user)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let state = a.presence.read().await;
    Ok(Json(Value::Array(
        rows.into_iter()
            .map(|(id, name, created)| json!({ "id":id,"name":name,"created":created,"status":state.status(&id),"transport":state.transport(&id),"sync":state.sync_status(&id) }))
            .collect(),
    )))
}
async fn channels(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    use sqlx::Row;
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let rows = sqlx::query(
        "SELECT c.channel_id,c.device_id,c.code,c.name,c.parent,c.status,c.updated FROM channels c WHERE EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list' JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND rs.scope IN ('*', c.channel_id, c.device_id, 'device:' || c.device_id)) ORDER BY c.device_id,c.code",
    )
    .bind(&user)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    Ok(Json(Value::Array(rows.into_iter().map(|row|{
        let field=|k:&str|row.get::<String,_>(k);
        json!({"id":field("channel_id"),"device":field("device_id"),"code":field("code"),"name":field("name"),"parent":field("parent"),"status":field("status"),"updated":field("updated")})
    }).collect())))
}
async fn sync_catalog(
    State(a): State<App>,
    h: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<Code, Code> {
    authorize(&a, &h, "device:list", &id).await?;
    authorize(&a, &h, "device:add", &id).await?;
    if a.presence.write().await.request_sync(&id) {
        Ok(Code::ACCEPTED)
    } else {
        Err(Code::CONFLICT)
    }
}
#[derive(Deserialize)]
struct Device {
    id: String,
    name: String,
}
async fn add(State(a): State<App>, h: HeaderMap, Json(d): Json<Device>) -> Result<Code, Code> {
    let actor = authorize(&a, &h, "device:add", &d.id).await?;
    if d.id.len() != 20
        || !d.id.bytes().all(|b| b.is_ascii_digit())
        || !(1..=80).contains(&d.name.trim().chars().count())
    {
        return Err(Code::BAD_REQUEST);
    }
    let name = d.name.trim().to_owned();
    let r = sqlx::query("INSERT INTO devices(id,name) VALUES(?,?) ON CONFLICT DO NOTHING")
        .bind(&d.id)
        .bind(&name)
        .execute(&a.db)
        .await
        .map_err(internal)?;
    if r.rows_affected() == 0 {
        Err(Code::CONFLICT)
    } else {
        audit::record(&a.db, &actor, "device.add", &d.id, &name).await;
        Ok(Code::CREATED)
    }
}
async fn sip_logs(
    State(a): State<App>,
    h: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<Json<Value>, Code> {
    authorize(&a, &h, "device:list", &id).await?;
    let entries = a.presence.read().await.traces(&id);
    Ok(Json(json!({"device_id": id, "entries": entries})))
}
async fn overview(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let devices: Vec<(String, String)> = sqlx::query_as(
        "SELECT d.id,d.name FROM devices d WHERE EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list' JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND (rs.scope IN ('*', d.id, 'device:' || d.id) OR EXISTS(SELECT 1 FROM channels c WHERE c.device_id=d.id AND c.channel_id=rs.scope))) ORDER BY d.rowid DESC",
    )
    .bind(&user)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let channels: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.channel_id,c.status FROM channels c WHERE EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list' JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND rs.scope IN ('*', c.channel_id, c.device_id, 'device:' || c.device_id))",
    )
    .bind(&user)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;

    let (dev_online, dev_offline, dev_pending, dev_unconfigured, sync_issues, sip_info) = {
        let state = a.presence.read().await;
        let mut online = 0usize;
        let mut offline = 0usize;
        let mut pending = 0usize;
        let mut unconfigured = 0usize;
        let mut issues = Vec::new();
        for (id, name) in &devices {
            let status = state.status(id);
            let sync = state.sync_status(id);
            match status {
                "online" => online += 1,
                "offline" => offline += 1,
                "pending" => pending += 1,
                _ => unconfigured += 1,
            }
            if status == "offline" || matches!(sync, "partial" | "failed") {
                issues.push(json!({"id": id, "name": name, "status": status, "sync": sync}));
            }
        }
        (
            online,
            offline,
            pending,
            unconfigured,
            issues,
            state.listening_info(),
        )
    };

    let mut ch_on = 0usize;
    let mut ch_off = 0usize;
    let mut ch_unknown = 0usize;
    for (_, st) in &channels {
        match st.as_str() {
            "ON" => ch_on += 1,
            "OFF" => ch_off += 1,
            _ => ch_unknown += 1,
        }
    }

    let (vis_all, vis_ch) = auth::allowed_channels_for_action(&a.db, &user, "live:play").await?;
    let live_summary = a.live.summary(vis_all, &vis_ch).await;
    let active_shares = share::count_active(&a.db, vis_all, &vis_ch).await;
    let recent_audit = if authorize(&a, &h, "user:manage", "*").await.is_ok() {
        audit::recent(&a.db, 8).await
    } else {
        Vec::new()
    };

    Ok(Json(json!({
        "devices": {
            "total": devices.len(),
            "online": dev_online,
            "offline": dev_offline,
            "pending": dev_pending,
            "unconfigured": dev_unconfigured,
            "issues": sync_issues,
        },
        "channels": {
            "total": channels.len(),
            "online": ch_on,
            "offline": ch_off,
            "unknown": ch_unknown,
        },
        "live": live_summary,
        "shares": {
            "active": active_shares,
        },
        "sip": {
            "running": sip_info.is_some(),
            "listen": sip_info.as_ref().map(|(l, _)| l),
            "tcp": sip_info.as_ref().map(|(_, t)| *t).unwrap_or(false),
        },
        "recent_audit": recent_audit,
    })))
}
async fn check_zlm(State(a): State<App>, h: HeaderMap) -> Result<Json<zlm::Health>, Code> {
    authorize(&a, &h, "device:list", "*").await?;
    authorize(&a, &h, "device:add", "*").await?;
    Ok(Json(zlm::check().await))
}
fn router(a: App) -> Router {
    Router::new()
        .route("/api/v1/me", get(auth::me))
        .route("/api/v1/overview", get(overview))
        .route("/api/v1/audit-logs", get(audit::list))
        .route("/api/v1/shares", get(share::list).post(share::create))
        .route("/api/v1/shares/{id}/revoke", post(share::revoke))
        .route("/api/v1/public/share/start", post(share::public_start))
        .route("/api/v1/public/share/renew", post(share::public_renew))
        .route("/api/v1/public/share/webrtc", post(share::public_offer))
        .route("/api/v1/public/share/stop", post(share::public_stop))
        .route("/api/v1/devices/{id}/sip-logs", get(sip_logs))
        .route(
            "/api/v1/roles",
            get(auth::list_roles).post(auth::save_role),
        )
        .route("/api/v1/roles/{name}/delete", post(auth::delete_role))
        .route(
            "/api/v1/users",
            get(auth::list_users).post(auth::create_user),
        )
        .route(
            "/api/v1/users/{username}/access",
            post(auth::update_user_access),
        )
        .route("/api/v1/users/{username}/kick", post(auth::kick_user))
        .route("/api/v1/live-sessions/{id}/webrtc", post(live::offer))
        .route(
            "/api/v1/sip/config",
            get(sip::settings::get_config).post(sip::settings::save_config),
        )
        .route("/api/v1/live-sessions/{id}/ptz", post(sip::ptz::control))
        .route("/api/v1/live-sessions", get(live::list).post(live::start))
        .route("/api/v1/live-sessions/{id}/renew", post(live::renew))
        .route("/api/v1/live-sessions/{id}/stop", post(live::stop))
        .route("/api/v1/live-sessions/{id}/revoke", post(live::revoke))
        .route("/api/v1/media/check", post(check_zlm))
        .route("/api/v1/login", post(auth::login))
        .route("/api/v1/logout", post(logout))
        .route("/api/v1/channels", get(channels))
        .route("/api/v1/devices/{id}/catalog", post(sync_catalog))
        .route("/api/v1/devices", get(devices).post(add))
        .layer(middleware::from_fn(
            |req: axum::extract::Request, next: middleware::Next| async move {
                let h = req.headers();
                if !matches!(
                    h.get("host").and_then(|v| v.to_str().ok()),
                    Some("127.0.0.1:18080" | "localhost:18080")
                ) || (req.method() == "POST" && !h.get("x-wvp").is_some_and(|v| v == "1"))
                {
                    return Err(Code::FORBIDDEN);
                }
                let mut res = next.run(req).await;
                res.headers_mut()
                    .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
                Ok(res)
            },
        ))
        .route("/hooks/zlm/on_stream_changed", post(hook::changed))
        .route("/hooks/zlm/on_play", post(hook::play))
        .route("/hooks/zlm/on_flow_report", post(hook::flow_report))
        .route("/hooks/zlm/on_stream_none_reader", post(hook::none_reader))
        .with_state(a)
        .fallback_service(tower_http::services::ServeDir::new("web/dist"))
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args().nth(1).as_deref() == Some("--check-zlm") {
        let health = zlm::check().await;
        println!("{}", serde_json::to_string(&health)?);
        if health.status != "online" {
            return Err("ZLM check did not pass".into());
        }
        return Ok(());
    }
    std::fs::create_dir_all("data")?;
    let app = init("sqlite://data/wvp.db?mode=rwc").await?;
    let socket = tokio::net::TcpListener::bind("127.0.0.1:18080").await?;
    if let Err(e) = sip::start(app.db.clone(), app.presence.clone()).await {
        eprintln!("SIP disabled: {e}")
    }
    tokio::spawn({
        let live = app.live.clone();
        let db = app.db.clone();
        let presence = app.presence.clone();
        async move {
            let media = zlm::Media::load().await;
            let n = live.recover(db, presence, media).await;
            if n > 0 {
                eprintln!("Recovered {n} orphaned live dialog(s)");
            }
        }
    });
    println!("http://127.0.0.1:18080");
    axum::serve(socket, router(app)).await?;
    Ok(())
}

#[cfg(test)]
mod tests;
