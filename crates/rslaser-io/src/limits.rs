//! Safety limits guarding CAD/SVG/DXF import against expansion bombs (`INSERT`/`MINSERT` loops,
//! runaway entities, huge files).

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum LimitError {
    #[error("input size {got} exceeds max {max} bytes")]
    InputTooLarge { got: usize, max: usize },
    #[error("block nesting depth {got} exceeds max {max}")]
    MaxDepth { got: usize, max: usize },
    #[error("expanded entity count {got} exceeds max {max}")]
    MaxEntities { got: usize, max: usize },
    #[error("MINSERT expansion {got} exceeds max {max}")]
    MaxMinsertCopies { got: usize, max: usize },
    #[error("output segment count {got} exceeds max {max}")]
    MaxSegments { got: usize, max: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportLimits {
    pub max_input_bytes: usize,
    pub max_insert_depth: usize,
    pub max_entities: usize,
    pub max_minsert_copies: usize,
    pub max_segments: usize,
}

impl Default for ImportLimits {
    fn default() -> Self {
        Self {
            max_input_bytes: 64 * 1024 * 1024,
            max_insert_depth: 16,
            max_entities: 250_000,
            max_minsert_copies: 10_000,
            max_segments: 1_000_000,
        }
    }
}

impl ImportLimits {
    pub fn check_bytes(&self, len: usize) -> Result<(), LimitError> {
        if len > self.max_input_bytes {
            return Err(LimitError::InputTooLarge {
                got: len,
                max: self.max_input_bytes,
            });
        }
        Ok(())
    }

    pub fn check_depth(&self, depth: usize) -> Result<(), LimitError> {
        if depth > self.max_insert_depth {
            return Err(LimitError::MaxDepth {
                got: depth,
                max: self.max_insert_depth,
            });
        }
        Ok(())
    }

    pub fn check_entities(&self, count: usize) -> Result<(), LimitError> {
        if count > self.max_entities {
            return Err(LimitError::MaxEntities {
                got: count,
                max: self.max_entities,
            });
        }
        Ok(())
    }

    pub fn check_minsert(&self, copies: usize) -> Result<(), LimitError> {
        if copies > self.max_minsert_copies {
            return Err(LimitError::MaxMinsertCopies {
                got: copies,
                max: self.max_minsert_copies,
            });
        }
        Ok(())
    }

    pub fn check_segments(&self, count: usize) -> Result<(), LimitError> {
        if count > self.max_segments {
            return Err(LimitError::MaxSegments {
                got: count,
                max: self.max_segments,
            });
        }
        Ok(())
    }
}

/// Running counter enforcing [`ImportLimits::max_entities`] during recursive expansion.
#[derive(Debug, Clone, Copy)]
pub struct EntityBudget {
    count: usize,
    limit: usize,
}

impl EntityBudget {
    pub fn new(limit: usize) -> Self {
        Self { count: 0, limit }
    }

    pub fn add(&mut self, delta: usize) -> Result<(), LimitError> {
        let next = self.count.saturating_add(delta);
        if next > self.limit {
            return Err(LimitError::MaxEntities {
                got: next,
                max: self.limit,
            });
        }
        self.count = next;
        Ok(())
    }

    pub fn count(&self) -> usize {
        self.count
    }
}
