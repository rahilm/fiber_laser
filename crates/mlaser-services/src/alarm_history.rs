//! Persistent alarm history ring & JSONL store.

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AlarmHistoryError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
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

#[derive(Debug, Clone)]
pub struct AlarmHistory {
    cap: usize,
    entries: Vec<AlarmHistoryEntry>,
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
            entries: Vec::new(),
        }
    }

    pub fn cap(&self) -> usize {
        self.cap
    }

    pub fn entries(&self) -> &[AlarmHistoryEntry] {
        &self.entries
    }

    pub fn record(&mut self, entry: AlarmHistoryEntry) {
        if self.cap == 0 {
            return;
        }
        while self.entries.len() >= self.cap {
            self.entries.remove(0);
        }
        self.entries.push(entry);
    }

    pub fn acknowledge(&mut self, id: &str) -> bool {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            entry.acknowledged = true;
            true
        } else {
            false
        }
    }
}
