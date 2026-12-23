//! `wasmtime 52.0` WebAssembly Component Model plugin sandbox binding
//! `/home/dev/scratch/rslaser/rust/wit/rslaser-plugin.wit`.
//!
//! Security model:
//! - Every `.rsplugin` ZIP is validated for SHA-256 integrity and optional `ed25519-dalek`
//!   signature before instantiation.
//! - Components run under explicit fuel limits (preventing infinite-loop DoS).
//! - Every host import (`host-config`, `host-secrets`, `host-http`, `host-document`,
//!   `host-shop`, `host-machine`, `host-ui`) enforces declared manifest [`Permissions`],
//!   `plugin.<id>.*` key isolation, HTTPS + host-allowlist checks, `job_active` document
//!   mutation locks, and dual manifest + Service-mode `plugins.authority` checks for
//!   privileged machine actions.

use crate::plugin_ui::PartJsonDto;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use indexmap::IndexMap;
use rslaser_model::Part;
use rslaser_notify::secrets::SecretStore;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{Cursor, Read, Write as _};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::NamedTempFile;
use thiserror::Error;
use ureq::tls::{TlsConfig, TlsProvider};
use wasmtime::component::{Component, HasSelf, Linker};
use wasmtime::{Module, Store, Trap};
use zip::ZipArchive;

/// Compile-time WIT bindings generated directly from `rust/wit/rslaser-plugin.wit`.
pub mod wit {
    wasmtime::component::bindgen!({
        path: "../../wit/rslaser-plugin.wit",
        world: "rslaser-plugin",
    });
}

pub const MANIFEST_NAME: &str = "rslaser-plugin.toml";
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
pub const MAX_HTTP_REDIRECTS: usize = 5;
pub const MAX_HTTP_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;
pub const DEFAULT_FUEL_LIMIT: u64 = 10_000_000;
pub const RESERVED_COMMAND_PREFIXES: [&str; 3] = ["run.", "shell.", "workspace."];

#[derive(Debug, Error)]
pub enum PluginError {
    #[error("manifest validation failed: {0:?}")]
    Manifest(Vec<String>),
    #[error("package error: {0}")]
    Package(String),
    #[error("signature verification failed: {0}")]
    Signature(String),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("job active locked: {0}")]
    JobActiveLocked(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("network blocked: {0}")]
    NetworkBlocked(String),
    #[error("rate limited: {0}")]
    RateLimited(String),
    #[error("wasm fuel exhausted")]
    FuelExhausted,
    #[error("wasmtime runtime error: {0}")]
    Runtime(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

fn default_runtime() -> String {
    "wasm".to_string()
}

fn default_platform() -> String {
    "any".to_string()
}

/// Capability set declared by `[permissions]` in `rslaser-plugin.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permissions {
    #[serde(default)]
    pub network: Vec<String>,
    #[serde(default)]
    pub files: bool,
    #[serde(default)]
    pub document: bool,
    #[serde(default)]
    pub orders: bool,
    #[serde(default)]
    pub queue: bool,
    #[serde(default)]
    pub machine: bool,
    #[serde(default)]
    pub secrets: bool,
    #[serde(default)]
    pub pendant: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub entry: String,
    #[serde(default = "default_runtime")]
    pub runtime: String,
    #[serde(default = "default_platform")]
    pub platform: String,
    pub api: String,
    pub rslaser: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub min_mode: String,
    #[serde(default)]
    pub permissions: Permissions,
}

/// Order row submitted by a plugin via `host-shop.submit-orders`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginOrderRow {
    pub reference: String,
    pub name: String,
    pub material: String,
    pub thickness_mm: f64,
    pub quantity: u32,
    pub file_name: Option<String>,
    pub note: Option<String>,
}

/// Host-side side effects emitted by plugins and drained by the UI or CLI.
#[derive(Debug, Clone)]
pub enum PluginHostEffect {
    ApplyDocumentParts {
        plugin_id: String,
        label: String,
        parts: Vec<Part>,
    },
    AddNestPart {
        plugin_id: String,
        name: String,
        parts: Vec<Part>,
        quantity: usize,
        allow_rotations: bool,
    },
    SubmitOrders {
        plugin_id: String,
        rows: Vec<PluginOrderRow>,
    },
    EnqueueIntake {
        plugin_id: String,
        id: String,
        name: String,
        file_bytes: Vec<u8>,
    },
    Notification {
        plugin_id: String,
        level: String,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageVerifyResult {
    pub manifest: PluginManifest,
    pub wasm_sha256_hex: String,
    pub signature_verified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginAuditEvent {
    pub plugin_id: String,
    pub interface: String,
    pub action: String,
    pub allowed: bool,
    pub detail: String,
}

/// Live policy flags evaluated on every host import call from a sandboxed component.
#[derive(Debug, Clone, Default)]
pub struct PluginHostPolicy {
    pub plugin_id: String,
    pub permissions: Permissions,
    pub granted_hosts: Vec<String>,
    pub service_machine_authority: bool,
    pub job_active: bool,
}

/// Per-instance host state passed into `wasmtime::Store<WasmHostState>`.
#[derive(Default)]
pub struct WasmHostState {
    pub policy: PluginHostPolicy,
    pub config_values: IndexMap<String, Value>,
    pub secrets: IndexMap<String, String>,
    pub secret_store: Option<Arc<SecretStore>>,
    pub settings_file: Option<PathBuf>,
    pub pending_effects: Vec<PluginHostEffect>,
    pub audit_log: Vec<PluginAuditEvent>,
    pub notifications: Vec<String>,
    pub rendered_panels: IndexMap<String, String>,
}

impl std::fmt::Debug for WasmHostState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmHostState")
            .field("policy", &self.policy)
            .field("config_keys", &self.config_values.len())
            .field("secret_store_attached", &self.secret_store.is_some())
            .field("settings_file", &self.settings_file)
            .field("pending_effects", &self.pending_effects.len())
            .field("audit_events", &self.audit_log.len())
            .field("notifications", &self.notifications.len())
            .finish()
    }
}

pub(crate) struct ParsedUrl {
    pub(crate) scheme: String,
    pub(crate) host: String,
    pub(crate) has_credentials: bool,
}

pub(crate) fn parse_url_parts(url: &str) -> Result<ParsedUrl, PluginError> {
    let trimmed = url.trim();
    let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
        return Err(PluginError::NetworkBlocked(format!(
            "URL missing scheme: '{url}'"
        )));
    };
    let scheme = scheme_raw.to_ascii_lowercase();
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    if authority.is_empty() {
        return Err(PluginError::NetworkBlocked(format!(
            "URL missing host: '{url}'"
        )));
    }
    let has_credentials = authority.contains('@');
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    let host = if let Some(bracketed) = host_port.strip_prefix('[') {
        let Some((ipv6, _)) = bracketed.split_once(']') else {
            return Err(PluginError::NetworkBlocked(format!(
                "invalid IPv6 host in URL: '{url}'"
            )));
        };
        ipv6.to_ascii_lowercase()
    } else if let Some((h, _port)) = host_port.rsplit_once(':') {
        if host_port.matches(':').count() > 1 {
            host_port.to_ascii_lowercase()
        } else {
            h.to_ascii_lowercase()
        }
    } else {
        host_port.to_ascii_lowercase()
    };
    let host = host.trim_end_matches('.').to_string();
    if host.is_empty() {
        return Err(PluginError::NetworkBlocked(format!(
            "URL host is empty: '{url}'"
        )));
    }
    Ok(ParsedUrl {
        scheme,
        host,
        has_credentials,
    })
}

pub(crate) fn is_loopback_host(host: &str) -> bool {
    let normalized = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if normalized == "localhost" || normalized == "127.0.0.1" || normalized == "::1" {
        return true;
    }
    normalized
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

pub(crate) fn resolve_redirect_url(base: &str, location: &str) -> String {
    let loc = location.trim();
    if loc.contains("://") {
        return loc.to_string();
    }
    let Some((scheme, rest)) = base.split_once("://") else {
        return loc.to_string();
    };
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let origin = format!("{scheme}://{}", &rest[..auth_end]);
    if loc.starts_with('/') {
        format!("{origin}{loc}")
    } else {
        let path_part = &rest[auth_end..];
        let dir = path_part.rsplit_once('/').map_or("/", |(d, _)| d);
        if dir.ends_with('/') {
            format!("{origin}{dir}{loc}")
        } else {
            format!("{origin}{dir}/{loc}")
        }
    }
}

#[allow(deprecated)] // Workspace pins pure-C `ring` (no C++ `aws-lc-rs`) for rustls.
pub(crate) fn build_http_agent() -> ureq::Agent {
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(15)))
        .user_agent("rslaser-plugin-sandbox/3.0")
        .build()
        .new_agent()
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

