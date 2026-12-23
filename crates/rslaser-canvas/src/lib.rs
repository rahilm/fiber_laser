//! `rslaser-canvas`: 100% pure-Rust 2D CAD/CAM canvas engine & `egui` viewport.
//!
//! Provides:
//! - Y-up millimeter [`Camera2D`] and adaptive metric/imperial rulers.
//! - Self-contained [`CanvasScene`] with lines/arcs, 7 toolpath roles, raster engraving
//!   layers (capped at 16M px), chunked live cut/sim trails, and `LOD_CONTOURS = 3000`.
//! - WCAG 2.x contrast & Machado (2009) deuteranopia/protanopia CVD palette solver +
//!   Okabe-Ito 11-layer palette.
//! - Three concrete rendering backends:
//!   - [`backends::immediate::ImmediatePainterBackend`] (pure `egui::Painter`)
//!   - [`backends::wgpu_instanced::WgpuInstancedBackend`] (WGSL GPU-instanced + offscreen cache)
//!   - [`backends::tinyskia_cached::TinySkiaCachedBackend`] (SIMD CPU two-layer cached fallback)
//! - [`spatial::SpatialIndex`] (`rstar::RTree` picking, Window/Crossing marquee, snapping).
//! - [`tools::CanvasTool`] (all 13 drawing tools, Place, Measure, Trim/Extend/Split,
//!   7 craft pick tools, and sequential manual sort numbering).
//! - [`widget::CadCanvasWidget`] / [`widget::CadCanvasState`] integrating cleanly into `egui`.

pub mod backends;
pub mod camera;
pub mod colors;
pub mod scene;
pub mod spatial;
pub mod tools;
pub mod widget;

pub use backends::immediate::ImmediatePainterBackend;
pub use backends::tinyskia_cached::TinySkiaCachedBackend;
pub use backends::wgpu_instanced::{SegmentInstance, WgpuCanvasCallback, WgpuInstancedBackend};
pub use backends::{BackendKind, CanvasBackend, RenderStats, RenderTargetRgba};
pub use camera::{Camera2D, FitMode, LengthUnit, RulerTicks};
pub use colors::{CanvasPalette, ResolvedTheme, Rgba, ThemeMode, VisionKind};
pub use scene::{
    CanvasContour, CanvasPart, CanvasScene, CanvasSegment, ChunkedTrail, LOD_CONTOURS, LOD_TINY_PX,
    LinePattern, LiveOverlay, PreviewOverlay, RASTER_MAX_PIXELS, RasterLayer, RasterRun,
    TRAIL_CHUNK, TRAIL_CHUNK_MAX, ToolpathMark, ToolpathOverlay, ToolpathRole, ToolpathSegment,
    TrailChunk, ViewOptions,
};
pub use spatial::{PickHit, SnapHit, SnapKind, SpatialIndex};
pub use tools::{
    CanvasTool, CanvasToolDriver, CraftPickKind, DrawToolKind, EditPickKind, ManualSortState,
    Measurement, ToolButton, ToolKey, ToolMods, ToolOutput,
};
pub use widget::{
    CadCanvasState, CadCanvasWidget, CanvasEdit, CanvasMode, PartCycleStep, PlanState,
    SelectionBandState, TransformHandle,
};
