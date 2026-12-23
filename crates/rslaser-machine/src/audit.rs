//! Non-blocking rotating JSONL audit logger (`rebuild/rslaser/machine/audit.py` + `logsetup.py`).

use crate::safety::unix_now_s;
use crossbeam_channel::{Sender, bounded, unbounded};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuditLevel {
    Debug,
    Info,
    Warning,
    Error,
    Critical,
}

impl AuditLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warning => "WARNING",
            Self::Error => "ERROR",
            Self::Critical => "CRITICAL",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditRecord {
    pub ts: f64,
    pub level: String,
    pub event: String,
    #[serde(flatten)]
    pub fields: BTreeMap<String, Value>,
}

pub type WriteHook = Arc<dyn Fn(&str) + Send + Sync>;

enum LogCmd {
    Audit(AuditRecord),
    Text(f64, AuditLevel, String),
    Flush(Sender<()>),
    Shutdown,
}

pub struct AuditLogger {
    dir: PathBuf,
    tx: Mutex<Option<Sender<LogCmd>>>,
    writer: Mutex<Option<JoinHandle<()>>>,
    direct: AtomicBool,
    max_bytes: u64,
    backup_count: usize,
    audit_hook: Arc<Mutex<Option<WriteHook>>>,
    file_lock: Mutex<()>,
}

fn rotate_if_needed(path: &Path, max_bytes: u64, backup_count: usize, incoming: usize) {
    if max_bytes == 0 || backup_count == 0 {
        return;
    }
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if meta.len().saturating_add(incoming as u64) <= max_bytes {
        return;
    }
    for i in (1..backup_count).rev() {
        let src = path.with_extension(format!("log.{i}"));
        let dst = path.with_extension(format!("log.{}", i + 1));
        if src.exists() {
            let _ = fs::rename(&src, &dst);
        }
    }
    let first = path.with_extension("log.1");
    let _ = fs::rename(path, first);
}

fn write_audit_line(
    dir: &Path,
    max_bytes: u64,
    backup_count: usize,
    hook: &Option<WriteHook>,
    rec: &AuditRecord,
) {
    let Ok(mut line) = serde_json::to_string(rec) else {
        return;
    };
    if let Some(h) = hook {
        h(&line);
    }
    line.push('\n');
    let path = dir.join("audit.log");
    rotate_if_needed(&path, max_bytes, backup_count, line.len());
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
        let _ = f.flush();
    }
}

fn write_text_line(
    dir: &Path,
    max_bytes: u64,
    backup_count: usize,
    ts: f64,
    level: AuditLevel,
    msg: &str,
) {
    let line = format!("{ts:.3} {} {msg}\n", level.as_str());
    let path = dir.join("rslaser.log");
    rotate_if_needed(&path, max_bytes, backup_count, line.len());
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
        let _ = f.flush();
    }
}

