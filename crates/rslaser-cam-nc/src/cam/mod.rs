//! Complete CAM operator suite (`kerf`, `leads`, `leadplace`, `ordering`, `flycut`,
//! `commonedge`, `corners`, `cleanup`, `collision`, `tipping`, `array`, `microjoint`,
//! `manual`, `raster_engraving`, and `build_toolpath`).

pub mod array;
pub mod cleanup;
pub mod collision;
pub mod commonedge;
pub mod corners;
pub mod flycut;
pub mod kerf;
pub mod leadplace;
pub mod leads;
pub mod manual;
pub mod microjoint;
pub mod ordering;
pub mod raster_engraving;
pub mod tipping;
pub mod toolpath;

pub use toolpath::{
    AnnotatedContourMark, AnnotatedMove, AnnotatedToolpath, CamParams, build_toolpath,
    build_toolpath_annotated,
};
