//! Audit log HTTP route (SQLite storage helpers live in `wvp_storage`).
use crate::{App, Code, auth, internal};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
pub use wvp_storage::{audit_recent_db as recent, audit_record_db as record};

#[derive(Deserialize)]
pub struct Filter {
    #[serde(default)]
    actor: Option<String>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    page: Option<usize>,
    #[serde(default)]
    page_size: Option<usize>,
}

fn escape_like_bang(raw: &str) -> String {
    format!(
        "%{}%",
        raw.to_ascii_lowercase()
            .replace('!', "!!")
            .replace('%', "!%")
            .replace('_', "!_")
    )
}

pub async fn list(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<Filter>,
) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "user:manage", "*").await?;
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
    let kw_pat = q
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(escape_like_bang);

    let paginated = q.page.is_some() || q.page_size.is_some();
    if paginated {
        let page_size = q.page_size.unwrap_or(50).clamp(1, 200);
        let page = q.page.unwrap_or(1).max(1);
        let offset = (page - 1).saturating_mul(page_size) as i64;
        let total: i64 = wvp_storage::db::query_scalar(
            "SELECT COUNT(*) FROM audit_logs WHERE (?1 IS NULL OR actor=?1) AND (?2 IS NULL OR action=?2) AND (?3 IS NULL OR LOWER(actor) LIKE ?3 ESCAPE '!' OR LOWER(action) LIKE ?3 ESCAPE '!' OR LOWER(target) LIKE ?3 ESCAPE '!' OR LOWER(detail) LIKE ?3 ESCAPE '!')",
        )
        .bind(actor)
        .bind(action)
        .bind(kw_pat.as_deref())
        .fetch_one(&a.db)
        .await
        .map_err(internal)?;
        let rows = wvp_storage::db::query(
            "SELECT id,actor,action,target,detail,created FROM audit_logs WHERE (?1 IS NULL OR actor=?1) AND (?2 IS NULL OR action=?2) AND (?3 IS NULL OR LOWER(actor) LIKE ?3 ESCAPE '!' OR LOWER(action) LIKE ?3 ESCAPE '!' OR LOWER(target) LIKE ?3 ESCAPE '!' OR LOWER(detail) LIKE ?3 ESCAPE '!') ORDER BY id DESC LIMIT ?4 OFFSET ?5",
        )
        .bind(actor)
        .bind(action)
        .bind(kw_pat.as_deref())
        .bind(page_size as i64)
        .bind(offset)
        .fetch_all(&a.db)
        .await
        .map_err(internal)?;
        let items: Vec<Value> = rows
            .into_iter()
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
            .collect();
        return Ok(Json(json!({
            "items": items,
            "total": total,
            "page": page,
            "page_size": page_size,
        })));
    }

    let limit = q.limit.unwrap_or(100).clamp(1, 200);
    let rows = wvp_storage::db::query(
        "SELECT id,actor,action,target,detail,created FROM audit_logs WHERE (?1 IS NULL OR actor=?1) AND (?2 IS NULL OR action=?2) AND (?3 IS NULL OR LOWER(actor) LIKE ?3 ESCAPE '!' OR LOWER(action) LIKE ?3 ESCAPE '!' OR LOWER(target) LIKE ?3 ESCAPE '!' OR LOWER(detail) LIKE ?3 ESCAPE '!') ORDER BY id DESC LIMIT ?4",
    )
    .bind(actor)
    .bind(action)
    .bind(kw_pat.as_deref())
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
