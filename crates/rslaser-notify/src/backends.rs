//! Notification back ends: `ntfy` HTTP POST, HMAC-SHA256 signed JSON webhook,
//! and SMTP / STARTTLS (`lettre` with `rustls-tls` and explicit `ClientId::Domain`
//! so reverse DNS `getfqdn()` is never invoked).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hmac::{Hmac, KeyInit, Mac};
use lettre::message::header::{Header, HeaderName, HeaderValue};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::extension::ClientId;
use lettre::{Message, SmtpTransport, Transport};
use serde_json::{Map, Value};
use sha2::Sha256;
use thiserror::Error;
use ureq::tls::{TlsConfig, TlsProvider};

use crate::core::{Notification, SmtpSecurity};

pub const USER_AGENT: &str = "rslaser-notify/1";
pub const TIMEOUT_S: f64 = 8.0;
pub const SIGNATURE_HEADER: &str = "X-Rslaser-Signature";
pub const CHANNELS: &[&str] = &["ntfy", "email", "webhook"];

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Error)]
pub enum ChannelError {
    #[error("{0}")]
    Config(String),
    #[error("{0}")]
    Transport(String),
}

/// Per-channel configuration snapshot passed to a sender function.
#[derive(Debug, Clone, Default)]
pub struct ChannelConfig {
    pub server: String,
    pub topic: String,
    pub url: String,
    pub machine: String,
    pub host: String,
    pub port: u16,
    pub security: SmtpSecurity,
    pub user: String,
    pub from: String,
    pub to: String,
}

pub type SenderFn = Arc<
    dyn Fn(&Notification, &ChannelConfig, &str, f64) -> Result<String, ChannelError> + Send + Sync,
>;

/// Validate an `http://` or `https://` URL with non-empty host/authority.
pub fn check_url(url: &str) -> Result<String, ChannelError> {
    let trimmed = url.trim();
    let rest = if let Some(r) = trimmed.strip_prefix("https://") {
        r
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        r
    } else {
        return Err(ChannelError::Config(format!("not an http(s) URL: {url:?}")));
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err(ChannelError::Config(format!("not an http(s) URL: {url:?}")));
    }
    Ok(trimmed.to_string())
}

/// Format an HTTP header value: plain ASCII if pure ASCII, else RFC 2047 UTF-8 Base64.
pub fn header_text(s: &str) -> String {
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_ascii() {
        collapsed
    } else {
        format!("=?UTF-8?B?{}?=", b64_encode(collapsed.as_bytes()))
    }
}

/// Percent-encode a URL path segment (matches Python `urllib.parse.quote(topic, safe="")`).
pub fn percent_encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(hex_upper(b >> 4));
            out.push(hex_upper(b & 0x0f));
        }
    }
    out
}

/// Compute `sha256=<lowercase hex>` HMAC-SHA256 signature of `body` with `secret`.
pub fn signature(body: &[u8], secret: &str) -> String {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(body);
    let digest = mac.finalize().into_bytes();
    let mut hex = String::with_capacity(7 + digest.len() * 2);
    hex.push_str("sha256=");
    for b in digest {
        hex.push(hex_lower(b >> 4));
        hex.push(hex_lower(b & 0x0f));
    }
    hex
}

/// Build the canonical sorted-key JSON webhook payload matching `rslaser/notify/backends.py`.
pub fn webhook_body(n: &Notification, machine: &str) -> Vec<u8> {
    let mut map = BTreeMap::<String, Value>::new();
    map.insert("data".to_string(), sort_json_value(&n.data));
    map.insert("event".to_string(), Value::String(n.kind.clone()));
    map.insert("machine".to_string(), Value::String(machine.to_string()));
    map.insert("message".to_string(), Value::String(n.message.clone()));
    map.insert("priority".to_string(), Value::from(n.priority));
    map.insert("t".to_string(), Value::from(n.t));
    map.insert(
        "tags".to_string(),
        Value::Array(n.tags.iter().map(|t| Value::String(t.clone())).collect()),
    );
    map.insert("title".to_string(), Value::String(n.title.clone()));
    serde_json::to_vec(&map).unwrap_or_else(|_| b"{}".to_vec())
}

