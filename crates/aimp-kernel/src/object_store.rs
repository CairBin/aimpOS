use aimp_model::{StorageBackendKind, StorageSection};
use async_trait::async_trait;
use chrono::Utc;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use thiserror::Error;
use tracing::warn;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum ObjectStoreError {
    #[error("invalid object key: {0}")]
    InvalidKey(String),
    #[error("storage config error: {0}")]
    Config(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("remote object storage returned HTTP {status}: {body}")]
    RemoteStatus { status: u16, body: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredObjectInfo {
    pub key: String,
    pub uri: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageProbeReport {
    pub ok: bool,
    pub backend: String,
    pub latency_ms: u64,
    pub probe_uri: Option<String>,
    pub detail: String,
}

/// Pluggable Data-Plane Object Storage abstraction (Local FS or Cloud OSS / S3 / MinIO / R2).
/// Keeps SQLite control-plane state lean by offloading heavy deliverables and artifacts.
#[async_trait]
pub trait ObjectStore: Send + Sync {
    fn backend_label(&self) -> String;
    fn uri_for(&self, key: &str) -> String;
    fn public_url_for(&self, key: &str) -> Option<String>;
    fn key_from_uri(&self, uri: &str) -> Option<String>;

    async fn put_object(
        &self,
        key: &str,
        bytes: &[u8],
        content_type: &str,
    ) -> Result<String, ObjectStoreError>;

    async fn get_object(&self, key: &str) -> Result<Vec<u8>, ObjectStoreError>;

    async fn delete_object(&self, key: &str) -> Result<(), ObjectStoreError>;

    /// Lists stored objects under the relative logical prefix (pass `""` to list all managed objects).
    async fn list_objects(&self, prefix: &str) -> Result<Vec<StoredObjectInfo>, ObjectStoreError>;
}

fn validate_key(key: &str) -> Result<String, ObjectStoreError> {
    let trimmed = key.trim().trim_start_matches('/');
    if trimmed.is_empty() || trimmed.contains("..") || trimmed.contains('\\') {
        return Err(ObjectStoreError::InvalidKey(key.to_string()));
    }
    Ok(trimmed.to_string())
}

/// Default zero-config local filesystem object store (stores blobs under `deliverables/`).
#[derive(Debug, Clone)]
pub struct LocalObjectStore {
    root: PathBuf,
}

impl LocalObjectStore {
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self {
            root: root.as_ref().to_path_buf(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

#[async_trait]
impl ObjectStore for LocalObjectStore {
    fn backend_label(&self) -> String {
        format!("local:{}", self.root.display())
    }

    fn uri_for(&self, key: &str) -> String {
        format!("local://{}", key.trim_start_matches('/'))
    }

    fn public_url_for(&self, _key: &str) -> Option<String> {
        None
    }

    fn key_from_uri(&self, uri: &str) -> Option<String> {
        uri.strip_prefix("local://").map(ToString::to_string)
    }

    async fn put_object(
        &self,
        key: &str,
        bytes: &[u8],
        _content_type: &str,
    ) -> Result<String, ObjectStoreError> {
        let clean = validate_key(key)?;
        let path = self.root.join(&clean);
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(&path, bytes).await?;
        Ok(self.uri_for(&clean))
    }

    async fn get_object(&self, key: &str) -> Result<Vec<u8>, ObjectStoreError> {
        let clean = validate_key(key)?;
        let path = self.root.join(&clean);
        Ok(tokio::fs::read(&path).await?)
    }

    async fn delete_object(&self, key: &str) -> Result<(), ObjectStoreError> {
        let clean = validate_key(key)?;
        let path = self.root.join(&clean);
        match tokio::fs::remove_file(&path).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    async fn list_objects(&self, prefix: &str) -> Result<Vec<StoredObjectInfo>, ObjectStoreError> {
        let root = self.root.clone();
        let norm_prefix = prefix.trim().trim_start_matches('/').replace('\\', "/");
        let objects = tokio::task::spawn_blocking(
            move || -> Result<Vec<StoredObjectInfo>, ObjectStoreError> {
                let mut out = Vec::new();
                if !root.try_exists()? {
                    return Ok(out);
                }
                let mut stack = vec![root.clone()];
                while let Some(dir) = stack.pop() {
                    for entry in std::fs::read_dir(&dir)? {
                        let path = entry?.path();
                        let meta = std::fs::symlink_metadata(&path)?;
                        if meta.file_type().is_symlink() {
                            continue;
                        }
                        if meta.is_dir() {
                            stack.push(path);
                            continue;
                        }
                        if !meta.is_file() {
                            continue;
                        }
                        let rel = path.strip_prefix(&root).map_err(|_| {
                            ObjectStoreError::InvalidKey("path outside storage root".into())
                        })?;
                        let key = rel
                            .to_str()
                            .ok_or_else(|| {
                                ObjectStoreError::InvalidKey("non-UTF8 path in storage root".into())
                            })?
                            .replace(std::path::MAIN_SEPARATOR, "/");
                        if !norm_prefix.is_empty() && !key.starts_with(&norm_prefix) {
                            continue;
                        }
                        out.push(StoredObjectInfo {
                            uri: format!("local://{key}"),
                            key,
                            size_bytes: meta.len(),
                        });
                    }
                }
                out.sort_by(|a, b| a.key.cmp(&b.key));
                Ok(out)
            },
        )
        .await
        .map_err(|e| ObjectStoreError::Io(std::io::Error::other(e.to_string())))??;
        Ok(objects)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigScheme {
    /// Alibaba Cloud OSS Signature Version 4 (`OSS4-HMAC-SHA256`).
    OssV4,
    /// AWS S3 / MinIO / Cloudflare R2 / Tencent COS Signature Version 4 (`AWS4-HMAC-SHA256`).
    S3V4,
}

#[derive(Debug, Clone)]
pub struct OssConfig {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub prefix: String,
    pub access_key_id: String,
    pub access_key_secret: String,
    pub scheme: SigScheme,
    pub path_style: bool,
    pub public_base_url: Option<String>,
}

/// Pure-Rust Object Storage client supporting Aliyun OSS (OSS4-HMAC-SHA256) and
/// S3-compatible buckets (AWS S3, MinIO, Cloudflare R2, Tencent COS via AWS4-HMAC-SHA256).
#[derive(Clone)]
pub struct OssObjectStore {
    cfg: OssConfig,
    client: reqwest::Client,
}

impl OssObjectStore {
    pub fn new(cfg: OssConfig) -> Result<Self, ObjectStoreError> {
        if cfg.endpoint.trim().is_empty() {
            return Err(ObjectStoreError::Config("storage.endpoint is required".into()));
        }
        if cfg.bucket.trim().is_empty() {
            return Err(ObjectStoreError::Config("storage.bucket is required".into()));
        }
        if cfg.access_key_id.trim().is_empty() || cfg.access_key_secret.trim().is_empty() {
            return Err(ObjectStoreError::Config(
                "OSS access_key_id and access_key_secret are required".into(),
            ));
        }
        Ok(Self {
            cfg,
            client: reqwest::Client::new(),
        })
    }

    fn full_object_key(&self, key: &str) -> String {
        let clean = key.trim_start_matches('/');
        let prefix = self.cfg.prefix.trim().trim_matches('/');
        if prefix.is_empty() {
            clean.to_string()
        } else {
            format!("{prefix}/{clean}")
        }
    }

    fn split_endpoint(&self) -> (&str, &str) {
        let ep = self.cfg.endpoint.trim().trim_end_matches('/');
        if let Some(rest) = ep.strip_prefix("https://") {
            ("https", rest)
        } else if let Some(rest) = ep.strip_prefix("http://") {
            ("http", rest)
        } else {
            ("https", ep)
        }
    }

    fn request_target(&self, full_key: &str) -> (String, String, String) {
        let (proto, host_port) = self.split_endpoint();
        let encoded_key = percent_encode_path(full_key);
        if self.cfg.path_style {
            let host = host_port.to_string();
            let req_path = format!("/{}/{encoded_key}", self.cfg.bucket);
            let url = format!("{proto}://{host}{req_path}");
            (url, host, req_path)
        } else {
            let host = format!("{}.{host_port}", self.cfg.bucket);
            let req_path = format!("/{encoded_key}");
            let url = format!("{proto}://{host}{req_path}");
            (url, host, req_path)
        }
    }

    async fn signed_bucket_query(
        &self,
        query_params: &[(&str, String)],
    ) -> Result<String, ObjectStoreError> {
        let (proto, host_port) = self.split_endpoint();
        let (host, req_path, canonical_uri) = if self.cfg.path_style {
            let host = host_port.to_string();
            let req_path = format!("/{}", self.cfg.bucket);
            let canonical_uri = match self.cfg.scheme {
                SigScheme::OssV4 => format!("/{}/", self.cfg.bucket),
                SigScheme::S3V4 => req_path.clone(),
            };
            (host, req_path, canonical_uri)
        } else {
            let host = format!("{}.{host_port}", self.cfg.bucket);
            let req_path = "/".to_string();
            let canonical_uri = match self.cfg.scheme {
                SigScheme::OssV4 => format!("/{}/", self.cfg.bucket),
                SigScheme::S3V4 => "/".to_string(),
            };
            (host, req_path, canonical_uri)
        };

        let mut sorted: Vec<(String, String)> = query_params
            .iter()
            .map(|(k, v)| (percent_encode_component(k), percent_encode_component(v)))
            .collect();
        sorted.sort();
        let canonical_query = sorted
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");

        let url = if canonical_query.is_empty() {
            format!("{proto}://{host}{req_path}")
        } else {
            format!("{proto}://{host}{req_path}?{canonical_query}")
        };

        let now = Utc::now();
        let date_stamp = now.format("%Y%m%d").to_string();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let payload_hash = sha256_hex(b"");

        let (date_hdr, hash_hdr, auth_header) = match self.cfg.scheme {
            SigScheme::OssV4 => {
                let canonical_headers = format!(
                    "host:{host}\nx-oss-content-sha256:{payload_hash}\nx-oss-date:{amz_date}\n"
                );
                let additional_headers = "host";
                let canonical_request = format!(
                    "GET\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{additional_headers}\n{payload_hash}"
                );
                let scope = format!("{date_stamp}/{}/oss/aliyun_v4_request", self.cfg.region);
                let string_to_sign = format!(
                    "OSS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
                    sha256_hex(canonical_request.as_bytes())
                );
                let k_date = hmac_sha256(
                    format!("aliyun_v4{}", self.cfg.access_key_secret).as_bytes(),
                    date_stamp.as_bytes(),
                );
                let k_region = hmac_sha256(&k_date, self.cfg.region.as_bytes());
                let k_service = hmac_sha256(&k_region, b"oss");
                let k_signing = hmac_sha256(&k_service, b"aliyun_v4_request");
                let signature = hex_encode(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));
                let auth = format!(
                    "OSS4-HMAC-SHA256 Credential={}/{},AdditionalHeaders={},Signature={}",
                    self.cfg.access_key_id, scope, additional_headers, signature
                );
                ("x-oss-date", "x-oss-content-sha256", auth)
            }
            SigScheme::S3V4 => {
                let canonical_headers = format!(
                    "host:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n"
                );
                let signed_headers = "host;x-amz-content-sha256;x-amz-date";
                let canonical_request = format!(
                    "GET\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
                );
                let scope = format!("{date_stamp}/{}/s3/aws4_request", self.cfg.region);
                let string_to_sign = format!(
                    "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
                    sha256_hex(canonical_request.as_bytes())
                );
                let k_date = hmac_sha256(
                    format!("AWS4{}", self.cfg.access_key_secret).as_bytes(),
                    date_stamp.as_bytes(),
                );
                let k_region = hmac_sha256(&k_date, self.cfg.region.as_bytes());
                let k_service = hmac_sha256(&k_region, b"s3");
                let k_signing = hmac_sha256(&k_service, b"aws4_request");
                let signature = hex_encode(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));
                let auth = format!(
                    "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
                    self.cfg.access_key_id, scope, signed_headers, signature
                );
                ("x-amz-date", "x-amz-content-sha256", auth)
            }
        };

        let resp = self
            .client
            .get(&url)
            .header("Host", &host)
            .header(date_hdr, &amz_date)
            .header(hash_hdr, &payload_hash)
            .header("Authorization", auth_header)
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(ObjectStoreError::RemoteStatus {
                status: status.as_u16(),
                body: text,
            });
        }
        Ok(text)
    }

    async fn signed_request(
        &self,
        method: Method,
        key: &str,
        body: Option<&[u8]>,
        content_type: Option<&str>,
    ) -> Result<reqwest::Response, ObjectStoreError> {
        let clean = validate_key(key)?;
        let full_key = self.full_object_key(&clean);
        let (url, host, req_path) = self.request_target(&full_key);

        let now = Utc::now();
        let date_stamp = now.format("%Y%m%d").to_string();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let payload_bytes = body.unwrap_or(&[]);
        let payload_hash = sha256_hex(payload_bytes);

        let canonical_uri = match self.cfg.scheme {
            SigScheme::OssV4 => format!("/{}/{}", self.cfg.bucket, percent_encode_path(&full_key)),
            SigScheme::S3V4 => req_path,
        };

        let (date_hdr, hash_hdr, auth_header) = match self.cfg.scheme {
            SigScheme::OssV4 => {
                let canonical_headers = format!(
                    "host:{host}\nx-oss-content-sha256:{payload_hash}\nx-oss-date:{amz_date}\n"
                );
                let additional_headers = "host";
                let canonical_request = format!(
                    "{}\n{}\n\n{}\n{}\n{}",
                    method.as_str(),
                    canonical_uri,
                    canonical_headers,
                    additional_headers,
                    payload_hash
                );
                let scope = format!("{date_stamp}/{}/oss/aliyun_v4_request", self.cfg.region);
                let string_to_sign = format!(
                    "OSS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
                    sha256_hex(canonical_request.as_bytes())
                );
                let k_date = hmac_sha256(
                    format!("aliyun_v4{}", self.cfg.access_key_secret).as_bytes(),
                    date_stamp.as_bytes(),
                );
                let k_region = hmac_sha256(&k_date, self.cfg.region.as_bytes());
                let k_service = hmac_sha256(&k_region, b"oss");
                let k_signing = hmac_sha256(&k_service, b"aliyun_v4_request");
                let signature = hex_encode(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));
                let auth = format!(
                    "OSS4-HMAC-SHA256 Credential={}/{},AdditionalHeaders={},Signature={}",
                    self.cfg.access_key_id, scope, additional_headers, signature
                );
                ("x-oss-date", "x-oss-content-sha256", auth)
            }
            SigScheme::S3V4 => {
                let canonical_headers = format!(
                    "host:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n"
                );
                let signed_headers = "host;x-amz-content-sha256;x-amz-date";
                let canonical_request = format!(
                    "{}\n{}\n\n{}\n{}\n{}",
                    method.as_str(),
                    canonical_uri,
                    canonical_headers,
                    signed_headers,
                    payload_hash
                );
                let scope = format!("{date_stamp}/{}/s3/aws4_request", self.cfg.region);
                let string_to_sign = format!(
                    "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
                    sha256_hex(canonical_request.as_bytes())
                );
                let k_date = hmac_sha256(
                    format!("AWS4{}", self.cfg.access_key_secret).as_bytes(),
                    date_stamp.as_bytes(),
                );
                let k_region = hmac_sha256(&k_date, self.cfg.region.as_bytes());
                let k_service = hmac_sha256(&k_region, b"s3");
                let k_signing = hmac_sha256(&k_service, b"aws4_request");
                let signature = hex_encode(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));
                let auth = format!(
                    "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
                    self.cfg.access_key_id, scope, signed_headers, signature
                );
                ("x-amz-date", "x-amz-content-sha256", auth)
            }
        };

        let mut req = self
            .client
            .request(method, &url)
            .header("Host", &host)
            .header(date_hdr, &amz_date)
            .header(hash_hdr, &payload_hash)
            .header("Authorization", auth_header);
        if let Some(ct) = content_type {
            req = req.header("Content-Type", ct);
        }
        if let Some(b) = body {
            req = req.body(b.to_vec());
        }

        let resp = req.send().await?;
        let status = resp.status();
        if !status.is_success() {
            let err_body = resp.text().await.unwrap_or_default();
            return Err(ObjectStoreError::RemoteStatus {
                status: status.as_u16(),
                body: err_body,
            });
        }
        Ok(resp)
    }
}

#[async_trait]
impl ObjectStore for OssObjectStore {
    fn backend_label(&self) -> String {
        let prefix = self.cfg.prefix.trim().trim_matches('/');
        if prefix.is_empty() {
            format!("oss://{}", self.cfg.bucket)
        } else {
            format!("oss://{}/{prefix}", self.cfg.bucket)
        }
    }

    fn uri_for(&self, key: &str) -> String {
        format!("oss://{}/{}", self.cfg.bucket, self.full_object_key(key))
    }

    fn public_url_for(&self, key: &str) -> Option<String> {
        let base = self.cfg.public_base_url.as_deref()?.trim().trim_end_matches('/');
        if base.is_empty() {
            return None;
        }
        Some(format!("{base}/{}", self.full_object_key(key)))
    }

    fn key_from_uri(&self, uri: &str) -> Option<String> {
        let expected_bucket_prefix = format!("oss://{}/", self.cfg.bucket);
        let rest = uri.strip_prefix(&expected_bucket_prefix)?;
        let prefix = self.cfg.prefix.trim().trim_matches('/');
        if prefix.is_empty() {
            Some(rest.to_string())
        } else {
            let p = format!("{prefix}/");
            rest.strip_prefix(&p).map(ToString::to_string)
        }
    }

    async fn put_object(
        &self,
        key: &str,
        bytes: &[u8],
        content_type: &str,
    ) -> Result<String, ObjectStoreError> {
        let clean = validate_key(key)?;
        self.signed_request(Method::PUT, &clean, Some(bytes), Some(content_type))
            .await?;
        Ok(self.uri_for(&clean))
    }

    async fn get_object(&self, key: &str) -> Result<Vec<u8>, ObjectStoreError> {
        let resp = self.signed_request(Method::GET, key, None, None).await?;
        Ok(resp.bytes().await?.to_vec())
    }

    async fn delete_object(&self, key: &str) -> Result<(), ObjectStoreError> {
        self.signed_request(Method::DELETE, key, None, None).await?;
        Ok(())
    }

    async fn list_objects(&self, prefix: &str) -> Result<Vec<StoredObjectInfo>, ObjectStoreError> {
        let norm_sub = prefix.trim().trim_start_matches('/').replace('\\', "/");
        let base_prefix = self.cfg.prefix.trim().trim_matches('/');
        let full_prefix = match (base_prefix.is_empty(), norm_sub.is_empty()) {
            (true, true) => String::new(),
            (true, false) => norm_sub,
            (false, true) => format!("{base_prefix}/"),
            (false, false) => format!("{base_prefix}/{norm_sub}"),
        };
        let strip_prefix = if base_prefix.is_empty() {
            String::new()
        } else {
            format!("{base_prefix}/")
        };

        let mut out = Vec::new();
        let mut token: Option<String> = None;
        let mut seen_tokens = std::collections::HashSet::new();
        for page in 1..=200 {
            let mut params = vec![
                ("list-type", "2".to_string()),
                ("max-keys", "1000".to_string()),
            ];
            if !full_prefix.is_empty() {
                params.push(("prefix", full_prefix.clone()));
            }
            if let Some(ref ct) = token {
                params.push(("continuation-token", ct.clone()));
            }
            let xml = self.signed_bucket_query(&params).await?;
            let listing = parse_list_objects_v2_xml(&xml)?;
            for ListItem {
                key: raw_key,
                size: size_bytes,
            } in listing.contents
            {
                if !raw_key.starts_with(&full_prefix) {
                    return Err(ObjectStoreError::InvalidKey(
                        "object outside requested prefix".into(),
                    ));
                }
                let rel_key = if strip_prefix.is_empty() {
                    raw_key
                } else if let Some(stripped) = raw_key.strip_prefix(&strip_prefix) {
                    stripped.to_string()
                } else {
                    continue;
                };
                if rel_key.is_empty() || rel_key.ends_with('/') {
                    continue;
                }
                let uri = self.uri_for(&rel_key);
                out.push(StoredObjectInfo {
                    key: rel_key,
                    uri,
                    size_bytes,
                });
            }
            if !listing.is_truncated {
                break;
            }
            let next = listing.next_continuation_token.unwrap_or_default();
            if page == 200 || !seen_tokens.insert(next.clone()) {
                return Err(ObjectStoreError::Config(
                    "incomplete listing: page limit or repeated continuation token".into(),
                ));
            }
            token = Some(next);
        }
        out.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(out)
    }
}

/// Dual-write hybrid store combining a primary OSS/S3 bucket (e.g. NAS MinIO or Aliyun OSS)
/// with a local/NAS SMB mirror directory.
/// - `put_object`: writes to BOTH; succeeds as long as at least one side succeeds (resilient to
///   temporary LAN MinIO restarts or SMB disconnects).
/// - `get_object`: reads from primary OSS first and seamlessly fails over to the local/SMB mirror.
/// - `key_from_uri`: resolves both `oss://...` and legacy `local://...` URIs.
#[derive(Clone)]
pub struct HybridObjectStore {
    primary: OssObjectStore,
    mirror: LocalObjectStore,
}

impl HybridObjectStore {
    pub fn new(primary: OssObjectStore, mirror: LocalObjectStore) -> Self {
        Self { primary, mirror }
    }
}

#[async_trait]
impl ObjectStore for HybridObjectStore {
    fn backend_label(&self) -> String {
        format!(
            "hybrid({} + {})",
            self.primary.backend_label(),
            self.mirror.backend_label()
        )
    }

    fn uri_for(&self, key: &str) -> String {
        self.primary.uri_for(key)
    }

    fn public_url_for(&self, key: &str) -> Option<String> {
        self.primary.public_url_for(key)
    }

    fn key_from_uri(&self, uri: &str) -> Option<String> {
        self.primary
            .key_from_uri(uri)
            .or_else(|| self.mirror.key_from_uri(uri))
    }

    async fn put_object(
        &self,
        key: &str,
        bytes: &[u8],
        content_type: &str,
    ) -> Result<String, ObjectStoreError> {
        let primary_res = self.primary.put_object(key, bytes, content_type).await;
        let mirror_res = self.mirror.put_object(key, bytes, content_type).await;
        match (primary_res, mirror_res) {
            (Ok(oss_uri), Ok(_)) => Ok(oss_uri),
            (Ok(oss_uri), Err(err)) => {
                warn!(%key, %err, "hybrid store mirror write failed; primary OSS succeeded");
                Ok(oss_uri)
            }
            (Err(err), Ok(local_uri)) => {
                warn!(%key, %err, "hybrid store primary OSS write failed; degraded cleanly to local/SMB mirror");
                Ok(local_uri)
            }
            (Err(primary_err), Err(_)) => Err(primary_err),
        }
    }

    async fn get_object(&self, key: &str) -> Result<Vec<u8>, ObjectStoreError> {
        match self.primary.get_object(key).await {
            Ok(bytes) => Ok(bytes),
            Err(err) => {
                warn!(%key, %err, "hybrid store primary OSS read failed; falling back to local/SMB mirror");
                self.mirror.get_object(key).await
            }
        }
    }

    async fn delete_object(&self, key: &str) -> Result<(), ObjectStoreError> {
        let p = self.primary.delete_object(key).await;
        let m = self.mirror.delete_object(key).await;
        // Release a user's quota only once both physical copies are gone.
        p.and(m)
    }

    async fn list_objects(&self, prefix: &str) -> Result<Vec<StoredObjectInfo>, ObjectStoreError> {
        use std::collections::BTreeMap;
        let p_res = self.primary.list_objects(prefix).await;
        let m_res = self.mirror.list_objects(prefix).await;
        let mut merged: BTreeMap<String, StoredObjectInfo> = BTreeMap::new();
        match (p_res, m_res) {
            (Ok(p_list), Ok(m_list)) => {
                for item in m_list {
                    merged.insert(item.key.clone(), item);
                }
                for item in p_list {
                    merged
                        .entry(item.key.clone())
                        .and_modify(|e| {
                            e.uri = item.uri.clone();
                            e.size_bytes = e.size_bytes.max(item.size_bytes);
                        })
                        .or_insert(item);
                }
                Ok(merged.into_values().collect())
            }
            // A partial mirror listing cannot justify missing-file alerts or a prune.
            (Err(err), _) | (_, Err(err)) => Err(err),
        }
    }
}

fn percent_encode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ListItem {
    key: String,
    size: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ListPage {
    #[serde(default)]
    contents: Vec<ListItem>,
    is_truncated: bool,
    next_continuation_token: Option<String>,
    key_count: Option<usize>,
}

fn parse_list_objects_v2_xml(xml: &str) -> Result<ListPage, ObjectStoreError> {
    #[derive(Deserialize)]
    enum Response {
        ListBucketResult(ListPage),
    }
    let Response::ListBucketResult(page) = quick_xml::de::from_str(xml)
        .map_err(|e| ObjectStoreError::Config(format!("invalid list response: {e}")))?;
    if (page.is_truncated
        && page
            .next_continuation_token
            .as_deref()
            .is_none_or(str::is_empty))
        || page.key_count.is_some_and(|n| n != page.contents.len())
        || page.contents.iter().any(|item| item.key.is_empty())
    {
        return Err(ObjectStoreError::Config("incomplete object listing".into()));
    }
    Ok(page)
}

#[test]
fn incomplete_listings_never_authorize_cleanup() {
    let xml = r#"<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><KeyCount>1</KeyCount><IsTruncated>false</IsTruncated><Contents><Key>a&amp;lt;b</Key><Size>7</Size></Contents></ListBucketResult>"#;
    let result = parse_list_objects_v2_xml(xml).unwrap();
    assert_eq!(result.contents[0].key, "a&lt;b");
    for bad in [
        xml.replace("false", "true"),
        xml.replace(">1<", ">2<"),
        xml.replace(">7<", ">?<"),
        xml.replace("ListBucketResult", "Error"),
        xml.replace("</Contents>", ""),
    ] {
        assert!(parse_list_objects_v2_xml(&bad).is_err());
    }
}

/// Runs a live round-trip probe (`PUT` -> `GET` verify -> `DELETE`) against the active `ObjectStore`.
pub async fn probe_object_store(store: &dyn ObjectStore) -> StorageProbeReport {
    let start = Instant::now();
    let backend = store.backend_label();
    let probe_key = format!("_aimp_probe/probe-{}.txt", Uuid::new_v4().simple());
    let payload = b"aimp-object-store-health-probe-ok";

    let put_uri = match store
        .put_object(&probe_key, payload, "text/plain; charset=utf-8")
        .await
    {
        Ok(uri) => uri,
        Err(err) => {
            return StorageProbeReport {
                ok: false,
                backend,
                latency_ms: start.elapsed().as_millis() as u64,
                probe_uri: None,
                detail: format!("PUT failed: {err}"),
            };
        }
    };

    match store.get_object(&probe_key).await {
        Ok(got) if got == payload => {}
        Ok(_) => {
            let _ = store.delete_object(&probe_key).await;
            return StorageProbeReport {
                ok: false,
                backend,
                latency_ms: start.elapsed().as_millis() as u64,
                probe_uri: Some(put_uri),
                detail: "GET checksum mismatch".into(),
            };
        }
        Err(err) => {
            let _ = store.delete_object(&probe_key).await;
            return StorageProbeReport {
                ok: false,
                backend,
                latency_ms: start.elapsed().as_millis() as u64,
                probe_uri: Some(put_uri),
                detail: format!("GET failed: {err}"),
            };
        }
    }

    let _ = store.delete_object(&probe_key).await;
    StorageProbeReport {
        ok: true,
        backend,
        latency_ms: start.elapsed().as_millis() as u64,
        probe_uri: Some(put_uri),
        detail: "PUT + GET + DELETE round-trip verified".into(),
    }
}

fn build_oss_store(cfg: &StorageSection) -> Result<OssObjectStore, ObjectStoreError> {
    let endpoint = cfg
        .endpoint
        .clone()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            ObjectStoreError::Config(
                "storage.endpoint is required when backend = \"oss\" or \"hybrid\"".into(),
            )
        })?;
    let bucket = cfg
        .bucket
        .clone()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            ObjectStoreError::Config(
                "storage.bucket is required when backend = \"oss\" or \"hybrid\"".into(),
            )
        })?;
    let region = cfg
        .region
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if endpoint.contains("aliyuncs.com") {
                "cn-hangzhou".into()
            } else {
                "us-east-1".into()
            }
        });
    let access_key_id = cfg.resolve_access_key_id().ok_or_else(|| {
        ObjectStoreError::Config(
            "OSS access_key_id missing (set storage.access_key_id or AIMP_OSS_ACCESS_KEY_ID)"
                .into(),
        )
    })?;
    let access_key_secret = cfg.resolve_access_key_secret().ok_or_else(|| {
        ObjectStoreError::Config(
            "OSS access_key_secret missing (set storage.access_key_secret or AIMP_OSS_ACCESS_KEY_SECRET)"
                .into(),
        )
    })?;
    let scheme = match cfg
        .auth_scheme
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("oss_v4") => SigScheme::OssV4,
        Some("s3_v4") => SigScheme::S3V4,
        _ => {
            if endpoint.contains("aliyuncs.com") {
                SigScheme::OssV4
            } else {
                SigScheme::S3V4
            }
        }
    };
    OssObjectStore::new(OssConfig {
        endpoint,
        bucket,
        region,
        prefix: cfg.prefix.clone(),
        access_key_id,
        access_key_secret,
        scheme,
        path_style: cfg.path_style,
        public_base_url: cfg.public_base_url.clone(),
    })
}

