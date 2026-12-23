//! Secret store for notification channels: OS `keyring` backend with atomic
//! `0600`-permission JSON file fallback.
//!
//! Mirrors `rebuild/rslaser/notify/secrets.py`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use tempfile::NamedTempFile;
use thiserror::Error;

pub const SERVICE: &str = "rslaser";
pub const FILE_MODE: u32 = 0o600;

#[derive(Debug, Error)]
pub enum SecretError {
    #[error("secret store I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("secret serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Abstract credential keyring backend (injectable for tests).
pub trait KeyringBackend: Send + Sync {
    fn get_password(&self, service: &str, name: &str) -> Result<Option<String>, String>;
    fn set_password(&self, service: &str, name: &str, value: &str) -> Result<(), String>;
    fn delete_password(&self, service: &str, name: &str) -> Result<(), String>;
}

/// Default OS keyring backend backed by `keyring` (`v1` feature).
pub struct OsKeyringBackend;

impl KeyringBackend for OsKeyringBackend {
    fn get_password(&self, service: &str, name: &str) -> Result<Option<String>, String> {
        let entry = keyring::Entry::new(service, name).map_err(|e| e.to_string())?;
        match entry.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn set_password(&self, service: &str, name: &str, value: &str) -> Result<(), String> {
        let entry = keyring::Entry::new(service, name).map_err(|e| e.to_string())?;
        entry.set_password(value).map_err(|e| e.to_string())
    }

    fn delete_password(&self, service: &str, name: &str) -> Result<(), String> {
        let entry = keyring::Entry::new(service, name).map_err(|e| e.to_string())?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Channel secret storage (OS keyring when available, else atomic `0600` file).
pub struct SecretStore {
    path: PathBuf,
    keyring: Mutex<Option<Arc<dyn KeyringBackend>>>,
}

impl SecretStore {
    pub fn new(path: impl AsRef<Path>, use_keyring: bool) -> Self {
        let kr: Option<Arc<dyn KeyringBackend>> = if use_keyring {
            Some(Arc::new(OsKeyringBackend))
        } else {
            None
        };
        Self {
            path: path.as_ref().to_path_buf(),
            keyring: Mutex::new(kr),
        }
    }

    pub fn with_keyring_backend(path: impl AsRef<Path>, backend: Arc<dyn KeyringBackend>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
            keyring: Mutex::new(Some(backend)),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn backend(&self) -> &'static str {
        if self.keyring.lock().is_some() {
            "keyring"
        } else {
            "file"
        }
    }

    pub fn get(&self, name: &str) -> String {
        let kr_opt = self.keyring.lock().clone();
        if let Some(kr) = kr_opt {
            match kr.get_password(SERVICE, name) {
                Ok(Some(v)) if !v.is_empty() => return v,
                Ok(_) => {}
                Err(_err) => {
                    // Keyring unavailable or locked: fall back permanently to file.
                    *self.keyring.lock() = None;
                }
            }
        }
        self.read_file().remove(name).unwrap_or_default()
    }

    pub fn has(&self, name: &str) -> bool {
        !self.get(name).is_empty()
    }

    /// Delete the secret stored under `name` (no-op if absent).
    pub fn delete(&self, name: &str) -> Result<(), SecretError> {
        self.set(name, "")
    }

    /// Store `value` under `name` (empty string deletes the secret).
    pub fn set(&self, name: &str, value: &str) -> Result<(), SecretError> {
        let kr_opt = self.keyring.lock().clone();
        if let Some(kr) = kr_opt {
            let kr_res = if value.is_empty() {
                kr.delete_password(SERVICE, name)
            } else {
                kr.set_password(SERVICE, name, value)
            };
            match kr_res {
                Ok(()) => {
                    // Never leave a stale copy in the fallback file.
                    let mut data = self.read_file();
                    if data.remove(name).is_some() {
                        self.write_file(&data)?;
                    }
                    return Ok(());
                }
                Err(_err) => {
                    *self.keyring.lock() = None;
                }
            }
        }
        let mut data = self.read_file();
        if value.is_empty() {
            data.remove(name);
        } else {
            data.insert(name.to_string(), value.to_string());
        }
        self.write_file(&data)
    }

    fn read_file(&self) -> BTreeMap<String, String> {
        let _meta = match fs::metadata(&self.path) {
            Ok(m) => m,
            Err(_) => return BTreeMap::new(),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = _meta.permissions().mode();
            if mode & 0o077 != 0 {
                let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(FILE_MODE));
            }
        }
        let text = match fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(_) => return BTreeMap::new(),
        };
        if text.trim().is_empty() {
            return BTreeMap::new();
        }
        match serde_json::from_str::<BTreeMap<String, String>>(&text) {
            Ok(map) => map,
            Err(_) => {
                let mut bad = self.path.as_os_str().to_os_string();
                bad.push(".bad");
                let mut dest = PathBuf::from(bad);
                if dest.exists() {
                    let ts = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis();
                    let mut alt = self.path.as_os_str().to_os_string();
                    alt.push(format!(".bad.{ts}"));
                    dest = PathBuf::from(alt);
                }
                let _ = fs::rename(&self.path, dest);
                BTreeMap::new()
            }
        }
    }

    fn write_file(&self, data: &BTreeMap<String, String>) -> Result<(), SecretError> {
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;

        let json_bytes = serde_json::to_vec_pretty(data)?;
        let mut tmp = NamedTempFile::new_in(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(tmp.path(), fs::Permissions::from_mode(FILE_MODE))?;
        }
        tmp.write_all(&json_bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.path).map_err(|e| e.error)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(FILE_MODE));
        }
        Ok(())
    }
}
