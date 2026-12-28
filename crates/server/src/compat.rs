//! Adapter connecting standalone `wvp-compat-wvp` routes to `App` RBAC and leases.

use crate::{App, audit, auth, media_pool, record, sip, stream};
use async_trait::async_trait;
use axum::Router;
use sa_token_plugin_axum::TokenValue;
use serde_json::{Value, json};
use std::sync::Arc;
use wvp_compat_wvp::{
    ChannelFilter, CompatBackend, CompatError, DeviceFilter, LoginSession, ResolvedChannel,
    StreamInfo,
};
use wvp_core::Profile;

struct AppCompat(App);

fn tok(raw: &str) -> TokenValue {
    TokenValue::new(raw)
}

#[async_trait]
impl CompatBackend for AppCompat {
    async fn login(&self, username: &str, password: &str) -> Result<LoginSession, CompatError> {
        let (access_token, roles, permissions) =
            auth::login_issue_token(&self.0, username, password)
                .await
                .map_err(CompatError::from_status)?;
        Ok(LoginSession {
            username: username.trim().to_owned(),
            access_token,
            roles,
            permissions,
        })
    }

    async fn logout(&self, token: &str) -> Result<(), CompatError> {
        let t = tok(token);
        let actor = auth::account_with_token(&self.0, &t)
            .await
            .map_err(CompatError::from_status)?;
        self.0.live.logout(token).await;
        self.0.record.logout(token).await;
        self.0.talk.logout(&self.0.presence, token).await;
        self.0
            .auth
            .manager
            .logout(&t)
            .await
            .map_err(|_| CompatError::from_status(axum::http::StatusCode::INTERNAL_SERVER_ERROR))?;
        self.0.events.notify_auth_changed(&actor);
        audit::record(&self.0.db, &actor, "auth.logout", &actor, "compat-token").await;
        Ok(())
    }

