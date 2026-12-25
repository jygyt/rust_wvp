use crate::{App, Code, auth, internal};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool};

pub async fn record(db: &SqlitePool, actor: &str, action: &str, target: &str, detail: &str) {
    let clean_detail: String = detail
        .chars()
        .filter(|c| !c.is_control())
        .take(240)
        .collect();
    let _ = sqlx::query(
        "INSERT INTO audit_logs(actor,action,target,detail) VALUES(?,?,?,?)",
    )
    .bind(actor)
    .bind(action)
    .bind(target)
    .bind(clean_detail)
    .execute(db)
    .await;
}

#[derive(Deserialize)]
pub struct Filter {
    #[serde(default)]
    actor: Option<String>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
}

pub async fn list(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<Filter>,
) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "user:manage", "*").await?;
    let limit = q.limit.unwrap_or(100).clamp(1, 200);
    let actor = q
        .actor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let action = q
        .action
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let rows = sqlx::query(
        "SELECT id,actor,action,target,detail,created FROM audit_logs WHERE (?1 IS NULL OR actor=?1) AND (?2 IS NULL OR action=?2) ORDER BY id DESC LIMIT ?3",
    )
    .bind(actor)
    .bind(action)
    .bind(limit)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    Ok(Json(Value::Array(
        rows.into_iter()
            .map(|r| {
                json!({
                    "id": r.get::<i64, _>("id"),
                    "actor": r.get::<String, _>("actor"),
                    "action": r.get::<String, _>("action"),
                    "target": r.get::<String, _>("target"),
                    "detail": r.get::<String, _>("detail"),
                    "created": r.get::<String, _>("created"),
                })
            })
            .collect(),
    )))
}

pub async fn recent(db: &SqlitePool, limit: i64) -> Vec<Value> {
    let Ok(rows) = sqlx::query(
        "SELECT id,actor,action,target,detail,created FROM audit_logs ORDER BY id DESC LIMIT ?",
    )
    .bind(limit.clamp(1, 50))
    .fetch_all(db)
    .await
    else {
        return Vec::new();
    };
    rows.into_iter()
        .map(|r| {
            json!({
                "id": r.get::<i64, _>("id"),
                "actor": r.get::<String, _>("actor"),
                "action": r.get::<String, _>("action"),
                "target": r.get::<String, _>("target"),
                "detail": r.get::<String, _>("detail"),
                "created": r.get::<String, _>("created"),
            })
        })
        .collect()
}
