//! Workspace slot registry (6 core slots: Design, Process, Nest, Run, Report, Machine).

use crate::usermodes::UserMode;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const MAX_WORKSPACES: usize = 6;

#[derive(Debug, Error)]
pub enum WorkspaceError {
    #[error("workspace slots full (max {MAX_WORKSPACES})")]
    SlotsFull,
    #[error("duplicate workspace id: {0}")]
    DuplicateId(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSlot {
    pub id: String,
    pub title: String,
    pub order: u32,
    pub min_mode: UserMode,
    pub exclusive_mode: bool,
    pub description: String,
}

#[derive(Debug, Clone, Default)]
pub struct WorkspaceRegistry {
    slots: Vec<WorkspaceSlot>,
}

impl WorkspaceRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, slot: WorkspaceSlot) -> Result<(), WorkspaceError> {
        if self.slots.iter().any(|s| s.id == slot.id) {
            return Err(WorkspaceError::DuplicateId(slot.id));
        }
        if self.slots.len() >= MAX_WORKSPACES {
            return Err(WorkspaceError::SlotsFull);
        }
        self.slots.push(slot);
        self.slots.sort_by_key(|s| s.order);
        Ok(())
    }

    pub fn slots(&self) -> &[WorkspaceSlot] {
        &self.slots
    }

    pub fn visible_for_mode(&self, mode: UserMode) -> Vec<&WorkspaceSlot> {
        self.slots
            .iter()
            .filter(|s| mode.allows(s.min_mode))
            .collect()
    }
}
