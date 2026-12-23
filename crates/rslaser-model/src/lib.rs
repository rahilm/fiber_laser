//! Core document model shared by every subsystem in the pure-Rust `rslaser` workspace.

pub mod document;
pub mod geometry;
pub mod glyph;
pub mod math;

pub use document::{
    Contour, CoolPoint, Craft, DEFAULT_JOINT_WIDTH, Document, EXTRA_KEYS, LayerParams, LeadParams,
    MicroJoint, ModelError, Part, RasterEngravingData, RoundTripId, RoundTripTable,
    ensure_unique_ids, new_id,
};
pub use geometry::{Arc, BBox, Line, Point, Segment, SegmentFingerprint, SegmentKey, segment_key};
pub use glyph::{
    GLYPH_ARC, GLYPH_CIRCLE, GLYPH_ELLIPSE, GLYPH_LINE, GLYPH_LWPOLY, GLYPH_POINT, GLYPH_SPLINE,
    Glyph, GlyphData, GlyphKind,
};
pub use math::{dist2d, py312_fsum, py312_fsum_slice};