pub(crate) fn hex_decode(text: &str) -> Result<Vec<u8>, PluginError> {
    let s = text.trim();
    if !s.len().is_multiple_of(2) {
        return Err(PluginError::InvalidInput(format!(
            "hex string has odd length ({})",
            s.len()
        )));
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for pair in s.as_bytes().chunks_exact(2) {
        let hi = (pair[0] as char)
            .to_digit(16)
            .ok_or_else(|| PluginError::InvalidInput("invalid hex character".to_string()))?
            as u8;
        let lo = (pair[1] as char)
            .to_digit(16)
            .ok_or_else(|| PluginError::InvalidInput("invalid hex character".to_string()))?
            as u8;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_encode(&hasher.finalize())
}

/// Parse an Ed25519 verifying key from a 64-character hex string.
pub fn parse_verifying_key_hex(text: &str) -> Result<VerifyingKey, PluginError> {
    let raw = hex_decode(text)?;
    let arr: [u8; 32] = raw
        .try_into()
        .map_err(|_| PluginError::Signature("Ed25519 public key must be 32 bytes".to_string()))?;
    VerifyingKey::from_bytes(&arr)
        .map_err(|e| PluginError::Signature(format!("invalid Ed25519 public key: {e}")))
}

/// Load an Ed25519 verifying key from a file containing either 32 raw bytes or 64-char hex.
pub fn load_verifying_key_file(path: &Path) -> Result<VerifyingKey, PluginError> {
    let raw = std::fs::read(path)?;
    let arr: [u8; 32] = if raw.len() == 32 {
        let mut buf = [0u8; 32];
        buf.copy_from_slice(&raw);
        buf
    } else {
        let text = std::str::from_utf8(&raw).map_err(|_| {
            PluginError::Signature(format!(
                "key file {} is neither 32 raw bytes nor UTF-8 hex",
                path.display()
            ))
        })?;
        return parse_verifying_key_hex(text);
    };
    VerifyingKey::from_bytes(&arr)
        .map_err(|e| PluginError::Signature(format!("invalid Ed25519 public key: {e}")))
}

pub(crate) fn is_safe_relative_path(name: &str) -> bool {
    if name.is_empty() || name.starts_with('/') || name.starts_with('\\') || name.contains('\\') {
        return false;
    }
    !name
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
}

pub(crate) fn is_valid_plugin_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.len() < 2 || bytes.len() > 32 {
        return false;
    }
    if !bytes[0].is_ascii_lowercase() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

impl WasmHostState {
    pub fn new(policy: PluginHostPolicy) -> Self {
        Self {
            policy,
            ..Default::default()
        }
    }

    pub fn drain_effects(&mut self) -> Vec<PluginHostEffect> {
        std::mem::take(&mut self.pending_effects)
    }

    /// Hydrate `plugin.<id>.*` keys from `self.settings_file` if configured and present.
    pub fn load_settings_file(&mut self) {
        let Some(path) = self.settings_file.as_ref() else {
            return;
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else {
            return;
        };
        let prefix = format!("plugin.{}.", self.policy.plugin_id);
        for (k, v) in map {
            if k.starts_with(&prefix) {
                self.config_values.insert(k, v);
            }
        }
    }

    fn persist_settings_file(&self) -> Result<(), PluginError> {
        let Some(path) = self.settings_file.as_ref() else {
            return Ok(());
        };
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;
        let prefix = format!("plugin.{}.", self.policy.plugin_id);
        let mut obj = serde_json::Map::new();
        for (k, v) in &self.config_values {
            if k.starts_with(&prefix) {
                obj.insert(k.clone(), v.clone());
            }
        }
        let bytes = serde_json::to_vec_pretty(&Value::Object(obj))
            .map_err(|e| PluginError::Runtime(format!("settings serialization failed: {e}")))?;
        let mut tmp = NamedTempFile::new_in(parent)?;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist(path).map_err(|e| PluginError::Io(e.error))?;
        Ok(())
    }

    fn audit(&mut self, interface: &str, action: &str, allowed: bool, detail: impl Into<String>) {
        self.audit_log.push(PluginAuditEvent {
            plugin_id: self.policy.plugin_id.clone(),
            interface: interface.to_string(),
            action: action.to_string(),
            allowed,
            detail: detail.into(),
        });
    }

    /// Enforce `host-config.set-plugin-setting` strictly under `plugin.<id>.*`.
    pub fn set_plugin_setting(&mut self, key: &str, json_val: &str) -> Result<(), PluginError> {
        let prefix = format!("plugin.{}.", self.policy.plugin_id);
        let suffix = key.strip_prefix(&prefix);
        if self.policy.plugin_id.is_empty()
            || suffix.is_none_or(|s| s.is_empty() || s.contains(".."))
        {
            self.audit(
                "host-config",
                "set-plugin-setting",
                false,
                format!("denied write outside '{prefix}*' for key '{key}'"),
            );
            return Err(PluginError::PermissionDenied(format!(
                "plugin '{}' may only write keys under '{prefix}*'",
                self.policy.plugin_id
            )));
        }
        let parsed: Value = serde_json::from_str(json_val).map_err(|e| {
            self.audit(
                "host-config",
                "set-plugin-setting",
                false,
                format!("invalid JSON for key '{key}': {e}"),
            );
            PluginError::InvalidInput(format!("invalid JSON value: {e}"))
        })?;
        self.config_values.insert(key.to_string(), parsed);
        if let Err(err) = self.persist_settings_file() {
            self.audit(
                "host-config",
                "set-plugin-setting",
                false,
                format!("failed persisting key '{key}': {err}"),
            );
            return Err(err);
        }
        self.audit(
            "host-config",
            "set-plugin-setting",
            true,
            format!("updated key '{key}'"),
        );
        Ok(())
    }

    /// Enforce `host-secrets.get-secret` gated by `permissions.secrets`.
    pub fn get_secret(&mut self, name: &str) -> Result<Option<String>, PluginError> {
        if !self.policy.permissions.secrets {
            self.audit(
                "host-secrets",
                "get-secret",
                false,
                format!("missing permissions.secrets for '{name}'"),
            );
            return Err(PluginError::PermissionDenied(
                "permissions.secrets is required".to_string(),
            ));
        }
        let full_key = format!("plugin.{}.{name}", self.policy.plugin_id);
        let val = if let Some(store) = &self.secret_store {
            let v = store.get(&full_key);
            if v.is_empty() { None } else { Some(v) }
        } else {
            self.secrets.get(&full_key).cloned()
        };
        self.audit(
            "host-secrets",
            "get-secret",
            true,
            format!("read secret '{name}' (present={})", val.is_some()),
        );
        Ok(val)
    }

    /// Enforce `host-secrets.set-secret` gated by `permissions.secrets`.
    pub fn set_secret(&mut self, name: &str, value: &str) -> Result<(), PluginError> {
        if !self.policy.permissions.secrets {
            self.audit(
                "host-secrets",
                "set-secret",
                false,
                format!("missing permissions.secrets for '{name}'"),
            );
            return Err(PluginError::PermissionDenied(
                "permissions.secrets is required".to_string(),
            ));
        }
        if name.trim().is_empty() || name.contains("..") {
            return Err(PluginError::InvalidInput(format!(
                "invalid secret name '{name}'"
            )));
        }
        let full_key = format!("plugin.{}.{name}", self.policy.plugin_id);
        if let Some(store) = &self.secret_store {
            store
                .set(&full_key, value)
                .map_err(|e| PluginError::Runtime(format!("secret store error: {e}")))?;
        }
        if value.is_empty() {
            self.secrets.shift_remove(&full_key);
            self.audit(
                "host-secrets",
                "set-secret",
                true,
                format!("deleted secret '{name}'"),
            );
        } else {
            self.secrets.insert(full_key, value.to_string());
            self.audit(
                "host-secrets",
                "set-secret",
                true,
                format!("stored secret '{name}'"),
            );
        }
        Ok(())
    }

    /// Validate `host-http.request` URL scheme (HTTPS except loopback), credential absence,
    /// and host allowlist match.
    pub fn check_http_url(&mut self, url: &str) -> Result<(), PluginError> {
        if self.policy.permissions.network.is_empty() && self.policy.granted_hosts.is_empty() {
            self.audit("host-http", "request", false, "missing permissions.network");
            return Err(PluginError::PermissionDenied(
                "permissions.network is empty".to_string(),
            ));
        }
        let parsed = parse_url_parts(url).inspect_err(|e| {
            self.audit("host-http", "request", false, e.to_string());
        })?;
        if parsed.has_credentials {
            self.audit("host-http", "request", false, "URL credentials forbidden");
            return Err(PluginError::NetworkBlocked(
                "URL embedded credentials are forbidden".to_string(),
            ));
        }
        match parsed.scheme.as_str() {
            "https" => {}
            "http" if is_loopback_host(&parsed.host) => {}
            other => {
                self.audit(
                    "host-http",
                    "request",
                    false,
                    format!("blocked scheme '{other}' for host '{}'", parsed.host),
                );
                return Err(PluginError::NetworkBlocked(format!(
                    "scheme '{other}' is blocked; HTTPS is required (HTTP only on loopback)"
                )));
            }
        }
        let manifest_ok = self
            .policy
            .permissions
            .network
            .iter()
            .any(|p| host_matches(&parsed.host, p));
        let grant_ok = self
            .policy
            .granted_hosts
            .iter()
            .any(|p| host_matches(&parsed.host, p));
        let extra_exact_grant = self
            .policy
            .granted_hosts
            .iter()
            .any(|p| !p.starts_with("*.") && p.eq_ignore_ascii_case(&parsed.host));
        if !((manifest_ok && grant_ok) || extra_exact_grant) {
            self.audit(
                "host-http",
                "request",
                false,
                format!(
                    "host '{}' not allowlisted (manifest_ok={manifest_ok}, grant_ok={grant_ok}, extra_exact_grant={extra_exact_grant})",
                    parsed.host
                ),
            );
            return Err(PluginError::NetworkBlocked(format!(
                "host '{}' is not in manifest permissions.network or exact granted_hosts",
                parsed.host
            )));
        }
        Ok(())
    }

    fn execute_http_request(
        &mut self,
        method: &str,
        url: &str,
        headers: Vec<(String, String)>,
        body: Option<Vec<u8>>,
    ) -> Result<wit::rslaser::plugin::types::HttpResponse, PluginError> {
        let mut current_url = url.to_string();
        let mut current_headers = headers;
        let manual_redirect = current_headers.iter().any(|(k, _)| {
            k.eq_ignore_ascii_case("on-nonce")
                || k.eq_ignore_ascii_case("x-rslaser-manual-redirect")
        });
        current_headers.retain(|(k, _)| !k.eq_ignore_ascii_case("x-rslaser-manual-redirect"));
        let mut current_method = method.to_ascii_uppercase();
        let mut current_body = body;
        let agent = build_http_agent();

        for hop in 0..=MAX_HTTP_REDIRECTS {
            self.check_http_url(&current_url)?;
            let prev_host = parse_url_parts(&current_url)?.host;
            let send_res = match (current_method.as_str(), current_body.as_deref()) {
                ("GET", None) => {
                    let mut req = agent.get(&current_url);
                    for (k, v) in &current_headers {
                        req = req.header(k, v);
                    }
                    req.call()
                }
                ("HEAD", None) => {
                    let mut req = agent.head(&current_url);
                    for (k, v) in &current_headers {
                        req = req.header(k, v);
                    }
                    req.call()
                }
                ("DELETE", None) => {
                    let mut req = agent.delete(&current_url);
                    for (k, v) in &current_headers {
                        req = req.header(k, v);
                    }
                    req.call()
                }
                ("GET", Some(payload)) => {
                    let mut req = agent.get(&current_url).force_send_body();
                    for (k, v) in &current_headers {
                        req = req.header(k, v);
                    }
                    req.send(payload)
                }
                ("HEAD", Some(payload)) => {
                    let mut req = agent.head(&current_url).force_send_body();
                    for (k, v) in &current_headers {
                        req = req.header(k, v);
                    }
                    req.send(payload)
                }
                ("DELETE", Some(payload)) => {
                    let mut req = agent.delete(&current_url).force_send_body();
                    for (k, v) in &current_headers {
                        req = req.header(k, v);
                    }
                    req.send(payload)
                }
                ("POST", payload) => {
                    let mut req = agent.post(&current_url);
                    for (k, v) in &current_headers {
                        req = req.header(k, v);
                    }
                    match payload {
                        Some(p) => req.send(p),
                        None => req.send_empty(),
                    }
                }
                ("PUT", payload) => {
                    let mut req = agent.put(&current_url);
                    for (k, v) in &current_headers {
                        req = req.header(k, v);
                    }
                    match payload {
                        Some(p) => req.send(p),
                        None => req.send_empty(),
                    }
                }
                ("PATCH", payload) => {
                    let mut req = agent.patch(&current_url);
                    for (k, v) in &current_headers {
                        req = req.header(k, v);
                    }
                    match payload {
                        Some(p) => req.send(p),
                        None => req.send_empty(),
                    }
                }
                _ => {
                    return Err(PluginError::InvalidInput(format!(
                        "unsupported HTTP method '{current_method}'"
                    )));
                }
            };
            let mut resp = send_res.map_err(|e| PluginError::NetworkBlocked(e.to_string()))?;
            let status = resp.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if manual_redirect {
                    if let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok())
                    {
                        let next_url = resolve_redirect_url(&current_url, loc);
                        self.check_http_url(&next_url)?;
                    }
                    let resp_headers: Vec<(String, String)> = resp
                        .headers()
                        .iter()
                        .filter_map(|(k, v)| {
                            v.to_str().ok().map(|vs| (k.to_string(), vs.to_string()))
                        })
                        .collect();
                    let mut buf = Vec::new();
                    resp.body_mut()
                        .as_reader()
                        .take(MAX_HTTP_RESPONSE_BYTES + 1)
                        .read_to_end(&mut buf)?;
                    if (buf.len() as u64) > MAX_HTTP_RESPONSE_BYTES {
                        return Err(PluginError::NetworkBlocked(
                            "HTTP response exceeded size cap".to_string(),
                        ));
                    }
                    self.audit(
                        "host-http",
                        "request",
                        true,
                        format!("{current_method} {current_url} -> {status} (manual redirect)"),
                    );
                    return Ok(wit::rslaser::plugin::types::HttpResponse {
                        status,
                        headers: resp_headers,
                        body: buf,
                        final_url: current_url,
                    });
                }
                if hop >= MAX_HTTP_REDIRECTS {
                    return Err(PluginError::NetworkBlocked(
                        "maximum HTTP redirect limit exceeded".to_string(),
                    ));
                }
                let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) else {
                    return Err(PluginError::NetworkBlocked(
                        "redirect response missing Location header".to_string(),
                    ));
                };
                let next_url = resolve_redirect_url(&current_url, loc);
                self.check_http_url(&next_url)?;
                let next_host = parse_url_parts(&next_url)?.host;
                if next_host != prev_host {
                    current_headers.retain(|(k, _)| {
                        !k.eq_ignore_ascii_case("authorization")
                            && !k.eq_ignore_ascii_case("proxy-authorization")
                            && !k.eq_ignore_ascii_case("x-api-key")
                            && !k.eq_ignore_ascii_case("cookie")
                    });
                }
                if status == 303 || ((status == 301 || status == 302) && current_method == "POST") {
                    current_method = "GET".to_string();
                    current_body = None;
                }
                current_url = next_url;
                continue;
            }

            let resp_headers: Vec<(String, String)> = resp
                .headers()
                .iter()
                .filter_map(|(k, v)| v.to_str().ok().map(|vs| (k.to_string(), vs.to_string())))
                .collect();
            let mut buf = Vec::new();
            resp.body_mut()
                .as_reader()
                .take(MAX_HTTP_RESPONSE_BYTES + 1)
                .read_to_end(&mut buf)?;
            if (buf.len() as u64) > MAX_HTTP_RESPONSE_BYTES {
                return Err(PluginError::NetworkBlocked(
                    "HTTP response exceeded size cap".to_string(),
                ));
            }
            self.audit(
                "host-http",
                "request",
                true,
                format!("{current_method} {current_url} -> {status}"),
            );
            return Ok(wit::rslaser::plugin::types::HttpResponse {
                status,
                headers: resp_headers,
                body: buf,
                final_url: current_url,
            });
        }
        Err(PluginError::NetworkBlocked(
            "maximum HTTP redirect limit exceeded".to_string(),
        ))
    }

    /// Enforce `host-document.apply-parts-json` capability and `job_active` lock.
    pub fn apply_parts_json(&mut self, label: &str, parts_json: &str) -> Result<(), PluginError> {
        if !self.policy.permissions.document {
            self.audit(
                "host-document",
                "apply-parts-json",
                false,
                format!("missing permissions.document for '{label}'"),
            );
            return Err(PluginError::PermissionDenied(
                "permissions.document is required".to_string(),
            ));
        }
        if self.policy.job_active {
            self.audit(
                "host-document",
                "apply-parts-json",
                false,
                format!("job active lock rejected '{label}'"),
            );
            return Err(PluginError::JobActiveLocked(
                "document mutations are locked while a job is active".to_string(),
            ));
        }
        let parsed: Value = serde_json::from_str(parts_json).map_err(|e| {
            self.audit(
                "host-document",
                "apply-parts-json",
                false,
                format!("invalid parts JSON: {e}"),
            );
            PluginError::InvalidInput(format!("invalid parts JSON: {e}"))
        })?;
        let effect = match parsed {
            Value::Array(_) => {
                let dtos: Vec<PartJsonDto> = serde_json::from_value(parsed).map_err(|e| {
                    self.audit(
                        "host-document",
                        "apply-parts-json",
                        false,
                        format!("invalid parts DTO array: {e}"),
                    );
                    PluginError::InvalidInput(format!("invalid parts DTO array: {e}"))
                })?;
                let parts = dtos.iter().map(PartJsonDto::to_model).collect();
                PluginHostEffect::ApplyDocumentParts {
                    plugin_id: self.policy.plugin_id.clone(),
                    label: label.to_string(),
                    parts,
                }
            }
            Value::Object(ref obj) => {
                let target = obj
                    .get("target")
                    .and_then(Value::as_str)
                    .unwrap_or("document");
                let raw_parts = obj.get("parts").cloned().ok_or_else(|| {
                    self.audit(
                        "host-document",
                        "apply-parts-json",
                        false,
                        "parts object missing 'parts' array",
                    );
                    PluginError::InvalidInput("parts object missing 'parts' array".to_string())
                })?;
                let dtos: Vec<PartJsonDto> = serde_json::from_value(raw_parts).map_err(|e| {
                    self.audit(
                        "host-document",
                        "apply-parts-json",
                        false,
                        format!("invalid parts DTO list: {e}"),
                    );
                    PluginError::InvalidInput(format!("invalid parts DTO list: {e}"))
                })?;
                let parts = dtos.iter().map(PartJsonDto::to_model).collect();
                match target {
                    "nest" => {
                        let name = obj
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(label)
                            .to_string();
                        let quantity = obj
                            .get("quantity")
                            .and_then(Value::as_u64)
                            .map(|q| (q as usize).max(1))
                            .unwrap_or(1);
                        let allow_rotations = obj
                            .get("allow_rotations")
                            .and_then(Value::as_bool)
                            .unwrap_or(true);
                        PluginHostEffect::AddNestPart {
                            plugin_id: self.policy.plugin_id.clone(),
                            name,
                            parts,
                            quantity,
                            allow_rotations,
                        }
                    }
                    "document" => PluginHostEffect::ApplyDocumentParts {
                        plugin_id: self.policy.plugin_id.clone(),
                        label: label.to_string(),
                        parts,
                    },
                    other => {
                        self.audit(
                            "host-document",
                            "apply-parts-json",
                            false,
                            format!("unsupported target '{other}'"),
                        );
                        return Err(PluginError::InvalidInput(format!(
                            "unsupported apply-parts-json target '{other}'"
                        )));
                    }
                }
            }
            _ => {
                self.audit(
                    "host-document",
                    "apply-parts-json",
                    false,
                    "parts JSON must be an array or object",
                );
                return Err(PluginError::InvalidInput(
                    "parts JSON must be an array or object".to_string(),
                ));
            }
        };
        self.pending_effects.push(effect);
        self.audit(
            "host-document",
            "apply-parts-json",
            true,
            format!("applied parts edit '{label}'"),
        );
        Ok(())
    }

    /// Enforce `host-machine.request-privileged-action` dual manifest + Service-authority check.
    pub fn request_privileged_action(
        &mut self,
        action: &str,
        payload_json: &str,
    ) -> Result<String, PluginError> {
        if !self.policy.permissions.machine {
            self.audit(
                "host-machine",
                action,
                false,
                "missing permissions.machine in manifest",
            );
            return Err(PluginError::PermissionDenied(
                "permissions.machine must be true in manifest".to_string(),
            ));
        }
        if !self.policy.service_machine_authority {
            self.audit(
                "host-machine",
                action,
                false,
                "missing Service-mode plugins.authority grant",
            );
            return Err(PluginError::PermissionDenied(
                "Service-mode plugins.authority grant is required".to_string(),
            ));
        }
        let _: Value = serde_json::from_str(payload_json)
            .map_err(|e| PluginError::InvalidInput(format!("invalid payload JSON: {e}")))?;
        self.audit(
            "host-machine",
            action,
            true,
            format!(
                "authorized privileged action '{action}' for plugin:{}",
                self.policy.plugin_id
            ),
        );
        Ok(serde_json::json!({
            "status": "accepted",
            "plugin": self.policy.plugin_id,
            "action": action,
        })
        .to_string())
    }
}

