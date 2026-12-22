//! One-time Onshape authentication, credential storage (`SecretStore` + `ConfigService`),
//! session verification DTOs, and pure-Rust HMAC-SHA256 / Basic request signing.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use hmac::{Hmac, KeyInit, Mac};
use mlaser_notify::secrets::{SecretError, SecretStore};
use mlaser_services::config::{ConfigError, ConfigService};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

pub const DEFAULT_BASE_URL: &str = "https://cad.onshape.com";
pub const DEFAULT_API_VERSION: &str = "v6";

pub const SECRET_ACCESS_KEY: &str = "onshape.access_key";
pub const SECRET_SECRET_KEY: &str = "onshape.secret_key";

pub const CFG_BASE_URL: &str = "onshape.base_url";
pub const CFG_API_VERSION: &str = "onshape.api_version";
pub const CFG_AUTH_MODE: &str = "onshape.auth_mode";
pub const CFG_USER_EMAIL: &str = "onshape.user_email";
pub const CFG_USER_NAME: &str = "onshape.user_name";
pub const CFG_DEFAULT_DOC_FILTER: &str = "onshape.default_doc_filter";
pub const CFG_FACE_SELECTION_MODE: &str = "onshape.face_selection_mode";
pub const CFG_RECENT_DOCS: &str = "onshape.recent_docs";
pub const CFG_MATERIAL_MAP: &str = "onshape.material_map";
pub const CFG_FACE_OVERRIDES: &str = "onshape.face_overrides";

static NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Error)]
pub enum OnshapeAuthError {
    #[error("secret store error: {0}")]
    Secret(#[from] SecretError),
    #[error("config error: {0}")]
    Config(#[from] ConfigError),
    #[error("access key and secret key must both be non-empty")]
    EmptyKeys,
}

/// Authentication scheme for Onshape REST API calls.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnshapeAuthMode {
    /// Onshape HMAC-SHA256 request signing (`On-Nonce`, RFC-2822 `Date`, `Authorization: On ...`).
    /// Keeps the secret key off the wire.
    #[default]
    HmacSha256,
    /// HTTP Basic auth (`Authorization: Basic base64(access:secret)`), compatible with legacy
    /// proxies and the Python reference.
    Basic,
}

impl OnshapeAuthMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HmacSha256 => "hmac_sha256",
            Self::Basic => "basic",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "basic" => Self::Basic,
            _ => Self::HmacSha256,
        }
    }
}

/// Onshape API credentials. Intentionally does **not** derive `Serialize` and redacts
/// `secret_key` in [`fmt::Debug`] to prevent accidental leakage into logs or config files.
#[derive(Clone, PartialEq, Eq)]
pub struct OnshapeCredentials {
    pub access_key: String,
    pub secret_key: String,
    pub base_url: String,
    pub api_version: String,
    pub auth_mode: OnshapeAuthMode,
}

impl fmt::Debug for OnshapeCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OnshapeCredentials")
            .field("access_key", &self.access_key)
            .field("secret_key", &"[REDACTED]")
            .field("base_url", &self.base_url)
            .field("api_version", &self.api_version)
            .field("auth_mode", &self.auth_mode)
            .finish()
    }
}

impl OnshapeCredentials {
    pub fn new(access_key: impl Into<String>, secret_key: impl Into<String>) -> Self {
        Self {
            access_key: access_key.into().trim().to_string(),
            secret_key: secret_key.into().trim().to_string(),
            base_url: DEFAULT_BASE_URL.to_string(),
            api_version: DEFAULT_API_VERSION.to_string(),
            auth_mode: OnshapeAuthMode::HmacSha256,
        }
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim().to_string();
        self
    }

    pub fn with_api_version(mut self, api_version: impl Into<String>) -> Self {
        self.api_version = normalize_api_version(&api_version.into());
        self
    }

    pub fn with_auth_mode(mut self, mode: OnshapeAuthMode) -> Self {
        self.auth_mode = mode;
        self
    }
}

/// Normalize an API version string (e.g. `"/api/v6"`, `"V6"`, `""`) into `"v6"`.
pub fn normalize_api_version(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_matches('/')
        .strip_prefix("api/")
        .unwrap_or_else(|| raw.trim().trim_matches('/'))
        .trim_matches('/');
    let cleaned: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    if cleaned.is_empty() {
        DEFAULT_API_VERSION.to_string()
    } else if cleaned.starts_with('v') {
        cleaned
    } else {
        format!("v{cleaned}")
    }
}

