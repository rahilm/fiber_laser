//! Bounded command-based undo/redo (`100` steps / `256 MiB`) with `PartsEdit`,
//! zero-copy `SegmentsEdit`, `ReplaceDocument`, and `RoundTripTable` `.chf` blob sharing.

use indexmap::IndexMap;
use rslaser_model::{Document, LayerParams, Part, RoundTripId, Segment};
use serde_json::Value;
use std::sync::Arc;

pub const DEFAULT_MAX_STEPS: usize = 100;
pub const DEFAULT_MAX_COST_BYTES: usize = 256 * 1024 * 1024;

/// Side table storing immutable `.chf` round-trip blobs shared across undo snapshots
/// so editing geometry never deep-copies or loses opaque `.chf` records.
#[derive(Debug, Clone, Default)]
pub struct RoundTripTable {
    blobs: IndexMap<(u64, String), Arc<Vec<u8>>>,
}

impl RoundTripTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, id: u64, key: impl Into<String>, blob: Arc<Vec<u8>>) {
        self.blobs.insert((id, key.into()), blob);
    }

    pub fn get(&self, id: u64, key: &str) -> Option<&Arc<Vec<u8>>> {
        self.blobs.get(&(id, key.to_string()))
    }

    pub fn register_roundtrip_id(&mut self, rt_id: RoundTripId, blob: Arc<Vec<u8>>) {
        self.insert(rt_id.0, "chf", blob);
    }

    pub fn len(&self) -> usize {
        self.blobs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.blobs.is_empty()
    }
}

/// Scoped part-level undo command replacing only affected parts and UID ordering.
#[derive(Debug, Clone)]
pub struct PartsEdit {
    pub label: String,
    pub merge_key: Option<String>,
    pub before_order: Vec<u64>,
    pub after_order: Vec<u64>,
    pub before_parts: IndexMap<u64, Arc<Part>>,
    pub after_parts: IndexMap<u64, Arc<Part>>,
    pub before_layers: Option<IndexMap<i32, LayerParams>>,
    pub after_layers: Option<IndexMap<i32, LayerParams>>,
    pub before_extra: Option<IndexMap<String, Value>>,
    pub after_extra: Option<IndexMap<String, Value>>,
    pub cost_bytes: usize,
}

/// Zero-copy segment-list swap command (e.g., nudge, vertex edit, reverse).
#[derive(Debug, Clone)]
pub struct SegmentsEdit {
    pub label: String,
    pub merge_key: Option<String>,
    pub part_uid: u64,
    pub contour_index: usize,
    pub before_segments: Arc<Vec<Segment>>,
    pub after_segments: Arc<Vec<Segment>>,
    pub cost_bytes: usize,
}

/// Whole-document replacement (file open, new, nest result apply).
#[derive(Debug, Clone)]
pub struct ReplaceDocument {
    pub label: String,
    pub before: Arc<Document>,
    pub after: Arc<Document>,
    pub cost_bytes: usize,
}

#[derive(Debug, Clone)]
pub enum UndoCommand {
    PartsEdit(PartsEdit),
    SegmentsEdit(SegmentsEdit),
    ReplaceDocument(ReplaceDocument),
}

impl UndoCommand {
    pub fn label(&self) -> &str {
        match self {
            Self::PartsEdit(c) => &c.label,
            Self::SegmentsEdit(c) => &c.label,
            Self::ReplaceDocument(c) => &c.label,
        }
    }

    pub fn merge_key(&self) -> Option<&str> {
        match self {
            Self::PartsEdit(c) => c.merge_key.as_deref(),
            Self::SegmentsEdit(c) => c.merge_key.as_deref(),
            Self::ReplaceDocument(_) => None,
        }
    }

    pub fn cost_bytes(&self) -> usize {
        match self {
            Self::PartsEdit(c) => c.cost_bytes,
            Self::SegmentsEdit(c) => c.cost_bytes,
            Self::ReplaceDocument(c) => c.cost_bytes,
        }
    }
}

/// Bounded undo/redo stack enforcing both step-count (`100`) and byte-cost (`256 MiB`) caps.
#[derive(Debug, Clone)]
pub struct UndoStack {
    max_steps: usize,
    max_cost_bytes: usize,
    undo_items: Vec<UndoCommand>,
    redo_items: Vec<UndoCommand>,
    total_cost_bytes: usize,
    saved_depth: Option<usize>,
}

impl Default for UndoStack {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_STEPS, DEFAULT_MAX_COST_BYTES)
    }
}

impl UndoStack {
    pub fn new(max_steps: usize, max_cost_bytes: usize) -> Self {
        Self {
            max_steps,
            max_cost_bytes,
            undo_items: Vec::new(),
            redo_items: Vec::new(),
            total_cost_bytes: 0,
            saved_depth: Some(0),
        }
    }

    pub fn max_steps(&self) -> usize {
        self.max_steps
    }

    pub fn max_cost_bytes(&self) -> usize {
        self.max_cost_bytes
    }

    pub fn len(&self) -> usize {
        self.undo_items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.undo_items.is_empty()
    }

    pub fn total_cost_bytes(&self) -> usize {
        self.total_cost_bytes
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_items.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_items.is_empty()
    }

    pub fn is_dirty(&self) -> bool {
        self.saved_depth != Some(self.undo_items.len())
    }

    pub fn mark_saved(&mut self) {
        self.saved_depth = Some(self.undo_items.len());
    }

