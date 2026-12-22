//! Declarative workspace state for the Onshape import panel.

use crate::bom::BomTable;
use crate::client::{
    OnshapeClientError, OnshapeDocumentRef, OnshapePartSummary, parse_document_url,
};
use crate::dxf_out::{export_profile_r12_dxf, safe_stem};
use crate::geometry::ExtrudedProfile;
use crate::materials::MaterialMap;
use mlaser_services::orders::{OrderBook, OrderLine};
use serde::{Deserialize, Serialize};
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
    Connect,
    LoadDocument { url: String },
    RefreshParts,
    TogglePart { part_id: String },
    ExportSelectedToOrders,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OnshapeWorkspaceState {
    pub connected: bool,
    pub document_url: String,
    pub parts: Vec<OnshapePartSummary>,
    pub selected_part_ids: Vec<String>,
    pub bom: BomTable,
    pub last_export: Option<OnshapeExportSummary>,
    pub status_message: String,
}

impl OnshapeWorkspaceState {
    /// Parse the currently loaded Onshape document URL into IDs.
    pub fn document_ref(&self) -> Result<OnshapeDocumentRef, OnshapeClientError> {
        parse_document_url(&self.document_url)
    }

    /// Filter discovered parts by substring match on name, part ID, or material.
    pub fn filter_parts(&self, query: &str) -> Vec<&OnshapePartSummary> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return self.parts.iter().collect();
        }
        self.parts
            .iter()
            .filter(|p| {
                p.name.to_lowercase().contains(&q)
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
            OnshapeWorkspaceAction::Connect => {
                self.connected = true;
                self.status_message = "Connected to Onshape".into();
            }
            OnshapeWorkspaceAction::LoadDocument { url } => match parse_document_url(&url) {
                Ok(doc) => {
                    self.document_url = url;
                    self.selected_part_ids.clear();
                    self.status_message = format!("Loaded document {}", doc.document_id);
                }
                Err(e) => {
                    self.status_message = format!("Invalid Onshape URL: {e}");
                }
            },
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

    /// Export selected projected profiles as R12 DXF files and enqueue them in an `OrderBook`.
    pub fn export_profiles_to_orders(
        &mut self,
        profiles: &[(&ExtrudedProfile, &str, u32)],
        out_dir: &Path,
        material_map: &MaterialMap,
        order_book: &mut OrderBook,
    ) -> OnshapeExportSummary {
        let mut exported_files = 0usize;
        let mut queued_orders = 0usize;
        let mut warnings = Vec::new();

        for (profile, raw_material, qty) in profiles {
            if !self.selected_part_ids.is_empty()
                && !self.selected_part_ids.contains(&profile.body_id)
            {
                continue;
            }
            let stem = safe_stem(&profile.body_id, "part");
            let path = out_dir.join(format!("{stem}.dxf"));
            if let Err(e) = export_profile_r12_dxf(profile, &path) {
                warnings.push(format!("{}: {e}", profile.body_id));
                continue;
            }
            exported_files += 1;
            let mapped_mat = material_map
                .resolve(raw_material)
                .map(|s| s.mlaser_material.clone())
                .unwrap_or_else(|| raw_material.to_string());
            let thickness_mm = profile.plane_thickness_mm.unwrap_or(0.0);
            let id = format!("onshape-{}", profile.body_id);
            let _ = order_book.add(OrderLine {
                id,
                file: path.to_string_lossy().to_string(),
                quantity: (*qty).max(1),
                material: mapped_mat,
                thickness_mm,
                customer: String::new(),
                order_ref: self.document_url.clone(),
                due: String::new(),
                priority: 0,
                part_number: profile.body_id.clone(),
                notes: profile.choice_reason.clone(),
                recognition: profile.face_label.clone(),
            });
            queued_orders += 1;
        }

        let summary = OnshapeExportSummary {
            exported_files,
            queued_orders,
            warnings,
        };
        self.last_export = Some(summary.clone());
        self.status_message =
            format!("Exported {exported_files} DXF file(s), queued {queued_orders} order line(s)");
        summary
    }
}
