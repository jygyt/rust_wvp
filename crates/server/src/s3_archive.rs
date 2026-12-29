//! S3 / MinIO compatible cloud recording archive: pure-Rust AWS SigV4 signing,
//! multi-target storage management, ZLM direct-upload hook matching, presigned
//! direct playback/download, exponential-backoff local fallback queue, and remote lifecycle cleanup.
use crate::{App, Code, audit, auth, internal};
use axum::{
    Json,
    extract::{Path as AxumPath, Query, State},
    http::HeaderMap,
};
use hmac::{Hmac, Mac};
use reqwest::{Client, Url, redirect::Policy};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::Path as FsPath,
    sync::{Arc, Mutex as StdMutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
#[cfg(test)]
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use wvp_storage::DbPool;
use wvp_storage::db::{query, query_scalar};

type HmacSha256 = Hmac<Sha256>;

const MAX_UPLOAD_ATTEMPTS: i64 = 12;
const REMOTE_EXPIRY_INTERVAL_SECS: i64 = 120;

/// Index-friendly remote expiration query backed by `idx_cloud_records_storage_expiry`.
/// Since `duration >= 0`, `(start_time + duration) < cutoff` always implies `start_time < cutoff`.
pub(crate) const EXPIRED_RECORDS_SQL: &str = "SELECT id,object_key FROM cloud_records \
     WHERE storage_id=? AND storage_kind='s3' AND object_key<>'' \
       AND start_time < ? AND (start_time + duration) < ? \
     ORDER BY start_time ASC LIMIT 500";

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex_lower(&hasher.finalize())
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key size");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn amz_timestamp(epoch: i64) -> String {
    let iso = wvp_sip::time::epoch_to_iso(epoch);
    // "YYYY-MM-DDTHH:MM:SS" -> "YYYYMMDDTHHMMSSZ"
    format!(
        "{}{}{}{}{}{}Z",
        &iso[0..4],
        &iso[5..7],
        &iso[8..10],
        &iso[10..13],
        &iso[14..16],
        &iso[17..19]
    )
}

/// Computes the AWS Signature Version 4 `Authorization` header and payload SHA-256 hex digest.
#[allow(clippy::too_many_arguments)]
fn sign_sigv4(
    method: &str,
    canonical_uri: &str,
    canonical_query: &str,
    host_header: &str,
    region: &str,
    access_key: &str,
    secret_key: &str,
    amz_date: &str,
    payload_hash: String,
) -> (String, String) {
    let date_stamp = &amz_date[..8];

    let canonical_headers =
        format!("host:{host_header}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n");
    let signed_headers = "host;x-amz-content-sha256;x-amz-date";
    let canonical_request = format!(
        "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
    );
    let credential_scope = format!("{date_stamp}/{region}/s3/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let signature = sign_scope(secret_key, date_stamp, region, &string_to_sign);
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={access_key}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}"
    );
    (authorization, payload_hash)
}

fn sign_scope(secret_key: &str, date_stamp: &str, region: &str, string_to_sign: &str) -> String {
    let k_date = hmac_sha256(
        format!("AWS4{secret_key}").as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    hex_lower(&hmac_sha256(&k_signing, string_to_sign.as_bytes()))
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn verify_sigv4(
    method: &str,
    canonical_uri: &str,
    canonical_query: &str,
    host_header: &str,
    region: &str,
    access_key: &str,
    secret_key: &str,
    amz_date: &str,
    payload: &[u8],
    actual_auth: &str,
) -> bool {
    if amz_date.len() < 8 {
        return false;
    }
    let (expected, _) = sign_sigv4(
        method,
        canonical_uri,
        canonical_query,
        host_header,
        region,
        access_key,
        secret_key,
        amz_date,
        sha256_hex(payload),
    );
    bool::from(expected.as_bytes().ct_eq(actual_auth.as_bytes()))
}

#[derive(Clone)]
struct S3Config {
    direct_play: bool,
    auto_upload_local: bool,
    enabled: bool,
    endpoint: String,
    public_endpoint: String,
    region: String,
    bucket: String,
    access_key: String,
    secret_key: String,
    prefix: String,
    path_style: bool,
    allow_plain_http: bool,
    delete_local_after_upload: bool,
    remote_retention_days: i64,
}

impl Default for S3Config {
    fn default() -> Self {
        Self {
            direct_play: false,
            auto_upload_local: true,
            enabled: false,
            endpoint: String::new(),
            public_endpoint: String::new(),
            region: "us-east-1".into(),
            bucket: String::new(),
            access_key: String::new(),
            secret_key: String::new(),
            prefix: "wvp/".into(),
            path_style: true,
            allow_plain_http: false,
            delete_local_after_upload: false,
            remote_retention_days: 30,
        }
    }
}

async fn load_config(db: &DbPool, id: &str) -> Result<S3Config, Code> {
    let row = query("SELECT * FROM s3_targets WHERE id=?")
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(internal)?;
    Ok(row.map(config_from_row).unwrap_or_default())
}

fn config_from_row(r: wvp_storage::DbRow) -> S3Config {
    S3Config {
        direct_play: r.get::<i64, _>("direct_play") != 0,
        auto_upload_local: r.get::<i64, _>("auto_upload_local") != 0,
        enabled: r.get::<i64, _>("enabled") != 0,
        endpoint: r.get("endpoint"),
        public_endpoint: r.get("public_endpoint"),
        region: r.get("region"),
        bucket: r.get("bucket"),
        access_key: r.get("access_key"),
        secret_key: r.get("secret_key"),
        prefix: r.get("prefix"),
        path_style: r.get::<i64, _>("path_style") != 0,
        allow_plain_http: r.get::<i64, _>("allow_plain_http") != 0,
        delete_local_after_upload: r.get::<i64, _>("delete_local_after_upload") != 0,
        remote_retention_days: r.get("remote_retention_days"),
    }
}

fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn validate_endpoint(raw: &str, allow_plain_http: bool) -> bool {
    let Ok(u) = Url::parse(raw.trim()) else {
        return false;
    };
    let ok_scheme = u.scheme() == "https" || (u.scheme() == "http" && allow_plain_http);
    ok_scheme
        && u.host_str().is_some()
        && u.query().is_none()
        && u.fragment().is_none()
        && u.username().is_empty()
        && u.password().is_none()
        && u.path() == "/"
}

/// Normalizes an S3 service endpoint for exact registered-target matching.
pub fn normalize_endpoint(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let u = Url::parse(trimmed).ok()?;
    let scheme = u.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = u.host_str()?.to_ascii_lowercase();
    let default_port = if scheme == "https" { 443 } else { 80 };
    match u.port() {
        Some(port) if port != default_port => Some(format!("{scheme}://{host}:{port}")),
        _ => Some(format!("{scheme}://{host}")),
    }
}

/// Validates and normalizes an S3 object key from an external ZLM hook payload.
pub fn clean_object_key(raw: &str) -> Option<String> {
    let key = raw.trim().trim_start_matches('/');
    if key.is_empty()
        || key.len() > 512
        || key.contains('\\')
        || key.chars().any(|c| c.is_control())
    {
        return None;
    }
    if key.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return None;
    }
    Some(key.to_owned())
}

/// Matches an incoming ZLM direct-upload S3 hook against registered enabled `s3_targets`.
/// Rejects unknown or disabled targets so external Hook payloads can never redirect playback to untrusted hosts.
pub async fn match_registered_target(
    db: &DbPool,
    s3_endpoint: &str,
    s3_public_endpoint: &str,
    s3_bucket: &str,
) -> Result<Option<String>, Code> {
    let bucket = s3_bucket.trim();
    let has_hook_ep = !s3_endpoint.trim().is_empty();
    let hook_ep = normalize_endpoint(s3_endpoint);
    let hook_pub = normalize_endpoint(s3_public_endpoint);
    if bucket.is_empty()
        || (has_hook_ep && hook_ep.is_none())
        || (!has_hook_ep && hook_pub.is_none())
    {
        return Ok(None);
    }
    let rows = query(
        "SELECT id,endpoint,public_endpoint FROM s3_targets WHERE enabled=1 AND bucket=? ORDER BY id ASC",
    )
    .bind(bucket)
    .fetch_all(db)
    .await
    .map_err(internal)?;
    let mut found = None;
    for row in rows {
        let ep = normalize_endpoint(&row.get::<String, _>("endpoint"));
        let pub_ep = normalize_endpoint(&row.get::<String, _>("public_endpoint"));
        // If s3_endpoint is present, it must match the registered target; a spoofed endpoint
        // paired with a valid public_endpoint is rejected.
        let matched = if has_hook_ep {
            hook_ep == ep || (pub_ep.is_some() && hook_ep == pub_ep)
        } else {
            hook_pub.is_some() && ((pub_ep.is_some() && hook_pub == pub_ep) || hook_pub == ep)
        };
        if matched {
            if found.is_some() {
                tracing::error!(bucket, "ambiguous S3 target, refusing automatic assignment");
                return Err(Code::CONFLICT);
            }
            found = Some(row.get("id"));
        }
    }
    Ok(found)
}

fn control_http() -> Result<Client, String> {
    static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(30))
                .build()
                .map_err(|e| e.to_string())
        })
        .clone()
}

