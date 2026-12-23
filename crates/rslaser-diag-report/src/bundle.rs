//! Local, offline, read-only diagnostic ZIP bundler with PII/secret/path redaction
//! and strict exclusion of vendor license/challenge registers (`59500`, `59503`).

use crate::ledger::{atomic_write_bytes, format_timestamp_utc};
use rslaser_machine::{FaultRecord, TransitionRecord};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

/// Vendor challenge / licence registers strictly excluded from diagnostic exports.
pub const EXCLUDED_REGISTERS: [u32; 2] = [59500, 59503];

/// Replacement token for redacted secrets and personal data.
pub const REDACTED: &str = "<redacted>";

/// Substrings (matched against the final dotted segment of a config key) treated as secrets.
pub const SECRET_KEY_WORDS: &[&str] = &[
    "token",
    "password",
    "passwd",
    "passphrase",
    "secret",
    "credential",
    "apikey",
    "api_key",
    "auth",
    "cookie",
    "private_key",
    "signing",
];

/// Personal data and notification channel keys replaced by [`REDACTED`].
pub const PERSONAL_KEYS: &[&str] = &[
    "smtp_user",
    "smtp_from",
    "smtp_to",
    "email_from",
    "email_to",
    "ntfy_topic",
    "webhook_url",
    "user",
    "username",
    "user_name",
    "email",
    "e_mail",
    "mail",
    "phone",
    "operator_name",
    "full_name",
];

/// Key suffixes identifying network host values marked with [`NETWORK_MARK`].
pub const HOST_KEY_SUFFIXES: &[&str] = &["host", "server", "hostname", "address", "ip"];

/// Marker prefix for non-card network hosts after dropping URL path and query.
pub const NETWORK_MARK: &str = "[network host] ";

pub const LOG_BUDGET: usize = 24_000_000;
pub const LOG_FILE_CAP: usize = 6_000_000;
pub const EVENT_TEXT_CAP: usize = 400;
pub const FRAME_HEX_CAP: usize = 512;

#[derive(Debug, Error)]
pub enum BundleError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("zip error: {0}")]
    Zip(String),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

/// One captured TX/RX frame entry from `SafetySupervisor`'s ring buffer.
/// Populated from cached state only — never sends card requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameRingEntry {
    pub timestamp_ms: u64,
    pub direction: String,
    pub register: Option<u32>,
    pub raw_hex: String,
    pub summary: String,
}

/// Snapshot of `SafetySupervisor` and `SafetyFsm` state captured for offline diagnostics.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SupervisorDiagSnapshot {
    pub safety_state: String,
    pub armed: bool,
    pub fault: Option<FaultRecord>,
    pub transitions: Vec<TransitionRecord>,
    pub halt_records: Vec<Value>,
    pub recent_frames: Vec<FrameRingEntry>,
    pub unanswered_frames: Vec<FrameRingEntry>,
}

/// Caller-collected diagnostic sources. Every field is optional / may be empty.
#[derive(Debug, Clone, Default)]
pub struct BundleSources {
    pub log_dirs: Vec<PathBuf>,
    pub ui_log_dirs: Vec<PathBuf>,
    pub config: Option<BTreeMap<String, Value>>,
    pub config_profile: String,
    pub config_error: String,
    pub machine_params_hard: BTreeMap<String, String>,
    pub machine_params_manu: BTreeMap<String, String>,
    pub machine_param_defaults_hard: BTreeMap<String, String>,
    pub machine_param_defaults_manu: BTreeMap<String, String>,
    pub card_host: String,
    pub supervisor: Option<SupervisorDiagSnapshot>,
    pub alarm_history: Vec<Value>,
    pub plan_summary: Option<Value>,
    pub include_drawing: bool,
    pub drawing_bytes: Option<Vec<u8>>,
    pub drawing_name: String,
    pub extra: BTreeMap<String, Value>,
}

/// Audit record explaining one redacted configuration key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactionNote {
    pub key: String,
    pub reason: String,
}

/// Output of [`redact_config`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RedactedConfig {
    pub values: BTreeMap<String, Value>,
    pub notes: Vec<RedactionNote>,
}

/// One entry listed by [`contents`] before the operator saves the ZIP.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleEntry {
    pub archive_path: String,
    pub description: String,
    pub approx_bytes: usize,
}

fn home_dirs() -> Vec<String> {
    let mut dirs = Vec::new();
    for var in ["HOME", "USERPROFILE"] {
        if let Ok(h) = std::env::var(var)
            && !h.is_empty()
            && h != "~"
            && h != "/"
            && h != "\\"
        {
            if h.contains('\\') {
                dirs.push(h.replace('\\', "/"));
            }
            dirs.push(h);
        }
    }
    dirs.sort_by(|a, b| b.len().cmp(&a.len()));
    dirs.dedup();
    dirs
}

fn path_starts_with(s: &str, prefix: &str) -> bool {
    let case_insensitive = prefix.contains('\\')
        || (prefix.len() >= 2
            && prefix.as_bytes()[1] == b':'
            && prefix.as_bytes()[0].is_ascii_alphabetic());
    if !s.is_char_boundary(prefix.len()) && !case_insensitive {
        return false;
    }
    let matched = if case_insensitive {
        s.len() >= prefix.len()
            && s.is_char_boundary(prefix.len())
            && s[..prefix.len()].eq_ignore_ascii_case(prefix)
    } else {
        s.starts_with(prefix)
    };
    if !matched {
        return false;
    }
    if s.len() == prefix.len() {
        return true;
    }
    matches!(s.as_bytes()[prefix.len()], b'/' | b'\\')
}

