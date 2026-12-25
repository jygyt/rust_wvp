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
        let mut tmp =
            tempfile::NamedTempFile::new_in(self.path.parent().unwrap()).map_err(internal)?;
        serde_json::to_writer_pretty(&mut tmp, cfg).map_err(internal)?;
        tmp.flush().map_err(internal)?;
        tmp.as_file().sync_all().map_err(internal)?;
        tmp.persist(&self.path).map_err(internal)?;
        Ok(())
    }
    pub async fn remove_device_password(&self, device_id: &str) {
        let _guard = self.lock.lock().await;
        let Ok(Some(mut cfg)) = self.read().await else {
            return;
        };
        if cfg.passwords.remove(device_id).is_some() {
            let _ = self.persist(&cfg);
        }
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
    let mut passwords = existing.map(|cfg| cfg.passwords).unwrap_or_default();
    for (id, password) in change.passwords {
        if !digits(&id, 20) || password.trim().is_empty() || password.len() > 256 {
            return Err(Code::BAD_REQUEST);
        }
        let known: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM devices WHERE id=?)")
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
        "listen={} extern_ip={} tcp={} configured={}",
        cfg.listen,
        cfg.extern_ip
            .map(|ip| ip.to_string())
            .unwrap_or_else(|| "none".into()),
        cfg.tcp,
        cfg.passwords.len()
    );
    crate::audit::record(&a.db, &actor, "sip.config.save", &cfg.platform_id, &detail).await;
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
    }
    Ok(Json(json!({"restart":running})))
}
