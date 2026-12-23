//! Persistent alarm history ring & JSONL store (`alarm_history.jsonl` / `alarms.jsonl`).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;
use thiserror::Error;

pub const FILE_NAME: &str = "alarm_history.jsonl";
pub const LEDGER_ALARMS_FILE: &str = "alarms.jsonl";

#[derive(Debug, Error)]
pub enum AlarmHistoryError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlarmHistoryEntry {
    pub id: String,
    pub code: u32,
    pub kind: String,
    pub message: String,
    pub raised_at_s: f64,
    pub cleared_at_s: Option<f64>,
    pub acknowledged: bool,
}

impl AlarmHistoryEntry {
    pub fn is_active(&self) -> bool {
        self.cleared_at_s.is_none()
    }

    pub fn duration_s(&self) -> Option<f64> {
        self.cleared_at_s.map(|c| (c - self.raised_at_s).max(0.0))
    }
}

fn parse_jsonl_entry(line: &str, idx: usize) -> Option<AlarmHistoryEntry> {
    let val: Value = serde_json::from_str(line).ok()?;
    if let Ok(entry) = serde_json::from_value::<AlarmHistoryEntry>(val.clone()) {
        return Some(entry);
    }
    let obj = val.as_object()?;
    let code = obj.get("code").and_then(Value::as_u64).unwrap_or(0) as u32;
    let kind = obj
        .get("kind")
        .or_else(|| obj.get("alarm_kind"))
        .and_then(Value::as_str)
        .unwrap_or("alarm")
        .to_string();
    let message = obj
        .get("message")
        .or_else(|| obj.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let raised_at_s = obj
        .get("raised_at_s")
        .or_else(|| obj.get("raised_at"))
        .or_else(|| obj.get("raised"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let cleared_at_s = obj
        .get("cleared_at_s")
        .or_else(|| obj.get("cleared_at"))
        .or_else(|| obj.get("cleared"))
        .and_then(Value::as_f64);
    let acknowledged = obj
        .get("acknowledged")
        .and_then(Value::as_bool)
        .unwrap_or(cleared_at_s.is_some());
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("alarm_{code}_{idx}"));
    Some(AlarmHistoryEntry {
        id,
        code,
        kind,
        message,
        raised_at_s,
        cleared_at_s,
        acknowledged,
    })
}

fn atomic_write_text(path: &Path, text: &str) -> Result<(), AlarmHistoryError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(text.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)
        .map_err(|e| AlarmHistoryError::Io(e.error))?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct AlarmHistory {
    cap: usize,
    path: Option<PathBuf>,
    entries: Vec<AlarmHistoryEntry>,
    load_error: Option<String>,
}

impl Default for AlarmHistory {
    fn default() -> Self {
        Self::new(1000)
    }
}

impl AlarmHistory {
    pub fn new(cap: usize) -> Self {
        Self {
            cap,
            path: None,
            entries: Vec::new(),
            load_error: None,
        }
    }

    /// Open a persistent JSONL alarm history file (keeping readable lines and quarantining
    /// unreadable files to `<name>.bad`).
    pub fn open(path: impl Into<PathBuf>, cap: usize) -> Result<Self, AlarmHistoryError> {
        let p = path.into();
        let mut hist = Self {
            cap,
            path: Some(p.clone()),
            entries: Vec::new(),
            load_error: None,
        };
        hist.load_file(&p, true);
        Ok(hist)
    }

    /// Open alarm history under `data_dir`, loading `alarm_history.jsonl` and merging any
    /// additional entries present in `alarms.jsonl` written by the production ledger.
    pub fn open_for_data_dir(data_dir: &Path, cap: usize) -> Result<Self, AlarmHistoryError> {
        let primary = data_dir.join(FILE_NAME);
        let mut hist = Self::open(primary, cap)?;
        let ledger_alarms = data_dir.join(LEDGER_ALARMS_FILE);
        if ledger_alarms.exists() {
            hist.load_file(&ledger_alarms, false);
        }
        let report_alarms = data_dir.join("Report").join(LEDGER_ALARMS_FILE);
        if report_alarms.exists() {
            hist.load_file(&report_alarms, false);
        }
        Ok(hist)
    }

    fn load_file(&mut self, path: &Path, quarantine_bad: bool) {
        if !path.exists() {
            return;
        }
        let raw = match std::fs::read(path) {
            Ok(b) => b,
            Err(err) => {
                self.load_error = Some(err.to_string());
                return;
            }
        };
        let text = String::from_utf8_lossy(&raw);
        let mut bad_lines = 0usize;
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match parse_jsonl_entry(trimmed, idx) {
                Some(entry) => {
                    let dup = self.entries.iter().any(|e| {
                        e.code == entry.code
                            && e.message == entry.message
                            && (e.raised_at_s - entry.raised_at_s).abs() < 1e-6
                    });
                    if !dup {
                        self.push_bounded(entry);
                    }
                }
                None => {
                    bad_lines += 1;
                }
            }
        }
        if bad_lines > 0 && quarantine_bad {
            self.load_error = Some(format!("{bad_lines} unreadable line(s)"));
            let mut bad_name = path.as_os_str().to_os_string();
            bad_name.push(".bad");
            let bad_path = PathBuf::from(bad_name);
            let _ = std::fs::write(&bad_path, &raw);
        }
    }

    fn push_bounded(&mut self, entry: AlarmHistoryEntry) {
        if self.cap == 0 {
            return;
        }
        while self.entries.len() >= self.cap {
            self.entries.remove(0);
        }
        self.entries.push(entry);
    }

    pub fn cap(&self) -> usize {
        self.cap
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub fn entries(&self) -> &[AlarmHistoryEntry] {
        &self.entries
    }

    pub fn newest_first(&self) -> Vec<&AlarmHistoryEntry> {
        self.entries.iter().rev().collect()
    }

    pub fn active(&self) -> Vec<&AlarmHistoryEntry> {
        self.entries
            .iter()
            .rev()
            .filter(|e| e.is_active())
            .collect()
    }

    pub fn record(&mut self, entry: AlarmHistoryEntry) {
        self.push_bounded(entry);
        let _ = self.save();
    }

    pub fn close_by_code(&mut self, code: u32, cleared_at_s: f64) -> usize {
        let mut closed = 0usize;
        for entry in &mut self.entries {
            if entry.code == code && entry.cleared_at_s.is_none() {
                entry.cleared_at_s = Some(cleared_at_s);
                closed += 1;
            }
        }
        if closed > 0 {
            let _ = self.save();
        }
        closed
    }

    pub fn acknowledge(&mut self, id: &str) -> bool {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            entry.acknowledged = true;
            let _ = self.save();
            true
        } else {
            false
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        let _ = self.save();
    }

    pub fn save(&self) -> Result<(), AlarmHistoryError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let mut buf = String::new();
        for entry in &self.entries {
            buf.push_str(&serde_json::to_string(entry)?);
            buf.push('\n');
        }
        atomic_write_text(path, &buf)
    }

    /// Append a single entry directly to `alarms.jsonl` inside `data_dir` in ledger format.
    pub fn append_ledger_alarm(
        data_dir: &Path,
        entry: &AlarmHistoryEntry,
    ) -> Result<(), AlarmHistoryError> {
        let path = data_dir.join(LEDGER_ALARMS_FILE);
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let payload = serde_json::json!({
            "raised_at": entry.raised_at_s,
            "cleared_at": entry.cleared_at_s,
            "code": entry.code,
            "kind": entry.kind,
            "text": entry.message,
            "axis": Value::Null,
            "job_name": "",
        });
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        writeln!(file, "{}", serde_json::to_string(&payload)?)?;
        file.flush()?;
        Ok(())
    }
}