fn streaming_http() -> Result<Client, String> {
    static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .connect_timeout(Duration::from_secs(10))
                .read_timeout(Duration::from_secs(30))
                .build()
                .map_err(|e| e.to_string())
        })
        .clone()
}

#[derive(Clone)]
struct S3Client {
    cfg: S3Config,
    base: Url,
    public_base: Option<Url>,
    http: Client,
    stream_http: Client,
}

impl S3Client {
    fn from_config(cfg: S3Config) -> Result<Self, String> {
        let base = Url::parse(cfg.endpoint.trim()).map_err(|_| "无效的 S3 Endpoint 地址")?;
        let scheme_ok =
            base.scheme() == "https" || (base.scheme() == "http" && cfg.allow_plain_http);
        if !scheme_ok
            || base.host_str().is_none()
            || cfg.bucket.trim().is_empty()
            || cfg.access_key.trim().is_empty()
            || cfg.secret_key.trim().is_empty()
        {
            return Err("S3 凭据、协议或存储桶配置不完整".into());
        }
        let public_base = if cfg.public_endpoint.trim().is_empty() {
            None
        } else {
            let pu = Url::parse(cfg.public_endpoint.trim())
                .map_err(|_| "无效的 S3 Public Endpoint 地址")?;
            let pub_scheme_ok =
                pu.scheme() == "https" || (pu.scheme() == "http" && cfg.allow_plain_http);
            if !pub_scheme_ok || pu.host_str().is_none() {
                return Err("S3 Public Endpoint 协议或主机名无效".into());
            }
            Some(pu)
        };
        let http = control_http()?;
        let stream_http = streaming_http()?;
        Ok(Self {
            cfg,
            base,
            public_base,
            http,
            stream_http,
        })
    }

    fn build_target_with_base(
        &self,
        base: &Url,
        object_key: &str,
    ) -> Result<(Url, String, String), String> {
        let clean_key = object_key
            .trim_start_matches('/')
            .split('/')
            .map(encode)
            .collect::<Vec<_>>()
            .join("/");
        if clean_key.split('/').any(|p| matches!(p, "." | "..")) {
            return Err("无效对象键".into());
        }
        let mut url = base.clone();
        let canonical_uri = if self.cfg.path_style {
            let p = format!("/{}/{}", self.cfg.bucket.trim(), clean_key);
            url.set_path(&p);
            p
        } else {
            let host = base.host_str().ok_or("缺少主机名")?;
            let vh = format!("{}.{host}", self.cfg.bucket.trim());
            url.set_host(Some(&vh)).map_err(|_| "无效的存储桶域名")?;
            let p = format!("/{clean_key}");
            url.set_path(&p);
            p
        };
        let host_header = match url.port() {
            Some(port) => format!("{}:{port}", url.host_str().unwrap_or("")),
            None => url.host_str().unwrap_or("").to_owned(),
        };
        Ok((url, canonical_uri, host_header))
    }

    fn build_target(&self, object_key: &str) -> Result<(Url, String, String), String> {
        self.build_target_with_base(&self.base, object_key)
    }

