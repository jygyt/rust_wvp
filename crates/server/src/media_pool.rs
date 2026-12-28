//! Multi-ZLM node pool management, health probing, baseline auto-config,
//! weighted load balancing, capacity reservation, failover retry,
//! consecutive-failure degraded protection, maintenance mode, and multi-network routing.
use crate::{
    App, Code, audit, auth, internal, sip,
    zlm::{Media, RtpMode, parse_legacy_config},
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::HeaderMap,
};
use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    net::Ipv4Addr,
    path::Path as FsPath,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use wvp_storage::DbPool;

pub const DEFAULT_FAIL_THRESHOLD: i64 = 3;

#[derive(Default, Clone)]
pub struct MediaPool {
    rr: Arc<AtomicU64>,
    pub(crate) admission: Arc<tokio::sync::Mutex<()>>,
    reservations: Arc<StdMutex<HashMap<String, usize>>>,
}

/// RAII capacity reservation held during session startup (ZLM/SIP I/O)
/// so concurrent requests do not oversubscribe a node before telemetry refreshes.
pub struct SlotReservation {
    node_id: String,
    reservations: Arc<StdMutex<HashMap<String, usize>>>,
}

impl Drop for SlotReservation {
    fn drop(&mut self) {
        if self.node_id.is_empty() {
            return;
        }
        if let Ok(mut map) = self.reservations.lock()
            && let Some(cnt) = map.get_mut(&self.node_id)
        {
            if *cnt <= 1 {
                map.remove(&self.node_id);
            } else {
                *cnt -= 1;
            }
        }
    }
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn valid_node_id(s: &str) -> bool {
    (2..=48).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Accepts built-in zones (`lan`, `wan`, `vpn`, `gatekeeper`) as well as custom
/// lowercase site/VLAN identifiers (e.g., `zone-a`, `vlan-50`, `site_east`).
pub(crate) fn valid_zone(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn valid_http_url(raw: &str, allow_plain_http: bool) -> bool {
    let Ok(u) = Url::parse(raw) else {
        return false;
    };
    (u.scheme() == "https" || (u.scheme() == "http" && allow_plain_http))
        && u.host_str().is_some()
        && u.username().is_empty()
        && u.password().is_none()
        && u.query().is_none()
        && u.fragment().is_none()
        && u.path() == "/"
}

fn valid_optional_origin(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return true;
    }
    let Ok(u) = Url::parse(s) else {
        return false;
    };
    matches!(u.scheme(), "http" | "https")
        && u.host_str().is_some()
        && u.username().is_empty()
        && u.password().is_none()
        && u.query().is_none()
        && u.fragment().is_none()
}

fn valid_optional_ipv4(raw: &str) -> bool {
    let s = raw.trim();
    s.is_empty() || s.parse::<Ipv4Addr>().is_ok()
}

pub(crate) fn mask_secret(s: &str) -> String {
    if s.len() <= 6 {
        "****".into()
    } else {
        format!("{}****{}", &s[..3], &s[s.len() - 3..])
    }
}

#[derive(Clone)]
pub(crate) struct NodeRow {
    id: String,
    name: String,
    url: String,
    secret: String,
    allow_plain_http: bool,
    rtp_ip: String,
    rtp_mode: String,
    strict_ssrc: bool,
    rtp_port_min: i64,
    rtp_port_max: i64,
    max_streams: i64,
    weight: i64,
    network_zone: String,
    play_domain: String,
    webrtc_ice_ip: String,
    hook_base_url: String,
    enabled: bool,
    maintenance: bool,
    auto_config: bool,
    status: String,
    consecutive_failures: i64,
    fail_threshold: i64,
    zlm_node_id: String,
    active_streams: i64,
    bandwidth_kbps: i64,
    rtp_ports_used: i64,
    disk_usage_pct: f64,
    last_error: String,
    last_seen: Option<i64>,
    created: String,
    updated: String,
}

#[derive(Clone)]
pub(crate) struct RouteRow {
    zone: String,
    sdp_ip: String,
    play_base_url: String,
    webrtc_ice_ip: String,
    cascade_ip: String,
}

pub struct ResolvedRoute {
    pub node_id: String,
    pub node_name: String,
    pub zone: String,
    pub sdp_ip: Ipv4Addr,
    pub play_base_url: String,
    pub webrtc_ice_ip: String,
    pub cascade_ip: String,
    pub zone_matched: bool,
}

fn map_node(r: wvp_storage::DbRow) -> NodeRow {
    NodeRow {
        id: r.get("id"),
        name: r.get("name"),
        url: r.get("url"),
        secret: r.get("secret"),
        allow_plain_http: r.get::<i64, _>("allow_plain_http") != 0,
        rtp_ip: r.get("rtp_ip"),
        rtp_mode: r.get("rtp_mode"),
        strict_ssrc: r.get::<i64, _>("strict_ssrc") != 0,
        rtp_port_min: r.get("rtp_port_min"),
        rtp_port_max: r.get("rtp_port_max"),
        max_streams: r.get("max_streams"),
        weight: r.get("weight"),
        network_zone: r.get("network_zone"),
        play_domain: r.get("play_domain"),
        webrtc_ice_ip: r.get("webrtc_ice_ip"),
        hook_base_url: r.get("hook_base_url"),
        enabled: r.get::<i64, _>("enabled") != 0,
        maintenance: r.get::<i64, _>("maintenance") != 0,
        auto_config: r.get::<i64, _>("auto_config") != 0,
        status: r.get("status"),
        consecutive_failures: r.get("consecutive_failures"),
        fail_threshold: r.get::<i64, _>("fail_threshold").clamp(1, 10),
        zlm_node_id: r.get("zlm_node_id"),
        active_streams: r.get("active_streams"),
        bandwidth_kbps: r.get("bandwidth_kbps"),
        rtp_ports_used: r.get("rtp_ports_used"),
        disk_usage_pct: r.get("disk_usage_pct"),
        last_error: r.get("last_error"),
        last_seen: r.get("last_seen"),
        created: r.get("created"),
        updated: r.get("updated"),
    }
}

pub(crate) async fn load_all_nodes(db: &DbPool) -> Result<Vec<NodeRow>, sqlx::Error> {
    let rows = wvp_storage::db::query("SELECT * FROM media_nodes ORDER BY created ASC, id ASC")
        .fetch_all(db)
        .await?;
    Ok(rows.into_iter().map(map_node).collect())
}

async fn load_node(db: &DbPool, id: &str) -> Result<Option<NodeRow>, sqlx::Error> {
    let row = wvp_storage::db::query("SELECT * FROM media_nodes WHERE id=?")
        .bind(id)
        .fetch_optional(db)
        .await?;
    Ok(row.map(map_node))
}

pub(crate) async fn load_routes(db: &DbPool, node_id: &str) -> Vec<RouteRow> {
    wvp_storage::db::query(
        "SELECT zone,sdp_ip,play_base_url,webrtc_ice_ip,cascade_ip FROM network_routes WHERE node_id=? ORDER BY zone",
    )
    .bind(node_id)
    .fetch_all(db)
    .await
    .unwrap_or_default()
    .into_iter()
    .map(|r| RouteRow {
        zone: r.get("zone"),
        sdp_ip: r.get("sdp_ip"),
        play_base_url: r.get("play_base_url"),
        webrtc_ice_ip: r.get("webrtc_ice_ip"),
        cascade_ip: r.get("cascade_ip"),
    })
    .collect()
}

fn build_base_media(node: &NodeRow) -> Option<Media> {
    let rtp_ip = node.rtp_ip.trim().parse::<Ipv4Addr>().ok();
    let mode = RtpMode::parse(&node.rtp_mode).unwrap_or_default();
    Media::from_config(
        &node.url,
        &node.secret,
        node.allow_plain_http,
        rtp_ip,
        mode,
        node.strict_ssrc,
    )
}

fn resolve_for_node(node: &NodeRow, routes: &[RouteRow], zone: &str) -> Option<ResolvedRoute> {
    let route = routes.iter().find(|r| r.zone == zone);
    let zone_matched = node.network_zone == zone || route.is_some();
    let url_ip = Url::parse(&node.url)
        .ok()
        .and_then(|u| u.host_str()?.parse::<Ipv4Addr>().ok());
    let sdp_ip = route
        .and_then(|r| r.sdp_ip.trim().parse::<Ipv4Addr>().ok())
        .or_else(|| node.rtp_ip.trim().parse::<Ipv4Addr>().ok())
        .or(url_ip)?;
    let play_base_url = route
        .map(|r| r.play_base_url.trim())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let d = node.play_domain.trim();
            (!d.is_empty()).then_some(d)
        })
        .unwrap_or(&node.url)
        .to_owned();
    let webrtc_ice_ip = route
        .map(|r| r.webrtc_ice_ip.trim())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let w = node.webrtc_ice_ip.trim();
            (!w.is_empty()).then_some(w)
        })
        .unwrap_or("")
        .to_owned();
    let cascade_ip = route
        .map(|r| r.cascade_ip.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| sdp_ip.to_string());
    Some(ResolvedRoute {
        node_id: node.id.clone(),
        node_name: node.name.clone(),
        zone: zone.to_owned(),
        sdp_ip,
        play_base_url,
        webrtc_ice_ip,
        cascade_ip,
        zone_matched,
    })
}

