//! `mlaser-plugin-onshape`: pure-Rust Onshape CAD B-rep planar face extraction,
//! pocket/boss tie-breaking, exact line/arc/circle/spline projection, R12 DXF export,
//! material mapping & BOM grouping, HTTPS REST DTOs, and declarative workspace state.

pub mod bom;
pub mod client;
pub mod dxf_out;
pub mod geometry;
pub mod materials;
pub mod workspace;

pub use bom::{BomGroup, BomLine, BomTable, group_bom_by_material_thickness};
pub use client::{
    OnshapeBodyExportDto, OnshapeClient, OnshapeClientError, OnshapeCredentials,
    OnshapeDocumentRef, OnshapeElementSummary, OnshapePartSummary,
};
pub use dxf_out::{DxfOutError, export_profile_r12_bytes, export_profile_r12_dxf};
pub use geometry::{
    ExtrudedProfile, FaceCandidate, FacePlane, OnshapeGeometryError, ProjectedLoop, ProjectedPrim,
    Vec3, choose_profile_face, compute_plane_thickness_mm, extract_profile, group_planar_faces,
    parse_body_response, project_face_to_2d,
};
pub use materials::{MaterialMap, MaterialSpec, normalize_material_name};
pub use workspace::{OnshapeExportSummary, OnshapeWorkspaceAction, OnshapeWorkspaceState};
