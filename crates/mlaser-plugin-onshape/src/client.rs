//! Onshape REST API client (configurable `/api/{ver}`, default `v6`), allowlisted TLS transport
//! with redirect host protection, concurrency gate, `429`/`503` retry, microversion disk cache,
//! and full document/workspace/version/element/part/body/thumbnail browser endpoints.

use crate::auth::{
    OnshapeCredentials, OnshapeSessionInfo, build_auth_headers, normalize_api_version,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use parking_lot::{Condvar, Mutex};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};
use tempfile::NamedTempFile;
use thiserror::Error;
use ureq::tls::{TlsConfig, TlsProvider};

const MAX_CONCURRENCY: usize = 2;
const MAX_REDIRECTS: usize = 5;
const MAX_CACHE_FILES: usize = 4_000;
const DEFAULT_TIMEOUT_SECS: u64 = 30;
const DEFAULT_MAX_RETRIES: u32 = 2;

#[derive(Debug, Error)]
pub enum OnshapeClientError {
    #[error("HTTPS required (or host not allowed): {0}")]
    InsecureUrl(String),
    #[error("authentication failed ({status}): {message}")]
    Auth { status: u16, message: String },
    #[error("not found: {0}")]
    NotFound(String),
    #[error("Onshape API rate limit reached (429): {0}")]
    Quota(String),
    #[error("HTTP error {status}: {message}")]
    Http { status: u16, message: String },
    #[error("network error: {0}")]
    Network(String),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Onshape document resource discriminator (`w` = workspace, `v` = version, `m` = microversion).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WvmType {
    #[default]
    Workspace,
    Version,
    Microversion,
}

impl WvmType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Workspace => "w",
            Self::Version => "v",
            Self::Microversion => "m",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "w" | "workspace" => Some(Self::Workspace),
            "v" | "version" => Some(Self::Version),
            "m" | "microversion" => Some(Self::Microversion),
            _ => None,
        }
    }
}

/// Full Onshape resource reference preserving `w`/`v`/`m`, configuration, and link document ID.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OnshapeResourceRef {
    pub document_id: String,
    pub wvm_type: WvmType,
    pub wvm_id: String,
    #[serde(default)]
    pub element_id: String,
    #[serde(default)]
    pub part_id: Option<String>,
    #[serde(default)]
    pub configuration: String,
    #[serde(default)]
    pub link_document_id: String,
}

impl OnshapeResourceRef {
    pub fn new(
        document_id: impl Into<String>,
        wvm_type: WvmType,
        wvm_id: impl Into<String>,
        element_id: impl Into<String>,
    ) -> Self {
        Self {
            document_id: document_id.into(),
            wvm_type,
            wvm_id: wvm_id.into(),
            element_id: element_id.into(),
            part_id: None,
            configuration: String::new(),
            link_document_id: String::new(),
        }
    }

    pub fn with_part(mut self, part_id: impl Into<String>) -> Self {
        self.part_id = Some(part_id.into());
        self
    }

    pub fn with_configuration(mut self, cfg: impl Into<String>) -> Self {
        self.configuration = cfg.into();
        self
    }

    pub fn with_link_document(mut self, link_did: impl Into<String>) -> Self {
        self.link_document_id = link_did.into();
        self
    }

    /// Unique cache/order key for this resource and optional part.
    pub fn stable_key(&self, part_id: &str) -> String {
        format!(
            "{}/{}/{}/{}/{}/{}",
            self.document_id,
            self.wvm_type.as_str(),
            self.wvm_id,
            self.element_id,
            part_id,
            self.configuration
        )
    }

    fn wvm_segment(&self) -> String {
        format!(
            "{}/{}",
            self.wvm_type.as_str(),
            percent_encode_segment(&self.wvm_id)
        )
    }
}

/// Filter tabs for `GET /api/{ver}/documents`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocFilter {
    #[default]
    Recent,
    MyDocuments,
    CreatedByMe,
    SharedWithMe,
    Public,
}

impl DocFilter {
    pub const ALL: [Self; 5] = [
        Self::Recent,
        Self::MyDocuments,
        Self::CreatedByMe,
        Self::SharedWithMe,
        Self::Public,
    ];

