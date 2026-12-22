//! HTTPS Onshape REST API DTOs and allowlisted client implementation.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;
use thiserror::Error;
use ureq::tls::{TlsConfig, TlsProvider};

pub const DEFAULT_BASE_URL: &str = "https://cad.onshape.com";
const API_PATH: &str = "/api/v17";

#[derive(Debug, Error)]
pub enum OnshapeClientError {
    #[error("HTTPS required: {0}")]
    InsecureUrl(String),
    #[error("HTTP error {status}: {message}")]
    Http { status: u16, message: String },
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnshapeCredentials {
    pub access_key: String,
    pub secret_key: String,
    pub base_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnshapeDocumentRef {
    pub document_id: String,
    pub workspace_id: String,
    pub element_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnshapeElementSummary {
    pub id: String,
    pub name: String,
    pub element_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnshapePartSummary {
    pub part_id: String,
    pub body_type: String,
    pub name: String,
    pub material: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OnshapeBodyExportDto {
    pub bodies: Vec<Value>,
}

fn validate_and_normalize_base_url(raw: &str) -> Result<String, OnshapeClientError> {
    let trimmed = raw.trim().trim_end_matches('/');
    let Some(rest) = trimmed.strip_prefix("https://") else {
        return Err(OnshapeClientError::InsecureUrl(raw.to_string()));
    };
    if rest.is_empty() || rest.contains('@') || rest.contains('?') || rest.contains('#') {
        return Err(OnshapeClientError::InsecureUrl(format!(
            "invalid HTTPS base URL: {raw}"
        )));
    }
    if rest.contains('/') {
        return Err(OnshapeClientError::InsecureUrl(format!(
            "HTTPS base URL must not contain a path: {raw}"
        )));
    }
    let (host_raw, port_opt) = match rest.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (rest, None),
    };
    let host = host_raw.to_ascii_lowercase();
    if host.is_empty() || host.contains("..") || host.chars().any(char::is_whitespace) {
        return Err(OnshapeClientError::InsecureUrl(format!(
            "invalid HTTPS host: {raw}"
        )));
    }
    let allowed = host == "cad.onshape.com"
        || (host.ends_with(".onshape.com")
            && host.len() > ".onshape.com".len()
            && !host.starts_with('.'));
    if !allowed {
        return Err(OnshapeClientError::InsecureUrl(format!(
            "HTTPS host not in *.onshape.com allowlist: {host}"
        )));
    }
    if let Some(port_s) = port_opt {
        if port_s.is_empty() || port_s.parse::<u16>().is_err() {
            return Err(OnshapeClientError::InsecureUrl(format!(
                "invalid HTTPS port in URL: {raw}"
            )));
        }
        Ok(format!("https://{host}:{port_s}"))
    } else {
        Ok(format!("https://{host}"))
    }
}

fn percent_encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            let hi = (b >> 4) & 0x0F;
            let lo = b & 0x0F;
            let hex = |n: u8| {
                if n < 10 {
                    (b'0' + n) as char
                } else {
                    (b'A' + (n - 10)) as char
                }
            };
            out.push(hex(hi));
            out.push(hex(lo));
        }
    }
    out
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i];
        let b1 = if i + 1 < input.len() { input[i + 1] } else { 0 };
        let b2 = if i + 2 < input.len() { input[i + 2] } else { 0 };
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if i + 1 < input.len() {
            out.push(TABLE[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < input.len() {
            out.push(TABLE[(b2 & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

/// Parse an Onshape document URL (`https://<host>.onshape.com/documents/<did>/w/<wid>/e/<eid>`).
pub fn parse_document_url(url: &str) -> Result<OnshapeDocumentRef, OnshapeClientError> {
    let trimmed = url.trim();
    let Some(rest) = trimmed.strip_prefix("https://") else {
        return Err(OnshapeClientError::InsecureUrl(url.to_string()));
    };
    let (authority, path_and_query) = rest
        .split_once('/')
        .ok_or_else(|| OnshapeClientError::InsecureUrl(format!("missing document path: {url}")))?;
    let _ = validate_and_normalize_base_url(&format!("https://{authority}"))?;
    let path = path_and_query
        .split(['?', '#'])
        .next()
        .unwrap_or(path_and_query);
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() >= 6
        && segs[0] == "documents"
        && (segs[2] == "w" || segs[2] == "v" || segs[2] == "m")
        && segs[4] == "e"
    {
        Ok(OnshapeDocumentRef {
            document_id: segs[1].to_string(),
            workspace_id: segs[3].to_string(),
            element_id: segs[5].to_string(),
        })
    } else {
        Err(OnshapeClientError::Http {
            status: 400,
            message: format!("unrecognized Onshape document URL format: {url}"),
        })
    }
}

#[derive(Debug, Clone)]
pub struct OnshapeClient {
    creds: OnshapeCredentials,
}

impl OnshapeClient {
    pub fn new(mut creds: OnshapeCredentials) -> Result<Self, OnshapeClientError> {
        let normalized = validate_and_normalize_base_url(&creds.base_url)?;
        creds.base_url = normalized;
        Ok(Self { creds })
    }

    pub fn base_url(&self) -> &str {
        &self.creds.base_url
    }

    fn auth_header(&self) -> String {
        let raw = format!("{}:{}", self.creds.access_key, self.creds.secret_key);
        format!("Basic {}", base64_encode(raw.as_bytes()))
    }

    fn get_json(&self, url: &str) -> Result<Value, OnshapeClientError> {
        let config = ureq::Agent::config_builder()
            .tls_config(TlsConfig::builder().provider(TlsProvider::Rustls).build())
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build();
        let agent: ureq::Agent = config.into();
        let mut resp = agent
            .get(url)
            .header("Accept", "application/json")
            .header("Authorization", &self.auth_header())
            .call()
            .map_err(|e| OnshapeClientError::Http {
                status: 0,
                message: e.to_string(),
            })?;
        let status = resp.status().as_u16();
        let body_text = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| OnshapeClientError::Http {
                status,
                message: e.to_string(),
            })?;
        if status >= 400 {
            return Err(OnshapeClientError::Http {
                status,
                message: body_text.chars().take(300).collect(),
            });
        }
        let val: Value = serde_json::from_str(&body_text)?;
        Ok(val)
    }

    pub fn fetch_part_bodies(
        &self,
        doc: &OnshapeDocumentRef,
        part_id: &str,
    ) -> Result<OnshapeBodyExportDto, OnshapeClientError> {
        let url = format!(
            "{}{}/parts/d/{}/w/{}/e/{}/partid/{}/bodydetails?includeGeometricData=true",
            self.creds.base_url,
            API_PATH,
            percent_encode_segment(&doc.document_id),
            percent_encode_segment(&doc.workspace_id),
            percent_encode_segment(&doc.element_id),
            percent_encode_segment(part_id),
        );
        let val = self.get_json(&url)?;
        let bodies = val
            .get("bodies")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(OnshapeBodyExportDto { bodies })
    }

    pub fn fetch_elements(
        &self,
        doc: &OnshapeDocumentRef,
        element_type: &str,
    ) -> Result<Vec<OnshapeElementSummary>, OnshapeClientError> {
        let url = format!(
            "{}{}/documents/d/{}/w/{}/elements?elementType={}",
            self.creds.base_url,
            API_PATH,
            percent_encode_segment(&doc.document_id),
            percent_encode_segment(&doc.workspace_id),
            percent_encode_segment(element_type),
        );
        let val = self.get_json(&url)?;
        let mut out = Vec::new();
        if let Some(arr) = val.as_array() {
            for item in arr {
                out.push(OnshapeElementSummary {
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
                });
            }
        }
        Ok(out)
    }

    pub fn fetch_parts(
        &self,
        doc: &OnshapeDocumentRef,
    ) -> Result<Vec<OnshapePartSummary>, OnshapeClientError> {
        let url = format!(
            "{}{}/parts/d/{}/w/{}/e/{}",
            self.creds.base_url,
            API_PATH,
            percent_encode_segment(&doc.document_id),
            percent_encode_segment(&doc.workspace_id),
            percent_encode_segment(&doc.element_id),
        );
        let val = self.get_json(&url)?;
        let mut out = Vec::new();
        if let Some(arr) = val.as_array() {
            for item in arr {
                let material = item
                    .get("material")
                    .and_then(|m| m.get("displayName").or_else(|| m.get("name")))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                out.push(OnshapePartSummary {
                    part_id: item
                        .get("partId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    body_type: item
                        .get("bodyType")
                        .and_then(Value::as_str)
                        .unwrap_or("solid")
                        .to_string(),
                    name: item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    material,
                });
            }
        }
        Ok(out)
    }

    pub fn fetch_bom(&self, doc: &OnshapeDocumentRef) -> Result<Value, OnshapeClientError> {
        let url = format!(
            "{}{}/assemblies/d/{}/w/{}/e/{}/bom?indented=false&onlyVisibleColumns=false",
            self.creds.base_url,
            API_PATH,
            percent_encode_segment(&doc.document_id),
            percent_encode_segment(&doc.workspace_id),
            percent_encode_segment(&doc.element_id),
        );
        self.get_json(&url)
    }
}