/// Account metadata returned by `GET /api/{ver}/users/sessioninfo`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnshapeSessionInfo {
    pub user_id: String,
    pub name: String,
    pub email: String,
    pub company_name: String,
}

impl OnshapeSessionInfo {
    pub fn from_json(val: &Value) -> Self {
        let user_id = val
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let name = val
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let email = val
            .get("email")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let company_name = val
            .get("company")
            .and_then(|c| c.get("name"))
            .or_else(|| val.get("companyName"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        Self {
            user_id,
            name,
            email,
            company_name,
        }
    }

    pub fn display_label(&self) -> String {
        if !self.name.is_empty() && !self.email.is_empty() {
            format!("{} ({})", self.name, self.email)
        } else if !self.name.is_empty() {
            self.name.clone()
        } else if !self.email.is_empty() {
            self.email.clone()
        } else {
            "Connected".to_string()
        }
    }
}

/// Persistent one-time credential manager backed by [`SecretStore`] (API keys) and
/// [`ConfigService`] (non-secret server URL, API version, auth mode, cached account label).
pub struct OnshapeCredentialStore {
    secrets: Arc<SecretStore>,
}

impl OnshapeCredentialStore {
    pub fn new(secrets: Arc<SecretStore>) -> Self {
        Self { secrets }
    }

    pub fn backend(&self) -> &'static str {
        self.secrets.backend()
    }

    pub fn has_saved_credentials(&self) -> bool {
        self.secrets.has(SECRET_ACCESS_KEY) && self.secrets.has(SECRET_SECRET_KEY)
    }

    /// Load saved credentials from `SecretStore` paired with non-secret settings from `ConfigService`.
    pub fn load(&self, config: &ConfigService) -> Option<OnshapeCredentials> {
        let access_key = self.secrets.get(SECRET_ACCESS_KEY);
        let secret_key = self.secrets.get(SECRET_SECRET_KEY);
        if access_key.is_empty() || secret_key.is_empty() {
            return None;
        }
        let base_url = config
            .get(CFG_BASE_URL)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(DEFAULT_BASE_URL)
            .trim()
            .to_string();
        let api_version = config
            .get(CFG_API_VERSION)
            .and_then(Value::as_str)
            .map(normalize_api_version)
            .unwrap_or_else(|| DEFAULT_API_VERSION.to_string());
        let auth_mode = config
            .get(CFG_AUTH_MODE)
            .and_then(Value::as_str)
            .map(OnshapeAuthMode::parse)
            .unwrap_or_default();
        Some(OnshapeCredentials {
            access_key,
            secret_key,
            base_url,
            api_version,
            auth_mode,
        })
    }

    /// Persist credentials into `SecretStore` and non-secret connection preferences into `ConfigService`.
    pub fn save(
        &self,
        creds: &OnshapeCredentials,
        config: &mut ConfigService,
    ) -> Result<(), OnshapeAuthError> {
        let ak = creds.access_key.trim();
        let sk = creds.secret_key.trim();
        if ak.is_empty() || sk.is_empty() {
            return Err(OnshapeAuthError::EmptyKeys);
        }
        config.register_onshape_defaults();
        self.secrets.set(SECRET_ACCESS_KEY, ak)?;
        self.secrets.set(SECRET_SECRET_KEY, sk)?;
        let base_url = if creds.base_url.trim().is_empty() {
            DEFAULT_BASE_URL.to_string()
        } else {
            creds.base_url.trim().trim_end_matches('/').to_string()
        };
        let api_ver = normalize_api_version(&creds.api_version);
        config.set(CFG_BASE_URL, Value::String(base_url))?;
        config.set(CFG_API_VERSION, Value::String(api_ver))?;
        config.set(
            CFG_AUTH_MODE,
            Value::String(creds.auth_mode.as_str().to_string()),
        )?;
        Ok(())
    }

    /// Persist non-secret verified account metadata for instant logged-in display across launches.
    pub fn save_session_metadata(
        &self,
        info: &OnshapeSessionInfo,
        config: &mut ConfigService,
    ) -> Result<(), OnshapeAuthError> {
        config.register_onshape_defaults();
        config.set(CFG_USER_NAME, Value::String(info.name.clone()))?;
        config.set(CFG_USER_EMAIL, Value::String(info.email.clone()))?;
        Ok(())
    }

    /// Return cached `(name, email)` from the last verified session, if present.
    pub fn saved_session_label(&self, config: &ConfigService) -> Option<(String, String)> {
        let name = config
            .get(CFG_USER_NAME)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let email = config
            .get(CFG_USER_EMAIL)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if name.is_empty() && email.is_empty() {
            None
        } else {
            Some((name, email))
        }
    }

    /// Remove stored API keys from `SecretStore` and clear cached session metadata in `ConfigService`.
    pub fn sign_out(&self, config: &mut ConfigService) -> Result<(), OnshapeAuthError> {
        config.register_onshape_defaults();
        self.secrets.delete(SECRET_ACCESS_KEY)?;
        self.secrets.delete(SECRET_SECRET_KEY)?;
        config.set(CFG_USER_NAME, Value::String(String::new()))?;
        config.set(CFG_USER_EMAIL, Value::String(String::new()))?;
        Ok(())
    }
}

/// Generate a 25-character alphanumeric Onshape `On-Nonce` using OS-seeded entropy.
pub fn generate_nonce() -> String {
    const ALPHABET: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut hasher = Sha256::new();
    for _ in 0..2 {
        let rs = RandomState::new();
        let mut h = rs.build_hasher();
        h.write_u64(NONCE_COUNTER.fetch_add(1, Ordering::Relaxed));
        hasher.update(h.finish().to_le_bytes());
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    hasher.update(nanos.to_le_bytes());
    let digest = hasher.finalize();
    digest
        .iter()
        .take(25)
        .map(|&b| ALPHABET[(b as usize) % ALPHABET.len()] as char)
        .collect()
}

/// Format a UTC [`SystemTime`] as RFC 2822 / HTTP-date (e.g. `"Tue, 22 Dec 2026 21:35:00 GMT"`).
pub fn format_rfc2822_utc(now: SystemTime) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days_since_epoch = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3_600;
    let min = (sod % 3_600) / 60;
    let sec = sod % 60;
    let dow = DAYS[days_since_epoch.rem_euclid(7) as usize];

    // Howard Hinnant's civil-from-days algorithm
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    let mon = MONTHS[(m - 1) as usize];
    format!("{dow}, {d:02} {mon} {y:04} {hour:02}:{min:02}:{sec:02} GMT")
}

/// Compute Onshape's `Authorization: On <access_key>:<base64(hmac_sha256)>` header value.
pub fn sign_onshape_hmac(
    creds: &OnshapeCredentials,
    method: &str,
    path: &str,
    query: &str,
    content_type: &str,
    nonce: &str,
    date_rfc2822: &str,
) -> String {
    let canonical = format!("{method}\n{nonce}\n{date_rfc2822}\n{content_type}\n{path}\n{query}\n")
        .to_ascii_lowercase();
    let mut mac =
        Hmac::<Sha256>::new_from_slice(creds.secret_key.as_bytes()).expect("HMAC accepts any key");
    mac.update(canonical.as_bytes());
    let sig = BASE64.encode(mac.finalize().into_bytes());
    format!("On {}:{}", creds.access_key, sig)
}

/// Build the HTTP authentication headers for a request.
pub fn build_auth_headers(
    creds: &OnshapeCredentials,
    method: &str,
    path: &str,
    query: &str,
    content_type: &str,
) -> Vec<(String, String)> {
    match creds.auth_mode {
        OnshapeAuthMode::HmacSha256 => {
            let nonce = generate_nonce();
            let date = format_rfc2822_utc(SystemTime::now());
            let auth = sign_onshape_hmac(creds, method, path, query, content_type, &nonce, &date);
            let mut headers = vec![
                ("On-Nonce".to_string(), nonce),
                ("Date".to_string(), date),
                ("Authorization".to_string(), auth),
            ];
            if !content_type.is_empty() {
                headers.push(("Content-Type".to_string(), content_type.to_string()));
            }
            headers
        }
        OnshapeAuthMode::Basic => {
            let raw = format!("{}:{}", creds.access_key, creds.secret_key);
            let mut headers = vec![(
                "Authorization".to_string(),
                format!("Basic {}", BASE64.encode(raw.as_bytes())),
            )];
            if !content_type.is_empty() {
                headers.push(("Content-Type".to_string(), content_type.to_string()));
            }
            headers
        }
    }
}