impl AuditLogger {
    pub fn open(
        dir: impl AsRef<Path>,
        max_bytes: u64,
        backup_count: usize,
    ) -> io::Result<Arc<Self>> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        let (tx, rx) = unbounded::<LogCmd>();
        let audit_hook: Arc<Mutex<Option<WriteHook>>> = Arc::new(Mutex::new(None));
        let hook_c = Arc::clone(&audit_hook);
        let dir_c = dir.clone();
        let writer = thread::Builder::new()
            .name("rslaser-log".to_string())
            .spawn(move || {
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        LogCmd::Audit(rec) => {
                            let h = hook_c.lock().clone();
                            write_audit_line(&dir_c, max_bytes, backup_count, &h, &rec);
                        }
                        LogCmd::Text(ts, lvl, msg) => {
                            write_text_line(&dir_c, max_bytes, backup_count, ts, lvl, &msg);
                        }
                        LogCmd::Flush(ack) => {
                            let _ = ack.send(());
                        }
                        LogCmd::Shutdown => break,
                    }
                }
            })?;
        Ok(Arc::new(Self {
            dir,
            tx: Mutex::new(Some(tx)),
            writer: Mutex::new(Some(writer)),
            direct: AtomicBool::new(false),
            max_bytes,
            backup_count,
            audit_hook,
            file_lock: Mutex::new(()),
        }))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn set_audit_write_hook(&self, hook: Option<WriteHook>) {
        *self.audit_hook.lock() = hook;
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    pub fn backup_count(&self) -> usize {
        self.backup_count
    }

    pub fn log_event(&self, event: &str, level: AuditLevel, fields: BTreeMap<String, Value>) {
        let rec = AuditRecord {
            ts: unix_now_s(),
            level: level.as_str().to_string(),
            event: event.to_string(),
            fields,
        };
        if self.direct.load(Ordering::SeqCst) {
            let _g = self.file_lock.lock();
            let h = self.audit_hook.lock().clone();
            write_audit_line(&self.dir, self.max_bytes, self.backup_count, &h, &rec);
            return;
        }
        if let Some(tx) = self.tx.lock().as_ref() {
            let _ = tx.send(LogCmd::Audit(rec));
        }
    }

    pub fn log_kv_event(&self, event: &str, level: AuditLevel, fields: BTreeMap<String, String>) {
        let map = fields
            .into_iter()
            .map(|(k, v)| (k, Value::String(v)))
            .collect();
        self.log_event(event, level, map);
    }

    pub fn log_text(&self, level: AuditLevel, message: &str) {
        let ts = unix_now_s();
        if self.direct.load(Ordering::SeqCst) {
            let _g = self.file_lock.lock();
            write_text_line(
                &self.dir,
                self.max_bytes,
                self.backup_count,
                ts,
                level,
                message,
            );
            return;
        }
        if let Some(tx) = self.tx.lock().as_ref() {
            let _ = tx.send(LogCmd::Text(ts, level, message.to_string()));
        }
    }

    pub fn flush(&self, timeout: Duration) -> bool {
        if self.direct.load(Ordering::SeqCst) {
            return true;
        }
        let tx = match self.tx.lock().clone() {
            Some(tx) => tx,
            None => return true,
        };
        let (ack_tx, ack_rx) = bounded(1);
        if tx.send(LogCmd::Flush(ack_tx)).is_err() {
            return true;
        }
        ack_rx.recv_timeout(timeout).is_ok()
    }

    pub fn drain_for_exit(&self, timeout: Duration) -> bool {
        let ok = self.flush(timeout);
        self.direct.store(true, Ordering::SeqCst);
        if let Some(tx) = self.tx.lock().take() {
            let _ = tx.send(LogCmd::Shutdown);
        }
        if let Some(h) = self.writer.lock().take() {
            let _ = h.join();
        }
        ok
    }

    pub fn write_crash(&self, text: &str) {
        let _g = self.file_lock.lock();
        let path = self.dir.join("crash.log");
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = f.write_all(text.as_bytes());
            if !text.ends_with('\n') {
                let _ = f.write_all(b"\n");
            }
            let _ = f.flush();
        }
    }

    pub fn shutdown(&self, timeout: Duration) {
        let _ = self.drain_for_exit(timeout);
    }
}

impl Drop for AuditLogger {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.lock().take() {
            let _ = tx.send(LogCmd::Shutdown);
        }
        if let Some(h) = self.writer.lock().take() {
            let _ = h.join();
        }
    }
}

static GLOBAL_AUDIT: OnceLock<Mutex<Option<Arc<AuditLogger>>>> = OnceLock::new();

pub fn set_audit_global(logger: Option<Arc<AuditLogger>>) {
    let cell = GLOBAL_AUDIT.get_or_init(|| Mutex::new(None));
    *cell.lock() = logger;
}

pub fn audit_global() -> Option<Arc<AuditLogger>> {
    GLOBAL_AUDIT.get().and_then(|c| c.lock().clone())
}
