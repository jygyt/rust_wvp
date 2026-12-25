//! Multi-instance signaling cluster leases with monotonic Fencing Tokens (`lease_epoch`)
//! and stream generation guards (`stream_gen`) to prevent split-brain writes and stale cleanup.

use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceLease {
    pub device_id: String,
    pub owner_instance: String,
    pub owner_addr: String,
    pub lease_epoch: i64,
    pub stream_gen: i64,
    pub expires_at: i64,
}

/// Bind a stream identifier to its owning lease generation so stale hooks/cleanup cannot kill a newer stream.
pub fn format_stream_with_gen(base: &str, stream_gen: i64) -> String {
    format!("{base}_g{}", stream_gen.max(0))
}

/// Extract `(base, stream_gen)` from a generation-tagged stream identifier.
pub fn parse_stream_generation(stream_id: &str) -> Option<(&str, i64)> {
    let (base, gen_s) = stream_id.rsplit_once("_g")?;
    if base.is_empty() || gen_s.is_empty() || !gen_s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let gen_v: i64 = gen_s.parse().ok()?;
    Some((base, gen_v))
}

/// Acquire a device ownership lease if absent/expired, or renew if already owned by `owner_instance`.
/// Monotonically increments `lease_epoch` and `stream_gen` whenever ownership transfers.
/// Returns `Ok(None)` if a different live instance currently holds the lease.
pub async fn acquire_device_lease(
    db: &SqlitePool,
    device_id: &str,
    owner_instance: &str,
    owner_addr: &str,
    ttl_secs: i64,
    now_epoch: i64,
) -> Result<Option<DeviceLease>, sqlx::Error> {
    let expires_at = now_epoch.saturating_add(ttl_secs.max(1));
    let mut tx = db.begin().await?;
    let cur = sqlx::query(
        "SELECT owner_instance,lease_epoch,stream_gen,expires_at FROM device_leases WHERE device_id=?",
    )
    .bind(device_id)
    .fetch_optional(&mut *tx)
    .await?;

    let lease = match cur {
        None => {
            sqlx::query(
                "INSERT INTO device_leases(device_id,owner_instance,owner_addr,lease_epoch,stream_gen,expires_at,updated) VALUES(?,?,?,1,1,?,CURRENT_TIMESTAMP)",
            )
            .bind(device_id)
            .bind(owner_instance)
            .bind(owner_addr)
            .bind(expires_at)
            .execute(&mut *tx)
            .await?;
            sqlx::query("UPDATE devices SET lease_epoch=1 WHERE id=? AND lease_epoch<1")
                .bind(device_id)
                .execute(&mut *tx)
                .await?;
            DeviceLease {
                device_id: device_id.to_owned(),
                owner_instance: owner_instance.to_owned(),
                owner_addr: owner_addr.to_owned(),
                lease_epoch: 1,
                stream_gen: 1,
                expires_at,
            }
        }
        Some(row) => {
            let cur_owner: String = row.get("owner_instance");
            let cur_epoch: i64 = row.get("lease_epoch");
            let cur_gen: i64 = row.get("stream_gen");
            let cur_exp: i64 = row.get("expires_at");
            if cur_owner == owner_instance {
                sqlx::query(
                    "UPDATE device_leases SET owner_addr=?,expires_at=?,updated=CURRENT_TIMESTAMP WHERE device_id=? AND owner_instance=? AND lease_epoch=?",
                )
                .bind(owner_addr)
                .bind(expires_at)
                .bind(device_id)
                .bind(owner_instance)
                .bind(cur_epoch)
                .execute(&mut *tx)
                .await?;
                DeviceLease {
                    device_id: device_id.to_owned(),
                    owner_instance: owner_instance.to_owned(),
                    owner_addr: owner_addr.to_owned(),
                    lease_epoch: cur_epoch,
                    stream_gen: cur_gen,
                    expires_at,
                }
            } else if cur_exp <= now_epoch {
                let next_epoch = cur_epoch + 1;
                let next_gen = cur_gen + 1;
                sqlx::query(
                    "UPDATE device_leases SET owner_instance=?,owner_addr=?,lease_epoch=?,stream_gen=?,expires_at=?,updated=CURRENT_TIMESTAMP WHERE device_id=? AND lease_epoch=?",
                )
                .bind(owner_instance)
                .bind(owner_addr)
                .bind(next_epoch)
                .bind(next_gen)
                .bind(expires_at)
                .bind(device_id)
                .bind(cur_epoch)
                .execute(&mut *tx)
                .await?;
                sqlx::query("UPDATE devices SET lease_epoch=? WHERE id=? AND lease_epoch<?")
                    .bind(next_epoch)
                    .bind(device_id)
                    .bind(next_epoch)
                    .execute(&mut *tx)
                    .await?;
                DeviceLease {
                    device_id: device_id.to_owned(),
                    owner_instance: owner_instance.to_owned(),
                    owner_addr: owner_addr.to_owned(),
                    lease_epoch: next_epoch,
                    stream_gen: next_gen,
                    expires_at,
                }
            } else {
                return Ok(None);
            }
        }
    };
    tx.commit().await?;
    Ok(Some(lease))
}

