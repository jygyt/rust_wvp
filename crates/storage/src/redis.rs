//! Minimal pure-Rust Redis RESP2 client for optional shared sessions (`SaStorage`)
//! and monotonic device-ownership leases with `lease_epoch` Fencing Tokens.

use crate::cluster::DeviceLease;
use sa_token_adapter::storage::*;
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{
        TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::Mutex,
};

const REDIS_IO_TIMEOUT: Duration = Duration::from_secs(5);
const REDIS_MAX_IDLE_CONNS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedisConfig {
    pub addr: String,
    pub password: Option<String>,
    pub db: u32,
    pub prefix: String,
}

impl RedisConfig {
    /// Parse `redis://[:password@]host:port[/db]`.
    pub fn parse_url(url: &str) -> Result<Self, String> {
        let rest = url
            .trim()
            .strip_prefix("redis://")
            .ok_or_else(|| "Unsupported Redis URL scheme".to_owned())?;
        let (auth_host, db_part) = match rest.split_once('/') {
            Some((a, d)) => (a, d),
            None => (rest, "0"),
        };
        let (password, addr) = match auth_host.rsplit_once('@') {
            Some((auth, host)) => {
                let pw = auth.split_once(':').map(|(_, p)| p).unwrap_or(auth);
                let pw = (!pw.is_empty()).then(|| pw.to_owned());
                (pw, host)
            }
            None => (None, auth_host),
        };
        if addr.is_empty() || !addr.contains(':') {
            return Err("Redis address must include host:port".into());
        }
        let db = if db_part.is_empty() {
            0
        } else {
            db_part
                .parse::<u32>()
                .map_err(|_| "Invalid Redis DB index".to_owned())?
        };
        Ok(Self {
            addr: addr.to_owned(),
            password,
            db,
            prefix: "wvp:".into(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Resp {
    Simple(String),
    Error(String),
    Int(i64),
    Bulk(Option<String>),
    Array(Vec<Resp>),
}

async fn write_cmd(wh: &mut tokio::net::tcp::OwnedWriteHalf, args: &[&str]) -> StorageResult<()> {
    let mut buf = format!("*{}\r\n", args.len()).into_bytes();
    for arg in args {
        buf.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
        buf.extend_from_slice(arg.as_bytes());
        buf.extend_from_slice(b"\r\n");
    }
    wh.write_all(&buf)
        .await
        .map_err(|e| StorageError::OperationFailed(e.to_string()))
}

async fn read_resp(reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>) -> StorageResult<Resp> {
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .await
        .map_err(|e| StorageError::OperationFailed(e.to_string()))?;
    if n == 0 {
        return Err(StorageError::OperationFailed("Redis EOF".into()));
    }
    let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
    let (prefix, rest) = trimmed.split_at(1);
    match prefix {
        "+" => Ok(Resp::Simple(rest.to_owned())),
        "-" => Ok(Resp::Error(rest.to_owned())),
        ":" => rest
            .parse::<i64>()
            .map(Resp::Int)
            .map_err(|e| StorageError::OperationFailed(e.to_string())),
        "$" => {
            let len: isize = rest.parse().map_err(|e: std::num::ParseIntError| {
                StorageError::OperationFailed(e.to_string())
            })?;
            if len < 0 {
                return Ok(Resp::Bulk(None));
            }
            let mut data = vec![0u8; len as usize + 2];
            reader
                .read_exact(&mut data)
                .await
                .map_err(|e| StorageError::OperationFailed(e.to_string()))?;
            data.truncate(len as usize);
            let s = String::from_utf8(data)
                .map_err(|e| StorageError::OperationFailed(e.to_string()))?;
            Ok(Resp::Bulk(Some(s)))
        }
        "*" => {
            let count: isize = rest.parse().map_err(|e: std::num::ParseIntError| {
                StorageError::OperationFailed(e.to_string())
            })?;
            if count <= 0 {
                return Ok(Resp::Array(Vec::new()));
            }
            let mut out = Vec::with_capacity(count as usize);
            for _ in 0..count {
                out.push(Box::pin(read_resp(reader)).await?);
            }
            Ok(Resp::Array(out))
        }
        other => Err(StorageError::OperationFailed(format!(
            "Unsupported RESP prefix: {other}"
        ))),
    }
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

struct RedisConn {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

impl RedisConn {
    async fn send_and_read(&mut self, cmd: &[&str]) -> StorageResult<Resp> {
        tokio::time::timeout(REDIS_IO_TIMEOUT, async {
            write_cmd(&mut self.writer, cmd).await?;
            read_resp(&mut self.reader).await
        })
        .await
        .map_err(|_| StorageError::OperationFailed("Redis command timed out".into()))?
    }
}

#[derive(Clone)]
pub struct RedisStore {
    pub cfg: RedisConfig,
    pool: Arc<Mutex<Vec<RedisConn>>>,
}

impl RedisStore {
    pub fn new(cfg: RedisConfig) -> Self {
        Self {
            cfg,
            pool: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub async fn ping(&self) -> StorageResult<()> {
        match self.exec(&["PING"]).await? {
            Resp::Simple(reply) if reply == "PONG" => Ok(()),
            _ => Err(StorageError::OperationFailed(
                "Unexpected Redis PING response".into(),
            )),
        }
    }

    fn key(&self, k: &str) -> String {
        format!("{}{k}", self.cfg.prefix)
    }

    async fn connect_fresh(&self) -> StorageResult<RedisConn> {
        let stream = tokio::time::timeout(REDIS_IO_TIMEOUT, TcpStream::connect(&self.cfg.addr))
            .await
            .map_err(|_| StorageError::OperationFailed("Redis connect timed out".into()))?
            .map_err(|e| StorageError::OperationFailed(e.to_string()))?;
        let _ = stream.set_nodelay(true);
        let (rh, wh) = stream.into_split();
        let mut conn = RedisConn {
            reader: BufReader::new(rh),
            writer: wh,
        };
        if let Some(ref pw) = self.cfg.password
            && let Resp::Error(e) = conn.send_and_read(&["AUTH", pw]).await?
        {
            return Err(StorageError::OperationFailed(e));
        }
        if self.cfg.db != 0 {
            let db_s = self.cfg.db.to_string();
            if let Resp::Error(e) = conn.send_and_read(&["SELECT", &db_s]).await? {
                return Err(StorageError::OperationFailed(e));
            }
        }
        Ok(conn)
    }

    async fn return_conn(&self, conn: RedisConn) {
        let mut idle = self.pool.lock().await;
        if idle.len() < REDIS_MAX_IDLE_CONNS {
            idle.push(conn);
        }
    }

    async fn exec(&self, args: &[&str]) -> StorageResult<Resp> {
        let pooled = self.pool.lock().await.pop();
        if let Some(mut conn) = pooled {
            match conn.send_and_read(args).await {
                Ok(Resp::Error(e)) => {
                    self.return_conn(conn).await;
                    return Err(StorageError::OperationFailed(e));
                }
                Ok(resp) => {
                    self.return_conn(conn).await;
                    return Ok(resp);
                }
                Err(_) => {
                    // Pooled connection went stale/EOF; fall through to reconnect once.
                }
            }
        }
        let mut conn = self.connect_fresh().await?;
        match conn.send_and_read(args).await {
            Ok(Resp::Error(e)) => {
                self.return_conn(conn).await;
                Err(StorageError::OperationFailed(e))
            }
            Ok(resp) => {
                self.return_conn(conn).await;
                Ok(resp)
            }
            Err(e) => Err(e),
        }
    }

    pub async fn acquire_lease(
        &self,
        device_id: &str,
        owner_instance: &str,
        owner_addr: &str,
        ttl_secs: u64,
    ) -> Result<Option<DeviceLease>, String> {
        let lease_key = self.key(&format!("lease:{device_id}"));
        let epoch_key = self.key(&format!("epoch:{device_id}"));
        let cur_raw = match self
            .exec(&["GET", &lease_key])
            .await
            .map_err(|e| e.to_string())?
        {
            Resp::Bulk(v) => v,
            _ => None,
        };
        if let Some(raw) = cur_raw
            && let Ok(mut existing) = serde_json::from_str::<DeviceLease>(&raw)
        {
            if existing.owner_instance != owner_instance {
                return Ok(None);
            }
            existing.owner_addr = owner_addr.to_owned();
            existing.expires_at = now_epoch() + ttl_secs as i64;
            let body = serde_json::to_string(&existing).map_err(|e| e.to_string())?;
            let px = (ttl_secs.max(1) * 1000).to_string();
            let _ = self
                .exec(&["SET", &lease_key, &body, "PX", &px])
                .await
                .map_err(|e| e.to_string())?;
            return Ok(Some(existing));
        }
        let next_epoch = match self
            .exec(&["INCR", &epoch_key])
            .await
            .map_err(|e| e.to_string())?
        {
            Resp::Int(v) => v,
            _ => 1,
        };
        let lease = DeviceLease {
            device_id: device_id.to_owned(),
            owner_instance: owner_instance.to_owned(),
            owner_addr: owner_addr.to_owned(),
            lease_epoch: next_epoch,
            stream_gen: next_epoch,
            expires_at: now_epoch() + ttl_secs as i64,
        };
        let body = serde_json::to_string(&lease).map_err(|e| e.to_string())?;
        let px = (ttl_secs.max(1) * 1000).to_string();
        match self
            .exec(&["SET", &lease_key, &body, "PX", &px, "NX"])
            .await
            .map_err(|e| e.to_string())?
        {
            Resp::Simple(_) => Ok(Some(lease)),
            _ => Ok(None),
        }
    }

    pub async fn takeover_lease(
        &self,
        device_id: &str,
        owner_instance: &str,
        owner_addr: &str,
        ttl_secs: u64,
    ) -> Result<DeviceLease, String> {
        let lease_key = self.key(&format!("lease:{device_id}"));
        let epoch_key = self.key(&format!("epoch:{device_id}"));
        let next_epoch = match self
            .exec(&["INCR", &epoch_key])
            .await
            .map_err(|e| e.to_string())?
        {
            Resp::Int(v) => v,
            _ => 1,
        };
        let lease = DeviceLease {
            device_id: device_id.to_owned(),
            owner_instance: owner_instance.to_owned(),
            owner_addr: owner_addr.to_owned(),
            lease_epoch: next_epoch,
            stream_gen: next_epoch,
            expires_at: now_epoch() + ttl_secs as i64,
        };
        let body = serde_json::to_string(&lease).map_err(|e| e.to_string())?;
        let px = (ttl_secs.max(1) * 1000).to_string();
        let _ = self
            .exec(&["SET", &lease_key, &body, "PX", &px])
            .await
            .map_err(|e| e.to_string())?;
        Ok(lease)
    }
}

#[async_trait::async_trait]
impl SaStorage for RedisStore {
    async fn get(&self, k: &str) -> StorageResult<Option<String>> {
        let key = self.key(k);
        match self.exec(&["GET", &key]).await? {
            Resp::Bulk(v) => Ok(v),
            _ => Ok(None),
        }
    }
    async fn set(&self, k: &str, v: &str, t: Option<Duration>) -> StorageResult<()> {
        let key = self.key(k);
        if let Some(d) = t {
            let px = d.as_millis().max(1).to_string();
            let _ = self.exec(&["SET", &key, v, "PX", &px]).await?;
        } else {
            let _ = self.exec(&["SET", &key, v]).await?;
        }
        Ok(())
    }
    async fn delete(&self, k: &str) -> StorageResult<()> {
        let key = self.key(k);
        let _ = self.exec(&["DEL", &key]).await?;
        Ok(())
    }
    async fn exists(&self, k: &str) -> StorageResult<bool> {
        let key = self.key(k);
        Ok(matches!(self.exec(&["EXISTS", &key]).await?, Resp::Int(1)))
    }
    async fn expire(&self, k: &str, t: Duration) -> StorageResult<()> {
        let key = self.key(k);
        let px = t.as_millis().max(1).to_string();
        let _ = self.exec(&["PEXPIRE", &key, &px]).await?;
        Ok(())
    }
    async fn ttl(&self, k: &str) -> StorageResult<Option<Duration>> {
        let key = self.key(k);
        match self.exec(&["PTTL", &key]).await? {
            Resp::Int(n) if n >= 0 => Ok(Some(Duration::from_millis(n as u64))),
            _ => Ok(None),
        }
    }
    async fn clear(&self) -> StorageResult<()> {
        let _ = self.exec(&["FLUSHDB"]).await?;
        Ok(())
    }
    async fn set_if_absent(&self, k: &str, v: &str, t: Option<Duration>) -> StorageResult<bool> {
        let key = self.key(k);
        let resp = if let Some(d) = t {
            let px = d.as_millis().max(1).to_string();
            self.exec(&["SET", &key, v, "PX", &px, "NX"]).await?
        } else {
            self.exec(&["SET", &key, v, "NX"]).await?
        };
        Ok(matches!(resp, Resp::Simple(_)))
    }
    async fn get_del(&self, k: &str) -> StorageResult<Option<String>> {
        let val = self.get(k).await?;
        if val.is_some() {
            self.delete(k).await?;
        }
        Ok(val)
    }
    async fn compare_and_swap(
        &self,
        k: &str,
        old: Option<&str>,
        v: &str,
        t: Option<Duration>,
    ) -> StorageResult<bool> {
        let Some(expected) = old else {
            return self.set_if_absent(k, v, t).await;
        };
        if self.get(k).await?.as_deref() == Some(expected) {
            self.set(k, v, t).await?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
    async fn compare_and_delete(&self, k: &str, v: &str) -> StorageResult<bool> {
        if self.get(k).await?.as_deref() == Some(v) {
            self.delete(k).await?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
    async fn list_push(
        &self,
        k: &str,
        v: &str,
        unique: bool,
        t: Option<Duration>,
    ) -> StorageResult<usize> {
        let key = self.key(k);
        if unique {
            let items = self.list_range(k, 0, None).await?;
            if items.iter().any(|x| x == v) {
                if let Some(d) = t {
                    self.expire(k, d).await?;
                }
                return Ok(items.len());
            }
        }
        let len = match self.exec(&["RPUSH", &key, v]).await? {
            Resp::Int(n) => n as usize,
            _ => 0,
        };
        if let Some(d) = t {
            self.expire(k, d).await?;
        }
        Ok(len)
    }
    async fn list_remove(&self, k: &str, v: &str) -> StorageResult<bool> {
        let key = self.key(k);
        Ok(matches!(
            self.exec(&["LREM", &key, "0", v]).await?,
            Resp::Int(n) if n > 0
        ))
    }
    async fn list_range(
        &self,
        k: &str,
        start: usize,
        limit: Option<usize>,
    ) -> StorageResult<Vec<String>> {
        let key = self.key(k);
        let s = start.to_string();
        let stop = match limit {
            Some(0) => return Ok(Vec::new()),
            Some(n) => (start + n - 1).to_string(),
            None => "-1".into(),
        };
        match self.exec(&["LRANGE", &key, &s, &stop]).await? {
            Resp::Array(items) => Ok(items
                .into_iter()
                .filter_map(|r| match r {
                    Resp::Bulk(Some(v)) => Some(v),
                    _ => None,
                })
                .collect()),
            _ => Ok(Vec::new()),
        }
    }
    async fn list_len(&self, k: &str) -> StorageResult<usize> {
        let key = self.key(k);
        Ok(match self.exec(&["LLEN", &key]).await? {
            Resp::Int(n) => n.max(0) as usize,
            _ => 0,
        })
    }
    async fn scan(&self, pattern: &str, cursor: u64, limit: usize) -> StorageResult<ScanPage> {
        let pat = self.key(pattern);
        let cur_s = cursor.to_string();
        let cnt_s = limit.max(1).to_string();
        match self
            .exec(&["SCAN", &cur_s, "MATCH", &pat, "COUNT", &cnt_s])
            .await?
        {
            Resp::Array(parts) if parts.len() == 2 => {
                let next_cursor = match &parts[0] {
                    Resp::Bulk(Some(s)) => s.parse::<u64>().unwrap_or(0),
                    _ => 0,
                };
                let keys = match &parts[1] {
                    Resp::Array(arr) => arr
                        .iter()
                        .filter_map(|r| match r {
                            Resp::Bulk(Some(k)) => {
                                Some(k.strip_prefix(&self.cfg.prefix).unwrap_or(k).to_owned())
                            }
                            _ => None,
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                Ok(ScanPage { keys, next_cursor })
            }
            _ => Ok(ScanPage {
                keys: Vec::new(),
                next_cursor: 0,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashMap, sync::Arc};
    use tokio::{net::TcpListener, sync::Mutex};

    async fn read_cmd(
        reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
    ) -> Option<Vec<String>> {
        let mut line = String::new();
        if reader.read_line(&mut line).await.ok()? == 0 {
            return None;
        }
        let n: usize = line.trim().strip_prefix('*')?.parse().ok()?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            line.clear();
            reader.read_line(&mut line).await.ok()?;
            let len: usize = line.trim().strip_prefix('$')?.parse().ok()?;
            let mut buf = vec![0u8; len + 2];
            reader.read_exact(&mut buf).await.ok()?;
            buf.truncate(len);
            out.push(String::from_utf8(buf).ok()?);
        }
        Some(out)
    }

    #[tokio::test]
    async fn redis_config_parse_and_roundtrip() {
        let cfg = RedisConfig::parse_url("redis://:pw123@127.0.0.1:6379").unwrap();
        assert_eq!(cfg.addr, "127.0.0.1:6379");
        assert_eq!(cfg.password.as_deref(), Some("pw123"));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let kv = Arc::new(Mutex::new(HashMap::<String, String>::new()));
        let kv_srv = kv.clone();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    break;
                };
                let kv = kv_srv.clone();
                tokio::spawn(async move {
                    let (rh, mut wh) = sock.into_split();
                    let mut reader = BufReader::new(rh);
                    while let Some(cmd) = read_cmd(&mut reader).await {
                        let op = cmd[0].to_ascii_uppercase();
                        let reply = match op.as_str() {
                            "AUTH" | "SELECT" => "+OK\r\n".to_owned(),
                            "GET" => match kv.lock().await.get(&cmd[1]).cloned() {
                                Some(v) => format!("${}\r\n{v}\r\n", v.len()),
                                None => "$-1\r\n".to_owned(),
                            },
                            "SET" => {
                                let nx = cmd.iter().any(|c| c.eq_ignore_ascii_case("NX"));
                                let mut m = kv.lock().await;
                                if nx && m.contains_key(&cmd[1]) {
                                    "$-1\r\n".to_owned()
                                } else {
                                    m.insert(cmd[1].clone(), cmd[2].clone());
                                    "+OK\r\n".to_owned()
                                }
                            }
                            "DEL" => {
                                let removed = kv.lock().await.remove(&cmd[1]).is_some();
                                format!(":{}\r\n", i32::from(removed))
                            }
                            "INCR" => {
                                let mut m = kv.lock().await;
                                let next = m
                                    .get(&cmd[1])
                                    .and_then(|s| s.parse::<i64>().ok())
                                    .unwrap_or(0)
                                    + 1;
                                m.insert(cmd[1].clone(), next.to_string());
                                format!(":{next}\r\n")
                            }
                            "EXISTS" => {
                                let ok = kv.lock().await.contains_key(&cmd[1]);
                                format!(":{}\r\n", i32::from(ok))
                            }
                            _ => "+OK\r\n".to_owned(),
                        };
                        if wh.write_all(reply.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });

        let store = RedisStore::new(RedisConfig {
            addr: addr.to_string(),
            password: Some("pw123".into()),
            db: 0,
            prefix: "wvp:".into(),
        });
        store
            .set("tok:1", "admin", Some(Duration::from_secs(60)))
            .await
            .unwrap();
        assert_eq!(store.get("tok:1").await.unwrap().as_deref(), Some("admin"));
        assert!(
            store
                .compare_and_swap("tok:1", Some("admin"), "ops", None)
                .await
                .unwrap()
        );
        assert_eq!(store.get("tok:1").await.unwrap().as_deref(), Some("ops"));

        let l1 = store
            .acquire_lease("34020000001320000001", "inst-a", "127.0.0.1:18081", 30)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(l1.lease_epoch, 1);
        assert!(
            store
                .acquire_lease("34020000001320000001", "inst-b", "127.0.0.1:18082", 30)
                .await
                .unwrap()
                .is_none()
        );
        let l2 = store
            .takeover_lease("34020000001320000001", "inst-b", "127.0.0.1:18082", 30)
            .await
            .unwrap();
        assert!(l2.lease_epoch > l1.lease_epoch);

        srv.abort();
    }

    #[tokio::test]
    async fn redis_store_reuses_pooled_connections_and_recovers_from_eof() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let accepts_srv = accepts.clone();
        let drop_after = Arc::new(AtomicUsize::new(6));
        let drop_srv = drop_after.clone();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    break;
                };
                let conn_no = accepts_srv.fetch_add(1, Ordering::SeqCst) + 1;
                let max_cmds = if conn_no == 1 {
                    drop_srv.load(Ordering::SeqCst)
                } else {
                    100
                };
                tokio::spawn(async move {
                    let (rh, mut wh) = sock.into_split();
                    let mut reader = BufReader::new(rh);
                    let mut handled = 0usize;
                    while let Some(cmd) = read_cmd(&mut reader).await {
                        handled += 1;
                        let op = cmd[0].to_ascii_uppercase();
                        let reply = match op.as_str() {
                            "AUTH" | "SELECT" | "SET" => "+OK\r\n",
                            "PING" => "+PONG\r\n",
                            "GET" => "$5\r\nhello\r\n",
                            _ => "+OK\r\n",
                        };
                        if wh.write_all(reply.as_bytes()).await.is_err() {
                            break;
                        }
                        if handled >= max_cmds {
                            // Force-close TCP socket to simulate server idle eviction / restart.
                            break;
                        }
                    }
                });
            }
        });

        let store = RedisStore::new(RedisConfig {
            addr: addr.to_string(),
            password: Some("pw".into()),
            db: 1,
            prefix: "wvp:".into(),
        });
        // Connection 1 handles AUTH + SELECT + 4 commands (6 total) on a SINGLE TCP connection!
        store.ping().await.unwrap();
        store.set("k1", "v1", None).await.unwrap();
        assert_eq!(store.get("k1").await.unwrap().as_deref(), Some("hello"));
        assert_eq!(store.get("k1").await.unwrap().as_deref(), Some("hello"));
        assert_eq!(
            accepts.load(Ordering::SeqCst),
            1,
            "pooled RedisStore must reuse a single TCP connection"
        );

        // Give server a moment to drop socket 1; next call MUST transparently reconnect once and succeed!
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(store.get("k1").await.unwrap().as_deref(), Some("hello"));
        assert_eq!(accepts.load(Ordering::SeqCst), 2);
        // Subsequent calls reuse connection 2!
        store.ping().await.unwrap();
        assert_eq!(accepts.load(Ordering::SeqCst), 2);

        srv.abort();
    }
}
