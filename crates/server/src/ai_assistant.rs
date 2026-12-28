//! AI Duty Assistant orchestration service (B06).
//! Supports OpenAI-compatible & Gemini HTTP APIs (plus offline local rule mode),
//! strictly scrubs credentials before outbound calls, enforces same-role RBAC
//! on every tool call, requires explicit user confirmation before executing
//! mutating/control actions, and records complete audit logs.

use crate::{App, Code, audit, auth, internal, live::Profile, token};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};

const SECRET_KEYS: &[&str] = &[
    "password",
    "secret",
    "play_token",
    "access-token",
    "api_key",
    "ehome_key",
    "priv_hex",
    "x-wvp-cluster-key",
    "token",
    "cookie",
];

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+' | '/' | '=')
}

/// Redacts Bearer tokens, `sk-*` keys, and sensitive `key=value` / `key:"value"` pairs.
pub fn scrub_secrets(input: &str) -> String {
    let mut s = input.to_owned();

    // 1. Redact "Bearer <token>" (case-insensitive)
    let mut cursor = 0usize;
    while cursor < s.len() {
        let lower = s[cursor..].to_ascii_lowercase();
        let Some(rel) = lower.find("bearer ") else {
            break;
        };
        let start = cursor + rel + 7;
        if s[start..].starts_with("[REDACTED]") {
            cursor = start + "[REDACTED]".len();
            continue;
        }
        let end = s[start..]
            .find(|c: char| !is_token_char(c))
            .map(|i| start + i)
            .unwrap_or(s.len());
        if end > start {
            s.replace_range(start..end, "[REDACTED]");
            cursor = start + "[REDACTED]".len();
        } else {
            cursor = start;
        }
    }

    // 2. Redact sensitive key=value or key: "value" occurrences
    for &key in SECRET_KEYS {
        let mut cursor = 0usize;
        while cursor < s.len() {
            let lower = s[cursor..].to_ascii_lowercase();
            let Some(rel) = lower.find(key) else {
                break;
            };
            let abs = cursor + rel;
            let after_key = abs + key.len();
            let rest = &s[after_key..];
            let sep_len = if let Some(after_ws) = rest.strip_prefix(['=', ':']) {
                let ws = after_ws.len() - after_ws.trim_start().len();
                1 + ws
            } else {
                cursor = after_key;
                continue;
            };
            let mut val_start = after_key + sep_len;
            if val_start >= s.len() {
                break;
            }
            let quote = s[val_start..]
                .chars()
                .next()
                .filter(|c| *c == '"' || *c == '\'');
            if let Some(q) = quote {
                val_start += q.len_utf8();
                if s[val_start..].starts_with("[REDACTED]") {
                    cursor = val_start + "[REDACTED]".len();
                    continue;
                }
                let val_end = s[val_start..]
                    .find(q)
                    .map(|i| val_start + i)
                    .unwrap_or(s.len());
                if val_end > val_start {
                    s.replace_range(val_start..val_end, "[REDACTED]");
                    cursor = val_start + "[REDACTED]".len();
                } else {
                    cursor = val_start + q.len_utf8();
                }
            } else {
                if s[val_start..].starts_with("[REDACTED]") {
                    cursor = val_start + "[REDACTED]".len();
                    continue;
                }
                let val_end = s[val_start..]
                    .find(|c: char| !is_token_char(c))
                    .map(|i| val_start + i)
                    .unwrap_or(s.len());
                if val_end > val_start {
                    s.replace_range(val_start..val_end, "[REDACTED]");
                    cursor = val_start + "[REDACTED]".len();
                } else {
                    cursor = val_start.max(after_key + 1);
                }
            }
        }
    }

    // 3. Redact bare "sk-..." API keys
    let mut cursor = 0usize;
    while cursor < s.len() {
        let Some(rel) = s[cursor..].find("sk-") else {
            break;
        };
        let abs = cursor + rel;
        let end = s[abs + 3..]
            .find(|c: char| !is_token_char(c))
            .map(|i| abs + 3 + i)
            .unwrap_or(s.len());
        if end - abs >= 8 {
            s.replace_range(abs..end, "[REDACTED]");
            cursor = abs + "[REDACTED]".len();
        } else {
            cursor = end;
        }
    }
    s
}

#[derive(Clone)]
struct AiSettings {
    provider: String,
    base_url: String,
    model: String,
    api_key: String,
    enabled: bool,
}

async fn load_settings(db: &wvp_storage::DbPool) -> AiSettings {
    let row = wvp_storage::db::query(
        "SELECT provider,base_url,model,api_key,enabled FROM ai_settings WHERE id=1",
    )
    .fetch_optional(db)
    .await
    .ok()
    .flatten();
    match row {
        Some(r) => AiSettings {
            provider: r.get("provider"),
            base_url: r.get("base_url"),
            model: r.get("model"),
            api_key: r.get("api_key"),
            enabled: r.get::<i64, _>("enabled") != 0,
        },
        None => AiSettings {
            provider: "local_rule".into(),
            base_url: String::new(),
            model: String::new(),
            api_key: String::new(),
            enabled: true,
        },
    }
}