    fn try_coalesce(prev: &mut UndoCommand, next: &UndoCommand) -> Option<isize> {
        let mk = next.merge_key()?;
        if prev.merge_key() != Some(mk) {
            return None;
        }
        match (prev, next) {
            (UndoCommand::SegmentsEdit(p), UndoCommand::SegmentsEdit(n))
                if p.part_uid == n.part_uid && p.contour_index == n.contour_index =>
            {
                let old_cost = p.cost_bytes;
                p.label = n.label.clone();
                p.after_segments = Arc::clone(&n.after_segments);
                p.cost_bytes = n.cost_bytes;
                Some(p.cost_bytes as isize - old_cost as isize)
            }
            (UndoCommand::PartsEdit(p), UndoCommand::PartsEdit(n)) => {
                let old_cost = p.cost_bytes;
                p.label = n.label.clone();
                p.after_order = n.after_order.clone();
                for (uid, part) in &n.after_parts {
                    p.after_parts.insert(*uid, Arc::clone(part));
                }
                for (uid, part) in &n.before_parts {
                    p.before_parts
                        .entry(*uid)
                        .or_insert_with(|| Arc::clone(part));
                }
                if n.after_layers.is_some() {
                    if p.before_layers.is_none() {
                        p.before_layers = n.before_layers.clone();
                    }
                    p.after_layers = n.after_layers.clone();
                }
                if n.after_extra.is_some() {
                    if p.before_extra.is_none() {
                        p.before_extra = n.before_extra.clone();
                    }
                    p.after_extra = n.after_extra.clone();
                }
                p.cost_bytes = old_cost.saturating_add(n.cost_bytes);
                Some(p.cost_bytes as isize - old_cost as isize)
            }
            _ => None,
        }
    }

    pub fn push(&mut self, cmd: UndoCommand) {
        // Branching discards the redo tail and deducts its tracked cost.
        for r in self.redo_items.drain(..) {
            self.total_cost_bytes = self.total_cost_bytes.saturating_sub(r.cost_bytes());
        }
        if let Some(depth) = self.saved_depth
            && depth > self.undo_items.len()
        {
            self.saved_depth = None;
        }

        let coalesced_delta = self
            .undo_items
            .last_mut()
            .and_then(|last| Self::try_coalesce(last, &cmd));

        if let Some(delta) = coalesced_delta {
            if delta >= 0 {
                self.total_cost_bytes = self.total_cost_bytes.saturating_add(delta as usize);
            } else {
                self.total_cost_bytes = self.total_cost_bytes.saturating_sub(delta.unsigned_abs());
            }
        } else {
            self.total_cost_bytes = self.total_cost_bytes.saturating_add(cmd.cost_bytes());
            self.undo_items.push(cmd);
        }

        // Enforce step limit (keep at least 0 if max_steps == 0).
        while self.undo_items.len() > self.max_steps {
            let removed = self.undo_items.remove(0);
            self.total_cost_bytes = self.total_cost_bytes.saturating_sub(removed.cost_bytes());
            self.saved_depth = self.saved_depth.and_then(|d| d.checked_sub(1));
        }

        // Enforce memory cost cap while retaining the newest command when non-empty.
        while self.undo_items.len() > 1 && self.total_cost_bytes > self.max_cost_bytes {
            let removed = self.undo_items.remove(0);
            self.total_cost_bytes = self.total_cost_bytes.saturating_sub(removed.cost_bytes());
            self.saved_depth = self.saved_depth.and_then(|d| d.checked_sub(1));
        }
    }

    pub fn pop_undo(&mut self) -> Option<UndoCommand> {
        let cmd = self.undo_items.pop()?;
        self.redo_items.push(cmd.clone());
        Some(cmd)
    }

    pub fn pop_redo(&mut self) -> Option<UndoCommand> {
        let cmd = self.redo_items.pop()?;
        self.undo_items.push(cmd.clone());
        Some(cmd)
    }

    pub fn clear(&mut self) {
        self.undo_items.clear();
        self.redo_items.clear();
        self.total_cost_bytes = 0;
        self.saved_depth = Some(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rslaser_model::{Line, Point};

    fn seg_cmd(x: f64, merge_key: Option<&str>, cost_bytes: usize) -> UndoCommand {
        UndoCommand::SegmentsEdit(SegmentsEdit {
            label: format!("move {x}"),
            merge_key: merge_key.map(str::to_string),
            part_uid: 1,
            contour_index: 0,
            before_segments: Arc::new(vec![Segment::Line(Line::new(
                Point::new(0.0, 0.0),
                Point::new(1.0, 0.0),
            ))]),
            after_segments: Arc::new(vec![Segment::Line(Line::new(
                Point::new(x, 0.0),
                Point::new(x + 1.0, 0.0),
            ))]),
            cost_bytes,
        })
    }

    #[test]
    fn coalesces_merge_key_and_enforces_step_and_byte_caps() {
        let mut st = UndoStack::new(3, 100);
        st.push(seg_cmd(1.0, Some("nudge"), 10));
        st.push(seg_cmd(2.0, Some("nudge"), 12));
        assert_eq!(st.len(), 1);
        assert_eq!(st.total_cost_bytes(), 12);

        st.push(seg_cmd(3.0, None, 40));
        st.push(seg_cmd(4.0, None, 40));
        assert_eq!(st.len(), 3);
        // Byte cap (100) evicts oldest when pushing another 40 bytes.
        st.push(seg_cmd(5.0, None, 40));
        assert!(st.total_cost_bytes() <= 100);
        assert!(st.len() <= 3);
    }
}