fn to_wit_error(err: PluginError) -> wit::rslaser::plugin::types::PluginError {
    use wit::rslaser::plugin::types::PluginError as WitErr;
    match err {
        PluginError::PermissionDenied(m) => WitErr::PermissionDenied(m),
        PluginError::JobActiveLocked(m) => WitErr::JobActiveLocked(m),
        PluginError::InvalidInput(m) => WitErr::InvalidInput(m),
        PluginError::NetworkBlocked(m) => WitErr::NetworkBlocked(m),
        PluginError::RateLimited(m) => WitErr::RateLimited(m),
        other => WitErr::Internal(other.to_string()),
    }
}

impl wit::rslaser::plugin::types::Host for WasmHostState {}

impl wit::rslaser::plugin::host_config::Host for WasmHostState {
    fn get_setting(
        &mut self,
        key: String,
    ) -> Result<String, wit::rslaser::plugin::types::PluginError> {
        if key == "__host.now_unix_secs" {
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            self.audit("host-config", "get-setting", true, format!("read '{key}'"));
            return Ok(secs.to_string());
        }
        if key == "__host.random_hex" {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NONCE_COUNTER: AtomicU64 = AtomicU64::new(0);
            let seq = NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let rnd = uuid::Uuid::new_v4();
            let mut hasher = Sha256::new();
            hasher.update(rnd.as_bytes());
            hasher.update(seq.to_le_bytes());
            hasher.update(nanos.to_le_bytes());
            hasher.update(self.policy.plugin_id.as_bytes());
            let hex = hex_encode(&hasher.finalize()[..16]);
            self.audit("host-config", "get-setting", true, format!("read '{key}'"));
            return Ok(hex);
        }
        let val = self.config_values.get(&key).cloned().unwrap_or(Value::Null);
        self.audit("host-config", "get-setting", true, format!("read '{key}'"));
        serde_json::to_string(&val)
            .map_err(|e| wit::rslaser::plugin::types::PluginError::Internal(e.to_string()))
    }