fn build_routed_media(
    node: &NodeRow,
    resolved: &ResolvedRoute,
    rtp_mode_override: Option<RtpMode>,
    strict_ssrc_override: Option<bool>,
) -> Option<Media> {
    let base = build_base_media(node)?;
    Some(
        base.with_network_endpoints(
            node.id.clone(),
            resolved.sdp_ip,
            Some(&resolved.play_base_url),
            (!resolved.webrtc_ice_ip.is_empty()).then_some(resolved.webrtc_ice_ip.clone()),
        )
        .with_overrides(rtp_mode_override, strict_ssrc_override),
    )
}

pub(crate) async fn detach_node_proxies(db: &DbPool, node_id: &str) -> Result<(), Code> {
    let mut tx = db.begin().await.map_err(internal)?;
    // Queue the old key before releasing the binding. A pending manual cleanup
    // already has a retry path and must retain its original binding.
    wvp_storage::db::query(
        "INSERT INTO pending_proxy_stops(node_id,proxy_key,proxy_id,network_zone)
         SELECT zlm_node,proxy_key,id,network_zone FROM stream_proxies
         WHERE zlm_node=? AND proxy_key<>'' AND status<>'stop_pending'
         ON CONFLICT(node_id,proxy_key) DO NOTHING",
    )
    .bind(node_id)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    wvp_storage::db::query(
        "UPDATE stream_proxies SET zlm_node='',proxy_key='',retry_at=0,
         status=CASE WHEN status='paused' THEN 'paused' WHEN enabled=0 THEN 'disabled'
         WHEN on_demand=0 THEN 'reconnecting' ELSE 'idle' END,updated=CURRENT_TIMESTAMP
         WHERE zlm_node=? AND status<>'stop_pending'",
    )
    .bind(node_id)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    wvp_storage::db::query(
        "UPDATE push_streams SET online=0,zlm_node='',updated=CURRENT_TIMESTAMP WHERE zlm_node=?",
    )
    .bind(node_id)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    Ok(())
}

async fn cleanup_node_orphans(
    db: &DbPool,
    presence: &sip::Shared,
    live: &crate::live::Pool,
    record: Option<&crate::record::RecordPool>,
    talk: Option<&crate::talk::TalkPool>,
    node_id: &str,
) -> Result<usize, Code> {
    detach_node_proxies(db, node_id).await?;
    let mut evicted = live.evict_node(node_id).await;
    if let Some(rec) = record {
        evicted += rec.evict_node(node_id).await;
    }
    if let Some(tk) = talk {
        evicted += tk.evict_node(presence, node_id).await;
    }
    if let Ok(rows) = wvp_storage::db::query(
        "SELECT call_id,device_id,channel_code,from_header,to_header,remote_target,peer_addr,transport,cseq,established FROM active_dialogs WHERE zlm_node=?",
    )
    .bind(node_id)
    .fetch_all(db)
    .await
    {
        for row in rows {
            let call_id: String = row.get("call_id");
            let established: i64 = row.get("established");
            if established != 0 {
                let snap = sip::DialogSnapshot {
                    call_id: call_id.clone(),
                    device_id: row.get("device_id"),
                    channel_code: row.get("channel_code"),
                    from_header: row.get("from_header"),
                    to_header: row.get("to_header"),
                    remote_target: row.get("remote_target"),
                    peer_addr: row.get("peer_addr"),
                    transport: row.get("transport"),
                    cseq: row.get::<i64, _>("cseq").max(2) as u32,
                };
                if sip::Dialog::recover_bye(presence, &snap).await {
                    let _ = wvp_storage::db::query("UPDATE active_dialogs SET established=0,updated=CURRENT_TIMESTAMP WHERE call_id=?")
                        .bind(&call_id)
                        .execute(db)
                        .await;
                }
            }
            // Keep the RTP cleanup record until its original node responds.
        }
    }
    Ok(evicted)
}

fn scheduling_reason(node: &NodeRow, effective_sources: i64, total_ports: i64) -> String {
    if !node.enabled || node.status == "disabled" {
        return "节点已禁用，不参与调度".into();
    }
    if node.maintenance {
        return "维护模式（保留现有会话，不分配新流）".into();
    }
    if node.status == "offline" {
        return format!(
            "节点离线（连续失败 {}/{}）",
            node.consecutive_failures, node.fail_threshold
        );
    }
    if node.consecutive_failures > 0 {
        return format!(
            "探测异常降级保护（{}/{}），新流避让该节点",
            node.consecutive_failures, node.fail_threshold
        );
    }
    if effective_sources >= node.max_streams {
        return format!(
            "已达流容量上限 ({}/{})",
            effective_sources, node.max_streams
        );
    }
    if node.rtp_ports_used >= total_ports {
        return format!("RTP 端口已耗尽 ({}/{})", node.rtp_ports_used, total_ports);
    }
    if node.status == "unknown" {
        return "待首次探测（低优先级参与调度）".into();
    }
    if node.disk_usage_pct >= 90.0 {
        return format!("磁盘高水位 ({:.1}%)，低优先级参与调度", node.disk_usage_pct);
    }
    "正常参与调度".into()
}

impl MediaPool {
    pub fn reserve(&self, node_id: &str) -> SlotReservation {
        if !node_id.is_empty()
            && let Ok(mut map) = self.reservations.lock()
        {
            *map.entry(node_id.to_owned()).or_insert(0) += 1;
        }
        SlotReservation {
            node_id: node_id.to_owned(),
            reservations: self.reservations.clone(),
        }
    }

    pub fn reserved_counts(&self) -> HashMap<String, usize> {
        self.reservations
            .lock()
            .map(|m| m.clone())
            .unwrap_or_default()
    }