pub async fn get_config(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let cfg = load_settings(&a.db).await;
    Ok(Json(json!({
        "provider": cfg.provider,
        "base_url": cfg.base_url,
        "model": cfg.model,
        "has_api_key": !cfg.api_key.is_empty(),
        "enabled": cfg.enabled,
    })))
}

#[derive(Deserialize)]
pub struct AiConfigInput {
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub enabled: Option<bool>,
}

pub async fn set_config(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<AiConfigInput>,
) -> Result<Json<Value>, Code> {
    let actor = match auth::authorize(&a, &h, "user:manage", "*").await {
        Ok(u) => u,
        Err(_) => auth::authorize(&a, &h, "sip:configure", "*").await?,
    };
    let provider = p.provider.trim();
    if !matches!(provider, "local_rule" | "openai_compat" | "gemini") {
        return Err(Code::BAD_REQUEST);
    }
    let base_url = p.base_url.trim().trim_end_matches('/');
    if !base_url.is_empty() && !base_url.starts_with("http://") && !base_url.starts_with("https://")
    {
        return Err(Code::BAD_REQUEST);
    }
    let existing = load_settings(&a.db).await;
    let api_key = if p.api_key.is_empty() {
        existing.api_key
    } else {
        p.api_key
    };
    let enabled = p.enabled.unwrap_or(existing.enabled);
    wvp_storage::db::query(
        "INSERT INTO ai_settings(id,provider,base_url,model,api_key,enabled) VALUES(1,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET provider=excluded.provider,base_url=excluded.base_url,model=excluded.model,api_key=excluded.api_key,enabled=excluded.enabled,updated=CURRENT_TIMESTAMP",
    )
    .bind(provider)
    .bind(base_url)
    .bind(p.model.trim())
    .bind(&api_key)
    .bind(i64::from(enabled))
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(
        &a.db,
        &actor,
        "ai.config.update",
        provider,
        &format!("enabled={enabled}"),
    )
    .await;
    Ok(Json(json!({
        "provider": provider,
        "base_url": base_url,
        "model": p.model.trim(),
        "has_api_key": !api_key.is_empty(),
        "enabled": enabled,
    })))
}

#[derive(Debug, Clone)]
struct PlannedTool {
    name: String,
    args: Value,
}

fn tool_schemas() -> Value {
    json!([
        {"type": "function", "function": {"name": "query_devices", "description": "查询当前用户可见设备与在线状态", "parameters": {"type": "object", "properties": {}}}},
        {"type": "function", "function": {"name": "query_channels", "description": "查询当前用户可见通道列表", "parameters": {"type": "object", "properties": {"keyword": {"type": "string"}}}}},
        {"type": "function", "function": {"name": "query_alarms", "description": "查询当前用户可见告警", "parameters": {"type": "object", "properties": {}}}},
        {"type": "function", "function": {"name": "query_records", "description": "查询指定通道云端录像", "parameters": {"type": "object", "properties": {"channel_id": {"type": "string"}}}}},
        {"type": "function", "function": {"name": "diagnose_device", "description": "汇总设备在线/目录状态、最近脱敏 SIP 信令与告警做故障根因诊断", "parameters": {"type": "object", "properties": {"device_id": {"type": "string"}}}}},
        {"type": "function", "function": {"name": "start_live", "description": "发起实时预览（需确认）", "parameters": {"type": "object", "properties": {"channel_id": {"type": "string"}}, "required": ["channel_id"]}}},
        {"type": "function", "function": {"name": "ptz_move", "description": "移动云台（需确认）", "parameters": {"type": "object", "properties": {"channel_id": {"type": "string"}, "direction": {"type": "string"}}, "required": ["channel_id", "direction"]}}},
        {"type": "function", "function": {"name": "ptz_preset_goto", "description": "调用云台预置位（需确认）", "parameters": {"type": "object", "properties": {"channel_id": {"type": "string"}, "preset": {"type": "integer"}}, "required": ["channel_id", "preset"]}}},
        {"type": "function", "function": {"name": "stop_session", "description": "断开指定通道活跃会话（需确认）", "parameters": {"type": "object", "properties": {"channel_id": {"type": "string"}}, "required": ["channel_id"]}}}
    ])
}

#[derive(Deserialize, Default, Clone)]
pub struct HistoryTurn {
    pub role: String,
    pub content: String,
}

#[derive(Deserialize, Default, Clone)]
pub struct ChatContext {
    #[serde(default)]
    pub active_tab: String,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub channel_id: String,
}