    fn set_plugin_setting(
        &mut self,
        key: String,
        json_val: String,
    ) -> Result<(), wit::rslaser::plugin::types::PluginError> {
        self.set_plugin_setting(&key, &json_val)
            .map_err(to_wit_error)
    }
}

impl wit::rslaser::plugin::host_secrets::Host for WasmHostState {
    fn get_secret(
        &mut self,
        name: String,
    ) -> Result<Option<String>, wit::rslaser::plugin::types::PluginError> {
        self.get_secret(&name).map_err(to_wit_error)
    }

    fn set_secret(
        &mut self,
        name: String,
        value: String,
    ) -> Result<(), wit::rslaser::plugin::types::PluginError> {
        self.set_secret(&name, &value).map_err(to_wit_error)
    }
}

impl wit::rslaser::plugin::host_http::Host for WasmHostState {
    fn request(
        &mut self,
        method: String,
        url: String,
        headers: Vec<(String, String)>,
        body: Option<Vec<u8>>,
    ) -> Result<wit::rslaser::plugin::types::HttpResponse, wit::rslaser::plugin::types::PluginError>
    {
        self.execute_http_request(&method, &url, headers, body)
            .map_err(to_wit_error)
    }
}

impl wit::rslaser::plugin::host_document::Host for WasmHostState {
    fn get_document_json(&mut self) -> Result<String, wit::rslaser::plugin::types::PluginError> {
        if !self.policy.permissions.document {
            self.audit(
                "host-document",
                "get-document-json",
                false,
                "missing permissions.document",
            );
            return Err(wit::rslaser::plugin::types::PluginError::PermissionDenied(
                "permissions.document is required".to_string(),
            ));
        }
        self.audit("host-document", "get-document-json", true, "snapshot read");
        Ok("{\"parts\":[]}".to_string())
    }

    fn apply_parts_json(
        &mut self,
        label: String,
        parts_json: String,
    ) -> Result<(), wit::rslaser::plugin::types::PluginError> {
        self.apply_parts_json(&label, &parts_json)
            .map_err(to_wit_error)
    }
}

impl wit::rslaser::plugin::host_shop::Host for WasmHostState {
    fn submit_orders(
        &mut self,
        rows: Vec<wit::rslaser::plugin::types::OrderRow>,
    ) -> Result<u32, wit::rslaser::plugin::types::PluginError> {
        if !self.policy.permissions.orders {
            self.audit(
                "host-shop",
                "submit-orders",
                false,
                "missing permissions.orders",
            );
            return Err(wit::rslaser::plugin::types::PluginError::PermissionDenied(
                "permissions.orders is required".to_string(),
            ));
        }
        let n = rows.len() as u32;
        let dto_rows = rows
            .into_iter()
            .map(|r| PluginOrderRow {
                reference: r.reference,
                name: r.name,
                material: r.material,
                thickness_mm: r.thickness_mm,
                quantity: r.quantity,
                file_name: r.file_name,
                note: r.note,
            })
            .collect();
        self.pending_effects.push(PluginHostEffect::SubmitOrders {
            plugin_id: self.policy.plugin_id.clone(),
            rows: dto_rows,
        });
        self.audit(
            "host-shop",
            "submit-orders",
            true,
            format!("submitted {n} order rows"),
        );
        Ok(n)
    }

