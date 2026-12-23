//! Breakpoint resume-point persistence across restarts and fault resets.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedResumePoint {
    pub job_name: String,
    pub job_path: String,
    pub wire_index: usize,
    pub x_mm: f64,
    pub y_mm: f64,
    pub saved_at_s: f64,
    pub emits: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ResumePointStore {
    path: Option<PathBuf>,
    current: Option<SavedResumePoint>,
}

impl ResumePointStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Open a persistent resume-point store at `<data_dir>/production/resume_point.json`.
    /// Missing, 0-byte, whitespace-only, or unreadable files open cleanly as `None`.
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join("production").join("resume_point.json");
        let current = if path.exists() && !path.is_dir() {
            std::fs::read(&path)
                .ok()
                .filter(|b| {
                    !b.is_empty() && !std::str::from_utf8(b).is_ok_and(|s| s.trim().is_empty())
                })
                .and_then(|b| serde_json::from_slice::<SavedResumePoint>(&b).ok())
        } else {
            None
        };
        Self {
            path: Some(path),
            current,
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn get(&self) -> Option<&SavedResumePoint> {
        self.current.as_ref()
    }

    pub fn save(&mut self, point: SavedResumePoint) {
        self.current = Some(point);
        self.persist();
    }

    pub fn clear(&mut self) {
        self.current = None;
        if let Some(ref path) = self.path {
            let _ = std::fs::remove_file(path);
        }
    }

    fn persist(&self) {
        let (Some(path), Some(point)) = (self.path.as_ref(), self.current.as_ref()) else {
            return;
        };
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
        let Ok(bytes) = serde_json::to_vec_pretty(point) else {
            return;
        };
        let Ok(mut tmp) = NamedTempFile::new_in(parent) else {
            return;
        };
        if tmp.write_all(&bytes).is_err() || tmp.as_file().sync_all().is_err() {
            return;
        }
        let _ = tmp.persist(path);
    }
}
