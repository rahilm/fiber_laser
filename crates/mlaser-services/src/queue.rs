//! `JobQueue`: multi-sheet job queue managing `keep_armed_after_next_job` chaining
//! and guaranteed disarm after the final sheet completes or aborts.

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum QueueError {
    #[error("queue entry not found: {0}")]
    NotFound(String),
    #[error("queue is empty")]
    Empty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueStatus {
    Pending,
    Running,
    Done,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

/// Action directive returned to the run coordinator when a sheet finishes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueAdvanceResult {
    pub next_entry_id: Option<String>,
    pub next_sheet_no: Option<u32>,
    pub keep_armed_after_next_job: bool,
    pub disarm_now: bool,
}

#[derive(Debug, Clone, Default)]
pub struct JobQueue {
    entries: Vec<QueueEntry>,
    active_id: Option<String>,
    auto_chain_armed: bool,
}

impl JobQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn entries(&self) -> &[QueueEntry] {
        &self.entries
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

    pub fn enqueue(&mut self, mut entry: QueueEntry) -> String {
        if entry.id.trim().is_empty() {
            entry.id = Uuid::new_v4().to_string();
        }
        let id = entry.id.clone();
        self.entries.push(entry);
        id
    }

    pub fn remove(&mut self, id: &str) -> bool {
        if let Some(pos) = self.entries.iter().position(|e| e.id == id) {
            self.entries.remove(pos);
            if self.active_id.as_deref() == Some(id) {
                self.active_id = None;
            }
            true
        } else {
            false
        }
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
            return Ok(QueueAdvanceResult {
                next_entry_id: Some(next_id),
                next_sheet_no: Some(next_sheet_no),
                keep_armed_after_next_job: next_auto && more_after,
                disarm_now: false,
            });
        }

        self.auto_chain_armed = false;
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
        QueueAdvanceResult {
            next_entry_id: None,
            next_sheet_no: None,
            keep_armed_after_next_job: false,
            disarm_now: true,
        }
    }
}