    fn enqueue_intake(
        &mut self,
        name: String,
        file_bytes: Vec<u8>,
    ) -> Result<String, wit::rslaser::plugin::types::PluginError> {
        if !self.policy.permissions.queue {
            self.audit(
                "host-shop",
                "enqueue-intake",
                false,
                "missing permissions.queue",
            );
            return Err(wit::rslaser::plugin::types::PluginError::PermissionDenied(
                "permissions.queue is required".to_string(),
            ));
        }
        let id = uuid::Uuid::new_v4().to_string();
        let file_len = file_bytes.len();
        self.pending_effects.push(PluginHostEffect::EnqueueIntake {
            plugin_id: self.policy.plugin_id.clone(),
            id: id.clone(),
            name: name.clone(),
            file_bytes,
        });
        self.audit(
            "host-shop",
            "enqueue-intake",
            true,
            format!("queued '{name}' ({file_len} bytes) for operator approval as {id}"),
        );
        Ok(id)
    }

    fn lookup_technology(
        &mut self,
        material: String,
        thickness_mm: f64,
    ) -> Result<Option<String>, wit::rslaser::plugin::types::PluginError> {
        self.audit(
            "host-shop",
            "lookup-technology",
            true,
            format!("lookup {material} {thickness_mm:.2}mm"),
        );
        Ok(None)
    }
}

impl wit::rslaser::plugin::host_machine::Host for WasmHostState {
    fn get_status(&mut self) -> wit::rslaser::plugin::types::MachineStatusSnapshot {
        wit::rslaser::plugin::types::MachineStatusSnapshot {
            state: "idle".to_string(),
            armed: false,
            job_active: self.policy.job_active,
            fault: None,
            alarms: Vec::new(),
            position_x_mm: 0.0,
            position_y_mm: 0.0,
            progress: 0.0,
        }
    }

    fn request_privileged_action(
        &mut self,
        action: String,
        payload_json: String,
    ) -> Result<String, wit::rslaser::plugin::types::PluginError> {
        self.request_privileged_action(&action, &payload_json)
            .map_err(to_wit_error)
    }
}

impl wit::rslaser::plugin::host_ui::Host for WasmHostState {
    fn render_panel(
        &mut self,
        workspace_id: String,
        spec: wit::rslaser::plugin::types::UiPanelSpec,
    ) -> Result<(), wit::rslaser::plugin::types::PluginError> {
        let summary = serde_json::json!({
            "title": spec.title,
            "element_count": spec.elements.len(),
        })
        .to_string();
        self.rendered_panels.insert(workspace_id.clone(), summary);
        self.audit(
            "host-ui",
            "render-panel",
            true,
            format!("rendered '{workspace_id}'"),
        );
        Ok(())
    }

    fn notify(
        &mut self,
        notification: wit::rslaser::plugin::types::UiNotification,
    ) -> Result<(), wit::rslaser::plugin::types::PluginError> {
        let level = match notification.level {
            wit::rslaser::plugin::types::UiNotificationLevel::Info => "info",
            wit::rslaser::plugin::types::UiNotificationLevel::Warning => "warning",
            wit::rslaser::plugin::types::UiNotificationLevel::Err => "error",
        };
        self.notifications.push(notification.message.clone());
        self.pending_effects.push(PluginHostEffect::Notification {
            plugin_id: self.policy.plugin_id.clone(),
            level: level.to_string(),
            message: notification.message.clone(),
        });
        self.audit("host-ui", "notify", true, notification.message);
        Ok(())
    }

    fn set_progress(
        &mut self,
        workspace_id: String,
        banner: Option<wit::rslaser::plugin::types::UiProgressBanner>,
    ) -> Result<(), wit::rslaser::plugin::types::PluginError> {
        self.audit(
            "host-ui",
            "set-progress",
            true,
            format!("workspace='{workspace_id}' active={}", banner.is_some()),
        );
        Ok(())
    }
}

/// Fuel-bounded `wasmtime` engine & component sandbox runner.
pub struct WasmSandbox {
    engine: wasmtime::Engine,
    fuel_limit: u64,
}

impl std::fmt::Debug for WasmSandbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmSandbox")
            .field("fuel_limit", &self.fuel_limit)
            .finish()
    }
}

fn is_out_of_fuel(err: &wasmtime::Error) -> bool {
    err.downcast_ref::<Trap>() == Some(&Trap::OutOfFuel)
        || err.to_string().to_ascii_lowercase().contains("fuel")
}

impl WasmSandbox {
    pub fn new(fuel_limit: u64) -> Result<Self, PluginError> {
        let mut cfg = wasmtime::Config::new();
        cfg.consume_fuel(true);
        cfg.wasm_component_model(true);
        let engine =
            wasmtime::Engine::new(&cfg).map_err(|e| PluginError::Runtime(e.to_string()))?;
        Ok(Self { engine, fuel_limit })
    }

    pub fn engine(&self) -> &wasmtime::Engine {
        &self.engine
    }

    pub fn fuel_limit(&self) -> u64 {
        self.fuel_limit
    }

    /// Compile and execute a WAT/Wasm module under the configured fuel limit.
    /// Returns [`PluginError::FuelExhausted`] when execution exhausts fuel (e.g. infinite loop).
    pub fn run_wat_with_fuel(&self, wat: &str, export_fn: &str) -> Result<(), PluginError> {
        let module =
            Module::new(&self.engine, wat).map_err(|e| PluginError::Runtime(e.to_string()))?;
        let mut store = Store::new(&self.engine, ());
        store
            .set_fuel(self.fuel_limit)
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        let instance = wasmtime::Instance::new(&mut store, &module, &[]).map_err(|e| {
            if is_out_of_fuel(&e) {
                PluginError::FuelExhausted
            } else {
                PluginError::Runtime(e.to_string())
            }
        })?;
        let func = instance
            .get_typed_func::<(), ()>(&mut store, export_fn)
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        func.call(&mut store, ()).map_err(|e| {
            if is_out_of_fuel(&e) {
                PluginError::FuelExhausted
            } else {
                PluginError::Runtime(e.to_string())
            }
        })
    }

    /// Instantiate a WIT `rslaser-plugin` WebAssembly component inside a live store
    /// bound to `host_state`, validate reserved command prefixes, and return the store,
    /// typed bindings, and initial `PluginMetadata`.
    pub fn instantiate_live(
        &self,
        component_bytes: &[u8],
        host_state: WasmHostState,
    ) -> Result<
        (
            Store<WasmHostState>,
            wit::RslaserPlugin,
            wit::rslaser::plugin::types::PluginMetadata,
        ),
        PluginError,
    > {
        let component = Component::new(&self.engine, component_bytes)
            .map_err(|e| PluginError::Runtime(format!("{e:#}")))?;
        let mut linker = Linker::<WasmHostState>::new(&self.engine);
        wit::RslaserPlugin::add_to_linker::<_, HasSelf<_>>(&mut linker, |state| state)
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        let mut store = Store::new(&self.engine, host_state);
        store
            .set_fuel(self.fuel_limit)
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        let bindings =
            wit::RslaserPlugin::instantiate(&mut store, &component, &linker).map_err(|e| {
                if is_out_of_fuel(&e) {
                    PluginError::FuelExhausted
                } else {
                    PluginError::Runtime(e.to_string())
                }
            })?;
        store
            .set_fuel(self.fuel_limit)
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        let meta = bindings.call_describe(&mut store).map_err(|e| {
            if is_out_of_fuel(&e) {
                PluginError::FuelExhausted
            } else {
                PluginError::Runtime(e.to_string())
            }
        })?;
        for cmd in &meta.commands {
            if is_reserved_command_id(&cmd.id) {
                return Err(PluginError::Manifest(vec![format!(
                    "plugin command '{}' uses a reserved core prefix",
                    cmd.id
                )]));
            }
        }
        Ok((store, bindings, meta))
    }

    /// Instantiate a WIT `rslaser-plugin` WebAssembly component bytes inside a fresh
    /// capability-gated store bound to `host_state`.
    pub fn instantiate_component(
        &self,
        component_bytes: &[u8],
        host_state: WasmHostState,
    ) -> Result<wit::rslaser::plugin::types::PluginMetadata, PluginError> {
        let (_store, _bindings, meta) = self.instantiate_live(component_bytes, host_state)?;
        Ok(meta)
    }
}

#[derive(Deserialize)]
struct ManifestFile {
    plugin: PluginManifest,
    #[serde(default)]
    permissions: Permissions,
}

