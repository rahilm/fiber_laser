//! Cross-platform exclusive OS file locks that die with the process (`fs4`).
//! Mirrors `rebuild/rslaser/_oslock.py`.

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
    if let Some(env) = std::env::var_os("RSLASER_RUNTIME_DIR")
        && !env.is_empty()
    {
        return PathBuf::from(env);
    }
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR") {
        let p = PathBuf::from(xdg);
        if p.is_dir() {
            return p.join("rslaser");
        }
    }
    std::env::temp_dir().join(format!("rslaser-{}", current_uid_or_pid()))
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
        match try_lock_file(&file) {
            Ok(()) => {}
            Err(TryLockErr::WouldBlock) => {
                return Err(LockError::Held {
                    path: self.path.clone(),
                    owner: read_owner(&self.path),
                });
            }
            Err(TryLockErr::Io(source)) => {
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
            unlock_file(&file);
        }
    }
}

enum TryLockErr {
    WouldBlock,
    Io(std::io::Error),
}

#[cfg(not(windows))]
fn try_lock_file(file: &File) -> Result<(), TryLockErr> {
    match fs4::FileExt::try_lock(file) {
        Ok(()) => Ok(()),
        Err(fs4::TryLockError::WouldBlock) => Err(TryLockErr::WouldBlock),
        Err(fs4::TryLockError::Error(e)) => Err(TryLockErr::Io(e)),
    }
}

#[cfg(not(windows))]
fn unlock_file(file: &File) {
    let _ = fs4::FileExt::unlock(file);
}

/// On Windows, `LockFileEx` locks are mandatory byte-range locks (unlike Unix advisory `flock`).
/// Locking 1 byte at offset `1 << 20` (past the holder's 4 KiB JSON note, matching `_oslock.py`)
/// lets another handle open and read bytes `0..4096` for `read_owner` while still dying
/// automatically with the process handle on crash.
#[cfg(windows)]
fn try_lock_file(file: &File) -> Result<(), TryLockErr> {
    win_lock::try_lock_offset_byte(file)
}

#[cfg(windows)]
fn unlock_file(file: &File) {
    win_lock::unlock_offset_byte(file);
}

#[cfg(windows)]
mod win_lock {
    use super::TryLockErr;
    use std::fs::File;
    use std::io;
    use std::os::windows::io::{AsRawHandle, RawHandle};

    const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x0000_0001;
    const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    const ERROR_IO_PENDING: i32 = 997;
    const WIN_LOCK_OFFSET: u32 = 1 << 20;

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        h_event: RawHandle,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LockFileEx(
            h_file: RawHandle,
            dw_flags: u32,
            dw_reserved: u32,
            n_number_of_bytes_to_lock_low: u32,
            n_number_of_bytes_to_lock_high: u32,
            lp_overlapped: *mut Overlapped,
        ) -> i32;

        fn UnlockFileEx(
            h_file: RawHandle,
            dw_reserved: u32,
            n_number_of_bytes_to_unlock_low: u32,
            n_number_of_bytes_to_unlock_high: u32,
            lp_overlapped: *mut Overlapped,
        ) -> i32;
    }

    pub fn try_lock_offset_byte(file: &File) -> Result<(), TryLockErr> {
        let mut ov = Overlapped {
            internal: 0,
            internal_high: 0,
            offset: WIN_LOCK_OFFSET,
            offset_high: 0,
            h_event: std::ptr::null_mut(),
        };
        let ok = unsafe {
            LockFileEx(
                file.as_raw_handle(),
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                1,
                0,
                &mut ov,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if matches!(
            err.raw_os_error(),
            Some(ERROR_LOCK_VIOLATION | ERROR_SHARING_VIOLATION | ERROR_IO_PENDING)
        ) || err.kind() == io::ErrorKind::WouldBlock
        {
            Err(TryLockErr::WouldBlock)
        } else {
            Err(TryLockErr::Io(err))
        }
    }

    pub fn unlock_offset_byte(file: &File) {
        let mut ov = Overlapped {
            internal: 0,
            internal_high: 0,
            offset: WIN_LOCK_OFFSET,
            offset_high: 0,
            h_event: std::ptr::null_mut(),
        };
        unsafe {
            let _ = UnlockFileEx(file.as_raw_handle(), 0, 1, 0, &mut ov);
        }
    }
}

impl Drop for OsFileLock {
    fn drop(&mut self) {
        self.release();
    }
}
