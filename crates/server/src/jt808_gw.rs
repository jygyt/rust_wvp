//! JT/T 808 (2013/2019) TCP signaling gateway & JT/T 1078 RTP ingress bridged into ZLM and unified channels.
use crate::{App, Code, alarm, audit, auth, internal, zlm::Media};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use wvp_storage::DbPool;
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU16, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Mutex, mpsc, oneshot},
};
use wvp_adapter_jt808 as jt;

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn rand_hex16() -> String {
    format!("{:016x}", rand::random::<u64>())
}

fn normalize_phone(raw: &str) -> String {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        digits
    } else {
        trimmed.to_owned()
    }
}

fn derive_gb_device_id(phone: &str) -> String {
    let digits: String = phone.chars().filter(|c| c.is_ascii_digit()).collect();
    let tail = if digits.len() > 10 {
        &digits[digits.len() - 10..]
    } else {
        digits.as_str()
    };
    format!("8080000000{:0>10}", tail)
}

fn derive_gb_channel_code(gb_dev: &str, ch_no: u8) -> String {
    format!("{}132{:07}", &gb_dev[..10], u32::from(ch_no))
}

struct ConnectedTerm {
    phone_wire: String,
    version_2019: bool,
    tx: mpsc::Sender<Vec<u8>>,
}

struct Active1078Stream {
    stream_id: String,
    zlm_rtp_port: u16,
    packets: u64,
    bytes: u64,
}

#[derive(Default)]
struct Inner {
    listen_808: Option<SocketAddr>,
    listen_1078: Option<SocketAddr>,
    conns: HashMap<String, ConnectedTerm>,
    pending_queries: HashMap<(String, u16), oneshot::Sender<Vec<jt::ResourceItem>>>,
    streams: HashMap<(String, u8), Active1078Stream>,
    #[cfg(test)]
    media_override: Option<Media>,
}

#[derive(Default, Clone)]
pub struct Jt808Pool {
    inner: Arc<Mutex<Inner>>,
    seq: Arc<AtomicU16>,
}

impl Jt808Pool {
    #[cfg(test)]
    pub async fn configure_for_test(&self, media: Media) {
        self.inner.lock().await.media_override = Some(media);
    }

