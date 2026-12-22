//! Declarative workspace state for the Onshape file browser & Nesting import flow.
//! Never stores API secrets (those live strictly in `mlaser_notify::SecretStore`).

use crate::auth::OnshapeSessionInfo;
use crate::bom::BomTable;
use crate::client::{
    DocFilter, OnshapeClientError, OnshapeResourceRef, PartSummary, parse_document_url,
};
use crate::dxf_out::{export_profile_r12_dxf, safe_stem};
use crate::geometry::{ExtrudedProfile, FaceSelectionMode};
use crate::materials::MaterialMap;
use crate::preview::OnshapePartPreview;
use mlaser_services::orders::{OrderBook, OrderLine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnshapeExportSummary {
    pub exported_files: usize,
    pub queued_orders: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnshapeWorkspaceAction {
    SetSession(Option<OnshapeSessionInfo>),
    LoadDocument { url: String },
    SetDocFilter(DocFilter),
    SetFaceSelectionMode(FaceSelectionMode),
    RefreshParts,
    TogglePart { part_id: String },
    ExportSelectedToOrders,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OnshapeWorkspaceState {
    pub connected: bool,
    pub session: Option<OnshapeSessionInfo>,
    pub active_filter: DocFilter,
    pub search_query: String,
    pub document_url: String,
    pub document_name: String,
    pub active_resource: Option<OnshapeResourceRef>,
    pub face_selection_mode: FaceSelectionMode,
    pub parts: Vec<PartSummary>,
    pub selected_part_ids: Vec<String>,
    pub active_preview: Option<OnshapePartPreview>,
    pub bom: BomTable,
    pub last_export: Option<OnshapeExportSummary>,
    pub status_message: String,
}

impl OnshapeWorkspaceState {
    /// Parse the currently loaded Onshape document URL (or return the active resource ref).
    pub fn document_ref(&self) -> Result<OnshapeResourceRef, OnshapeClientError> {
        if !self.document_url.trim().is_empty() {
            parse_document_url(&self.document_url)
        } else if let Some(ref res) = self.active_resource {
            Ok(res.clone())
        } else {
            parse_document_url("")
        }
    }

    /// Filter discovered parts by substring match on name, part number, part ID, or material.
    pub fn filter_parts(&self, query: &str) -> Vec<&PartSummary> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return self.parts.iter().collect();
        }
        self.parts
            .iter()
            .filter(|p| {
                p.name.to_lowercase().contains(&q)
                    || p.part_number.to_lowercase().contains(&q)
                    || p.part_id.to_lowercase().contains(&q)
                    || p.material
                        .as_deref()
                        .is_some_and(|m| m.to_lowercase().contains(&q))
            })
            .collect()
    }

    /// Apply a declarative workspace state transition action (offline/UI state only).
    pub fn apply(&mut self, action: OnshapeWorkspaceAction) {
        match action {
            OnshapeWorkspaceAction::SetSession(info) => {
                self.connected = info.is_some();
                self.status_message = match &info {
                    Some(s) => format!("Connected as {}", s.display_label()),
                    None => "Signed out".to_string(),
                };
                self.session = info;
            }
            OnshapeWorkspaceAction::LoadDocument { url } => match parse_document_url(&url) {
                Ok(doc) => {
                    self.document_url = url;
                    self.selected_part_ids.clear();
                    self.active_preview = None;
                    self.status_message = format!(
                        "Loaded document {} ({}/{})",
                        doc.document_id,
                        doc.wvm_type.as_str(),
                        doc.wvm_id
                    );
                    self.active_resource = Some(doc);
                }
                Err(e) => {
                    self.status_message = format!("Invalid Onshape URL: {e}");
                }
            },
            OnshapeWorkspaceAction::SetDocFilter(filter) => {
                self.active_filter = filter;
            }
            OnshapeWorkspaceAction::SetFaceSelectionMode(mode) => {
                self.face_selection_mode = mode;
            }
            OnshapeWorkspaceAction::RefreshParts => {
                self.status_message = format!("{} part(s) listed", self.parts.len());
            }
            OnshapeWorkspaceAction::TogglePart { part_id } => {
                if let Some(pos) = self.selected_part_ids.iter().position(|id| id == &part_id) {
                    self.selected_part_ids.remove(pos);
                } else {
                    self.selected_part_ids.push(part_id);
                }
            }
            OnshapeWorkspaceAction::ExportSelectedToOrders => {
                self.status_message = format!(
                    "Ready to export {} selected part(s)",
                    self.selected_part_ids.len()
                );
            }
        }
    }

    fn export_dxf_path(&self, out_dir: &Path, body_id: &str) -> std::path::PathBuf {
        let doc_folder = if !self.document_name.trim().is_empty() {
            safe_stem(&self.document_name, "onshape")
        } else if let Some(ref res) = self.active_resource {
            safe_stem(&res.document_id, "onshape")
        } else {
            "onshape".to_string()
        };
        let mut stem = safe_stem(body_id, "part");
        if let Some(ref res) = self.active_resource
            && !res.configuration.is_empty()
        {
            let h = Sha256::digest(res.configuration.as_bytes());
            stem.push('_');
            for b in &h[..3] {
                stem.push_str(&format!("{b:02x}"));
            }
        }
        out_dir.join(doc_folder).join(format!("{stem}.dxf"))
    }

    fn order_line_id(&self, body_id: &str) -> String {
        if let Some(ref res) = self.active_resource {
            format!("onshape:{}", res.stable_key(body_id))
        } else {
            format!("onshape:{body_id}")
        }
    }

    /// Export selected projected profiles as clean R12 DXF files under a document-scoped
    /// subfolder and idempotently replace matching lines in an `OrderBook`.
    pub fn export_profiles_to_orders(
        &mut self,
        profiles: &[(&ExtrudedProfile, &str, u32)],
        out_dir: &Path,
        material_map: &MaterialMap,
        order_book: &mut OrderBook,
    ) -> OnshapeExportSummary {
        let mut exported_files = 0usize;
        let mut warnings = Vec::new();
        let mut incoming_lines = Vec::new();

        for (profile, raw_material, qty) in profiles {
            if !self.selected_part_ids.is_empty()
                && !self.selected_part_ids.contains(&profile.body_id)
            {
                continue;
            }
            let path = self.export_dxf_path(out_dir, &profile.body_id);
            if let Err(e) = export_profile_r12_dxf(profile, &path) {
                warnings.push(format!("{}: {e}", profile.body_id));
                continue;
            }
            exported_files += 1;
            let mapped_mat = material_map
                .resolve(raw_material)
                .map(|s| s.mlaser_material.clone())
                .unwrap_or_else(|| raw_material.to_string());
            let thickness_mm = profile.thickness_mm.unwrap_or(0.0);
            incoming_lines.push(OrderLine {
                id: self.order_line_id(&profile.body_id),
                file: path.to_string_lossy().to_string(),
                quantity: (*qty).max(1),
                material: mapped_mat,
                thickness_mm,
                customer: self.document_name.clone(),
                order_ref: self.document_url.clone(),
                due: String::new(),
                priority: 0,
                part_number: profile.body_id.clone(),
                notes: profile.choice_reason.clone(),
                recognition: profile.face_label.clone(),
            });
        }

        let (queued_orders, replaced) = order_book.replace_by_ids(incoming_lines);
        let summary = OnshapeExportSummary {
            exported_files,
            queued_orders,
            warnings,
        };
        self.last_export = Some(summary.clone());
        self.status_message = format!(
            "Exported {exported_files} DXF file(s), queued {queued_orders} order line(s) ({replaced} replaced)"
        );
        summary
    }
}