pub fn parse_manifest(toml_text: &str) -> Result<PluginManifest, PluginError> {
    if toml_text.len() > MAX_MANIFEST_BYTES {
        return Err(PluginError::Manifest(vec![format!(
            "manifest exceeds {MAX_MANIFEST_BYTES} bytes"
        )]));
    }
    let parsed: ManifestFile = toml::from_str(toml_text)
        .map_err(|e| PluginError::Manifest(vec![format!("TOML parse error: {e}")]))?;
    let mut manifest = parsed.plugin;
    manifest.permissions = parsed.permissions;
    Ok(manifest)
}

pub fn validate_manifest(manifest: &PluginManifest) -> Result<(), PluginError> {
    let mut errs = Vec::new();
    if !is_valid_plugin_id(&manifest.id) {
        errs.push(format!(
            "plugin.id '{}' must match ^[a-z][a-z0-9_]{{1,31}}$",
            manifest.id
        ));
    }
    if manifest.name.trim().is_empty() || manifest.name.len() > 80 {
        errs.push("plugin.name must be 1..=80 characters".to_string());
    }
    if manifest.version.trim().is_empty() {
        errs.push("plugin.version is required".to_string());
    }
    if !is_safe_relative_path(&manifest.entry) {
        errs.push("plugin.entry must be a safe relative module path".to_string());
    }
    if !matches!(manifest.runtime.as_str(), "wasm" | "native-ipc") {
        errs.push(format!(
            "plugin.runtime '{}' must be 'wasm' or 'native-ipc'",
            manifest.runtime
        ));
    }
    let plat = manifest.platform.as_str();
    let valid_platform = plat == "any"
        || (plat.contains('-')
            && plat
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_'));
    if !valid_platform {
        errs.push(format!(
            "plugin.platform '{}' must be 'any' or an os-arch identifier",
            manifest.platform
        ));
    }
    if manifest.api.trim().is_empty() {
        errs.push("plugin.api is required".to_string());
    }
    if manifest.rslaser.trim().is_empty() {
        errs.push("plugin.rslaser is required".to_string());
    }
    if manifest.summary.len() > 200 {
        errs.push("plugin.summary must be at most 200 characters".to_string());
    }
    if !manifest.min_mode.is_empty()
        && !matches!(
            manifest.min_mode.as_str(),
            "operator" | "engineer" | "service"
        )
    {
        errs.push(format!(
            "plugin.min_mode '{}' must be operator, engineer, or service",
            manifest.min_mode
        ));
    }
    if manifest.permissions.network.len() > 64 {
        errs.push("permissions.network must contain at most 64 entries".to_string());
    }
    for host in &manifest.permissions.network {
        if !valid_host_pattern(host) {
            errs.push(format!(
                "permissions.network: invalid host pattern '{host}'"
            ));
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(PluginError::Manifest(errs))
    }
}

pub fn valid_host_pattern(pattern: &str) -> bool {
    if pattern.is_empty() || pattern.len() > 253 {
        return false;
    }
    if pattern != pattern.to_ascii_lowercase() {
        return false;
    }
    if pattern.contains("://") || pattern.contains('/') || pattern.contains('@') {
        return false;
    }
    let stripped_ip = pattern.trim_matches(['[', ']']);
    if stripped_ip.parse::<IpAddr>().is_ok() {
        return true;
    }
    let body = if let Some(rest) = pattern.strip_prefix("*.") {
        if !rest.contains('.') || rest.contains('*') {
            return false;
        }
        rest
    } else if pattern.contains('*') {
        return false;
    } else {
        pattern
    };
    body.split('.').all(|label| {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let bytes = label.as_bytes();
        let valid_edge = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        valid_edge(bytes[0])
            && valid_edge(bytes[bytes.len() - 1])
            && bytes.iter().all(|&b| valid_edge(b) || b == b'-')
    })
}

pub fn host_matches(host: &str, pattern: &str) -> bool {
    let h = host.to_ascii_lowercase();
    let h = h.trim_end_matches('.').trim_matches(['[', ']']);
    let p = pattern.to_ascii_lowercase();
    let p = p.trim_matches(['[', ']']);
    if let Some(suffix) = p.strip_prefix("*.") {
        let dot_suffix = format!(".{suffix}");
        h.ends_with(&dot_suffix) && h.len() > dot_suffix.len()
    } else {
        h == p
    }
}

pub fn is_reserved_command_id(cmd_id: &str) -> bool {
    RESERVED_COMMAND_PREFIXES
        .iter()
        .any(|prefix| cmd_id.starts_with(prefix))
}

/// Sign `.rsplugin` payload bytes using an `ed25519_dalek::SigningKey` (64-byte signature).
pub fn sign_rsplugin_bytes(wasm_bytes: &[u8], signing_key: &SigningKey) -> Vec<u8> {
    signing_key.sign(wasm_bytes).to_bytes().to_vec()
}

fn sha256_b64url_nopad(bytes: &[u8]) -> String {
    const TBL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(43);
    for chunk in digest.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TBL[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TBL[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TBL[((triple >> 6) & 0x3F) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TBL[(triple & 0x3F) as usize] as char);
        }
    }
    out
}

fn verify_record_entry(
    text: &str,
    entry_name: &str,
    wasm_bytes: &[u8],
    actual_hex: &str,
) -> Result<(), PluginError> {
    let actual_b64 = sha256_b64url_nopad(wasm_bytes);
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split(',');
        let Some(path) = fields.next() else {
            continue;
        };
        if path.trim() != entry_name {
            continue;
        }
        let Some(hash_field) = fields.next() else {
            return Err(PluginError::Package(format!(
                "RECORD entry missing digest for '{entry_name}'"
            )));
        };
        let digest = hash_field.trim();
        if let Some(b64) = digest.strip_prefix("sha256=") {
            if b64 != actual_b64 && !b64.eq_ignore_ascii_case(actual_hex) {
                return Err(PluginError::Package(format!(
                    "RECORD sha256 mismatch for '{entry_name}'"
                )));
            }
        } else if !digest.eq_ignore_ascii_case(actual_hex) {
            return Err(PluginError::Package(format!(
                "RECORD digest mismatch for '{entry_name}'"
            )));
        }
        if let Some(size_str) = fields.next()
            && !size_str.trim().is_empty()
            && let Ok(expected_size) = size_str.trim().parse::<usize>()
            && expected_size != wasm_bytes.len()
        {
            return Err(PluginError::Package(format!(
                "RECORD size mismatch for '{entry_name}'"
            )));
        }
        return Ok(());
    }
    Ok(())
}

fn verify_sha256sums_entry(
    text: &str,
    entry_name: &str,
    actual_hex: &str,
) -> Result<(), PluginError> {
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(digest) = parts.next() else {
            continue;
        };
        let Some(file) = parts.next() else {
            continue;
        };
        let normalized_file = file.trim_start_matches(['*', '.']).trim_start_matches('/');
        if normalized_file == entry_name {
            if !digest.eq_ignore_ascii_case(actual_hex) {
                return Err(PluginError::Package(format!(
                    "SHA256SUMS mismatch for '{entry_name}'"
                )));
            }
            return Ok(());
        }
    }
    Ok(())
}

