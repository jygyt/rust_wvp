//! Subprocess isolation supervisor using newline-delimited JSON-RPC over loopback TCP.
//! Ensures vendor SDK crashes never take down `wvp-server` and automatically restarts workers.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{net::SocketAddr, path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    process::{Child, Command},
    sync::Mutex,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RpcRequest {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RpcResponse {
    pub id: u64,
    pub ok: bool,
    #[serde(default)]
    pub result: Value,
    #[serde(default)]
    pub error: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkerHealth {
    pub vendor: String,
    pub lib_path: String,
    pub status: String,
    pub pid: Option<u32>,
    pub restart_count: u64,
    pub last_error: String,
}

struct WorkerState {
    child: Option<Child>,
    addr: Option<SocketAddr>,
    pid: Option<u32>,
    restart_count: u64,
    last_error: String,
    next_id: u64,
    ever_started: bool,
}

#[derive(Clone)]
pub struct WorkerSupervisor {
    pub vendor: String,
    pub lib_path: String,
    pub worker_bin: PathBuf,
    inner: Arc<Mutex<WorkerState>>,
}

impl WorkerSupervisor {
    pub fn new(
        vendor: impl Into<String>,
        lib_path: impl Into<String>,
        worker_bin: PathBuf,
    ) -> Self {
        Self {
            vendor: vendor.into(),
            lib_path: lib_path.into(),
            worker_bin,
            inner: Arc::new(Mutex::new(WorkerState {
                child: None,
                addr: None,
                pid: None,
                restart_count: 0,
                last_error: String::new(),
                next_id: 1,
                ever_started: false,
            })),
        }
    }

    async fn kill_child(st: &mut WorkerState) {
        if let Some(mut child) = st.child.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        st.addr = None;
        st.pid = None;
    }

    async fn spawn_locked(&self, st: &mut WorkerState) -> Result<u32, String> {
        Self::kill_child(st).await;
        let mut child = Command::new(&self.worker_bin)
            .arg("--vendor")
            .arg(&self.vendor)
            .arg("--lib-path")
            .arg(&self.lib_path)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("failed to spawn worker {:?}: {e}", self.worker_bin))?;
        let pid = child.id().unwrap_or(0);
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "worker stdout unavailable".to_owned())?;
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let read_res =
            tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line)).await;
        let addr: SocketAddr = match read_res {
            Ok(Ok(n)) if n > 0 => {
                let raw = line.trim();
                raw.strip_prefix("LISTEN=")
                    .ok_or_else(|| format!("unexpected worker banner: {raw}"))?
                    .parse()
                    .map_err(|e| format!("invalid worker listen addr: {e}"))?
            }
            _ => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err("worker exited before reporting listen address".into());
            }
        };
        st.child = Some(child);
        st.addr = Some(addr);
        st.pid = Some(pid);
        st.ever_started = true;
        Ok(pid)
    }

    async fn ensure_running_locked(&self, st: &mut WorkerState) -> Result<u32, String> {
        if let Some(child) = st.child.as_mut() {
            match child.try_wait() {
                Ok(None) => {
                    if let Some(pid) = st.pid {
                        return Ok(pid);
                    }
                }
                Ok(Some(status)) => {
                    st.last_error = format!("worker exited with {status}");
                    st.child = None;
                    st.addr = None;
                    st.pid = None;
                    st.restart_count += 1;
                }
                Err(e) => {
                    st.last_error = format!("worker status check failed: {e}");
                    Self::kill_child(st).await;
                    st.restart_count += 1;
                }
            }
        } else if st.ever_started {
            st.restart_count += 1;
        }
        self.spawn_locked(st).await
    }

    pub async fn ensure_running(&self) -> Result<u32, String> {
        let mut st = self.inner.lock().await;
        self.ensure_running_locked(&mut st).await
    }

    async fn rpc_once(addr: SocketAddr, req: &RpcRequest) -> Result<RpcResponse, String> {
        let mut stream = tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(addr))
            .await
            .map_err(|_| "worker rpc connect timed out".to_owned())?
            .map_err(|e| format!("worker rpc connect failed: {e}"))?;
        let mut line = serde_json::to_vec(req).map_err(|e| e.to_string())?;
        line.push(b'\n');
        tokio::time::timeout(Duration::from_secs(5), stream.write_all(&line))
            .await
            .map_err(|_| "worker rpc write timed out".to_owned())?
            .map_err(|e| format!("worker rpc write failed: {e}"))?;
        let mut reader = BufReader::new(stream);
        let mut resp_line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut resp_line))
            .await
            .map_err(|_| "worker rpc read timed out".to_owned())?
            .map_err(|e| format!("worker rpc read failed: {e}"))?;
        if n == 0 {
            return Err("worker closed connection unexpectedly".into());
        }
        serde_json::from_str::<RpcResponse>(resp_line.trim())
            .map_err(|e| format!("invalid worker rpc response: {e}"))
    }

    pub async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let mut st = self.inner.lock().await;
        self.ensure_running_locked(&mut st).await?;
        let addr = st
            .addr
            .ok_or_else(|| "worker listen addr missing".to_owned())?;
        let id = st.next_id;
        st.next_id += 1;
        let req = RpcRequest {
            id,
            method: method.to_owned(),
            params: params.clone(),
        };
        match Self::rpc_once(addr, &req).await {
            Ok(resp) => {
                if resp.ok {
                    Ok(resp.result)
                } else {
                    Err(resp.error)
                }
            }
            Err(err) => {
                st.last_error = err.clone();
                Self::kill_child(&mut st).await;
                if method == "crash_test" {
                    return Err(err);
                }
                st.restart_count += 1;
                self.spawn_locked(&mut st).await?;
                let retry_addr = st
                    .addr
                    .ok_or_else(|| "worker restart addr missing".to_owned())?;
                let resp = Self::rpc_once(retry_addr, &req).await?;
                if resp.ok {
                    Ok(resp.result)
                } else {
                    Err(resp.error)
                }
            }
        }
    }

    pub async fn restart(&self) -> Result<u32, String> {
        let mut st = self.inner.lock().await;
        if st.ever_started {
            st.restart_count += 1;
        }
        Self::kill_child(&mut st).await;
        self.spawn_locked(&mut st).await
    }

    pub async fn health(&self) -> WorkerHealth {
        let mut st = self.inner.lock().await;
        let status = if let Some(child) = st.child.as_mut() {
            match child.try_wait() {
                Ok(None) => "running".to_owned(),
                Ok(Some(code)) => {
                    st.last_error = format!("worker exited with {code}");
                    st.child = None;
                    st.addr = None;
                    st.pid = None;
                    "crashed".to_owned()
                }
                Err(e) => {
                    st.last_error = format!("worker check error: {e}");
                    "error".to_owned()
                }
            }
        } else if st.ever_started && !st.last_error.is_empty() {
            "crashed".to_owned()
        } else {
            "stopped".to_owned()
        };
        WorkerHealth {
            vendor: self.vendor.clone(),
            lib_path: self.lib_path.clone(),
            status,
            pid: st.pid,
            restart_count: st.restart_count,
            last_error: st.last_error.clone(),
        }
    }

    pub async fn shutdown(&self) {
        let mut st = self.inner.lock().await;
        Self::kill_child(&mut st).await;
        st.ever_started = false;
    }
}