fn shared_llm_client() -> reqwest::Client {
    #[cfg(test)]
    {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    }
    #[cfg(not(test))]
    {
        static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
        CLIENT
            .get_or_init(|| {
                reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(30))
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .unwrap_or_else(|_| reqwest::Client::new())
            })
            .clone()
    }
}

async fn plan_with_llm(
    cfg: &AiSettings,
    user_msg: &str,
    history: &[HistoryTurn],
    ctx: &ChatContext,
) -> Result<(String, Vec<PlannedTool>), String> {
    let scrubbed = scrub_secrets(user_msg);
    let ctx_note =
        if !ctx.device_id.is_empty() || !ctx.channel_id.is_empty() || !ctx.active_tab.is_empty() {
            format!(
                "当前界面上下文：tab={}, device_id={}, channel_id={}",
                ctx.active_tab, ctx.device_id, ctx.channel_id
            )
        } else {
            String::new()
        };
    if cfg.provider == "openai_compat" && !cfg.base_url.is_empty() {
        let model = if cfg.model.is_empty() {
            "gpt-4o-mini"
        } else {
            &cfg.model
        };
        let url = format!("{}/chat/completions", cfg.base_url);
        let client = shared_llm_client();
        let mut messages = vec![json!({
            "role": "system",
            "content": format!("你是 WVP 视频监控值守助手。敏感信息已脱敏，只通过工具读取或提交受控操作提案。{ctx_note}")
        })];
        let start_idx = history.len().saturating_sub(10);
        for h_turn in &history[start_idx..] {
            let role = if h_turn.role == "assistant" {
                "assistant"
            } else {
                "user"
            };
            messages.push(json!({
                "role": role,
                "content": scrub_secrets(&h_turn.content),
            }));
        }
        messages.push(json!({"role": "user", "content": scrubbed}));
        let mut req = client.post(url).json(&json!({
            "model": model,
            "messages": messages,
            "tools": tool_schemas(),
        }));
        if !cfg.api_key.is_empty() {
            req = req.bearer_auth(&cfg.api_key);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("llm request failed: {e}"))?;
        let status = resp.status();
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("llm json invalid: {e}"))?;
        if !status.is_success() {
            return Err(format!("llm returned HTTP {status}"));
        }
        let msg = &body["choices"][0]["message"];
        let reply_text = msg["content"].as_str().unwrap_or("").to_owned();
        let mut tools = Vec::new();
        if let Some(arr) = msg["tool_calls"].as_array() {
            for tc in arr {
                let name = tc["function"]["name"].as_str().unwrap_or("").to_owned();
                let args = match &tc["function"]["arguments"] {
                    Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| json!({})),
                    other => other.clone(),
                };
                if !name.is_empty() {
                    tools.push(PlannedTool { name, args });
                }
            }
        }
        return Ok((reply_text, tools));
    }

    if cfg.provider == "gemini" && !cfg.base_url.is_empty() {
        let model = if cfg.model.is_empty() {
            "gemini-2.0-flash"
        } else {
            &cfg.model
        };
        let url = format!("{}/v1beta/models/{model}:generateContent", cfg.base_url);
        let client = shared_llm_client();
        let mut req = client.post(url).json(&json!({
            "contents": [{"parts": [{"text": scrubbed}]}]
        }));
        if !cfg.api_key.is_empty() {
            req = req.header("x-goog-api-key", &cfg.api_key);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("gemini request failed: {e}"))?;
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("gemini json invalid: {e}"))?;
        let mut text = String::new();
        let mut tools = Vec::new();
        if let Some(parts) = body["candidates"][0]["content"]["parts"].as_array() {
            for pt in parts {
                if let Some(t) = pt["text"].as_str() {
                    text.push_str(t);
                }
                if let Some(fc) = pt.get("functionCall")
                    && let Some(name) = fc["name"].as_str()
                {
                    tools.push(PlannedTool {
                        name: name.to_owned(),
                        args: fc.get("args").cloned().unwrap_or_else(|| json!({})),
                    });
                }
            }
        }
        return Ok((text, tools));
    }

    // Offline local deterministic rule planner
    let m = scrubbed.to_ascii_lowercase();
    let mut tools = Vec::new();
    let mut text = String::from("已按本地值守规则为您检索：");
    if m.contains("诊断") || m.contains("排查") || m.contains("故障") || m.contains("diagnose")
    {
        tools.push(PlannedTool {
            name: "diagnose_device".into(),
            args: json!({"device_id": ctx.device_id}),
        });
        text = String::from("已对目标设备执行综合排障诊断：");
    } else if m.contains("告警") || m.contains("alarm") {
        tools.push(PlannedTool {
            name: "query_alarms".into(),
            args: json!({}),
        });
    } else if m.contains("录像") || m.contains("record") {
        tools.push(PlannedTool {
            name: "query_records".into(),
            args: json!({"channel_id": ctx.channel_id}),
        });
    } else if m.contains("通道") || m.contains("channel") {
        tools.push(PlannedTool {
            name: "query_channels".into(),
            args: json!({}),
        });
    } else {
        tools.push(PlannedTool {
            name: "query_devices".into(),
            args: json!({}),
        });
        text = String::from("已为您查询当前权限范围内的设备与在线状态：");
    }
    Ok((text, tools))
}

