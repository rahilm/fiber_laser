//! Standalone Onshape authentication, credential/config persistence traits (zero-WASI),
//! session metadata, and pure-Rust HMAC-SHA256 / Basic request signing.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use thiserror::Error;

pub const DEFAULT_BASE_URL: &str = "https://cad.onshape.com";
pub const DEFAULT_API_VERSION: &str = "v6";

pub const SECRET_ACCESS_KEY: &str = "access_key";
pub const SECRET_SECRET_KEY: &str = "secret_key";
pub const CFG_SESSION_KEY: &str = "plugin.onshape.session";
pub const HOST_NOW_UNIX_SECS_KEY: &str = "__host.now_unix_secs";
pub const HOST_RANDOM_HEX_KEY: &str = "__host.random_hex";

static NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Error)]
pub enum OnshapeAuthError {
    #[error("secret store error: {0}")]
    Secret(String),
    #[error("config error: {0}")]
    Config(String),
    #[error("access key and secret key must both be non-empty")]
    EmptyKeys,
}

/// Abstract secret storage (`host-secrets` on Wasm, in-memory or file store on native tests).
pub trait KeyValueSecrets {
    fn get_secret(&self, name: &str) -> Result<Option<String>, String>;
    fn set_secret(&self, name: &str, value: &str) -> Result<(), String>;
}

/// Abstract configuration storage (`host-config` on Wasm, in-memory store on native tests).
pub trait KeyValueConfig {
    fn get_setting(&self, key: &str) -> Result<Option<String>, String>;
    fn set_plugin_setting(&self, key: &str, json_val: &str) -> Result<(), String>;
}

/// Authentication scheme for Onshape REST API calls.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnshapeAuthMode {
    /// Onshape HMAC-SHA256 request signing (`On-Nonce`, RFC-2822 `Date`, `Authorization: On ...`).
    /// Keeps the secret key off the wire.
    #[default]
    HmacSha256,
    /// HTTP Basic auth (`Authorization: Basic base64(access:secret)`).
    Basic,
}

impl OnshapeAuthMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HmacSha256 => "hmac_sha256",
            Self::Basic => "basic",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::HmacSha256 => "HMAC-SHA256",
            Self::Basic => "Basic",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "basic" => Self::Basic,
            _ => Self::HmacSha256,
        }
    }
}

/// Onshape API credentials. Intentionally omits `Serialize` and redacts `secret_key` in `Debug`.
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

/// Non-secret session metadata stored under `plugin.onshape.session`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSessionMeta {
    pub base_url: String,
    pub api_version: String,
    pub auth_mode: OnshapeAuthMode,
    pub user_name: String,
    pub user_email: String,
}

/// Load credentials and non-secret session metadata from host stores.
pub fn load_saved_credentials(
    secrets: &dyn KeyValueSecrets,
    config: &dyn KeyValueConfig,
) -> Option<(OnshapeCredentials, StoredSessionMeta)> {
    let ak = secrets
        .get_secret(SECRET_ACCESS_KEY)
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    let sk = secrets
        .get_secret(SECRET_SECRET_KEY)
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    let meta: StoredSessionMeta = config
        .get_setting(CFG_SESSION_KEY)
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| StoredSessionMeta {
            base_url: DEFAULT_BASE_URL.to_string(),
            api_version: DEFAULT_API_VERSION.to_string(),
            auth_mode: OnshapeAuthMode::HmacSha256,
            user_name: String::new(),
            user_email: String::new(),
        });
    let base_url = if meta.base_url.trim().is_empty() {
        DEFAULT_BASE_URL.to_string()
    } else {
        meta.base_url.trim().to_string()
    };
    let api_version = normalize_api_version(&meta.api_version);
    let creds = OnshapeCredentials {
        access_key: ak,
        secret_key: sk,
        base_url,
        api_version,
        auth_mode: meta.auth_mode,
    };
    Some((creds, meta))
}

/// Persist verified credentials (secrets in `host-secrets`, metadata in `host-config`).
pub fn save_credentials(
    secrets: &dyn KeyValueSecrets,
    config: &dyn KeyValueConfig,
    creds: &OnshapeCredentials,
    session: &OnshapeSessionInfo,
) -> Result<(), OnshapeAuthError> {
    let ak = creds.access_key.trim();
    let sk = creds.secret_key.trim();
    if ak.is_empty() || sk.is_empty() {
        return Err(OnshapeAuthError::EmptyKeys);
    }
    secrets
        .set_secret(SECRET_ACCESS_KEY, ak)
        .map_err(OnshapeAuthError::Secret)?;
    secrets
        .set_secret(SECRET_SECRET_KEY, sk)
        .map_err(OnshapeAuthError::Secret)?;
    let meta = StoredSessionMeta {
        base_url: if creds.base_url.trim().is_empty() {
            DEFAULT_BASE_URL.to_string()
        } else {
            creds.base_url.trim().trim_end_matches('/').to_string()
        },
        api_version: normalize_api_version(&creds.api_version),
        auth_mode: creds.auth_mode,
        user_name: session.name.clone(),
        user_email: session.email.clone(),
    };
    let meta_json =
        serde_json::to_string(&meta).map_err(|e| OnshapeAuthError::Config(e.to_string()))?;
    config
        .set_plugin_setting(CFG_SESSION_KEY, &meta_json)
        .map_err(OnshapeAuthError::Config)?;
    Ok(())
}

