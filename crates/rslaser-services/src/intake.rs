//! `IntakeStore`: operator-approval inbox gating external automation & plugin submissions.
//! Nothing submitted to intake may enter the live queue or start motion without explicit approval.
//!
//! Disk layout under `<data_dir>/production/`:
//! - `inbox/<id>.json`: incoming submissions (flat or enveloped `{"format": ..., "job": {...}}`)
//! - `inbox/files/`: staged drawing uploads (deleted on reject)
//! - `pending.json`: owner-managed list of unreviewed pending submissions

use crate::queue::{JobQueue, QueueEntry, QueueStatus};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::NamedTempFile;
use thiserror::Error;
use uuid::Uuid;

pub const FORMAT: &str = "rslaser-intake/1";
pub const MAX_INTAKE_ENTRIES: usize = 500;

#[derive(Debug, Error)]
pub enum IntakeError {
    #[error("intake inbox is full (max {MAX_INTAKE_ENTRIES})")]
    InboxFull,
    #[error("intake entry not found: {0}")]
    NotFound(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntakeStatus {
    Pending,
    Approved,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntakeEntry {
    pub id: String,
    pub name: String,
    pub source: String,
    pub file_path: PathBuf,
    pub status: IntakeStatus,
    pub submitted_at_s: f64,
    pub reviewed_by: Option<String>,
    pub review_note: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IntakeMeta {
    pub quantity: u32,
    pub material: String,
    pub thickness_mm: f64,
    pub sheet: String,
    pub note: String,
    pub reference: String,
    pub client: String,
    pub upload: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct PendingFileRecord {
    #[serde(flatten)]
    entry: IntakeEntry,
    #[serde(default)]
    meta: IntakeMeta,
}

#[derive(Debug, Serialize, Deserialize)]
struct PendingFile {
    format: String,
    pending: Vec<PendingFileRecord>,
}

fn now_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("upload.bin");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "upload.bin".to_string()
    } else {
        cleaned
    }
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), IntakeError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| IntakeError::Io(e.error))?;
    Ok(())
}

fn parse_inbox_json(val: &Value, fallback_id: &str) -> Option<(IntakeEntry, IntakeMeta)> {
    let job_obj = val
        .get("job")
        .and_then(Value::as_object)
        .or_else(|| val.as_object())?;
    let path_str = job_obj
        .get("path")
        .or_else(|| job_obj.get("file_path"))
        .and_then(Value::as_str)?;
    if path_str.trim().is_empty() {
        return None;
    }
    let id = job_obj
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback_id)
        .to_string();
    let name = job_obj
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            Path::new(path_str)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&id)
                .to_string()
        });
    let source = job_obj
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or("api")
        .to_string();
    let submitted_at_s = job_obj
        .get("submitted_at_s")
        .or_else(|| job_obj.get("submitted"))
        .and_then(Value::as_f64)
        .unwrap_or_else(now_s);
    let quantity = job_obj
        .get("quantity")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as u32;
    let material = job_obj
        .get("material")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let thickness_mm = job_obj
        .get("thickness_mm")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let sheet = job_obj
        .get("sheet")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let note = job_obj
        .get("note")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let reference = job_obj
        .get("reference")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let client = job_obj
        .get("client")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let upload = job_obj
        .get("upload")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    Some((
        IntakeEntry {
            id,
            name,
            source,
            file_path: PathBuf::from(path_str),
            status: IntakeStatus::Pending,
            submitted_at_s,
            reviewed_by: None,
            review_note: note.clone(),
        },
        IntakeMeta {
            quantity,
            material,
            thickness_mm,
            sheet,
            note,
            reference,
            client,
            upload,
        },
    ))
}

#[derive(Debug, Clone, Default)]
pub struct IntakeStore {
    production_dir: Option<PathBuf>,
    entries: Vec<IntakeEntry>,
    meta: IndexMap<String, IntakeMeta>,
    load_error: Option<String>,
}

