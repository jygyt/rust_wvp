mod hook;
mod live;
mod sip;
mod store;
mod zlm;
use argon2::{
    Argon2, PasswordHash, PasswordHasher, PasswordVerifier,
    password_hash::{SaltString, rand_core::OsRng},
};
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
    if sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM admins)")
        .fetch_one(&db)
        .await?
    {
        let actions: Vec<String> =
            sqlx::query_scalar("SELECT DISTINCT action FROM grants WHERE account='admin'")
                .fetch_all(&db)
                .await?;
        auth.manager
            .set_permissions("admin", actions)
            .await
            .map_err(|_| sqlx::Error::Protocol("Permission initialization failed".into()))?;
    }
    let hook = match (
        std::env::var("WVP_HOOK_KEY"),
        std::env::var("WVP_HOOK_NODE"),
    ) {
        (Ok(k), Ok(n)) if k.len() >= 32 && !n.is_empty() => Some((k, n)),
        _ => None,
    };
    Ok(App {
        db,
        auth,
        presence: Default::default(),
        settings: Arc::new(sip::settings::Settings::new("data/sip.json".into())),
        live: Default::default(),
        hook,
    })
}
fn token(h: &HeaderMap) -> Result<TokenValue, Code> {
    h.get(header::COOKIE)
        .and_then(|c| c.to_str().ok())
        .and_then(|s| s.split(';').find_map(|p| p.trim().strip_prefix("wvp=")))
        .map(TokenValue::new)
        .ok_or(Code::UNAUTHORIZED)
}
async fn account(a: &App, h: &HeaderMap) -> Result<String, Code> {
    let t = token(h)?;
    let info = a
        .auth
        .manager
        .load_and_touch(&t)
        .await
        .map_err(|_| Code::UNAUTHORIZED)?;
    Ok(info.login_id.to_string())
}
async fn me(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    let setup: bool = sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM admins)")
        .fetch_one(&a.db)
        .await
        .map_err(internal)?;
    Ok(Json(
        json!({"setup":setup,"user":account(&a,&h).await.ok()}),
    ))
}
#[derive(Deserialize)]
struct Login {
    password: String,
    setup: bool,
}
async fn login(
    State(a): State<App>,
    Json(p): Json<Login>,
) -> Result<([(header::HeaderName, String); 1], Code), Code> {
    if !(12..=128).contains(&p.password.len()) {
        return Err(Code::BAD_REQUEST);
    }
    let saved: Option<String> = sqlx::query_scalar("SELECT hash FROM admins")
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?;
    if saved.is_none() != p.setup {
        return Err(Code::CONFLICT);
    }
    let hash = tokio::task::spawn_blocking(move || {
        let argon = Argon2::default();
        if let Some(hash) = saved {
            argon
                .verify_password(
                    p.password.as_bytes(),
                    &PasswordHash::new(&hash).map_err(internal)?,
                )
                .map_err(|_| Code::UNAUTHORIZED)?;
            Ok::<_, Code>(None)
        } else {
            Ok(Some(
                argon
                    .hash_password(p.password.as_bytes(), &SaltString::generate(&mut OsRng))
                    .map_err(internal)?
                    .to_string(),
            ))
        }
    })
    .await
    .map_err(internal)??;
    if let Some(hash) = hash {
        let mut tx = a.db.begin().await.map_err(internal)?;
        sqlx::query("INSERT INTO admins VALUES(1,?)")
            .bind(hash)
            .execute(&mut *tx)
            .await
            .map_err(|_| Code::CONFLICT)?;
        sqlx::query("INSERT INTO grants VALUES('admin','administrator','device:list','*'),('admin','administrator','device:add','*'),('admin','administrator','live:play','*'),('admin','administrator','ptz:control','*'),('admin','administrator','sip:configure','*')").execute(&mut *tx).await.map_err(internal)?;
        tx.commit().await.map_err(internal)?;
    }
    let actions: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT action FROM grants WHERE account='admin'")
            .fetch_all(&a.db)
            .await
            .map_err(internal)?;
    a.auth
        .manager
        .set_permissions("admin", actions)
        .await
        .map_err(internal)?;
    let t = a.auth.manager.login("admin").await.map_err(internal)?;
    Ok((
        [(
            header::SET_COOKIE,
            format!(
                "wvp={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=86400",
                t.as_str()
            ),
        )],
        Code::NO_CONTENT,
    ))
}
async fn logout(
    State(a): State<App>,
    h: HeaderMap,
) -> Result<[(header::HeaderName, &'static str); 1], Code> {
    a.live.logout(token(&h)?.as_str()).await;
    a.auth.manager.logout(&token(&h)?).await.map_err(internal)?;
    Ok([(
        header::SET_COOKIE,
        "wvp=; Max-Age=0; Path=/; HttpOnly; SameSite=Strict",
    )])
}
async fn authorize(a: &App, h: &HeaderMap, action: &str, scope: &str) -> Result<String, Code> {
    let user = account(a, h).await?;
    let allowed = a
        .auth
        .manager
        .get_permissions(&user)
        .await
        .map_err(internal)?;
    let grant: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM grants WHERE account=? AND action=? AND scope IN ('*',?))",
    )
    .bind(&user)
    .bind(action)
    .bind(scope)
    .fetch_one(&a.db)
    .await
    .map_err(internal)?;
    if grant && allowed.iter().any(|v| v == action) {
        Ok(user)
    } else {
        Err(Code::FORBIDDEN)
    }
}
async fn devices(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    authorize(&a, &h, "device:list", "*").await?;
    let rows: Vec<(String, String, String)> =
        sqlx::query_as("SELECT id,name,created FROM devices ORDER BY rowid DESC")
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
    authorize(&a, &h, "device:list", "*").await?;
    let rows=sqlx::query("SELECT channel_id,device_id,code,name,parent,status,updated FROM channels ORDER BY device_id,code")
        .fetch_all(&a.db).await.map_err(internal)?;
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
    authorize(&a, &h, "device:list", "*").await?;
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
    authorize(&a, &h, "device:add", &d.id).await?;
    if d.id.len() != 20
        || !d.id.bytes().all(|b| b.is_ascii_digit())
        || !(1..=80).contains(&d.name.trim().chars().count())
    {
        return Err(Code::BAD_REQUEST);
    }
    let r = sqlx::query("INSERT INTO devices(id,name) VALUES(?,?) ON CONFLICT DO NOTHING")
        .bind(d.id)
        .bind(d.name.trim())
        .execute(&a.db)
        .await
        .map_err(internal)?;
    if r.rows_affected() == 0 {
        Err(Code::CONFLICT)
    } else {
        Ok(Code::CREATED)
    }
}
async fn check_zlm(State(a): State<App>, h: HeaderMap) -> Result<Json<zlm::Health>, Code> {
    authorize(&a, &h, "device:list", "*").await?;
    authorize(&a, &h, "device:add", "*").await?;
    Ok(Json(zlm::check().await))
}
fn router(a: App) -> Router {
    Router::new()
        .route("/api/v1/me", get(me))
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
        .route("/api/v1/login", post(login))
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