    fn next_seq(&self) -> u16 {
        self.seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1)
    }

    async fn resolve_candidates(&self, a: &App, zone: &str) -> Vec<Media> {
        #[cfg(test)]
        {
            if let Some(m) = self.inner.lock().await.media_override.clone() {
                return vec![m];
            }
        }
        a.media.select_candidates(a, zone, None, None).await
    }

    pub async fn start_listeners(
        &self,
        a: &App,
        addr_808: &str,
        addr_1078: &str,
    ) -> std::io::Result<(SocketAddr, SocketAddr)> {
        let l808 = TcpListener::bind(addr_808).await?;
        let l1078 = TcpListener::bind(addr_1078).await?;
        let a808 = l808.local_addr()?;
        let a1078 = l1078.local_addr()?;
        {
            let mut inner = self.inner.lock().await;
            inner.listen_808 = Some(a808);
            inner.listen_1078 = Some(a1078);
        }
        let app_808 = a.clone();
        tokio::spawn(async move {
            while let Ok((stream, _peer)) = l808.accept().await {
                let app = app_808.clone();
                tokio::spawn(handle_808_conn(app, stream));
            }
        });
        let pool_1078 = self.clone();
        let live_1078 = a.live.clone();
        tokio::spawn(async move {
            while let Ok((stream, _peer)) = l1078.accept().await {
                let pool = pool_1078.clone();
                let live = live_1078.clone();
                tokio::spawn(handle_1078_conn(pool, live, stream));
            }
        });
        Ok((a808, a1078))
    }

    async fn send_packet(&self, norm_phone: &str, msg_id: u16, body: Vec<u8>) -> Option<u16> {
        let (tx, phone_wire, v2019) = {
            let inner = self.inner.lock().await;
            let c = inner.conns.get(norm_phone)?;
            (c.tx.clone(), c.phone_wire.clone(), c.version_2019)
        };
        let seq = self.next_seq();
        let wire = jt::encode_packet(&jt::Packet {
            msg_id,
            version_2019: v2019,
            phone: phone_wire,
            seq,
            body,
        });
        tx.send(wire).await.ok()?;
        Some(seq)
    }

    pub async fn start_channel_live(
        &self,
        a: &App,
        channel_id: &str,
        is_sub: bool,
    ) -> Result<(String, Media), Code> {
        let (device_id, ch_code): (String, String) =
            wvp_storage::db::query_as("SELECT device_id,code FROM channels WHERE channel_id=? AND source_type='jt808'")
                .bind(channel_id)
                .fetch_optional(&a.db)
                .await
                .map_err(internal)?
                .ok_or(Code::NOT_FOUND)?;
        let phone: String =
            wvp_storage::db::query_scalar("SELECT phone FROM jt808_terminals WHERE gb_device_id=?")
                .bind(&device_id)
                .fetch_optional(&a.db)
                .await
                .map_err(internal)?
                .ok_or(Code::NOT_FOUND)?;
        let ch_no: u8 = ch_code
            .get(ch_code.len().saturating_sub(2)..)
            .and_then(|s| s.parse::<u8>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(1);

        let norm = normalize_phone(&phone);
        let zone: String =
            wvp_storage::db::query_scalar("SELECT network_zone FROM devices WHERE id=?")
                .bind(&device_id)
                .fetch_optional(&a.db)
                .await
                .map_err(internal)?
                .unwrap_or_else(|| "lan".into());
        let candidates = self.resolve_candidates(a, &zone).await;
        if candidates.is_empty() {
            return Err(Code::SERVICE_UNAVAILABLE);
        }
        let stream_id = format!("wvp_jt_{}_{}", norm, ch_no);
        let ssrc = format!("0808{:06}", rand::random::<u32>() % 1_000_000);
        let mut chosen = None;
        for cand in candidates {
            let _slot = a.media.reserve(cand.node_id());
            if let Some(port) = cand.open(&stream_id, &ssrc).await {
                chosen = Some((cand, port));
                break;
            }
        }
        let Some((media, zlm_port)) = chosen else {
            return Err(Code::BAD_GATEWAY);
        };

        let (ingress_ip, ingress_port) = {
            let mut inner = self.inner.lock().await;
            inner.streams.insert(
                (norm.clone(), ch_no),
                Active1078Stream {
                    stream_id: stream_id.clone(),
                    zlm_rtp_port: zlm_port,
                    packets: 0,
                    bytes: 0,
                },
            );
            match inner.listen_1078 {
                Some(addr) => (addr.ip().to_string(), addr.port()),
                None => (media.ip.to_string(), zlm_port),
            }
        };

        let body = jt::encode_live_av_req(
            &ingress_ip,
            ingress_port,
            0,
            ch_no,
            0,
            u8::from(is_sub),
        );
        self.send_packet(&norm, jt::MSG_LIVE_AV_REQ, body)
            .await
            .ok_or(Code::CONFLICT)?;
        Ok((stream_id, media))
    }

    pub async fn stop_channel_live(&self, db: &DbPool, channel_id: &str) {
        let row: Option<(String, String)> = wvp_storage::db::query_as(
            "SELECT t.phone,c.code FROM channels c JOIN jt808_terminals t ON t.gb_device_id=c.device_id WHERE c.channel_id=?",
        )
        .bind(channel_id)
        .fetch_optional(db)
        .await
        .ok()
        .flatten();
        if let Some((phone, ch_code)) = row {
            let norm = normalize_phone(&phone);
            let ch_no: u8 = ch_code
                .get(ch_code.len().saturating_sub(2)..)
                .and_then(|s| s.parse::<u8>().ok())
                .filter(|&n| n > 0)
                .unwrap_or(1);
            let body = jt::encode_live_av_ctrl(ch_no, 0, 0, 0);
            let _ = self.send_packet(&norm, jt::MSG_LIVE_AV_CTRL, body).await;
            self.inner.lock().await.streams.remove(&(norm, ch_no));
        }
    }
}