/// Delete stored API keys and clear saved session metadata.
pub fn clear_credentials(
    secrets: &dyn KeyValueSecrets,
    config: &dyn KeyValueConfig,
) -> Result<(), OnshapeAuthError> {
    secrets
        .set_secret(SECRET_ACCESS_KEY, "")
        .map_err(OnshapeAuthError::Secret)?;
    secrets
        .set_secret(SECRET_SECRET_KEY, "")
        .map_err(OnshapeAuthError::Secret)?;
    config
        .set_plugin_setting(CFG_SESSION_KEY, "null")
        .map_err(OnshapeAuthError::Config)?;
    Ok(())
}

/// Read optional host-supplied hex entropy (`__host.random_hex`) for zero-WASI nonce seeding.
pub fn host_entropy_seed(config: &dyn KeyValueConfig) -> String {
    config
        .get_setting(HOST_RANDOM_HEX_KEY)
        .ok()
        .flatten()
        .map(|s| s.trim().trim_matches('"').to_string())
        .unwrap_or_default()
}

/// Read UTC Unix epoch seconds from `host-config` (`__host.now_unix_secs`), with native fallback.
pub fn current_unix_secs(config: &dyn KeyValueConfig) -> u64 {
    if let Ok(Some(raw)) = config.get_setting(HOST_NOW_UNIX_SECS_KEY) {
        let trimmed = raw.trim().trim_matches('"');
        if let Ok(v) = trimmed.parse::<u64>() {
            return v;
        }
        if let Ok(f) = trimmed.parse::<f64>()
            && f.is_finite()
            && f >= 0.0
        {
            return f as u64;
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
    #[cfg(target_arch = "wasm32")]
    {
        0
    }
}

/// Generate a 25-character alphanumeric Onshape `On-Nonce` (zero-WASI safe).
pub fn generate_nonce(now_unix_secs: u64, context: &str) -> String {
    generate_nonce_seeded(now_unix_secs, context, "", "")
}

/// Generate a 25-character alphanumeric Onshape `On-Nonce` mixing in `access_key` and
/// optional host-supplied `entropy_seed` so `wasm32` restarts never repeat nonces.
pub fn generate_nonce_seeded(
    now_unix_secs: u64,
    context: &str,
    access_key: &str,
    entropy_seed: &str,
) -> String {
    const ALPHABET: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut hasher = Sha256::new();
    let seq = NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
    hasher.update(seq.to_le_bytes());
    hasher.update(now_unix_secs.to_le_bytes());
    hasher.update((context.len() as u64).to_le_bytes());
    hasher.update(context.as_bytes());
    hasher.update((access_key.len() as u64).to_le_bytes());
    hasher.update(access_key.as_bytes());
    hasher.update((entropy_seed.len() as u64).to_le_bytes());
    hasher.update(entropy_seed.as_bytes());
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};
        for _ in 0..2 {
            let rs = RandomState::new();
            let mut h = rs.build_hasher();
            h.write_u64(seq);
            hasher.update(h.finish().to_le_bytes());
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        hasher.update(nanos.to_le_bytes());
    }
    let digest = hasher.finalize();
    digest
        .iter()
        .take(25)
        .map(|&b| ALPHABET[(b as usize) % ALPHABET.len()] as char)
        .collect()
}

/// Format UTC Unix epoch seconds as RFC 2822 / HTTP-date (`"Tue, 22 Dec 2026 21:35:00 GMT"`).
pub fn format_rfc2822_utc_secs(secs: u64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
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

/// Build HTTP authentication headers using an explicit UTC epoch timestamp (zero-WASI safe).
pub fn build_auth_headers(
    creds: &OnshapeCredentials,
    method: &str,
    path: &str,
    query: &str,
    content_type: &str,
    now_unix_secs: u64,
) -> Vec<(String, String)> {
    build_auth_headers_with_seed(creds, method, path, query, content_type, now_unix_secs, "")
}

/// Build HTTP authentication headers using an explicit UTC epoch timestamp and optional
/// host-supplied nonce entropy seed (zero-WASI safe).
pub fn build_auth_headers_with_seed(
    creds: &OnshapeCredentials,
    method: &str,
    path: &str,
    query: &str,
    content_type: &str,
    now_unix_secs: u64,
    entropy_seed: &str,
) -> Vec<(String, String)> {
    match creds.auth_mode {
        OnshapeAuthMode::HmacSha256 => {
            let ctx = format!("{method}:{path}?{query}");
            let nonce = generate_nonce_seeded(now_unix_secs, &ctx, &creds.access_key, entropy_seed);
            let date = format_rfc2822_utc_secs(now_unix_secs);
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