/// Match a home-directory prefix starting strictly at byte offset `pos` of `s`.
/// Returns the byte length of the matched `/home/<user>`-like prefix.
fn match_home_prefix_at(s: &str, pos: usize) -> Option<usize> {
    let tail = &s[pos..];
    let bytes = tail.as_bytes();

    let after_root = if bytes.len() >= 10 && bytes[..10].eq_ignore_ascii_case(b"/var/home/") {
        Some(10)
    } else if bytes.len() >= 6 && bytes[..6].eq_ignore_ascii_case(b"/home/") {
        Some(6)
    } else if bytes.len() >= 7 && bytes[..7].eq_ignore_ascii_case(b"/Users/") {
        Some(7)
    } else if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        let rest = &bytes[3..];
        if rest.len() >= 6
            && rest[..5].eq_ignore_ascii_case(b"Users")
            && matches!(rest[5], b'\\' | b'/')
        {
            Some(9)
        } else if rest.len() >= 23
            && rest[..22].eq_ignore_ascii_case(b"Documents and Settings")
            && matches!(rest[22], b'\\' | b'/')
        {
            Some(26)
        } else {
            None
        }
    } else {
        None
    }?;

    let mut end = after_root;
    for (rel, ch) in tail[after_root..].char_indices() {
        if matches!(ch, '\\' | '/' | '"' | '\'') || ch.is_whitespace() {
            end = after_root + rel;
            break;
        }
        end = after_root + rel + ch.len_utf8();
    }
    if end > after_root { Some(end) } else { None }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn replace_home_prefixes(input: &str) -> String {
    let mut text = input.to_string();
    for h in home_dirs() {
        let mut rebuilt = String::with_capacity(text.len());
        let mut idx = 0;
        while idx < text.len() {
            if path_starts_with(&text[idx..], &h)
                && (idx + h.len() == text.len()
                    || matches!(
                        text.as_bytes()[idx + h.len()],
                        b'/' | b'\\' | b'"' | b'\'' | b' ' | b'\t' | b'\r' | b'\n'
                    ))
            {
                rebuilt.push('~');
                idx += h.len();
            } else if let Some(ch) = text[idx..].chars().next() {
                rebuilt.push(ch);
                idx += ch.len_utf8();
            } else {
                break;
            }
        }
        text = rebuilt;
    }
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if let Some(len) = match_home_prefix_at(&text, i) {
            out.push('~');
            i += len;
        } else if let Some(ch) = text[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn is_bearer_token_delim(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';' | ')' | ']' | '}')
}

fn redact_bearer_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let rest = &input[i..];
        let boundary_ok = i == 0
            || input[..i]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_ascii_alphanumeric() && c != '_');
        if boundary_ok && rest.len() >= 7 && rest.as_bytes()[..6].eq_ignore_ascii_case(b"bearer") {
            let ws_len = rest[6..]
                .char_indices()
                .take_while(|(_, c)| c.is_ascii_whitespace() && *c != '\n' && *c != '\r')
                .map(|(idx, c)| idx + c.len_utf8())
                .last()
                .unwrap_or(0);
            if ws_len > 0 {
                let tok_start = 6 + ws_len;
                let tok_len = rest[tok_start..]
                    .char_indices()
                    .find(|(_, c)| is_bearer_token_delim(*c))
                    .map_or(rest.len() - tok_start, |(idx, _)| idx);
                if tok_len > 0 {
                    out.push_str(&rest[..tok_start]);
                    out.push_str(REDACTED);
                    i += tok_start + tok_len;
                    continue;
                }
            }
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_query_secret_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "key"
        || lower == "sig"
        || lower == "signature"
        || SECRET_KEY_WORDS.iter().any(|w| lower.contains(w))
}

