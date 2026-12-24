use super::*;
use axum::{body::Body, http::Request, response::Response};
use tower::ServiceExt;
async fn call(a: &App, route: &str, cookie: &str, p: Option<Value>) -> Response {
    let request = Request::builder()
        .method(if p.is_some() { "POST" } else { "GET" })
        .uri(format!("/api/v1/{route}"))
        .header("host", "127.0.0.1:18080")
        .header("Content-Type", "application/json")
        .header("x-wvp", "1")
        .header("Cookie", cookie)
        .body(Body::from(p.map(|v| v.to_string()).unwrap_or_default()))
        .unwrap();
    router(a.clone()).oneshot(request).await.unwrap()
}
#[tokio::test]
async fn lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/test.db?mode=rwc", dir.path().display());
    let a = init(&url).await.unwrap();
    assert_eq!(call(&a, "devices", "", None).await.status(), 401);
    assert_eq!(call(&a, "channels", "", None).await.status(), 401);
    assert_eq!(
        call(&a, "live-sessions", "", Some(json!({"channel_id":"none"})))
            .await
            .status(),
        401
    );
    let login = json!({"password":"Test-only-credential","setup":true});
    let r = call(&a, "login", "", Some(login.clone())).await;
    assert_eq!(r.status(), 204);
    let c = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    assert_eq!(call(&a, "login", "", Some(login)).await.status(), 409);
    let device = json!({"id":"34020000001320000001","name":"测试"});
    assert_eq!(
        call(&a, "devices", c, Some(device.clone())).await.status(),
        201
    );
    assert_eq!(
        call(&a, "live-sessions", c, Some(json!({"channel_id":"none"})))
            .await
            .status(),
        404
    );
    let sync = "devices/34020000001320000001/catalog";
    assert_eq!(call(&a, sync, c, Some(json!({}))).await.status(), 409);
    assert_eq!(call(&a, "channels", c, None).await.status(), 200);
    a.db.close().await;
    let a = init(&url).await.unwrap();
    assert_eq!(call(&a, "devices", c, None).await.status(), 200);
    assert_eq!(
        call(&a, "devices", c, Some(device.clone())).await.status(),
        409
    );
    sqlx::query("UPDATE grants SET scope='other' WHERE action='device:add'")
        .execute(&a.db)
        .await
        .unwrap();
    assert_eq!(call(&a, "devices", c, Some(device)).await.status(), 403);
    assert_eq!(call(&a, sync, c, Some(json!({}))).await.status(), 403);
    assert_eq!(call(&a, "logout", c, Some(json!({}))).await.status(), 200);
    assert_eq!(call(&a, "devices", c, None).await.status(), 401);
}

#[tokio::test]
async fn sqlite_index() {
    use sa_token_adapter::storage::SaStorage;
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("schema.sql"))
        .execute(&pool)
        .await
        .unwrap();
    let s = store::Store(pool);
    for v in ["a", "b", "a"] {
        s.list_push("ids", v, true, None).await.unwrap();
    }
    assert_eq!(s.list_range("ids", 0, None).await.unwrap(), ["a", "b"]);
    assert!(s.list_remove("ids", "a").await.unwrap());
    assert_eq!(s.list_len("ids").await.unwrap(), 1);
    s.expire("ids", std::time::Duration::ZERO).await.unwrap();
    assert_eq!(s.list_len("ids").await.unwrap(), 0);
}