    fn presign(
        &self,
        method: &str,
        key: &str,
        seconds: u32,
        download_name: Option<&str>,
    ) -> Result<String, String> {
        let base = self.public_base.as_ref().unwrap_or(&self.base);
        let (mut url, uri, host) = self.build_target_with_base(base, key)?;
        let date = amz_timestamp(now_epoch());
        let day = &date[..8];
        let region = &self.cfg.region;
        let scope = format!("{day}/{region}/s3/aws4_request");
        let mut params = vec![
            ("X-Amz-Algorithm", "AWS4-HMAC-SHA256".to_owned()),
            (
                "X-Amz-Credential",
                encode(&format!("{}/{scope}", self.cfg.access_key)),
            ),
            ("X-Amz-Date", date.clone()),
            ("X-Amz-Expires", seconds.to_string()),
            ("X-Amz-SignedHeaders", "host".to_owned()),
        ];
        if let Some(name) = download_name {
            let disp = format!("attachment; filename=\"{name}\"");
            params.push(("response-content-disposition", encode(&disp)));
        }
        params.sort_by(|a, b| a.0.cmp(b.0));
        let query = params
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        let canonical = format!("{method}\n{uri}\n{query}\nhost:{host}\n\nhost\nUNSIGNED-PAYLOAD");
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{date}\n{scope}\n{}",
            sha256_hex(canonical.as_bytes())
        );
        let signature = sign_scope(&self.cfg.secret_key, day, region, &to_sign);
        url.set_query(Some(&format!("{query}&X-Amz-Signature={signature}")));
        Ok(url.into())
    }

    async fn verify_size(&self, key: &str, size: u64) -> Result<(), String> {
        let (url, uri, host) = self.build_target(key)?;
        let date = amz_timestamp(now_epoch());
        let (auth, hash) = sign_sigv4(
            "HEAD",
            &uri,
            "",
            &host,
            &self.cfg.region,
            &self.cfg.access_key,
            &self.cfg.secret_key,
            &date,
            sha256_hex(b""),
        );
        let res = self
            .http
            .head(url)
            .header("x-amz-date", date)
            .header("x-amz-content-sha256", hash)
            .header("authorization", auth)
            .send()
            .await
            .map_err(|_| "无法核对远端对象")?;
        let length = res
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        if res.status().is_success() && size > 0 && length == Some(size) {
            Ok(())
        } else {
            Err("远端文件长度核验失败".into())
        }
    }

    async fn put_object(&self, key: &str, path: &FsPath, expected: i64) -> Result<(), String> {
        let mut file = tokio::fs::File::open(path)
            .await
            .map_err(|_| "无法读取录像")?;
        let size = file.metadata().await.map_err(|_| "无法读取文件信息")?.len();
        if size == 0 || (expected > 0 && size != expected as u64) {
            return Err("录像长度与回调不符".into());
        }
        // Over HTTPS, use UNSIGNED-PAYLOAD to avoid reading every MP4 twice from disk.
        // Over plain HTTP, keep full SHA-256 payload digest signing.
        let payload_hash = if self.base.scheme() == "https" {
            "UNSIGNED-PAYLOAD".to_owned()
        } else {
            let mut hasher = Sha256::new();
            let mut buffer = vec![0u8; 256 * 1024];
            loop {
                let n = file.read(&mut buffer).await.map_err(|_| "录像读取失败")?;
                if n == 0 {
                    break;
                }
                hasher.update(&buffer[..n]);
            }
            file.rewind().await.map_err(|_| "录像定位失败")?;
            hex_lower(&hasher.finalize())
        };

        let (url, uri, host) = self.build_target(key)?;
        let amz_date = amz_timestamp(now_epoch());
        let (auth, payload_hash) = sign_sigv4(
            "PUT",
            &uri,
            "",
            &host,
            &self.cfg.region,
            &self.cfg.access_key,
            &self.cfg.secret_key,
            &amz_date,
            payload_hash,
        );
        let content_type = if key.to_ascii_lowercase().ends_with(".flv") {
            "video/x-flv"
        } else {
            "video/mp4"
        };
        let res = self
            .stream_http
            .put(url)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash)
            .header("authorization", auth)
            .header("content-type", content_type)
            .timeout(Duration::from_secs(900))
            .header("content-length", size)
            .body(reqwest::Body::wrap_stream(
                tokio_util::io::ReaderStream::with_capacity(file, 256 * 1024),
            ))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if res.status().is_success() {
            self.verify_size(key, size).await
        } else {
            Err(format!("S3 PUT 失败: HTTP {}", res.status().as_u16()))
        }
    }

    async fn get_object(
        &self,
        key: &str,
        range: Option<&str>,
    ) -> Result<reqwest::Response, String> {
        let (url, uri, host) = self.build_target(key)?;
        let amz_date = amz_timestamp(now_epoch());
        let (auth, payload_hash) = sign_sigv4(
            "GET",
            &uri,
            "",
            &host,
            &self.cfg.region,
            &self.cfg.access_key,
            &self.cfg.secret_key,
            &amz_date,
            sha256_hex(b""),
        );
        // Playback can last hours. Reuse pooled streaming client with connect + read-idle timeouts only.
        let mut req = self
            .stream_http
            .get(url)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash)
            .header("authorization", auth);
        if let Some(r) = range {
            req = req.header("range", r);
        }
        let res = req.send().await.map_err(|e| e.to_string())?;
        let status = res.status().as_u16();
        if status != 200 && status != 206 {
            return Err(format!("S3 GET 失败: HTTP {status}"));
        }
        Ok(res)
    }

    async fn delete_object(&self, key: &str) -> Result<(), String> {
        let (url, uri, host) = self.build_target(key)?;
        let amz_date = amz_timestamp(now_epoch());
        let (auth, payload_hash) = sign_sigv4(
            "DELETE",
            &uri,
            "",
            &host,
            &self.cfg.region,
            &self.cfg.access_key,
            &self.cfg.secret_key,
            &amz_date,
            sha256_hex(b""),
        );
        let res = self
            .http
            .delete(url)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash)
            .header("authorization", auth)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = res.status().as_u16();
        if status == 200 || status == 204 || status == 404 {
            Ok(())
        } else {
            Err(format!("S3 DELETE 失败: HTTP {status}"))
        }
    }
}

fn mask_secret(s: &str) -> String {
    if s.is_empty() {
        String::new()
    } else if s.len() <= 6 || !s.is_ascii() {
        "****".into()
    } else {
        format!("{}****{}", &s[..3], &s[s.len() - 3..])
    }
}