/// Verify a `.rsplugin` ZIP archive from raw bytes (supports both `wasm` and `native-ipc`
/// runtimes, checking manifest, entry presence & non-emptiness, `SHA256SUMS`, `RECORD`, and
/// optional Ed25519 signature).
pub fn verify_rsplugin_bytes(
    zip_bytes: &[u8],
    trusted_verifying_keys: &[VerifyingKey],
) -> Result<PackageVerifyResult, PluginError> {
    let mut archive = ZipArchive::new(Cursor::new(zip_bytes))
        .map_err(|e| PluginError::Package(format!("invalid zip: {e}")))?;

    let mut files: IndexMap<String, Vec<u8>> = IndexMap::new();
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| PluginError::Package(format!("zip entry error: {e}")))?;
        let name = entry
            .name()
            .map_err(|e| PluginError::Package(format!("invalid zip entry name: {e}")))?
            .to_string();
        if !is_safe_relative_path(&name) {
            return Err(PluginError::Package(format!(
                "unsafe path in archive: '{name}'"
            )));
        }
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf)?;
        files.insert(name, buf);
    }

    let manifest_bytes = files
        .get(MANIFEST_NAME)
        .ok_or_else(|| PluginError::Package(format!("missing {MANIFEST_NAME}")))?;
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(PluginError::Manifest(vec![format!(
            "{MANIFEST_NAME} exceeds {MAX_MANIFEST_BYTES} bytes"
        )]));
    }
    let manifest_text = std::str::from_utf8(manifest_bytes)
        .map_err(|e| PluginError::Package(format!("manifest is not UTF-8: {e}")))?;

    let manifest = parse_manifest(manifest_text)?;
    validate_manifest(&manifest)?;

    let entry_bytes = files
        .get(&manifest.entry)
        .ok_or_else(|| PluginError::Package(format!("missing entry '{}'", manifest.entry)))?;
    if entry_bytes.is_empty() {
        return Err(PluginError::Package(format!(
            "entry '{}' is empty",
            manifest.entry
        )));
    }
    let wasm_sha256_hex = sha256_hex(entry_bytes);

    if let Some(sums_bytes) = files.get("SHA256SUMS") {
        let sums_text = std::str::from_utf8(sums_bytes)
            .map_err(|e| PluginError::Package(format!("SHA256SUMS is not UTF-8: {e}")))?;
        verify_sha256sums_entry(sums_text, &manifest.entry, &wasm_sha256_hex)?;
        for raw_line in sums_text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.split_whitespace();
            let (Some(digest), Some(file)) = (parts.next(), parts.next()) else {
                continue;
            };
            let normalized = file.trim_start_matches(['*', '.']).trim_start_matches('/');
            let data = files.get(normalized).ok_or_else(|| {
                PluginError::Package(format!("SHA256SUMS lists missing file '{normalized}'"))
            })?;
            let got = sha256_hex(data);
            if !digest.eq_ignore_ascii_case(&got) {
                return Err(PluginError::Package(format!(
                    "SHA256SUMS mismatch for '{normalized}'"
                )));
            }
        }
    }

    if let Some(rec_bytes) = files.get("RECORD") {
        let rec_text = std::str::from_utf8(rec_bytes)
            .map_err(|e| PluginError::Package(format!("RECORD is not UTF-8: {e}")))?;
        verify_record_entry(rec_text, &manifest.entry, entry_bytes, &wasm_sha256_hex)?;
        for raw_line in rec_text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some(path) = line.split(',').next().map(str::trim) else {
                continue;
            };
            if path.is_empty() || path == manifest.entry {
                continue;
            }
            if let Some(data) = files.get(path) {
                verify_record_entry(rec_text, path, data, &sha256_hex(data))?;
            }
        }
    }

    let sig_candidates = [
        "SIGNATURE".to_string(),
        "SIGNATURE.ed25519".to_string(),
        format!("{}.sig", manifest.entry),
    ];
    let sig_bytes: Option<&Vec<u8>> = sig_candidates.iter().find_map(|cand| files.get(cand));

    let signature_verified = if let Some(raw_sig) = sig_bytes {
        let sig = Signature::from_slice(raw_sig)
            .map_err(|e| PluginError::Signature(format!("invalid Ed25519 signature: {e}")))?;
        if trusted_verifying_keys.is_empty() {
            false
        } else {
            let ok = trusted_verifying_keys
                .iter()
                .any(|vk| vk.verify(entry_bytes, &sig).is_ok());
            if !ok {
                return Err(PluginError::Signature(
                    "signature does not match any trusted verifying key".to_string(),
                ));
            }
            true
        }
    } else if !trusted_verifying_keys.is_empty() {
        return Err(PluginError::Signature(
            "archive is unsigned but trusted verifying keys were supplied".to_string(),
        ));
    } else {
        false
    };

    Ok(PackageVerifyResult {
        manifest,
        wasm_sha256_hex,
        signature_verified,
    })
}

