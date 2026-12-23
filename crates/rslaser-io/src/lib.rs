//! `rslaser-io`: DXF importer (`Faithful` & `Modern`), arc-preserving SVG importer (`usvg`),
//! modal G-code import/export, and expansion-bomb safety limits.

pub mod dxf_import;
pub mod gcode;
pub mod limits;
pub mod svg_import;

pub use dxf_import::{DxfError, DxfImportOptions, DxfMode, import_dxf, import_dxf_bytes};
pub use gcode::{GcodeError, document_to_gcode, parse_gcode};
pub use limits::{ImportLimits, LimitError};
pub use svg_import::{SvgError, SvgImportOptions, import_svg, import_svg_bytes};