async fn ensure_terminal_and_channels(
    db: &DbPool,
    phone_norm: &str,
    plate_no: &str,
    plate_color: u8,
    version_2019: bool,
) -> Result<(String, String, String), sqlx::Error> {
    let existing: Option<(String, String, String, i64)> = wvp_storage::db::query_as(
        "SELECT id,gb_device_id,auth_code,channel_count FROM jt808_terminals WHERE phone=?",
    )
    .bind(phone_norm)
    .fetch_optional(db)
    .await?;

    let (id, gb_dev, auth_code, ch_cnt) = if let Some((id, gb, ac, cnt)) = existing {
        let auth = if ac.is_empty() { rand_hex16() } else { ac };
        wvp_storage::db::query(
            "UPDATE jt808_terminals SET plate_no=CASE WHEN ?='' THEN plate_no ELSE ? END,plate_color=?,protocol_version=?,auth_code=?,updated=CURRENT_TIMESTAMP WHERE id=?",
        )
        .bind(plate_no)
        .bind(plate_no)
        .bind(i64::from(plate_color))
        .bind(if version_2019 { "2019" } else { "2013" })
        .bind(&auth)
        .bind(&id)
        .execute(db)
        .await?;
        (id, gb, auth, cnt)
    } else {
        let id = format!("jt-{}", &rand_hex16()[..10]);
        let gb_dev = derive_gb_device_id(phone_norm);
        let auth = rand_hex16();
        let display_name = if plate_no.is_empty() {
            format!("部标终端 {phone_norm}")
        } else {
            plate_no.to_owned()
        };
        wvp_storage::db::query(
            "INSERT INTO jt808_terminals(id,phone,name,plate_no,plate_color,protocol_version,auth_code,channel_count,gb_device_id,status) VALUES(?,?,?,?,?,?,?,4,?,'offline')",
        )
        .bind(&id)
        .bind(phone_norm)
        .bind(&display_name)
        .bind(plate_no)
        .bind(i64::from(plate_color))
        .bind(if version_2019 { "2019" } else { "2013" })
        .bind(&auth)
        .bind(&gb_dev)
        .execute(db)
        .await?;
        (id, gb_dev, auth, 4)
    };

    sync_virtual_gb_channels(
        db,
        &gb_dev,
        if plate_no.is_empty() { phone_norm } else { plate_no },
        ch_cnt.clamp(1, 16) as u8,
    )
    .await?;
    Ok((id, gb_dev, auth_code))
}

async fn sync_virtual_gb_channels(
    db: &DbPool,
    gb_dev: &str,
    dev_name: &str,
    ch_count: u8,
) -> Result<(), sqlx::Error> {
    wvp_storage::db::query(
        "INSERT INTO devices(id,name,source_type) VALUES(?,?,'jt808') ON CONFLICT(id) DO UPDATE SET name=excluded.name",
    )
    .bind(gb_dev)
    .bind(dev_name)
    .execute(db)
    .await?;
    for n in 1..=ch_count {
        let code = derive_gb_channel_code(gb_dev, n);
        let ch_name = format!("{dev_name}-CH{n}");
        let ch_id = format!("jtch-{gb_dev}-{n:02}");
        wvp_storage::db::query(
            "INSERT INTO channels(channel_id,device_id,code,name,parent,civil_code,business_group,source_type,status,revision) VALUES(?,?,?,?,?,'','','jt808','ON',1) ON CONFLICT(device_id,code) DO UPDATE SET name=excluded.name,status='ON',updated=CURRENT_TIMESTAMP",
        )
        .bind(&ch_id)
        .bind(gb_dev)
        .bind(&code)
        .bind(&ch_name)
        .bind(gb_dev)
        .execute(db)
        .await?;
    }
    Ok(())
}