pub async fn enqueue_record(
    tx: &mut wvp_storage::DbTx<'_>,
    record_id: &str,
    channel_id: &str,
    file_name: &str,
) -> Result<bool, Code> {
    let target: Option<String> = query_scalar(
        "SELECT r.target FROM s3_routes r JOIN channels c ON c.channel_id=?
        WHERE (r.scope='channel' AND r.selector=c.channel_id) OR (r.scope='device' AND r.selector=c.device_id)
        OR (r.scope='group' AND r.selector=c.business_group) OR r.scope='global'
        ORDER BY CASE r.scope WHEN 'channel' THEN 1 WHEN 'device' THEN 2 WHEN 'group' THEN 3 ELSE 4 END LIMIT 1",
    )
    .bind(channel_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal)?;
    let id = target.as_deref().unwrap_or("default");
    let prefix: Option<String> = query_scalar(
        "SELECT prefix FROM s3_targets WHERE id=? AND enabled=1 AND auto_upload_local=1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal)?;
    let Some(prefix) = prefix else {
        return Ok(false);
    };
    let clean_prefix = prefix.trim().trim_matches('/');
    let name: String = file_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let key = format!("{clean_prefix}/{channel_id}/{record_id}_{name}")
        .trim_start_matches('/')
        .to_owned();
    let updated = query(
        "UPDATE cloud_records SET storage_id=?,object_key=?,archive_status='pending'
        WHERE id=? AND archive_status='local' AND storage_kind='local' AND object_key=''",
    )
    .bind(id)
    .bind(&key)
    .bind(record_id)
    .execute(&mut *tx)
    .await
    .map_err(internal)?;
    if updated.rows_affected() == 0 {
        return Ok(false);
    }
    query("INSERT INTO s3_upload_jobs(record_id,object_key) VALUES(?,?)")
        .bind(record_id)
        .bind(key)
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    Ok(true)
}

struct Job {
    id: String,
    key: String,
    path: String,
    size: i64,
    attempts: i64,
    lease: String,
    target: String,
}

async fn claim(db: &DbPool, target: &str, force: bool, limit: i64) -> Result<Vec<Job>, Code> {
    let now = now_epoch();
    let rows = query(
        "SELECT j.record_id,j.object_key,j.attempts,r.file_path,r.file_size FROM s3_upload_jobs j
        JOIN cloud_records r ON r.id=j.record_id WHERE r.storage_id=?
        AND ((j.status IN ('pending','failed') AND (?=1 OR (j.attempts<? AND j.next_retry_at<=?)))
        OR (j.status='uploading' AND j.next_retry_at<=?)) ORDER BY j.attempts,j.updated,j.record_id LIMIT ?",
    )
    .bind(target)
    .bind(i64::from(force))
    .bind(MAX_UPLOAD_ATTEMPTS)
    .bind(now)
    .bind(now)
    .bind(limit)
    .fetch_all(db)
    .await
    .map_err(internal)?;
    let mut jobs = Vec::new();
    for row in rows {
        let id: String = row.get("record_id");
        let lease = format!("{:032x}", rand::random::<u128>());
        let attempts: i64 = row.get("attempts");
        let result = query(
            "UPDATE s3_upload_jobs SET status='uploading',lease=?,next_retry_at=?,updated=CURRENT_TIMESTAMP
            WHERE record_id=? AND attempts=? AND (status IN ('pending','failed') OR (status='uploading' AND next_retry_at<=?))",
        )
        .bind(&lease)
        .bind(now + 1200)
        .bind(&id)
        .bind(attempts)
        .bind(now)
        .execute(db)
        .await
        .map_err(internal)?;
        if result.rows_affected() == 1 {
            jobs.push(Job {
                id,
                key: row.get("object_key"),
                size: row.get("file_size"),
                path: row.get("file_path"),
                attempts,
                lease,
                target: target.to_owned(),
            });
        }
    }
    Ok(jobs)
}

async fn finish(db: &DbPool, job: &Job, result: Result<(), String>) -> Result<bool, Code> {
    let mut tx = db.begin().await.map_err(internal)?;
    let ok = result.is_ok();
    let attempts = job.attempts + 1;
    let retry = if ok {
        0
    } else {
        let backoff = (15i64.saturating_mul(1i64 << attempts.saturating_sub(1).min(8))).min(1800);
        now_epoch() + backoff
    };
    let saved = query(
        "UPDATE s3_upload_jobs SET status=?,attempts=?,lease='',next_retry_at=?,last_error=?,updated=CURRENT_TIMESTAMP
        WHERE record_id=? AND lease=? AND status='uploading'",
    )
    .bind(if ok { "completed" } else { "failed" })
    .bind(attempts)
    .bind(retry)
    .bind(
        result
            .err()
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect::<String>(),
    )
    .bind(&job.id)
    .bind(&job.lease)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    if saved.rows_affected() != 1 {
        return Err(Code::CONFLICT);
    }
    let record = query(
        "UPDATE cloud_records SET storage_kind=?,archive_status=?,local_copy=? WHERE id=? AND storage_id=? AND object_key=?",
    )
    .bind(if ok { "s3" } else { "local" })
    .bind(if ok { "archived" } else { "failed" })
    .bind(i64::from(ok))
    .bind(&job.id)
    .bind(&job.target)
    .bind(&job.key)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    if record.rows_affected() != 1 {
        return Err(Code::CONFLICT);
    }
    tx.commit().await.map_err(internal)?;
    Ok(ok)
}

async fn upload_local(
    db: &DbPool,
    root: &FsPath,
    client: &S3Client,
    job: Job,
) -> Result<bool, Code> {
    let prefix = std::env::var("WVP_ZLM_RECORD_PREFIX").ok();
    let path = crate::cloud_record::resolve_record_path(root, &job.path, prefix.as_deref());
    let result = match path.as_ref() {
        Some(p) => client.put_object(&job.key, p, job.size).await,
        None => Err("无法定位本地录像，请检查挂载路径".into()),
    };
    let ok = finish(db, &job, result).await?;
    if ok
        && client.cfg.delete_local_after_upload
        && let Some(file) = path
    {
        let mut tx = db.begin().await.map_err(internal)?;
        let copy = query("UPDATE cloud_records SET local_copy=0,file_path='' WHERE id=? AND storage_kind='s3' AND local_copy=1 AND file_path=?")
            .bind(&job.id).bind(&job.path).execute(&mut tx).await.map_err(internal)?;
        if copy.rows_affected() == 1 {
            match tokio::fs::remove_file(file).await {
                Ok(()) => tx.commit().await.map_err(internal)?,
                Err(e) => {
                    tracing::warn!(record = %job.id, error = %e, "local archive copy retained")
                }
            }
        }
    }
    Ok(ok)
}

fn target_lock(target: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<StdMutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    let mut map = LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.entry(target.to_owned())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn should_run_remote_expiry(target: &str, force: bool, now: i64) -> bool {
    static LAST_RUN: OnceLock<StdMutex<HashMap<String, i64>>> = OnceLock::new();
    let mut map = LAST_RUN
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !force
        && map
            .get(target)
            .is_some_and(|prev| now.saturating_sub(*prev) < REMOTE_EXPIRY_INTERVAL_SECS)
    {
        return false;
    }
    map.insert(target.to_owned(), now);
    true
}

pub(crate) async fn finish_remote_expiry(
    db: &DbPool,
    id: &str,
    target: &str,
    key: &str,
) -> Result<u64, Code> {
    let mut tx = db.begin().await.map_err(internal)?;
    let retained = query("UPDATE cloud_records SET storage_kind='local',archive_status='local',object_key='',storage_id='default',local_copy=0
        WHERE id=? AND storage_id=? AND object_key=? AND storage_kind='s3' AND local_copy=1")
        .bind(id).bind(target).bind(key).execute(&mut tx).await.map_err(internal)?.rows_affected();
    let affected = if retained == 1 {
        query("DELETE FROM s3_upload_jobs WHERE record_id=?")
            .bind(id)
            .execute(&mut tx)
            .await
            .map_err(internal)?;
        retained
    } else {
        query("DELETE FROM cloud_records WHERE id=? AND storage_id=? AND object_key=? AND storage_kind='s3' AND local_copy=0")
            .bind(id).bind(target).bind(key).execute(&mut tx).await.map_err(internal)?.rows_affected()
    };
    tx.commit().await.map_err(internal)?;
    Ok(affected)
}

async fn has_claimable_jobs(db: &DbPool, target: &str, force: bool) -> Result<bool, Code> {
    let now = now_epoch();
    query_scalar(
        "SELECT EXISTS(SELECT 1 FROM s3_upload_jobs j
        JOIN cloud_records r ON r.id=j.record_id WHERE r.storage_id=?
        AND ((j.status IN ('pending','failed') AND (?=1 OR (j.attempts<? AND j.next_retry_at<=?)))
        OR (j.status='uploading' AND j.next_retry_at<=?)))",
    )
    .bind(target)
    .bind(i64::from(force))
    .bind(MAX_UPLOAD_ATTEMPTS)
    .bind(now)
    .bind(now)
    .fetch_one(db)
    .await
    .map_err(internal)
}

async fn sync_target(
    db: &DbPool,
    root: &FsPath,
    target: &str,
    force: bool,
) -> Result<(u64, u64, u64), Code> {
    let lock = target_lock(target);
    let _guard = lock.lock().await;
    let cfg = load_config(db, target).await?;
    if !cfg.enabled {
        return Ok((0, 0, 0));
    }
    let days = cfg.remote_retention_days;
    let client = S3Client::from_config(cfg).map_err(|_| Code::SERVICE_UNAVAILABLE)?;
    let (mut uploaded, mut failed, mut deleted) = (0u64, 0u64, 0u64);
    // Avoid blocking idle or ZLM-direct targets on global upload permits so remote expiry still runs.
    if has_claimable_jobs(db, target, force).await? {
        let mut workers = tokio::task::JoinSet::new();
        // Reserve capacity before claiming jobs so queued uploads cannot outlive their lease.
        static UPLOADS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(32);
        let mut permits = vec![UPLOADS.acquire().await.expect("static semaphore")];
        while permits.len() < 4 {
            let Ok(permit) = UPLOADS.try_acquire() else {
                break;
            };
            permits.push(permit);
        }
        let jobs = claim(db, target, force, permits.len() as i64).await?;
        for (job, permit) in jobs.into_iter().zip(permits) {
            let (db, root, client) = (db.clone(), root.to_owned(), client.clone());
            workers.spawn(async move {
                let _permit = permit;
                upload_local(&db, &root, &client, job).await
            });
        }
        while let Some(result) = workers.join_next().await {
            if matches!(result, Ok(Ok(true))) {
                uploaded += 1;
            } else {
                failed += 1;
            }
        }
    }
    let now = now_epoch();
    if days > 0 && should_run_remote_expiry(target, force, now) {
        let cutoff = now - days * 86400;
        let expired = query(EXPIRED_RECORDS_SQL)
            .bind(target)
            .bind(cutoff)
            .bind(cutoff)
            .fetch_all(db)
            .await
            .map_err(internal)?;
        let mut iter = expired.into_iter().map(|row| {
            (
                row.get::<String, _>("id"),
                row.get::<String, _>("object_key"),
            )
        });
        let mut del_workers = tokio::task::JoinSet::new();
        loop {
            while del_workers.len() < 8 {
                let Some((id, key)) = iter.next() else {
                    break;
                };
                let (client, db, target_id) = (client.clone(), db.clone(), target.to_owned());
                del_workers.spawn(async move {
                    if client.delete_object(&key).await.is_err() {
                        return Ok::<Option<u64>, Code>(None);
                    }
                    let affected = finish_remote_expiry(&db, &id, &target_id, &key).await?;
                    Ok(Some(affected))
                });
            }
            match del_workers.join_next().await {
                None => break,
                Some(Ok(Ok(Some(n)))) => deleted += n,
                _ => failed += 1,
            }
        }
        if deleted > 0 {
            audit::record(
                db,
                "system",
                "record.s3.cleanup",
                target,
                &format!("remote_deleted={deleted}"),
            )
            .await;
        }
    }
    Ok((uploaded, failed, deleted))
}

/// One loop per enabled target. A slow store never holds the next round for other targets.
pub async fn run_archive_workers(db: DbPool, root: std::path::PathBuf) {
    run_archive_workers_with_poll(db, root, Duration::from_secs(5)).await;
}

pub(crate) async fn run_archive_workers_with_poll(
    db: DbPool,
    root: std::path::PathBuf,
    poll: Duration,
) {
    let mut workers = HashMap::<String, tokio::task::JoinHandle<()>>::new();
    loop {
        workers.retain(|_, worker| !worker.is_finished());
        match query_scalar::<String>("SELECT id FROM s3_targets WHERE enabled=1")
            .fetch_all(&db)
            .await
        {
            Ok(ids) => {
                for id in ids {
                    workers.entry(id.clone()).or_insert_with(|| {
                        let (db, root) = (db.clone(), root.clone());
                        tokio::spawn(async move {
                            let mut consecutive_errors = 0u32;
                            loop {
                                let delay = match sync_target(&db, &root, &id, false).await {
                                    Ok((up, _, _)) => {
                                        consecutive_errors = 0;
                                        if up >= 4 {
                                            Duration::from_secs(1).min(poll)
                                        } else {
                                            poll
                                        }
                                    }
                                    Err(code) => {
                                        let secs = 15u64
                                            .saturating_mul(1u64 << consecutive_errors.min(3))
                                            .min(120);
                                        consecutive_errors = consecutive_errors.saturating_add(1);
                                        tracing::warn!(%id, %code, backoff_secs = secs, "archive worker failed");
                                        Duration::from_secs(secs)
                                    }
                                };
                                tokio::time::sleep(delay).await;
                                if !matches!(load_config(&db,&id).await,Ok(cfg) if cfg.enabled) {
                                    break;
                                }
                            }
                        })
                    });
                }
            }
            Err(error) => tracing::warn!(%error, "could not list archive targets"),
        }
        tokio::time::sleep(poll).await;
    }
}

pub async fn sync_queue_and_cleanup(db: &DbPool, root: &FsPath, force: bool) -> Value {
    let Ok(nodes) = query_scalar::<String>("SELECT id FROM s3_targets WHERE enabled=1 ORDER BY id")
        .fetch_all(db)
        .await
    else {
        return json!({"error":"storage_lookup_failed","failed":1});
    };
    let enabled = !nodes.is_empty();
    let mut set = tokio::task::JoinSet::new();
    for id in nodes {
        let (db, root) = (db.clone(), root.to_owned());
        set.spawn(async move {
            let res = sync_target(&db, &root, &id, force).await;
            (id, res)
        });
    }
    let (mut uploaded, mut failed, mut deleted) = (0u64, 0u64, 0u64);
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok((_, Ok((up, err, del)))) => {
                uploaded += up;
                failed += err;
                deleted += del;
            }
            Ok((id, Err(code))) => {
                failed += 1;
                tracing::warn!(id, %code, "archive sync failed");
            }
            Err(err) => {
                failed += 1;
                tracing::warn!(%err, "archive sync worker panicked");
            }
        }
    }
    json!({"enabled":enabled,"uploaded":uploaded,"failed":failed,"remote_deleted":deleted})
}