fn control_policy(tool: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match tool {
        "start_live" => Some((
            "live:play",
            "发起实时预览",
            "将申请观看租约并占用媒体节点带宽与设备推流路数。",
        )),
        "ptz_move" => Some((
            "ptz:control",
            "移动云台",
            "将向摄像机下发云台转向控制指令（350ms 后自动停转）。",
        )),
        "ptz_preset_goto" => Some((
            "ptz:control",
            "调用云台预置位",
            "将把摄像机转动到指定预置位角度。",
        )),
        "stop_session" => Some((
            "live:play",
            "断开活跃会话",
            "将立即踢断该通道当前所有活跃观看连接并释放流资源。",
        )),
        _ => None,
    }
}

#[derive(Deserialize)]
pub struct ChatInput {
    pub message: String,
    #[serde(default)]
    pub history: Vec<HistoryTurn>,
    #[serde(default)]
    pub context: ChatContext,
}

pub async fn chat(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<ChatInput>,
) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let cfg = load_settings(&a.db).await;
    if !cfg.enabled {
        return Err(Code::SERVICE_UNAVAILABLE);
    }
    let clean_msg = scrub_secrets(p.message.trim());
    if clean_msg.is_empty() {
        return Err(Code::BAD_REQUEST);
    }

    let (assistant_text, tools) = plan_with_llm(&cfg, &clean_msg, &p.history, &p.context)
        .await
        .map_err(|_| Code::BAD_GATEWAY)?;

    let mut tool_results = Vec::new();
    let mut proposals = Vec::new();

    for t in tools {
        if let Some((action, title, impact)) = control_policy(&t.name) {
            let ch_id = t.args["channel_id"].as_str().unwrap_or("").trim();
            if ch_id.is_empty() {
                return Err(Code::BAD_REQUEST);
            }
            if auth::authorize(&a, &h, action, ch_id).await.is_err() {
                audit::record(
                    &a.db,
                    &user,
                    "ai.tool.denied",
                    ch_id,
                    &format!("tool={} action={action}", t.name),
                )
                .await;
                return Err(Code::FORBIDDEN);
            }
            let pid = format!("aip-{:016x}", rand::random::<u64>());
            let ch_name: String =
                wvp_storage::db::query_scalar("SELECT name FROM channels WHERE channel_id=?")
                    .bind(ch_id)
                    .fetch_optional(&a.db)
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| ch_id.to_owned());
            let summary = format!("{title}：{ch_name}");
            let params_json = serde_json::to_string(&t.args).unwrap_or_else(|_| "{}".into());
            wvp_storage::db::query(
                "INSERT INTO ai_proposals(id,username,tool_name,target_channel_id,params_json,summary,impact,status) VALUES(?,?,?,?,?,?,?,'pending')",
            )
            .bind(&pid)
            .bind(&user)
            .bind(&t.name)
            .bind(ch_id)
            .bind(&params_json)
            .bind(&summary)
            .bind(impact)
            .execute(&a.db)
            .await
            .map_err(internal)?;
            audit::record(
                &a.db,
                &user,
                "ai.proposal.created",
                ch_id,
                &format!("id={pid} tool={}", t.name),
            )
            .await;
            proposals.push(json!({
                "id": pid,
                "tool_name": t.name,
                "target_channel_id": ch_id,
                "params": t.args,
                "summary": summary,
                "impact": impact,
                "status": "pending",
            }));
            continue;
        }

        // Read-only tools
        match t.name.as_str() {
            "query_devices" => {
                let (all_ch, allowed) =
                    auth::allowed_channels_for_action(&a.db, &user, "device:list").await?;
                let rows = wvp_storage::db::query("SELECT id,name,source_type FROM devices ORDER BY created DESC, id DESC LIMIT 50")
                    .fetch_all(&a.db)
                    .await
                    .map_err(internal)?;
                let st = a.presence.read().await;
                let mut devs = Vec::new();
                for r in rows {
                    let did: String = r.get("id");
                    if !all_ch && !allowed.contains(&did) {
                        let has_ch: i64 = wvp_storage::db::query_scalar(
                            "SELECT COUNT(*) FROM channels WHERE device_id=?",
                        )
                        .bind(&did)
                        .fetch_one(&a.db)
                        .await
                        .unwrap_or(0);
                        if has_ch == 0 {
                            continue;
                        }
                        let ch_ids: Vec<String> = wvp_storage::db::query_scalar(
                            "SELECT channel_id FROM channels WHERE device_id=?",
                        )
                        .bind(&did)
                        .fetch_all(&a.db)
                        .await
                        .unwrap_or_default();
                        if !ch_ids.iter().any(|c| allowed.contains(c)) {
                            continue;
                        }
                    }
                    devs.push(json!({
                        "id": did,
                        "name": r.get::<String, _>("name"),
                        "source_type": r.get::<String, _>("source_type"),
                        "status": st.status(&did),
                    }));
                }
                tool_results
                    .push(json!({"tool": "query_devices", "items": devs, "jump": "devices"}));
            }
            "query_channels" => {
                let (all_ch, allowed) =
                    auth::allowed_channels_for_action(&a.db, &user, "device:list").await?;
                let kw = t.args["keyword"]
                    .as_str()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                let rows = wvp_storage::db::query(
                    "SELECT channel_id,device_id,code,name,status,source_type FROM channels ORDER BY device_id,code LIMIT 100",
                )
                .fetch_all(&a.db)
                .await
                .map_err(internal)?;
                let mut chs = Vec::new();
                for r in rows {
                    let cid: String = r.get("channel_id");
                    if !(all_ch || allowed.contains(&cid)) {
                        continue;
                    }
                    let name: String = r.get("name");
                    if !kw.is_empty() && !name.to_ascii_lowercase().contains(&kw) {
                        continue;
                    }
                    chs.push(json!({
                        "channel_id": cid,
                        "device_id": r.get::<String, _>("device_id"),
                        "code": r.get::<String, _>("code"),
                        "name": name,
                        "status": r.get::<String, _>("status"),
                        "source_type": r.get::<String, _>("source_type"),
                    }));
                }
                tool_results.push(json!({"tool": "query_channels", "items": chs, "jump": "live"}));
            }
            "query_alarms" => {
                let (all_ch, allowed) =
                    auth::allowed_channels_for_action(&a.db, &user, "device:list").await?;
                let rows = wvp_storage::db::query(
                    "SELECT id,device_id,channel_id,alarm_type,alarm_priority,description,alarm_time,status FROM alarms ORDER BY created DESC, id DESC LIMIT 30",
                )
                .fetch_all(&a.db)
                .await
                .map_err(internal)?;
                let mut alarms = Vec::new();
                for r in rows {
                    let cid: String = r.get("channel_id");
                    if !(all_ch || allowed.contains(&cid)) {
                        continue;
                    }
                    alarms.push(json!({
                        "id": r.get::<String, _>("id"),
                        "device_id": r.get::<String, _>("device_id"),
                        "channel_id": cid,
                        "alarm_type": r.get::<String, _>("alarm_type"),
                        "priority": r.get::<String, _>("alarm_priority"),
                        "description": r.get::<String, _>("description"),
                        "alarm_time": r.get::<String, _>("alarm_time"),
                        "status": r.get::<String, _>("status"),
                    }));
                }
                tool_results
                    .push(json!({"tool": "query_alarms", "items": alarms, "jump": "alarms"}));
            }
            "query_records" => {
                let ch_arg = t.args["channel_id"].as_str().unwrap_or("").trim();
                if !ch_arg.is_empty() && auth::authorize(&a, &h, "live:play", ch_arg).await.is_err()
                {
                    audit::record(&a.db, &user, "ai.tool.denied", ch_arg, "tool=query_records")
                        .await;
                    return Err(Code::FORBIDDEN);
                }
                let (all_ch, allowed) =
                    auth::allowed_channels_for_action(&a.db, &user, "live:play").await?;
                let rows = wvp_storage::db::query(
                    "SELECT id,channel_id,file_name,start_time,duration,file_size,storage_kind,archive_status FROM cloud_records ORDER BY created DESC, id DESC LIMIT 30",
                )
                .fetch_all(&a.db)
                .await
                .map_err(internal)?;
                let mut recs = Vec::new();
                for r in rows {
                    let cid: String = r.get("channel_id");
                    if !ch_arg.is_empty() && cid != ch_arg {
                        continue;
                    }
                    if !(all_ch || allowed.contains(&cid)) {
                        continue;
                    }
                    recs.push(json!({
                        "id": r.get::<String, _>("id"),
                        "channel_id": cid,
                        "file_name": r.get::<String, _>("file_name"),
                        "start_time": r.get::<i64, _>("start_time"),
                        "duration": r.get::<i64, _>("duration"),
                        "file_size": r.get::<i64, _>("file_size"),
                        "storage_kind": r.get::<String, _>("storage_kind"),
                        "archive_status": r.get::<String, _>("archive_status"),
                    }));
                }
                tool_results
                    .push(json!({"tool": "query_records", "items": recs, "jump": "records"}));
            }
            "diagnose_device" => {
                let mut target_id = t.args["device_id"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| p.context.device_id.trim().to_owned());
                if target_id.is_empty() {
                    let (all_ch, allowed) =
                        auth::allowed_channels_for_action(&a.db, &user, "device:list").await?;
                    let ids: Vec<String> = wvp_storage::db::query_scalar(
                        "SELECT id FROM devices WHERE source_type='gb28181' ORDER BY created DESC, id DESC LIMIT 50",
                    )
                    .fetch_all(&a.db)
                    .await
                    .unwrap_or_default();
                    let st = a.presence.read().await;
                    target_id = ids
                        .iter()
                        .find(|did| {
                            (all_ch || allowed.contains(*did)) && st.status(did) != "online"
                        })
                        .or_else(|| ids.iter().find(|did| all_ch || allowed.contains(*did)))
                        .cloned()
                        .unwrap_or_default();
                }
                if target_id.is_empty() {
                    tool_results.push(json!({
                        "tool": "diagnose_device",
                        "items": [],
                        "findings": ["当前权限范围内暂无可诊断的国标设备。"],
                        "jump": "devices",
                    }));
                    continue;
                }
                if auth::authorize(&a, &h, "device:list", &target_id)
                    .await
                    .is_err()
                {
                    audit::record(
                        &a.db,
                        &user,
                        "ai.tool.denied",
                        &target_id,
                        "tool=diagnose_device",
                    )
                    .await;
                    return Err(Code::FORBIDDEN);
                }
                let dev_row = wvp_storage::db::query(
                    "SELECT name,rtp_mode,network_zone,gb_version,gb35114_enabled FROM devices WHERE id=?",
                )
                .bind(&target_id)
                .fetch_optional(&a.db)
                .await
                .map_err(internal)?;
                let Some(dr) = dev_row else {
                    return Err(Code::NOT_FOUND);
                };
                let dev_name: String = dr.get("name");
                let rtp_mode: String = dr.get("rtp_mode");
                let zone: String = dr.get("network_zone");
                let gb_ver: String = dr.get("gb_version");
                let gb35114: bool = dr.get::<i64, _>("gb35114_enabled") != 0;
                let (status, transport, sync, trace_count) = {
                    let st = a.presence.read().await;
                    (
                        st.status(&target_id).to_owned(),
                        st.transport(&target_id).map(str::to_owned),
                        st.sync_status(&target_id).to_owned(),
                        st.traces(&target_id).len(),
                    )
                };
                let ch_total: i64 = wvp_storage::db::query_scalar(
                    "SELECT COUNT(*) FROM channels WHERE device_id=?",
                )
                .bind(&target_id)
                .fetch_one(&a.db)
                .await
                .unwrap_or(0);
                let ch_on: i64 = wvp_storage::db::query_scalar(
                    "SELECT COUNT(*) FROM channels WHERE device_id=? AND status='ON'",
                )
                .bind(&target_id)
                .fetch_one(&a.db)
                .await
                .unwrap_or(0);
                let pending_alarms: i64 = wvp_storage::db::query_scalar(
                    "SELECT COUNT(*) FROM alarms WHERE device_id=? AND status='pending'",
                )
                .bind(&target_id)
                .fetch_one(&a.db)
                .await
                .unwrap_or(0);
                let mut findings = Vec::new();
                if status != "online" {
                    findings.push(format!(
                        "设备 {dev_name} ({target_id}) 当前状态为 {status}，建议检查 SIP 监听地址、设备密码或网络可达性。"
                    ));
                }
                if gb35114 {
                    findings.push(
                        "已开启 GB 35114 国密双向鉴权，请确认设备已烧录有效 SM2 证书且时钟未偏移。"
                            .into(),
                    );
                }
                if matches!(sync.as_str(), "partial" | "failed") {
                    findings.push(format!(
                        "目录同步状态异常（{sync}），建议在设备列表手动重试 Catalog 同步并核查 UDP 分包丢包。"
                    ));
                }
                if ch_total > 0 && ch_on < ch_total {
                    findings.push(format!("通道在线率 {ch_on}/{ch_total}，存在离线子通道。"));
                }
                if pending_alarms > 0 {
                    findings.push(format!(
                        "存在 {pending_alarms} 条未确认告警，建议前往告警中心核查。"
                    ));
                }
                if findings.is_empty() {
                    findings.push(format!(
                        "设备 {dev_name} 运行正常（{status} / GB {gb_ver} / 网域 {zone} / 通道 {ch_on}/{ch_total}）。"
                    ));
                }
                tool_results.push(json!({
                    "tool": "diagnose_device",
                    "items": [{
                        "device_id": target_id,
                        "name": dev_name,
                        "status": status,
                        "transport": transport,
                        "sync": sync,
                        "rtp_mode": rtp_mode,
                        "network_zone": zone,
                        "gb_version": gb_ver,
                        "gb35114_enabled": gb35114,
                        "channels_online": ch_on,
                        "channels_total": ch_total,
                        "pending_alarms": pending_alarms,
                        "recent_sip_traces": trace_count,
                    }],
                    "findings": findings,
                    "jump": "devices",
                }));
            }
            _ => {}
        }
    }

    audit::record(
        &a.db,
        &user,
        "ai.chat",
        &cfg.provider,
        &format!("tools={} proposals={}", tool_results.len(), proposals.len()),
    )
    .await;

    Ok(Json(json!({
        "reply": assistant_text,
        "tool_results": tool_results,
        "proposals": proposals,
    })))
}