    pub async fn migrate_legacy_file(&self, db: &DbPool, path: &FsPath) -> bool {
        let count: i64 = wvp_storage::db::query_scalar("SELECT COUNT(*) FROM media_nodes")
            .fetch_one(db)
            .await
            .unwrap_or(1);
        if count > 0 {
            return false;
        }
        let Ok(bytes) = tokio::fs::read(path).await else {
            return false;
        };
        let Some(cfg) = parse_legacy_config(&bytes) else {
            return false;
        };
        if !valid_http_url(&cfg.url, cfg.allow_plain_http) || cfg.secret.trim().is_empty() {
            return false;
        }
        let rtp_ip = cfg.rtp_ip.map(|ip| ip.to_string()).unwrap_or_default();
        let mode = match cfg.rtp_mode {
            RtpMode::Udp => "udp",
            RtpMode::TcpPassive => "tcp_passive",
            RtpMode::TcpActive => "tcp_active",
        };
        wvp_storage::db::query(
            "INSERT OR IGNORE INTO media_nodes(id,name,url,secret,allow_plain_http,rtp_ip,rtp_mode,strict_ssrc,enabled,status) VALUES('default-zlm','默认媒体节点',?,?,?,?,?,?,1,'unknown')",
        )
        .bind(&cfg.url)
        .bind(&cfg.secret)
        .bind(i64::from(cfg.allow_plain_http))
        .bind(rtp_ip)
        .bind(mode)
        .bind(i64::from(cfg.strict_ssrc))
        .execute(db)
        .await
        .is_ok_and(|r| r.rows_affected() > 0)
    }

    pub async fn is_registered_hook_node(&self, db: &DbPool, actual: &str) -> bool {
        wvp_storage::db::query_scalar::<bool>(
            "SELECT EXISTS(SELECT 1 FROM media_nodes WHERE enabled=1 AND (id=?1 OR zlm_node_id=?1))",
        )
        .bind(actual)
        .fetch_one(db)
        .await
        .unwrap_or(false)
    }

    pub async fn resolve_hook_node_id(&self, db: &DbPool, actual: &str) -> Option<String> {
        if actual.trim().is_empty() {
            return None;
        }
        wvp_storage::db::query_scalar::<String>(
            "SELECT id FROM media_nodes WHERE id=?1 OR zlm_node_id=?1 LIMIT 1",
        )
        .bind(actual.trim())
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
    }

    pub async fn summary(&self, db: &DbPool) -> Value {
        let nodes = load_all_nodes(db).await.unwrap_or_default();
        let mut online = 0usize;
        let mut offline = 0usize;
        let mut degraded = 0usize;
        let mut maintenance = 0usize;
        let mut total_streams = 0i64;
        let mut bandwidth_kbps = 0i64;
        let mut rtp_ports_free = 0i64;
        for n in &nodes {
            if !n.enabled {
                continue;
            }
            if n.maintenance {
                maintenance += 1;
            } else {
                match n.status.as_str() {
                    "online" => online += 1,
                    "degraded" => degraded += 1,
                    "offline" => offline += 1,
                    _ => {}
                }
            }
            total_streams += n.active_streams;
            bandwidth_kbps += n.bandwidth_kbps;
            let total_ports = (n.rtp_port_max - n.rtp_port_min + 1).max(0);
            rtp_ports_free += (total_ports - n.rtp_ports_used).max(0);
        }
        json!({
            "total": nodes.len(),
            "online": online,
            "degraded": degraded,
            "maintenance": maintenance,
            "offline": offline,
            "active_streams": total_streams,
            "bandwidth_kbps": bandwidth_kbps,
            "rtp_ports_free": rtp_ports_free,
        })
    }

    async fn probe_one_inner(
        &self,
        db: &DbPool,
        presence: &sip::Shared,
        live: &crate::live::Pool,
        record: Option<&crate::record::RecordPool>,
        talk: Option<&crate::talk::TalkPool>,
        node_id: &str,
    ) -> Result<(String, usize), Code> {
        let node = load_node(db, node_id)
            .await
            .map_err(internal)?
            .ok_or(Code::NOT_FOUND)?;
        if !node.enabled {
            let _ = wvp_storage::db::query(
                "UPDATE media_nodes SET status='disabled',consecutive_failures=0,updated=CURRENT_TIMESTAMP WHERE id=?",
            )
            .bind(&node.id)
            .execute(db)
            .await;
            return Ok(("disabled".into(), 0));
        }

        let probe_err = match build_base_media(&node) {
            None => Some("节点地址或密钥配置无效"),
            Some(media) => match media.get_server_config().await {
                None => Some("健康探测失败或鉴权拒绝"),
                Some(cfg) => {
                    let zlm_id = cfg["general.mediaServerId"]
                        .as_str()
                        .filter(|s| !s.is_empty() && !s.contains(&node.secret))
                        .unwrap_or(&node.zlm_node_id)
                        .to_owned();
                    // A single publisher may appear once per output protocol.
                    let (active_streams, bandwidth_kbps) = media
                        .get_media_list()
                        .await
                        .map(|list| {
                            let bps: i64 = list
                                .iter()
                                .map(|item| item["bytesSpeed"].as_i64().unwrap_or(0).max(0))
                                .sum();
                            let count = list
                                .iter()
                                .map(|item| {
                                    let field =
                                        |name: &str| item[name].as_str().unwrap_or_default();
                                    (field("vhost"), field("app"), field("stream"))
                                })
                                .collect::<HashSet<_>>()
                                .len() as i64;
                            (count, bps.saturating_mul(8) / 1000)
                        })
                        .unwrap_or((node.active_streams, node.bandwidth_kbps));
                    let rtp_ports_used = media
                        .list_rtp_server()
                        .await
                        .map(|used| used as i64)
                        .unwrap_or(node.rtp_ports_used);
                    let total_ports = (node.rtp_port_max - node.rtp_port_min + 1).max(1);
                    let status = if node.maintenance {
                        "maintenance"
                    } else if active_streams >= node.max_streams.max(1)
                        || rtp_ports_used >= total_ports
                        || node.disk_usage_pct >= 90.0
                    {
                        "degraded"
                    } else {
                        "online"
                    };
                    let _ = wvp_storage::db::query(
                        "UPDATE media_nodes SET status=?,consecutive_failures=0,zlm_node_id=?,active_streams=?,bandwidth_kbps=?,rtp_ports_used=?,last_error='',last_seen=?,updated=CURRENT_TIMESTAMP WHERE id=?",
                    )
                    .bind(status)
                    .bind(&zlm_id)
                    .bind(active_streams)
                    .bind(bandwidth_kbps)
                    .bind(rtp_ports_used)
                    .bind(now_epoch())
                    .bind(&node.id)
                    .execute(db)
                    .await;
                    // Bound recovery work per probe and never close an active source.
                    let cutoff =
                        wvp_storage::db::format_utc_datetime(now_epoch().saturating_sub(30));
                    let stale = wvp_storage::db::query_as::<(String, String)>(
                        "SELECT call_id,stream_id FROM active_dialogs WHERE zlm_node=? AND established=0
                         AND session_kind IN ('live','playback','download') AND updated < ?
                         ORDER BY updated LIMIT 4",
                    )
                    .bind(&node.id)
                    .bind(&cutoff)
                    .fetch_all(db)
                    .await
                    .unwrap_or_default();
                    for (id, stream) in stale {
                        if !stream.starts_with("wvp_")
                            || live.channel_for_stream(&stream).await.is_some()
                        {
                            continue;
                        }
                        if let Some(rec) = record
                            && rec.has_stream(&stream).await
                        {
                            continue;
                        }
                        if media.close(&stream).await {
                            let _ = wvp_storage::db::query(
                                "DELETE FROM active_dialogs WHERE call_id=? AND zlm_node=? AND established=0",
                            )
                            .bind(id)
                            .bind(&node.id)
                            .execute(db)
                            .await;
                        } else {
                            let _ = wvp_storage::db::query(
                                "UPDATE active_dialogs SET updated=CURRENT_TIMESTAMP WHERE call_id=? AND established=0",
                            )
                            .bind(id)
                            .execute(db)
                            .await;
                        }
                    }
                    return Ok((status.into(), 0));
                }
            },
        };

        // Failure path: require `fail_threshold` consecutive failures before marking offline & evicting.
        let reason = probe_err.unwrap_or("健康探测失败");
        let next_failures = node.consecutive_failures.saturating_add(1);
        let threshold = node.fail_threshold.clamp(1, 10);
        if next_failures < threshold {
            let next_status = if node.maintenance {
                "maintenance"
            } else {
                "degraded"
            };
            let msg = format!("{reason}（连续失败 {next_failures}/{threshold}，降级保护现有会话）");
            let _ = wvp_storage::db::query(
                "UPDATE media_nodes SET status=?,consecutive_failures=?,last_error=?,updated=CURRENT_TIMESTAMP WHERE id=?",
            )
            .bind(next_status)
            .bind(next_failures)
            .bind(&msg)
            .bind(&node.id)
            .execute(db)
            .await;
            return Ok((next_status.into(), 0));
        }

        let msg = format!("{reason}（连续失败 {next_failures}/{threshold}，已判定离线并回收会话）");
        wvp_storage::db::query(
            "UPDATE media_nodes SET status='offline',consecutive_failures=?,active_streams=0,bandwidth_kbps=0,rtp_ports_used=0,last_error=?,updated=CURRENT_TIMESTAMP WHERE id=?",
        )
        .bind(next_failures)
        .bind(&msg)
        .bind(&node.id)
        .execute(db)
        .await.map_err(internal)?;
        let evicted = cleanup_node_orphans(db, presence, live, record, talk, &node.id).await?;
        Ok(("offline".into(), evicted))
    }

