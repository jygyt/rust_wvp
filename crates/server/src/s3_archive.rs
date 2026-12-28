//! S3 / MinIO compatible cloud recording archive: pure-Rust AWS SigV4 signing,
//! exponential-backoff async upload queue, transparent Range proxy serving, and remote lifecycle cleanup.
use crate::{App, Code, audit, auth, internal};
use axum::{Json, extract::State, http::HeaderMap};
use hmac::{Hmac, Mac};
use reqwest::{Client, Url, redirect::Policy};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::{Path as FsPath, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
#[cfg(test)]
use subtle::ConstantTimeEq;
use wvp_storage::DbPool;

type HmacSha256 = Hmac<Sha256>;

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
pub fn sign_sigv4(
    method: &str,
    canonical_uri: &str,
    canonical_query: &str,
    host_header: &str,
    region: &str,
    access_key: &str,
    secret_key: &str,
    amz_date: &str,
    payload: &[u8],
) -> (String, String) {
    let date_stamp = &amz_date[..8];
    let payload_hash = sha256_hex(payload);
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
    let k_date = hmac_sha256(
        format!("AWS4{secret_key}").as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex_lower(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={access_key}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}"
    );
    (authorization, payload_hash)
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
        payload,
    );
    bool::from(expected.as_bytes().ct_eq(actual_auth.as_bytes()))
}