fn sort_json_value(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let sorted: BTreeMap<String, Value> = m
                .iter()
                .map(|(k, val)| (k.clone(), sort_json_value(val)))
                .collect();
            let mut out = Map::new();
            for (k, val) in sorted {
                out.insert(k, val);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(sort_json_value).collect()),
        other => other.clone(),
    }
}

/// Determine a safe EHLO domain name without performing reverse DNS (`getfqdn()`).
pub fn local_hostname() -> String {
    let candidate = std::env::var("HOSTNAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .unwrap_or_default();
    let name = candidate.trim().trim_end_matches('.');
    if !name.is_empty()
        && name.len() <= 253
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        name.to_string()
    } else {
        "localhost".to_string()
    }
}

#[allow(deprecated)] // Workspace pins pure-C `ring` (no C++ `aws-lc-rs`) for rustls.
fn build_agent(timeout_s: f64) -> ureq::Agent {
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs_f64(timeout_s.max(0.1))))
        .user_agent(USER_AGENT)
        .build()
        .new_agent()
}

fn post_http(
    url: &str,
    body: &[u8],
    headers: &[(&str, &str)],
    timeout_s: f64,
) -> Result<u16, ChannelError> {
    let agent = build_agent(timeout_s);
    let mut req = agent.post(url);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let resp = req
        .send(body)
        .map_err(|e| ChannelError::Transport(format!("cannot reach {url}: {e}")))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        let reason = resp.status().canonical_reason().unwrap_or("");
        return Err(ChannelError::Transport(format!("HTTP {status} {reason}")));
    }
    Ok(status)
}

/// Send a notification via `ntfy` HTTP POST.
pub fn send_ntfy(
    n: &Notification,
    cfg: &ChannelConfig,
    secret: &str,
    timeout_s: f64,
) -> Result<String, ChannelError> {
    let base = if cfg.server.trim().is_empty() {
        "https://ntfy.sh"
    } else {
        cfg.server.as_str()
    };
    let server = check_url(base)?;
    let topic = cfg.topic.trim();
    if topic.is_empty() {
        return Err(ChannelError::Config("ntfy: no topic set".to_string()));
    }
    let url = format!(
        "{}/{}",
        server.trim_end_matches('/'),
        percent_encode_segment(topic)
    );
    let title = header_text(&n.title);
    let prio = n.priority.clamp(1, 5).to_string();
    let tags = if n.tags.is_empty() {
        None
    } else {
        Some(header_text(&n.tags.join(",")))
    };
    let auth = if secret.is_empty() {
        None
    } else {
        Some(format!("Bearer {secret}"))
    };

    let mut hdrs: Vec<(&str, &str)> = vec![
        ("Title", &title),
        ("Priority", &prio),
        ("Content-Type", "text/plain; charset=utf-8"),
    ];
    if let Some(ref t) = tags {
        hdrs.push(("Tags", t));
    }
    if let Some(ref a) = auth {
        hdrs.push(("Authorization", a));
    }
    let code = post_http(&url, n.message.as_bytes(), &hdrs, timeout_s)?;
    Ok(format!("ntfy {code}"))
}

/// Send a notification as an HMAC-SHA256 signed JSON webhook POST.
pub fn send_webhook(
    n: &Notification,
    cfg: &ChannelConfig,
    secret: &str,
    timeout_s: f64,
) -> Result<String, ChannelError> {
    let url = check_url(&cfg.url)?;
    let body = webhook_body(n, &cfg.machine);
    let sig = if secret.is_empty() {
        None
    } else {
        Some(signature(&body, secret))
    };
    let mut hdrs: Vec<(&str, &str)> = vec![
        ("Content-Type", "application/json; charset=utf-8"),
        ("X-Rslaser-Event", &n.kind),
    ];
    if let Some(ref s) = sig {
        hdrs.push((SIGNATURE_HEADER, s));
    }
    let code = post_http(&url, &body, &hdrs, timeout_s)?;
    Ok(format!("webhook {code}"))
}

#[derive(Clone)]
struct XRslaserEvent(String);

impl Header for XRslaserEvent {
    fn name() -> HeaderName {
        HeaderName::new_from_ascii_str("X-Rslaser-Event")
    }