fn redact_url_secrets_in_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if let Some(scheme_len) = scheme_prefix_len(&input[i..]) {
            let start = i;
            let after_scheme = start + scheme_len;
            let end = input[after_scheme..]
                .char_indices()
                .find(|(_, c)| c.is_whitespace() || matches!(c, '"' | '\'' | '>' | ')'))
                .map_or(input.len(), |(off, _)| after_scheme + off);
            let url = &input[start..end];
            out.push_str(&redact_inline_url(url));
            i = end;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn redact_inline_url(url: &str) -> String {
    let Some(scheme_len) = scheme_prefix_len(url) else {
        return url.to_string();
    };
    let scheme = &url[..scheme_len];
    let rest = &url[scheme_len..];
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    let tail = &rest[auth_end..];

    let mut out = String::with_capacity(url.len());
    out.push_str(scheme);
    if let Some(at) = authority.rfind('@') {
        out.push_str(REDACTED);
        out.push('@');
        out.push_str(&authority[at + 1..]);
    } else {
        out.push_str(authority);
    }

    // Redact sensitive query/fragment parameters while preserving harmless ones.
    if let Some(qpos) = tail.find('?') {
        out.push_str(&tail[..qpos + 1]);
        let (query, frag) = match tail[qpos + 1..].find('#') {
            Some(fpos) => (
                &tail[qpos + 1..qpos + 1 + fpos],
                Some(&tail[qpos + 1 + fpos..]),
            ),
            None => (&tail[qpos + 1..], None),
        };
        for (idx, pair) in query.split('&').enumerate() {
            if idx > 0 {
                out.push('&');
            }
            if let Some(eq) = pair.find('=') {
                let k = &pair[..eq];
                out.push_str(k);
                out.push('=');
                if is_query_secret_name(k) {
                    out.push_str(REDACTED);
                } else {
                    out.push_str(&pair[eq + 1..]);
                }
            } else {
                out.push_str(pair);
            }
        }
        if let Some(f) = frag {
            out.push_str(f);
        }
    } else {
        out.push_str(tail);
    }
    out
}

const INLINE_SECRET_KEYS: &[&str] = &[
    "x-api-key",
    "client_secret",
    "access_token",
    "auth_token",
    "api_key",
    "apikey",
    "passphrase",
    "password",
    "passwd",
    "secret",
    "token",
];

fn redact_inline_kv_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let rest = &input[i..];
        let boundary_ok = i == 0
            || input[..i]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
        let mut matched = false;
        if boundary_ok {
            for &key in INLINE_SECRET_KEYS {
                if rest.len() > key.len()
                    && rest.as_bytes()[..key.len()].eq_ignore_ascii_case(key.as_bytes())
                {
                    let after_key = &rest[key.len()..];
                    // Allow optional whitespace before `=` or `:`
                    let ws1 = after_key
                        .char_indices()
                        .take_while(|(_, c)| *c == ' ' || *c == '\t')
                        .map(|(idx, c)| idx + c.len_utf8())
                        .last()
                        .unwrap_or(0);
                    let after_ws1 = &after_key[ws1..];
                    if let Some(sep_ch) = after_ws1.chars().next()
                        && (sep_ch == '=' || sep_ch == ':')
                    {
                        let after_sep = &after_ws1[sep_ch.len_utf8()..];
                        let ws2 = after_sep
                            .char_indices()
                            .take_while(|(_, c)| *c == ' ' || *c == '\t')
                            .map(|(idx, c)| idx + c.len_utf8())
                            .last()
                            .unwrap_or(0);
                        let val_start = &after_sep[ws2..];
                        let val_len = if let Some(quote) = val_start.chars().next()
                            && (quote == '"' || quote == '\'')
                        {
                            val_start[1..]
                                .find(quote)
                                .map_or(val_start.len(), |end| end + 2)
                        } else {
                            val_start
                                .char_indices()
                                .find(|(_, c)| is_bearer_token_delim(*c) || *c == '&')
                                .map_or(val_start.len(), |(idx, _)| idx)
                        };
                        if val_len > 0 && &val_start[..val_len] != REDACTED {
                            let prefix_len = key.len() + ws1 + sep_ch.len_utf8() + ws2;
                            out.push_str(&rest[..prefix_len]);
                            out.push_str(REDACTED);
                            i += prefix_len + val_len;
                            matched = true;
                            break;
                        }
                    }
                }
            }
        }
        if !matched {
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn parse_ipv4_prefix(s: &str) -> Option<(usize, &str)> {
    let bytes = s.as_bytes();
    let mut pos = 0usize;
    for oct in 0..4 {
        let start = pos;
        let mut val: u32 = 0;
        let mut digits = 0usize;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() && digits < 3 {
            val = val * 10 + (bytes[pos] - b'0') as u32;
            pos += 1;
            digits += 1;
        }
        if digits == 0 || val > 255 {
            return None;
        }
        if digits > 1 && bytes[start] == b'0' {
            return None;
        }
        if oct < 3 {
            if pos >= bytes.len() || bytes[pos] != b'.' {
                return None;
            }
            pos += 1;
        }
    }
    if pos < bytes.len() && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'.') {
        return None;
    }
    Some((pos, &s[..pos]))
}

fn redact_ipv4_secrets(input: &str, card_host: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let boundary_ok = i == 0
            || input[..i]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_ascii_alphanumeric() && c != '.');
        if boundary_ok
            && let Some((len, ip)) = parse_ipv4_prefix(&input[i..])
            && !matches!(ip, "127.0.0.1" | "0.0.0.0")
            && (card_host.is_empty() || !ip.eq_ignore_ascii_case(card_host))
        {
            out.push_str(NETWORK_MARK);
            out.push_str(REDACTED);
            i += len;
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Replace any user home directory prefix in free text / logs with `~`,
/// scrub inline Bearer tokens, URL credentials/secret query parameters,
/// inline `key=value` / `key: value` secrets (passwords, API keys, tokens),
/// and non-loopback IPv4 host/IP literals.
pub fn redact_text(input: &str) -> String {
    let home_scrubbed = replace_home_prefixes(input);
    let bearer_scrubbed = redact_bearer_tokens(&home_scrubbed);
    let url_scrubbed = redact_url_secrets_in_text(&bearer_scrubbed);
    let kv_scrubbed = redact_inline_kv_secrets(&url_scrubbed);
    redact_ipv4_secrets(&kv_scrubbed, "")
}

/// Variant of [`redact_text`] that preserves `card_host` verbatim when scrubbing IPv4 literals.
pub fn redact_text_with_card_host(input: &str, card_host: &str) -> String {
    let home_scrubbed = replace_home_prefixes(input);
    let bearer_scrubbed = redact_bearer_tokens(&home_scrubbed);
    let url_scrubbed = redact_url_secrets_in_text(&bearer_scrubbed);
    let kv_scrubbed = redact_inline_kv_secrets(&url_scrubbed);
    redact_ipv4_secrets(&kv_scrubbed, card_host)
}

fn short_home_path(rest: &str) -> String {
    let trimmed = rest.trim_start_matches(['/', '\\']);
    if trimmed.is_empty() {
        "~".to_string()
    } else {
        let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
        format!("~/…/{base}")
    }
}

/// Replace a path under a user home directory with `~/…/<file_name>`.
pub fn redact_path(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    for h in home_dirs() {
        if path_starts_with(path, &h) {
            return short_home_path(&path[h.len()..]);
        }
    }
    if let Some(rest) = path.strip_prefix('~') {
        return short_home_path(rest);
    }
    if let Some(len) = match_home_prefix_at(path, 0) {
        return short_home_path(&path[len..]);
    }
    redact_text(path)
}

fn last_key_segment(key: &str) -> String {
    key.rsplit(['.', '['])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn is_secret_key(key: &str) -> bool {
    let last = last_key_segment(key);
    SECRET_KEY_WORDS.iter().any(|w| last.contains(w))
}

fn is_personal_key(key: &str) -> bool {
    let last = last_key_segment(key);
    PERSONAL_KEYS.contains(&last.as_str())
}

fn is_host_key(key: &str) -> bool {
    let last = last_key_segment(key);
    HOST_KEY_SUFFIXES
        .iter()
        .any(|s| last == *s || last.ends_with(&format!("_{s}")))
}

fn scheme_prefix_len(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    let mut i = 1;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'+' | b'-' | b'.'))
    {
        i += 1;
    }
    if bytes.len() >= i + 3 && &bytes[i..i + 3] == b"://" {
        Some(i + 3)
    } else {
        None
    }
}

fn is_empty_value(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(m) => m.is_empty(),
        _ => false,
    }
}