    pub const fn api_code(self) -> i32 {
        match self {
            Self::Recent => 5,
            Self::MyDocuments => 0,
            Self::CreatedByMe => 1,
            Self::SharedWithMe => 2,
            Self::Public => 4,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Recent => "recent",
            Self::MyDocuments => "my_documents",
            Self::CreatedByMe => "created_by_me",
            Self::SharedWithMe => "shared_with_me",
            Self::Public => "public",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Recent => "Recent",
            Self::MyDocuments => "My Documents",
            Self::CreatedByMe => "Created by Me",
            Self::SharedWithMe => "Shared with Me",
            Self::Public => "Public",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "my_documents" | "my" | "owned" => Self::MyDocuments,
            "created_by_me" | "created" => Self::CreatedByMe,
            "shared_with_me" | "shared" => Self::SharedWithMe,
            "public" => Self::Public,
            _ => Self::Recent,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentItem {
    pub id: String,
    pub name: String,
    pub description: String,
    pub owner_name: String,
    pub modified_at: String,
    pub default_workspace_id: String,
    pub is_container: bool,
    pub json_type: String,
    pub thumbnail_url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentPage {
    pub items: Vec<DocumentItem>,
    pub next_offset: Option<usize>,
    pub href: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentDetail {
    pub id: String,
    pub name: String,
    pub description: String,
    pub owner_name: String,
    pub default_workspace_id: String,
    pub default_workspace_name: String,
    pub modified_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    pub id: String,
    pub name: String,
    pub is_read_only: bool,
    pub description: String,
    pub microversion: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub created_at: String,
    pub microversion: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElementInfo {
    pub id: String,
    pub name: String,
    pub element_type: String,
    pub data_type: String,
    pub thumbnail_url: Option<String>,
    pub microversion_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartSummary {
    pub part_id: String,
    pub name: String,
    pub body_type: String,
    pub is_solid: bool,
    pub is_hidden: bool,
    pub is_standard_content: bool,
    pub material: Option<String>,
    pub color_rgba: Option<[u8; 4]>,
    pub description: String,
    pub part_number: String,
    pub configuration: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OnshapeBodyExportDto {
    pub bodies: Vec<Value>,
}

struct ConcurrencyGate {
    state: Mutex<usize>,
    cvar: Condvar,
    max: usize,
}

impl ConcurrencyGate {
    fn new(max: usize) -> Self {
        Self {
            state: Mutex::new(0),
            cvar: Condvar::new(),
            max: max.max(1),
        }
    }

    fn acquire(&self) -> GatePermit<'_> {
        let mut active = self.state.lock();
        while *active >= self.max {
            self.cvar.wait(&mut active);
        }
        *active += 1;
        GatePermit(self)
    }
}

struct GatePermit<'a>(&'a ConcurrencyGate);

impl Drop for GatePermit<'_> {
    fn drop(&mut self) {
        let mut active = self.0.state.lock();
        *active = active.saturating_sub(1);
        self.0.cvar.notify_one();
    }
}

fn is_localhost(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

fn split_host_port(authority: &str) -> (&str, Option<&str>) {
    if authority.starts_with('[') {
        if let Some(end) = authority.find(']') {
            let host = &authority[..=end];
            let rest = &authority[end + 1..];
            if let Some(port) = rest.strip_prefix(':') {
                return (host, Some(port));
            }
            return (host, None);
        }
        return (authority, None);
    }
    match authority.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    }
}

fn validate_and_normalize_base_url(
    raw: &str,
    allow_localhost: bool,
) -> Result<String, OnshapeClientError> {
    let trimmed = raw.trim().trim_end_matches('/');
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("https", r)
    } else if allow_localhost && let Some(r) = trimmed.strip_prefix("http://") {
        ("http", r)
    } else {
        return Err(OnshapeClientError::InsecureUrl(raw.to_string()));
    };
    if rest.is_empty() || rest.contains('@') || rest.contains('?') || rest.contains('#') {
        return Err(OnshapeClientError::InsecureUrl(format!(
            "invalid base URL: {raw}"
        )));
    }
    if rest.contains('/') {
        return Err(OnshapeClientError::InsecureUrl(format!(
            "base URL must not contain a path: {raw}"
        )));
    }
    let (host_raw, port_opt) = split_host_port(rest);
    let host = host_raw.to_ascii_lowercase();
    if host.is_empty() || host.contains("..") || host.chars().any(char::is_whitespace) {
        return Err(OnshapeClientError::InsecureUrl(format!(
            "invalid host: {raw}"
        )));
    }
    let allowed = if scheme == "http" {
        allow_localhost && is_localhost(&host)
    } else {
        host == "cad.onshape.com"
            || (host.ends_with(".onshape.com")
                && host.len() > ".onshape.com".len()
                && !host.starts_with('.'))
            || (allow_localhost && is_localhost(&host))
    };
    if !allowed {
        return Err(OnshapeClientError::InsecureUrl(format!(
            "host not in *.onshape.com allowlist: {host}"
        )));
    }
    if let Some(port_s) = port_opt {
        if port_s.is_empty() || port_s.parse::<u16>().is_err() {
            return Err(OnshapeClientError::InsecureUrl(format!(
                "invalid port in URL: {raw}"
            )));
        }
        Ok(format!("{scheme}://{host}:{port_s}"))
    } else {
        Ok(format!("{scheme}://{host}"))
    }
}

fn validate_absolute_redirect(
    location: &str,
    current_origin: &str,
    allow_localhost: bool,
) -> Result<(String, String, String), OnshapeClientError> {
    if location.starts_with('/') {
        let (path, query) = location.split_once('?').unwrap_or((location, ""));
        return Ok((
            current_origin.to_string(),
            path.to_string(),
            query.to_string(),
        ));
    }
    let (scheme, rest) = if let Some(r) = location.strip_prefix("https://") {
        ("https", r)
    } else if allow_localhost && let Some(r) = location.strip_prefix("http://") {
        ("http", r)
    } else {
        return Err(OnshapeClientError::InsecureUrl(format!(
            "disallowed redirect target: {location}"
        )));
    };
    let (authority, path_and_query) = rest.split_once('/').unwrap_or((rest, ""));
    let origin =
        validate_and_normalize_base_url(&format!("{scheme}://{authority}"), allow_localhost)?;
    let no_frag = path_and_query.split('#').next().unwrap_or(path_and_query);
    let (raw_path, query) = no_frag.split_once('?').unwrap_or((no_frag, ""));
    let path = if raw_path.starts_with('/') {
        raw_path.to_string()
    } else {
        format!("/{raw_path}")
    };
    Ok((origin, path, query.to_string()))
}

fn percent_encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            let hex = |n: u8| -> char {
                if n < 10 {
                    (b'0' + n) as char
                } else {
                    (b'A' + (n - 10)) as char
                }
            };
            out.push(hex((b >> 4) & 0x0F));
            out.push(hex(b & 0x0F));
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let hex_val = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn encode_query(params: &[(&str, &str)]) -> String {
    let mut parts = Vec::new();
    for &(k, v) in params {
        if v.is_empty() {
            continue;
        }
        parts.push(format!(
            "{}={}",
            percent_encode_segment(k),
            percent_encode_segment(v)
        ));
    }
    parts.join("&")
}

/// Parse an Onshape document URL preserving `w`/`v`/`m`, `element_id`, `configuration`, and
/// `linkDocumentId` query parameters.
pub fn parse_document_url(url: &str) -> Result<OnshapeResourceRef, OnshapeClientError> {
    parse_document_url_with_options(url, false)
}

/// Parse an Onshape document URL with optional localhost allowance for tests.
pub fn parse_document_url_with_options(
    url: &str,
    allow_localhost: bool,
) -> Result<OnshapeResourceRef, OnshapeClientError> {
    let trimmed = url.trim();
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("https", r)
    } else if allow_localhost && let Some(r) = trimmed.strip_prefix("http://") {
        ("http", r)
    } else {
        return Err(OnshapeClientError::InsecureUrl(url.to_string()));
    };
    let (authority, path_query_frag) = rest
        .split_once('/')
        .ok_or_else(|| OnshapeClientError::InsecureUrl(format!("missing document path: {url}")))?;
    let _ = validate_and_normalize_base_url(&format!("{scheme}://{authority}"), allow_localhost)?;
    let no_frag = path_query_frag.split('#').next().unwrap_or(path_query_frag);
    let (path, query) = no_frag.split_once('?').unwrap_or((no_frag, ""));
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() < 4 || segs[0] != "documents" {
        return Err(OnshapeClientError::Http {
            status: 400,
            message: format!("unrecognized Onshape document URL format: {url}"),
        });
    }
    let Some(wvm_type) = WvmType::parse(segs[2]) else {
        return Err(OnshapeClientError::Http {
            status: 400,
            message: format!("unrecognized w/v/m segment in Onshape URL: {url}"),
        });
    };
    let document_id = percent_decode(segs[1]);
    let wvm_id = percent_decode(segs[3]);
    let element_id = if segs.len() >= 6 && segs[4] == "e" {
        percent_decode(segs[5])
    } else {
        String::new()
    };

    let mut res = OnshapeResourceRef::new(document_id, wvm_type, wvm_id, element_id);
    if !query.is_empty() {
        for pair in query.split('&') {
            let (k_raw, v_raw) = pair.split_once('=').unwrap_or((pair, ""));
            let k = percent_decode(k_raw);
            let v = percent_decode(v_raw);
            match k.as_str() {
                "configuration" => res.configuration = v,
                "linkDocumentId" => res.link_document_id = v,
                "partId" if !v.is_empty() => res.part_id = Some(v),
                _ => {}
            }
        }
    }
    Ok(res)
}

fn parse_retry_after_ms(header_val: Option<&str>) -> u64 {
    let Some(raw) = header_val else {
        return 500;
    };
    if let Ok(secs) = raw.trim().parse::<u64>() {
        return (secs.min(10)) * 1_000;
    }
    500
}

fn parse_error_message(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body)
        && let Some(msg) = v.get("message").and_then(Value::as_str)
    {
        return msg.chars().take(300).collect();
    }
    body.chars().take(300).collect()
}

fn parse_next_offset(next_href: Option<&str>) -> Option<usize> {
    let href = next_href?;
    let (_, query) = href.split_once('?')?;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=')?;
        if k == "offset"
            && let Ok(off) = v.parse::<usize>()
        {
            return Some(off);
        }
    }
    None
}

fn parse_color_rgba(item: &Value) -> Option<[u8; 4]> {
    let app = item.get("appearance")?;
    let c = app.get("color")?;
    let r = c.get("red")?.as_u64()?.min(255) as u8;
    let g = c.get("green")?.as_u64()?.min(255) as u8;
    let b = c.get("blue")?.as_u64()?.min(255) as u8;
    let a = app
        .get("opacity")
        .and_then(Value::as_u64)
        .unwrap_or(255)
        .min(255) as u8;
    Some([r, g, b, a])
}

/// Builder for [`OnshapeClient`].
pub struct OnshapeClientBuilder {
    creds: OnshapeCredentials,
    cache_dir: Option<PathBuf>,
    timeout: Duration,
    max_retries: u32,
    allow_localhost: bool,
}

impl OnshapeClientBuilder {
    pub fn new(creds: OnshapeCredentials) -> Self {
        Self {
            creds,
            cache_dir: None,
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            max_retries: DEFAULT_MAX_RETRIES,
            allow_localhost: false,
        }
    }