    fn parse(s: &str) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        Ok(Self(s.to_string()))
    }

    fn display(&self) -> HeaderValue {
        HeaderValue::new(Self::name(), self.0.clone())
    }
}

/// Send a notification via SMTP / STARTTLS / SSL using `lettre` (`rustls-tls`)
/// with an explicit `ClientId::Domain` (never invokes reverse-DNS `getfqdn()`).
pub fn send_email(
    n: &Notification,
    cfg: &ChannelConfig,
    secret: &str,
    timeout_s: f64,
) -> Result<String, ChannelError> {
    let host = cfg.host.trim();
    let sender = cfg.from.trim();
    let recipients: Vec<String> = cfg
        .to
        .replace(';', ",")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if host.is_empty() || sender.is_empty() || recipients.is_empty() {
        return Err(ChannelError::Config(
            "e-mail: SMTP server, sender and recipient are required".to_string(),
        ));
    }

    let local = local_hostname();
    let domain = sender
        .rsplit_once('@')
        .map(|(_, d)| d.trim_matches([' ', '<', '>']))
        .filter(|d| !d.is_empty())
        .unwrap_or(&local);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let msg_id = format!("<rslaser.{nanos}@{domain}>");

    let mut builder = Message::builder()
        .from(
            sender
                .parse()
                .map_err(|e| ChannelError::Config(format!("e-mail: bad sender {sender:?}: {e}")))?,
        )
        .subject(&n.title)
        .message_id(Some(msg_id))
        .header(XRslaserEvent(n.kind.clone()));
    for rcpt in &recipients {
        builder = builder.to(rcpt
            .parse()
            .map_err(|e| ChannelError::Config(format!("e-mail: bad recipient {rcpt:?}: {e}")))?);
    }
    let email = builder
        .body(n.message.clone())
        .map_err(|e| ChannelError::Config(format!("e-mail: build failed: {e}")))?;

    #[allow(deprecated)] // Workspace pins pure-C `ring` (no C++ `aws-lc-rs`) for rustls.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let timeout = Duration::from_secs_f64(timeout_s.max(0.5));
    let mut transport_builder = match cfg.security {
        SmtpSecurity::Ssl => SmtpTransport::relay(host)
            .map_err(|e| ChannelError::Transport(format!("e-mail: {e}")))?
            .port(if cfg.port > 0 { cfg.port } else { 465 }),
        SmtpSecurity::StartTls => SmtpTransport::starttls_relay(host)
            .map_err(|e| ChannelError::Transport(format!("e-mail: {e}")))?
            .port(if cfg.port > 0 { cfg.port } else { 587 }),
        SmtpSecurity::None => {
            SmtpTransport::builder_dangerous(host).port(if cfg.port > 0 { cfg.port } else { 25 })
        }
    };

    transport_builder = transport_builder
        .hello_name(ClientId::Domain(local))
        .timeout(Some(timeout));
    if !cfg.user.trim().is_empty() {
        transport_builder =
            transport_builder.credentials(Credentials::new(cfg.user.clone(), secret.to_string()));
    }
    let mailer = transport_builder.build();
    mailer
        .send(&email)
        .map_err(|e| ChannelError::Transport(format!("e-mail: {e}")))?;
    Ok(format!("e-mail to {}", recipients.len()))
}

/// Build the default channel sender map (`ntfy`, `email`, `webhook`).
pub fn default_senders() -> std::collections::HashMap<String, SenderFn> {
    let mut m = std::collections::HashMap::new();
    m.insert("ntfy".to_string(), Arc::new(send_ntfy) as SenderFn);
    m.insert("email".to_string(), Arc::new(send_email) as SenderFn);
    m.insert("webhook".to_string(), Arc::new(send_webhook) as SenderFn);
    m
}

fn b64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn hex_upper(v: u8) -> char {
    match v & 0x0f {
        0..=9 => (b'0' + v) as char,
        n => (b'A' + (n - 10)) as char,
    }
}

fn hex_lower(v: u8) -> char {
    match v & 0x0f {
        0..=9 => (b'0' + v) as char,
        n => (b'a' + (n - 10)) as char,
    }
}
