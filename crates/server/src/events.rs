//! Real-time Server-Sent Events (SSE) control-plane push bus (`/api/v1/events`).
//! Broadcasts monotonic `seq`-stamped `stream_ready`, `alarm`, `device_changed`,
//! `channels_changed`, and `resync` events, filtering every message strictly
//! against the subscriber's same-role device/channel scope.

use crate::{App, Code, auth};
use axum::{
    extract::State,
    http::HeaderMap,
    response::sse::{Event, KeepAlive, Sse},
};
use futures_core::Stream;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    convert::Infallible,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::sync::{broadcast, mpsc};

#[derive(Clone, Debug)]
pub struct BusEvent {
    pub seq: u64,
    pub kind: &'static str,
    pub channel_id: Option<String>,
    pub device_id: Option<String>,
    pub payload: Value,
}

#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<BusEvent>,
    seq: Arc<AtomicU64>,
}

impl Default for EventBus {
    fn default() -> Self {
        let (tx, _) = broadcast::channel(512);
        Self {
            tx,
            seq: Arc::new(AtomicU64::new(0)),
        }
    }
}

impl EventBus {
    pub fn subscribe(&self) -> broadcast::Receiver<BusEvent> {
        self.tx.subscribe()
    }

    pub fn current_seq(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn publish_stream_ready(
        &self,
        channel_id: &str,
        profile: &str,
        video_codec: &str,
        width: u32,
        height: u32,
    ) {
        let seq = self.next_seq();
        let _ = self.tx.send(BusEvent {
            seq,
            kind: "stream_ready",
            channel_id: Some(channel_id.to_owned()),
            device_id: None,
            payload: json!({
                "seq": seq,
                "channel_id": channel_id,
                "profile": profile,
                "video_codec": video_codec,
                "width": width,
                "height": height,
            }),
        });
    }

    pub fn publish_alarm(&self, id: &str, channel_id: &str, ev: &crate::alarm::AlarmEvent) {
        let seq = self.next_seq();
        let _ = self.tx.send(BusEvent {
            seq,
            kind: "alarm",
            channel_id: (!channel_id.is_empty()).then(|| channel_id.to_owned()),
            device_id: (!ev.device_id.is_empty()).then(|| ev.device_id.clone()),
            payload: json!({
                "seq": seq,
                "id": id,
                "device_id": ev.device_id,
                "channel_id": channel_id,
                "alarm_type": ev.alarm_type,
                "priority": ev.alarm_priority,
                "description": ev.description,
                "alarm_time": ev.alarm_time,
            }),
        });
    }

    pub fn publish_device_changed(
        &self,
        device_id: &str,
        action: &str,
        status: Option<&str>,
        transport: Option<&str>,
        sync: Option<&str>,
    ) {
        let seq = self.next_seq();
        let _ = self.tx.send(BusEvent {
            seq,
            kind: "device_changed",
            channel_id: None,
            device_id: Some(device_id.to_owned()),
            payload: json!({
                "seq": seq,
                "device_id": device_id,
                "action": action,
                "status": status,
                "transport": transport,
                "sync": sync,
            }),
        });
    }

    pub fn publish_channels_changed(
        &self,
        device_id: &str,
        channel_id: Option<&str>,
        action: &str,
    ) {
        let seq = self.next_seq();
        let _ = self.tx.send(BusEvent {
            seq,
            kind: "channels_changed",
            channel_id: channel_id.filter(|s| !s.is_empty()).map(str::to_owned),
            device_id: (!device_id.is_empty()).then(|| device_id.to_owned()),
            payload: json!({
                "seq": seq,
                "device_id": device_id,
                "channel_id": channel_id,
                "action": action,
            }),
        });
    }

    /// Notify active SSE subscribers for `username` to immediately re-validate
    /// their Sa-Token session and refresh (or close on revocation) their scope filter.
    pub fn notify_auth_changed(&self, username: &str) {
        let _ = self.tx.send(BusEvent {
            seq: self.current_seq(),
            kind: "__auth_changed",
            channel_id: None,
            device_id: None,
            payload: json!({ "user": username }),
        });
    }
}

struct MpscEventStream {
    rx: mpsc::Receiver<Result<Event, Infallible>>,
}

impl Stream for MpscEventStream {
    type Item = Result<Event, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

async fn load_allowed_devices(db: &wvp_storage::DbPool, user: &str) -> HashSet<String> {
    wvp_storage::db::query_scalar::<String>(
        "SELECT DISTINCT d.id FROM devices d WHERE EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list' JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND (rs.scope IN ('*', d.id, 'device:' || d.id) OR EXISTS(SELECT 1 FROM channels c WHERE c.device_id=d.id AND c.channel_id=rs.scope)))",
    )
    .bind(user)
    .fetch_all(db)
    .await
    .unwrap_or_default()
    .into_iter()
    .collect()
}

pub async fn sse_stream(
    State(a): State<App>,
    h: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, Code> {
    let tok = crate::token(&h)?;
    let user = auth::has_any_role_with_action_with_token(&a, &tok, "device:list").await?;
    let (mut all_ch, mut allowed_ch) =
        auth::allowed_channels_for_action(&a.db, &user, "device:list").await?;
    let mut allowed_devs: HashSet<String> = if all_ch {
        HashSet::new()
    } else {
        load_allowed_devices(&a.db, &user).await
    };

    let events = a.events.clone();
    let mut rx = events.subscribe();
    let (tx, out_rx) = mpsc::channel::<Result<Event, Infallible>>(64);
    let init_seq = events.current_seq();

    // Send initial connected frame with current monotonic sequence number
    let _ = tx.try_send(Ok(Event::default()
        .id(init_seq.to_string())
        .event("connected")
        .data(json!({"user": user, "seq": init_seq}).to_string())));

    let app_for_task = a.clone();
    let user_for_task = user.clone();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    if ev.kind == "__auth_changed" {
                        if ev.payload["user"].as_str() == Some(user_for_task.as_str()) {
                            match auth::has_any_role_with_action_with_token(
                                &app_for_task,
                                &tok,
                                "device:list",
                            )
                            .await
                            {
                                Ok(_) => {
                                    if let Ok((next_all, next_ch)) =
                                        auth::allowed_channels_for_action(
                                            &app_for_task.db,
                                            &user_for_task,
                                            "device:list",
                                        )
                                        .await
                                    {
                                        all_ch = next_all;
                                        allowed_ch = next_ch;
                                        allowed_devs = if all_ch {
                                            HashSet::new()
                                        } else {
                                            load_allowed_devices(&app_for_task.db, &user_for_task)
                                                .await
                                        };
                                    }
                                }
                                Err(_) => {
                                    let seq = events.current_seq();
                                    let _ = tx
                                        .send(Ok(Event::default()
                                            .id(seq.to_string())
                                            .event("auth_revoked")
                                            .data(
                                                json!({"reason": "revoked", "seq": seq})
                                                    .to_string(),
                                            )))
                                        .await;
                                    break;
                                }
                            }
                        }
                        continue;
                    }
                    let permitted = all_ch
                        || ev
                            .channel_id
                            .as_ref()
                            .is_some_and(|c| allowed_ch.contains(c))
                        || ev
                            .device_id
                            .as_ref()
                            .is_some_and(|d| allowed_devs.contains(d));
                    if !permitted {
                        continue;
                    }
                    let sse = Event::default()
                        .id(ev.seq.to_string())
                        .event(ev.kind)
                        .data(ev.payload.to_string());
                    if tx.send(Ok(sse)).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    let seq = events.current_seq();
                    let sse = Event::default().id(seq.to_string()).event("resync").data(
                        json!({"reason": "lagged", "missed": missed, "seq": seq}).to_string(),
                    );
                    if tx.send(Ok(sse)).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    Ok(Sse::new(MpscEventStream { rx: out_rx }).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    ))
}