fn mark_url(s: &str, card_host: &str) -> String {
    let Some(scheme_len) = scheme_prefix_len(s) else {
        return format!("{NETWORK_MARK}{REDACTED}");
    };
    let scheme = &s[..scheme_len - 3];
    let rest = &s[scheme_len..];
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    let tail = &rest[auth_end..];

    let (has_userinfo, hostport) = match authority.rfind('@') {
        Some(at) => (true, &authority[at + 1..]),
        None => (false, authority),
    };
    let host = if let Some(after_bracket) = hostport.strip_prefix('[') {
        after_bracket.split(']').next().unwrap_or("")
    } else {
        hostport.split(':').next().unwrap_or("")
    };

    if !card_host.is_empty() && host.eq_ignore_ascii_case(card_host) && !has_userinfo {
        return s.to_string();
    }

    let (path, rest_qf) = match tail.find(['?', '#']) {
        Some(idx) => (&tail[..idx], &tail[idx..]),
        None => (tail, ""),
    };
    let has_tail = !(path.is_empty() || path == "/") || !rest_qf.is_empty();
    let suffix = if has_tail { "/…" } else { "" };
    format!("{NETWORK_MARK}{scheme}://{hostport}{suffix}")
}

fn walk_redact(key: &str, value: &Value, card_host: &str, notes: &mut Vec<RedactionNote>) -> Value {
    if !key.is_empty() && is_secret_key(key) {
        if is_empty_value(value) {
            return value.clone();
        }
        notes.push(RedactionNote {
            key: key.to_string(),
            reason: "secret".to_string(),
        });
        return Value::String(REDACTED.to_string());
    }
    if !key.is_empty() && is_personal_key(key) {
        if is_empty_value(value) {
            return value.clone();
        }
        notes.push(RedactionNote {
            key: key.to_string(),
            reason: "personal data".to_string(),
        });
        return Value::String(REDACTED.to_string());
    }

    match value {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                let child_key = if key.is_empty() {
                    k.clone()
                } else {
                    format!("{key}.{k}")
                };
                out.insert(k.clone(), walk_redact(&child_key, v, card_host, notes));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let child_key = format!("{key}[{i}]");
                    walk_redact(&child_key, v, card_host, notes)
                })
                .collect(),
        ),
        Value::String(s) if !s.is_empty() => {
            if scheme_prefix_len(s).is_some() {
                let marked = mark_url(s, card_host);
                if marked != *s {
                    notes.push(RedactionNote {
                        key: key.to_string(),
                        reason: "network host (path and query dropped)".to_string(),
                    });
                }
                return Value::String(marked);
            }
            if is_host_key(key) {
                if s == card_host || matches!(s.as_str(), "localhost" | "127.0.0.1" | "::1") {
                    return Value::String(s.clone());
                }
                notes.push(RedactionNote {
                    key: key.to_string(),
                    reason: "network host".to_string(),
                });
                return Value::String(format!("{NETWORK_MARK}{s}"));
            }
            let out = redact_path(s);
            if out != *s {
                notes.push(RedactionNote {
                    key: key.to_string(),
                    reason: "path under the home directory".to_string(),
                });
            }
            Value::String(out)
        }
        _ => value.clone(),
    }
}

/// Redact secrets, personal keys, home-directory paths, and non-card network hosts.
pub fn redact_config(values: &BTreeMap<String, Value>, card_host: &str) -> RedactedConfig {
    let mut out = BTreeMap::new();
    let mut notes = Vec::new();
    for (k, v) in values {
        out.insert(k.clone(), walk_redact(k, v, card_host, &mut notes));
    }
    RedactedConfig { values: out, notes }
}

