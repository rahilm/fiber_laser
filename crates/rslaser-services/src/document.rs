//! `DocumentService`: owns the live `Arc<Document>` CoW snapshot, `UndoStack`,
//! and `RoundTripTable` for byte-exact `.chf` blob preservation.

use crate::undo::{
    PartsEdit, ReplaceDocument, RoundTripTable, SegmentsEdit, UndoCommand, UndoStack,
};
use indexmap::IndexMap;
use rslaser_model::{Document, Part, Segment};
use std::sync::Arc;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum DocumentError {
    #[error("document edit rejected: {0}")]
    InvalidEdit(String),
    #[error("part not found: {0}")]
    PartNotFound(u64),
    #[error("contour index out of range: {0}")]
    ContourOutOfRange(usize),
    #[error("job is active; document edits are locked")]
    JobActiveLocked,
}

fn estimate_part_bytes(part: &Part) -> usize {
    let segs: usize = part.contours.iter().map(|c| c.segments.len()).sum();
    std::mem::size_of::<Part>()
        + part.name.len()
        + part.contours.len() * 64
        + segs * std::mem::size_of::<Segment>()
}

fn estimate_doc_bytes(doc: &Document) -> usize {
    let parts: usize = doc.parts.iter().map(estimate_part_bytes).sum();
    std::mem::size_of::<Document>() + parts + doc.layers.len() * 128
}

fn apply_parts_state(
    doc: &mut Document,
    order: &[u64],
    parts_map: &IndexMap<u64, Arc<Part>>,
    layers: Option<&IndexMap<i32, rslaser_model::LayerParams>>,
    extra: Option<&IndexMap<String, serde_json::Value>>,
) {
    let mut existing: IndexMap<u64, Part> = doc.parts.drain(..).map(|p| (p.uid, p)).collect();
    let mut rebuilt = Vec::with_capacity(order.len());
    for &uid in order {
        if let Some(p) = parts_map.get(&uid) {
            rebuilt.push((**p).clone());
        } else if let Some(p) = existing.shift_remove(&uid) {
            rebuilt.push(p);
        }
    }
    // Preserve any untouched parts not listed in order if order was empty.
    if order.is_empty() && parts_map.is_empty() {
        for (_, p) in existing {
            rebuilt.push(p);
        }
    } else if order.is_empty() {
        for (uid, p) in existing {
            if let Some(repl) = parts_map.get(&uid) {
                rebuilt.push((**repl).clone());
            } else {
                rebuilt.push(p);
            }
        }
    }
    doc.parts = rebuilt;
    if let Some(l) = layers {
        doc.layers = l.clone();
    }
    if let Some(e) = extra {
        doc.extra = e.clone();
    }
}

/// Thread-safe CoW document owner with bounded undo/redo and `.chf` side-table preservation.
#[derive(Debug)]
pub struct DocumentService {
    doc: Arc<Document>,
    undo: UndoStack,
    roundtrip: RoundTripTable,
    revision: u64,
}

impl Default for DocumentService {
    fn default() -> Self {
        Self::new(Document::default())
    }
}

impl DocumentService {
    pub fn new(doc: Document) -> Self {
        Self {
            doc: Arc::new(doc),
            undo: UndoStack::default(),
            roundtrip: RoundTripTable::new(),
            revision: 0,
        }
    }