pub async fn list_proposals(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    let user = auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let is_admin = auth::authorize(&a, &h, "user:manage", "*").await.is_ok();
    let rows = if is_admin {
        wvp_storage::db::query(
            "SELECT id,username,tool_name,target_channel_id,params_json,summary,impact,status,result_json,created,decided_at FROM ai_proposals ORDER BY created DESC, id DESC LIMIT 50",
        )
        .fetch_all(&a.db)
        .await
        .map_err(internal)?
    } else {
        wvp_storage::db::query(
            "SELECT id,username,tool_name,target_channel_id,params_json,summary,impact,status,result_json,created,decided_at FROM ai_proposals WHERE username=? ORDER BY created DESC, id DESC LIMIT 50",
        )
        .bind(&user)
        .fetch_all(&a.db)
        .await
        .map_err(internal)?
    };
    Ok(Json(Value::Array(
        rows.into_iter()
            .map(|r| {
                let params: Value =
                    serde_json::from_str(&r.get::<String, _>("params_json")).unwrap_or(json!({}));
                let result: Value =
                    serde_json::from_str(&r.get::<String, _>("result_json")).unwrap_or(json!({}));
                json!({
                    "id": r.get::<String, _>("id"),
                    "username": r.get::<String, _>("username"),
                    "tool_name": r.get::<String, _>("tool_name"),
                    "target_channel_id": r.get::<String, _>("target_channel_id"),
                    "params": params,
                    "summary": r.get::<String, _>("summary"),
                    "impact": r.get::<String, _>("impact"),
                    "status": r.get::<String, _>("status"),
                    "result": result,
                    "created": r.get::<String, _>("created"),
                    "decided_at": r.get::<Option<String>, _>("decided_at"),
                })
            })
            .collect(),
    )))
}