pub async fn playback(
    db: &DbPool,
    target: &str,
    key: &str,
    range: Option<&str>,
    download_name: Option<&str>,
) -> Result<Result<reqwest::Response, String>, Code> {
    let cfg = load_config(db, target).await?;
    let client = S3Client::from_config(cfg).map_err(|_| Code::SERVICE_UNAVAILABLE)?;
    if client.cfg.direct_play {
        return Ok(Err(client
            .presign("GET", key, 900, download_name)
            .map_err(|_| Code::BAD_GATEWAY)?));
    }
    Ok(Ok(client
        .get_object(key, range)
        .await
        .map_err(|_| Code::BAD_GATEWAY)?))
}

// === REST API Handlers ===

fn default_target() -> String {
    "default".into()
}

#[derive(Deserialize)]
pub struct TargetQuery {
    #[serde(default = "default_target")]
    id: String,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub async fn get_config(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<TargetQuery>,
) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "device:add", "*").await?;
    let cfg = load_config(&a.db, &q.id).await?;
    let has_records: bool = query_scalar(
        "SELECT EXISTS(SELECT 1 FROM cloud_records WHERE storage_id=? AND (storage_kind='s3' OR object_key<>''))",
    )
    .bind(&q.id)
    .fetch_one(&a.db)
    .await
    .map_err(internal)?;
    let target_rows = query(
        "SELECT t.id,t.enabled,t.direct_play,t.auto_upload_local,t.endpoint,t.public_endpoint,t.bucket,t.remote_retention_days,
         (SELECT COUNT(*) FROM cloud_records r WHERE r.storage_id=t.id AND (r.storage_kind='s3' OR r.object_key<>'')) AS record_count,
         (SELECT COUNT(*) FROM s3_upload_jobs j JOIN cloud_records r ON r.id=j.record_id WHERE r.storage_id=t.id AND j.status IN ('pending','uploading')) AS pending_jobs,
         (SELECT COUNT(*) FROM s3_upload_jobs j JOIN cloud_records r ON r.id=j.record_id WHERE r.storage_id=t.id AND j.status='failed') AS failed_jobs
         FROM s3_targets t ORDER BY t.id",
    )
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let nodes: Vec<String> = target_rows
        .iter()
        .map(|r| r.get::<String, _>("id"))
        .collect();
    let targets: Vec<Value> = target_rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.get::<String, _>("id"),
                "enabled": r.get::<i64, _>("enabled") != 0,
                "direct_play": r.get::<i64, _>("direct_play") != 0,
                "auto_upload_local": r.get::<i64, _>("auto_upload_local") != 0,
                "endpoint": r.get::<String, _>("endpoint"),
                "public_endpoint": r.get::<String, _>("public_endpoint"),
                "bucket": r.get::<String, _>("bucket"),
                "remote_retention_days": r.get::<i64, _>("remote_retention_days"),
                "record_count": r.get::<i64, _>("record_count"),
                "pending_jobs": r.get::<i64, _>("pending_jobs"),
                "failed_jobs": r.get::<i64, _>("failed_jobs"),
            })
        })
        .collect();
    let routes = query("SELECT scope,selector,target FROM s3_routes ORDER BY scope,selector")
        .fetch_all(&a.db)
        .await
        .map_err(internal)?
        .into_iter()
        .map(|r| {
            json!({
                "scope": r.get::<String, _>("scope"),
                "selector": r.get::<String, _>("selector"),
                "target": r.get::<String, _>("target"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "id": q.id,
        "nodes": nodes,
        "targets": targets,
        "routes": routes,
        "has_records": has_records,
        "direct_play": cfg.direct_play,
        "auto_upload_local": cfg.auto_upload_local,
        "enabled": cfg.enabled,
        "endpoint": cfg.endpoint,
        "public_endpoint": cfg.public_endpoint,
        "region": cfg.region,
        "bucket": cfg.bucket,
        "access_key": cfg.access_key,
        "has_secret": !cfg.secret_key.is_empty(),
        "secret_preview": mask_secret(&cfg.secret_key),
        "prefix": cfg.prefix,
        "path_style": cfg.path_style,
        "allow_plain_http": cfg.allow_plain_http,
        "delete_local_after_upload": cfg.delete_local_after_upload,
        "remote_retention_days": cfg.remote_retention_days,
    })))
}