/// Drop any captured frame addressing [`EXCLUDED_REGISTERS`] (`59500`, `59503`).
pub fn filter_excluded_frames(frames: &[FrameRingEntry]) -> Vec<FrameRingEntry> {
    frames
        .iter()
        .filter(|f| match f.register {
            Some(reg) => !EXCLUDED_REGISTERS.contains(&reg),
            None => true,
        })
        .cloned()
        .collect()
}

fn scrub_frame(frame: &FrameRingEntry) -> FrameRingEntry {
    FrameRingEntry {
        timestamp_ms: frame.timestamp_ms,
        direction: frame.direction.clone(),
        register: frame.register,
        raw_hex: truncate_chars(&frame.raw_hex, FRAME_HEX_CAP),
        summary: truncate_chars(&redact_text(&frame.summary), EVENT_TEXT_CAP),
    }
}

fn scrub_value_with_card_host(key: &str, value: &Value, card_host: &str) -> Value {
    match value {
        Value::String(s) => {
            if !card_host.is_empty()
                && !key.is_empty()
                && is_host_key(key)
                && s.eq_ignore_ascii_case(card_host)
            {
                Value::String(s.clone())
            } else {
                Value::String(redact_text_with_card_host(s, card_host))
            }
        }
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|v| scrub_value_with_card_host(key, v, card_host))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    let child = if key.is_empty() {
                        k.clone()
                    } else {
                        format!("{key}.{k}")
                    };
                    (k.clone(), scrub_value_with_card_host(&child, v, card_host))
                })
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn scrub_value(value: &Value) -> Value {
    scrub_value_with_card_host("", value, "")
}

fn safe_name(name: &str) -> String {
    let base = name
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("drawing.rsz");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ' ' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(100)
        .collect();
    if cleaned.is_empty() {
        "drawing.rsz".to_string()
    } else {
        cleaned
    }
}

/// Pure-Rust FIPS 180-4 SHA-256 hex digest for machine parameter checksums.
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

fn is_app_log_name(name: &str) -> bool {
    if name == "crash.log" || name == "rslaser.log" || name == "audit.log" {
        return true;
    }
    for prefix in ["rslaser.log.", "audit.log."] {
        if let Some(suffix) = name.strip_prefix(prefix) {
            return !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit());
        }
    }
    false
}

fn is_ui_log_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".log") || lower.ends_with(".txt")
}

