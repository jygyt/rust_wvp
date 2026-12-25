//! Real-time Server-Sent Events (SSE) control-plane push bus (`/api/v1/events`).
//! Broadcasts `stream_ready`, `alarm`, and `device_status` events, filtering
//! every message strictly against the subscriber's same-role channel scope.

use crate::{App, Code, auth};
use axum::{
    extract::State,
    http::HeaderMap,
    response::sse::{Event, KeepAlive, Sse},
};
use futures_core::Stream;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};
use tokio::sync::{broadcast, mpsc};

#[derive(Clone, Debug)]
pub struct BusEvent {
    pub kind: &'static str,
    pub channel_id: Option<String>,
    pub device_id: Option<String>,
    pub payload: Value,
}

#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<BusEvent>,
}

impl Default for EventBus {
    fn default() -> Self {
        let (tx, _) = broadcast::channel(512);
        Self { tx }
    }
}

impl EventBus {
    pub fn subscribe(&self) -> broadcast::Receiver<BusEvent> {
        self.tx.subscribe()
    }

    pub fn publish_stream_ready(
        &self,
        channel_id: &str,
        profile: &str,
        video_codec: &str,
        width: u32,
        height: u32,
    ) {
        let _ = self.tx.send(BusEvent {
            kind: "stream_ready",
            channel_id: Some(channel_id.to_owned()),
            device_id: None,
            payload: json!({
                "channel_id": channel_id,
                "profile": profile,
                "video_codec": video_codec,
                "width": width,
                "height": height,
            }),
        });
    }

    pub fn publish_alarm(&self, id: &str, channel_id: &str, ev: &crate::alarm::AlarmEvent) {
        let _ = self.tx.send(BusEvent {
            kind: "alarm",
            channel_id: (!channel_id.is_empty()).then(|| channel_id.to_owned()),
            device_id: (!ev.device_id.is_empty()).then(|| ev.device_id.clone()),
            payload: json!({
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

pub async fn sse_stream(
    State(a): State<App>,
    h: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let (all_ch, allowed) = auth::allowed_channels_for_action(&a.db, &user, "device:list").await?;
    let mut rx = a.events.subscribe();
    let (tx, out_rx) = mpsc::channel::<Result<Event, Infallible>>(64);

    // Send initial connected heartbeat event
    let _ = tx.try_send(Ok(Event::default()
        .event("connected")
        .data(json!({"user": user}).to_string())));

    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    let permitted = all_ch
                        || ev
                            .channel_id
                            .as_ref()
                            .is_some_and(|c| allowed.contains(c))
                        || ev
                            .device_id
                            .as_ref()
                            .is_some_and(|d| allowed.contains(d));
                    if !permitted {
                        continue;
                    }
                    let sse = Event::default()
                        .event(ev.kind)
                        .data(ev.payload.to_string());
                    if tx.send(Ok(sse)).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    Ok(Sse::new(MpscEventStream { rx: out_rx })
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("ping")))
}