/// Verify a `.rsplugin` ZIP archive's manifest, SHA-256 digest, and optional Ed25519 signature.
pub fn verify_rsplugin_zip(
    zip_path: &Path,
    trusted_verifying_keys: &[VerifyingKey],
) -> Result<PackageVerifyResult, PluginError> {
    let bytes = std::fs::read(zip_path)?;
    verify_rsplugin_bytes(&bytes, trusted_verifying_keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use tempfile::tempdir;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    fn test_manifest_toml() -> &'static str {
        r#"
[plugin]
id = "demo_plug"
name = "Demo Plugin"
version = "1.0.0"
entry = "demo.wasm"
api = "3"
rslaser = ">=0.1"
summary = "Test plugin"

[permissions]
network = ["127.0.0.1", "localhost"]
secrets = true
document = true
orders = true
queue = true
machine = true
"#
    }

    fn write_rsplugin(path: &Path, manifest: &str, wasm: &[u8], extra_files: &[(&str, &[u8])]) {
        let f = std::fs::File::create(path).unwrap();
        let mut zw = ZipWriter::new(f);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        zw.start_file(MANIFEST_NAME, opts).unwrap();
        zw.write_all(manifest.as_bytes()).unwrap();
        zw.start_file("demo.wasm", opts).unwrap();
        zw.write_all(wasm).unwrap();
        for (name, bytes) in extra_files {
            zw.start_file(*name, opts).unwrap();
            zw.write_all(bytes).unwrap();
        }
        zw.finish().unwrap();
    }

    #[test]
    fn verify_rsplugin_accepts_signed_and_rejects_tampered_or_wrong_key() {
        let dir = tempdir().unwrap();
        let wasm = b"\0asm\x01\0\0\0";
        let sk = SigningKey::from_bytes(&[0x42u8; 32]);
        let vk = sk.verifying_key();
        let wrong_vk = SigningKey::from_bytes(&[0x99u8; 32]).verifying_key();
        let sig = sign_rsplugin_bytes(wasm, &sk);
        let sums = format!("{}  demo.wasm\n", sha256_hex(wasm));
        let record = format!(
            "demo.wasm,sha256={},{}\n",
            sha256_b64url_nopad(wasm),
            wasm.len()
        );

        let pkg = dir.path().join("ok.rsplugin");
        write_rsplugin(
            &pkg,
            test_manifest_toml(),
            wasm,
            &[
                ("SHA256SUMS", sums.as_bytes()),
                ("RECORD", record.as_bytes()),
                ("SIGNATURE", &sig),
            ],
        );
        let ok = verify_rsplugin_zip(&pkg, &[vk]).unwrap();
        assert!(ok.signature_verified);
        assert_eq!(ok.wasm_sha256_hex, sha256_hex(wasm));

        // Wrong verifying key fails.
        assert!(matches!(
            verify_rsplugin_zip(&pkg, &[wrong_vk]),
            Err(PluginError::Signature(_))
        ));

        // Tampered wasm fails SHA256SUMS.
        let tampered = dir.path().join("tampered.rsplugin");
        write_rsplugin(
            &tampered,
            test_manifest_toml(),
            b"\0asm\x01\0\0\x01",
            &[("SHA256SUMS", sums.as_bytes()), ("SIGNATURE", &sig)],
        );
        assert!(matches!(
            verify_rsplugin_zip(&tampered, &[vk]),
            Err(PluginError::Package(_))
        ));

        // Tampered RECORD fails.
        let bad_rec = dir.path().join("bad_rec.rsplugin");
        write_rsplugin(
            &bad_rec,
            test_manifest_toml(),
            wasm,
            &[("RECORD", b"demo.wasm,sha256=AAAA,8\n")],
        );
        assert!(matches!(
            verify_rsplugin_zip(&bad_rec, &[]),
            Err(PluginError::Package(_))
        ));
    }

    #[test]
    fn host_http_strips_auth_and_cookie_on_cross_host_redirect_and_blocks_unlisted_host() {
        let target_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let target_port = target_listener.local_addr().unwrap().port();
        let target_handle = std::thread::spawn(move || {
            let (stream, _) = target_listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut headers_seen = Vec::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" || line == "\n" {
                    break;
                }
                headers_seen.push(line.trim().to_ascii_lowercase());
            }
            let body = headers_seen.join("\n");
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let mut writer = stream;
            writer.write_all(resp.as_bytes()).unwrap();
        });

        let redir_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let redir_port = redir_listener.local_addr().unwrap().port();
        let redir_handle = std::thread::spawn(move || {
            let (mut stream, _) = redir_listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" || line == "\n" {
                    break;
                }
            }
            // Redirect from `localhost` -> `127.0.0.1` (cross-host!).
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{target_port}/final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });

        let mut state = WasmHostState::new(PluginHostPolicy {
            plugin_id: "sync".into(),
            permissions: Permissions {
                network: vec!["localhost".into(), "127.0.0.1".into()],
                ..Default::default()
            },
            granted_hosts: vec!["localhost".into(), "127.0.0.1".into()],
            ..Default::default()
        });
        let resp = state
            .execute_http_request(
                "GET",
                &format!("http://localhost:{redir_port}/start"),
                vec![
                    ("Authorization".into(), "Bearer SECRET".into()),
                    ("Cookie".into(), "sid=XYZ".into()),
                    ("X-Custom".into(), "keep".into()),
                ],
                None,
            )
            .unwrap();
        assert_eq!(resp.status, 200);
        let echoed = String::from_utf8(resp.body).unwrap();
        assert!(
            !echoed.contains("authorization:"),
            "auth header leaked: {echoed}"
        );
        assert!(
            !echoed.contains("cookie:"),
            "cookie header leaked: {echoed}"
        );
        assert!(
            echoed.contains("x-custom: keep"),
            "expected X-Custom kept: {echoed}"
        );

        redir_handle.join().unwrap();
        target_handle.join().unwrap();

        // Redirect to unlisted host must be blocked.
        let evil_redir = TcpListener::bind("127.0.0.1:0").unwrap();
        let evil_port = evil_redir.local_addr().unwrap().port();
        let evil_handle = std::thread::spawn(move || {
            let (mut stream, _) = evil_redir.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" || line == "\n" {
                    break;
                }
            }
            let resp = "HTTP/1.1 302 Found\r\nLocation: https://evil.example.org/pwn\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            stream.write_all(resp.as_bytes()).unwrap();
        });
        let blocked = state.execute_http_request(
            "GET",
            &format!("http://localhost:{evil_port}/redir"),
            vec![],
            None,
        );
        assert!(matches!(blocked, Err(PluginError::NetworkBlocked(_))));
        evil_handle.join().unwrap();
    }

    #[test]
    fn wit_host_traits_enforce_shop_document_ui_and_machine_rules() {
        use wit::rslaser::plugin::host_document::Host as _;
        use wit::rslaser::plugin::host_machine::Host as _;
        use wit::rslaser::plugin::host_shop::Host as _;
        use wit::rslaser::plugin::host_ui::Host as _;
        use wit::rslaser::plugin::types::{
            OrderRow, PluginError as WitErr, UiNotification, UiNotificationLevel, UiPanelSpec,
        };

        let mut st = WasmHostState::new(PluginHostPolicy {
            plugin_id: "erp".into(),
            permissions: Permissions {
                orders: false,
                queue: false,
                document: false,
                machine: false,
                ..Default::default()
            },
            job_active: false,
            service_machine_authority: false,
            ..Default::default()
        });
        assert!(matches!(
            st.get_document_json(),
            Err(WitErr::PermissionDenied(_))
        ));
        assert!(matches!(
            st.submit_orders(vec![OrderRow {
                reference: "PO-1".into(),
                name: "Part".into(),
                material: "S235".into(),
                thickness_mm: 3.0,
                quantity: 1,
                file_name: None,
                note: None,
            }]),
            Err(WitErr::PermissionDenied(_))
        ));
        assert!(matches!(
            st.enqueue_intake("a.dxf".into(), b"DXF".to_vec()),
            Err(WitErr::PermissionDenied(_))
        ));
        assert_eq!(st.get_status().state, "idle");
        assert!(matches!(
            wit::rslaser::plugin::host_config::Host::set_plugin_setting(
                &mut st,
                "plugins.authority".into(),
                "true".into()
            ),
            Err(WitErr::PermissionDenied(_))
        ));

        st.policy.permissions.orders = true;
        st.policy.permissions.queue = true;
        st.policy.permissions.document = true;
        assert_eq!(st.get_document_json().unwrap(), "{\"parts\":[]}");
        assert_eq!(
            st.submit_orders(vec![OrderRow {
                reference: "PO-2".into(),
                name: "Part".into(),
                material: "S235".into(),
                thickness_mm: 3.0,
                quantity: 5,
                file_name: Some("part.dxf".into()),
                note: None,
            }])
            .unwrap(),
            1
        );
        assert!(
            !st.enqueue_intake("part.dxf".into(), b"DXF".to_vec())
                .unwrap()
                .is_empty()
        );

        st.render_panel(
            "ws_erp".into(),
            UiPanelSpec {
                title: "ERP Sync".into(),
                elements: Vec::new(),
            },
        )
        .unwrap();
        assert!(st.rendered_panels.contains_key("ws_erp"));
        st.notify(UiNotification {
            level: UiNotificationLevel::Info,
            message: "Synced".into(),
        })
        .unwrap();
        assert_eq!(st.notifications, vec!["Synced"]);
    }

    #[test]
    fn instantiate_real_wit_component_from_wat_checks_describe_and_linker() {
        // Real Component Model WAT implementing the `rslaser-plugin` world `describe()` export
        // (verified directly through `wasmtime 52.0` Component Linker + fuel meter).
        let component_wat = r#"
            (component
                (type $types_sig (instance
                    (type $cmd_raw (record
                        (field "id" string)
                        (field "label" string)
                        (field "min-mode" string)
                        (field "checkable" bool)
                        (field "workspace" (option string))))
                    (export "command-metadata" (type $cmd (eq $cmd_raw)))
                    (type $ws_raw (record
                        (field "id" string)
                        (field "title" string)
                        (field "icon" (option string))
                        (field "order" u32)
                        (field "min-mode" string)
                        (field "slot" (option string))
                        (field "description" (option string))))
                    (export "workspace-metadata" (type $ws (eq $ws_raw)))
                    (type $meta_raw (record
                        (field "id" string)
                        (field "name" string)
                        (field "version" string)
                        (field "api-version" string)
                        (field "summary" string)
                        (field "commands" (list $cmd))
                        (field "workspaces" (list $ws))))
                    (export "plugin-metadata" (type $meta (eq $meta_raw)))))
                (import "rslaser:plugin/types@3.0.0" (instance $types (type $types_sig)))
                (alias export $types "plugin-metadata" (type $meta_t))
                (core module $mem
                    (memory (export "memory") 1)
                    (global $bump (mut i32) (i32.const 1024))
                    (func (export "realloc") (param $old i32) (param $old_sz i32) (param $align i32) (param $new_sz i32) (result i32)
                        (local $ptr i32)
                        (local.set $ptr (global.get $bump))
                        (global.set $bump (i32.add (local.get $ptr) (i32.and (i32.add (local.get $new_sz) (i32.const 7)) (i32.const -8))))
                        (local.get $ptr))
                    (data (i32.const 0)   "wat_plug")
                    (data (i32.const 16)  "WAT Plugin")
                    (data (i32.const 32)  "1.0.0")
                    (data (i32.const 48)  "3.0.0")
                    (data (i32.const 64)  "Inline component guest")
                    (data (i32.const 128) "ok")
                    (func (export "describe") (result i32)
                        ;; Return struct pointer at offset 256 (size 56 bytes, 4-byte aligned):
                        ;; id (0, 8), name (16, 10), version (32, 5), api-version (48, 5),
                        ;; summary (64, 22), commands (0, 0), workspaces (0, 0).
                        (i32.store (i32.const 256) (i32.const 0))
                        (i32.store (i32.const 260) (i32.const 8))
                        (i32.store (i32.const 264) (i32.const 16))
                        (i32.store (i32.const 268) (i32.const 10))
                        (i32.store (i32.const 272) (i32.const 32))
                        (i32.store (i32.const 276) (i32.const 5))
                        (i32.store (i32.const 280) (i32.const 48))
                        (i32.store (i32.const 284) (i32.const 5))
                        (i32.store (i32.const 288) (i32.const 64))
                        (i32.store (i32.const 292) (i32.const 22))
                        (i32.store (i32.const 296) (i32.const 0))
                        (i32.store (i32.const 300) (i32.const 0))
                        (i32.store (i32.const 304) (i32.const 0))
                        (i32.store (i32.const 308) (i32.const 0))
                        (i32.const 256))
                    (func (export "ok_unit") (result i32)
                        ;; result<_, string>: disc 0 at offset 320
                        (i32.store8 (i32.const 320) (i32.const 0))
                        (i32.const 320))
                    (func (export "ok_str") (param i32 i32 i32 i32) (result i32)
                        ;; result<string, string>: disc 0, ptr 128, len 2 at offset 336
                        (i32.store (i32.const 336) (i32.const 0))
                        (i32.store (i32.const 340) (i32.const 128))
                        (i32.store (i32.const 344) (i32.const 2))
                        (i32.const 336))
                )
                (core instance $m (instantiate $mem))
                (func (export "describe") (result $meta_t)
                    (canon lift (core func $m "describe") (memory (core memory $m "memory")) (realloc (core func $m "realloc"))))
                (func (export "on-activate") (result (result (error string)))
                    (canon lift (core func $m "ok_unit") (memory (core memory $m "memory")) (realloc (core func $m "realloc"))))
                (func (export "invoke-command") (param "cmd-id" string) (param "args-json" string) (result (result string (error string)))
                    (canon lift (core func $m "ok_str") (memory (core memory $m "memory")) (realloc (core func $m "realloc"))))
                (func (export "render-workspace") (param "workspace-id" string) (param "state-json" string) (result (result string (error string)))
                    (canon lift (core func $m "ok_str") (memory (core memory $m "memory")) (realloc (core func $m "realloc"))))
                (func (export "on-ui-event") (param "workspace-id" string) (param "event-json" string) (result (result string (error string)))
                    (canon lift (core func $m "ok_str") (memory (core memory $m "memory")) (realloc (core func $m "realloc"))))
            )
        "#;
        let sandbox = WasmSandbox::new(DEFAULT_FUEL_LIMIT).unwrap();
        let state = WasmHostState::new(PluginHostPolicy {
            plugin_id: "wat_plug".into(),
            ..Default::default()
        });
        let meta = sandbox
            .instantiate_component(component_wat.as_bytes(), state)
            .unwrap_or_else(|e| panic!("instantiate failed: {e:?}"));
        assert_eq!(meta.id, "wat_plug");
        assert_eq!(meta.name, "WAT Plugin");
        assert_eq!(meta.api_version, "3.0.0");
    }
}
