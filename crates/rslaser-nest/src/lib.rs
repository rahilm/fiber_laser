//! `rslaser-nest`: part+hole recognition, `jagua-rs` irregular & rectangular nesting (with
//! interior remnant holes), `realfft` 2D cross-correlation BLF nester, `i_overlay` skeleton
//! scrap cut-up, `.nestproj` GBK round-trip, and placement application.

pub mod apply;
pub mod engine;
pub mod fft_engine;
pub mod jagua_engine;
pub mod model;
pub mod project;
pub mod shapes;
pub mod skeleton;

pub use apply::{apply_nest_result, apply_nest_sheet};
pub use engine::nest_with_control;
pub use model::{
    GrainAxis, NestEngineKind, NestError, NestExecutionConfig, NestExecutionReport, NestGravity,
    NestJob, NestOptions, NestPart, NestProgress, NestResult, NestSheet, Placement, ScrapCutMode,
    SheetLayout,
};