    pub async fn probe_one_app(&self, a: &App, node_id: &str) -> Result<(String, usize), Code> {
        self.probe_one_inner(
            &a.db,
            &a.presence,
            &a.live,
            Some(&a.record),
            Some(&a.talk),
            node_id,
        )
        .await
    }

    async fn probe_all_inner(
        &self,
        db: &DbPool,
        presence: &sip::Shared,
        live: &crate::live::Pool,
        record: Option<&crate::record::RecordPool>,
        talk: Option<&crate::talk::TalkPool>,
    ) -> Value {
        let nodes = load_all_nodes(db).await.unwrap_or_default();
        let mut online = 0usize;
        let mut degraded = 0usize;
        let mut maintenance = 0usize;
        let mut offline = 0usize;
        let mut evicted_sessions = 0usize;
        for n in nodes {
            if !n.enabled {
                continue;
            }
            if let Ok((st, ev)) = self
                .probe_one_inner(db, presence, live, record, talk, &n.id)
                .await
            {
                evicted_sessions += ev;
                match st.as_str() {
                    "online" => online += 1,
                    "degraded" => degraded += 1,
                    "maintenance" => maintenance += 1,
                    "offline" => offline += 1,
                    _ => {}
                }
            }
        }
        json!({
            "online": online,
            "degraded": degraded,
            "maintenance": maintenance,
            "offline": offline,
            "evicted_sessions": evicted_sessions,
        })
    }

    #[cfg(test)]
    pub async fn probe_all(
        &self,
        db: &DbPool,
        presence: &sip::Shared,
        live: &crate::live::Pool,
    ) -> Value {
        self.probe_all_inner(db, presence, live, None, None).await
    }

    pub async fn probe_all_app(&self, a: &App) -> Value {
        self.probe_all_inner(&a.db, &a.presence, &a.live, Some(&a.record), Some(&a.talk))
            .await
    }

    pub async fn active_loads_for_app(&self, a: &App) -> HashMap<String, usize> {
        let mut counts = a.live.active_count_by_node().await;
        for (nid, n) in a.record.active_count_by_node().await {
            *counts.entry(nid).or_insert(0) += n;
        }
        for (nid, n) in a.talk.active_count_by_node().await {
            *counts.entry(nid).or_insert(0) += n;
        }
        if let Ok(rows) = wvp_storage::db::query_as::<(String, i64)>(
            "SELECT zlm_node, COUNT(*) FROM stream_proxies WHERE enabled=1 AND zlm_node!='' AND status IN ('online','pulling','reconnecting') GROUP BY zlm_node",
        )
        .fetch_all(&a.db)
        .await
        {
            for (nid, n) in rows {
                *counts.entry(nid).or_insert(0) += n.max(0) as usize;
            }
        }
        if let Ok(rows) = wvp_storage::db::query_as::<(String, i64)>(
            "SELECT zlm_node, COUNT(*) FROM push_streams WHERE enabled=1 AND online=1 AND zlm_node!='' GROUP BY zlm_node",
        )
        .fetch_all(&a.db)
        .await
        {
            for (nid, n) in rows {
                *counts.entry(nid).or_insert(0) += n.max(0) as usize;
            }
        }
        for (nid, n) in self.reserved_counts() {
            *counts.entry(nid).or_insert(0) += n;
        }
        counts
    }

