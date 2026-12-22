//! `mlaser-plugin-onshape`: pure-Rust Onshape CAD integration featuring one-time
//! `SecretStore` + `ConfigService` authentication (HMAC-SHA256 / Basic), REST v6 file
//! browser client, automatic largest surface-area planar face B-rep extraction,
//! center-mark-free DXF sanitization & R12/R2000 export, direct `mlaser_model::Part`
//! conversion, preview bundle, and non-blocking `crossbeam_channel` worker service.

pub mod auth;
pub mod bom;
pub mod client;
pub mod dxf_out;
pub mod dxf_sanitize;
pub mod geometry;
pub mod materials;
pub mod preview;
pub mod service;
pub mod workspace;

use thiserror::Error;

/// Unified error type returned by high-level Onshape service and sanitization helpers.
#[derive(Debug, Error)]
pub enum OnshapeError {
    #[error("Onshape is not connected — please sign in first")]
    NotConnected,
    #[error(transparent)]
    Auth(#[from] auth::OnshapeAuthError),
    #[error(transparent)]
    Client(#[from] client::OnshapeClientError),
    #[error(transparent)]
    Geometry(#[from] geometry::OnshapeGeometryError),
    #[error(transparent)]
    Dxf(#[from] dxf_out::DxfOutError),
}

pub use auth::{
    CFG_API_VERSION, CFG_AUTH_MODE, CFG_BASE_URL, CFG_DEFAULT_DOC_FILTER, CFG_FACE_OVERRIDES,
    CFG_FACE_SELECTION_MODE, CFG_MATERIAL_MAP, CFG_RECENT_DOCS, CFG_USER_EMAIL, CFG_USER_NAME,
    DEFAULT_API_VERSION, DEFAULT_BASE_URL, OnshapeAuthError, OnshapeAuthMode,
    OnshapeCredentialStore, OnshapeCredentials, OnshapeSessionInfo, SECRET_ACCESS_KEY,
    SECRET_SECRET_KEY, build_auth_headers, format_rfc2822_utc, generate_nonce,
    normalize_api_version, sign_onshape_hmac,
};
pub use bom::{
    BomGroup, BomLine, BomTable, DEFAULT_PROCESS_PROPS, MachineFilterConfig,
    group_bom_by_material_thickness, parse_bom_json, parse_bom_json_with_props, quantity_to_cut,
};
pub use client::{
    DocFilter, DocumentDetail, DocumentItem, DocumentPage, ElementInfo, OnshapeBodyExportDto,
    OnshapeClient, OnshapeClientBuilder, OnshapeClientError, OnshapeResourceRef, PartSummary,
    VersionInfo, WorkspaceInfo, WvmType, extract_mass_volume_m3, parse_document_url,
    parse_document_url_with_options,
};
pub use dxf_out::{
    DxfOutError, export_profile_r12_bytes, export_profile_r12_dxf, export_profile_r2000_bytes,
    export_profile_r2000_dxf, profile_to_dxf_bytes, profile_to_dxf_string, profile_to_model_part,
    safe_stem,
};
pub use dxf_sanitize::{
    DxfSanitizeReport, sanitize_dxf_str, sanitize_model_part, validate_dxf_loads,
};
pub use geometry::{
    ExtrudedProfile, FaceCandidate, FacePlane, FaceSelectionMode, OnshapeGeometryError,
    PlanarFaceCandidate, ProjectedLoop, ProjectedPrim, Vec3, choose_profile_face,
    choose_profile_face_with_mode, compute_plane_thickness_mm, compute_volume_thickness_mm,
    extract_profile, extract_profile_with_options, group_planar_faces, loop_bbox,
    parse_body_response, profile_bbox, project_face_to_2d,
};
pub use materials::{
    MaterialMap, MaterialSpec, is_non_metal, label_thickness_mm, material_family,
    normalize_material_name, strip_thickness, suggest_materials,
};
pub use preview::{OnshapePartPreview, ThicknessSource, build_part_preview};
pub use service::{OnshapeService, OnshapeWorkerEvent, OnshapeWorkerHandle, OnshapeWorkerRequest};
pub use workspace::{OnshapeExportSummary, OnshapeWorkspaceAction, OnshapeWorkspaceState};
