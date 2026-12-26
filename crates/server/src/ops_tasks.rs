//! Unified Task Center, RBAC-checked batch operations (`ops_tasks`), and
//! multi-channel synchronized cloud timeline endpoint.
use crate::{App, Code, audit, auth, internal};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use wvp_storage::DbPool;

pub(crate) async fn record_ops_task(
    db: &DbPool,
    kind: &str,
    title: &str,
    actor: &str,
    succeeded: usize,
    failed: usize,
    details: &[Value],
) -> String {
    let total = succeeded.saturating_add(failed);
    let id = format!("{:016x}", rand::random::<u64>());
    let status = if failed == 0 {
        "completed"
    } else if succeeded == 0 && total > 0 {
        "failed"
    } else {
        "partial"
    };
    let detail_json = serde_json::to_string(details).unwrap_or_else(|_| "[]".into());
    let _ = wvp_storage::db::query(
        "INSERT INTO ops_tasks(id,kind,title,actor,status,total,succeeded,failed,detail_json,finished_at) VALUES(?,?,?,?,?,?,?,?,?,CURRENT_TIMESTAMP)",
    )
    .bind(&id)
    .bind(kind)
    .bind(title)
    .bind(actor)
    .bind(status)
    .bind(total as i64)
    .bind(succeeded as i64)
    .bind(failed as i64)
    .bind(&detail_json)
    .execute(db)
    .await;
    id
}

pub async fn list_tasks(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let is_mgr = auth::authorize(&a, &h, "user:manage", "*").await.is_ok();
    let (all_ch, allowed_ch) = auth::allowed_channels_for_action(&a.db, &user, "device:list").await?;

    let ops_rows = if is_mgr {
        wvp_storage::db::query(
            "SELECT id,kind,title,actor,status,total,succeeded,failed,detail_json,created,finished_at FROM ops_tasks ORDER BY created DESC, id DESC LIMIT 500",
        )
        .fetch_all(&a.db)
        .await
        .map_err(internal)?
    } else {
        wvp_storage::db::query(
            "SELECT id,kind,title,actor,status,total,succeeded,failed,detail_json,created,finished_at FROM ops_tasks WHERE actor=? ORDER BY created DESC, id DESC LIMIT 500",
        )
        .bind(&user)
        .fetch_all(&a.db)
        .await
        .map_err(internal)?
    };
    let ops_total_count: i64 = if is_mgr {
        wvp_storage::db::query_scalar("SELECT COUNT(*) FROM ops_tasks")
            .fetch_one(&a.db)
            .await
            .unwrap_or(ops_rows.len() as i64)
    } else {
        wvp_storage::db::query_scalar("SELECT COUNT(*) FROM ops_tasks WHERE actor=?")
            .bind(&user)
            .fetch_one(&a.db)
            .await
            .unwrap_or(ops_rows.len() as i64)
    };
    let ops_tasks: Vec<Value> = ops_rows
        .into_iter()
        .map(|r| {
            let raw_det: String = r.get("detail_json");
            let details: Value = serde_json::from_str(&raw_det).unwrap_or_else(|_| json!([]));
            json!({
                "id": r.get::<String, _>("id"),
                "kind": r.get::<String, _>("kind"),
                "title": r.get::<String, _>("title"),
                "actor": r.get::<String, _>("actor"),
                "status": r.get::<String, _>("status"),
                "total": r.get::<i64, _>("total"),
                "succeeded": r.get::<i64, _>("succeeded"),
                "failed": r.get::<i64, _>("failed"),
                "details": details,
                "created": r.get::<String, _>("created"),
                "finished_at": r.get::<Option<String>, _>("finished_at"),
            })
        })
        .collect();

    let dl_rows = wvp_storage::db::query(
        "SELECT d.id,d.channel_id,COALESCE(c.name,d.channel_id) AS channel_name,d.start_time,d.end_time,d.speed,d.status,d.progress,d.file_size,d.created_by,d.error,d.created FROM download_tasks d LEFT JOIN channels c ON c.channel_id=d.channel_id ORDER BY d.created DESC, d.id DESC LIMIT 500",
    )
    .fetch_all(&a.db)
    .await
    .unwrap_or_default();
    let downloads: Vec<Value> = dl_rows
        .into_iter()
        .filter_map(|r| {
            let ch_id: String = r.get("channel_id");
            let created_by: String = r.get("created_by");
            if !is_mgr && created_by != user && !(all_ch || allowed_ch.contains(&ch_id)) {
                return None;
            }
            Some(json!({
                "id": r.get::<String, _>("id"),
                "channel_id": ch_id,
                "channel_name": r.get::<String, _>("channel_name"),
                "start_time": r.get::<String, _>("start_time"),
                "end_time": r.get::<String, _>("end_time"),
                "speed": r.get::<i64, _>("speed"),
                "status": r.get::<String, _>("status"),
                "progress": r.get::<i64, _>("progress"),
                "file_size": r.get::<i64, _>("file_size"),
                "created_by": created_by,
                "error": r.get::<String, _>("error"),
                "created": r.get::<String, _>("created"),
            }))
        })
        .collect();

    let s3_rows = if is_mgr {
        wvp_storage::db::query(
            "SELECT j.record_id,j.object_key,j.status,j.attempts,j.last_error,j.updated,COALESCE(c.file_name,'') AS file_name FROM s3_upload_jobs j LEFT JOIN cloud_records c ON c.id=j.record_id ORDER BY j.updated DESC LIMIT 500",
        )
        .fetch_all(&a.db)
        .await
        .unwrap_or_default()
    } else {
        Vec::new()
    };
    let s3_total_count: i64 = if is_mgr {
        wvp_storage::db::query_scalar("SELECT COUNT(*) FROM s3_upload_jobs")
            .fetch_one(&a.db)
            .await
            .unwrap_or(s3_rows.len() as i64)
    } else {
        0
    };
    let s3_jobs: Vec<Value> = s3_rows
        .into_iter()
        .map(|r| {
            json!({
                "record_id": r.get::<String, _>("record_id"),
                "file_name": r.get::<String, _>("file_name"),
                "object_key": r.get::<String, _>("object_key"),
                "status": r.get::<String, _>("status"),
                "attempts": r.get::<i64, _>("attempts"),
                "last_error": r.get::<String, _>("last_error"),
                "updated": r.get::<String, _>("updated"),
            })
        })
        .collect();

    let running = ops_tasks
        .iter()
        .filter(|t| t["status"] == "running")
        .count()
        + downloads
            .iter()
            .filter(|d| matches!(d["status"].as_str(), Some("starting" | "downloading")))
            .count()
        + s3_jobs
            .iter()
            .filter(|j| matches!(j["status"].as_str(), Some("pending" | "retrying")))
            .count();
    let failed = ops_tasks
        .iter()
        .filter(|t| matches!(t["status"].as_str(), Some("failed" | "partial")))
        .count()
        + downloads
            .iter()
            .filter(|d| d["status"] == "failed")
            .count()
        + s3_jobs.iter().filter(|j| j["status"] == "failed").count();

    Ok(Json(json!({
        "ops_tasks": ops_tasks,
        "downloads": downloads,
        "s3_jobs": s3_jobs,
        "summary": {
            "ops_count": ops_total_count,
            "downloads_count": downloads.len(),
            "s3_count": s3_total_count,
            "running": running,
            "failed": failed,
        }
    })))
}