fn default_region() -> String {
    "us-east-1".into()
}
fn default_prefix() -> String {
    "wvp/".into()
}
fn yes() -> bool {
    true
}
fn default_remote_days() -> i64 {
    30
}

#[derive(Deserialize)]
pub struct SaveS3ConfigInput {
    #[serde(default = "default_target")]
    id: String,
    #[serde(default)]
    direct_play: bool,
    #[serde(default = "yes")]
    auto_upload_local: bool,
    enabled: bool,
    #[serde(default)]
    endpoint: String,
    #[serde(default)]
    public_endpoint: String,
    #[serde(default = "default_region")]
    region: String,
    #[serde(default)]
    bucket: String,
    #[serde(default)]
    access_key: String,
    #[serde(default)]
    secret_key: Option<String>,
    #[serde(default = "default_prefix")]
    prefix: String,
    #[serde(default = "yes")]
    path_style: bool,
    #[serde(default)]
    allow_plain_http: bool,
    #[serde(default)]
    delete_local_after_upload: bool,
    #[serde(default = "default_remote_days")]
    remote_retention_days: i64,
}

pub async fn save_config(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<SaveS3ConfigInput>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    if !valid_id(&p.id) {
        return Err(Code::BAD_REQUEST);
    }
    // Serialize registration across processes, including upgrades with unnormalised aliases.
    // Lock before reading peers so two concurrent saves cannot both pass the check.
    let mut tx = a.db.begin_immediate().await.map_err(internal)?;
    if a.db.is_postgres() {
        query("LOCK TABLE s3_targets IN SHARE ROW EXCLUSIVE MODE")
            .execute(&mut tx)
            .await
            .map_err(internal)?;
    }
    let cur = query("SELECT * FROM s3_targets WHERE id=?")
        .bind(&p.id)
        .fetch_optional(&mut tx)
        .await
        .map_err(internal)?
        .map(config_from_row)
        .unwrap_or_default();
    let endpoint = p.endpoint.trim();
    let public_endpoint = p.public_endpoint.trim();
    let bucket = p.bucket.trim();
    let region = p.region.trim();
    let access_key = p.access_key.trim();
    let endpoint_changed = match (
        normalize_endpoint(&cur.endpoint),
        normalize_endpoint(endpoint),
    ) {
        (Some(a), Some(b)) => a != b,
        _ => cur.endpoint.trim() != endpoint,
    };
    if !cur.endpoint.is_empty()
        && (endpoint_changed || cur.bucket != bucket || cur.path_style != p.path_style)
    {
        let used: bool = query_scalar(
            "SELECT EXISTS(SELECT 1 FROM cloud_records WHERE storage_id=? AND (storage_kind='s3' OR object_key<>''))",
        )
        .bind(&p.id)
        .fetch_one(&mut tx)
        .await
        .map_err(internal)?;
        if used {
            return Err(Code::CONFLICT);
        }
        if p.secret_key.as_deref().is_none_or(|v| v.trim().is_empty()) {
            return Err(Code::BAD_REQUEST);
        }
    }
    let secret = match p.secret_key.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => s.to_owned(),
        _ => cur.secret_key,
    };
    if !(0..=3650).contains(&p.remote_retention_days) {
        return Err(Code::BAD_REQUEST);
    }
    if !public_endpoint.is_empty() && !validate_endpoint(public_endpoint, p.allow_plain_http) {
        return Err(Code::BAD_REQUEST);
    }
    if (p.enabled || !endpoint.is_empty())
        && (!validate_endpoint(endpoint, p.allow_plain_http)
            || !bucket
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
            || matches!(bucket, "." | "..")
            || p.prefix.split('/').any(|v| matches!(v, "." | ".."))
            || bucket.is_empty()
            || region.is_empty()
            || access_key.is_empty()
            || secret.is_empty())
    {
        return Err(Code::BAD_REQUEST);
    }
    if p.enabled {
        let aliases = [
            normalize_endpoint(endpoint),
            normalize_endpoint(public_endpoint),
        ];
        let peers = query("SELECT endpoint,public_endpoint FROM s3_targets WHERE enabled=1 AND bucket=? AND id<>?")
            .bind(bucket).bind(&p.id).fetch_all(&mut tx).await.map_err(internal)?;
        for peer in peers {
            for field in ["endpoint", "public_endpoint"] {
                if let Some(alias) = normalize_endpoint(&peer.get::<String, _>(field))
                    && aliases.contains(&Some(alias))
                {
                    return Err(Code::CONFLICT);
                }
            }
        }
    }
    query(
        "INSERT INTO s3_targets(id,direct_play,auto_upload_local,enabled,endpoint,public_endpoint,region,bucket,access_key,secret_key,prefix,path_style,allow_plain_http,delete_local_after_upload,remote_retention_days) \
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) \
         ON CONFLICT(id) DO UPDATE SET \
         direct_play=excluded.direct_play,auto_upload_local=excluded.auto_upload_local,enabled=excluded.enabled,\
         endpoint=excluded.endpoint,public_endpoint=excluded.public_endpoint,region=excluded.region,\
         bucket=excluded.bucket,access_key=excluded.access_key,secret_key=excluded.secret_key,\
         prefix=excluded.prefix,path_style=excluded.path_style,allow_plain_http=excluded.allow_plain_http,\
         delete_local_after_upload=excluded.delete_local_after_upload,remote_retention_days=excluded.remote_retention_days,\
         updated=CURRENT_TIMESTAMP",
    )
    .bind(&p.id)
    .bind(i64::from(p.direct_play))
    .bind(i64::from(p.auto_upload_local))
    .bind(i64::from(p.enabled))
    .bind(endpoint)
    .bind(public_endpoint)
    .bind(region)
    .bind(bucket)
    .bind(access_key)
    .bind(&secret)
    .bind(p.prefix.trim())
    .bind(i64::from(p.path_style))
    .bind(i64::from(p.allow_plain_http))
    .bind(i64::from(p.delete_local_after_upload))
    .bind(p.remote_retention_days)
    .execute(&mut tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    audit::record(
        &a.db,
        &actor,
        "record.s3.config",
        &p.id,
        &format!(
            "enabled={} direct_play={} auto_local={} delete_local={}",
            p.enabled, p.direct_play, p.auto_upload_local, p.delete_local_after_upload
        ),
    )
    .await;
    Ok(Code::OK)
}