    async fn list_devices(
        &self,
        token: &str,
        filter: DeviceFilter,
    ) -> Result<Vec<Value>, CompatError> {
        let t = tok(token);
        let user = auth::has_any_role_with_action_with_token(&self.0, &t, "device:list")
            .await
            .map_err(CompatError::from_status)?;
        let rows = wvp_storage::db::query(
            "SELECT d.id,d.name,d.created,d.manufacturer,d.model,d.firmware,d.max_channels,d.rtp_mode,d.network_zone FROM devices d WHERE d.source_type='gb28181' AND EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list' JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND (rs.scope IN ('*', d.id, 'device:' || d.id) OR EXISTS(SELECT 1 FROM channels c WHERE c.device_id=d.id AND c.channel_id=rs.scope))) ORDER BY d.created DESC, d.id DESC",
        )
        .bind(&user)
        .fetch_all(&self.0.db)
        .await
        .map_err(|_| CompatError::from_status(axum::http::StatusCode::INTERNAL_SERVER_ERROR))?;

        let q = filter
            .query
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase());
        let state = self.0.presence.read().await;
        let mut out = Vec::new();
        for r in rows {
            let id: String = r.get("id");
            let name: String = r.get("name");
            let online = state.status(&id) == "online";
            if let Some(want) = filter.status
                && online != want
            {
                continue;
            }
            if let Some(ref kw) = q
                && !kw.is_empty()
                && !id.to_ascii_lowercase().contains(kw)
                && !name.to_ascii_lowercase().contains(kw)
            {
                continue;
            }
            let ch_count: i64 =
                wvp_storage::db::query_scalar("SELECT COUNT(*) FROM channels WHERE device_id=?")
                    .bind(&id)
                    .fetch_one(&self.0.db)
                    .await
                    .unwrap_or(0);
            out.push(json!({
                "deviceId": id,
                "name": name,
                "manufacturer": r.get::<String, _>("manufacturer"),
                "model": r.get::<String, _>("model"),
                "firmware": r.get::<String, _>("firmware"),
                "transport": state.transport(&id),
                "streamMode": r.get::<String, _>("rtp_mode"),
                "onLine": online,
                "channelCount": ch_count,
                "createTime": r.get::<String, _>("created"),
                "networkZone": r.get::<String, _>("network_zone"),
            }));
        }
        Ok(out)
    }

    async fn list_device_channels(
        &self,
        token: &str,
        device_id: &str,
        filter: ChannelFilter,
    ) -> Result<Vec<Value>, CompatError> {
        let t = tok(token);
        let user = auth::has_any_role_with_action_with_token(&self.0, &t, "device:list")
            .await
            .map_err(CompatError::from_status)?;
        let rows = wvp_storage::db::query(
            "SELECT c.channel_id,c.device_id,c.code,c.name,c.parent,c.civil_code,c.business_group,c.source_type,c.status FROM channels c WHERE c.device_id=?1 AND EXISTS(SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list' JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=?2 AND rs.scope IN ('*', c.channel_id, c.device_id, 'device:' || c.device_id)) ORDER BY c.code",
        )
        .bind(device_id)
        .bind(&user)
        .fetch_all(&self.0.db)
        .await
        .map_err(|_| CompatError::from_status(axum::http::StatusCode::INTERNAL_SERVER_ERROR))?;

        let q = filter
            .query
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase());
        let mut out = Vec::new();
        for r in rows {
            let code: String = r.get("code");
            let name: String = r.get("name");
            let st: String = r.get("status");
            let online = st == "ON";
            if let Some(want) = filter.online
                && online != want
            {
                continue;
            }
            if let Some(ref kw) = q
                && !kw.is_empty()
                && !code.to_ascii_lowercase().contains(kw)
                && !name.to_ascii_lowercase().contains(kw)
            {
                continue;
            }
            out.push(json!({
                "id": r.get::<String, _>("channel_id"),
                "deviceId": r.get::<String, _>("device_id"),
                "channelId": code,
                "name": name,
                "parentId": r.get::<String, _>("parent"),
                "civilCode": r.get::<String, _>("civil_code"),
                "businessGroupId": r.get::<String, _>("business_group"),
                "sourceType": r.get::<String, _>("source_type"),
                "status": st,
                "online": online,
            }));
        }
        Ok(out)
    }

    async fn resolve_channel(
        &self,
        token: &str,
        device_id: &str,
        channel_code: &str,
        action: &str,
    ) -> Result<ResolvedChannel, CompatError> {
        let t = tok(token);
        // Validate token first so unauthenticated calls always get 401 instead of 404.
        auth::account_with_token(&self.0, &t)
            .await
            .map_err(CompatError::from_status)?;
        let row: Option<(String, String, String)> = wvp_storage::db::query_as(
            "SELECT channel_id,device_id,code FROM channels WHERE device_id=? AND (code=? OR channel_id=?) LIMIT 1",
        )
        .bind(device_id)
        .bind(channel_code)
        .bind(channel_code)
        .fetch_optional(&self.0.db)
        .await
        .map_err(|_| CompatError::from_status(axum::http::StatusCode::INTERNAL_SERVER_ERROR))?;
        let Some((channel_id, dev_id, code)) = row else {
            return Err(CompatError::from_status(axum::http::StatusCode::NOT_FOUND));
        };
        auth::authorize_with_token(&self.0, &t, action, &channel_id)
            .await
            .map_err(CompatError::from_status)?;
        Ok(ResolvedChannel {
            channel_id,
            device_id: dev_id,
            code,
        })
    }

    async fn start_live(
        &self,
        token: &str,
        channel_id: &str,
        sub_stream: bool,
    ) -> Result<StreamInfo, CompatError> {
        let t = tok(token);
        let user = auth::authorize_with_token(&self.0, &t, "live:play", channel_id)
            .await
            .map_err(CompatError::from_status)?;
        let profile = if sub_stream {
            Profile::Sub
        } else {
            Profile::Main
        };
        let lease_id = self
            .0
            .live
            .start_any_for_owner(&self.0, channel_id, profile, token, &user)
            .await
            .map_err(CompatError::from_status)?;
        let renewed = self
            .0
            .live
            .renew_for_owner(channel_id, &lease_id, token)
            .await
            .unwrap_or_else(|_| json!({"state": "starting"}));
        let stream_name = self
            .0
            .live
            .stream_for_channel(channel_id)
            .await
            .map(|(s, _)| s)
            .unwrap_or_default();
        let ws_flv = renewed["url"].as_str().map(str::to_owned);
        let hls = renewed["hls_url"].as_str().map(str::to_owned);
        let state = renewed["state"].as_str().unwrap_or("starting").to_owned();
        Ok(StreamInfo {
            channel_id: channel_id.to_owned(),
            lease_id,
            stream: stream_name,
            ssrc: String::new(),
            state,
            ws_flv: ws_flv.clone(),
            hls,
            flv: ws_flv.map(|u| u.replace("ws://", "http://").replace("wss://", "https://")),
        })
    }

    async fn stop_live(
        &self,
        token: &str,
        channel_id: &str,
        lease_id: &str,
    ) -> Result<(), CompatError> {
        let t = tok(token);
        auth::account_with_token(&self.0, &t)
            .await
            .map_err(CompatError::from_status)?;
        self.0
            .live
            .stop_for_owner(channel_id, lease_id, token)
            .await;
        Ok(())
    }

    async fn ptz_control(
        &self,
        token: &str,
        channel_id: &str,
        lease_id: &str,
        direction: &str,
        speed: u8,
    ) -> Result<(), CompatError> {
        let t = tok(token);
        let actor = auth::authorize_with_token(&self.0, &t, "ptz:control", channel_id)
            .await
            .map_err(CompatError::from_status)?;
        auth::authorize_with_token(&self.0, &t, "live:play", channel_id)
            .await
            .map_err(CompatError::from_status)?;
        let command = wvp_sip::ptz::encode(direction, speed)
            .ok_or_else(|| CompatError::from_status(axum::http::StatusCode::BAD_REQUEST))?;
        let (device, channel): (String, String) =
            wvp_storage::db::query_as("SELECT device_id,code FROM channels WHERE channel_id=?")
                .bind(channel_id)
                .fetch_optional(&self.0.db)
                .await
                .map_err(|_| {
                    CompatError::from_status(axum::http::StatusCode::INTERNAL_SERVER_ERROR)
                })?
                .ok_or_else(|| CompatError::from_status(axum::http::StatusCode::NOT_FOUND))?;
        if !self.0.live.owns(channel_id, lease_id, token).await {
            return Err(CompatError::from_status(axum::http::StatusCode::FORBIDDEN));
        }
        sip::ptz::pulse(&self.0.presence, &device, &channel, &command)
            .await
            .map_err(CompatError::from_status)?;
        audit::record(
            &self.0.db,
            &actor,
            "ptz.control",
            channel_id,
            &format!("compat dir={direction} speed={speed}"),
        )
        .await;
        Ok(())
    }

    async fn query_records(
        &self,
        token: &str,
        channel_id: &str,
        start_time: &str,
        end_time: &str,
    ) -> Result<Value, CompatError> {
        let t = tok(token);
        auth::authorize_with_token(&self.0, &t, "live:play", channel_id)
            .await
            .map_err(CompatError::from_status)?;
        let raw =
            record::query_records_internal(&self.0, channel_id, start_time, end_time, Some(5_000))
                .await
                .map_err(CompatError::from_status)?;
        let (code, name): (String, String) =
            wvp_storage::db::query_as("SELECT code,name FROM channels WHERE channel_id=?")
                .bind(channel_id)
                .fetch_optional(&self.0.db)
                .await
                .ok()
                .flatten()
                .unwrap_or_default();
        let list: Vec<Value> = raw["items"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|it| {
                json!({
                    "deviceId": it["device_id"],
                    "name": it["name"],
                    "filePath": it["file_path"],
                    "startTime": it["start_time"],
                    "endTime": it["end_time"],
                    "type": it["rec_type"],
                    "fileSize": it["file_size"],
                })
            })
            .collect();
        Ok(json!({
            "name": name,
            "deviceId": code,
            "sumNum": raw["total"].as_u64().unwrap_or(list.len() as u64),
            "recordList": list,
            "complete": raw["complete"],
            "partial": raw["partial"],
        }))
    }

    async fn start_playback(
        &self,
        token: &str,
        channel_id: &str,
        start_time: &str,
        end_time: &str,
    ) -> Result<StreamInfo, CompatError> {
        let t = tok(token);
        let actor = auth::authorize_with_token(&self.0, &t, "live:play", channel_id)
            .await
            .map_err(CompatError::from_status)?;
        let res = record::playback_start_internal(
            &self.0, &actor, token, channel_id, start_time, end_time,
        )
        .await
        .map_err(CompatError::from_status)?;
        Ok(StreamInfo {
            channel_id: channel_id.to_owned(),
            lease_id: res["lease"].as_str().unwrap_or_default().to_owned(),
            stream: res["stream"].as_str().unwrap_or_default().to_owned(),
            ssrc: res["ssrc"].as_str().unwrap_or_default().to_owned(),
            state: "starting".into(),
            ws_flv: None,
            hls: None,
            flv: None,
        })
    }

    async fn stop_playback(
        &self,
        token: &str,
        channel_id: &str,
        lease_id: &str,
    ) -> Result<(), CompatError> {
        let t = tok(token);
        let caller = auth::account_with_token(&self.0, &t)
            .await
            .map_err(CompatError::from_status)?;
        record::playback_stop_internal(&self.0, &caller, token, channel_id, lease_id).await;
        Ok(())
    }

    async fn start_download(
        &self,
        token: &str,
        channel_id: &str,
        start_time: &str,
        end_time: &str,
        speed: u8,
    ) -> Result<Value, CompatError> {
        let t = tok(token);
        let actor = auth::authorize_with_token(&self.0, &t, "live:play", channel_id)
            .await
            .map_err(CompatError::from_status)?;
        record::download_start_internal(&self.0, &actor, channel_id, start_time, end_time, speed, 0)
            .await
            .map_err(CompatError::from_status)
    }

    async fn list_proxies(
        &self,
        token: &str,
        query: Option<&str>,
    ) -> Result<Vec<Value>, CompatError> {
        let t = tok(token);
        let user = auth::has_any_role_with_action_with_token(&self.0, &t, "device:list")
            .await
            .map_err(CompatError::from_status)?;
        let (all_ch, allowed) = auth::allowed_channels_for_action(&self.0.db, &user, "device:list")
            .await
            .map_err(CompatError::from_status)?;
        let rows = wvp_storage::db::query(
            "SELECT id,channel_id,name,stream_id,url,rtp_type,enabled,gb_code,status FROM stream_proxies ORDER BY created DESC, id DESC",
        )
        .fetch_all(&self.0.db)
        .await
        .map_err(|_| CompatError::from_status(axum::http::StatusCode::INTERNAL_SERVER_ERROR))?;
        let kw = query.map(|s| s.trim().to_ascii_lowercase());
        let mut out = Vec::new();
        for r in rows {
            let ch: String = r.get("channel_id");
            if !(all_ch || allowed.contains(&ch)) {
                continue;
            }
            let name: String = r.get("name");
            let stream_id: String = r.get("stream_id");
            if let Some(ref q) = kw
                && !q.is_empty()
                && !name.to_ascii_lowercase().contains(q)
                && !stream_id.to_ascii_lowercase().contains(q)
            {
                continue;
            }
            let raw_url: String = r.get("url");
            out.push(json!({
                "id": r.get::<String, _>("id"),
                "name": name,
                "app": "rtp",
                "stream": stream_id,
                "gbId": r.get::<String, _>("gb_code"),
                "url": stream::redact_url(&raw_url),
                "rtpType": r.get::<i64, _>("rtp_type"),
                "enable": r.get::<i64, _>("enabled") != 0,
                "status": r.get::<String, _>("status") == "online",
                "internalChannelId": ch,
            }));
        }
        Ok(out)
    }

    async fn list_push(&self, token: &str, query: Option<&str>) -> Result<Vec<Value>, CompatError> {
        let t = tok(token);
        let user = auth::has_any_role_with_action_with_token(&self.0, &t, "device:list")
            .await
            .map_err(CompatError::from_status)?;
        let (all_ch, allowed) = auth::allowed_channels_for_action(&self.0.db, &user, "device:list")
            .await
            .map_err(CompatError::from_status)?;
        let rows = wvp_storage::db::query(
            "SELECT id,channel_id,name,stream_name,stream_id,publish_key,enabled,gb_code,online FROM push_streams ORDER BY created DESC, id DESC",
        )
        .fetch_all(&self.0.db)
        .await
        .map_err(|_| CompatError::from_status(axum::http::StatusCode::INTERNAL_SERVER_ERROR))?;
        let kw = query.map(|s| s.trim().to_ascii_lowercase());
        let mut out = Vec::new();
        for r in rows {
            let ch: String = r.get("channel_id");
            if !(all_ch || allowed.contains(&ch)) {
                continue;
            }
            let name: String = r.get("name");
            let stream_id: String = r.get("stream_id");
            if let Some(ref q) = kw
                && !q.is_empty()
                && !name.to_ascii_lowercase().contains(q)
                && !stream_id.to_ascii_lowercase().contains(q)
            {
                continue;
            }
            let raw_key: String = r.get("publish_key");
            out.push(json!({
                "id": r.get::<String, _>("id"),
                "name": name,
                "app": "rtp",
                "stream": stream_id,
                "streamName": r.get::<String, _>("stream_name"),
                "gbId": r.get::<String, _>("gb_code"),
                "keyPreview": stream::mask_key(&raw_key),
                "enable": r.get::<i64, _>("enabled") != 0,
                "pushIng": r.get::<i64, _>("online") != 0,
                "internalChannelId": ch,
            }));
        }
        Ok(out)
    }

    async fn list_platforms(&self, token: &str) -> Result<Vec<Value>, CompatError> {
        let t = tok(token);
        auth::has_any_role_with_action_with_token(&self.0, &t, "device:list")
            .await
            .map_err(CompatError::from_status)?;
        let rows = wvp_storage::db::query(
            "SELECT id,name,server_id,server_domain,server_ip,server_port,local_id,transport,expires,keepalive_interval,charset,enabled,status FROM cascade_platforms ORDER BY created DESC, id DESC",
        )
        .fetch_all(&self.0.db)
        .await
        .map_err(|_| CompatError::from_status(axum::http::StatusCode::INTERNAL_SERVER_ERROR))?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let id: String = r.get("id");
            let ch_count: i64 = wvp_storage::db::query_scalar(
                "SELECT COUNT(*) FROM cascade_channels WHERE platform_id=?",
            )
            .bind(&id)
            .fetch_one(&self.0.db)
            .await
            .unwrap_or(0);
            let status_str: String = r.get("status");
            out.push(json!({
                "id": id,
                "name": r.get::<String, _>("name"),
                "serverGBId": r.get::<String, _>("server_id"),
                "serverGBDomain": r.get::<String, _>("server_domain"),
                "serverIP": r.get::<String, _>("server_ip"),
                "serverPort": r.get::<i64, _>("server_port"),
                "deviceGBId": r.get::<String, _>("local_id"),
                "transport": r.get::<String, _>("transport"),
                "expires": r.get::<i64, _>("expires"),
                "keepTimeout": r.get::<i64, _>("keepalive_interval"),
                "characterSet": r.get::<String, _>("charset"),
                "enable": r.get::<i64, _>("enabled") != 0,
                "status": status_str == "online",
                "channelCount": ch_count,
            }));
        }
        Ok(out)
    }

    async fn list_media_servers(&self, token: &str) -> Result<Vec<Value>, CompatError> {
        let t = tok(token);
        auth::has_any_role_with_action_with_token(&self.0, &t, "device:list")
            .await
            .map_err(CompatError::from_status)?;
        let nodes = media_pool::list_nodes_json(&self.0)
            .await
            .map_err(CompatError::from_status)?;
        Ok(nodes
            .into_iter()
            .map(|n| {
                json!({
                    "id": n["id"],
                    "name": n["name"],
                    "ip": n["rtp_ip"],
                    "url": n["url"],
                    "secretPreview": n["secret_preview"],
                    "status": n["status"].as_str() == Some("online"),
                    "networkZone": n["network_zone"],
                    "rtpPortMin": n["rtp_port_min"],
                    "rtpPortMax": n["rtp_port_max"],
                    "rtpPortsFree": n["rtp_ports_free"],
                    "activeStreams": n["active_streams"],
                })
            })
            .collect())
    }
}

pub fn router(app: App) -> Router {
    wvp_compat_wvp::router(Arc::new(AppCompat(app)))
}