    pub fn cache_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.cache_dir = Some(path.into());
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn max_retries(mut self, retries: u32) -> Self {
        self.max_retries = retries;
        self
    }

    /// Enable plaintext `http://127.0.0.1|localhost|::1` for local mock-server tests only.
    pub fn allow_insecure_localhost_for_tests(mut self, yes: bool) -> Self {
        self.allow_localhost = yes;
        self
    }

    pub fn build(mut self) -> Result<OnshapeClient, OnshapeClientError> {
        self.creds.base_url =
            validate_and_normalize_base_url(&self.creds.base_url, self.allow_localhost)?;
        self.creds.api_version = normalize_api_version(&self.creds.api_version);
        let config = ureq::Agent::config_builder()
            .tls_config(TlsConfig::builder().provider(TlsProvider::Rustls).build())
            .timeout_global(Some(self.timeout))
            .http_status_as_error(false)
            .max_redirects(0)
            .build();
        let agent: ureq::Agent = config.into();
        Ok(OnshapeClient {
            creds: self.creds,
            agent: Arc::new(agent),
            gate: Arc::new(ConcurrencyGate::new(MAX_CONCURRENCY)),
            cache_dir: self.cache_dir,
            max_retries: self.max_retries,
            allow_localhost: self.allow_localhost,
            calls: Arc::new(AtomicU64::new(0)),
            cache_hits: Arc::new(AtomicU64::new(0)),
            microversions: Arc::new(Mutex::new(BTreeMap::new())),
        })
    }
}

/// Thread-safe Onshape REST client.
#[derive(Clone)]
pub struct OnshapeClient {
    creds: OnshapeCredentials,
    agent: Arc<ureq::Agent>,
    gate: Arc<ConcurrencyGate>,
    cache_dir: Option<PathBuf>,
    max_retries: u32,
    allow_localhost: bool,
    calls: Arc<AtomicU64>,
    cache_hits: Arc<AtomicU64>,
    microversions: Arc<Mutex<BTreeMap<String, String>>>,
}

impl std::fmt::Debug for OnshapeClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OnshapeClient")
            .field("creds", &self.creds)
            .field("api_calls", &self.api_calls())
            .field("cache_hits", &self.cache_hits())
            .finish()
    }
}