async fn handle_808_conn(a: App, stream: TcpStream) {
    let (mut reader, mut writer) = stream.into_split();
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(32);
    let write_task = tokio::spawn(async move {
        while let Some(buf) = rx.recv().await {
            if writer.write_all(&buf).await.is_err() {
                break;
            }
        }
    });

    let mut pending = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut bound_phone: Option<String> = None;

    while let Ok(n) = reader.read(&mut tmp).await {
        if n == 0 {
            break;
        }
        pending.extend_from_slice(&tmp[..n]);
        if pending.len() > 262_144 {
            pending.clear();
            break;
        }
        while let Some(frame) = jt::extract_frame(&mut pending) {
            let Ok(pkt) = jt::decode_packet(&frame) else {
                continue;
            };
            let norm = normalize_phone(&pkt.phone);
            bound_phone = Some(norm.clone());
            a.jt808.inner.lock().await.conns.insert(
                norm.clone(),
                ConnectedTerm {
                    phone_wire: pkt.phone.clone(),
                    version_2019: pkt.version_2019,
                    tx: tx.clone(),
                },
            );
            let reply_seq = a.jt808.next_seq();
            match pkt.msg_id {
                jt::MSG_REGISTER => {
                    let req = jt::decode_register(&pkt.body, pkt.version_2019).ok();
                    let plate = req.as_ref().map(|r| r.plate_no.as_str()).unwrap_or("");
                    let color = req.as_ref().map(|r| r.plate_color).unwrap_or(0);
                    let resp_body = match ensure_terminal_and_channels(
                        &a.db,
                        &norm,
                        plate,
                        color,
                        pkt.version_2019,
                    )
                    .await
                    {
                        Ok((_, _, auth_code)) => jt::encode_register_resp(pkt.seq, 0, &auth_code),
                        Err(_) => jt::encode_register_resp(pkt.seq, 4, ""),
                    };
                    let wire = jt::encode_packet(&jt::Packet {
                        msg_id: jt::MSG_REGISTER_RESP,
                        version_2019: pkt.version_2019,
                        phone: pkt.phone.clone(),
                        seq: reply_seq,
                        body: resp_body,
                    });
                    let _ = tx.send(wire).await;
                }
                jt::MSG_AUTH => {
                    let supplied = String::from_utf8_lossy(&pkt.body).trim().to_owned();
                    let expected: Option<String> = wvp_storage::db::query_scalar(
                        "SELECT auth_code FROM jt808_terminals WHERE phone=?",
                    )
                    .bind(&norm)
                    .fetch_optional(&a.db)
                    .await
                    .ok()
                    .flatten();
                    let ok = expected.is_some_and(|e| !e.is_empty() && e == supplied);
                    if ok {
                        let _ = wvp_storage::db::query(
                            "UPDATE jt808_terminals SET status='online',last_seen=?,updated=CURRENT_TIMESTAMP WHERE phone=?",
                        )
                        .bind(now_epoch())
                        .bind(&norm)
                        .execute(&a.db)
                        .await;
                    }
                    let wire = jt::encode_packet(&jt::Packet {
                        msg_id: jt::MSG_PLAT_GENERAL_ACK,
                        version_2019: pkt.version_2019,
                        phone: pkt.phone.clone(),
                        seq: reply_seq,
                        body: jt::encode_general_ack(pkt.seq, pkt.msg_id, if ok { 0 } else { 1 }),
                    });
                    let _ = tx.send(wire).await;
                }
                jt::MSG_HEARTBEAT => {
                    let _ = wvp_storage::db::query(
                        "UPDATE jt808_terminals SET status='online',last_seen=?,updated=CURRENT_TIMESTAMP WHERE phone=?",
                    )
                    .bind(now_epoch())
                    .bind(&norm)
                    .execute(&a.db)
                    .await;
                    let wire = jt::encode_packet(&jt::Packet {
                        msg_id: jt::MSG_PLAT_GENERAL_ACK,
                        version_2019: pkt.version_2019,
                        phone: pkt.phone.clone(),
                        seq: reply_seq,
                        body: jt::encode_general_ack(pkt.seq, pkt.msg_id, 0),
                    });
                    let _ = tx.send(wire).await;
                }
                jt::MSG_LOCATION => {
                    if let Ok(loc) = jt::decode_location(&pkt.body) {
                        let now = now_epoch();
                        let _ = wvp_storage::db::query(
                            "UPDATE jt808_terminals SET status='online',last_seen=?,last_lng=?,last_lat=?,updated=CURRENT_TIMESTAMP WHERE phone=?",
                        )
                        .bind(now)
                        .bind(loc.longitude)
                        .bind(loc.latitude)
                        .bind(&norm)
                        .execute(&a.db)
                        .await;
                        if let Ok(Some(gb_dev)) = wvp_storage::db::query_scalar::<String>(
                            "SELECT gb_device_id FROM jt808_terminals WHERE phone=?",
                        )
                        .bind(&norm)
                        .fetch_optional(&a.db)
                        .await
                        {
                            let ch1_code = derive_gb_channel_code(&gb_dev, 1);
                            let ep = alarm::parse_time_epoch(&loc.recorded_at);
                            alarm::ingest_position(
                                &a.db,
                                alarm::PositionEvent {
                                    device_id: gb_dev.clone(),
                                    channel_code: ch1_code.clone(),
                                    longitude: loc.longitude,
                                    latitude: loc.latitude,
                                    speed: loc.speed_kmh,
                                    direction: loc.direction,
                                    altitude: loc.altitude,
                                    recorded_at: loc.recorded_at.clone(),
                                    recorded_epoch: ep,
                                },
                            )
                            .await;
                            if loc.alarm_flags != 0 {
                                let _ = a
                                    .alarms
                                    .ingest_alarm(
                                        &a.db,
                                        &a.live,
                                        alarm::AlarmEvent {
                                            device_id: gb_dev,
                                            channel_code: ch1_code,
                                            alarm_time: loc.recorded_at,
                                            alarm_epoch: ep,
                                            alarm_priority: "1".into(),
                                            alarm_method: "4".into(),
                                            alarm_type: format!("jt808_{:08x}", loc.alarm_flags),
                                            description: format!(
                                                "车载部标 808 报警 (flags=0x{:08x})",
                                                loc.alarm_flags
                                            ),
                                            longitude: Some(loc.longitude),
                                            latitude: Some(loc.latitude),
                                        },
                                    )
                                    .await;
                            }
                        }
                    }
                    let wire = jt::encode_packet(&jt::Packet {
                        msg_id: jt::MSG_PLAT_GENERAL_ACK,
                        version_2019: pkt.version_2019,
                        phone: pkt.phone.clone(),
                        seq: reply_seq,
                        body: jt::encode_general_ack(pkt.seq, pkt.msg_id, 0),
                    });
                    let _ = tx.send(wire).await;
                }
                jt::MSG_RESOURCE_RESP => {
                    if let Ok((ack_seq, items)) = jt::decode_resource_resp(&pkt.body)
                        && let Some(waiter) = a
                            .jt808
                            .inner
                            .lock()
                            .await
                            .pending_queries
                            .remove(&(norm.clone(), ack_seq))
                    {
                        let _ = waiter.send(items);
                    }
                }
                _ => {
                    let wire = jt::encode_packet(&jt::Packet {
                        msg_id: jt::MSG_PLAT_GENERAL_ACK,
                        version_2019: pkt.version_2019,
                        phone: pkt.phone.clone(),
                        seq: reply_seq,
                        body: jt::encode_general_ack(pkt.seq, pkt.msg_id, 0),
                    });
                    let _ = tx.send(wire).await;
                }
            }
        }
    }

    if let Some(norm) = bound_phone {
        a.jt808.inner.lock().await.conns.remove(&norm);
        let _ = wvp_storage::db::query(
            "UPDATE jt808_terminals SET status='offline',updated=CURRENT_TIMESTAMP WHERE phone=?",
        )
        .bind(&norm)
        .execute(&a.db)
        .await;
    }
    write_task.abort();
}