fn collect_log_files(log_dirs: &[PathBuf], ui_log_dirs: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let mut found: Vec<(SystemTime, String, PathBuf)> = Vec::new();
    for (label, dirs, is_app) in [("app", log_dirs, true), ("ui", ui_log_dirs, false)] {
        for dir in dirs {
            let Ok(rd) = fs::read_dir(dir) else {
                continue;
            };
            for entry in rd.flatten() {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if !ft.is_file() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                let keep = if is_app {
                    is_app_log_name(&name)
                } else {
                    is_ui_log_name(&name)
                };
                if !keep {
                    continue;
                }
                let mtime = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(UNIX_EPOCH);
                found.push((mtime, format!("logs/{label}/{name}"), entry.path()));
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (_, archive_name, path) in found {
        if seen.insert(archive_name.clone()) {
            out.push((archive_name, path));
        }
    }
    out
}

fn read_tail(path: &Path, cap: usize) -> Result<(Vec<u8>, bool), std::io::Error> {
    let mut file = File::open(path)?;
    let size = file.seek(SeekFrom::End(0))?;
    if size <= cap as u64 {
        file.seek(SeekFrom::Start(0))?;
        let mut buf = Vec::with_capacity(size as usize);
        file.read_to_end(&mut buf)?;
        return Ok((buf, false));
    }
    file.seek(SeekFrom::Start(size - cap as u64))?;
    let mut data = Vec::with_capacity(cap);
    file.read_to_end(&mut data)?;
    if let Some(nl) = data.iter().take(4096).position(|&b| b == b'\n') {
        Ok((data[nl + 1..].to_vec(), true))
    } else {
        Ok((data, true))
    }
}

fn dump_json_pretty_with_card_host(value: &Value, card_host: &str) -> Result<Vec<u8>, BundleError> {
    let scrubbed = scrub_value_with_card_host("", value, card_host);
    Ok(serde_json::to_vec_pretty(&scrubbed)?)
}

fn dump_json_pretty(value: &Value) -> Result<Vec<u8>, BundleError> {
    dump_json_pretty_with_card_host(value, "")
}

fn build_system_info() -> Value {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    json!({
        "app": {
            "name": "rslaser",
            "version": env!("CARGO_PKG_VERSION"),
            "runtime": "rust",
        },
        "os": {
            "family": std::env::consts::FAMILY,
            "os": std::env::consts::OS,
        },
        "cpu": {
            "arch": std::env::consts::ARCH,
            "count": cpus,
            "pointer_width": (std::mem::size_of::<usize>() * 8),
        },
        "offline": true,
        "card_io": false,
    })
}

fn build_params_section(sources: &BundleSources) -> Value {
    if sources.machine_params_hard.is_empty() && sources.machine_params_manu.is_empty() {
        return json!({ "available": false });
    }
    let canonical = json!({
        "hard": &sources.machine_params_hard,
        "manu": &sources.machine_params_manu,
    });
    let canonical_bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    let hash = sha256_hex(&canonical_bytes);

    let mut changed = Vec::new();
    for (k, v) in &sources.machine_params_hard {
        if sources.machine_param_defaults_hard.get(k) != Some(v) {
            changed.push(format!("hard:{k}"));
        }
    }
    for (k, v) in &sources.machine_params_manu {
        if sources.machine_param_defaults_manu.get(k) != Some(v) {
            changed.push(format!("manu:{k}"));
        }
    }
    changed.sort();

    json!({
        "available": true,
        "sha256": hash,
        "profile": if sources.config_profile.is_empty() { Value::Null } else { Value::String(sources.config_profile.clone()) },
        "summary": {
            "files": {
                "hard": sources.machine_params_hard.len(),
                "manu": sources.machine_params_manu.len(),
            },
            "differs_from_defaults": changed.len(),
            "changed_keys": changed,
        },
        "values": canonical,
    })
}

fn build_controller_section(sources: &BundleSources) -> Value {
    let Some(sup) = &sources.supervisor else {
        return json!({ "available": false });
    };
    let recent: Vec<FrameRingEntry> = filter_excluded_frames(&sup.recent_frames)
        .iter()
        .map(scrub_frame)
        .collect();
    let unanswered: Vec<FrameRingEntry> = filter_excluded_frames(&sup.unanswered_frames)
        .iter()
        .map(scrub_frame)
        .collect();
    let fault = sup.fault.as_ref().map(|f| {
        json!({
            "reason": truncate_chars(&redact_text(&f.reason), EVENT_TEXT_CAP),
            "timestamp_s": f.timestamp_s,
        })
    });
    let transitions: Vec<Value> = sup
        .transitions
        .iter()
        .map(|t| {
            json!({
                "timestamp_s": t.timestamp_s,
                "from": t.from,
                "to": t.to,
                "reason": truncate_chars(&redact_text(&t.reason), EVENT_TEXT_CAP),
            })
        })
        .collect();
    json!({
        "available": true,
        "card_host": if sources.card_host.is_empty() { Value::Null } else { Value::String(sources.card_host.clone()) },
        "safety_state": sup.safety_state,
        "armed": sup.armed,
        "fault": fault,
        "transitions": transitions,
        "halt_records": sup.halt_records.iter().map(scrub_value).collect::<Vec<_>>(),
        "recent_frames": recent,
        "unanswered_frames": unanswered,
    })
}

fn build_readme(created: &str, drawing_included: bool) -> String {
    let drawing_clause = if drawing_included { ", drawing/" } else { "" };
    [
        "rslaser diagnostic bundle",
        &format!("created {created}, rslaser {}", env!("CARGO_PKG_VERSION")),
        "",
        "This file was written locally on the operator's computer and was not sent anywhere.",
        &format!(
            "Contents: system.json, config.json (redacted), machine_parameters.json, controller.json, \
             alarm_history.json, plan.json, logs/ (newest first, size-limited), manifest.json{drawing_clause}."
        ),
        "",
        "Left out: tokens, passwords, notification credentials, e-mail addresses and user names",
        "(replaced by <redacted>); paths under the home directory are shortened to ~/…/<name>;",
        "network hosts other than the card's are marked [network host] with path and query removed;",
        "the drawing's geometry unless explicitly opted in; vendor licence/activation registers",
        "are strictly excluded and never exported.",
        "No card command was sent to make this bundle: it holds cached state only.",
        "",
    ]
    .join("\n")
}

fn now_unix_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn build_files(sources: &BundleSources) -> Result<BTreeMap<String, Vec<u8>>, BundleError> {
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let now_s = now_unix_s();
    let created = format_timestamp_utc(now_s);

    files.insert(
        "system.json".to_string(),
        dump_json_pretty(&build_system_info())?,
    );

    let cfg_map = sources.config.clone().unwrap_or_default();
    let redacted = redact_config(&cfg_map, &sources.card_host);
    let redaction_count = redacted.notes.len();
    let config_obj = json!({
        "profile": if sources.config_profile.is_empty() { Value::Null } else { Value::String(sources.config_profile.clone()) },
        "config": redacted.values,
        "load_error": if sources.config_error.is_empty() { Value::Null } else { Value::String(redact_text(&sources.config_error)) },
        "redactions": redacted.notes,
    });
    files.insert(
        "config.json".to_string(),
        dump_json_pretty_with_card_host(&config_obj, &sources.card_host)?,
    );

    files.insert(
        "machine_parameters.json".to_string(),
        dump_json_pretty(&build_params_section(sources))?,
    );
    files.insert(
        "controller.json".to_string(),
        dump_json_pretty_with_card_host(&build_controller_section(sources), &sources.card_host)?,
    );
    files.insert(
        "alarm_history.json".to_string(),
        dump_json_pretty(&Value::Array(sources.alarm_history.clone()))?,
    );
    files.insert(
        "plan.json".to_string(),
        dump_json_pretty(&sources.plan_summary.clone().unwrap_or_else(|| json!({})))?,
    );

    for (k, v) in &sources.extra {
        let path = format!("extra/{}.json", safe_name(k));
        files.insert(path, dump_json_pretty(v)?);
    }

    let mut budget = LOG_BUDGET;
    let mut log_manifest = Vec::new();
    for (archive_name, path) in collect_log_files(&sources.log_dirs, &sources.ui_log_dirs) {
        if budget == 0 {
            log_manifest.push(json!({
                "name": archive_name,
                "included": false,
                "reason": "size budget reached",
            }));
            continue;
        }
        let take = LOG_FILE_CAP.min(budget);
        match read_tail(&path, take) {
            Ok((raw, truncated)) => {
                let text =
                    redact_text_with_card_host(&String::from_utf8_lossy(&raw), &sources.card_host);
                let consumed = if truncated { take } else { raw.len() };
                budget = budget.saturating_sub(consumed);
                log_manifest.push(json!({
                    "name": archive_name,
                    "included": true,
                    "bytes": raw.len(),
                    "truncated_to_newest": truncated,
                }));
                files.insert(archive_name, text.into_bytes());
            }
            Err(err) => {
                log_manifest.push(json!({
                    "name": archive_name,
                    "included": false,
                    "reason": err.to_string(),
                }));
            }
        }
    }

    let mut drawing_included = false;
    if sources.include_drawing
        && let Some(bytes) = &sources.drawing_bytes
        && !bytes.is_empty()
    {
        let drawing_path = format!("drawing/{}", safe_name(&sources.drawing_name));
        files.insert(drawing_path, bytes.clone());
        drawing_included = true;
    }

    let mut file_names: Vec<String> = files.keys().cloned().collect();
    file_names.push("manifest.json".to_string());
    file_names.push("README.txt".to_string());
    file_names.sort();

    // Note: intentionally omit literal vendor register numbers from manifest/README text.
    let manifest = json!({
        "created": created,
        "app": {
            "name": "rslaser",
            "version": env!("CARGO_PKG_VERSION"),
            "runtime": "rust",
        },
        "files": file_names,
        "logs": log_manifest,
        "drawing_included": drawing_included,
        "redactions": redaction_count,
        "excluded_register_count": EXCLUDED_REGISTERS.len(),
        "offline": true,
        "card_io": false,
    });
    files.insert("manifest.json".to_string(), dump_json_pretty(&manifest)?);
    files.insert(
        "README.txt".to_string(),
        build_readme(&created, drawing_included).into_bytes(),
    );
    Ok(files)
}

fn entry_description(path: &str) -> &'static str {
    match path {
        "README.txt" => "What this bundle is and what was left out",
        "manifest.json" => "Bundle manifest, file list, redaction count, and log status",
        "system.json" => "Version, OS, CPU architecture, and offline flags",
        "config.json" => "Settings (secrets, personal data, and home paths redacted)",
        "machine_parameters.json" => "Machine parameters: SHA-256, summary, and values",
        "controller.json" => "Cached safety state, transitions, halts, and filtered frames",
        "alarm_history.json" => "Alarm and fault history",
        "plan.json" => "Plan / job summary of the current document (no geometry)",
        p if p.starts_with("logs/") => "Application and UI logs (newest first, size-limited)",
        p if p.starts_with("drawing/") => "Current drawing (explicitly opted in)",
        p if p.starts_with("extra/") => "Additional diagnostic section",
        _ => "Diagnostic bundle entry",
    }
}

fn ordered_names(files: &BTreeMap<String, Vec<u8>>) -> Vec<String> {
    let mut order = Vec::with_capacity(files.len());
    for first in ["README.txt", "manifest.json"] {
        if files.contains_key(first) {
            order.push(first.to_string());
        }
    }
    for name in files.keys() {
        if name != "README.txt" && name != "manifest.json" {
            order.push(name.clone());
        }
    }
    order
}

/// Preview the archive entries that [`write_bundle`] would produce.
pub fn contents(sources: &BundleSources) -> Vec<BundleEntry> {
    let mut entries = vec![
        BundleEntry {
            archive_path: "README.txt".into(),
            description: entry_description("README.txt").into(),
            approx_bytes: 700,
        },
        BundleEntry {
            archive_path: "manifest.json".into(),
            description: entry_description("manifest.json").into(),
            approx_bytes: 512,
        },
        BundleEntry {
            archive_path: "system.json".into(),
            description: entry_description("system.json").into(),
            approx_bytes: 320,
        },
        BundleEntry {
            archive_path: "config.json".into(),
            description: entry_description("config.json").into(),
            approx_bytes: sources.config.as_ref().map_or(128, |m| m.len() * 64 + 128),
        },
        BundleEntry {
            archive_path: "machine_parameters.json".into(),
            description: entry_description("machine_parameters.json").into(),
            approx_bytes: (sources.machine_params_hard.len() + sources.machine_params_manu.len())
                * 48
                + 128,
        },
        BundleEntry {
            archive_path: "controller.json".into(),
            description: entry_description("controller.json").into(),
            approx_bytes: sources.supervisor.as_ref().map_or(64, |s| {
                256 + (filter_excluded_frames(&s.recent_frames).len()
                    + filter_excluded_frames(&s.unanswered_frames).len())
                    * 160
            }),
        },
        BundleEntry {
            archive_path: "alarm_history.json".into(),
            description: entry_description("alarm_history.json").into(),
            approx_bytes: sources.alarm_history.len() * 128 + 32,
        },
        BundleEntry {
            archive_path: "plan.json".into(),
            description: entry_description("plan.json").into(),
            approx_bytes: sources
                .plan_summary
                .as_ref()
                .map_or(16, |v| serde_json::to_vec(v).map_or(128, |b| b.len())),
        },
    ];
    for k in sources.extra.keys() {
        let p = format!("extra/{}.json", safe_name(k));
        entries.push(BundleEntry {
            description: entry_description(&p).into(),
            archive_path: p,
            approx_bytes: 256,
        });
    }
    let logs = collect_log_files(&sources.log_dirs, &sources.ui_log_dirs);
    if !logs.is_empty() {
        entries.push(BundleEntry {
            archive_path: "logs/".into(),
            description:
                "rslaser.log, audit.log, crash.log and UI logs, newest first, size-limited".into(),
            approx_bytes: logs
                .iter()
                .map(|(_, p)| {
                    fs::metadata(p).map_or(0, |m| m.len().min(LOG_FILE_CAP as u64) as usize)
                })
                .sum::<usize>()
                .min(LOG_BUDGET),
        });
    }
    if sources.include_drawing
        && let Some(bytes) = &sources.drawing_bytes
        && !bytes.is_empty()
    {
        let p = format!("drawing/{}", safe_name(&sources.drawing_name));
        entries.push(BundleEntry {
            description: entry_description(&p).into(),
            archive_path: p,
            approx_bytes: bytes.len(),
        });
    }
    entries
}

/// Write the redacted diagnostic bundle ZIP into an in-memory buffer.
pub fn write_bundle_bytes(sources: &BundleSources) -> Result<Vec<u8>, BundleError> {
    let files = build_files(sources)?;
    let order = ordered_names(&files);
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zf = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(6));
        for name in &order {
            zf.start_file(name, opts)
                .map_err(|e| BundleError::Zip(e.to_string()))?;
            zf.write_all(&files[name])?;
        }
        zf.finish().map_err(|e| BundleError::Zip(e.to_string()))?;
    }
    Ok(cursor.into_inner())
}

