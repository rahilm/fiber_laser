//! `IntakeStore`: operator-approval inbox gating external automation & plugin submissions.
//! Nothing submitted to intake may enter the live queue or start motion without explicit approval.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;
use uuid::Uuid;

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

fn now_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn sanitize_filename(name: &str) -> String {
    let base = std::path::Path::new(name)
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

#[derive(Debug, Clone, Default)]
pub struct IntakeStore {
    entries: Vec<IntakeEntry>,
}

impl IntakeStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn entries(&self) -> &[IntakeEntry] {
        &self.entries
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
        let dir = std::env::temp_dir().join("rslaser_intake");
        std::fs::create_dir_all(&dir)?;
        let file_path = dir.join(format!("{id}_{safe_name}"));
        std::fs::write(&file_path, file_bytes)?;

        self.entries.push(IntakeEntry {
            id: id.clone(),
            name,
            source: source.into(),
            file_path,
            status: IntakeStatus::Pending,
            submitted_at_s: now_s(),
            reviewed_by: None,
            review_note: String::new(),
        });
        Ok(id)
    }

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
        Ok(entry.clone())
    }

    pub fn reject(
        &mut self,
        id: &str,
        operator: impl Into<String>,
        note: impl Into<String>,
    ) -> Result<(), IntakeError> {
        let entry = self
            .entries
            .iter_mut()
            .find(|e| e.id == id)
            .ok_or_else(|| IntakeError::NotFound(id.to_string()))?;
        entry.status = IntakeStatus::Rejected;
        entry.reviewed_by = Some(operator.into());
        entry.review_note = note.into();
        Ok(())
    }

    pub fn pending_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.status == IntakeStatus::Pending)
            .count()
    }
}