pub async fn delete_target(
    State(a): State<App>,
    h: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    if !valid_id(&id) {
        return Err(Code::BAD_REQUEST);
    }
    if id == "default" {
        return Err(Code::CONFLICT);
    }
    let mut tx = a.db.begin().await.map_err(internal)?;
    let exists: bool = query_scalar("SELECT EXISTS(SELECT 1 FROM s3_targets WHERE id=?)")
        .bind(&id)
        .fetch_one(&mut tx)
        .await
        .map_err(internal)?;
    if !exists {
        return Err(Code::NOT_FOUND);
    }
    let in_records: bool =
        query_scalar("SELECT EXISTS(SELECT 1 FROM cloud_records WHERE storage_id=?)")
            .bind(&id)
            .fetch_one(&mut tx)
            .await
            .map_err(internal)?;
    let in_routes: bool = query_scalar("SELECT EXISTS(SELECT 1 FROM s3_routes WHERE target=?)")
        .bind(&id)
        .fetch_one(&mut tx)
        .await
        .map_err(internal)?;
    if in_records || in_routes {
        return Err(Code::CONFLICT);
    }
    query("DELETE FROM s3_targets WHERE id=?")
        .bind(&id)
        .execute(&mut tx)
        .await
        .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    audit::record(&a.db, &actor, "record.s3.target.delete", &id, "deleted").await;
    Ok(Code::OK)
}

