//! Standalone Onshape REST API client (configurable `/api/{ver}`, default `v6`),
//! abstracted over [`HttpTransport`] so the exact same allowlisted client runs on both
//! zero-WASI `wasm32-unknown-unknown` (`host-http`) and native Rust (`UreqTransport` / mocks).

use crate::auth::{
    OnshapeCredentials, OnshapeSessionInfo, build_auth_headers, normalize_api_version,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use thiserror::Error;

const MAX_REDIRECTS: usize = 5;

/// Raw HTTP response returned by an [`HttpTransport`] implementation.
#[derive(Debug, Clone, Default)]
pub struct RawHttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl RawHttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }
}

/// Transport abstraction allowing `host-http` on Wasm and `ureq` or mocks on native.
pub trait HttpTransport {
    fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<&[u8]>,
    ) -> Result<RawHttpResponse, String>;
}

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
            Self::MyDocuments => "My Docs",
            Self::CreatedByMe => "Created",
            Self::SharedWithMe => "Shared",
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

pub fn validate_and_normalize_base_url(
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

fn validate_redirect(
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

/// Zero-WASI Onshape REST client parameterized by [`HttpTransport`].
pub struct OnshapeClient<'a, T: HttpTransport + ?Sized> {
    creds: OnshapeCredentials,
    transport: &'a T,
    allow_localhost: bool,
    now_unix_secs: u64,
}

impl<'a, T: HttpTransport + ?Sized> OnshapeClient<'a, T> {
    pub fn new(
        mut creds: OnshapeCredentials,
        transport: &'a T,
        now_unix_secs: u64,
        allow_localhost: bool,
    ) -> Result<Self, OnshapeClientError> {
        creds.base_url = validate_and_normalize_base_url(&creds.base_url, allow_localhost)?;
        creds.api_version = normalize_api_version(&creds.api_version);
        Ok(Self {
            creds,
            transport,
            allow_localhost,
            now_unix_secs,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.creds.base_url
    }

    pub fn api_prefix(&self) -> String {
        format!("/api/{}", self.creds.api_version)
    }

    fn get_json(
        &self,
        rel_path: &str,
        params: &[(&str, &str)],
    ) -> Result<Value, OnshapeClientError> {
        let mut origin = self.creds.base_url.clone();
        let mut path = format!("{}{}", self.api_prefix(), rel_path);
        let mut query = encode_query(params);

        for _ in 0..=MAX_REDIRECTS {
            let url = if query.is_empty() {
                format!("{origin}{path}")
            } else {
                format!("{origin}{path}?{query}")
            };
            let content_type = "application/json";
            let mut headers = build_auth_headers(
                &self.creds,
                "GET",
                &path,
                &query,
                content_type,
                self.now_unix_secs,
            );
            headers.push(("Accept".to_string(), "application/json".to_string()));
            let resp = self
                .transport
                .request("GET", &url, &headers, None)
                .map_err(OnshapeClientError::Network)?;

            if matches!(resp.status, 301 | 302 | 303 | 307 | 308)
                && let Some(loc) = resp.header("location")
            {
                let (next_origin, next_path, next_query) =
                    validate_redirect(loc, &origin, self.allow_localhost)?;
                origin = next_origin;
                path = next_path;
                query = next_query;
                continue;
            }

            let body_text = resp.text();
            return match resp.status {
                401 | 403 => Err(OnshapeClientError::Auth {
                    status: resp.status,
                    message: parse_error_message(&body_text),
                }),
                404 => Err(OnshapeClientError::NotFound(format!(
                    "{rel_path}: {}",
                    parse_error_message(&body_text)
                ))),
                429 => Err(OnshapeClientError::Quota(parse_error_message(&body_text))),
                s if s >= 400 => Err(OnshapeClientError::Http {
                    status: s,
                    message: parse_error_message(&body_text),
                }),
                _ => Ok(serde_json::from_str(&body_text)?),
            };
        }
        Err(OnshapeClientError::Http {
            status: 310,
            message: "too many redirects".into(),
        })
    }

    pub fn verify_session(&self) -> Result<OnshapeSessionInfo, OnshapeClientError> {
        let val = self.get_json("/users/sessioninfo", &[])?;
        Ok(OnshapeSessionInfo::from_json(&val))
    }

    pub fn list_documents(
        &self,
        filter: DocFilter,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<DocumentPage, OnshapeClientError> {
        let filter_s = filter.api_code().to_string();
        let off_s = offset.to_string();
        let lim_s = limit.clamp(1, 20).to_string();
        let params = vec![
            ("q", query.trim()),
            ("filter", filter_s.as_str()),
            ("sortColumn", "modifiedAt"),
            ("sortOrder", "desc"),
            ("offset", off_s.as_str()),
            ("limit", lim_s.as_str()),
        ];
        let val = self.get_json("/documents", &params)?;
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
        let val = self.get_json(&path, &[])?;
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
        let val = self.get_json(&path, &[])?;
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
        let val = self.get_json(&path, &[])?;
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

    pub fn list_elements(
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
        let val = self.get_json(&path, &params)?;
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
        let val = self.get_json(&path, &params)?;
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

    pub fn fetch_part_bodies(
        &self,
        res: &OnshapeResourceRef,
        part_id: &str,
    ) -> Result<Value, OnshapeClientError> {
        let path = self.part_path(res, part_id, "bodydetails");
        let mut params = vec![("includeGeometricData", "true")];
        if !res.configuration.is_empty() {
            params.push(("configuration", res.configuration.as_str()));
        }
        if !res.link_document_id.is_empty() {
            params.push(("linkDocumentId", res.link_document_id.as_str()));
        }
        self.get_json(&path, &params)
    }

    pub fn fetch_mass_properties(
        &self,
        res: &OnshapeResourceRef,
        part_id: &str,
    ) -> Result<Option<f64>, OnshapeClientError> {
        let path = self.part_path(res, part_id, "massproperties");
        let mut params = Vec::new();
        if !res.configuration.is_empty() {
            params.push(("configuration", res.configuration.as_str()));
        }
        if !res.link_document_id.is_empty() {
            params.push(("linkDocumentId", res.link_document_id.as_str()));
        }
        let val = self.get_json(&path, &params)?;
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
        let val = self.get_json(&path, &params)?;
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
        let val = match self.get_json(&path, &params) {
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
}

/// Native `ureq` transport for tests and non-Wasm callers.
#[cfg(not(target_arch = "wasm32"))]
pub struct UreqTransport {
    agent: ureq::Agent,
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for UreqTransport {
    fn default() -> Self {
        Self::new(std::time::Duration::from_secs(30))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl UreqTransport {
    pub fn new(timeout: std::time::Duration) -> Self {
        let config = ureq::Agent::config_builder()
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .provider(ureq::tls::TlsProvider::Rustls)
                    .build(),
            )
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .max_redirects(0)
            .build();
        Self {
            agent: config.into(),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl HttpTransport for UreqTransport {
    fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<&[u8]>,
    ) -> Result<RawHttpResponse, String> {
        let resp = if method.eq_ignore_ascii_case("POST") {
            let mut req = self.agent.post(url);
            for (k, v) in headers {
                req = req.header(k.as_str(), v.as_str());
            }
            req.send(body.unwrap_or(&[])).map_err(|e| e.to_string())?
        } else {
            let mut req = self.agent.get(url);
            for (k, v) in headers {
                req = req.header(k.as_str(), v.as_str());
            }
            req.call().map_err(|e| e.to_string())?
        };
        let status = resp.status().as_u16();
        let resp_headers: Vec<(String, String)> = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_string())))
            .collect();
        let bytes = resp.into_body().read_to_vec().map_err(|e| e.to_string())?;
        Ok(RawHttpResponse {
            status,
            headers: resp_headers,
            body: bytes,
        })
    }
}