    async fn ranked_candidates(
        &self,
        db: &DbPool,
        local_counts: &HashMap<String, usize>,
        zone: &str,
        preferred_node: Option<&str>,
    ) -> Vec<(NodeRow, ResolvedRoute)> {
        let zone = if valid_zone(zone) { zone } else { "lan" };
        let Ok(nodes) = load_all_nodes(db).await else {
            return Vec::new();
        };
        let reserved = self.reserved_counts();

        if let Some(pref) = preferred_node.filter(|s| !s.is_empty()) {
            if let Some(node) = nodes
                .into_iter()
                .find(|n| n.id == pref && n.enabled && !n.maintenance && n.status != "offline")
            {
                let routes = load_routes(db, &node.id).await;
                if let Some(resolved) = resolve_for_node(&node, &routes, zone) {
                    return vec![(node, resolved)];
                }
            }
            return Vec::new();
        }

        let rr_seed = self.rr.fetch_add(1, Ordering::Relaxed) as usize;
        let mut candidates: Vec<(u8, u8, f64, NodeRow, ResolvedRoute)> = Vec::new();
        for node in nodes {
            if !node.enabled
                || node.maintenance
                || node.status == "offline"
                || node.status == "disabled"
            {
                continue;
            }
            let total_ports = (node.rtp_port_max - node.rtp_port_min + 1).max(1);
            let local = local_counts.get(&node.id).copied().unwrap_or(0) as i64;
            let resv = reserved.get(&node.id).copied().unwrap_or(0) as i64;
            // If caller didn't already include reservations in local_counts, reserve ensures admission safety.
            let sources = node.active_streams.max(local).max(resv);
            if sources >= node.max_streams || node.rtp_ports_used >= total_ports {
                continue;
            }
            let routes = load_routes(db, &node.id).await;
            let Some(resolved) = resolve_for_node(&node, &routes, zone) else {
                continue;
            };
            let health_rank = if node.consecutive_failures > 0 {
                3
            } else {
                match node.status.as_str() {
                    "online" => 0,
                    "unknown" => 1,
                    _ => 2,
                }
            };
            let zone_rank = if resolved.zone_matched { 0 } else { 1 };
            // Schedule the next source, keeping the physical limit independent of weight.
            let load =
                (sources as f64 + 1.0) / (node.max_streams as f64 * node.weight.max(1) as f64);
            candidates.push((health_rank, zone_rank, load, node, resolved));
        }
        if candidates.is_empty() {
            return Vec::new();
        }
        candidates.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then(a.1.cmp(&b.1))
                .then_with(|| a.2.total_cmp(&b.2))
                .then_with(|| a.3.id.cmp(&b.3.id))
        });
        // Rotate equal top-tier candidates cleanly across calls so equal-load nodes balance evenly.
        let top_key = (candidates[0].0, candidates[0].1, candidates[0].2);
        let tie_len = candidates
            .iter()
            .take_while(|c| (c.0, c.1, c.2) == top_key)
            .count();
        if tie_len > 1 {
            candidates[..tie_len].rotate_left(rr_seed % tie_len);
        }
        candidates
            .into_iter()
            .map(|(_, _, _, node, resolved)| (node, resolved))
            .collect()
    }

    pub(crate) async fn select_route_with_loads(
        &self,
        db: &DbPool,
        local_counts: &HashMap<String, usize>,
        zone: &str,
        preferred_node: Option<&str>,
    ) -> Option<(NodeRow, ResolvedRoute)> {
        self.ranked_candidates(db, local_counts, zone, preferred_node)
            .await
            .into_iter()
            .next()
    }

    pub async fn select_route(
        &self,
        db: &DbPool,
        live: &crate::live::Pool,
        zone: &str,
        preferred_node: Option<&str>,
    ) -> Option<(NodeRow, ResolvedRoute)> {
        let local_counts = live.active_count_by_node().await;
        self.select_route_with_loads(db, &local_counts, zone, preferred_node)
            .await
    }

    pub async fn select_route_for_app(
        &self,
        a: &App,
        zone: &str,
        preferred_node: Option<&str>,
    ) -> Option<(NodeRow, ResolvedRoute)> {
        let local_counts = self.active_loads_for_app(a).await;
        self.select_route_with_loads(&a.db, &local_counts, zone, preferred_node)
            .await
    }

    pub async fn select_candidates(
        &self,
        a: &App,
        zone: &str,
        rtp_mode_override: Option<RtpMode>,
        strict_ssrc_override: Option<bool>,
    ) -> Vec<Media> {
        let count: i64 = wvp_storage::db::query_scalar("SELECT COUNT(*) FROM media_nodes")
            .fetch_one(&a.db)
            .await
            .unwrap_or(0);
        if count == 0 {
            return Media::load()
                .await
                .map(|m| vec![m.with_overrides(rtp_mode_override, strict_ssrc_override)])
                .unwrap_or_default();
        }
        let loads = self.active_loads_for_app(a).await;
        self.ranked_candidates(&a.db, &loads, zone, None)
            .await
            .into_iter()
            .filter_map(|(node, resolved)| {
                build_routed_media(&node, &resolved, rtp_mode_override, strict_ssrc_override)
            })
            .collect()
    }

    pub async fn select_media(
        &self,
        db: &DbPool,
        live: &crate::live::Pool,
        zone: &str,
        rtp_mode_override: Option<RtpMode>,
        strict_ssrc_override: Option<bool>,
    ) -> Option<Media> {
        let count: i64 = wvp_storage::db::query_scalar("SELECT COUNT(*) FROM media_nodes")
            .fetch_one(db)
            .await
            .ok()?;
        if count == 0 {
            return Media::load()
                .await
                .map(|m| m.with_overrides(rtp_mode_override, strict_ssrc_override));
        }
        let (node, resolved) = self.select_route(db, live, zone, None).await?;
        build_routed_media(&node, &resolved, rtp_mode_override, strict_ssrc_override)
    }

    pub async fn media_by_id(&self, db: &DbPool, node_id: &str) -> Option<Media> {
        let node = load_node(db, node_id).await.ok().flatten()?;
        let routes = load_routes(db, &node.id).await;
        let resolved = resolve_for_node(&node, &routes, &node.network_zone)?;
        build_routed_media(&node, &resolved, None, None)
    }

    pub async fn media_by_id_for_zone(
        &self,
        db: &DbPool,
        node_id: &str,
        zone: &str,
    ) -> Option<Media> {
        let node = load_node(db, node_id).await.ok().flatten()?;
        let routes = load_routes(db, &node.id).await;
        let zone = if valid_zone(zone) {
            zone
        } else {
            &node.network_zone
        };
        let resolved = resolve_for_node(&node, &routes, zone)?;
        build_routed_media(&node, &resolved, None, None)
    }

    pub async fn healthy_media_by_id(
        &self,
        db: &DbPool,
        node_id: &str,
        zone: &str,
    ) -> Option<Media> {
        let node = load_node(db, node_id).await.ok().flatten()?;
        if !node.enabled
            || node.maintenance
            || node.status == "offline"
            || node.status == "disabled"
        {
            return None;
        }
        let routes = load_routes(db, &node.id).await;
        let zone = if valid_zone(zone) {
            zone
        } else {
            &node.network_zone
        };
        let resolved = resolve_for_node(&node, &routes, zone)?;
        build_routed_media(&node, &resolved, None, None)
    }
}

pub(crate) async fn list_nodes_json(a: &App) -> Result<Vec<Value>, Code> {
    let nodes = load_all_nodes(&a.db).await.map_err(internal)?;
    let local_loads = a.media.active_loads_for_app(a).await;
    let reserved = a.media.reserved_counts();
    let mut out = Vec::with_capacity(nodes.len());
    for n in nodes {
        let routes = load_routes(&a.db, &n.id).await;
        let rtp_ports_total = (n.rtp_port_max - n.rtp_port_min + 1).max(0);
        let rtp_ports_free = (rtp_ports_total - n.rtp_ports_used).max(0);
        let local_sessions = local_loads.get(&n.id).copied().unwrap_or(0) as i64;
        let reserved_slots = reserved.get(&n.id).copied().unwrap_or(0) as i64;
        let effective_sources = n.active_streams.max(local_sessions);
        let remaining_capacity = (n.max_streams - effective_sources).max(0);
        let reason = scheduling_reason(&n, effective_sources, rtp_ports_total.max(1));
        let route_values: Vec<Value> = routes
            .into_iter()
            .map(|r| {
                json!({
                    "zone": r.zone,
                    "sdp_ip": r.sdp_ip,
                    "play_base_url": r.play_base_url,
                    "webrtc_ice_ip": r.webrtc_ice_ip,
                    "cascade_ip": r.cascade_ip,
                })
            })
            .collect();
        let mut obj = serde_json::Map::new();
        obj.insert("id".into(), json!(n.id));
        obj.insert("name".into(), json!(n.name));
        obj.insert("url".into(), json!(n.url));
        obj.insert("secret_preview".into(), json!(mask_secret(&n.secret)));
        obj.insert("allow_plain_http".into(), json!(n.allow_plain_http));
        obj.insert("rtp_ip".into(), json!(n.rtp_ip));
        obj.insert("rtp_mode".into(), json!(n.rtp_mode));
        obj.insert("strict_ssrc".into(), json!(n.strict_ssrc));
        obj.insert("rtp_port_min".into(), json!(n.rtp_port_min));
        obj.insert("rtp_port_max".into(), json!(n.rtp_port_max));
        obj.insert("rtp_ports_total".into(), json!(rtp_ports_total));
        obj.insert("rtp_ports_used".into(), json!(n.rtp_ports_used));
        obj.insert("rtp_ports_free".into(), json!(rtp_ports_free));
        obj.insert("max_streams".into(), json!(n.max_streams));
        obj.insert("weight".into(), json!(n.weight));
        obj.insert("network_zone".into(), json!(n.network_zone));
        obj.insert("play_domain".into(), json!(n.play_domain));
        obj.insert("webrtc_ice_ip".into(), json!(n.webrtc_ice_ip));
        obj.insert("hook_base_url".into(), json!(n.hook_base_url));
        obj.insert("enabled".into(), json!(n.enabled));
        obj.insert("maintenance".into(), json!(n.maintenance));
        obj.insert("auto_config".into(), json!(n.auto_config));
        obj.insert("status".into(), json!(n.status));
        obj.insert("consecutive_failures".into(), json!(n.consecutive_failures));
        obj.insert("fail_threshold".into(), json!(n.fail_threshold));
        obj.insert("zlm_node_id".into(), json!(n.zlm_node_id));
        obj.insert("active_streams".into(), json!(n.active_streams));
        obj.insert("local_sessions".into(), json!(local_sessions));
        obj.insert("reserved_slots".into(), json!(reserved_slots));
        obj.insert("remaining_capacity".into(), json!(remaining_capacity));
        obj.insert("scheduling_reason".into(), json!(reason));
        obj.insert("bandwidth_kbps".into(), json!(n.bandwidth_kbps));
        obj.insert("disk_usage_pct".into(), json!(n.disk_usage_pct));
        obj.insert("last_error".into(), json!(n.last_error));
        obj.insert("last_seen".into(), json!(n.last_seen));
        obj.insert("created".into(), json!(n.created));
        obj.insert("updated".into(), json!(n.updated));
        obj.insert("routes".into(), Value::Array(route_values));
        out.push(Value::Object(obj));
    }
    Ok(out)
}

