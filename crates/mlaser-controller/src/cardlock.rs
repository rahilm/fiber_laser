//! Per-card exclusive OS file lock built on `mlaser_machine::OsFileLock`.
//! Mirrors `rebuild/mlaser/controller/cardlock.py`.

use mlaser_machine::{OsFileLock, OwnerInfo};
use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error)]
#[error("the motion card at {host}:{port} is in use by another mlaser")]
pub struct CardBusy {
    pub host: String,
    pub port: u16,
    pub owner: Option<OwnerInfo>,
}

pub fn enabled() -> bool {
    match std::env::var("MLASER_CARD_LOCK") {
        Ok(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "no" | "false" | "off"
        ),
        Err(_) => true,
    }
}

pub fn card_key(host: &str, port: u16) -> String {
    let h = host.trim();
    let norm = match h.to_ascii_lowercase().as_str() {
        "localhost" => "127.0.0.1".to_string(),
        _ => h
            .parse::<std::net::IpAddr>()
            .map(|ip| ip.to_string())
            .unwrap_or_else(|_| h.to_ascii_lowercase()),
    };
    let clean: String = norm
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{clean}-{port}")
}

pub fn lock_path(host: &str, port: u16) -> PathBuf {
    mlaser_machine::runtime_dir().join(format!("card-{}.lock", card_key(host, port)))
}

pub fn acquire(host: &str, port: u16, transport: &str) -> Result<Option<OsFileLock>, CardBusy> {
    if !enabled() {
        return Ok(None);
    }
    let path = lock_path(host, port);
    let mut meta = std::collections::BTreeMap::new();
    meta.insert("host".to_string(), serde_json::json!(host));
    meta.insert("port".to_string(), serde_json::json!(port));
    meta.insert("transport".to_string(), serde_json::json!(transport));
    let mut lock = OsFileLock::new(&path);
    match lock.acquire(meta) {
        Ok(()) => Ok(Some(lock)),
        Err(mlaser_machine::LockError::Held { owner, .. }) => Err(CardBusy {
            host: host.to_string(),
            port,
            owner,
        }),
        Err(_) => Err(CardBusy {
            host: host.to_string(),
            port,
            owner: None,
        }),
    }
}