pub async fn list_jobs(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "device:add", "*").await?;
    let rows = query(
        "SELECT j.record_id,j.object_key,j.status,j.attempts,j.next_retry_at,j.last_error,j.updated,r.file_name,r.file_size,r.storage_id \
         FROM s3_upload_jobs j LEFT JOIN cloud_records r ON r.id=j.record_id ORDER BY j.updated DESC LIMIT 100",
    )
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    Ok(Json(Value::Array(
        rows.into_iter()
            .map(|r| {
                json!({
                    "storage_id": r.get::<Option<String>, _>("storage_id").unwrap_or_default(),
                    "record_id": r.get::<String, _>("record_id"),
                    "object_key": r.get::<String, _>("object_key"),
                    "status": r.get::<String, _>("status"),
                    "attempts": r.get::<i64, _>("attempts"),
                    "next_retry_at": r.get::<i64, _>("next_retry_at"),
                    "last_error": r.get::<String, _>("last_error"),
                    "updated": r.get::<String, _>("updated"),
                    "file_name": r.get::<Option<String>, _>("file_name").unwrap_or_default(),
                    "file_size": r.get::<Option<i64>, _>("file_size").unwrap_or(0),
                })
            })
            .collect(),
    )))
}

#[derive(Deserialize, Default)]
pub struct SyncInput {
    #[serde(default)]
    force: bool,
}

pub async fn sync_now(
    State(a): State<App>,
    h: HeaderMap,
    body: Option<Json<SyncInput>>,
) -> Result<Json<Value>, Code> {
    auth::authorize(&a, &h, "device:add", "*").await?;
    let root = a.cloud_record.record_root().await;
    let force = body.map(|b| b.force).unwrap_or(false);
    Ok(Json(sync_queue_and_cleanup(&a.db, &root, force).await))
}

#[derive(Deserialize)]
pub struct RouteInput {
    scope: String,
    selector: String,
    target: String,
}

pub async fn save_route(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<RouteInput>,
) -> Result<Code, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let selector = p.selector.trim();
    if !matches!(p.scope.as_str(), "global" | "channel" | "device" | "group")
        || selector.is_empty()
        || selector.len() > 128
        || (p.scope == "global" && selector != "*")
    {
        return Err(Code::BAD_REQUEST);
    }
    if p.target.is_empty() {
        query("DELETE FROM s3_routes WHERE scope=? AND selector=?")
            .bind(&p.scope)
            .bind(selector)
            .execute(&a.db)
            .await
            .map_err(internal)?;
    } else {
        if !load_config(&a.db, &p.target).await?.enabled {
            return Err(Code::CONFLICT);
        }
        query(
            "INSERT INTO s3_routes(scope,selector,target) VALUES(?,?,?) ON CONFLICT(scope,selector) DO UPDATE SET target=excluded.target",
        )
        .bind(&p.scope)
        .bind(selector)
        .bind(&p.target)
        .execute(&a.db)
        .await
        .map_err(internal)?;
    }
    audit::record(
        &a.db,
        &actor,
        "record.s3.route",
        selector,
        &format!("scope={} target={}", p.scope, p.target),
    )
    .await;
    Ok(Code::OK)
}

#[derive(Deserialize)]
pub struct HistoryInput {
    channel_id: String,
}

pub async fn backfill(
    State(a): State<App>,
    h: HeaderMap,
    Json(p): Json<HistoryInput>,
) -> Result<Json<Value>, Code> {
    let actor = auth::authorize(&a, &h, "device:add", "*").await?;
    let records = query(
        "SELECT id,file_name FROM cloud_records WHERE channel_id=? AND storage_kind='local' AND archive_status='local' AND object_key='' ORDER BY start_time DESC LIMIT 100",
    )
    .bind(&p.channel_id)
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    let mut count = 0;
    for row in records {
        let mut tx = a.db.begin().await.map_err(internal)?;
        if enqueue_record(
            &mut tx,
            &row.get::<String, _>("id"),
            &p.channel_id,
            &row.get::<String, _>("file_name"),
        )
        .await?
        {
            count += 1;
        }
        tx.commit().await.map_err(internal)?;
    }
    audit::record(
        &a.db,
        &actor,
        "record.s3.backfill",
        &p.channel_id,
        &format!("queued={count}"),
    )
    .await;
    Ok(Json(json!({"queued":count})))
}