async fn handle_1078_conn(pool: Jt808Pool, live: crate::live::Pool, mut stream: TcpStream) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    while let Ok(n) = stream.read(&mut tmp).await {
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > 2 * 1024 * 1024 {
            buf.clear();
            break;
        }
        while let Some(pkt) = jt::rtp1078::extract_packet(&mut buf) {
            let norm = normalize_phone(&pkt.sim);
            let notify_stream = {
                let mut inner = pool.inner.lock().await;
                if let Some(st) = inner.streams.get_mut(&(norm, pkt.channel)) {
                    let first = st.packets == 0;
                    st.packets += 1;
                    st.bytes += pkt.payload.len() as u64;
                    let _ = st.zlm_rtp_port;
                    first.then(|| st.stream_id.clone())
                } else {
                    None
                }
            };
            if let Some(stream_id) = notify_stream {
                live.notify(&stream_id, true).await;
            }
        }
    }
}

// === REST API Handlers ===

pub async fn status(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let inner = a.jt808.inner.lock().await;
    let total_packets: u64 = inner.streams.values().map(|s| s.packets).sum();
    let total_bytes: u64 = inner.streams.values().map(|s| s.bytes).sum();
    Ok(Json(json!({
        "listen_808": inner.listen_808.map(|s| s.to_string()),
        "listen_1078": inner.listen_1078.map(|s| s.to_string()),
        "connected": inner.conns.len(),
        "active_streams": inner.streams.len(),
        "total_packets": total_packets,
        "total_bytes": total_bytes,
    })))
}