#[derive(Deserialize)]
pub struct BatchOpsInput {
    kind: String,
    #[serde(default)]
    device_ids: Vec<String>,
}

pub async fn run_batch_ops(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<BatchOpsInput>,
) -> Result<(Code, Json<Value>), Code> {
    let actor = auth::has_any_role_with_action(&a, &h, "device:add").await?;
    let kind = p.kind.trim();
    let title = match kind {
        "catalog_sync" => "批量同步国标目录",
        "info_sync" => "批量刷新设备信息",
        "subscribe_catalog" => "批量订阅目录变更",
        "subscribe_alarm" => "批量订阅设备告警",
        "subscribe_position" => "批量订阅定位轨迹",
        "s3_sync" => "触发 S3/MinIO 归档同步",
        _ => return Err(Code::BAD_REQUEST),
    };

    if kind == "s3_sync" {
        auth::authorize(&a, &h, "user:manage", "*").await?;
        let root = a.cloud_record.record_root().await;
        let rep = crate::s3_archive::sync_queue_and_cleanup(&a.db, &root, true).await;
        let uploaded = rep["uploaded"].as_u64().unwrap_or(0) as usize;
        let failed = rep["failed"].as_u64().unwrap_or(0) as usize;
        let details = vec![rep];
        let id = record_ops_task(
            &a.db,
            kind,
            title,
            &actor,
            uploaded,
            failed,
            &details,
        )
        .await;
        audit::record(
            &a.db,
            &actor,
            "ops.task.run",
            &id,
            &format!("kind={kind} ok={uploaded} fail={failed}"),
        )
        .await;
        return Ok((
            Code::OK,
            Json(json!({
                "id": id,
                "kind": kind,
                "title": title,
                "total": uploaded + failed,
                "succeeded": uploaded,
                "failed": failed,
                "details": details,
            })),
        ));
    }

    if p.device_ids.is_empty() || p.device_ids.len() > 200 {
        return Err(Code::BAD_REQUEST);
    }

    let mut succeeded = 0usize;
    let mut failed = 0usize;
    let mut details = Vec::with_capacity(p.device_ids.len());

    for raw_id in &p.device_ids {
        let dev_id = raw_id.trim();
        if dev_id.len() != 20 || !dev_id.bytes().all(|b| b.is_ascii_digit()) {
            failed += 1;
            details.push(json!({"device_id": dev_id, "result": "invalid_id"}));
            continue;
        }
        if auth::authorize(&a, &h, "device:add", dev_id).await.is_err() {
            failed += 1;
            details.push(json!({"device_id": dev_id, "result": "denied"}));
            continue;
        }
        let queued = {
            let mut st = a.presence.write().await;
            match kind {
                "catalog_sync" => st.request_sync(dev_id),
                "info_sync" => st.request_info(dev_id),
                "subscribe_catalog" => st.request_subscribe(dev_id),
                "subscribe_alarm" => st.request_alarm_subscribe(dev_id),
                "subscribe_position" => st.request_position_subscribe(dev_id, 30),
                _ => false,
            }
        };
        if queued {
            succeeded += 1;
            details.push(json!({"device_id": dev_id, "result": "queued"}));
        } else {
            failed += 1;
            details.push(json!({"device_id": dev_id, "result": "offline"}));
        }
    }

    let total = p.device_ids.len();
    let id = record_ops_task(
        &a.db,
        kind,
        title,
        &actor,
        succeeded,
        failed,
        &details,
    )
    .await;
    audit::record(
        &a.db,
        &actor,
        "ops.task.run",
        &id,
        &format!("kind={kind} total={total} ok={succeeded} fail={failed}"),
    )
    .await;

    Ok((
        Code::OK,
        Json(json!({
            "id": id,
            "kind": kind,
            "title": title,
            "total": total,
            "succeeded": succeeded,
            "failed": failed,
            "details": details,
        })),
    ))
}

