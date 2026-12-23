//! `JobQueue`: multi-sheet job queue with disk persistence (`production/queue.json`),
//! `Running -> Interrupted` startup recovery, deduplicated sheet enqueue,
//! `keep_armed_after_next_job` chaining, and `auto_advance = false` default.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;
use thiserror::Error;
use uuid::Uuid;

pub const FORMAT: &str = "rslaser-queue/1";

#[derive(Debug, Error)]
pub enum QueueError {
    #[error("queue entry not found: {0}")]
    NotFound(String),
    #[error("queue is empty")]
    Empty,
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueStatus {
    #[default]
    Pending,
    Running,
    Done,
    Failed,
    Skipped,
    Interrupted,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QueueEntry {
    pub id: String,
    pub name: String,
    pub file_path: String,
    pub material: String,
    pub thickness_mm: f64,
    pub sheets_total: u32,
    pub sheets_done: u32,
    pub auto_advance: bool,
    pub status: QueueStatus,
}

impl QueueEntry {
    /// Construct a new pending entry with `auto_advance = false` (operator confirmation required).
    pub fn new_pending(
        name: impl Into<String>,
        file_path: impl Into<String>,
        material: impl Into<String>,
        thickness_mm: f64,
        sheets_total: u32,
    ) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            name: name.into(),
            file_path: file_path.into(),
            material: material.into(),
            thickness_mm,
            sheets_total: sheets_total.max(1),
            sheets_done: 0,
            auto_advance: false,
            status: QueueStatus::Pending,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct QueueEntryMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    layout_signature: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    remnant_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    note: String,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    extra: IndexMap<String, Value>,
}

#[derive(Debug, Serialize, Deserialize)]
struct QueueFileEntry {
    #[serde(flatten)]
    entry: QueueEntry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    layout_signature: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    remnant_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    note: String,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    extra: IndexMap<String, Value>,
}

#[derive(Debug, Serialize, Deserialize)]
struct QueueFile {
    format: String,
    entries: Vec<QueueFileEntry>,
}

/// Action directive returned to the run coordinator when a sheet finishes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueAdvanceResult {
    pub next_entry_id: Option<String>,
    pub next_sheet_no: Option<u32>,
    pub keep_armed_after_next_job: bool,
    pub disarm_now: bool,
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), QueueError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| QueueError::Io(e.error))?;
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct JobQueue {
    path: Option<PathBuf>,
    entries: Vec<QueueEntry>,
    meta: IndexMap<String, QueueEntryMeta>,
    active_id: Option<String>,
    auto_chain_armed: bool,
    load_error: Option<String>,
}