impl OnshapeClient {
    pub fn new(creds: OnshapeCredentials) -> Result<Self, OnshapeClientError> {
        OnshapeClientBuilder::new(creds).build()
    }

    pub fn base_url(&self) -> &str {
        &self.creds.base_url
    }

    pub fn api_version(&self) -> &str {
        &self.creds.api_version
    }

    pub fn api_prefix(&self) -> String {
        format!("/api/{}", self.creds.api_version)
    }

    pub fn credentials(&self) -> &OnshapeCredentials {
        &self.creds
    }

    pub fn api_calls(&self) -> u64 {
        self.calls.load(Ordering::Relaxed)
    }

    pub fn cache_hits(&self) -> u64 {
        self.cache_hits.load(Ordering::Relaxed)
    }

    // ------------------------------------------------------------------ disk cache
    fn cache_file(&self, key: &str) -> Option<PathBuf> {
        let dir = self.cache_dir.as_ref()?;
        let mut h = Sha256::new();
        h.update(self.creds.base_url.as_bytes());
        h.update(b"|");
        h.update(self.creds.api_version.as_bytes());
        h.update(b"|");
        h.update(key.as_bytes());
        let hex = h
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        Some(dir.join(&hex[..2]).join(format!("{hex}.json")))
    }

    fn cache_get(&self, key: &str) -> Option<Value> {
        let path = self.cache_file(key)?;
        let bytes = std::fs::read(&path).ok()?;
        let envelope: Value = serde_json::from_slice(&bytes).ok()?;
        if envelope.get("key").and_then(Value::as_str) == Some(key) {
            envelope.get("data").cloned()
        } else {
            None
        }
    }

    fn cache_put(&self, key: &str, data: &Value) {
        let Some(path) = self.cache_file(key) else {
            return;
        };
        let Some(parent) = path.parent() else {
            return;
        };
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
        let payload = serde_json::json!({
            "key": key,
            "saved_s": SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            "data": data,
        });
        let Ok(bytes) = serde_json::to_vec(&payload) else {
            return;
        };
        if let Ok(mut tmp) = NamedTempFile::new_in(parent)
            && tmp.write_all(&bytes).is_ok()
            && tmp.as_file().sync_all().is_ok()
        {
            let _ = tmp.persist(&path);
        }
    }