#[derive(Deserialize, Default)]
pub struct Jt808ListQuery {
    #[serde(default)]
    pub page: Option<usize>,
    #[serde(default)]
    pub page_size: Option<usize>,
    #[serde(default)]
    pub q: String,
    #[serde(default)]
    pub status: String,
}

pub async fn list_terminals(
    State(a): State<App>,
    h: HeaderMap,
    axum::extract::Query(pq): axum::extract::Query<Jt808ListQuery>,
) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let (all_ch, allowed) = auth::allowed_channels_for_action(&a.db, &user, "device:list").await?;
    let rows = wvp_storage::db::query("SELECT * FROM jt808_terminals ORDER BY created DESC, id DESC")
        .fetch_all(&a.db)
        .await
        .map_err(internal)?;
    let kw = pq.q.trim().to_ascii_lowercase();
    let st_f = pq.status.trim().to_ascii_lowercase();
    let mut cnt_total = 0usize;
    let mut cnt_online = 0usize;
    let mut cnt_offline = 0usize;
    let mut out = Vec::new();
    for r in rows {
        let gb_device_id: String = r.get("gb_device_id");
        if !all_ch {
            let chs: Vec<String> =
                wvp_storage::db::query_scalar("SELECT channel_id FROM channels WHERE device_id=?")
                    .bind(&gb_device_id)
                    .fetch_all(&a.db)
                    .await
                    .map_err(internal)?;
            if !chs.iter().any(|c| allowed.contains(c)) {
                continue;
            }
        }
        let name: String = r.get("name");
        let phone: String = r.get("phone");
        let plate_no: String = r.get("plate_no");
        let status: String = r.get("status");
        cnt_total += 1;
        if status == "online" {
            cnt_online += 1;
        } else {
            cnt_offline += 1;
        }
        if !kw.is_empty()
            && !name.to_ascii_lowercase().contains(&kw)
            && !phone.to_ascii_lowercase().contains(&kw)
            && !plate_no.to_ascii_lowercase().contains(&kw)
            && !gb_device_id.to_ascii_lowercase().contains(&kw)
        {
            continue;
        }
        if !st_f.is_empty() && st_f != "all" && status.to_ascii_lowercase() != st_f {
            continue;
        }
        out.push(json!({
            "id": r.get::<String, _>("id"),
            "phone": phone,
            "name": name,
            "plate_no": plate_no,
            "plate_color": r.get::<i64, _>("plate_color"),
            "protocol_version": r.get::<String, _>("protocol_version"),
            "channel_count": r.get::<i64, _>("channel_count"),
            "gb_device_id": gb_device_id,
            "status": status,
            "last_seen": r.get::<Option<i64>, _>("last_seen"),
            "last_lng": r.get::<Option<f64>, _>("last_lng"),
            "last_lat": r.get::<Option<f64>, _>("last_lat"),
            "created": r.get::<String, _>("created"),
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
                "online": cnt_online,
                "offline": cnt_offline,
            }
        })));
    }
    Ok(Json(Value::Array(out)))
}

fn default_ch_cnt() -> i64 {
    4
}
fn default_ver() -> String {
    "2019".into()
}

#[derive(Deserialize)]
pub struct CreateTermInput {
    phone: String,
    name: String,
    #[serde(default)]
    plate_no: String,
    #[serde(default)]
    plate_color: i64,
    #[serde(default = "default_ver")]
    protocol_version: String,
    #[serde(default = "default_ch_cnt")]
    channel_count: i64,
    #[serde(default)]
    gb_device_id: String,
}