#[derive(Clone)]
struct S3Config {
    enabled: bool,
    endpoint: String,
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
            enabled: false,
            endpoint: String::new(),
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

async fn load_config(db: &DbPool) -> S3Config {
    let Ok(Some(r)) = wvp_storage::db::query(
        "SELECT enabled,endpoint,region,bucket,access_key,secret_key,prefix,path_style,allow_plain_http,delete_local_after_upload,remote_retention_days FROM s3_config WHERE id=1",
    )
    .fetch_optional(db)
    .await
    else {
        return S3Config::default();
    };
    S3Config {
        enabled: r.get::<i64, _>("enabled") != 0,
        endpoint: r.get("endpoint"),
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

struct S3Client {
    cfg: S3Config,
    base: Url,
    http: Client,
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
        let http = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { cfg, base, http })
    }

    fn build_target(&self, object_key: &str) -> Result<(Url, String, String), String> {
        let clean_key = object_key.trim_start_matches('/');
        let mut url = self.base.clone();
        let canonical_uri = if self.cfg.path_style {
            let p = format!("/{}/{}", self.cfg.bucket.trim(), clean_key);
            url.set_path(&p);
            p
        } else {
            let host = self.base.host_str().ok_or("缺少主机名")?;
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

    async fn put_object(&self, key: &str, bytes: Vec<u8>) -> Result<(), String> {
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
            &bytes,
        );
        let res = self
            .http
            .put(url)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash)
            .header("authorization", auth)
            .header("content-type", "video/mp4")
            .body(bytes)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if res.status().is_success() {
            Ok(())
        } else {
            Err(format!("S3 PUT 失败: HTTP {}", res.status().as_u16()))
        }
    }

    async fn get_object(
        &self,
        key: &str,
        range: Option<&str>,
    ) -> Result<(u16, Option<String>, Vec<u8>), String> {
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
            b"",
        );
        let mut req = self
            .http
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
        let content_range = res
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let bytes = res.bytes().await.map_err(|e| e.to_string())?.to_vec();
        Ok((status, content_range, bytes))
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
            b"",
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

fn path_within(root: &FsPath, candidate: &FsPath) -> Option<PathBuf> {
    let root_canon = std::fs::canonicalize(root).ok()?;
    let cand_canon = std::fs::canonicalize(candidate).ok()?;
    cand_canon.starts_with(&root_canon).then_some(cand_canon)
}

fn mask_secret(s: &str) -> String {
    if s.is_empty() {
        String::new()
    } else if s.len() <= 6 {
        "****".into()
    } else {
        format!("{}****{}", &s[..3], &s[s.len() - 3..])
    }
}

pub async fn enqueue_record(db: &DbPool, record_id: &str, channel_id: &str, file_name: &str) {
    let cfg = load_config(db).await;
    if !cfg.enabled {
        return;
    }
    let clean_prefix = cfg.prefix.trim().trim_matches('/');
    let safe_name: String = file_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let key = if clean_prefix.is_empty() {
        format!("{channel_id}/{record_id}_{safe_name}")
    } else {
        format!("{clean_prefix}/{channel_id}/{record_id}_{safe_name}")
    };
    let _ = wvp_storage::db::query(
        "INSERT INTO s3_upload_jobs(record_id,object_key,status,attempts,next_retry_at,last_error) VALUES(?,?,'pending',0,0,'') ON CONFLICT(record_id) DO NOTHING",
    )
    .bind(record_id)
    .bind(&key)
    .execute(db)
    .await;
    let _ = wvp_storage::db::query(
        "UPDATE cloud_records SET object_key=?,archive_status='pending' WHERE id=?",
    )
    .bind(&key)
    .bind(record_id)
    .execute(db)
    .await;
}

pub async fn sync_queue_and_cleanup(db: &DbPool, record_root: &FsPath, force_now: bool) -> Value {
    let cfg = load_config(db).await;
    if !cfg.enabled {
        return json!({"enabled": false, "uploaded": 0, "failed": 0, "remote_deleted": 0});
    }
    let Ok(client) = S3Client::from_config(cfg.clone()) else {
        return json!({"enabled": true, "error": "invalid_s3_config", "uploaded": 0, "failed": 0, "remote_deleted": 0});
    };

    let now = now_epoch();
    let jobs = wvp_storage::db::query(
        "SELECT j.record_id,j.object_key,j.attempts,r.file_path FROM s3_upload_jobs j JOIN cloud_records r ON r.id=j.record_id WHERE j.status IN ('pending','failed') AND j.attempts < 5 AND (?1=1 OR j.next_retry_at <= ?2) ORDER BY j.updated ASC LIMIT 50",
    )
    .bind(i64::from(force_now))
    .bind(now)
    .fetch_all(db)
    .await
    .unwrap_or_default();

    let mut uploaded = 0u64;
    let mut failed = 0u64;

    for row in jobs {
        let record_id: String = row.get("record_id");
        let object_key: String = row.get("object_key");
        let attempts: i64 = row.get("attempts");
        let file_path: String = row.get("file_path");

        let safe = crate::cloud_record::resolve_record_path(record_root, &file_path, None)
            .or_else(|| path_within(record_root, FsPath::new(&file_path)));
        let bytes = match safe {
            Some(ref p) => tokio::fs::read(p).await.map_err(|e| e.to_string()),
            None => Err("本地录像文件不存在或超出允许目录".into()),
        };

        let result = match bytes {
            Ok(data) => client.put_object(&object_key, data).await,
            Err(e) => Err(e),
        };

        match result {
            Ok(()) => {
                uploaded += 1;
                let _ = wvp_storage::db::query(
                    "UPDATE s3_upload_jobs SET status='completed',attempts=?,last_error='',updated=CURRENT_TIMESTAMP WHERE record_id=?",
                )
                .bind(attempts + 1)
                .bind(&record_id)
                .execute(db)
                .await;
                let _ = wvp_storage::db::query(
                    "UPDATE cloud_records SET storage_kind='s3',object_key=?,archive_status='archived' WHERE id=?",
                )
                .bind(&object_key)
                .bind(&record_id)
                .execute(db)
                .await;
                if cfg.delete_local_after_upload
                    && let Some(ref p) = safe
                {
                    let _ = tokio::fs::remove_file(p).await;
                }
            }
            Err(err_msg) => {
                failed += 1;
                let next_attempts = attempts + 1;
                let backoff_secs = 5i64 * (1i64 << next_attempts.min(6));
                let _ = wvp_storage::db::query(
                    "UPDATE s3_upload_jobs SET status='failed',attempts=?,next_retry_at=?,last_error=?,updated=CURRENT_TIMESTAMP WHERE record_id=?",
                )
                .bind(next_attempts)
                .bind(now + backoff_secs)
                .bind(err_msg.chars().take(200).collect::<String>())
                .bind(&record_id)
                .execute(db)
                .await;
                let _ = wvp_storage::db::query(
                    "UPDATE cloud_records SET archive_status='failed' WHERE id=?",
                )
                .bind(&record_id)
                .execute(db)
                .await;
            }
        }
    }

    // Remote S3 retention cleanup.
    let mut remote_deleted = 0u64;
    if cfg.remote_retention_days > 0 {
        let cutoff = now.saturating_sub(cfg.remote_retention_days * 86_400);
        let expired = wvp_storage::db::query(
            "SELECT id,object_key FROM cloud_records WHERE storage_kind='s3' AND object_key<>'' AND (start_time + duration) < ? LIMIT 100",
        )
        .bind(cutoff)
        .fetch_all(db)
        .await
        .unwrap_or_default();
        for r in expired {
            let id: String = r.get("id");
            let key: String = r.get("object_key");
            if client.delete_object(&key).await.is_ok()
                && wvp_storage::db::query("DELETE FROM cloud_records WHERE id=?")
                    .bind(&id)
                    .execute(db)
                    .await
                    .is_ok_and(|res| res.rows_affected() > 0)
            {
                remote_deleted += 1;
            }
        }
        if remote_deleted > 0 {
            audit::record(
                db,
                "system",
                "record.s3.cleanup",
                "cloud_records",
                &format!("remote_deleted={remote_deleted}"),
            )
            .await;
        }
    }

    json!({
        "enabled": true,
        "uploaded": uploaded,
        "failed": failed,
        "remote_deleted": remote_deleted,
    })
}

pub async fn proxy_get_object(
    db: &DbPool,
    object_key: &str,
    range: Option<&str>,
) -> Result<(u16, Option<String>, Vec<u8>), Code> {
    let cfg = load_config(db).await;
    if !cfg.enabled || object_key.is_empty() {
        return Err(Code::NOT_FOUND);
    }
    let client = S3Client::from_config(cfg).map_err(|_| Code::SERVICE_UNAVAILABLE)?;
    client
        .get_object(object_key, range)
        .await
        .map_err(|_| Code::BAD_GATEWAY)
}

// === REST API Handlers ===

pub async fn get_config(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let cfg = load_config(&a.db).await;
    Ok(Json(json!({
        "enabled": cfg.enabled,
        "endpoint": cfg.endpoint,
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
    enabled: bool,
    #[serde(default)]
    endpoint: String,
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
    let cur = load_config(&a.db).await;
    let secret = match p.secret_key.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => s.to_owned(),
        _ => cur.secret_key,
    };
    let endpoint = p.endpoint.trim();
    let bucket = p.bucket.trim();
    let region = p.region.trim();
    let access_key = p.access_key.trim();
    if !(0..=3650).contains(&p.remote_retention_days) {
        return Err(Code::BAD_REQUEST);
    }
    if p.enabled {
        let Ok(u) = Url::parse(endpoint) else {
            return Err(Code::BAD_REQUEST);
        };
        let ok_scheme = u.scheme() == "https" || (u.scheme() == "http" && p.allow_plain_http);
        if !ok_scheme
            || u.host_str().is_none()
            || bucket.is_empty()
            || region.is_empty()
            || access_key.is_empty()
            || secret.is_empty()
        {
            return Err(Code::BAD_REQUEST);
        }
    }
    wvp_storage::db::query(
        "INSERT INTO s3_config(id,enabled,endpoint,region,bucket,access_key,secret_key,prefix,path_style,allow_plain_http,delete_local_after_upload,remote_retention_days) VALUES(1,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET enabled=excluded.enabled,endpoint=excluded.endpoint,region=excluded.region,bucket=excluded.bucket,access_key=excluded.access_key,secret_key=excluded.secret_key,prefix=excluded.prefix,path_style=excluded.path_style,allow_plain_http=excluded.allow_plain_http,delete_local_after_upload=excluded.delete_local_after_upload,remote_retention_days=excluded.remote_retention_days,updated=CURRENT_TIMESTAMP",
    )
    .bind(i64::from(p.enabled))
    .bind(endpoint)
    .bind(region)
    .bind(bucket)
    .bind(access_key)
    .bind(&secret)
    .bind(p.prefix.trim())
    .bind(i64::from(p.path_style))
    .bind(i64::from(p.allow_plain_http))
    .bind(i64::from(p.delete_local_after_upload))
    .bind(p.remote_retention_days)
    .execute(&a.db)
    .await
    .map_err(internal)?;
    audit::record(
        &a.db,
        &actor,
        "record.s3.config",
        bucket,
        &format!(
            "enabled={} delete_local={}",
            p.enabled, p.delete_local_after_upload
        ),
    )
    .await;
    Ok(Code::OK)
}

pub async fn list_jobs(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>, Code> {
    auth::has_any_role_with_action(&a, &h, "device:list").await?;
    let rows = wvp_storage::db::query(
        "SELECT j.record_id,j.object_key,j.status,j.attempts,j.next_retry_at,j.last_error,j.updated,r.file_name,r.file_size FROM s3_upload_jobs j LEFT JOIN cloud_records r ON r.id=j.record_id ORDER BY j.updated DESC LIMIT 100",
    )
    .fetch_all(&a.db)
    .await
    .map_err(internal)?;
    Ok(Json(Value::Array(
        rows.into_iter()
            .map(|r| {
                json!({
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
