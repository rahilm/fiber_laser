//! Standalone downloadable Onshape CAD Importer add-on for rslaser Plugin API v3.
//!
//! Compiles to both native Rust (`rlib`, full unit & integration test suite) and a
//! zero-WASI WebAssembly Component (`wasm32-unknown-unknown` + `rsplugin-packer`).

pub mod auth;
pub mod bom;
pub mod client;
pub mod controller;
pub mod dto;
pub mod dxf_out;
pub mod dxf_sanitize;
pub mod geometry;
pub mod materials;
pub mod preview;

#[cfg(all(target_arch = "wasm32", not(test)))]
mod guest;

use thiserror::Error;

/// Unified error type returned by high-level Onshape helpers.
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
    CFG_SESSION_KEY, DEFAULT_API_VERSION, DEFAULT_BASE_URL, HOST_NOW_UNIX_SECS_KEY,
    HOST_RANDOM_HEX_KEY, KeyValueConfig, KeyValueSecrets, OnshapeAuthError, OnshapeAuthMode,
    OnshapeCredentials, OnshapeSessionInfo, SECRET_ACCESS_KEY, SECRET_SECRET_KEY,
    StoredSessionMeta, build_auth_headers, build_auth_headers_with_seed, clear_credentials,
    current_unix_secs, format_rfc2822_utc_secs, generate_nonce, generate_nonce_seeded,
    host_entropy_seed, load_saved_credentials, normalize_api_version, save_credentials,
    sign_onshape_hmac,
};
pub use bom::{
    BomGroup, BomLine, BomTable, DEFAULT_PROCESS_PROPS, MachineFilterConfig,
    group_bom_by_material_thickness, parse_bom_json, parse_bom_json_with_props, quantity_to_cut,
};
#[cfg(not(target_arch = "wasm32"))]
pub use client::UreqTransport;
pub use client::{
    DocFilter, DocumentDetail, DocumentItem, DocumentPage, ElementInfo, HttpTransport,
    OnshapeClient, OnshapeClientError, OnshapeResourceRef, PartSummary, RawHttpResponse,
    VersionInfo, WorkspaceInfo, WvmType, extract_mass_volume_m3, parse_document_url,
    parse_document_url_with_options, validate_and_normalize_base_url,
};
pub use controller::{
    CMD_IMPORT, CMD_SIGN_OUT, DocumentHost, HostContext, NotifyHost, OnshapePluginController,
    PLUGIN_ID, WORKSPACE_ID,
};
pub use dto::{ArcSegDto, ContourDto, LineSegDto, PartDto, PointDto, SegmentDto, py312_fsum};
pub use dxf_out::{
    DxfOutError, export_profile_r12_bytes, export_profile_r2000_bytes, profile_to_dxf_bytes,
    profile_to_dxf_string, profile_to_part_dto, safe_stem,
};
#[cfg(not(target_arch = "wasm32"))]
pub use dxf_out::{export_profile_r12_dxf, export_profile_r2000_dxf};
pub use dxf_sanitize::{DxfSanitizeReport, sanitize_dxf_str, sanitize_part_dto};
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