impl IntakeStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Open a persistent intake store at `<data_dir>/production/`, loading `pending.json`
    /// and scanning any unconsumed `inbox/*.json` submissions.
    pub fn open(data_dir: &Path) -> Result<Self, IntakeError> {
        let prod_dir = data_dir.join("production");
        let files_dir = prod_dir.join("inbox").join("files");
        std::fs::create_dir_all(&files_dir)?;
        let mut store = Self {
            production_dir: Some(prod_dir),
            entries: Vec::new(),
            meta: IndexMap::new(),
            load_error: None,
        };
        store.load_pending();
        let _ = store.scan();
        Ok(store)
    }

    pub fn production_dir(&self) -> Option<&Path> {
        self.production_dir.as_deref()
    }

    pub fn inbox_dir(&self) -> Option<PathBuf> {
        self.production_dir.as_ref().map(|d| d.join("inbox"))
    }

    pub fn files_dir(&self) -> Option<PathBuf> {
        self.production_dir
            .as_ref()
            .map(|d| d.join("inbox").join("files"))
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    fn pending_path(&self) -> Option<PathBuf> {
        self.production_dir.as_ref().map(|d| d.join("pending.json"))
    }

    fn load_pending(&mut self) {
        let Some(path) = self.pending_path() else {
            return;
        };
        if !path.exists() {
            return;
        }
        let raw = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                self.load_error = Some(e.to_string());
                return;
            }
        };
        if raw.is_empty() || std::str::from_utf8(&raw).is_ok_and(|s| s.trim().is_empty()) {
            return;
        }
        match serde_json::from_slice::<PendingFile>(&raw) {
            Ok(file) => {
                for rec in file.pending {
                    let id = rec.entry.id.clone();
                    self.meta.insert(id, rec.meta);
                    self.entries.push(rec.entry);
                }
            }
            Err(err) => {
                self.load_error = Some(err.to_string());
                let mut bad = path.as_os_str().to_os_string();
                bad.push(".bad");
                let mut dest = PathBuf::from(bad);
                if dest.exists() {
                    let ts = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis();
                    let mut alt = path.as_os_str().to_os_string();
                    alt.push(format!(".bad.{ts}"));
                    dest = PathBuf::from(alt);
                }
                let _ = std::fs::rename(&path, dest);
            }
        }
    }

    pub fn save_pending(&self) -> Result<(), IntakeError> {
        let Some(path) = self.pending_path() else {
            return Ok(());
        };
        let pending = self
            .entries
            .iter()
            .filter(|e| e.status == IntakeStatus::Pending)
            .map(|e| PendingFileRecord {
                entry: e.clone(),
                meta: self.meta.get(&e.id).cloned().unwrap_or_default(),
            })
            .collect();
        let file = PendingFile {
            format: FORMAT.to_string(),
            pending,
        };
        let bytes = serde_json::to_vec_pretty(&file).map_err(|e| {
            IntakeError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e))
        })?;
        atomic_write_bytes(&path, &bytes)
    }

    /// Scan `<data_dir>/production/inbox/*.json` and move valid submissions into `pending.json`.
    pub fn scan(&mut self) -> Vec<IntakeEntry> {
        let Some(inbox) = self.inbox_dir() else {
            return Vec::new();
        };
        let Ok(read_dir) = std::fs::read_dir(&inbox) else {
            return Vec::new();
        };
        let mut json_files: Vec<PathBuf> = read_dir
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|ext| ext == "json"))
            .collect();
        json_files.sort();

        let mut added = Vec::new();
        for p in json_files {
            if self.entries.len() >= MAX_INTAKE_ENTRIES {
                break;
            }
            let Ok(raw) = std::fs::read(&p) else {
                continue;
            };
            if raw.is_empty() || std::str::from_utf8(&raw).is_ok_and(|s| s.trim().is_empty()) {
                continue;
            }
            let fallback_id = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("intake")
                .to_string();
            let parsed = serde_json::from_slice::<Value>(&raw)
                .ok()
                .and_then(|v| parse_inbox_json(&v, &fallback_id));
            let Some((entry, meta)) = parsed else {
                let mut bad = p.as_os_str().to_os_string();
                bad.push(".bad");
                let mut dest = PathBuf::from(bad);
                if dest.exists() {
                    let ts = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis();
                    let mut alt = p.as_os_str().to_os_string();
                    alt.push(format!(".bad.{ts}"));
                    dest = PathBuf::from(alt);
                }
                let _ = std::fs::rename(&p, dest);
                continue;
            };
            if self.entries.iter().any(|e| e.id == entry.id) {
                let _ = std::fs::remove_file(&p);
                continue;
            }
            self.meta.insert(entry.id.clone(), meta);
            added.push(entry.clone());
            self.entries.push(entry);
            let _ = std::fs::remove_file(&p);
        }
        if !added.is_empty() {
            let _ = self.save_pending();
        }
        added
    }

    pub fn entries(&self) -> &[IntakeEntry] {
        &self.entries
    }

    pub fn entry_meta(&self, id: &str) -> Option<&IntakeMeta> {
        self.meta.get(id)
    }

    pub fn submit(
        &mut self,
        name: impl Into<String>,
        source: impl Into<String>,
        file_bytes: &[u8],
    ) -> Result<String, IntakeError> {
        if self.entries.len() >= MAX_INTAKE_ENTRIES {
            return Err(IntakeError::InboxFull);
        }
        let id = Uuid::new_v4().to_string();
        let name = name.into();
        let safe_name = sanitize_filename(&name);
        let dir = self
            .files_dir()
            .unwrap_or_else(|| std::env::temp_dir().join("rslaser_intake"));
        std::fs::create_dir_all(&dir)?;
        let file_path = dir.join(format!("{id}_{safe_name}"));
        std::fs::write(&file_path, file_bytes)?;

        let entry = IntakeEntry {
            id: id.clone(),
            name,
            source: source.into(),
            file_path,
            status: IntakeStatus::Pending,
            submitted_at_s: now_s(),
            reviewed_by: None,
            review_note: String::new(),
        };
        self.meta.insert(
            id.clone(),
            IntakeMeta {
                quantity: 1,
                upload: true,
                ..IntakeMeta::default()
            },
        );
        self.entries.push(entry);
        let _ = self.save_pending();
        Ok(id)
    }

    /// Approve a pending submission in-place (legacy signature).
    pub fn approve(
        &mut self,
        id: &str,
        operator: impl Into<String>,
    ) -> Result<IntakeEntry, IntakeError> {
        let entry = self
            .entries
            .iter_mut()
            .find(|e| e.id == id)
            .ok_or_else(|| IntakeError::NotFound(id.to_string()))?;
        entry.status = IntakeStatus::Approved;
        entry.reviewed_by = Some(operator.into());
        entry.review_note.clear();
        let out = entry.clone();
        let _ = self.save_pending();
        Ok(out)
    }

    /// Approve a pending submission and enqueue it directly into `queue` (`auto_advance = false`).
    pub fn approve_to_queue(
        &mut self,
        id: &str,
        queue: &mut JobQueue,
        operator: impl Into<String>,
    ) -> Result<QueueEntry, IntakeError> {
        let pos = self
            .entries
            .iter()
            .position(|e| e.id == id)
            .ok_or_else(|| IntakeError::NotFound(id.to_string()))?;
        let mut entry = self.entries.remove(pos);
        let meta = self.meta.shift_remove(id).unwrap_or_default();
        entry.status = IntakeStatus::Approved;
        entry.reviewed_by = Some(operator.into());
        let q_entry = QueueEntry {
            id: format!("intake_{}", entry.id),
            name: entry.name,
            file_path: entry.file_path.to_string_lossy().to_string(),
            material: meta.material,
            thickness_mm: meta.thickness_mm,
            sheets_total: meta.quantity.max(1),
            sheets_done: 0,
            auto_advance: false,
            status: QueueStatus::Pending,
        };
        queue.enqueue(q_entry.clone());
        let _ = self.save_pending();
        Ok(q_entry)
    }

    /// Reject a pending submission, removing uploaded drawing copies stored under `inbox/files/`.
    pub fn reject(
        &mut self,
        id: &str,
        operator: impl Into<String>,
        note: impl Into<String>,
    ) -> Result<(), IntakeError> {
        let idx = self
            .entries
            .iter()
            .position(|e| e.id == id)
            .ok_or_else(|| IntakeError::NotFound(id.to_string()))?;
        let should_delete_upload = self.is_staged_upload(id, &self.entries[idx].file_path);
        let file_path = self.entries[idx].file_path.clone();
        if self.production_dir.is_some() {
            self.entries.remove(idx);
            self.meta.shift_remove(id);
        } else {
            self.entries[idx].status = IntakeStatus::Rejected;
            self.entries[idx].reviewed_by = Some(operator.into());
            self.entries[idx].review_note = note.into();
        }
        if should_delete_upload && file_path.exists() {
            let _ = std::fs::remove_file(&file_path);
        }
        let _ = self.save_pending();
        Ok(())
    }

    fn is_staged_upload(&self, id: &str, path: &Path) -> bool {
        if self.meta.get(id).is_some_and(|m| m.upload) {
            return true;
        }
        if let Some(files_dir) = self.files_dir()
            && let (Ok(canon_p), Ok(canon_dir)) = (path.canonicalize(), files_dir.canonicalize())
        {
            return canon_p.starts_with(canon_dir);
        }
        false
    }

    pub fn pending_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.status == IntakeStatus::Pending)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    #[test]
    fn inbox_scan_approve_to_queue_and_reject_deletes_upload() {
        let dir = tempdir().unwrap();
        let inbox = dir.path().join("production/inbox");
        let files = inbox.join("files");
        std::fs::create_dir_all(&files).unwrap();
        let fa = files.join("a.dxf");
        let fb = files.join("b.dxf");
        std::fs::write(&fa, b"DXF A").unwrap();
        std::fs::write(&fb, b"DXF B").unwrap();

        std::fs::write(
            inbox.join("sub_a.json"),
            serde_json::to_vec(&json!({
                "id": "ia",
                "name": "BracketA",
                "path": fa.to_str().unwrap(),
                "quantity": 3,
                "material": "SS304",
                "thickness_mm": 3.0,
                "upload": true
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            inbox.join("sub_b.json"),
            serde_json::to_vec(&json!({
                "id": "ib",
                "name": "RejectB",
                "path": fb.to_str().unwrap(),
                "upload": true
            }))
            .unwrap(),
        )
        .unwrap();

        let mut intake = IntakeStore::open(dir.path()).unwrap();
        assert_eq!(intake.pending_count(), 2);

        let mut queue = JobQueue::open(dir.path()).unwrap();
        let qe = intake.approve_to_queue("ia", &mut queue, "alice").unwrap();
        assert_eq!(qe.sheets_total, 3);
        assert!(!qe.auto_advance);
        assert!(dir.path().join("production/queue.json").is_file());

        intake.reject("ib", "alice", "wrong thickness").unwrap();
        assert!(!fb.exists());
        assert_eq!(intake.pending_count(), 0);
    }
}