pub async fn list_nodes(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    auth::has_any_role_with_action(&a, &h, "device:list").await?;
    Ok(Json(Value::Array(list_nodes_json(&a).await?)))
}

pub async fn node_sessions(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let (all_ch, allowed) = auth::allowed_channels_for_action(&a.db, &user, "device:list").await?;
    let node = load_node(&a.db, &id)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)?;

    let mut sessions = Vec::new();
    let allow_item = |v: &Value| {
        if all_ch {
            return true;
        }
        v["channel_id"]
            .as_str()
            .is_some_and(|ch| !ch.is_empty() && allowed.contains(ch))
    };

    for item in a.live.sessions_for_node(&id).await {
        if allow_item(&item) {
            sessions.push(item);
        }
    }
    for item in a.cloud_record.sessions_for_node(&id).await {
        if allow_item(&item) {
            sessions.push(item);
        }
    }
    for item in a.record.sessions_for_node(&id).await {
        if allow_item(&item) {
            sessions.push(item);
        }
    }
    for item in a.talk.sessions_for_node(&id).await {
        if allow_item(&item) {
            sessions.push(item);
        }
    }
    if let Ok(rows) = wvp_storage::db::query(
        "SELECT id,channel_id,name,stream_id,status,network_zone FROM stream_proxies WHERE zlm_node=? AND enabled=1 AND status IN ('online','pulling','reconnecting')",
    )
    .bind(&id)
    .fetch_all(&a.db)
    .await
    {
        for r in rows {
            let item = json!({
                "kind": "proxy",
                "id": r.get::<String, _>("id"),
                "channel_id": r.get::<String, _>("channel_id"),
                "name": r.get::<String, _>("name"),
                "stream_id": r.get::<String, _>("stream_id"),
                "status": r.get::<String, _>("status"),
                "network_zone": r.get::<String, _>("network_zone"),
            });
            if allow_item(&item) {
                sessions.push(item);
            }
        }
    }
    if let Ok(rows) = wvp_storage::db::query(
        "SELECT id,channel_id,name,stream_id,network_zone FROM push_streams WHERE zlm_node=? AND enabled=1 AND online=1",
    )
    .bind(&id)
    .fetch_all(&a.db)
    .await
    {
        for r in rows {
            let item = json!({
                "kind": "push",
                "id": r.get::<String, _>("id"),
                "channel_id": r.get::<String, _>("channel_id"),
                "name": r.get::<String, _>("name"),
                "stream_id": r.get::<String, _>("stream_id"),
                "status": "online",
                "network_zone": r.get::<String, _>("network_zone"),
            });
            if allow_item(&item) {
                sessions.push(item);
            }
        }
    }

    let mut counts: HashMap<String, usize> = HashMap::new();
    for s in &sessions {
        if let Some(k) = s["kind"].as_str() {
            *counts.entry(k.to_owned()).or_insert(0) += 1;
        }
    }
    let reserved_slots = a.media.reserved_counts().get(&id).copied().unwrap_or(0);
    Ok(Json(json!({
        "node_id": node.id,
        "node_name": node.name,
        "status": node.status,
        "maintenance": node.maintenance,
        "total": sessions.len(),
        "reserved_slots": reserved_slots,
        "counts_by_kind": counts,
        "sessions": sessions,
    })))
}

#[derive(Deserialize)]
pub struct RouteInput {
    zone: String,
    #[serde(default)]
    sdp_ip: String,
    #[serde(default)]
    play_base_url: String,
    #[serde(default)]
    webrtc_ice_ip: String,
    #[serde(default)]
    cascade_ip: String,
}

fn yes() -> bool {
    true
}
fn default_rtp_mode() -> String {
    "udp".into()
}
fn default_port_min() -> i64 {
    30000
}
fn default_port_max() -> i64 {
    30500
}
fn default_max_streams() -> i64 {
    200
}
fn default_weight() -> i64 {
    100
}
fn default_zone() -> String {
    "lan".into()
}
fn default_fail_threshold() -> i64 {
    DEFAULT_FAIL_THRESHOLD
}

#[derive(Deserialize)]
pub struct CreateNodeInput {
    #[serde(default)]
    id: String,
    name: String,
    url: String,
    secret: String,
    #[serde(default)]
    allow_plain_http: bool,
    #[serde(default)]
    rtp_ip: String,
    #[serde(default = "default_rtp_mode")]
    rtp_mode: String,
    #[serde(default = "yes")]
    strict_ssrc: bool,
    #[serde(default = "default_port_min")]
    rtp_port_min: i64,
    #[serde(default = "default_port_max")]
    rtp_port_max: i64,
    #[serde(default = "default_max_streams")]
    max_streams: i64,
    #[serde(default = "default_weight")]
    weight: i64,
    #[serde(default = "default_zone")]
    network_zone: String,
    #[serde(default)]
    play_domain: String,
    #[serde(default)]
    webrtc_ice_ip: String,
    #[serde(default)]
    hook_base_url: String,
    #[serde(default = "yes")]
    enabled: bool,
    #[serde(default)]
    maintenance: bool,
    #[serde(default = "default_fail_threshold")]
    fail_threshold: i64,
    #[serde(default)]
    auto_config: bool,
    #[serde(default)]
    routes: Vec<RouteInput>,
}

fn validate_routes(routes: &[RouteInput]) -> Result<(), Code> {
    for r in routes {
        if !valid_zone(r.zone.trim())
            || !valid_optional_ipv4(&r.sdp_ip)
            || !valid_optional_origin(&r.play_base_url)
            || !valid_optional_ipv4(&r.webrtc_ice_ip)
            || !valid_optional_ipv4(&r.cascade_ip)
        {
            return Err(Code::BAD_REQUEST);
        }
    }
    Ok(())
}

async fn save_routes_tx(
    tx: &mut wvp_storage::DbTx<'_>,
    node_id: &str,
    routes: &[RouteInput],
) -> Result<(), Code> {
    wvp_storage::db::query("DELETE FROM network_routes WHERE node_id=?")
        .bind(node_id)
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    for r in routes {
        let rid = format!("{:016x}", rand::random::<u64>());
        wvp_storage::db::query(
            "INSERT INTO network_routes(id,node_id,zone,sdp_ip,play_base_url,webrtc_ice_ip,cascade_ip) VALUES(?,?,?,?,?,?,?) ON CONFLICT(node_id,zone) DO UPDATE SET sdp_ip=excluded.sdp_ip,play_base_url=excluded.play_base_url,webrtc_ice_ip=excluded.webrtc_ice_ip,cascade_ip=excluded.cascade_ip",
        )
        .bind(rid)
        .bind(node_id)
        .bind(r.zone.trim())
        .bind(r.sdp_ip.trim())
        .bind(r.play_base_url.trim())
        .bind(r.webrtc_ice_ip.trim())
        .bind(r.cascade_ip.trim())
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    }
    Ok(())
}