#[derive(Deserialize, Default)]
pub struct MultiTimelineQuery {
    #[serde(default)]
    channel_ids: String,
    #[serde(default)]
    start: Option<i64>,
    #[serde(default)]
    end: Option<i64>,
}

pub async fn multi_cloud_timeline(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<MultiTimelineQuery>,
) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "live:play").await?;
    let (all_ch, allowed_ch) = auth::allowed_channels_for_action(&a.db, &user, "live:play").await?;
    let ids: Vec<String> = q
        .channel_ids
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .take(8)
        .map(str::to_owned)
        .collect();
    if ids.is_empty() {
        return Ok(Json(json!({"tracks": []})));
    }
    let start_epoch = q.start.unwrap_or(0);
    let end_epoch = q.end.unwrap_or(i64::MAX);

    let mut tracks = Vec::new();
    for ch_id in ids {
        if !all_ch && !allowed_ch.contains(&ch_id) {
            continue;
        }
        let ch_name: String =
            wvp_storage::db::query_scalar("SELECT name FROM channels WHERE channel_id=?")
                .bind(&ch_id)
                .fetch_optional(&a.db)
                .await
                .map_err(internal)?
                .unwrap_or_else(|| ch_id.clone());
        let rows = wvp_storage::db::query(
            "SELECT id,file_name,file_size,start_time,duration,storage_kind FROM cloud_records WHERE channel_id=? AND (start_time + duration) >= ? AND start_time <= ? ORDER BY start_time ASC LIMIT 500",
        )
        .bind(&ch_id)
        .bind(start_epoch)
        .bind(end_epoch)
        .fetch_all(&a.db)
        .await
        .map_err(internal)?;
        let segments: Vec<Value> = rows
            .into_iter()
            .map(|r| {
                let st: i64 = r.get("start_time");
                let dur: i64 = r.get("duration");
                json!({
                    "id": r.get::<String, _>("id"),
                    "file_name": r.get::<String, _>("file_name"),
                    "file_size": r.get::<i64, _>("file_size"),
                    "start_time": st,
                    "end_time": st + dur.max(1),
                    "duration": dur,
                    "storage_kind": r.get::<String, _>("storage_kind"),
                })
            })
            .collect();
        tracks.push(json!({
            "channel_id": ch_id,
            "channel_name": ch_name,
            "segments": segments,
        }));
    }
    Ok(Json(json!({ "tracks": tracks })))
}