/// Write the redacted diagnostic bundle ZIP atomically to `out_path`.
pub fn write_bundle(
    sources: &BundleSources,
    out_path: &Path,
) -> Result<Vec<BundleEntry>, BundleError> {
    let files = build_files(sources)?;
    let order = ordered_names(&files);
    let mut cursor = Cursor::new(Vec::new());
    let mut entries = Vec::with_capacity(order.len());
    {
        let mut zf = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(6));
        for name in &order {
            let data = &files[name];
            zf.start_file(name, opts)
                .map_err(|e| BundleError::Zip(e.to_string()))?;
            zf.write_all(data)?;
            entries.push(BundleEntry {
                archive_path: name.clone(),
                description: entry_description(name).to_string(),
                approx_bytes: data.len(),
            });
        }
        zf.finish().map_err(|e| BundleError::Zip(e.to_string()))?;
    }
    atomic_write_bytes(out_path, &cursor.into_inner())?;
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn sha256_matches_fips_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn redact_text_handles_utf8_bearer_urls_and_windows_homes() {
        let s = "üäö Authorization: Bearer eyJ.abc.def https://alice:pw@example.com/p?token=xyz&ok=1 C:\\Users\\bob\\job.rsz";
        let out = redact_text(s);
        assert!(!out.contains("eyJ.abc.def"));
        assert!(!out.contains("alice:pw"));
        assert!(!out.contains("token=xyz"));
        assert!(out.contains("ok=1"));
        assert!(!out.contains("C:\\Users\\bob"));
        assert!(out.contains("üäö"));
        assert_eq!(
            redact_path("C:\\Users\\bob\\docs\\part.dxf"),
            "~/…/part.dxf"
        );
        assert_eq!(redact_path("/home/alice"), "~");
        assert_eq!(redact_path("/var/home/alice/a.log"), "~/…/a.log");
    }

    #[test]
    fn bundle_opt_in_drawing_and_log_tail_redaction() {
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("rslaser.log");
        fs::write(&log_path, "line1 /home/secretuser/x.rsz Bearer tok123\n").unwrap();
        let sources = BundleSources {
            log_dirs: vec![dir.path().to_path_buf()],
            include_drawing: true,
            drawing_bytes: Some(b"DRAWING_DATA".to_vec()),
            drawing_name: "part.rsz".into(),
            machine_params_hard: BTreeMap::from([("k".into(), "2".into())]),
            machine_param_defaults_hard: BTreeMap::from([("k".into(), "1".into())]),
            ..Default::default()
        };
        let bytes = write_bundle_bytes(&sources).unwrap();
        let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut drawing = Vec::new();
        zip.by_name("drawing/part.rsz")
            .unwrap()
            .read_to_end(&mut drawing)
            .unwrap();
        assert_eq!(drawing, b"DRAWING_DATA");

        let mut log_txt = String::new();
        zip.by_name("logs/app/rslaser.log")
            .unwrap()
            .read_to_string(&mut log_txt)
            .unwrap();
        assert!(!log_txt.contains("/home/secretuser"));
        assert!(!log_txt.contains("tok123"));

        let mut params_txt = String::new();
        zip.by_name("machine_parameters.json")
            .unwrap()
            .read_to_string(&mut params_txt)
            .unwrap();
        assert!(params_txt.contains("\"differs_from_defaults\": 1"));
    }

    #[test]
    fn redact_text_scrubs_api_keys_passwords_and_ipv4_hosts() {
        let s = "api_key=sk_live_987 password: \"hunter2\" Bearer tok_abc connecting 192.168.10.42 ok=1";
        let out = redact_text(s);
        assert!(!out.contains("sk_live_987"), "leaked api_key: {out}");
        assert!(!out.contains("hunter2"), "leaked password: {out}");
        assert!(!out.contains("tok_abc"), "leaked bearer: {out}");
        assert!(!out.contains("192.168.10.42"), "leaked IPv4: {out}");
        assert!(out.contains("ok=1"), "clobbered harmless kv: {out}");
    }
}