    /// Cheap `Arc` clone for background compilation/preview without stalling UI edits.
    pub fn plan_snapshot(&self) -> Arc<Document> {
        Arc::clone(&self.doc)
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn roundtrip_table(&self) -> &RoundTripTable {
        &self.roundtrip
    }

    pub fn roundtrip_table_mut(&mut self) -> &mut RoundTripTable {
        &mut self.roundtrip
    }

    pub fn undo_stack(&self) -> &UndoStack {
        &self.undo
    }

    pub fn can_undo(&self) -> bool {
        self.undo.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.undo.can_redo()
    }

    pub fn dirty(&self) -> bool {
        self.undo.is_dirty()
    }

    pub fn mark_saved(&mut self) {
        self.undo.mark_saved();
    }

    pub fn replace_document(
        &mut self,
        label: impl Into<String>,
        next: Document,
    ) -> Result<(), DocumentError> {
        let before = Arc::clone(&self.doc);
        let after = Arc::new(next);
        let cost_bytes = estimate_doc_bytes(&before).saturating_add(estimate_doc_bytes(&after));
        self.undo
            .push(UndoCommand::ReplaceDocument(ReplaceDocument {
                label: label.into(),
                before,
                after: Arc::clone(&after),
                cost_bytes,
            }));
        self.doc = after;
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    pub fn apply_parts_edit(&mut self, edit: PartsEdit) -> Result<(), DocumentError> {
        let mut next = (*self.doc).clone();
        apply_parts_state(
            &mut next,
            &edit.after_order,
            &edit.after_parts,
            edit.after_layers.as_ref(),
            edit.after_extra.as_ref(),
        );
        self.undo.push(UndoCommand::PartsEdit(edit));
        self.doc = Arc::new(next);
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    pub fn replace_part(
        &mut self,
        label: impl Into<String>,
        part_uid: u64,
        mut next_part: Part,
    ) -> Result<(), DocumentError> {
        let idx = self
            .doc
            .parts
            .iter()
            .position(|p| p.uid == part_uid)
            .ok_or(DocumentError::PartNotFound(part_uid))?;
        next_part.uid = part_uid;
        let order: Vec<u64> = self.doc.parts.iter().map(|p| p.uid).collect();
        let before_part = Arc::new(self.doc.parts[idx].clone());
        let after_part = Arc::new(next_part);
        let cost_bytes =
            estimate_part_bytes(&before_part).saturating_add(estimate_part_bytes(&after_part));
        let mut before_parts = IndexMap::new();
        before_parts.insert(part_uid, before_part);
        let mut after_parts = IndexMap::new();
        after_parts.insert(part_uid, after_part);
        self.apply_parts_edit(PartsEdit {
            label: label.into(),
            merge_key: None,
            before_order: order.clone(),
            after_order: order,
            before_parts,
            after_parts,
            before_layers: None,
            after_layers: None,
            before_extra: None,
            after_extra: None,
            cost_bytes,
        })
    }

    pub fn apply_segments_edit(&mut self, edit: SegmentsEdit) -> Result<(), DocumentError> {
        let part_idx = self
            .doc
            .parts
            .iter()
            .position(|p| p.uid == edit.part_uid)
            .ok_or(DocumentError::PartNotFound(edit.part_uid))?;
        if edit.contour_index >= self.doc.parts[part_idx].contours.len() {
            return Err(DocumentError::ContourOutOfRange(edit.contour_index));
        }
        let mut next = (*self.doc).clone();
        next.parts[part_idx].contours[edit.contour_index].segments = (*edit.after_segments).clone();
        self.undo.push(UndoCommand::SegmentsEdit(edit));
        self.doc = Arc::new(next);
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    pub fn replace_contour_segments(
        &mut self,
        label: impl Into<String>,
        part_uid: u64,
        contour_index: usize,
        segments: Vec<Segment>,
        merge_key: Option<String>,
    ) -> Result<(), DocumentError> {
        let part_idx = self
            .doc
            .parts
            .iter()
            .position(|p| p.uid == part_uid)
            .ok_or(DocumentError::PartNotFound(part_uid))?;
        let contour = self.doc.parts[part_idx]
            .contours
            .get(contour_index)
            .ok_or(DocumentError::ContourOutOfRange(contour_index))?;
        let before_segments = Arc::new(contour.segments.clone());
        let after_segments = Arc::new(segments);
        let cost_bytes = (before_segments.len() + after_segments.len())
            .saturating_mul(std::mem::size_of::<Segment>());
        self.apply_segments_edit(SegmentsEdit {
            label: label.into(),
            merge_key,
            part_uid,
            contour_index,
            before_segments,
            after_segments,
            cost_bytes,
        })
    }

    pub fn undo(&mut self) -> Option<String> {
        let cmd = self.undo.pop_undo()?;
        let label = cmd.label().to_string();
        match cmd {
            UndoCommand::ReplaceDocument(r) => {
                self.doc = Arc::clone(&r.before);
            }
            UndoCommand::PartsEdit(p) => {
                let mut next = (*self.doc).clone();
                apply_parts_state(
                    &mut next,
                    &p.before_order,
                    &p.before_parts,
                    p.before_layers.as_ref(),
                    p.before_extra.as_ref(),
                );
                self.doc = Arc::new(next);
            }
            UndoCommand::SegmentsEdit(s) => {
                let mut next = (*self.doc).clone();
                if let Some(part) = next.parts.iter_mut().find(|pt| pt.uid == s.part_uid)
                    && let Some(contour) = part.contours.get_mut(s.contour_index)
                {
                    contour.segments = (*s.before_segments).clone();
                }
                self.doc = Arc::new(next);
            }
        }
        self.revision = self.revision.wrapping_add(1);
        Some(label)
    }

    pub fn redo(&mut self) -> Option<String> {
        let cmd = self.undo.pop_redo()?;
        let label = cmd.label().to_string();
        match cmd {
            UndoCommand::ReplaceDocument(r) => {
                self.doc = Arc::clone(&r.after);
            }
            UndoCommand::PartsEdit(p) => {
                let mut next = (*self.doc).clone();
                apply_parts_state(
                    &mut next,
                    &p.after_order,
                    &p.after_parts,
                    p.after_layers.as_ref(),
                    p.after_extra.as_ref(),
                );
                self.doc = Arc::new(next);
            }
            UndoCommand::SegmentsEdit(s) => {
                let mut next = (*self.doc).clone();
                if let Some(part) = next.parts.iter_mut().find(|pt| pt.uid == s.part_uid)
                    && let Some(contour) = part.contours.get_mut(s.contour_index)
                {
                    contour.segments = (*s.after_segments).clone();
                }
                self.doc = Arc::new(next);
            }
        }
        self.revision = self.revision.wrapping_add(1);
        Some(label)
    }
}
