//! Cross-platform exclusive OS file locks that die with the process (`fs4`).
//! Mirrors `rebuild/mlaser/_oslock.py`.

use crate::safety::unix_now_s;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OwnerInfo {
    pub pid: u32,
    pub host: String,
    pub time: f64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Error)]
pub enum LockError {
    #[error("{path} is locked")]
    Held {
        path: PathBuf,
        owner: Option<OwnerInfo>,
    },
    #[error("lock IO error on {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

pub fn runtime_dir() -> PathBuf {
    if let Some(env) = std::env::var_os("MLASER_RUNTIME_DIR")
        && !env.is_empty()
    {
        return PathBuf::from(env);
    }
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR") {
        let p = PathBuf::from(xdg);
        if p.is_dir() {
            return p.join("mlaser");
        }
    }
    std::env::temp_dir().join(format!("mlaser-{}", current_uid_or_pid()))
}

fn current_uid_or_pid() -> u32 {
    #[cfg(unix)]
    {
        if let Some(user) = std::env::var_os("UID")
            && let Ok(uid) = user.to_string_lossy().parse::<u32>()
        {
            return uid;
        }
    }
    std::process::id()
}

fn hostname_best_effort() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "localhost".to_string())
}

pub fn read_owner(path: impl AsRef<Path>) -> Option<OwnerInfo> {
    let mut f = File::open(path).ok()?;
    let mut buf = String::new();
    let _ = (&mut f).take(4096).read_to_string(&mut buf);
    serde_json::from_str::<OwnerInfo>(buf.trim()).ok()
}

pub struct OsFileLock {
    path: PathBuf,
    file: Option<File>,
}

impl OsFileLock {
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
            file: None,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_held(&self) -> bool {
        self.file.is_some()
    }

    pub fn acquire(&mut self, info: BTreeMap<String, Value>) -> Result<(), LockError> {
        if self.file.is_some() {
            return Ok(());
        }
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|source| LockError::Io {
                path: self.path.clone(),
                source,
            })?;
        }
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.path)
            .map_err(|source| LockError::Io {
                path: self.path.clone(),
                source,
            })?;
        match fs4::FileExt::try_lock(&file) {
            Ok(()) => {}
            Err(fs4::TryLockError::WouldBlock) => {
                return Err(LockError::Held {
                    path: self.path.clone(),
                    owner: read_owner(&self.path),
                });
            }
            Err(fs4::TryLockError::Error(source)) => {
                return Err(LockError::Io {
                    path: self.path.clone(),
                    source,
                });
            }
        }
        let owner = OwnerInfo {
            pid: std::process::id(),
            host: hostname_best_effort(),
            time: unix_now_s(),
            extra: info,
        };
        if let Ok(raw) = serde_json::to_string(&owner) {
            let _ = file.set_len(0);
            let _ = file.seek(SeekFrom::Start(0));
            let _ = file.write_all(raw.as_bytes());
            let _ = file.write_all(b"\n");
            let _ = file.flush();
        }
        self.file = Some(file);
        Ok(())
    }

    pub fn release(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = fs4::FileExt::unlock(&file);
        }
    }
}

impl Drop for OsFileLock {
    fn drop(&mut self) {
        self.release();
    }
}