/// Transfer ownership immediately (e.g., detected node failure or device reconnect on another node)
/// while strictly incrementing `lease_epoch` and `stream_gen` to fence out the prior owner.
pub async fn force_takeover_device_lease(
    db: &SqlitePool,
    device_id: &str,
    new_owner: &str,
    new_addr: &str,
    ttl_secs: i64,
    now_epoch: i64,
) -> Result<DeviceLease, sqlx::Error> {
    let expires_at = now_epoch.saturating_add(ttl_secs.max(1));
    let mut tx = db.begin().await?;
    let cur: Option<(i64, i64)> =
        sqlx::query_as("SELECT lease_epoch,stream_gen FROM device_leases WHERE device_id=?")
            .bind(device_id)
            .fetch_optional(&mut *tx)
            .await?;
    let (next_epoch, next_gen) = match cur {
        Some((e, g)) => (e + 1, g + 1),
        None => (1, 1),
    };
    sqlx::query(
        "INSERT INTO device_leases(device_id,owner_instance,owner_addr,lease_epoch,stream_gen,expires_at,updated) VALUES(?,?,?,?,?,?,CURRENT_TIMESTAMP) ON CONFLICT(device_id) DO UPDATE SET owner_instance=excluded.owner_instance,owner_addr=excluded.owner_addr,lease_epoch=excluded.lease_epoch,stream_gen=excluded.stream_gen,expires_at=excluded.expires_at,updated=CURRENT_TIMESTAMP",
    )
    .bind(device_id)
    .bind(new_owner)
    .bind(new_addr)
    .bind(next_epoch)
    .bind(next_gen)
    .bind(expires_at)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE devices SET lease_epoch=? WHERE id=? AND lease_epoch<?")
        .bind(next_epoch)
        .bind(device_id)
        .bind(next_epoch)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(DeviceLease {
        device_id: device_id.to_owned(),
        owner_instance: new_owner.to_owned(),
        owner_addr: new_addr.to_owned(),
        lease_epoch: next_epoch,
        stream_gen: next_gen,
        expires_at,
    })
}

pub async fn resolve_device_owner(
    db: &SqlitePool,
    device_id: &str,
    now_epoch: i64,
) -> Result<Option<DeviceLease>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT device_id,owner_instance,owner_addr,lease_epoch,stream_gen,expires_at FROM device_leases WHERE device_id=? AND expires_at>?",
    )
    .bind(device_id)
    .bind(now_epoch)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|r| DeviceLease {
        device_id: r.get("device_id"),
        owner_instance: r.get("owner_instance"),
        owner_addr: r.get("owner_addr"),
        lease_epoch: r.get("lease_epoch"),
        stream_gen: r.get("stream_gen"),
        expires_at: r.get("expires_at"),
    }))
}

pub async fn list_active_leases(
    db: &SqlitePool,
    now_epoch: i64,
) -> Result<Vec<DeviceLease>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT device_id,owner_instance,owner_addr,lease_epoch,stream_gen,expires_at FROM device_leases WHERE expires_at>? ORDER BY device_id",
    )
    .bind(now_epoch)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| DeviceLease {
            device_id: r.get("device_id"),
            owner_instance: r.get("owner_instance"),
            owner_addr: r.get("owner_addr"),
            lease_epoch: r.get("lease_epoch"),
            stream_gen: r.get("stream_gen"),
            expires_at: r.get("expires_at"),
        })
        .collect())
}

/// Fenced write: only updates device status when `WHERE id=? AND lease_epoch=?` matches the active epoch.
pub async fn fenced_update_device_status(
    db: &SqlitePool,
    device_id: &str,
    epoch: i64,
    status: &str,
    reason: &str,
) -> Result<bool, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE devices SET device_status=?,device_reason=?,status_updated=CURRENT_TIMESTAMP WHERE id=? AND lease_epoch=?",
    )
    .bind(status)
    .bind(reason)
    .bind(device_id)
    .bind(epoch)
    .execute(db)
    .await?;
    Ok(res.rows_affected() == 1)
}