pub async fn create_node(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<CreateNodeInput>,
) -> Result<(Code, Json<Value>), Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let id = if p.id.trim().is_empty() {
        format!("zlm-{:08x}", rand::random::<u32>())
    } else {
        p.id.trim().to_owned()
    };
    let name = p.name.trim();
    let url = p.url.trim().trim_end_matches('/');
    let url_norm = format!("{url}/");
    let secret = p.secret.trim();
    if !valid_node_id(&id)
        || !(1..=80).contains(&name.chars().count())
        || !valid_http_url(&url_norm, p.allow_plain_http)
        || secret.is_empty()
        || secret.len() > 256
        || !valid_optional_ipv4(&p.rtp_ip)
        || RtpMode::parse(p.rtp_mode.trim()).is_none()
        || !(1024..=65535).contains(&p.rtp_port_min)
        || !(1024..=65535).contains(&p.rtp_port_max)
        || p.rtp_port_min > p.rtp_port_max
        || !(1..=10000).contains(&p.max_streams)
        || !(1..=1000).contains(&p.weight)
        || !(1..=10).contains(&p.fail_threshold)
        || !valid_zone(p.network_zone.trim())
        || !valid_optional_origin(&p.play_domain)
        || !valid_optional_ipv4(&p.webrtc_ice_ip)
        || !valid_optional_origin(&p.hook_base_url)
    {
        return Err(Code::BAD_REQUEST);
    }
    validate_routes(&p.routes)?;

    let initial_status = if !p.enabled {
        "disabled"
    } else if p.maintenance {
        "maintenance"
    } else {
        "unknown"
    };

    let mut tx = a.db.begin().await.map_err(internal)?;
    let ins = wvp_storage::db::query(
        "INSERT INTO media_nodes(id,name,url,secret,allow_plain_http,rtp_ip,rtp_mode,strict_ssrc,rtp_port_min,rtp_port_max,max_streams,weight,network_zone,play_domain,webrtc_ice_ip,hook_base_url,enabled,maintenance,fail_threshold,auto_config,status) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT DO NOTHING",
    )
    .bind(&id)
    .bind(name)
    .bind(url)
    .bind(secret)
    .bind(i64::from(p.allow_plain_http))
    .bind(p.rtp_ip.trim())
    .bind(p.rtp_mode.trim())
    .bind(i64::from(p.strict_ssrc))
    .bind(p.rtp_port_min)
    .bind(p.rtp_port_max)
    .bind(p.max_streams)
    .bind(p.weight)
    .bind(p.network_zone.trim())
    .bind(p.play_domain.trim())
    .bind(p.webrtc_ice_ip.trim())
    .bind(p.hook_base_url.trim())
    .bind(i64::from(p.enabled))
    .bind(i64::from(p.maintenance))
    .bind(p.fail_threshold)
    .bind(i64::from(p.auto_config))
    .bind(initial_status)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    if ins.rows_affected() == 0 {
        return Err(Code::CONFLICT);
    }
    save_routes_tx(&mut tx, &id, &p.routes).await?;
    tx.commit().await.map_err(internal)?;

    audit::record(
        &a.db,
        &actor,
        "media.node.add",
        &id,
        &format!("url={url} zone={}", p.network_zone.trim()),
    )
    .await;
    Ok((
        Code::CREATED,
        Json(json!({"id": id, "name": name, "url": url, "status": initial_status})),
    ))
}

#[derive(Deserialize)]
pub struct UpdateNodeInput {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    secret: Option<String>,
    #[serde(default)]
    allow_plain_http: Option<bool>,
    #[serde(default)]
    rtp_ip: Option<String>,
    #[serde(default)]
    rtp_mode: Option<String>,
    #[serde(default)]
    strict_ssrc: Option<bool>,
    #[serde(default)]
    rtp_port_min: Option<i64>,
    #[serde(default)]
    rtp_port_max: Option<i64>,
    #[serde(default)]
    max_streams: Option<i64>,
    #[serde(default)]
    weight: Option<i64>,
    #[serde(default)]
    network_zone: Option<String>,
    #[serde(default)]
    play_domain: Option<String>,
    #[serde(default)]
    webrtc_ice_ip: Option<String>,
    #[serde(default)]
    hook_base_url: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    maintenance: Option<bool>,
    #[serde(default)]
    fail_threshold: Option<i64>,
    #[serde(default)]
    auto_config: Option<bool>,
    #[serde(default)]
    routes: Option<Vec<RouteInput>>,
}

pub async fn update_node(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<UpdateNodeInput>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let cur = load_node(&a.db, &id)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)?;

    let name = p
        .name
        .as_deref()
        .map(str::trim)
        .unwrap_or(&cur.name)
        .to_owned();
    let url = p
        .url
        .as_deref()
        .map(|s| s.trim().trim_end_matches('/'))
        .unwrap_or(&cur.url)
        .to_owned();
    let allow_plain = p.allow_plain_http.unwrap_or(cur.allow_plain_http);
    let secret = match p.secret.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => s.to_owned(),
        _ => cur.secret.clone(),
    };
    let rtp_ip = p
        .rtp_ip
        .as_deref()
        .map(str::trim)
        .unwrap_or(&cur.rtp_ip)
        .to_owned();
    let rtp_mode = p
        .rtp_mode
        .as_deref()
        .map(str::trim)
        .unwrap_or(&cur.rtp_mode)
        .to_owned();
    let strict_ssrc = p.strict_ssrc.unwrap_or(cur.strict_ssrc);
    let rtp_port_min = p.rtp_port_min.unwrap_or(cur.rtp_port_min);
    let rtp_port_max = p.rtp_port_max.unwrap_or(cur.rtp_port_max);
    let max_streams = p.max_streams.unwrap_or(cur.max_streams);
    let weight = p.weight.unwrap_or(cur.weight);
    let network_zone = p
        .network_zone
        .as_deref()
        .map(str::trim)
        .unwrap_or(&cur.network_zone)
        .to_owned();
    let play_domain = p
        .play_domain
        .as_deref()
        .map(str::trim)
        .unwrap_or(&cur.play_domain)
        .to_owned();
    let webrtc_ice_ip = p
        .webrtc_ice_ip
        .as_deref()
        .map(str::trim)
        .unwrap_or(&cur.webrtc_ice_ip)
        .to_owned();
    let hook_base_url = p
        .hook_base_url
        .as_deref()
        .map(str::trim)
        .unwrap_or(&cur.hook_base_url)
        .to_owned();
    let enabled = p.enabled.unwrap_or(cur.enabled);
    let maintenance = p.maintenance.unwrap_or(cur.maintenance);
    let fail_threshold = p.fail_threshold.unwrap_or(cur.fail_threshold);
    let auto_config = p.auto_config.unwrap_or(cur.auto_config);

    if !(1..=80).contains(&name.chars().count())
        || !valid_http_url(&format!("{url}/"), allow_plain)
        || secret.is_empty()
        || !valid_optional_ipv4(&rtp_ip)
        || RtpMode::parse(&rtp_mode).is_none()
        || !(1024..=65535).contains(&rtp_port_min)
        || !(1024..=65535).contains(&rtp_port_max)
        || rtp_port_min > rtp_port_max
        || !(1..=10000).contains(&max_streams)
        || !(1..=1000).contains(&weight)
        || !(1..=10).contains(&fail_threshold)
        || !valid_zone(&network_zone)
        || !valid_optional_origin(&play_domain)
        || !valid_optional_ipv4(&webrtc_ice_ip)
        || !valid_optional_origin(&hook_base_url)
    {
        return Err(Code::BAD_REQUEST);
    }
    if let Some(ref routes) = p.routes {
        validate_routes(routes)?;
    }

    let next_status = if !enabled {
        "disabled"
    } else if maintenance {
        "maintenance"
    } else if cur.status == "disabled" || cur.status == "maintenance" {
        "unknown"
    } else {
        cur.status.as_str()
    };

    let mut tx = a.db.begin().await.map_err(internal)?;
    wvp_storage::db::query(
        "UPDATE media_nodes SET name=?,url=?,secret=?,allow_plain_http=?,rtp_ip=?,rtp_mode=?,strict_ssrc=?,rtp_port_min=?,rtp_port_max=?,max_streams=?,weight=?,network_zone=?,play_domain=?,webrtc_ice_ip=?,hook_base_url=?,enabled=?,maintenance=?,fail_threshold=?,auto_config=?,status=?,updated=CURRENT_TIMESTAMP WHERE id=?",
    )
    .bind(&name)
    .bind(&url)
    .bind(&secret)
    .bind(i64::from(allow_plain))
    .bind(&rtp_ip)
    .bind(&rtp_mode)
    .bind(i64::from(strict_ssrc))
    .bind(rtp_port_min)
    .bind(rtp_port_max)
    .bind(max_streams)
    .bind(weight)
    .bind(&network_zone)
    .bind(&play_domain)
    .bind(&webrtc_ice_ip)
    .bind(&hook_base_url)
    .bind(i64::from(enabled))
    .bind(i64::from(maintenance))
    .bind(fail_threshold)
    .bind(i64::from(auto_config))
    .bind(next_status)
    .bind(&id)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    if let Some(ref routes) = p.routes {
        save_routes_tx(&mut tx, &id, routes).await?;
    }
    tx.commit().await.map_err(internal)?;

    if !enabled {
        cleanup_node_orphans(
            &a.db,
            &a.presence,
            &a.live,
            Some(&a.record),
            Some(&a.talk),
            &id,
        )
        .await?;
    }
    audit::record(
        &a.db,
        &actor,
        "media.node.update",
        &id,
        &format!("enabled={enabled} maintenance={maintenance} zone={network_zone}"),
    )
    .await;
    Ok(Code::OK)
}

