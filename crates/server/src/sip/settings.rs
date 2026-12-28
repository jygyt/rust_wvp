use super::*;
use crate::{App, Code, authorize, internal};
use axum::{Json, extract::State, http::HeaderMap};
use serde_json::{Value, json};
use std::{io::Write, path::PathBuf};
use tokio::sync::Mutex;

pub struct Settings {
    path: PathBuf,
    lock: Mutex<()>,
}
impl Settings {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }
    pub async fn platform_id(&self) -> String {
        let _guard = self.lock.lock().await;
        self.read()
            .await
            .ok()
            .flatten()
            .map(|c| c.platform_id)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "34020000002000000001".into())
    }
    async fn read(&self) -> Result<Option<Config>, Code> {
        match tokio::fs::read(&self.path).await {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|_| Code::UNPROCESSABLE_ENTITY),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(internal(e)),
        }
    }
    fn persist(&self, cfg: &Config) -> Result<(), Code> {
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(internal)?;
        serde_json::to_writer_pretty(&mut tmp, cfg).map_err(internal)?;
        tmp.flush().map_err(internal)?;
        tmp.as_file().sync_all().map_err(internal)?;
        tmp.persist(&self.path).map_err(internal)?;
        Ok(())
    }
    // Serialize deletion with settings saves through the database commit.
    pub async fn revoke_device<'a>(
        &'a self,
        id: &str,
        presence: &Shared,
    ) -> Result<tokio::sync::MutexGuard<'a, ()>, Code> {
        let guard = self.lock.lock().await;
        if let Some(mut cfg) = self.read().await?
            && cfg.passwords.remove(id).is_some()
        {
            self.persist(&cfg)?;
        }
        presence.write().await.remove_device(id);
        Ok(guard)
    }
}
#[derive(Deserialize)]
pub struct Change {
    listen: SocketAddrV4,
    #[serde(default)]
    extern_ip: Option<String>,
    tcp: bool,
    platform_id: String,
    realm: String,
    #[serde(default)]
    default_password: Option<String>,
    #[serde(default)]
    clear_default_password: bool,
    #[serde(default)]
    passwords: HashMap<String, String>,
}
pub async fn get_config(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    authorize(&a, &h, "sip:configure", "*").await?;
    let _guard = a.settings.lock.lock().await;
    let running = a.presence.read().await.listening.is_some();
    Ok(Json(match a.settings.read().await? {
        Some(cfg) => {
            json!({
                "listen": cfg.listen,
                "extern_ip": cfg.extern_ip.map(|ip| ip.to_string()).unwrap_or_default(),
                "tcp": cfg.tcp,
                "platform_id": cfg.platform_id,
                "realm": cfg.realm,
                "default_password_configured": cfg.has_default_password(),
                "configured": cfg.passwords.keys().collect::<Vec<_>>(),
                "running": running
            })
        }
        None => {
            json!({
                "listen": "127.0.0.1:5060",
                "extern_ip": "",
                "tcp": false,
                "platform_id": "34020000002000000001",
                "realm": "3402000000",
                "default_password_configured": false,
                "configured": [],
                "running": running
            })
        }
    }))
}
pub async fn save_config(
    State(a): State<App>,
    h: HeaderMap,
    Json(change): Json<Change>,
) -> Result<Json<Value>, Code> {
    let actor = authorize(&a, &h, "sip:configure", "*").await?;
    let _guard = a.settings.lock.lock().await;
    let existing = a.settings.read().await?;
    let auto_sync_info = existing.as_ref().is_none_or(|cfg| cfg.auto_sync_info);
    let prev_default_pw = existing
        .as_ref()
        .and_then(|cfg| cfg.default_password.clone());
    let prev_listen = existing.as_ref().map(|cfg| cfg.listen);
    let prev_tcp = existing.as_ref().map(|cfg| cfg.tcp);
    let prev_extern_ip = existing.as_ref().and_then(|cfg| cfg.extern_ip);
    let prev_pid = existing.as_ref().map(|cfg| cfg.platform_id.clone());
    let prev_realm = existing.as_ref().map(|cfg| cfg.realm.clone());
    let mut passwords = existing.map(|cfg| cfg.passwords).unwrap_or_default();
    let default_password = if change.clear_default_password {
        None
    } else {
        match change.default_password.as_deref().map(str::trim) {
            Some(p) if !p.is_empty() => {
                if p.len() > 256 {
                    return Err(Code::BAD_REQUEST);
                }
                Some(p.to_owned())
            }
            _ => prev_default_pw,
        }
    };
    for (id, password) in change.passwords {
        if !digits(&id, 20) || password.trim().is_empty() || password.len() > 256 {
            return Err(Code::BAD_REQUEST);
        }
        let known: bool =
            wvp_storage::db::query_scalar("SELECT EXISTS(SELECT 1 FROM devices WHERE id=?)")
                .bind(&id)
                .fetch_one(&a.db)
                .await
                .map_err(internal)?;
        if !known {
            return Err(Code::BAD_REQUEST);
        }
        passwords.insert(id, password);
    }
    let extern_ip = match change.extern_ip.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(raw) => Some(
            raw.parse::<std::net::Ipv4Addr>()
                .map_err(|_| Code::BAD_REQUEST)?,
        ),
    };
    let cfg = Config {
        listen: change.listen,
        extern_ip,
        platform_id: change.platform_id,
        realm: change.realm,
        tcp: change.tcp,
        auto_sync_info,
        default_password,
        passwords,
    };
    cfg.validate().map_err(|_| Code::BAD_REQUEST)?;
    if cfg.listen.ip().is_unspecified() || cfg.listen.ip().is_multicast() {
        return Err(Code::BAD_REQUEST);
    }
    // Acquire sockets before changing the on-disk configuration. Existing listeners
    // retain their active dialogs until the operator restarts the service.
    let running = a.presence.read().await.listening.is_some();
    let bound = if !running {
        Some(bind(&cfg).await.map_err(|_| Code::CONFLICT)?)
    } else {
        if let Some((addr, tcp)) = a.presence.read().await.listening {
            if addr != cfg.listen {
                drop(bind(&cfg).await.map_err(|_| Code::CONFLICT)?);
            } else if cfg.tcp && !tcp {
                drop(
                    tokio::net::TcpListener::bind(cfg.listen)
                        .await
                        .map_err(|_| Code::CONFLICT)?,
                );
            }
        }
        None
    };
    a.settings.persist(&cfg)?;
    let detail = format!(
        "listen={} extern_ip={} tcp={} default_pw={} configured={}",
        cfg.listen,
        cfg.extern_ip
            .map(|ip| ip.to_string())
            .unwrap_or_else(|| "none".into()),
        cfg.tcp,
        cfg.has_default_password(),
        cfg.passwords.len()
    );
    crate::audit::record(&a.db, &actor, "sip.config.save", &cfg.platform_id, &detail).await;
    let needs_restart = running
        && (prev_listen != Some(cfg.listen)
            || prev_tcp != Some(cfg.tcp)
            || prev_extern_ip != cfg.extern_ip
            || prev_pid.as_deref() != Some(cfg.platform_id.as_str())
            || prev_realm.as_deref() != Some(cfg.realm.as_str()));
    if let Some((socket, tcp)) = bound {
        let db = a.db.clone();
        let presence = a.presence.clone();
        let service = Registrar::new(cfg, db.clone(), presence.clone()).await;
        tokio::spawn(service.run(socket, tcp));
        let live = a.live.clone();
        tokio::spawn(async move {
            let media = crate::zlm::Media::load().await;
            let n = live.recover(db, presence, media).await;
            if n > 0 {
                eprintln!("Recovered {n} orphaned live dialog(s)");
            }
        });
    } else if running {
        // Hot-reload passwords & default_password into the running Registrar with zero restart!
        let mut state = a.presence.write().await;
        state.live_passwords = cfg.passwords.clone();
        state.live_default_password = cfg.default_password.clone();
        for id in cfg.passwords.keys() {
            state.devices.entry(id.clone()).or_insert(None);
        }
    }
    Ok(Json(json!({"restart": needs_restart})))
}