pub async fn create_terminal(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<CreateTermInput>,
) -> Result<(Code, Json<Value>), Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let norm = normalize_phone(&p.phone);
    let name = p.name.trim();
    if !(6..=20).contains(&norm.len())
        || !(1..=80).contains(&name.chars().count())
        || !(1..=16).contains(&p.channel_count)
    {
        return Err(Code::BAD_REQUEST);
    }
    let ver = if p.protocol_version == "2013" {
        "2013"
    } else {
        "2019"
    };
    let gb_dev = if p.gb_device_id.trim().is_empty() {
        derive_gb_device_id(&norm)
    } else {
        let g = p.gb_device_id.trim();
        if !wvp_core::digits(g, 20) {
            return Err(Code::BAD_REQUEST);
        }
        g.to_owned()
    };
    let id = format!("jt-{}", &rand_hex16()[..10]);
    let auth_code = rand_hex16();
    let res = wvp_storage::db::query(
        "INSERT INTO jt808_terminals(id,phone,name,plate_no,plate_color,protocol_version,auth_code,channel_count,gb_device_id,status) VALUES(?,?,?,?,?,?,?,?,?,'offline') ON CONFLICT DO NOTHING",
    )
    .bind(&id)
    .bind(&norm)
    .bind(name)
    .bind(p.plate_no.trim())
    .bind(p.plate_color.clamp(0, 9))
    .bind(ver)
    .bind(&auth_code)
    .bind(p.channel_count)
    .bind(&gb_dev)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    if res.rows_affected() == 0 {
        return Err(Code::CONFLICT);
    }
    sync_virtual_gb_channels(&a.db, &gb_dev, name, p.channel_count as u8)
        .await
        .map_err(internal)?;
    audit::record(&a.db, &actor, "jt808.terminal.add", &id, &norm).await;
    Ok((
        Code::CREATED,
        Json(json!({"id": id, "phone": norm, "gb_device_id": gb_dev})),
    ))
}

#[derive(Deserialize)]
pub struct UpdateTermInput {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    plate_no: Option<String>,
    #[serde(default)]
    channel_count: Option<i64>,
    #[serde(default)]
    protocol_version: Option<String>,
}

pub async fn update_terminal(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<UpdateTermInput>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let row = wvp_storage::db::query("SELECT name,plate_no,channel_count,protocol_version,gb_device_id FROM jt808_terminals WHERE id=?")
        .bind(&id)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)?;
    let name = p
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| row.get::<String, _>("name"));
    let plate_no = p
        .plate_no
        .as_deref()
        .map(str::trim)
        .map(str::to_owned)
        .unwrap_or_else(|| row.get::<String, _>("plate_no"));
    let ch_cnt = p.channel_count.unwrap_or(row.get("channel_count"));
    if !(1..=16).contains(&ch_cnt) || !(1..=80).contains(&name.chars().count()) {
        return Err(Code::BAD_REQUEST);
    }
    let ver = match p.protocol_version.as_deref() {
        Some("2013") => "2013".to_owned(),
        Some("2019") => "2019".to_owned(),
        None => row.get::<String, _>("protocol_version"),
        _ => return Err(Code::BAD_REQUEST),
    };
    let gb_dev: String = row.get("gb_device_id");
    wvp_storage::db::query(
        "UPDATE jt808_terminals SET name=?,plate_no=?,channel_count=?,protocol_version=?,updated=CURRENT_TIMESTAMP WHERE id=?",
    )
    .bind(&name)
    .bind(&plate_no)
    .bind(ch_cnt)
    .bind(&ver)
    .bind(&id)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    sync_virtual_gb_channels(&a.db, &gb_dev, &name, ch_cnt as u8)
        .await
        .map_err(internal)?;
    audit::record(&a.db, &actor, "jt808.terminal.update", &id, &name).await;
    Ok(Code::OK)
}

pub async fn delete_terminal(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let gb_dev: Option<String> =
        wvp_storage::db::query_scalar("SELECT gb_device_id FROM jt808_terminals WHERE id=?")
            .bind(&id)
            .fetch_optional(&a.db)
            .await
            .map_err(internal)?;
    let Some(gb_dev) = gb_dev else {
        return Err(Code::NOT_FOUND);
    };
    wvp_storage::db::query("DELETE FROM jt808_terminals WHERE id=?")
        .bind(&id)
        .execute(&a.db)
        .await
        .map_err(internal)?;
    wvp_storage::db::query("DELETE FROM channels WHERE device_id=?")
        .bind(&gb_dev)
        .execute(&a.db)
        .await
        .map_err(internal)?;
    wvp_storage::db::query("DELETE FROM devices WHERE id=?")
        .bind(&gb_dev)
        .execute(&a.db)
        .await
        .map_err(internal)?;
    audit::record(&a.db, &actor, "jt808.terminal.delete", &id, "").await;
    Ok(Code::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct QueryRecsInput {
    #[serde(default = "one_u8")]
    channel: u8,
    start_time: String,
    end_time: String,
}
fn one_u8() -> u8 {
    1
}

pub async fn query_records(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<QueryRecsInput>,
) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "live:play", "*").await?;
    let phone: String = wvp_storage::db::query_scalar("SELECT phone FROM jt808_terminals WHERE id=?")
        .bind(&id)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)?;
    let norm = normalize_phone(&phone);
    let body = jt::encode_query_resources(
        p.channel,
        &jt::iso_to_yymmdd(&p.start_time),
        &jt::iso_to_yymmdd(&p.end_time),
        0,
        0,
        0,
    );
    let (tx, rx) = oneshot::channel();
    let seq = a
        .jt808
        .send_packet(&norm, jt::MSG_QUERY_RESOURCES, body)
        .await
        .ok_or(Code::CONFLICT)?;
    a.jt808
        .inner
        .lock()
        .await
        .pending_queries
        .insert((norm.clone(), seq), tx);
    let items = tokio::time::timeout(Duration::from_secs(5), rx)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    a.jt808.inner.lock().await.pending_queries.remove(&(norm, seq));
    Ok(Json(json!({"items": items})))
}