#[derive(Deserialize)]
pub struct MaintenanceInput {
    maintenance: bool,
}

pub async fn set_maintenance(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<MaintenanceInput>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let cur = load_node(&a.db, &id)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)?;
    let next_status = if !cur.enabled {
        "disabled"
    } else if p.maintenance {
        "maintenance"
    } else if cur.status == "maintenance" {
        "unknown"
    } else {
        cur.status.as_str()
    };
    wvp_storage::db::query(
        "UPDATE media_nodes SET maintenance=?,status=?,updated=CURRENT_TIMESTAMP WHERE id=?",
    )
    .bind(i64::from(p.maintenance))
    .bind(next_status)
    .bind(&id)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(
        &a.db,
        &actor,
        "media.node.maintenance",
        &id,
        &format!("maintenance={}", p.maintenance),
    )
    .await;
    Ok(Json(json!({
        "id": id,
        "maintenance": p.maintenance,
        "status": next_status,
    })))
}

pub async fn delete_node(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    cleanup_node_orphans(
        &a.db,
        &a.presence,
        &a.live,
        Some(&a.record),
        Some(&a.talk),
        &id,
    )
    .await?;
    let res = wvp_storage::db::query("DELETE FROM media_nodes WHERE id=?")
        .bind(&id)
        .execute(&a.db)
        .await
        .map_err(internal)?;
    if res.rows_affected() == 0 {
        return Err(Code::NOT_FOUND);
    }
    audit::record(&a.db, &actor, "media.node.delete", &id, "").await;
    Ok(Code::NO_CONTENT)
}

pub async fn probe_single(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "device:add", "*").await?;
    let (status, evicted) = a.media.probe_one_app(&a, &id).await?;
    Ok(Json(
        json!({"id": id, "status": status, "evicted_sessions": evicted}),
    ))
}

pub async fn probe_all_route(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "device:add", "*").await?;
    Ok(Json(a.media.probe_all_app(&a).await))
}

pub async fn apply_config(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let node = load_node(&a.db, &id)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)?;
    let media = build_base_media(&node).ok_or(Code::BAD_REQUEST)?;

    let port_range = format!("{}-{}", node.rtp_port_min, node.rtp_port_max);
    let mut pairs: Vec<(&str, String)> = vec![
        ("general.wait_track_ready_ms", "1000".into()),
        ("general.wait_add_track_ms", "1500".into()),
        ("general.maxStreamWaitMS", "15000".into()),
        ("general.streamNoneReaderDelayMS", "20000".into()),
        ("protocol.modify_stamp", "2".into()),
        ("rtp_proxy.port_range", port_range),
    ];
    if !node.webrtc_ice_ip.trim().is_empty() {
        pairs.push(("rtc.externIP", node.webrtc_ice_ip.trim().to_owned()));
    }
    let hook_base = node.hook_base_url.trim().trim_end_matches('/');
    if !hook_base.is_empty() {
        pairs.push(("hook.enable", "1".into()));
        pairs.push((
            "hook.on_stream_changed",
            format!("{hook_base}/hooks/zlm/on_stream_changed"),
        ));
        pairs.push(("hook.on_play", format!("{hook_base}/hooks/zlm/on_play")));
        pairs.push((
            "hook.on_flow_report",
            format!("{hook_base}/hooks/zlm/on_flow_report"),
        ));
        pairs.push((
            "hook.on_stream_none_reader",
            format!("{hook_base}/hooks/zlm/on_stream_none_reader"),
        ));
        pairs.push((
            "hook.on_publish",
            format!("{hook_base}/hooks/zlm/on_publish"),
        ));
        pairs.push((
            "hook.on_record_mp4",
            format!("{hook_base}/hooks/zlm/on_record_mp4"),
        ));
    }
    let refs: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let changed = media
        .set_server_config(&refs)
        .await
        .ok_or(Code::BAD_GATEWAY)?;
    audit::record(
        &a.db,
        &actor,
        "media.node.apply_config",
        &id,
        &format!("changed={changed} hook={}", !hook_base.is_empty()),
    )
    .await;
    Ok(Json(
        json!({"id": id, "changed": changed, "hooks_configured": !hook_base.is_empty()}),
    ))
}

#[derive(Deserialize)]
pub struct ResolveQuery {
    #[serde(default = "default_zone")]
    zone: String,
    #[serde(default)]
    node_id: Option<String>,
}

pub async fn resolve_route(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<ResolveQuery>,
) -> Result<Json<Value>, Code> {
    auth::has_any_role_with_action(&a, &h, "device:list").await?;
    if !valid_zone(&q.zone) {
        return Err(Code::BAD_REQUEST);
    }
    let (_, resolved) = a
        .media
        .select_route_for_app(&a, &q.zone, q.node_id.as_deref())
        .await
        .ok_or(Code::SERVICE_UNAVAILABLE)?;
    Ok(Json(json!({
        "node_id": resolved.node_id,
        "node_name": resolved.node_name,
        "zone": resolved.zone,
        "zone_matched": resolved.zone_matched,
        "sdp_ip": resolved.sdp_ip.to_string(),
        "play_base_url": resolved.play_base_url,
        "webrtc_ice_ip": resolved.webrtc_ice_ip,
        "cascade_ip": resolved.cascade_ip,
    })))
}