    pub fn clear_cache(&self) {
        self.microversions.lock().clear();
        let Some(ref dir) = self.cache_dir else {
            return;
        };
        if let Ok(entries) = std::fs::read_dir(dir) {
            for ent in entries.flatten() {
                let p = ent.path();
                if p.is_dir() {
                    let _ = std::fs::remove_dir_all(&p);
                } else {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
    }

    pub fn prune_cache(&self, keep: usize) -> usize {
        let Some(ref dir) = self.cache_dir else {
            return 0;
        };
        let mut files: Vec<(SystemTime, PathBuf)> = Vec::new();
        if let Ok(subdirs) = std::fs::read_dir(dir) {
            for sub in subdirs.flatten() {
                if let Ok(ents) = std::fs::read_dir(sub.path()) {
                    for ent in ents.flatten() {
                        let p = ent.path();
                        if p.extension().and_then(|s| s.to_str()) == Some("json")
                            && let Ok(meta) = std::fs::metadata(&p)
                            && let Ok(mt) = meta.modified()
                        {
                            files.push((mt, p));
                        }
                    }
                }
            }
        }
        if files.len() <= keep {
            return 0;
        }
        files.sort_by_key(|(mt, _)| *mt);
        let to_remove = files.len() - keep;
        let mut removed = 0usize;
        for (_, p) in files.into_iter().take(to_remove) {
            if std::fs::remove_file(p).is_ok() {
                removed += 1;
            }
        }
        removed
    }

    // ------------------------------------------------------------------ transport
    fn send_get_raw(
        &self,
        rel_path: &str,
        params: &[(&str, &str)],
        accept: &str,
    ) -> Result<(u16, String), OnshapeClientError> {
        let mut origin = self.creds.base_url.clone();
        let mut path = format!("{}{}", self.api_prefix(), rel_path);
        let mut query = encode_query(params);
        let mut redirects = 0usize;
        let mut attempt = 0u32;

        loop {
            let url = if query.is_empty() {
                format!("{origin}{path}")
            } else {
                format!("{origin}{path}?{query}")
            };
            let content_type = "application/json";
            let auth_headers = build_auth_headers(&self.creds, "GET", &path, &query, content_type);

            let (status, retry_after, location, body_text) = {
                let _permit = self.gate.acquire();
                self.calls.fetch_add(1, Ordering::Relaxed);
                let mut req = self.agent.get(&url).header("Accept", accept);
                for (k, v) in &auth_headers {
                    req = req.header(k.as_str(), v.as_str());
                }
                let mut resp = req
                    .call()
                    .map_err(|e| OnshapeClientError::Network(e.to_string()))?;
                let status = resp.status().as_u16();
                let retry_after = resp
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let location = resp
                    .headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let body = resp
                    .body_mut()
                    .read_to_string()
                    .map_err(|e| OnshapeClientError::Network(e.to_string()))?;
                (status, retry_after, location, body)
            };

            if matches!(status, 301 | 302 | 303 | 307 | 308)
                && let Some(loc) = location
            {
                if redirects >= MAX_REDIRECTS {
                    return Err(OnshapeClientError::Http {
                        status,
                        message: "too many redirects".into(),
                    });
                }
                let (next_origin, next_path, next_query) =
                    validate_absolute_redirect(&loc, &origin, self.allow_localhost)?;
                origin = next_origin;
                path = next_path;
                query = next_query;
                redirects += 1;
                continue;
            }

            if (status == 429 || status == 503) && attempt < self.max_retries {
                let wait_ms = parse_retry_after_ms(retry_after.as_deref());
                std::thread::sleep(Duration::from_millis(wait_ms));
                attempt += 1;
                continue;
            }

            return Ok((status, body_text));
        }
    }

    fn get_json(
        &self,
        rel_path: &str,
        params: &[(&str, &str)],
        cache_key: Option<&str>,
    ) -> Result<Value, OnshapeClientError> {
        if let Some(key) = cache_key
            && let Some(hit) = self.cache_get(key)
        {
            self.cache_hits.fetch_add(1, Ordering::Relaxed);
            return Ok(hit);
        }
        let (status, body_text) = self.send_get_raw(rel_path, params, "application/json")?;
        match status {
            401 | 403 => {
                return Err(OnshapeClientError::Auth {
                    status,
                    message: parse_error_message(&body_text),
                });
            }
            404 => {
                return Err(OnshapeClientError::NotFound(format!(
                    "{rel_path}: {}",
                    parse_error_message(&body_text)
                )));
            }
            429 => {
                return Err(OnshapeClientError::Quota(parse_error_message(&body_text)));
            }
            s if s >= 400 => {
                return Err(OnshapeClientError::Http {
                    status: s,
                    message: parse_error_message(&body_text),
                });
            }
            _ => {}
        }
        let val: Value = serde_json::from_str(&body_text)?;
        if let Some(key) = cache_key {
            self.cache_put(key, &val);
            let _ = self.prune_cache(MAX_CACHE_FILES);
        }
        Ok(val)
    }

    // ------------------------------------------------------------------ auth & browser API
    pub fn verify_session(&self) -> Result<OnshapeSessionInfo, OnshapeClientError> {
        let val = self.get_json("/users/sessioninfo", &[], None)?;
        Ok(OnshapeSessionInfo::from_json(&val))
    }

    pub fn list_documents(
        &self,
        filter: DocFilter,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<DocumentPage, OnshapeClientError> {
        self.list_documents_in(Some(filter), query, "", "", offset, limit)
    }

    pub fn list_documents_in(
        &self,
        filter: Option<DocFilter>,
        query: &str,
        parent_id: &str,
        project_id: &str,
        offset: usize,
        limit: usize,
    ) -> Result<DocumentPage, OnshapeClientError> {
        let filter_s = filter.map(|f| f.api_code().to_string()).unwrap_or_default();
        let off_s = offset.to_string();
        let lim_s = limit.clamp(1, 20).to_string();
        let mut params = vec![
            ("q", query.trim()),
            ("sortColumn", "modifiedAt"),
            ("sortOrder", "desc"),
            ("offset", off_s.as_str()),
            ("limit", lim_s.as_str()),
        ];
        if !filter_s.is_empty() && parent_id.is_empty() && project_id.is_empty() {
            params.push(("filter", filter_s.as_str()));
        }
        if !parent_id.is_empty() {
            params.push(("parentId", parent_id));
        }
        if !project_id.is_empty() {
            params.push(("project", project_id));
        }
        let val = self.get_json("/documents", &params, None)?;
        let items = val
            .get("items")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|it| {
                        let json_type = it
                            .get("jsonType")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let is_container = it
                            .get("isContainer")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                            || matches!(json_type.as_str(), "folder" | "project");
                        let owner_name = it
                            .get("owner")
                            .and_then(|o| o.get("name"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let default_workspace_id = it
                            .get("defaultWorkspace")
                            .and_then(|w| w.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let thumbnail_url = it
                            .get("thumbnail")
                            .and_then(|t| t.get("href"))
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        DocumentItem {
                            id: it
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            name: it
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            description: it
                                .get("description")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            owner_name,
                            modified_at: it
                                .get("modifiedAt")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            default_workspace_id,
                            is_container,
                            json_type,
                            thumbnail_url,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let next_offset = parse_next_offset(val.get("next").and_then(Value::as_str));
        let href = val
            .get("href")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        Ok(DocumentPage {
            items,
            next_offset,
            href,
        })
    }

    pub fn get_document(&self, did: &str) -> Result<DocumentDetail, OnshapeClientError> {
        let path = format!("/documents/{}", percent_encode_segment(did));
        let val = self.get_json(&path, &[], None)?;
        let dw = val.get("defaultWorkspace");
        Ok(DocumentDetail {
            id: val
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or(did)
                .to_string(),
            name: val
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            description: val
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            owner_name: val
                .get("owner")
                .and_then(|o| o.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            default_workspace_id: dw
                .and_then(|w| w.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            default_workspace_name: dw
                .and_then(|w| w.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            modified_at: val
                .get("modifiedAt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        })
    }

    pub fn list_workspaces(&self, did: &str) -> Result<Vec<WorkspaceInfo>, OnshapeClientError> {
        let path = format!("/documents/d/{}/workspaces", percent_encode_segment(did));
        let val = self.get_json(&path, &[], None)?;
        let out = val
            .as_array()
            .map(|arr| {
                arr.iter()
                    .map(|w| WorkspaceInfo {
                        id: w
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        name: w
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        is_read_only: w
                            .get("isReadOnly")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        description: w
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        microversion: w
                            .get("microversion")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(out)
    }

    pub fn list_versions(&self, did: &str) -> Result<Vec<VersionInfo>, OnshapeClientError> {
        let path = format!("/documents/d/{}/versions", percent_encode_segment(did));
        let val = self.get_json(&path, &[], None)?;
        let out = val
            .as_array()
            .map(|arr| {
                arr.iter()
                    .map(|v| VersionInfo {
                        id: v
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        name: v
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        description: v
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        created_at: v
                            .get("createdAt")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        microversion: v
                            .get("microversion")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(out)
    }

    pub fn current_microversion(
        &self,
        did: &str,
        wvm: WvmType,
        wvm_id: &str,
        refresh: bool,
    ) -> Result<String, OnshapeClientError> {
        if matches!(wvm, WvmType::Version | WvmType::Microversion) {
            return Ok(format!("{}:{wvm_id}", wvm.as_str()));
        }
        let map_key = format!("{did}/{}/{wvm_id}", wvm.as_str());
        if !refresh && let Some(cached) = self.microversions.lock().get(&map_key).cloned() {
            return Ok(cached);
        }
        let path = format!(
            "/documents/d/{}/{}/{}/currentmicroversion",
            percent_encode_segment(did),
            wvm.as_str(),
            percent_encode_segment(wvm_id)
        );
        let val = self.get_json(&path, &[], None)?;
        let mv = format!(
            "m:{}",
            val.get("microversion")
                .and_then(Value::as_str)
                .unwrap_or("")
        );
        self.microversions.lock().insert(map_key, mv.clone());
        Ok(mv)
    }

    pub fn list_elements(
        &self,
        res: &OnshapeResourceRef,
    ) -> Result<Vec<ElementInfo>, OnshapeClientError> {
        self.list_elements_of_type(res, "")
    }

    pub fn list_elements_of_type(
        &self,
        res: &OnshapeResourceRef,
        element_type: &str,
    ) -> Result<Vec<ElementInfo>, OnshapeClientError> {
        let path = format!(
            "/documents/d/{}/{}/elements",
            percent_encode_segment(&res.document_id),
            res.wvm_segment()
        );
        let params: Vec<(&str, &str)> = if element_type.is_empty() {
            vec![]
        } else {
            vec![("elementType", element_type)]
        };
        let val = self.get_json(&path, &params, None)?;
        let out = val
            .as_array()
            .map(|arr| {
                arr.iter()
                    .map(|item| ElementInfo {
                        id: item
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        name: item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        element_type: item
                            .get("elementType")
                            .and_then(Value::as_str)
                            .unwrap_or(element_type)
                            .to_string(),
                        data_type: item
                            .get("dataType")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        thumbnail_url: item
                            .get("thumbnailInfo")
                            .and_then(|t| t.get("sizes"))
                            .and_then(Value::as_array)
                            .and_then(|s| s.first())
                            .and_then(|s| s.get("href"))
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        microversion_id: item
                            .get("microversionId")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(out)
    }

    pub fn list_parts(
        &self,
        res: &OnshapeResourceRef,
    ) -> Result<Vec<PartSummary>, OnshapeClientError> {
        let path = format!(
            "/parts/d/{}/{}/e/{}",
            percent_encode_segment(&res.document_id),
            res.wvm_segment(),
            percent_encode_segment(&res.element_id),
        );
        let mut params = Vec::new();
        if !res.configuration.is_empty() {
            params.push(("configuration", res.configuration.as_str()));
        }
        if !res.link_document_id.is_empty() {
            params.push(("linkDocumentId", res.link_document_id.as_str()));
        }
        let val = self.get_json(&path, &params, None)?;
        let out = val
            .as_array()
            .map(|arr| {
                arr.iter()
                    .map(|item| {
                        let body_type = item
                            .get("bodyType")
                            .and_then(Value::as_str)
                            .unwrap_or("solid")
                            .to_string();
                        let is_solid = body_type.eq_ignore_ascii_case("solid");
                        let material = item
                            .get("material")
                            .and_then(|m| m.get("displayName").or_else(|| m.get("name")))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        PartSummary {
                            part_id: item
                                .get("partId")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            name: item
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            body_type,
                            is_solid,
                            is_hidden: item
                                .get("isHidden")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            is_standard_content: item
                                .get("isStandardContent")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            material,
                            color_rgba: parse_color_rgba(item),
                            description: item
                                .get("description")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            part_number: item
                                .get("partNumber")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            configuration: item
                                .get("configurationId")
                                .and_then(Value::as_str)
                                .unwrap_or(&res.configuration)
                                .to_string(),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(out)
    }

    fn part_path(&self, res: &OnshapeResourceRef, part_id: &str, suffix: &str) -> String {
        format!(
            "/parts/d/{}/{}/e/{}/partid/{}/{suffix}",
            percent_encode_segment(&res.document_id),
            res.wvm_segment(),
            percent_encode_segment(&res.element_id),
            percent_encode_segment(part_id),
        )
    }

    fn part_cache_key(
        &self,
        what: &str,
        res: &OnshapeResourceRef,
        part_id: &str,
        mv: &str,
    ) -> Option<String> {
        if mv.is_empty() {
            return None;
        }
        Some(format!(
            "{what}|{}|{mv}|{}|{part_id}|{}|{}",
            res.document_id, res.element_id, res.configuration, res.link_document_id
        ))
    }

    pub fn fetch_part_bodies(
        &self,
        res: &OnshapeResourceRef,
        part_id: &str,
    ) -> Result<Value, OnshapeClientError> {
        let mv = self
            .current_microversion(&res.document_id, res.wvm_type, &res.wvm_id, false)
            .unwrap_or_default();
        let path = self.part_path(res, part_id, "bodydetails");
        let mut params = vec![("includeGeometricData", "true")];
        if !res.configuration.is_empty() {
            params.push(("configuration", res.configuration.as_str()));
        }
        if !res.link_document_id.is_empty() {
            params.push(("linkDocumentId", res.link_document_id.as_str()));
        }
        let ck = self.part_cache_key("bodydetails", res, part_id, &mv);
        self.get_json(&path, &params, ck.as_deref())
    }

    pub fn fetch_mass_properties(
        &self,
        res: &OnshapeResourceRef,
        part_id: &str,
    ) -> Result<Option<f64>, OnshapeClientError> {
        let mv = self
            .current_microversion(&res.document_id, res.wvm_type, &res.wvm_id, false)
            .unwrap_or_default();
        let path = self.part_path(res, part_id, "massproperties");
        let mut params = Vec::new();
        if !res.configuration.is_empty() {
            params.push(("configuration", res.configuration.as_str()));
        }
        if !res.link_document_id.is_empty() {
            params.push(("linkDocumentId", res.link_document_id.as_str()));
        }
        let ck = self.part_cache_key("massproperties", res, part_id, &mv);
        let val = self.get_json(&path, &params, ck.as_deref())?;
        Ok(extract_mass_volume_m3(&val, part_id))
    }

    pub fn fetch_tessellated_edges(
        &self,
        res: &OnshapeResourceRef,
        part_id: &str,
        edge_ids: &[String],
        chord_tol_mm: f64,
    ) -> Result<BTreeMap<String, Vec<[f64; 3]>>, OnshapeClientError> {
        if edge_ids.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut sorted = edge_ids.to_vec();
        sorted.sort();
        let chord_m = format!("{:.8}", chord_tol_mm.max(1e-4) / 1000.0);
        let path = self.part_path(res, part_id, "tessellatededges");
        let mut params: Vec<(&str, &str)> = vec![("chordTolerance", &chord_m)];
        for eid in &sorted {
            params.push(("edgeId", eid.as_str()));
        }
        if !res.configuration.is_empty() {
            params.push(("configuration", res.configuration.as_str()));
        }
        if !res.link_document_id.is_empty() {
            params.push(("linkDocumentId", res.link_document_id.as_str()));
        }
        let val = self.get_json(&path, &params, None)?;
        let mut map = BTreeMap::new();
        if let Some(bodies) = val.get("bodies").and_then(Value::as_array) {
            for b in bodies {
                if let Some(edges) = b.get("edges").and_then(Value::as_array) {
                    for e in edges {
                        let Some(eid) = e.get("id").and_then(Value::as_str) else {
                            continue;
                        };
                        let pts: Vec<[f64; 3]> = e
                            .get("vertices")
                            .and_then(Value::as_array)
                            .map(|vs| {
                                vs.iter()
                                    .filter_map(|v| {
                                        if let Some(obj) = v.as_object() {
                                            Some([
                                                obj.get("x")?.as_f64()?,
                                                obj.get("y")?.as_f64()?,
                                                obj.get("z")?.as_f64()?,
                                            ])
                                        } else {
                                            let a = v.as_array()?;
                                            Some([
                                                a.first()?.as_f64()?,
                                                a.get(1)?.as_f64()?,
                                                a.get(2)?.as_f64()?,
                                            ])
                                        }
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        if pts.len() >= 2 {
                            map.insert(eid.to_string(), pts);
                        }
                    }
                }
            }
        }
        Ok(map)
    }

    /// Fetch a small isometric shaded PNG thumbnail for a part via `/shadedviews`.
    /// Returns `Ok(None)` gracefully when the server returns no image or 404.
    pub fn fetch_part_thumbnail_png(
        &self,
        res: &OnshapeResourceRef,
        part_id: &str,
        px: u32,
    ) -> Result<Option<Vec<u8>>, OnshapeClientError> {
        let size = px.clamp(32, 512).to_string();
        let path = self.part_path(res, part_id, "shadedviews");
        let mut params = vec![
            ("viewMatrix", "isometric"),
            ("outputHeight", size.as_str()),
            ("outputWidth", size.as_str()),
            ("pixelSize", "0"),
        ];
        if !res.configuration.is_empty() {
            params.push(("configuration", res.configuration.as_str()));
        }
        if !res.link_document_id.is_empty() {
            params.push(("linkDocumentId", res.link_document_id.as_str()));
        }
        let val = match self.get_json(&path, &params, None) {
            Ok(v) => v,
            Err(OnshapeClientError::NotFound(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        let first = val
            .get("images")
            .and_then(Value::as_array)
            .and_then(|imgs| imgs.first())
            .and_then(|entry| {
                entry
                    .as_str()
                    .or_else(|| entry.as_array()?.first()?.as_str())
            });
        let Some(b64) = first else {
            return Ok(None);
        };
        Ok(BASE64.decode(b64.trim()).ok())
    }

    pub fn fetch_bom(&self, res: &OnshapeResourceRef) -> Result<Value, OnshapeClientError> {
        let path = format!(
            "/assemblies/d/{}/{}/e/{}/bom",
            percent_encode_segment(&res.document_id),
            res.wvm_segment(),
            percent_encode_segment(&res.element_id),
        );
        let mut params = vec![("indented", "false"), ("onlyVisibleColumns", "false")];
        if !res.configuration.is_empty() {
            params.push(("configuration", res.configuration.as_str()));
        }
        if !res.link_document_id.is_empty() {
            params.push(("linkDocumentId", res.link_document_id.as_str()));
        }
        self.get_json(&path, &params, None)
    }
}

/// Extract solid volume (m³) from an Onshape `BTMassPropertiesBulkInfo` JSON response.
pub fn extract_mass_volume_m3(resp: &Value, part_id: &str) -> Option<f64> {
    let bodies = resp.get("bodies")?.as_object()?;
    let b = bodies.get(part_id).or_else(|| bodies.values().next())?;
    let vol = b.get("volume")?;
    if let Some(arr) = vol.as_array() {
        arr.first()?.as_f64().filter(|v| *v > 0.0 && v.is_finite())
    } else {
        vol.as_f64().filter(|v| *v > 0.0 && v.is_finite())
    }
}
