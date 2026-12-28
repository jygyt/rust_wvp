//! Pure-Rust Hikvision ISUP/EHome CMS signaling protocol codec & loopback-ready TCP server.
//! Frame format: [magic: "ISUP"(4)][version: u8][cmd: u16 BE][seq: u32 BE][len: u32 BE][JSON payload]

use crate::ffi::VendorChannelMeta;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Mutex, mpsc, oneshot},
    task::JoinHandle,
};

pub const ISUP_MAGIC: &[u8; 4] = b"ISUP";
const HEADER_LEN: usize = 15;
const MAX_FRAME_LEN: usize = 1024 * 1024;
const MAX_ALARM_RING: usize = 500;

pub const CMD_REGISTER: u16 = 0x0001;
pub const CMD_KEEPALIVE: u16 = 0x0002;
pub const CMD_CATALOG: u16 = 0x0010;
pub const CMD_LIVE_START: u16 = 0x0020;
pub const CMD_LIVE_STOP: u16 = 0x0021;
pub const CMD_PLAYBACK_START: u16 = 0x0030;
pub const CMD_PTZ_CONTROL: u16 = 0x0040;
pub const CMD_ALARM_NOTIFY: u16 = 0x0050;
pub const CMD_RESPONSE: u16 = 0x8000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsupFrame {
    pub version: u8,
    pub cmd: u16,
    pub seq: u32,
    pub payload: Value,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn encode_frame(frame: &IsupFrame) -> Vec<u8> {
    let body = serde_json::to_vec(&frame.payload).unwrap_or_else(|_| b"{}".to_vec());
    let len = u32::try_from(body.len()).unwrap_or(0);
    let mut out = Vec::with_capacity(HEADER_LEN + body.len());
    out.extend_from_slice(ISUP_MAGIC);
    out.push(frame.version);
    out.extend_from_slice(&frame.cmd.to_be_bytes());
    out.extend_from_slice(&frame.seq.to_be_bytes());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&body[..len as usize]);
    out
}