#[derive(Deserialize)]
pub struct PlaybackInput {
    #[serde(default = "one_u8")]
    channel: u8,
    start_time: String,
    end_time: String,
    #[serde(default)]
    playback_mode: u8,
    #[serde(default)]
    fast_rate: u8,
}

pub async fn playback_start(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<PlaybackInput>,
) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "live:play", "*").await?;
    let phone: String = wvp_storage::db::query_scalar("SELECT phone FROM jt808_terminals WHERE id=?")
        .bind(&id)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)?;
    let norm = normalize_phone(&phone);
    let (ip, port) = {
        let inner = a.jt808.inner.lock().await;
        match inner.listen_1078 {
            Some(addr) => (addr.ip().to_string(), addr.port()),
            None => ("127.0.0.1".into(), 10780),
        }
    };
    let body = jt::encode_playback_req(
        &ip,
        port,
        0,
        p.channel,
        0,
        0,
        0,
        p.playback_mode,
        p.fast_rate,
        &p.start_time,
        &p.end_time,
    );
    let seq = a
        .jt808
        .send_packet(&norm, jt::MSG_PLAYBACK_REQ, body)
        .await
        .ok_or(Code::CONFLICT)?;
    Ok(Json(json!({"seq": seq, "channel": p.channel})))
}

#[derive(Deserialize)]
pub struct PlaybackCtrlInput {
    #[serde(default = "one_u8")]
    channel: u8,
    ctrl: u8,
    #[serde(default)]
    fast_rate: u8,
    #[serde(default)]
    drag_time: String,
}

pub async fn playback_control(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<PlaybackCtrlInput>,
) -> Result<Code, Code> {
    auth::authorize(&a, &h, "live:play", "*").await?;
    let phone: String = wvp_storage::db::query_scalar("SELECT phone FROM jt808_terminals WHERE id=?")
        .bind(&id)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)?;
    let norm = normalize_phone(&phone);
    let body = jt::encode_playback_ctrl(p.channel, p.ctrl, p.fast_rate, &p.drag_time);
    a.jt808
        .send_packet(&norm, jt::MSG_PLAYBACK_CTRL, body)
        .await
        .ok_or(Code::CONFLICT)?;
    Ok(Code::OK)
}

#[derive(Deserialize)]
pub struct UploadInput {
    ftp_ip: String,
    ftp_port: u16,
    #[serde(default)]
    user: String,
    #[serde(default)]
    pass: String,
    #[serde(default)]
    path: String,
    #[serde(default = "one_u8")]
    channel: u8,
    start_time: String,
    end_time: String,
}

pub async fn file_upload(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(p): Json<UploadInput>,
) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "live:play", "*").await?;
    let phone: String = wvp_storage::db::query_scalar("SELECT phone FROM jt808_terminals WHERE id=?")
        .bind(&id)
        .fetch_optional(&a.db)
        .await
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)?;
    let norm = normalize_phone(&phone);
    let body = jt::encode_file_upload_req(
        &p.ftp_ip,
        p.ftp_port,
        &p.user,
        &p.pass,
        &p.path,
        p.channel,
        &p.start_time,
        &p.end_time,
    );
    let seq = a
        .jt808
        .send_packet(&norm, jt::MSG_FILE_UPLOAD_REQ, body)
        .await
        .ok_or(Code::CONFLICT)?;
    Ok(Json(json!({"seq": seq})))
}