#[allow(clippy::too_many_arguments)]
pub async fn fenced_upsert_dialog(
    db: &SqlitePool,
    call_id: &str,
    channel_id: &str,
    device_id: &str,
    channel_code: &str,
    stream_id: &str,
    ssrc: &str,
    rtp_port: i64,
    epoch: i64,
    stream_gen: i64,
) -> Result<bool, sqlx::Error> {
    let mut tx = db.begin().await?;
    let current_epoch: Option<i64> =
        sqlx::query_scalar("SELECT lease_epoch FROM device_leases WHERE device_id=?")
            .bind(device_id)
            .fetch_optional(&mut *tx)
            .await?;
    if current_epoch != Some(epoch) {
        return Ok(false);
    }
    let res = sqlx::query(
        "INSERT INTO active_dialogs(call_id,channel_id,device_id,channel_code,stream_id,ssrc,rtp_port,from_header,to_header,remote_target,peer_addr,transport,cseq,established,lease_epoch,stream_gen,updated) VALUES(?,?,?,?,?,?,?,'','','','','UDP',1,1,?,?,CURRENT_TIMESTAMP) ON CONFLICT(call_id) DO UPDATE SET stream_id=excluded.stream_id,ssrc=excluded.ssrc,rtp_port=excluded.rtp_port,lease_epoch=excluded.lease_epoch,stream_gen=excluded.stream_gen,updated=CURRENT_TIMESTAMP WHERE active_dialogs.lease_epoch<=excluded.lease_epoch AND active_dialogs.stream_gen<=excluded.stream_gen",
    )
    .bind(call_id)
    .bind(channel_id)
    .bind(device_id)
    .bind(channel_code)
    .bind(stream_id)
    .bind(ssrc)
    .bind(rtp_port)
    .bind(epoch)
    .bind(stream_gen)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(res.rows_affected() == 1)
}

/// Fenced delete: prevents a stale instance's in-flight teardown from removing a newer epoch/generation dialog.
pub async fn fenced_cleanup_dialog(
    db: &SqlitePool,
    call_id: &str,
    epoch: i64,
    stream_gen: i64,
) -> Result<bool, sqlx::Error> {
    let res = sqlx::query(
        "DELETE FROM active_dialogs WHERE call_id=? AND lease_epoch=? AND stream_gen=?",
    )
    .bind(call_id)
    .bind(epoch)
    .bind(stream_gen)
    .execute(db)
    .await?;
    Ok(res.rows_affected() == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fencing_token_prevents_split_brain_and_stale_cleanup() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::init_sqlite_schema(&pool).await.unwrap();
        sqlx::query("INSERT INTO devices(id,name) VALUES('34020000001320000001','Cam1')")
            .execute(&pool)
            .await
            .unwrap();

        let l1 = acquire_device_lease(
            &pool,
            "34020000001320000001",
            "node-a",
            "127.0.0.1:18081",
            30,
            1000,
        )
        .await
        .unwrap()
        .expect("node-a should acquire initial lease");
        assert_eq!(l1.lease_epoch, 1);

        // Competing node-b cannot steal active lease via acquire
        assert!(
            acquire_device_lease(
                &pool,
                "34020000001320000001",
                "node-b",
                "127.0.0.1:18082",
                30,
                1010,
            )
            .await
            .unwrap()
            .is_none()
        );

        // node-a succeeds with epoch 1
        assert!(
            fenced_update_device_status(&pool, "34020000001320000001", l1.lease_epoch, "ON", "ok")
                .await
                .unwrap()
        );
        assert!(
            fenced_upsert_dialog(
                &pool,
                "call-1",
                "ch-1",
                "34020000001320000001",
                "34020000001320000101",
                &format_stream_with_gen("wvp_abc", l1.stream_gen),
                "0200000001",
                30000,
                l1.lease_epoch,
                l1.stream_gen,
            )
            .await
            .unwrap()
        );

        // Failover takeover moves ownership to node-b with monotonic epoch 2 and stream_gen 2
        let l2 = force_takeover_device_lease(
            &pool,
            "34020000001320000001",
            "node-b",
            "127.0.0.1:18082",
            30,
            1015,
        )
        .await
        .unwrap();
        assert!(l2.lease_epoch > l1.lease_epoch);
        assert!(l2.stream_gen > l1.stream_gen);

        // Stale node-a write with old epoch MUST be rejected
        assert!(
            !fenced_update_device_status(
                &pool,
                "34020000001320000001",
                l1.lease_epoch,
                "OFF",
                "stale",
            )
            .await
            .unwrap()
        );

        // node-b updates dialog to epoch 2 / gen 2; stale cleanup from node-a MUST NOT delete it
        assert!(
            fenced_upsert_dialog(
                &pool,
                "call-1",
                "ch-1",
                "34020000001320000001",
                "34020000001320000101",
                &format_stream_with_gen("wvp_abc", l2.stream_gen),
                "0200000002",
                30002,
                l2.lease_epoch,
                l2.stream_gen,
            )
            .await
            .unwrap()
        );
        assert!(
            !fenced_cleanup_dialog(&pool, "call-1", l1.lease_epoch, l1.stream_gen)
                .await
                .unwrap()
        );
        assert!(
            fenced_cleanup_dialog(&pool, "call-1", l2.lease_epoch, l2.stream_gen)
                .await
                .unwrap()
        );

        let gen_id = format_stream_with_gen("wvp_xyz", 7);
        assert_eq!(parse_stream_generation(&gen_id), Some(("wvp_xyz", 7)));
        assert_eq!(
            resolve_device_owner(&pool, "34020000001320000001", 1020)
                .await
                .unwrap()
                .unwrap()
                .owner_addr,
            "127.0.0.1:18082"
        );
    }
}