pub fn extract_frame(buf: &mut Vec<u8>) -> Option<IsupFrame> {
    loop {
        if buf.len() < HEADER_LEN {
            return None;
        }
        if &buf[..4] != ISUP_MAGIC {
            if let Some(pos) = buf[1..].windows(4).position(|w| w == ISUP_MAGIC) {
                buf.drain(..=pos);
                continue;
            }
            buf.clear();
            return None;
        }
        let version = buf[4];
        let cmd = u16::from_be_bytes([buf[5], buf[6]]);
        let seq = u32::from_be_bytes([buf[7], buf[8], buf[9], buf[10]]);
        let len = u32::from_be_bytes([buf[11], buf[12], buf[13], buf[14]]) as usize;
        if len > MAX_FRAME_LEN {
            buf.drain(..4);
            continue;
        }
        let total = HEADER_LEN + len;
        if buf.len() < total {
            return None;
        }
        let raw_payload = buf.drain(..total).collect::<Vec<u8>>();
        let payload: Value = match serde_json::from_slice(&raw_payload[HEADER_LEN..]) {
            Ok(v) => v,
            Err(_) => continue,
        };
        return Some(IsupFrame {
            version,
            cmd,
            seq,
            payload,
        });
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct IsupDeviceState {
    pub device_code: String,
    pub model: String,
    pub peer: String,
    pub last_seen_ms: u64,
    pub channels: Vec<VendorChannelMeta>,
}

type SessionMap = HashMap<String, mpsc::UnboundedSender<IsupFrame>>;
type PendingMap = HashMap<u32, oneshot::Sender<IsupFrame>>;

#[derive(Clone, Default)]
pub struct IsupCmsServer {
    pub devices: Arc<Mutex<HashMap<String, IsupDeviceState>>>,
    pub alarms: Arc<Mutex<Vec<Value>>>,
    sessions: Arc<Mutex<SessionMap>>,
    pending: Arc<Mutex<PendingMap>>,
    seq: Arc<AtomicU32>,
    shutdown_tx: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    task: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl IsupCmsServer {
    pub async fn start_tcp(&self, listen: &str, ehome_key: String) -> Result<SocketAddr, String> {
        let listener = TcpListener::bind(listen)
            .await
            .map_err(|e| format!("isup bind {listen} failed: {e}"))?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| format!("isup local_addr failed: {e}"))?;
        self.stop().await;
        let (tx, mut rx) = oneshot::channel();
        *self.shutdown_tx.lock().await = Some(tx);

        let srv = self.clone();
        let handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut rx => break,
                    res = listener.accept() => {
                        let Ok((stream, peer)) = res else {
                            continue;
                        };
                        let srv_conn = srv.clone();
                        let key = ehome_key.clone();
                        tokio::spawn(async move {
                            srv_conn.handle_conn(stream, peer, key).await;
                        });
                    }
                }
            }
        });
        *self.task.lock().await = Some(handle);
        Ok(local_addr)
    }

    pub async fn stop(&self) {
        if let Some(tx) = self.shutdown_tx.lock().await.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.task.lock().await.take() {
            handle.abort();
        }
        self.sessions.lock().await.clear();
        self.pending.lock().await.clear();
    }

    pub async fn list_devices(&self) -> Vec<IsupDeviceState> {
        self.devices.lock().await.values().cloned().collect()
    }

    pub async fn list_alarms(&self) -> Vec<Value> {
        self.alarms.lock().await.clone()
    }

    pub async fn send_command(
        &self,
        device_code: &str,
        cmd: u16,
        payload: Value,
        timeout: Duration,
    ) -> Result<IsupFrame, String> {
        let tx = self
            .sessions
            .lock()
            .await
            .get(device_code)
            .cloned()
            .ok_or_else(|| format!("isup device offline: {device_code}"))?;
        let seq = self.seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let (resp_tx, resp_rx) = oneshot::channel();
        self.pending.lock().await.insert(seq, resp_tx);
        let frame = IsupFrame {
            version: 5,
            cmd,
            seq,
            payload,
        };
        if tx.send(frame).is_err() {
            self.pending.lock().await.remove(&seq);
            return Err(format!("isup device disconnected: {device_code}"));
        }
        match tokio::time::timeout(timeout, resp_rx).await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(_)) => Err("isup response channel closed".into()),
            Err(_) => {
                self.pending.lock().await.remove(&seq);
                Err("isup command timed out".into())
            }
        }
    }

    pub async fn send_live_start(
        &self,
        device_code: &str,
        channel_no: u32,
        target_ip: &str,
        target_port: u16,
    ) -> Result<IsupFrame, String> {
        self.send_command(
            device_code,
            CMD_LIVE_START,
            json!({
                "device_code": device_code,
                "channel_no": channel_no,
                "target_ip": target_ip,
                "target_port": target_port,
            }),
            Duration::from_secs(3),
        )
        .await
    }

    pub async fn send_playback_start(
        &self,
        device_code: &str,
        channel_no: u32,
        start_time: &str,
        end_time: &str,
    ) -> Result<IsupFrame, String> {
        self.send_command(
            device_code,
            CMD_PLAYBACK_START,
            json!({
                "device_code": device_code,
                "channel_no": channel_no,
                "start_time": start_time,
                "end_time": end_time,
            }),
            Duration::from_secs(3),
        )
        .await
    }

    pub async fn send_ptz_control(
        &self,
        device_code: &str,
        channel_no: u32,
        cmd: &str,
    ) -> Result<IsupFrame, String> {
        self.send_command(
            device_code,
            CMD_PTZ_CONTROL,
            json!({
                "device_code": device_code,
                "channel_no": channel_no,
                "cmd": cmd,
            }),
            Duration::from_secs(3),
        )
        .await
    }

    async fn handle_conn(&self, stream: TcpStream, peer: SocketAddr, ehome_key: String) {
        let (mut rd, mut wr) = stream.into_split();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<IsupFrame>();
        let writer = tokio::spawn(async move {
            while let Some(frame) = out_rx.recv().await {
                let raw = encode_frame(&frame);
                if wr.write_all(&raw).await.is_err() {
                    break;
                }
            }
        });

        let mut buf = Vec::with_capacity(4096);
        let mut chunk = [0u8; 4096];
        let mut registered_code: Option<String> = None;

        loop {
            let n = match rd.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            buf.extend_from_slice(&chunk[..n]);
            while let Some(frame) = extract_frame(&mut buf) {
                match frame.cmd {
                    CMD_REGISTER => {
                        let dev_code = frame.payload["device_code"]
                            .as_str()
                            .unwrap_or("")
                            .trim()
                            .to_owned();
                        let provided_key = frame.payload["ehome_key"].as_str().unwrap_or("");
                        if dev_code.is_empty()
                            || (!ehome_key.is_empty()
                                && !constant_time_eq(&ehome_key, provided_key))
                        {
                            let _ = out_tx.send(IsupFrame {
                                version: frame.version,
                                cmd: CMD_RESPONSE,
                                seq: frame.seq,
                                payload: json!({"ok": false, "code": 401, "error": "invalid ehome_key"}),
                            });
                            continue;
                        }
                        let model = frame.payload["model"]
                            .as_str()
                            .unwrap_or("ISUP-IPC")
                            .to_owned();
                        let channels: Vec<VendorChannelMeta> = frame
                            .payload
                            .get("channels")
                            .and_then(|v| serde_json::from_value(v.clone()).ok())
                            .unwrap_or_default();
                        {
                            let mut devs = self.devices.lock().await;
                            let entry = devs.entry(dev_code.clone()).or_default();
                            entry.device_code = dev_code.clone();
                            entry.model = model;
                            entry.peer = peer.to_string();
                            entry.last_seen_ms = now_ms();
                            if !channels.is_empty() {
                                entry.channels = channels;
                            }
                        }
                        self.sessions
                            .lock()
                            .await
                            .insert(dev_code.clone(), out_tx.clone());
                        registered_code = Some(dev_code.clone());
                        let _ = out_tx.send(IsupFrame {
                            version: frame.version,
                            cmd: CMD_RESPONSE,
                            seq: frame.seq,
                            payload: json!({"ok": true, "cmd": CMD_REGISTER, "device_code": dev_code}),
                        });
                    }
                    CMD_KEEPALIVE => {
                        let dev_code = frame.payload["device_code"]
                            .as_str()
                            .or(registered_code.as_deref())
                            .unwrap_or("")
                            .to_owned();
                        if let Some(dev) = self.devices.lock().await.get_mut(&dev_code) {
                            dev.last_seen_ms = now_ms();
                            dev.peer = peer.to_string();
                        }
                        let _ = out_tx.send(IsupFrame {
                            version: frame.version,
                            cmd: CMD_RESPONSE,
                            seq: frame.seq,
                            payload: json!({"ok": true, "cmd": CMD_KEEPALIVE}),
                        });
                    }
                    CMD_CATALOG => {
                        let dev_code = frame.payload["device_code"]
                            .as_str()
                            .or(registered_code.as_deref())
                            .unwrap_or("")
                            .to_owned();
                        let channels: Vec<VendorChannelMeta> = frame
                            .payload
                            .get("channels")
                            .and_then(|v| serde_json::from_value(v.clone()).ok())
                            .unwrap_or_default();
                        let count = channels.len();
                        if let Some(dev) = self.devices.lock().await.get_mut(&dev_code) {
                            dev.last_seen_ms = now_ms();
                            dev.channels = channels;
                        }
                        let _ = out_tx.send(IsupFrame {
                            version: frame.version,
                            cmd: CMD_RESPONSE,
                            seq: frame.seq,
                            payload: json!({"ok": true, "cmd": CMD_CATALOG, "count": count}),
                        });
                    }
                    CMD_ALARM_NOTIFY => {
                        let dev_code = frame.payload["device_code"]
                            .as_str()
                            .or(registered_code.as_deref())
                            .unwrap_or("")
                            .to_owned();
                        let mut alarm = frame.payload.clone();
                        if let Some(obj) = alarm.as_object_mut() {
                            obj.entry("device_code".to_owned())
                                .or_insert_with(|| Value::String(dev_code));
                            obj.insert("peer".to_owned(), Value::String(peer.to_string()));
                            obj.insert("received_at_ms".to_owned(), json!(now_ms()));
                        }
                        let mut alarms = self.alarms.lock().await;
                        if alarms.len() >= MAX_ALARM_RING {
                            alarms.remove(0);
                        }
                        alarms.push(alarm);
                        let _ = out_tx.send(IsupFrame {
                            version: frame.version,
                            cmd: CMD_RESPONSE,
                            seq: frame.seq,
                            payload: json!({"ok": true, "cmd": CMD_ALARM_NOTIFY}),
                        });
                    }
                    CMD_RESPONSE => {
                        if let Some(tx) = self.pending.lock().await.remove(&frame.seq) {
                            let _ = tx.send(frame);
                        }
                    }
                    _ => {
                        let _ = out_tx.send(IsupFrame {
                            version: frame.version,
                            cmd: CMD_RESPONSE,
                            seq: frame.seq,
                            payload: json!({"ok": false, "code": 400, "error": "unsupported cmd"}),
                        });
                    }
                }
            }
        }

        if let Some(code) = registered_code {
            self.sessions.lock().await.remove(&code);
        }
        writer.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn isup_frame_codec_roundtrip() {
        let f = IsupFrame {
            version: 5,
            cmd: CMD_REGISTER,
            seq: 42,
            payload: json!({"device_code": "HK-EHOME-01", "ehome_key": "k1"}),
        };
        let mut raw = encode_frame(&f);
        assert!(raw.starts_with(ISUP_MAGIC));
        let decoded = extract_frame(&mut raw).unwrap();
        assert_eq!(decoded, f);
        assert!(raw.is_empty());
    }
}