/// Builds an `ObjectStore` from `[storage]` in `aimp.toml` (`local` | `oss` | `hybrid`).
pub fn build_object_store(cfg: &StorageSection) -> Result<Arc<dyn ObjectStore>, ObjectStoreError> {
    match cfg.backend {
        StorageBackendKind::Local => Ok(Arc::new(LocalObjectStore::new(&cfg.local_dir))),
        StorageBackendKind::Oss => Ok(Arc::new(build_oss_store(cfg)?)),
        StorageBackendKind::Hybrid => {
            let primary = build_oss_store(cfg)?;
            let mirror = LocalObjectStore::new(&cfg.local_dir);
            Ok(Arc::new(HybridObjectStore::new(primary, mirror)))
        }
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex_encode(&hasher.finalize())
}

/// Pure-Rust RFC 2104 HMAC-SHA256 (zero C/OpenSSL dependencies).
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut k_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = Sha256::digest(key);
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let out = outer.finalize();

    let mut res = [0u8; 32];
    res.copy_from_slice(&out);
    res
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(b as char);
            }
            _ => {
                use std::fmt::Write;
                let _ = write!(&mut out, "%{b:02X}");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;
    use axum::extract::{Path as AxumPath, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::put;
    use axum::Router;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use tokio::net::TcpListener;

    #[test]
    fn hmac_sha256_matches_rfc4231_vector() {
        // RFC 4231 Test Case 2: key = "Jefe", data = "what do ya want for nothing?"
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            hex_encode(&mac),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[tokio::test]
    async fn oss_object_store_signs_and_round_trips_objects_over_http() {
        #[derive(Default, Clone)]
        struct MockBucket {
            objects: Arc<Mutex<HashMap<String, Vec<u8>>>>,
            auth_headers: Arc<Mutex<Vec<String>>>,
        }

        async fn handle_put(
            State(st): State<MockBucket>,
            AxumPath((bucket, key)): AxumPath<(String, String)>,
            headers: HeaderMap,
            body: Bytes,
        ) -> StatusCode {
            if let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
                st.auth_headers.lock().unwrap().push(auth.to_string());
            }
            st.objects
                .lock()
                .unwrap()
                .insert(format!("{bucket}/{key}"), body.to_vec());
            StatusCode::OK
        }

        async fn handle_get(
            State(st): State<MockBucket>,
            AxumPath((bucket, key)): AxumPath<(String, String)>,
        ) -> Result<Vec<u8>, StatusCode> {
            st.objects
                .lock()
                .unwrap()
                .get(&format!("{bucket}/{key}"))
                .cloned()
                .ok_or(StatusCode::NOT_FOUND)
        }

        async fn handle_delete(
            State(st): State<MockBucket>,
            AxumPath((bucket, key)): AxumPath<(String, String)>,
        ) -> StatusCode {
            st.objects.lock().unwrap().remove(&format!("{bucket}/{key}"));
            StatusCode::NO_CONTENT
        }

        let state = MockBucket::default();
        let app = Router::new()
            .route("/:bucket/*key", put(handle_put).get(handle_get).delete(handle_delete))
            .with_state(state.clone());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        for scheme in [SigScheme::OssV4, SigScheme::S3V4] {
            let store = OssObjectStore::new(OssConfig {
                endpoint: format!("http://{addr}"),
                bucket: "aimp-test-bucket".into(),
                region: "cn-hangzhou".into(),
                prefix: "aimp/deliverables".into(),
                access_key_id: "LTAI-test-ak".into(),
                access_key_secret: "test-secret-key".into(),
                scheme,
                path_style: true,
                public_base_url: None,
            })
            .unwrap();

            let uri = store
                .put_object("graph1/01_spec.md", b"# Hello OSS", "text/markdown")
                .await
                .unwrap();
            assert_eq!(uri, "oss://aimp-test-bucket/aimp/deliverables/graph1/01_spec.md");
            assert_eq!(store.key_from_uri(&uri).as_deref(), Some("graph1/01_spec.md"));

            let downloaded = store.get_object("graph1/01_spec.md").await.unwrap();
            assert_eq!(downloaded, b"# Hello OSS");

            store.delete_object("graph1/01_spec.md").await.unwrap();
        }

        let auths = state.auth_headers.lock().unwrap();
        assert!(auths.iter().any(|h| h.starts_with("OSS4-HMAC-SHA256 Credential=LTAI-test-ak/")));
        assert!(auths.iter().any(|h| h.starts_with("AWS4-HMAC-SHA256 Credential=LTAI-test-ak/")));
    }

    #[tokio::test]
    async fn hybrid_object_store_mirrors_and_fails_over_when_primary_oss_is_unreachable() {
        let tmp = tempfile::TempDir::new().unwrap();
        let unreachable_oss = OssObjectStore::new(OssConfig {
            endpoint: "http://127.0.0.1:9".into(),
            bucket: "nas-bucket".into(),
            region: "us-east-1".into(),
            prefix: "aimp".into(),
            access_key_id: "ak".into(),
            access_key_secret: "sk".into(),
            scheme: SigScheme::S3V4,
            path_style: true,
            public_base_url: None,
        })
        .unwrap();
        let mirror = LocalObjectStore::new(tmp.path());
        let hybrid = HybridObjectStore::new(unreachable_oss, mirror);

        // Even with primary OSS down, hybrid degrades cleanly to local/SMB mirror on write & read!
        let uri = hybrid
            .put_object("proj/01_spec.md", b"# NAS Fallback OK", "text/markdown")
            .await
            .unwrap();
        assert_eq!(uri, "local://proj/01_spec.md");
        assert_eq!(hybrid.key_from_uri(&uri).as_deref(), Some("proj/01_spec.md"));

        let got = hybrid.get_object("proj/01_spec.md").await.unwrap();
        assert_eq!(got, b"# NAS Fallback OK");

        let probe = probe_object_store(&hybrid).await;
        assert!(probe.ok);
        assert!(probe.backend.starts_with("hybrid("));
    }
}