impl JobQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// Open a persistent job queue at `<data_dir>/production/queue.json` (or directly at a
    /// `.json` path), quarantining corrupt files to `.bad` and recovering any `Running` entries
    /// as `Interrupted`.
    pub fn open(data_dir: &Path) -> Result<Self, QueueError> {
        let path = if data_dir.extension().is_some_and(|e| e == "json") && !data_dir.is_dir() {
            data_dir.to_path_buf()
        } else {
            data_dir.join("production").join("queue.json")
        };
        let mut q = Self {
            path: Some(path.clone()),
            entries: Vec::new(),
            meta: IndexMap::new(),
            active_id: None,
            auto_chain_armed: false,
            load_error: None,
        };
        if path.exists() && !path.is_dir() {
            let bytes = std::fs::read(&path)?;
            if !bytes.is_empty() && !std::str::from_utf8(&bytes).is_ok_and(|s| s.trim().is_empty())
            {
                match serde_json::from_slice::<QueueFile>(&bytes) {
                    Ok(file) => {
                        for mut fe in file.entries {
                            if fe.entry.status == QueueStatus::Running {
                                fe.entry.status = QueueStatus::Interrupted;
                                fe.note =
                                    "the program ended while this sheet was running".to_string();
                            }
                            let id = fe.entry.id.clone();
                            q.meta.insert(
                                id,
                                QueueEntryMeta {
                                    layout_signature: fe.layout_signature,
                                    remnant_id: fe.remnant_id,
                                    note: fe.note,
                                    extra: fe.extra,
                                },
                            );
                            q.entries.push(fe.entry);
                        }
                    }
                    Err(err) => {
                        q.load_error = Some(err.to_string());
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
        }
        Ok(q)
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub fn save(&self) -> Result<(), QueueError> {
        let Some(ref path) = self.path else {
            return Ok(());
        };
        let entries = self
            .entries
            .iter()
            .map(|e| {
                let m = self.meta.get(&e.id).cloned().unwrap_or_default();
                QueueFileEntry {
                    entry: e.clone(),
                    layout_signature: m.layout_signature,
                    remnant_id: m.remnant_id,
                    note: m.note,
                    extra: m.extra,
                }
            })
            .collect();
        let file = QueueFile {
            format: FORMAT.to_string(),
            entries,
        };
        let bytes = serde_json::to_vec_pretty(&file)?;
        atomic_write_bytes(path, &bytes)
    }

    pub fn entries(&self) -> &[QueueEntry] {
        &self.entries
    }

    pub fn get(&self, id: &str) -> Option<&QueueEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn move_up(&mut self, id: &str) -> bool {
        let Some(pos) = self.entries.iter().position(|e| e.id == id) else {
            return false;
        };
        if pos == 0 {
            return false;
        }
        self.entries.swap(pos - 1, pos);
        let _ = self.save();
        true
    }

    pub fn move_down(&mut self, id: &str) -> bool {
        let Some(pos) = self.entries.iter().position(|e| e.id == id) else {
            return false;
        };
        if pos + 1 >= self.entries.len() {
            return false;
        }
        self.entries.swap(pos, pos + 1);
        let _ = self.save();
        true
    }

    pub fn skip(&mut self, id: &str) -> bool {
        let Some(pos) = self.entries.iter().position(|e| e.id == id) else {
            return false;
        };
        if matches!(
            self.entries[pos].status,
            QueueStatus::Done | QueueStatus::Skipped
        ) {
            return false;
        }
        self.entries[pos].status = QueueStatus::Skipped;
        if self.active_id.as_deref() == Some(id) {
            self.active_id = None;
        }
        let _ = self.save();
        true
    }

    pub fn active_id(&self) -> Option<&str> {
        self.active_id.as_deref()
    }

    pub fn auto_chain_armed(&self) -> bool {
        self.auto_chain_armed
    }

    pub fn set_auto_chain_armed(&mut self, enabled: bool) {
        self.auto_chain_armed = enabled;
    }

    pub fn entry_note(&self, id: &str) -> &str {
        self.meta.get(id).map(|m| m.note.as_str()).unwrap_or("")
    }

    pub fn set_entry_remnant(&mut self, id: &str, remnant_id: impl Into<String>) {
        self.meta.entry(id.to_string()).or_default().remnant_id = remnant_id.into();
        let _ = self.save();
    }

    pub fn enqueue(&mut self, mut entry: QueueEntry) -> String {
        if entry.id.trim().is_empty() {
            entry.id = Uuid::new_v4().to_string();
        }
        let id = entry.id.clone();
        self.entries.push(entry);
        let _ = self.save();
        id
    }

    /// Enqueue a sheet layout deduplicated by `layout_signature` (or `(file_path, material,
    /// thickness_mm)` when `layout_signature` is `None`). Identical pending entries merge by
    /// incrementing `sheets_total`. Always preserves `auto_advance = false` on newly created rows.
    pub fn enqueue_deduplicated(
        &mut self,
        mut entry: QueueEntry,
        layout_signature: Option<&str>,
    ) -> String {
        entry.auto_advance = false;
        let match_idx = self.entries.iter().position(|existing| {
            if existing.status != QueueStatus::Pending {
                return false;
            }
            let ex_meta = self.meta.get(&existing.id);
            if ex_meta.is_some_and(|m| !m.remnant_id.is_empty()) {
                return false;
            }
            match layout_signature {
                Some(sig) => ex_meta.and_then(|m| m.layout_signature.as_deref()) == Some(sig),
                None => {
                    existing.file_path == entry.file_path
                        && existing.material.eq_ignore_ascii_case(&entry.material)
                        && (existing.thickness_mm - entry.thickness_mm).abs() <= 1e-6
                }
            }
        });

        if let Some(pos) = match_idx {
            let add_qty = entry.sheets_total.max(1);
            self.entries[pos].sheets_total = self.entries[pos].sheets_total.saturating_add(add_qty);
            let id = self.entries[pos].id.clone();
            let _ = self.save();
            return id;
        }

        if entry.id.trim().is_empty() {
            entry.id = Uuid::new_v4().to_string();
        }
        let id = entry.id.clone();
        if let Some(sig) = layout_signature {
            self.meta.entry(id.clone()).or_default().layout_signature = Some(sig.to_string());
        }
        self.entries.push(entry);
        let _ = self.save();
        id
    }

    pub fn remove(&mut self, id: &str) -> bool {
        if let Some(pos) = self.entries.iter().position(|e| e.id == id) {
            self.entries.remove(pos);
            self.meta.shift_remove(id);
            if self.active_id.as_deref() == Some(id) {
                self.active_id = None;
            }
            let _ = self.save();
            true
        } else {
            false
        }
    }

    /// Retry an interrupted or failed entry by returning it to `Pending`.
    pub fn retry(&mut self, id: &str) -> Result<(), QueueError> {
        let entry = self
            .entries
            .iter_mut()
            .find(|e| e.id == id)
            .ok_or_else(|| QueueError::NotFound(id.to_string()))?;
        if matches!(
            entry.status,
            QueueStatus::Interrupted | QueueStatus::Failed | QueueStatus::Skipped
        ) {
            entry.status = QueueStatus::Pending;
            let _ = self.save();
        }
        Ok(())
    }

    /// Explicit operator confirmation alias for advancing to the next sheet.
    pub fn confirm_next_sheet(&mut self) -> Result<QueueAdvanceResult, QueueError> {
        self.start_next()
    }

    fn has_pending_after(&self, exclude_id: &str) -> bool {
        self.entries.iter().any(|e| {
            e.id != exclude_id && e.status == QueueStatus::Pending && e.sheets_done < e.sheets_total
        })
    }

    pub fn start_next(&mut self) -> Result<QueueAdvanceResult, QueueError> {
        let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.status == QueueStatus::Pending)
        else {
            return Err(QueueError::Empty);
        };
        self.entries[pos].status = QueueStatus::Running;
        let id = self.entries[pos].id.clone();
        let next_sheet_no = self.entries[pos].sheets_done.saturating_add(1);
        let auto_adv = self.entries[pos].auto_advance;
        let more_in_entry = next_sheet_no < self.entries[pos].sheets_total;
        let more_pending = self.has_pending_after(&id);
        let keep_armed = self.auto_chain_armed && auto_adv && (more_in_entry || more_pending);
        self.active_id = Some(id.clone());
        let _ = self.save();

        Ok(QueueAdvanceResult {
            next_entry_id: Some(id),
            next_sheet_no: Some(next_sheet_no),
            keep_armed_after_next_job: keep_armed,
            disarm_now: false,
        })
    }

    pub fn complete_active_sheet(&mut self, ok: bool) -> Result<QueueAdvanceResult, QueueError> {
        let active_id = self.active_id.clone().ok_or(QueueError::Empty)?;
        let pos = self
            .entries
            .iter()
            .position(|e| e.id == active_id)
            .ok_or_else(|| QueueError::NotFound(active_id.clone()))?;

        if !ok {
            self.entries[pos].status = QueueStatus::Failed;
            self.active_id = None;
            self.auto_chain_armed = false;
            let _ = self.save();
            return Ok(QueueAdvanceResult {
                next_entry_id: None,
                next_sheet_no: None,
                keep_armed_after_next_job: false,
                disarm_now: true,
            });
        }

        self.entries[pos].sheets_done = self.entries[pos].sheets_done.saturating_add(1);
        let sheets_done = self.entries[pos].sheets_done;
        let sheets_total = self.entries[pos].sheets_total;
        let auto_adv = self.entries[pos].auto_advance;

        if sheets_done < sheets_total {
            let next_sheet_no = sheets_done.saturating_add(1);
            let more_after = next_sheet_no < sheets_total || self.has_pending_after(&active_id);
            let keep_armed = self.auto_chain_armed && auto_adv && more_after;
            let _ = self.save();
            return Ok(QueueAdvanceResult {
                next_entry_id: Some(active_id),
                next_sheet_no: Some(next_sheet_no),
                keep_armed_after_next_job: keep_armed,
                disarm_now: false,
            });
        }

        // Entry finished.
        self.entries[pos].status = QueueStatus::Done;
        self.active_id = None;

        if self.auto_chain_armed
            && auto_adv
            && let Some(next_pos) = self
                .entries
                .iter()
                .position(|e| e.status == QueueStatus::Pending && e.sheets_done < e.sheets_total)
        {
            self.entries[next_pos].status = QueueStatus::Running;
            let next_id = self.entries[next_pos].id.clone();
            let next_sheet_no = self.entries[next_pos].sheets_done.saturating_add(1);
            let next_auto = self.entries[next_pos].auto_advance;
            let more_after = next_sheet_no < self.entries[next_pos].sheets_total
                || self.has_pending_after(&next_id);
            self.active_id = Some(next_id.clone());
            let _ = self.save();
            return Ok(QueueAdvanceResult {
                next_entry_id: Some(next_id),
                next_sheet_no: Some(next_sheet_no),
                keep_armed_after_next_job: next_auto && more_after,
                disarm_now: false,
            });
        }

        self.auto_chain_armed = false;
        let _ = self.save();
        Ok(QueueAdvanceResult {
            next_entry_id: None,
            next_sheet_no: None,
            keep_armed_after_next_job: false,
            disarm_now: true,
        })
    }

    pub fn abort_queue(&mut self) -> QueueAdvanceResult {
        if let Some(active_id) = self.active_id.take()
            && let Some(entry) = self.entries.iter_mut().find(|e| e.id == active_id)
        {
            entry.status = QueueStatus::Failed;
        }
        self.auto_chain_armed = false;
        let _ = self.save();
        QueueAdvanceResult {
            next_entry_id: None,
            next_sheet_no: None,
            keep_armed_after_next_job: false,
            disarm_now: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn queue_persists_deduplicates_and_recovers_running_as_interrupted() {
        let dir = tempdir().unwrap();
        {
            let mut q = JobQueue::open(dir.path()).unwrap();
            assert!(!q.auto_chain_armed());
            let e1 = QueueEntry::new_pending("Sheet", "s1.chf", "SS304", 3.0, 1);
            let e2 = QueueEntry::new_pending("Sheet", "s2.chf", "SS304", 3.0, 1);
            q.enqueue_deduplicated(e1, Some("sig_abc"));
            q.enqueue_deduplicated(e2, Some("sig_abc"));
            assert_eq!(q.entries().len(), 1);
            assert_eq!(q.entries()[0].sheets_total, 2);
            assert!(!q.entries()[0].auto_advance);
            let _ = q.start_next().unwrap();
            assert_eq!(q.entries()[0].status, QueueStatus::Running);
        }
        let reopened = JobQueue::open(dir.path()).unwrap();
        assert_eq!(reopened.entries()[0].status, QueueStatus::Interrupted);
        assert!(dir.path().join("production/queue.json").is_file());
    }

    #[test]
    fn queue_get_move_up_move_down_and_skip_persist() {
        let dir = tempdir().unwrap();
        let mut q = JobQueue::open(dir.path()).unwrap();
        let id1 = q.enqueue(QueueEntry::new_pending("A", "a.rsz", "SS304", 2.0, 1));
        let id2 = q.enqueue(QueueEntry::new_pending("B", "b.rsz", "SS304", 2.0, 1));
        let id3 = q.enqueue(QueueEntry::new_pending("C", "c.rsz", "SS304", 2.0, 1));

        assert_eq!(q.get(&id2).unwrap().name, "B");
        assert!(q.get("missing").is_none());

        assert!(!q.move_up(&id1));
        assert!(!q.move_down(&id3));
        assert!(!q.move_up("missing"));
        assert!(!q.move_down("missing"));

        assert!(q.move_up(&id2));
        assert_eq!(
            q.entries()
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>(),
            vec!["B", "A", "C"]
        );
        assert!(q.move_down(&id2));
        assert_eq!(
            q.entries()
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>(),
            vec!["A", "B", "C"]
        );

        assert!(q.skip(&id2));
        assert!(!q.skip(&id2));
        assert!(!q.skip("missing"));
        assert_eq!(q.get(&id2).unwrap().status, QueueStatus::Skipped);

        // Skipping a running entry clears active_id.
        let started = q.start_next().unwrap();
        assert_eq!(started.next_entry_id.as_deref(), Some(id1.as_str()));
        assert_eq!(q.active_id(), Some(id1.as_str()));
        assert!(q.skip(&id1));
        assert_eq!(q.active_id(), None);
        assert_eq!(q.get(&id1).unwrap().status, QueueStatus::Skipped);

        // Persistence round-trip.
        let reopened = JobQueue::open(dir.path()).unwrap();
        assert_eq!(reopened.get(&id1).unwrap().status, QueueStatus::Skipped);
        assert_eq!(reopened.get(&id2).unwrap().status, QueueStatus::Skipped);
        assert_eq!(reopened.get(&id3).unwrap().status, QueueStatus::Pending);
        assert_eq!(
            reopened
                .entries()
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>(),
            vec!["A", "B", "C"]
        );
    }
}