pub async fn confirm_proposal(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Code> {
    let row: Option<(String, String, String, String, String)> = wvp_storage::db::query_as(
        "SELECT username,tool_name,target_channel_id,params_json,status FROM ai_proposals WHERE id=?",
    )
    .bind(&id)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?;
    let Some((owner, tool_name, ch_id, params_json, status)) = row else {
        return Err(Code::NOT_FOUND);
    };
    let caller = auth::account(&a, &h).await?;
    if caller != owner {
        return Err(Code::FORBIDDEN);
    }
    if status != "pending" {
        return Err(Code::CONFLICT);
    }
    let Some((req_action, _, _)) = control_policy(&tool_name) else {
        return Err(Code::BAD_REQUEST);
    };
    // Re-check same-role RBAC at confirmation time
    if auth::authorize(&a, &h, req_action, &ch_id).await.is_err() {
        audit::record(
            &a.db,
            &caller,
            "ai.tool.denied",
            &ch_id,
            &format!("confirm {id}"),
        )
        .await;
        return Err(Code::FORBIDDEN);
    }
    let params: Value = serde_json::from_str(&params_json).unwrap_or_else(|_| json!({}));
    let tok = token(&h).map(|t| t.as_str().to_owned()).unwrap_or_default();

    let exec_res: Result<Value, String> = match tool_name.as_str() {
        "stop_session" => {
            a.live.revoke_channel(&ch_id).await;
            Ok(json!({"stopped": true, "channel_id": ch_id}))
        }
        "start_live" => a
            .live
            .start_any_for_owner(&a, &ch_id, Profile::Main, &tok, &caller)
            .await
            .map(|lease| json!({"lease": lease, "channel_id": ch_id}))
            .map_err(|c| format!("live start status {}", c.as_u16())),
        "ptz_move" => {
            let dir = params["direction"].as_str().unwrap_or("left").to_owned();
            let dev_info: Option<(String, String, String)> = wvp_storage::db::query_as(
                "SELECT device_id,code,source_type FROM channels WHERE channel_id=?",
            )
            .bind(&ch_id)
            .fetch_optional(&a.db)
            .await
            .ok()
            .flatten();
            match dev_info {
                Some((did, code, st)) if st == "gb28181" => match wvp_sip::ptz::encode(&dir, 128) {
                    Some(encoded) => crate::sip::ptz::pulse(&a.presence, &did, &code, &encoded)
                        .await
                        .map(|()| json!({"moved": dir, "channel_id": ch_id, "via": "gb28181"}))
                        .map_err(|c| format!("device offline or ptz rejected ({})", c.as_u16())),
                    None => Err(format!("unsupported ptz direction: {dir}")),
                },
                Some((_, _, st)) if st == "onvif" => crate::onvif_gw::ai_ptz_move(&a, &ch_id, &dir)
                    .await
                    .map(|()| json!({"moved": dir, "channel_id": ch_id, "via": "onvif"})),
                Some((_, _, st)) if st == "vendor" => {
                    crate::vendor_gw::ai_ptz_move(&a, &ch_id, &dir)
                        .await
                        .map(|via| json!({"moved": dir, "channel_id": ch_id, "via": via}))
                }
                Some((_, _, st)) => Err(format!("ptz unsupported for source_type {st}")),
                None => Err("channel not found".into()),
            }
        }
        "ptz_preset_goto" => {
            let preset = params["preset"].as_u64().unwrap_or(1).clamp(1, 255) as u8;
            let dev_info: Option<(String, String, String)> = wvp_storage::db::query_as(
                "SELECT device_id,code,source_type FROM channels WHERE channel_id=?",
            )
            .bind(&ch_id)
            .fetch_optional(&a.db)
            .await
            .ok()
            .flatten();
            match dev_info {
                Some((did, code, st)) if st == "gb28181" => {
                    crate::sip::ptz::call_preset(&a.presence, &did, &code, preset)
                        .await
                        .map(|()| json!({"preset": preset, "channel_id": ch_id, "via": "gb28181"}))
                        .map_err(|c| format!("device offline or preset rejected ({})", c.as_u16()))
                }
                Some((_, _, st)) if st == "onvif" => {
                    crate::onvif_gw::ai_preset_goto(&a, &ch_id, preset)
                        .await
                        .map(|()| json!({"preset": preset, "channel_id": ch_id, "via": "onvif"}))
                }
                Some((_, _, st)) => Err(format!("preset unsupported for source_type {st}")),
                None => Err("channel not found".into()),
            }
        }
        other => Err(format!("unsupported tool: {other}")),
    };

    let (next_status, result_val) = match exec_res {
        Ok(v) => ("executed", v),
        Err(e) => ("failed", json!({"error": e})),
    };
    let res_json = serde_json::to_string(&result_val).unwrap_or_else(|_| "{}".into());
    wvp_storage::db::query(
        "UPDATE ai_proposals SET status=?,result_json=?,decided_at=CURRENT_TIMESTAMP WHERE id=?",
    )
    .bind(next_status)
    .bind(&res_json)
    .bind(&id)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(
        &a.db,
        &caller,
        "ai.proposal.confirm",
        &ch_id,
        &format!("id={id} status={next_status}"),
    )
    .await;
    audit::record(
        &a.db,
        &caller,
        "ai.tool.execute",
        &ch_id,
        &format!("tool={tool_name} status={next_status}"),
    )
    .await;
    Ok(Json(json!({
        "id": id,
        "status": next_status,
        "result": result_val,
    })))
}

pub async fn reject_proposal(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Code> {
    let row: Option<(String, String, String)> = wvp_storage::db::query_as(
        "SELECT username,target_channel_id,status FROM ai_proposals WHERE id=?",
    )
    .bind(&id)
    .fetch_optional(&a.db)
    .await
    .map_err(internal)?;
    let Some((owner, ch_id, status)) = row else {
        return Err(Code::NOT_FOUND);
    };
    let caller = auth::account(&a, &h).await?;
    if caller != owner {
        return Err(Code::FORBIDDEN);
    }
    if status != "pending" {
        return Err(Code::CONFLICT);
    }
    wvp_storage::db::query(
        "UPDATE ai_proposals SET status='rejected',decided_at=CURRENT_TIMESTAMP WHERE id=?",
    )
    .bind(&id)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(
        &a.db,
        &caller,
        "ai.proposal.reject",
        &ch_id,
        &format!("id={id}"),
    )
    .await;
    Ok(Json(json!({"id": id, "status": "rejected"})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_secrets_redacts_all_credentials() {
        let raw = "Authorization: Bearer sk-secret-123456 ?token=tok999 password=\"pw123\" ehome_key=ek888 api_key=ak777";
        let clean = scrub_secrets(raw);
        for leaked in ["sk-secret-123456", "tok999", "pw123", "ek888", "ak777"] {
            assert!(!clean.contains(leaked), "leaked {leaked} in {clean}");
        }
    }
}
