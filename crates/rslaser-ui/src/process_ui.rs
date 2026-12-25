//! Process & SQLite Technology Library UI:
//! - `Drawing` tab: outdated-recipe banner, 11-layer table (`0..=10`) with bundled swatches,
//!   4-level `recipe -> layer -> part -> contour` `LayerInspector` + 164-param `TechForm`,
//!   live `LeadDiagram`, dynamic 18-row `CostCardWidget`, and `CuttingStrategyPanel` (`cam.*`).
//! - `Library` tab: real SQLite `TechnologyStore` 3-level tree (`Material -> Thickness -> Variant`),
//!   full CRUD (New, Duplicate, Save deduplicated, Rename keeping ID, soft Delete, Restore Deleted,
//!   Apply to Layer, JSON & 11-layer XML import/export), `Values / Changes / History` sub-tabs,
//!   `RecipePickerDialog`, and side-by-side `TechCompareDialog`.

use crate::shell::{ThemeTokens, current_theme_from_ctx};
use crate::widgets::{
    LeadDiagram, N_LAYERS, TechForm, TechFormEvent, TechParamEntry, ValueSourceTag, layer_color,
    parse_param_str_to_json, show_source_tag_badge,
};
use egui::{CornerRadius, RichText, Role, Sense, WidgetInfo, vec2};
use indexmap::{IndexMap, IndexSet};
use rslaser_cam_nc::cam::collision::{self, LeadCheckParams, LeadIssue};
use rslaser_cam_nc::cam::tipping::{self, BedModel, TipPiece, TipStrategy};
use rslaser_model::{Document, LayerParams, LeadParams};
use rslaser_services::config::UnitsConfig;
use rslaser_services::costing::{CostCardSummary, CostRates, compute_document_cost_card};
use rslaser_services::inheritance::{
    clear_contour_override, clear_layer_override, clear_part_override, effective_param,
    is_layer_outdated, layer_recipe_ref, reset_layer_overrides, set_contour_override,
    set_layer_override, set_part_override, update_layer_from_store,
};
use rslaser_services::technology::{
    EXAMPLE_NOTE, GAS_NAMES, Technology, TechnologyDiff, TechnologyKey, TechnologyStore,
    TechnologyVersion, diff_recipes,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// Number of canonical cutting layers displayed in the Process workspace (`0..=10`).
pub const PROCESS_LAYER_COUNT: usize = N_LAYERS;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OverrideScope {
    #[default]
    Layer,
    Part,
    Contour,
}

/// Typed actions emitted by the Process workspace back to the application shell.
#[derive(Debug, Clone, PartialEq)]
pub enum ProcessUiAction {
    SelectLayer(i32),
    UpdateOutdatedLayer(i32),
    UpdateAllOutdatedLayers,
    AssignRecipeToLayer {
        layer: i32,
        recipe_id: String,
    },
    SetParamOverride {
        scope: OverrideScope,
        layer: i32,
        part_index: Option<usize>,
        contour_index: Option<usize>,
        key: String,
        value: Value,
    },
    ResetParamOverride {
        scope: OverrideScope,
        layer: i32,
        part_index: Option<usize>,
        contour_index: Option<usize>,
        key: String,
    },
    ResetAllOverrides {
        scope: OverrideScope,
        layer: i32,
        part_index: Option<usize>,
        contour_index: Option<usize>,
    },
    ApplyLeadsToLayer {
        layer: u8,
        lead_in: LeadParams,
        lead_out: LeadParams,
    },
    RunStrategyCommand(String),
    OpenTechCompare {
        left_id: String,
        right_id: String,
    },
    ImportTechJson,
    ExportTechJson,
    ImportTechXml,
    ExportTechXml,
    LibraryChanged,
    Log(String),
}

/// Editable recipe key fields displayed inside the `Library` tab editor.
#[derive(Debug, Clone)]
pub struct RecipeKeyDraft {
    pub material: String,
    pub thickness_mm: f64,
    pub gas: String,
    pub nozzle: String,
    pub power_w: u32,
    pub density_g_cm3: f64,
    pub gas_flow_l_min: f64,
    pub note: String,
    pub verified: bool,
}

impl Default for RecipeKeyDraft {
    fn default() -> Self {
        Self {
            material: "Mild steel S235".to_string(),
            thickness_mm: 3.0,
            gas: "O2".to_string(),
            nozzle: "1.2 double".to_string(),
            power_w: 1500,
            density_g_cm3: 7.85,
            gas_flow_l_min: 0.0,
            note: String::new(),
            verified: false,
        }
    }
}

impl RecipeKeyDraft {
    pub fn from_tech(tech: &Technology, density: Option<f64>, flow: Option<f64>) -> Self {
        Self {
            material: tech.key.material.clone(),
            thickness_mm: tech.key.thickness_mm,
            gas: tech.key.gas.clone(),
            nozzle: tech.key.nozzle.clone(),
            power_w: tech.key.power_w,
            density_g_cm3: density.unwrap_or(0.0),
            gas_flow_l_min: flow.unwrap_or(0.0),
            note: tech.note.clone(),
            verified: tech.verified,
        }
    }

    pub fn to_key(&self) -> TechnologyKey {
        TechnologyKey {
            material: self.material.trim().to_string(),
            thickness_mm: self.thickness_mm.max(0.0),
            gas: self.gas.trim().to_string(),
            nozzle: self.nozzle.trim().to_string(),
            power_w: self.power_w,
        }
    }
}

/// Interactive settings & latest diagnostic findings for [`show_cutting_strategy_panel`].
#[derive(Debug, Clone)]
pub struct CuttingStrategyState {
    pub lead_clearance_mm: f64,
    pub edge_clearance_mm: f64,
    pub min_lead_len_mm: f64,
    pub prefer_mode: String,
    pub slat_pitch_mm: f64,
    pub slat_width_mm: f64,
    pub slat_direction: String,
    pub tip_strategy: TipStrategy,
    pub joint_width_mm: f64,
    pub mitigate_slugs: bool,
    pub lead_issues: Vec<LeadIssue>,
    pub tip_pieces: Vec<TipPiece>,
    pub last_summary: String,
}

impl Default for CuttingStrategyState {
    fn default() -> Self {
        Self {
            lead_clearance_mm: 0.5,
            edge_clearance_mm: 2.0,
            min_lead_len_mm: 0.5,
            prefer_mode: "auto".to_string(),
            slat_pitch_mm: 50.0,
            slat_width_mm: 3.0,
            slat_direction: "y".to_string(),
            tip_strategy: TipStrategy::Joint,
            joint_width_mm: 0.6,
            mitigate_slugs: false,
            lead_issues: Vec::new(),
            tip_pieces: Vec::new(),
            last_summary: String::new(),
        }
    }
}

impl CuttingStrategyState {
    pub fn lead_check_params(&self) -> LeadCheckParams {
        let mut p = LeadCheckParams::default();
        p.clearance = self.lead_clearance_mm.max(0.0);
        p.edge_clearance = self.edge_clearance_mm.max(0.0);
        p.min_length = self.min_lead_len_mm.max(0.1);
        p.rules.prefer = self.prefer_mode.clone();
        p
    }

    pub fn bed_model(&self) -> BedModel {
        BedModel {
            pitch: self.slat_pitch_mm.max(5.0),
            direction: self.slat_direction.clone(),
            offset: Some(0.0),
            width: self.slat_width_mm.max(0.5),
            min_size: 10.0,
            margin: 2.0,
            phases: 8,
        }
    }

    pub fn run_lead_check(&mut self, doc: &Document) {
        self.lead_issues = collision::analyse(doc, None, &self.lead_check_params());
        self.last_summary = if self.lead_issues.is_empty() {
            "0 lead-in collisions found.".to_string()
        } else {
            format!("{} lead-in collision(s) detected.", self.lead_issues.len())
        };
    }

    pub fn run_tip_check(&mut self, doc: &Document) {
        let all = tipping::analyse(doc, &self.bed_model());
        self.tip_pieces = all.into_iter().filter(TipPiece::needs_mitigation).collect();
        self.last_summary = if self.tip_pieces.is_empty() {
            "0 tipping/dropping pieces detected.".to_string()
        } else {
            format!(
                "{} tipping/dropping piece(s) at risk.",
                self.tip_pieces.len()
            )
        };
    }
}

/// Modal picker dialog for assigning any recipe from [`TechnologyStore`] to a layer `0..=10`.
#[derive(Debug, Clone, Default)]
pub struct RecipePickerDialog {
    pub open: bool,
    pub target_layer: i32,
    pub filter: String,
    pub selected_id: Option<String>,
}

impl RecipePickerDialog {
    pub fn open_for_layer(&mut self, layer: i32, current_recipe_id: Option<String>) {
        self.open = true;
        self.target_layer = layer.clamp(0, (N_LAYERS - 1) as i32);
        self.selected_id = current_recipe_id;
        self.filter.clear();
    }

    pub fn show(&mut self, ctx: &egui::Context, store: &TechnologyStore) -> Option<(i32, String)> {
        if !self.open {
            return None;
        }
        let mut chosen = None;
        let mut close = false;
        let recipes = store.list().unwrap_or_default();
        let q = self.filter.trim().to_ascii_lowercase();

        egui::Window::new(format!("Assign Recipe to Layer L{}", self.target_layer))
            .collapsible(false)
            .resizable(true)
            .default_width(520.0)
            .show(ctx, |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.filter)
                        .hint_text("Filter by material, thickness, gas, nozzle…")
                        .desired_width(ui.available_width()),
                );
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .max_height(280.0)
                    .show(ui, |ui| {
                        for r in &recipes {
                            let label = format!(
                                "{} · {:.2} mm · {} · {} · {} W (v{})",
                                r.key.material,
                                r.key.thickness_mm,
                                r.key.gas,
                                r.key.nozzle,
                                r.key.power_w,
                                r.version
                            );
                            if !q.is_empty() && !label.to_ascii_lowercase().contains(&q) {
                                continue;
                            }
                            let sel = self.selected_id.as_deref() == Some(r.id.as_str());
                            if ui.selectable_label(sel, label).clicked() {
                                self.selected_id = Some(r.id.clone());
                            }
                        }
                    });
                ui.separator();
                ui.horizontal(|ui| {
                    let can_apply = self.selected_id.is_some();
                    if ui
                        .add_enabled(can_apply, egui::Button::new("Assign"))
                        .on_disabled_hover_text("Select a recipe from the list first")
                        .clicked()
                    {
                        if let Some(id) = self.selected_id.clone() {
                            chosen = Some((self.target_layer, id));
                        }
                        close = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
            });

        if close {
            self.open = false;
        }
        chosen
    }
}

/// Side-by-side comparison modal highlighting differing `GP.*` parameters between any two recipes.
#[derive(Debug, Clone)]
pub struct TechCompareDialog {
    pub open: bool,
    pub left_id: Option<String>,
    pub right_id: Option<String>,
    pub only_diffs: bool,
}

impl Default for TechCompareDialog {
    fn default() -> Self {
        Self {
            open: false,
            left_id: None,
            right_id: None,
            only_diffs: true,
        }
    }
}

impl TechCompareDialog {
    pub fn open_with(&mut self, left: Option<String>, right: Option<String>) {
        self.open = true;
        self.left_id = left;
        self.right_id = right;
    }

    pub fn show(&mut self, ctx: &egui::Context, store: &TechnologyStore) {
        if !self.open {
            return;
        }
        let recipes = store.list().unwrap_or_default();
        if self.left_id.is_none() {
            self.left_id = recipes.first().map(|r| r.id.clone());
        }
        if self.right_id.is_none() {
            self.right_id = recipes
                .get(1)
                .or_else(|| recipes.first())
                .map(|r| r.id.clone());
        }

        let mut close = false;
        egui::Window::new("Compare Recipes")
            .collapsible(false)
            .resizable(true)
            .default_size(vec2(640.0, 440.0))
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let name_of = |id: &Option<String>| -> String {
                        id.as_deref()
                            .and_then(|s| recipes.iter().find(|r| r.id == s))
                            .map(|r| {
                                format!(
                                    "{} {:.1}mm {} v{}",
                                    r.key.material, r.key.thickness_mm, r.key.gas, r.version
                                )
                            })
                            .unwrap_or_else(|| "Select…".to_string())
                    };
                    let left_cb = egui::ComboBox::from_id_salt("cmp_left_cb")
                        .selected_text(name_of(&self.left_id))
                        .width(210.0)
                        .show_ui(ui, |ui| {
                            for r in &recipes {
                                let lbl = format!(
                                    "{} {:.1}mm {} ({})",
                                    r.key.material, r.key.thickness_mm, r.key.gas, r.key.nozzle
                                );
                                ui.selectable_value(&mut self.left_id, Some(r.id.clone()), lbl);
                            }
                        });
                    left_cb
                        .response
                        .widget_info(|| WidgetInfo::labeled(Role::ComboBox, true, "Left recipe"));
                    ui.label("vs");
                    let right_cb = egui::ComboBox::from_id_salt("cmp_right_cb")
                        .selected_text(name_of(&self.right_id))
                        .width(210.0)
                        .show_ui(ui, |ui| {
                            for r in &recipes {
                                let lbl = format!(
                                    "{} {:.1}mm {} ({})",
                                    r.key.material, r.key.thickness_mm, r.key.gas, r.key.nozzle
                                );
                                ui.selectable_value(&mut self.right_id, Some(r.id.clone()), lbl);
                            }
                        });
                    right_cb
                        .response
                        .widget_info(|| WidgetInfo::labeled(Role::ComboBox, true, "Right recipe"));
                    ui.checkbox(&mut self.only_diffs, "Only differences");
                });
                ui.separator();

                let left = self
                    .left_id
                    .as_deref()
                    .and_then(|id| store.get(id).ok().flatten());
                let right = self
                    .right_id
                    .as_deref()
                    .and_then(|id| store.get(id).ok().flatten());

                if let (Some(a), Some(b)) = (left, right) {
                    let diff = diff_recipes(&a, &b);
                    let diff_keys: IndexMap<&str, _> =
                        diff.changed.iter().map(|d| (d.key.as_str(), d)).collect();
                    let mut all_keys: IndexSet<&str> = IndexSet::new();
                    if self.only_diffs {
                        for d in &diff.changed {
                            all_keys.insert(d.key.as_str());
                        }
                    } else {
                        for k in a.params.keys() {
                            all_keys.insert(k.as_str());
                        }
                        for k in b.params.keys() {
                            all_keys.insert(k.as_str());
                        }
                    }
                    ui.label(
                        RichText::new(format!("{} difference(s)", diff.changed.len()))
                            .small()
                            .strong(),
                    );
                    egui::ScrollArea::vertical()
                        .max_height(300.0)
                        .show(ui, |ui| {
                            egui::Grid::new("tech_compare_grid")
                                .striped(true)
                                .num_columns(3)
                                .spacing(vec2(12.0, 4.0))
                                .show(ui, |ui| {
                                    ui.strong("Parameter");
                                    ui.strong(&a.key.material);
                                    ui.strong(&b.key.material);
                                    ui.end_row();
                                    for k in all_keys {
                                        let is_diff = diff_keys.contains_key(k);
                                        let (lv, rv) = if let Some(d) = diff_keys.get(k) {
                                            (
                                                fmt_json_compact(&d.baseline),
                                                fmt_json_compact(&d.current),
                                            )
                                        } else {
                                            (
                                                a.params
                                                    .get(k)
                                                    .map(fmt_json_compact)
                                                    .unwrap_or_else(|| "—".to_string()),
                                                b.params
                                                    .get(k)
                                                    .map(fmt_json_compact)
                                                    .unwrap_or_else(|| "—".to_string()),
                                            )
                                        };
                                        let tokens = ThemeTokens::for_theme(
                                            current_theme_from_ctx(ui.ctx()),
                                        );
                                        let col = if is_diff {
                                            tokens.warning
                                        } else {
                                            ui.visuals().text_color()
                                        };
                                        ui.label(RichText::new(k).monospace().small().color(col));
                                        ui.label(RichText::new(lv).monospace().small());
                                        ui.label(RichText::new(rv).monospace().small().color(col));
                                        ui.end_row();
                                    }
                                });
                        });
                } else {
                    ui.label(RichText::new("Select two recipes to compare.").weak());
                }

                ui.separator();
                if ui.button("Close").clicked() {
                    close = true;
                }
            });

        if close {
            self.open = false;
        }
    }
}

/// Persistent UI state for the Process workspace (`Drawing` & `Library` sub-tabs).
#[derive(Debug, Clone)]
pub struct ProcessUiState {
    pub show_all_layers: bool,
    pub drawing_narrow_tab: usize, // 0=Parameters, 1=Cost Card, 2=Cutting Strategy
    pub override_scope: OverrideScope,
    pub selected_library_id: Option<String>,
    pub library_search: String,
    pub library_detail_tab: usize, // 0=Values, 1=Changes, 2=History
    pub show_deleted: bool,
    pub selected_deleted_id: Option<String>,
    pub key_draft: RecipeKeyDraft,
    pub library_form: TechForm,
    pub library_status: String,
    pub strategy: CuttingStrategyState,
    pub cost_rates: CostRates,
    pub units: UnitsConfig,
    pub active_machine_name: String,
    pub active_machine_detail: String,
    pub default_power_w: u32,
    pub supports_height_follower: bool,
    pub store_rev: u64,
    pub recipe_picker: RecipePickerDialog,
    pub compare_dialog: TechCompareDialog,
    loaded_library_id: Option<String>,
    loaded_library_ver: u32,
    cached_outdated_key: u64,
    cached_outdated: Vec<(i32, u32, u32)>,
    cached_store_dv: Option<(Option<String>, i64)>,
    cached_tech_sync_key: u64,
    cached_cost_key: u64,
    cached_cost_summary: Option<CostCardSummary>,
    last_synced_height_follower: Option<bool>,
}

impl Default for ProcessUiState {
    fn default() -> Self {
        Self {
            show_all_layers: false,
            drawing_narrow_tab: 0,
            override_scope: OverrideScope::Layer,
            selected_library_id: None,
            library_search: String::new(),
            library_detail_tab: 0,
            show_deleted: false,
            selected_deleted_id: None,
            key_draft: RecipeKeyDraft::default(),
            library_form: TechForm::with_default_gp_params(),
            library_status: String::new(),
            strategy: CuttingStrategyState::default(),
            cost_rates: CostRates::default(),
            units: UnitsConfig::default(),
            active_machine_name: String::new(),
            active_machine_detail: String::new(),
            default_power_w: 1500,
            supports_height_follower: true,
            store_rev: 0,
            recipe_picker: RecipePickerDialog::default(),
            compare_dialog: TechCompareDialog::default(),
            loaded_library_id: None,
            loaded_library_ver: 0,
            cached_outdated_key: 0,
            cached_outdated: Vec::new(),
            cached_store_dv: None,
            cached_tech_sync_key: 0,
            cached_cost_key: 0,
            cached_cost_summary: None,
            last_synced_height_follower: None,
        }
    }
}

impl ProcessUiState {
    /// Invalidate cached outdated-layer checks, resolved `TechForm`, and `CostCardSummary`.
    pub fn invalidate_caches(&mut self) {
        self.store_rev = self.store_rev.wrapping_add(1);
        self.cached_outdated_key = 0;
        self.cached_tech_sync_key = 0;
        self.cached_cost_key = 0;
        self.cached_cost_summary = None;
    }

    fn load_recipe_into_editor(&mut self, store: &TechnologyStore, id: &str) {
        if let Ok(Some(tech)) = store.get(id) {
            let meta = store.metadata(id).ok().flatten();
            let (density, flow) = match meta {
                Some((_, d, f)) => (d, f),
                None => (None, None),
            };
            self.key_draft = RecipeKeyDraft::from_tech(&tech, density, flow);
            self.library_form.set_from_map(&tech.params);
            self.selected_library_id = Some(tech.id.clone());
            self.loaded_library_id = Some(tech.id);
            self.loaded_library_ver = tech.version;
        }
    }
}

/// Synchronize `form` values and 4-level `ValueSourceTag` badges for `layer_idx`
/// (resolving against `part_index` / `contour_index` when supplied).
pub fn sync_tech_form_from_layer(
    form: &mut TechForm,
    doc: &Document,
    store: Option<&TechnologyStore>,
    layer_idx: i32,
    part_index: Option<usize>,
    contour_index: Option<usize>,
) {
    let part = part_index.and_then(|pi| doc.parts.get(pi));
    let contour = part.and_then(|p| contour_index.and_then(|ci| p.contours.get(ci)));
    for entry in &mut form.params {
        if let Some(resolved) = effective_param(doc, store, layer_idx, part, contour, &entry.key) {
            entry.value =
                crate::widgets::json_value_to_param_str(&resolved.value, &entry.type_name);
            entry.origin = ValueSourceTag::from(resolved.source);
            entry.overridden_from = resolved.overridden_from.map(ValueSourceTag::from);
        } else {
            entry.value = entry.default_value.clone();
            entry.origin = ValueSourceTag::Recipe;
            entry.overridden_from = None;
        }
    }
}

/// Parse an override value string using the parameter entry's metadata.
pub fn parse_json_value_for_entry(entry: &TechParamEntry, raw: &str) -> Result<Value, String> {
    parse_param_str_to_json(entry, raw)
}

/// Apply one [`ProcessUiAction`] directly to `doc` and/or `store` (returns `true` if `doc` changed).
pub fn apply_process_action(
    doc: &mut Document,
    store: Option<&mut TechnologyStore>,
    action: &ProcessUiAction,
) -> bool {
    match action {
        ProcessUiAction::UpdateOutdatedLayer(layer_idx) => {
            if let (Some(st), Some(lp)) = (store, doc.layers.get_mut(layer_idx)) {
                return update_layer_from_store(lp, st).ok().flatten().is_some();
            }
            false
        }
        ProcessUiAction::UpdateAllOutdatedLayers => {
            let Some(st) = store else {
                return false;
            };
            let mut changed = false;
            for lp in doc.layers.values_mut() {
                if update_layer_from_store(lp, st).ok().flatten().is_some() {
                    changed = true;
                }
            }
            changed
        }
        ProcessUiAction::AssignRecipeToLayer { layer, recipe_id } => {
            let Some(st) = store else {
                return false;
            };
            let lp = doc
                .layers
                .entry(*layer)
                .or_insert_with(|| LayerParams::new(*layer));
            st.apply_to_layer_by_id(recipe_id, lp).is_ok()
        }
        ProcessUiAction::SetParamOverride {
            scope,
            layer,
            part_index,
            contour_index,
            key,
            value,
        } => match scope {
            OverrideScope::Layer => {
                let lp = doc
                    .layers
                    .entry(*layer)
                    .or_insert_with(|| LayerParams::new(*layer));
                set_layer_override(lp, key.clone(), value.clone());
                true
            }
            OverrideScope::Part => {
                if let Some(pi) = part_index
                    && let Some(part) = doc.parts.get_mut(*pi)
                {
                    set_part_override(part, key.clone(), value.clone());
                    true
                } else {
                    false
                }
            }
            OverrideScope::Contour => {
                if let (Some(pi), Some(ci)) = (part_index, contour_index)
                    && let Some(part) = doc.parts.get_mut(*pi)
                    && let Some(contour) = part.contours.get_mut(*ci)
                {
                    set_contour_override(contour, key.clone(), value.clone());
                    true
                } else {
                    false
                }
            }
        },
        ProcessUiAction::ResetParamOverride {
            scope,
            layer,
            part_index,
            contour_index,
            key,
        } => match scope {
            OverrideScope::Layer => {
                if let Some(lp) = doc.layers.get_mut(layer) {
                    clear_layer_override(lp, key)
                } else {
                    false
                }
            }
            OverrideScope::Part => {
                if let Some(pi) = part_index
                    && let Some(part) = doc.parts.get_mut(*pi)
                {
                    clear_part_override(part, key)
                } else {
                    false
                }
            }
            OverrideScope::Contour => {
                if let (Some(pi), Some(ci)) = (part_index, contour_index)
                    && let Some(part) = doc.parts.get_mut(*pi)
                    && let Some(contour) = part.contours.get_mut(*ci)
                {
                    clear_contour_override(contour, key)
                } else {
                    false
                }
            }
        },
        ProcessUiAction::ResetAllOverrides {
            scope,
            layer,
            part_index,
            contour_index,
        } => match scope {
            OverrideScope::Layer => {
                if let Some(lp) = doc.layers.get_mut(layer) {
                    let st_ref = store.as_deref();
                    reset_layer_overrides(lp, st_ref)
                } else {
                    false
                }
            }
            OverrideScope::Part => {
                if let Some(pi) = part_index
                    && let Some(part) = doc.parts.get_mut(*pi)
                {
                    let a = part.craft.extra.shift_remove("overrides").is_some();
                    let b = part.extra.shift_remove("overrides").is_some();
                    a || b
                } else {
                    false
                }
            }
            OverrideScope::Contour => {
                if let (Some(pi), Some(ci)) = (part_index, contour_index)
                    && let Some(part) = doc.parts.get_mut(*pi)
                    && let Some(contour) = part.contours.get_mut(*ci)
                {
                    let a = contour
                        .craft
                        .as_mut()
                        .is_some_and(|c| c.extra.shift_remove("overrides").is_some());
                    let b = contour.extra.shift_remove("overrides").is_some();
                    a || b
                } else {
                    false
                }
            }
        },
        ProcessUiAction::ApplyLeadsToLayer {
            layer,
            lead_in,
            lead_out,
        } => {
            let target = (*layer) as i32;
            let mut changed = false;
            for part in &mut doc.parts {
                if part.layer.unwrap_or(part.craft.layer) == target {
                    part.craft.lead_in = lead_in.clone();
                    part.craft.lead_out = lead_out.clone();
                    changed = true;
                }
            }
            changed
        }
        _ => false,
    }
}

/// Render the full **Process** workspace (`Drawing` sub-tab + SQLite `Library` sub-tab + modals).
#[allow(clippy::too_many_arguments)]
pub fn show_process_workspace_full(
    ui: &mut egui::Ui,
    sub_tab: &mut usize,
    active_layer: &mut i32,
    preview_t: &mut f32,
    state: &mut ProcessUiState,
    tech_form: &mut TechForm,
    lead_diagram: &mut LeadDiagram,
    doc: &Document,
    store: &mut TechnologyStore,
) -> Vec<ProcessUiAction> {
    let mut actions = Vec::new();
    let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));

    state.library_form.supports_height_follower = state.supports_height_follower;
    if state.last_synced_height_follower != Some(state.supports_height_follower) {
        if state.last_synced_height_follower.is_some() || !state.supports_height_follower {
            tech_form.supports_height_follower = state.supports_height_follower;
        }
        state.last_synced_height_follower = Some(state.supports_height_follower);
    }

    ui.horizontal_wrapped(|ui| {
        if ui.selectable_label(*sub_tab == 0, "Drawing").clicked() {
            *sub_tab = 0;
        }
        if ui.selectable_label(*sub_tab == 1, "Library").clicked() {
            *sub_tab = 1;
        }
        if !state.active_machine_name.trim().is_empty() {
            ui.separator();
            let machine_pill = if state.active_machine_detail.trim().is_empty() {
                format!("Machine: {}", state.active_machine_name.trim())
            } else {
                format!(
                    "Machine: {} ({})",
                    state.active_machine_name.trim(),
                    state.active_machine_detail.trim()
                )
            };
            egui::Frame::new()
                .fill(tokens.alt_base)
                .stroke(egui::Stroke::new(1.0, tokens.border))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(egui::Margin::symmetric(8, 2))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        crate::icons::show_icon(ui, "cpu", 14.0, tokens.info);
                        ui.label(
                            RichText::new(machine_pill)
                                .small()
                                .strong()
                                .color(tokens.text),
                        );
                    });
                });
        }
    });
    ui.separator();

    if *sub_tab == 0 {
        show_process_drawing_tab(
            ui,
            active_layer,
            preview_t,
            state,
            tech_form,
            lead_diagram,
            doc,
            Some(store),
            &mut actions,
        );
    } else {
        show_process_library_tab(ui, *active_layer, state, store, &mut actions);
    }

    // Modals owned by Process workspace
    if let Some((layer, recipe_id)) = state.recipe_picker.show(ui.ctx(), store) {
        state.invalidate_caches();
        actions.push(ProcessUiAction::AssignRecipeToLayer { layer, recipe_id });
    }
    state.compare_dialog.show(ui.ctx(), store);

    if actions.iter().any(|a| {
        matches!(
            a,
            ProcessUiAction::LibraryChanged
                | ProcessUiAction::UpdateOutdatedLayer(_)
                | ProcessUiAction::UpdateAllOutdatedLayers
                | ProcessUiAction::AssignRecipeToLayer { .. }
                | ProcessUiAction::SetParamOverride { .. }
                | ProcessUiAction::ResetParamOverride { .. }
                | ProcessUiAction::ResetAllOverrides { .. }
        )
    }) {
        state.invalidate_caches();
    }

    actions
}

fn layer_part_counts(doc: &Document) -> [usize; N_LAYERS] {
    let mut counts = [0usize; N_LAYERS];
    for part in &doc.parts {
        let idx = part.layer.unwrap_or(part.craft.layer);
        if (0..N_LAYERS as i32).contains(&idx) {
            counts[idx as usize] += 1;
        }
    }
    counts
}

fn layer_recipe_label(lp: Option<&LayerParams>) -> String {
    let Some(layer) = lp else {
        return "Unassigned".to_string();
    };
    let Some(tech) = layer.extra.get("technology") else {
        return "Unassigned".to_string();
    };
    let key = tech.get("key").unwrap_or(tech);
    let mat = key.get("material").and_then(Value::as_str).unwrap_or("");
    let thk = key
        .get("thickness_mm")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let ver = tech
        .get("version")
        .or_else(|| tech.get("recipe_version"))
        .and_then(Value::as_u64)
        .unwrap_or(1);
    if mat.is_empty() {
        format!("Recipe v{ver}")
    } else if thk > 0.0 {
        format!("{mat} {thk:.1}mm · v{ver}")
    } else {
        format!("{mat} · v{ver}")
    }
}

fn find_target_part_for_layer(doc: &Document, layer_idx: i32) -> Option<usize> {
    if let Some((pi, _)) = doc
        .parts
        .iter()
        .enumerate()
        .find(|(_, p)| p.selected && p.layer.unwrap_or(p.craft.layer) == layer_idx)
    {
        return Some(pi);
    }
    if let Some((pi, _)) = doc.parts.iter().enumerate().find(|(_, p)| {
        p.layer.unwrap_or(p.craft.layer) == layer_idx
            && (p.craft.extra.contains_key("overrides") || p.extra.contains_key("overrides"))
    }) {
        return Some(pi);
    }
    doc.parts
        .iter()
        .enumerate()
        .find(|(_, p)| p.layer.unwrap_or(p.craft.layer) == layer_idx)
        .map(|(pi, _)| pi)
}

fn hash_doc_and_layers(doc: &Document) -> u64 {
    let mut h = DefaultHasher::new();
    doc.parts.len().hash(&mut h);
    for p in &doc.parts {
        p.uid.hash(&mut h);
        p.selected.hash(&mut h);
        p.layer.hash(&mut h);
        p.craft.layer.hash(&mut h);
        p.contours.len().hash(&mut h);
        let bb = p.bbox();
        bb.min.x.to_bits().hash(&mut h);
        bb.min.y.to_bits().hash(&mut h);
        bb.max.x.to_bits().hash(&mut h);
        bb.max.y.to_bits().hash(&mut h);
        p.craft.extra.len().hash(&mut h);
        for (k, v) in &p.craft.extra {
            k.hash(&mut h);
            if k == "overrides" {
                v.to_string().hash(&mut h);
            }
        }
        for c in &p.contours {
            c.closed.hash(&mut h);
            c.segments.len().hash(&mut h);
            if let Some(ref cc) = c.craft
                && let Some(ov) = cc.extra.get("overrides")
            {
                ov.to_string().hash(&mut h);
            }
            if let Some(ov) = c.extra.get("overrides") {
                ov.to_string().hash(&mut h);
            }
        }
    }
    doc.layers.len().hash(&mut h);
    for (&li, lp) in &doc.layers {
        li.hash(&mut h);
        lp.speed.to_bits().hash(&mut h);
        lp.power_pct.to_bits().hash(&mut h);
        lp.frequency_hz.to_bits().hash(&mut h);
        lp.duty_pct.to_bits().hash(&mut h);
        lp.gas.hash(&mut h);
        lp.gas_pressure.to_bits().hash(&mut h);
        lp.cut_height.to_bits().hash(&mut h);
        lp.extra.len().hash(&mut h);
        for (k, v) in &lp.extra {
            k.hash(&mut h);
            v.to_string().hash(&mut h);
        }
    }
    h.finish()
}

fn hash_cost_rates(rates: &CostRates) -> u64 {
    let mut h = DefaultHasher::new();
    rates.currency.hash(&mut h);
    rates.machine_per_hour.to_bits().hash(&mut h);
    rates.gas_per_m3.to_bits().hash(&mut h);
    rates.gas_flow_l_min.to_bits().hash(&mut h);
    rates.energy_per_kwh.to_bits().hash(&mut h);
    rates.laser_power_kw.to_bits().hash(&mut h);
    rates.per_pierce.to_bits().hash(&mut h);
    rates.material_per_m2.to_bits().hash(&mut h);
    h.finish()
}

fn hash_units(units: &UnitsConfig) -> u64 {
    let mut h = DefaultHasher::new();
    units.length.hash(&mut h);
    units.speed.hash(&mut h);
    units.pressure.hash(&mut h);
    h.finish()
}

fn hash_combine(a: u64, b: u64, c: u64, d: u64) -> u64 {
    let mut h = DefaultHasher::new();
    a.hash(&mut h);
    b.hash(&mut h);
    c.hash(&mut h);
    d.hash(&mut h);
    h.finish().max(1)
}

#[allow(clippy::too_many_arguments)]
fn show_process_drawing_tab(
    ui: &mut egui::Ui,
    active_layer: &mut i32,
    preview_t: &mut f32,
    state: &mut ProcessUiState,
    tech_form: &mut TechForm,
    lead_diagram: &mut LeadDiagram,
    doc: &Document,
    store: Option<&TechnologyStore>,
    actions: &mut Vec<ProcessUiAction>,
) {
    tech_form.set_units(state.units.clone());
    let doc_hash = hash_doc_and_layers(doc);
    let store_id = store.and_then(|s| s.path().map(|p| p.to_string_lossy().into_owned()));
    let store_db_rev: (i64, u64, u64) = store
        .map(|s| {
            let conn = s.connection();
            let dv: i64 = conn
                .query_row("PRAGMA data_version", [], |r| r.get(0))
                .unwrap_or(0);
            if let Some((ref prev_id, prev_dv)) = state.cached_store_dv {
                if *prev_id == store_id && prev_dv != dv {
                    // External SQLite connection wrote to the DB; drop stale cached rows.
                    s.invalidate_cache();
                }
            }
            state.cached_store_dv = Some((store_id.clone(), dv));
            (dv, conn.total_changes(), s.generation())
        })
        .unwrap_or((0, 0, 0));
    let store_sig = {
        let mut h = DefaultHasher::new();
        state.store_rev.hash(&mut h);
        store.is_some().hash(&mut h);
        store_id.hash(&mut h);
        store_db_rev.hash(&mut h);
        h.finish()
    };
    let units_sig = hash_units(&state.units);

    let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
    let len_is_in = state.units.length.eq_ignore_ascii_case("in");
    let len_mul = if len_is_in { 1.0 / 25.4 } else { 1.0 };
    let len_unit = if len_is_in { "in" } else { "mm" };
    ui.ctx().data_mut(|d| {
        d.insert_temp(
            egui::Id::unique("rslaser_live_length_unit"),
            state.units.length.clone(),
        );
    });

    // 0. Empty-document guidance banner with 1-click CTA to Design
    if doc.parts.is_empty() {
        egui::Frame::new()
            .fill(tokens.info_fill)
            .stroke(egui::Stroke::new(1.0, tokens.info))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("No parts loaded yet — draw or import CAD geometry before fine-tuning layer parameters.")
                            .color(tokens.on_info),
                    );
                    if ui.button("Go to Design").clicked() {
                        actions.push(ProcessUiAction::RunStrategyCommand(
                            "workspace.design".to_string(),
                        ));
                    }
                });
            });
        ui.add_space(6.0);
    }

    // 1. Cached Outdated Recipe Warning Banner (0 SQLite queries on unchanged frames)
    if let Some(st) = store {
        let out_key = hash_combine(doc_hash, store_sig, 0, 1);
        if state.cached_outdated_key != out_key {
            let mut outdated: Vec<(i32, u32, u32)> = Vec::new();
            for (&idx, lp) in &doc.layers {
                if let Some((old_v, new_v)) = is_layer_outdated(lp, st) {
                    outdated.push((idx, old_v, new_v));
                }
            }
            outdated.sort_by_key(|(idx, _, _)| *idx);
            state.cached_outdated = outdated;
            state.cached_outdated_key = out_key;
        }
        let outdated = state.cached_outdated.clone();
        if !outdated.is_empty() {
            egui::Frame::new()
                .fill(tokens.warning_fill)
                .stroke(egui::Stroke::new(1.0, tokens.warning))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let summary = if outdated.len() == 1 {
                            let (li, ov, nv) = outdated[0];
                            format!("Outdated recipe: Layer L{li} uses v{ov}, library has v{nv}.")
                        } else {
                            format!(
                                "Outdated recipe: {} layers use older recipe versions.",
                                outdated.len()
                            )
                        };
                        ui.label(RichText::new(summary).strong().color(tokens.on_warning));
                        if outdated.len() == 1 {
                            if ui.button("Update").clicked() {
                                actions.push(ProcessUiAction::UpdateOutdatedLayer(outdated[0].0));
                            }
                        } else if ui.button("Update all").clicked() {
                            actions.push(ProcessUiAction::UpdateAllOutdatedLayers);
                        }
                    });
                });
            ui.add_space(6.0);
        }
    }

    // 2. Layer Process Table (0..=10)
    let counts = layer_part_counts(doc);
    ui.horizontal_wrapped(|ui| {
        ui.strong("Layers");
        ui.checkbox(&mut state.show_all_layers, "Show unused");
    });

    egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .stroke(egui::Stroke::new(1.0, tokens.border))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::same(6))
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("process_layers_scroll")
                .max_height(150.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    egui::Grid::new("process_11_layer_grid")
                        .striped(true)
                        .num_columns(4)
                        .min_row_height(24.0)
                        .spacing(vec2(12.0, 2.0))
                        .show(ui, |ui| {
                            ui.strong("Layer");
                            ui.strong("Recipe");
                            ui.strong("Parts");
                            ui.strong("Action");
                            ui.end_row();

                            for l in 0..N_LAYERS as i32 {
                                let has_parts = counts[l as usize] > 0;
                                let in_doc = doc.layers.contains_key(&l);
                                if !state.show_all_layers
                                    && !has_parts
                                    && !in_doc
                                    && l != *active_layer
                                {
                                    continue;
                                }
                                let selected = *active_layer == l;
                                ui.with_layout(
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        let (sw, _) = ui
                                            .allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                                        ui.painter().rect_filled(
                                            sw,
                                            CornerRadius::same(2),
                                            layer_color(l),
                                        );
                                        if ui.selectable_label(selected, format!("L{l}")).clicked()
                                        {
                                            *active_layer = l;
                                            actions.push(ProcessUiAction::SelectLayer(l));
                                        }
                                    },
                                );
                                let lp = doc.layers.get(&l);
                                let mut rlabel = layer_recipe_label(lp);
                                if let Some((_, ov, nv)) =
                                    state.cached_outdated.iter().find(|(li, _, _)| *li == l)
                                {
                                    rlabel.push_str(&format!(" (outdated v{ov}->v{nv})"));
                                }
                                ui.label(RichText::new(rlabel).small());
                                ui.label(
                                    RichText::new(format!("{}", counts[l as usize]))
                                        .monospace()
                                        .small(),
                                );
                                if ui.small_button("Assign Recipe…").clicked() {
                                    let cur_id = lp.and_then(layer_recipe_ref).map(|(id, _)| id);
                                    state.recipe_picker.open_for_layer(l, cur_id);
                                }
                                ui.end_row();
                            }
                        });
                });
        });
    ui.add_space(6.0);

    // Sync TechForm with active layer / part / contour inheritance chain (cached, and only
    // suppressed when one of TechForm's own input fields holds focus).
    let target_part = find_target_part_for_layer(doc, *active_layer);
    let target_contour = target_part.and_then(|pi| {
        let p = &doc.parts[pi];
        (state.override_scope == OverrideScope::Contour && !p.contours.is_empty()).then_some(0)
    });
    let sync_scope_sig = {
        let mut h = DefaultHasher::new();
        active_layer.hash(&mut h);
        target_part.hash(&mut h);
        target_contour.hash(&mut h);
        (state.override_scope as u8).hash(&mut h);
        h.finish()
    };
    let sync_key = hash_combine(doc_hash, store_sig, sync_scope_sig, units_sig);
    let focus_in_tech = tech_form.has_focused_input(ui.ctx());
    if !focus_in_tech && state.cached_tech_sync_key != sync_key {
        sync_tech_form_from_layer(
            tech_form,
            doc,
            store,
            *active_layer,
            target_part,
            target_contour,
        );
        state.cached_tech_sync_key = sync_key;
    }

    let cost_key = hash_combine(
        doc_hash,
        store_sig,
        hash_cost_rates(&state.cost_rates),
        units_sig,
    );
    if state.cached_cost_key != cost_key || state.cached_cost_summary.is_none() {
        state.cached_cost_summary = Some(compute_document_cost_card(doc, store, &state.cost_rates));
        state.cached_cost_key = cost_key;
    }
    let cost_summary = state.cached_cost_summary.clone().unwrap();
    let wide = ui.available_width() >= 760.0;

    if wide {
        let total_w = ui.available_width();
        let left_w = ((total_w - 16.0) * 0.56).max(320.0);
        let right_w = (total_w - left_w - 16.0).max(240.0);
        let col_h = ui.available_height().max(200.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                vec2(left_w, col_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("process_left_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            show_layer_inspector_panel(
                                ui,
                                *active_layer,
                                target_part,
                                target_contour,
                                state,
                                tech_form,
                                actions,
                                false,
                            );
                        });
                },
            );
            ui.separator();
            ui.allocate_ui_with_layout(
                vec2(right_w, col_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("process_right_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            show_lead_preview_card(
                                ui,
                                *active_layer,
                                preview_t,
                                lead_diagram,
                                len_mul,
                                len_unit,
                                &tokens,
                                actions,
                            );
                            ui.add_space(8.0);
                            show_cost_card(ui, &cost_summary);
                            ui.add_space(8.0);
                            show_cutting_strategy_panel(ui, &mut state.strategy, doc, actions);
                        });
                },
            );
        });
    } else {
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut state.drawing_narrow_tab, 0, "Parameters");
            ui.selectable_value(&mut state.drawing_narrow_tab, 1, "Cost Card");
            ui.selectable_value(&mut state.drawing_narrow_tab, 2, "Cutting Strategy");
        });
        ui.separator();
        match state.drawing_narrow_tab {
            1 => show_cost_card(ui, &cost_summary),
            2 => show_cutting_strategy_panel(ui, &mut state.strategy, doc, actions),
            _ => show_layer_inspector_panel(
                ui,
                *active_layer,
                target_part,
                target_contour,
                state,
                tech_form,
                actions,
                true,
            ),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn show_lead_preview_card(
    ui: &mut egui::Ui,
    active_layer: i32,
    preview_t: &mut f32,
    lead_diagram: &mut LeadDiagram,
    len_mul: f64,
    len_unit: &str,
    tokens: &ThemeTokens,
    actions: &mut Vec<ProcessUiAction>,
) {
    let lead_kinds = ["None", "Line", "Arc", "Line+Arc"];
    egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .stroke(egui::Stroke::new(1.0, tokens.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("Lead-in / Kerf Preview");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("Apply to Layer")
                        .on_hover_text(format!(
                            "Apply lead-in & lead-out settings to all parts on L{active_layer}"
                        ))
                        .clicked()
                    {
                        let lin = LeadParams {
                            kind: lead_diagram.kind,
                            angle_deg: lead_diagram.angle_deg,
                            length: lead_diagram.length_mm,
                            radius: lead_diagram.radius_mm.max(0.05),
                            at_corner: false,
                        };
                        let lout = LeadParams {
                            kind: lead_diagram.lead_out_kind,
                            angle_deg: lead_diagram.lead_out_angle_deg,
                            length: lead_diagram.lead_out_length_mm,
                            radius: lead_diagram.lead_out_radius_mm.max(0.05),
                            at_corner: false,
                        };
                        actions.push(ProcessUiAction::ApplyLeadsToLayer {
                            layer: active_layer.clamp(0, (N_LAYERS - 1) as i32) as u8,
                            lead_in: lin,
                            lead_out: lout,
                        });
                    }
                });
            });
            ui.add_space(4.0);
            lead_diagram.show(ui);
            ui.add_space(4.0);

            egui::Grid::new("process_lead_controls_grid")
                .num_columns(2)
                .spacing(vec2(10.0, 4.0))
                .show(ui, |ui| {
                    // Lead-in Type
                    ui.label("Lead-in type");
                    let cur_in = (lead_diagram.kind.max(0) as usize).min(3);
                    let in_cb = egui::ComboBox::from_id_salt("proc_lead_in_type")
                        .selected_text(lead_kinds[cur_in])
                        .width(110.0)
                        .show_ui(ui, |ui| {
                            for (idx, name) in lead_kinds.iter().enumerate() {
                                if ui.selectable_label(cur_in == idx, *name).clicked() {
                                    let prev = lead_diagram.kind;
                                    lead_diagram.kind = idx as i32;
                                    if prev == 0 && idx != 0 && lead_diagram.length_mm <= 0.0 {
                                        lead_diagram.length_mm = 3.0;
                                        lead_diagram.angle_deg = 90.0;
                                        lead_diagram.radius_mm = 1.5;
                                    } else if idx == 2 && lead_diagram.angle_deg > 0.1 {
                                        let th = (lead_diagram.angle_deg.to_radians() * 0.5).tan();
                                        if th > 1e-4 {
                                            lead_diagram.radius_mm =
                                                (lead_diagram.length_mm / th).max(0.05);
                                        }
                                    }
                                }
                            }
                        });
                    in_cb
                        .response
                        .widget_info(|| WidgetInfo::labeled(Role::ComboBox, true, "Lead-in type"));
                    ui.end_row();

                    // Lead-out Type
                    ui.label("Lead-out type");
                    let cur_out = (lead_diagram.lead_out_kind.max(0) as usize).min(3);
                    let out_cb = egui::ComboBox::from_id_salt("proc_lead_out_type")
                        .selected_text(lead_kinds[cur_out])
                        .width(110.0)
                        .show_ui(ui, |ui| {
                            for (idx, name) in lead_kinds.iter().enumerate() {
                                if ui.selectable_label(cur_out == idx, *name).clicked() {
                                    let prev = lead_diagram.lead_out_kind;
                                    lead_diagram.lead_out_kind = idx as i32;
                                    if prev == 0
                                        && idx != 0
                                        && lead_diagram.lead_out_length_mm <= 0.0
                                    {
                                        lead_diagram.lead_out_length_mm = 3.0;
                                        lead_diagram.lead_out_angle_deg = 90.0;
                                        lead_diagram.lead_out_radius_mm = 1.5;
                                    }
                                }
                            }
                        });
                    out_cb
                        .response
                        .widget_info(|| WidgetInfo::labeled(Role::ComboBox, true, "Lead-out type"));
                    ui.end_row();
                });

            ui.add_space(4.0);
            // Length
            let mut disp_lead = lead_diagram.length_mm * len_mul;
            if ui
                .add(
                    egui::Slider::new(&mut disp_lead, (0.0 * len_mul)..=(10.0 * len_mul))
                        .text(format!("Length ({len_unit})")),
                )
                .changed()
            {
                lead_diagram.length_mm = disp_lead / len_mul;
                if lead_diagram.kind == 2 && lead_diagram.angle_deg > 0.1 {
                    let th = (lead_diagram.angle_deg.to_radians() * 0.5).tan();
                    if th > 1e-4 {
                        lead_diagram.radius_mm = (lead_diagram.length_mm / th).max(0.05);
                    }
                }
            }

            // Angle 0..=180
            if ui
                .add(egui::Slider::new(&mut lead_diagram.angle_deg, 0.0..=180.0).text("Angle (°)"))
                .changed()
                && lead_diagram.kind == 2
                && lead_diagram.angle_deg > 0.1
            {
                let th = (lead_diagram.angle_deg.to_radians() * 0.5).tan();
                if th > 1e-4 {
                    lead_diagram.radius_mm = (lead_diagram.length_mm / th).max(0.05);
                }
            }

            // Radius for Arc / Line+Arc
            if lead_diagram.kind == 2 || lead_diagram.kind == 3 {
                let mut disp_r = lead_diagram.radius_mm * len_mul;
                if ui
                    .add(
                        egui::Slider::new(&mut disp_r, (0.1 * len_mul)..=(10.0 * len_mul))
                            .text(format!("Radius ({len_unit})")),
                    )
                    .changed()
                {
                    let r_mm = (disp_r / len_mul).max(0.05);
                    lead_diagram.radius_mm = r_mm;
                    if lead_diagram.kind == 2 && lead_diagram.angle_deg > 0.1 {
                        let th = (lead_diagram.angle_deg.to_radians() * 0.5).tan();
                        lead_diagram.length_mm = (r_mm * th).max(0.05);
                    }
                }
            }

            ui.add(egui::Slider::new(preview_t, 0.0..=1.0).text("Path %"));
        });
}

#[allow(clippy::too_many_arguments)]
fn show_layer_inspector_panel(
    ui: &mut egui::Ui,
    active_layer: i32,
    target_part: Option<usize>,
    target_contour: Option<usize>,
    state: &mut ProcessUiState,
    tech_form: &mut TechForm,
    actions: &mut Vec<ProcessUiAction>,
    with_scroll: bool,
) {
    ui.horizontal_wrapped(|ui| {
        ui.heading(format!("Layer Inspector (L{active_layer})"));
        ui.add_space(4.0);
        ui.label(
            RichText::new("?")
                .small()
                .strong()
                .weak(),
        )
        .on_hover_text("Inheritance order: Recipe -> Layer -> Part -> Contour (later scopes override earlier ones).");
    });

    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Scope:").small().weak());
        show_source_tag_badge(ui, ValueSourceTag::Recipe);
        ui.selectable_value(&mut state.override_scope, OverrideScope::Layer, "Layer");
        ui.add_enabled_ui(target_part.is_some(), |ui| {
            ui.selectable_value(&mut state.override_scope, OverrideScope::Part, "Part");
        });
        ui.add_enabled_ui(target_part.is_some(), |ui| {
            ui.selectable_value(&mut state.override_scope, OverrideScope::Contour, "Contour");
        });
        if ui.small_button("Clear all overrides").clicked() {
            actions.push(ProcessUiAction::ResetAllOverrides {
                scope: state.override_scope,
                layer: active_layer,
                part_index: target_part,
                contour_index: target_contour,
            });
        }
    });

    let events = if with_scroll {
        tech_form.show_interactive(ui, false)
    } else {
        tech_form.show_interactive_unscrolled(ui, false)
    };
    for evt in events {
        match evt {
            TechFormEvent::ValueChanged { key, value } => {
                actions.push(ProcessUiAction::SetParamOverride {
                    scope: state.override_scope,
                    layer: active_layer,
                    part_index: target_part,
                    contour_index: target_contour,
                    key,
                    value,
                });
            }
            TechFormEvent::ResetKey { key } => {
                let reset_scope = tech_form
                    .entry(&key)
                    .map(|e| match e.origin {
                        ValueSourceTag::Contour => OverrideScope::Contour,
                        ValueSourceTag::Part => OverrideScope::Part,
                        _ => OverrideScope::Layer,
                    })
                    .unwrap_or(state.override_scope);
                actions.push(ProcessUiAction::ResetParamOverride {
                    scope: reset_scope,
                    layer: active_layer,
                    part_index: target_part,
                    contour_index: target_contour,
                    key,
                });
            }
        }
    }
}

fn format_cost_row_value(value: f64, unit: &str, key: &str) -> String {
    if key == "count.pierces" {
        return format!("{:.0}", value.max(0.0));
    }
    if unit == "USD" {
        return format!("${value:.2}");
    }
    if matches!(unit, "EUR" | "GBP" | "CNY" | "JPY") {
        return format!("{value:.2} {unit}");
    }
    let formatted = match unit {
        "m" => format!("{value:.2}"),
        "s" | "L/min" | "%" => format!("{value:.1}"),
        "m²" | "m³" | "kWh" => format!("{value:.3}"),
        "kg" => format!("{value:.2}"),
        _ => format!("{value:.2}"),
    };
    if unit.is_empty() {
        formatted
    } else {
        format!("{formatted} {unit}")
    }
}

/// Dynamic 18-row cost breakdown table computed directly from [`compute_document_cost_card`].
pub fn show_cost_card(ui: &mut egui::Ui, summary: &CostCardSummary) {
    let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
    egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .stroke(egui::Stroke::new(1.0, tokens.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.strong("Cost Estimate");
            ui.add_space(4.0);
            egui::Grid::new("cost_card_grid")
                .num_columns(2)
                .striped(true)
                .spacing(vec2(16.0, 3.0))
                .show(ui, |ui| {
                    for row in &summary.rows {
                        ui.label(if row.key == "cost.total" {
                            RichText::new(&row.label).strong()
                        } else {
                            RichText::new(&row.label).small()
                        });
                        let val_text = format_cost_row_value(row.value, &row.unit, &row.key);
                        let txt = if row.key == "cost.total" {
                            RichText::new(val_text).monospace().strong()
                        } else {
                            RichText::new(val_text).monospace().small()
                        };
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(txt);
                        });
                        ui.end_row();
                    }
                });
        });
}

/// Interactive Cutting Strategy panel wired to `cam.lead_check`, `cam.lead_fix`,
/// `cam.lead_place`, `cam.tip_check`, and `cam.tip_fix`.
pub fn show_cutting_strategy_panel(
    ui: &mut egui::Ui,
    state: &mut CuttingStrategyState,
    doc: &Document,
    actions: &mut Vec<ProcessUiAction>,
) {
    let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
    let len_unit = ui
        .ctx()
        .data(|d| d.get_temp::<String>(egui::Id::unique("rslaser_live_length_unit")))
        .unwrap_or_else(|| "mm".to_string());
    let len_is_in = len_unit.eq_ignore_ascii_case("in");
    let len_mul = if len_is_in { 1.0 / 25.4 } else { 1.0 };
    let len_suffix = if len_is_in { " in" } else { " mm" };
    ui.heading("Cutting Strategy");
    egui::Grid::new("cutting_strategy_opts")
        .num_columns(2)
        .spacing(vec2(8.0, 3.0))
        .show(ui, |ui| {
            ui.label("Lead clearance");
            let mut disp_lc = state.lead_clearance_mm * len_mul;
            if ui
                .add(
                    egui::DragValue::new(&mut disp_lc)
                        .range(0.0..=(50.0 * len_mul))
                        .suffix(len_suffix),
                )
                .changed()
            {
                state.lead_clearance_mm = disp_lc / len_mul;
            }
            ui.end_row();

            ui.label("Edge clearance");
            let mut disp_ec = state.edge_clearance_mm * len_mul;
            if ui
                .add(
                    egui::DragValue::new(&mut disp_ec)
                        .range(0.0..=(50.0 * len_mul))
                        .suffix(len_suffix),
                )
                .changed()
            {
                state.edge_clearance_mm = disp_ec / len_mul;
            }
            ui.end_row();

            ui.label("Lead placement");
            let lp_cb = egui::ComboBox::from_id_salt("strat_lead_prefer")
                .selected_text(&state.prefer_mode)
                .show_ui(ui, |ui| {
                    for mode in ["auto", "corner", "straight", "keep"] {
                        ui.selectable_value(&mut state.prefer_mode, mode.to_string(), mode);
                    }
                });
            lp_cb.response.widget_info(|| {
                WidgetInfo::labeled(Role::ComboBox, true, "Lead placement preference")
            });
            ui.end_row();

            ui.label("Slat pitch");
            let mut disp_sp = state.slat_pitch_mm * len_mul;
            if ui
                .add(
                    egui::DragValue::new(&mut disp_sp)
                        .range((10.0 * len_mul)..=(300.0 * len_mul))
                        .suffix(len_suffix),
                )
                .changed()
            {
                state.slat_pitch_mm = disp_sp / len_mul;
            }
            ui.end_row();

            ui.label("Tipping strategy");
            let tip_lbl = match state.tip_strategy {
                TipStrategy::Joint => "Joint",
                TipStrategy::Last => "Cut last",
                TipStrategy::Avoid => "Avoid",
            };
            let tip_cb = egui::ComboBox::from_id_salt("strat_tip_mode")
                .selected_text(tip_lbl)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut state.tip_strategy, TipStrategy::Joint, "Joint");
                    ui.selectable_value(&mut state.tip_strategy, TipStrategy::Last, "Cut last");
                    ui.selectable_value(&mut state.tip_strategy, TipStrategy::Avoid, "Avoid");
                });
            tip_cb
                .response
                .widget_info(|| WidgetInfo::labeled(Role::ComboBox, true, "Tipping strategy"));
            ui.end_row();
        });

    ui.checkbox(&mut state.mitigate_slugs, "Mitigate interior slugs");

    ui.horizontal_wrapped(|ui| {
        if ui.button("Check Leads").clicked() {
            state.run_lead_check(doc);
            actions.push(ProcessUiAction::RunStrategyCommand(
                "cam.lead_check".to_string(),
            ));
        }
        if ui.button("Auto-Fix Leads").clicked() {
            actions.push(ProcessUiAction::RunStrategyCommand(
                "cam.lead_fix".to_string(),
            ));
        }
        if ui.button("Auto-Place Leads").clicked() {
            actions.push(ProcessUiAction::RunStrategyCommand(
                "cam.lead_place".to_string(),
            ));
        }
        if ui.button("Check Tipping").clicked() {
            state.run_tip_check(doc);
            actions.push(ProcessUiAction::RunStrategyCommand(
                "cam.tip_check".to_string(),
            ));
        }
        if ui.button("Mitigate Tipping").clicked() {
            actions.push(ProcessUiAction::RunStrategyCommand(
                "cam.tip_fix".to_string(),
            ));
        }
    });

    if !state.last_summary.is_empty() {
        ui.label(RichText::new(&state.last_summary).small().strong());
    }
    if !state.lead_issues.is_empty() || !state.tip_pieces.is_empty() {
        egui::ScrollArea::vertical()
            .id_salt("strategy_findings_scroll")
            .max_height(120.0)
            .show(ui, |ui| {
                for iss in &state.lead_issues {
                    ui.label(
                        RichText::new(format!("• {}", iss.message()))
                            .small()
                            .color(tokens.warning),
                    );
                }
                for tp in &state.tip_pieces {
                    ui.label(
                        RichText::new(format!("• {}", tp.message()))
                            .small()
                            .color(tokens.danger),
                    );
                }
            });
    }
}

fn generate_recipe_id(store: &TechnologyStore, mat: &str, thk: f64) -> String {
    let slug: String = mat
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let base = format!(
        "{}_{}",
        slug.trim_matches('_'),
        format!("{thk:.1}").replace('.', "p")
    );
    if store.get(&base).ok().flatten().is_none() {
        return base;
    }
    for i in 2..1000 {
        let cand = format!("{base}_{i}");
        if store.get(&cand).ok().flatten().is_none() {
            return cand;
        }
    }
    format!("{base}_{}", std::process::id())
}

fn show_process_library_tab(
    ui: &mut egui::Ui,
    active_layer: i32,
    state: &mut ProcessUiState,
    store: &mut TechnologyStore,
    actions: &mut Vec<ProcessUiAction>,
) {
    state.library_form.set_units(state.units.clone());
    let active_recipes = store.list().unwrap_or_default();
    let deleted_recipes = store.list_deleted().unwrap_or_default();

    // Ensure a valid recipe is selected and loaded into editor
    if let Some(sel) = state.selected_library_id.clone() {
        if let Some(r) = active_recipes.iter().find(|r| r.id == sel) {
            if state.loaded_library_id.as_deref() != Some(sel.as_str())
                || state.loaded_library_ver != r.version
            {
                state.load_recipe_into_editor(store, &sel);
            }
        } else if let Some(first) = active_recipes.first() {
            let fid = first.id.clone();
            state.load_recipe_into_editor(store, &fid);
        } else {
            state.selected_library_id = None;
            state.loaded_library_id = None;
        }
    } else if let Some(first) = active_recipes.first() {
        let fid = first.id.clone();
        state.load_recipe_into_editor(store, &fid);
    }

    // CRUD & I/O Toolbar
    ui.horizontal_wrapped(|ui| {
        if ui.button("New").clicked() {
            let key = TechnologyKey {
                material: "New Material".to_string(),
                thickness_mm: 2.0,
                gas: "N2".to_string(),
                nozzle: "1.5 single".to_string(),
                power_w: state.default_power_w.max(1),
            };
            let id = generate_recipe_id(store, &key.material, key.thickness_mm);
            let mut params = IndexMap::new();
            params.insert("GP.CutSpeed".to_string(), json!(50.0));
            params.insert("GP.CutPower".to_string(), json!(100));
            params.insert("GP.CutPeakCurrent".to_string(), json!(100));
            params.insert("GP.CutFreq".to_string(), json!(5000));
            params.insert("GP.CutGasType".to_string(), json!(2));
            params.insert("GP.CutAirPressure".to_string(), json!(10.0));
            params.insert("GP.CutHeight".to_string(), json!(0.8));
            params.insert("GP.ManuType".to_string(), json!(2));
            let tech = Technology {
                id: id.clone(),
                version: 1,
                key,
                params,
                craft_defaults: IndexMap::new(),
                note: String::new(),
                is_example: false,
                verified: false,
                author: "operator".to_string(),
                timestamp_s: 0.0,
            };
            match store.save(&tech, false) {
                Ok(_) => {
                    state.load_recipe_into_editor(store, &id);
                    state.library_status = format!("Created recipe '{id}'.");
                    actions.push(ProcessUiAction::LibraryChanged);
                }
                Err(e) => state.library_status = format!("Create failed: {e}"),
            }
        }

        let has_sel = state.selected_library_id.is_some();
        if ui
            .add_enabled(has_sel, egui::Button::new("Duplicate"))
            .on_disabled_hover_text("Select a recipe first")
            .clicked()
            && let Some(id) = state.selected_library_id.clone()
            && let Ok(Some(mut orig)) = store.get(&id)
        {
            orig.key.nozzle = format!("{} copy", orig.key.nozzle);
            let new_id = generate_recipe_id(store, &orig.key.material, orig.key.thickness_mm);
            orig.id = new_id.clone();
            orig.is_example = false;
            orig.author = "operator".to_string();
            match store.save(&orig, false) {
                Ok(_) => {
                    state.load_recipe_into_editor(store, &new_id);
                    state.library_status = format!("Duplicated to '{new_id}'.");
                    actions.push(ProcessUiAction::LibraryChanged);
                }
                Err(e) => state.library_status = format!("Duplicate failed: {e}"),
            }
        }

        if ui
            .add_enabled(has_sel, egui::Button::new("Save"))
            .on_disabled_hover_text("Select a recipe first")
            .clicked()
            && let Some(id) = state.selected_library_id.clone()
            && let Ok(Some(mut tech)) = store.get(&id)
        {
            tech.key = state.key_draft.to_key();
            tech.params = state.library_form.to_json_map();
            tech.note = state.key_draft.note.clone();
            tech.verified = state.key_draft.verified;
            tech.is_example = false;
            tech.author = "operator".to_string();
            match store.save(&tech, false) {
                Ok(v) => {
                    let dens = (state.key_draft.density_g_cm3 > 0.0)
                        .then_some(state.key_draft.density_g_cm3);
                    let flow = (state.key_draft.gas_flow_l_min > 0.0)
                        .then_some(state.key_draft.gas_flow_l_min);
                    let _ = store.set_metadata(&id, None, dens, flow);
                    state.load_recipe_into_editor(store, &id);
                    state.library_status = format!("Saved '{id}' (v{v}).");
                    actions.push(ProcessUiAction::LibraryChanged);
                }
                Err(e) => state.library_status = format!("Save failed: {e}"),
            }
        }

        if ui
            .add_enabled(has_sel, egui::Button::new("Rename"))
            .on_disabled_hover_text("Select a recipe first")
            .clicked()
            && let Some(id) = state.selected_library_id.clone()
        {
            let k = state.key_draft.to_key();
            match store.rename_recipe(
                &id,
                &k.material,
                k.thickness_mm,
                &k.gas,
                &k.nozzle,
                k.power_w,
            ) {
                Ok(updated) => {
                    state.load_recipe_into_editor(store, &updated.id);
                    state.library_status =
                        format!("Renamed '{id}' (ID kept intact, v{}).", updated.version);
                    actions.push(ProcessUiAction::LibraryChanged);
                }
                Err(e) => state.library_status = format!("Rename failed: {e}"),
            }
        }

        if ui
            .add_enabled(has_sel, egui::Button::new("Delete"))
            .on_disabled_hover_text("Select a recipe first")
            .clicked()
            && let Some(id) = state.selected_library_id.clone()
        {
            match store.delete_soft(&id) {
                Ok(()) => {
                    state.selected_deleted_id = Some(id.clone());
                    state.selected_library_id = None;
                    state.loaded_library_id = None;
                    state.library_status = format!("Deleted '{id}' (recoverable).");
                    actions.push(ProcessUiAction::LibraryChanged);
                }
                Err(e) => state.library_status = format!("Delete failed: {e}"),
            }
        }

        // Restore Deleted button (uniquely matches query_by_label_contains("Restore"))
        let can_restore = !deleted_recipes.is_empty();
        if ui
            .add_enabled(can_restore, egui::Button::new("Restore Deleted"))
            .on_disabled_hover_text("No deleted recipes to restore")
            .clicked()
        {
            let target_id = state
                .selected_deleted_id
                .clone()
                .filter(|id| deleted_recipes.iter().any(|r| r.id == *id))
                .or_else(|| deleted_recipes.first().map(|r| r.id.clone()));
            if let Some(tid) = target_id {
                match store.restore_deleted(&tid) {
                    Ok(restored) => {
                        state.selected_deleted_id = None;
                        state.load_recipe_into_editor(store, &restored.id);
                        state.library_status = format!("Restored '{}'.", restored.key.material);
                        actions.push(ProcessUiAction::LibraryChanged);
                    }
                    Err(e) => state.library_status = format!("Restore failed: {e}"),
                }
            }
        }

        // Deliberately titled "Deleted (N)" so it never collides with query_by_label_contains("Restore")
        ui.checkbox(
            &mut state.show_deleted,
            format!("Deleted ({})", deleted_recipes.len()),
        );

        ui.separator();
        if ui
            .add_enabled(
                has_sel,
                egui::Button::new(format!("Apply to L{active_layer}")),
            )
            .on_disabled_hover_text("Select a recipe first")
            .clicked()
            && let Some(id) = state.selected_library_id.clone()
        {
            actions.push(ProcessUiAction::AssignRecipeToLayer {
                layer: active_layer,
                recipe_id: id,
            });
        }
        if ui.button("Compare…").clicked() {
            let left = state
                .selected_library_id
                .clone()
                .or_else(|| active_recipes.first().map(|r| r.id.clone()));
            let right = active_recipes
                .iter()
                .find(|r| Some(r.id.as_str()) != left.as_deref())
                .map(|r| r.id.clone())
                .or_else(|| left.clone());
            state.compare_dialog.open_with(left.clone(), right.clone());
            if let (Some(l), Some(r)) = (left, right) {
                actions.push(ProcessUiAction::OpenTechCompare {
                    left_id: l,
                    right_id: r,
                });
            }
        }
        if ui.button("Import JSON").clicked() {
            actions.push(ProcessUiAction::ImportTechJson);
        }
        if ui.button("Export JSON").clicked() {
            actions.push(ProcessUiAction::ExportTechJson);
        }
        if ui.button("Import XML").clicked() {
            actions.push(ProcessUiAction::ImportTechXml);
        }
        if ui.button("Export XML").clicked() {
            actions.push(ProcessUiAction::ExportTechXml);
        }
    });

    if !state.library_status.is_empty() {
        ui.label(RichText::new(&state.library_status).small().weak());
    }
    ui.separator();

    let tree_w = (ui.available_width() * 0.34).clamp(220.0, 380.0);
    ui.horizontal_top(|ui| {
        // Left: 3-level Material -> Thickness -> Gas/Nozzle/Power tree
        ui.vertical(|ui| {
            ui.set_width(tree_w);
            ui.add(
                egui::TextEdit::singleline(&mut state.library_search)
                    .hint_text("Search recipes…")
                    .desired_width(tree_w - 8.0),
            );
            let q = state.library_search.trim().to_ascii_lowercase();

            let tree_max_h = (ui.available_height() - 24.0).max(180.0);
            egui::ScrollArea::vertical()
                .id_salt("tech_lib_tree_scroll")
                .max_height(tree_max_h)
                .show(ui, |ui| {
                    let mut grouped: BTreeMap<String, BTreeMap<String, Vec<&Technology>>> =
                        BTreeMap::new();
                    for r in &active_recipes {
                        let full = format!(
                            "{} {:.2}mm {} {} {}W",
                            r.key.material,
                            r.key.thickness_mm,
                            r.key.gas,
                            r.key.nozzle,
                            r.key.power_w
                        );
                        if !q.is_empty() && !full.to_ascii_lowercase().contains(&q) {
                            continue;
                        }
                        let thk_key = format!("{:.2} mm", r.key.thickness_mm);
                        grouped
                            .entry(r.key.material.clone())
                            .or_default()
                            .entry(thk_key)
                            .or_default()
                            .push(r);
                    }

                    if grouped.is_empty() {
                        ui.label(RichText::new("No matching recipes.").weak());
                    }

                    for (mat, by_thk) in grouped {
                        egui::CollapsingHeader::new(RichText::new(&mat).strong())
                            .id_salt(("lib_mat", &mat))
                            .default_open(true)
                            .show(ui, |ui| {
                                for (thk, items) in by_thk {
                                    egui::CollapsingHeader::new(&thk)
                                        .id_salt(("lib_thk", &mat, &thk))
                                        .default_open(true)
                                        .show(ui, |ui| {
                                            for r in items {
                                                let lbl = format!(
                                                    "{} · {} · {} W · v{}{}",
                                                    r.key.gas,
                                                    r.key.nozzle,
                                                    r.key.power_w,
                                                    r.version,
                                                    if r.is_example { " (ex)" } else { "" }
                                                );
                                                let sel = state.selected_library_id.as_deref()
                                                    == Some(r.id.as_str());
                                                let resp = ui.selectable_label(sel, lbl);
                                                if resp.clicked() {
                                                    let rid = r.id.clone();
                                                    state.load_recipe_into_editor(store, &rid);
                                                }
                                            }
                                        });
                                }
                            });
                    }

                    if state.show_deleted && !deleted_recipes.is_empty() {
                        ui.separator();
                        ui.strong(format!("Deleted ({})", deleted_recipes.len()));
                        for d in &deleted_recipes {
                            let sel = state.selected_deleted_id.as_deref() == Some(d.id.as_str());
                            let lbl = format!(
                                "{} {:.1}mm {} ({})",
                                d.key.material, d.key.thickness_mm, d.key.gas, d.key.nozzle
                            );
                            if ui.selectable_label(sel, lbl).clicked() {
                                state.selected_deleted_id = Some(d.id.clone());
                            }
                        }
                    }
                });
        });

        ui.separator();

        // Right: Editable key header + Values / Changes / History sub-tabs
        ui.vertical(|ui| {
            let cur_tech = state
                .selected_library_id
                .as_deref()
                .and_then(|id| store.get(id).ok().flatten());

            if let Some(ref tech) = cur_tech {
                ui.horizontal_wrapped(|ui| {
                    ui.heading(format!(
                        "{} · {:.2} mm · {} · v{}",
                        tech.key.material, tech.key.thickness_mm, tech.key.gas, tech.version
                    ));
                    if tech.is_example {
                        let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
                        ui.label(
                            RichText::new("EXAMPLE")
                                .small()
                                .strong()
                                .color(tokens.warning),
                        )
                        .on_hover_text(EXAMPLE_NOTE);
                    }
                });

                // Editable Recipe Key Fields (responsive 2-column grid, zero horizontal clipping)
                let key_input_w = (ui.available_width() - 120.0).clamp(110.0, 260.0);
                egui::Grid::new("lib_recipe_key_grid")
                    .num_columns(2)
                    .min_col_width(86.0)
                    .spacing(vec2(10.0, 4.0))
                    .show(ui, |ui| {
                        ui.label("Material");
                        let m = ui.add(
                            egui::TextEdit::singleline(&mut state.key_draft.material)
                                .desired_width(key_input_w),
                        );
                        m.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Material"));
                        ui.end_row();

                        ui.label("Thickness");
                        let th = ui.add(
                            egui::DragValue::new(&mut state.key_draft.thickness_mm)
                                .range(0.05..=100.0)
                                .suffix(" mm"),
                        );
                        th.widget_info(|| {
                            WidgetInfo::labeled(Role::SpinButton, true, "Thickness (mm)")
                        });
                        ui.end_row();

                        ui.label("Gas");
                        let gas_cb = egui::ComboBox::from_id_salt("lib_key_gas")
                            .selected_text(&state.key_draft.gas)
                            .width(key_input_w.min(180.0))
                            .show_ui(ui, |ui| {
                                for g in GAS_NAMES {
                                    ui.selectable_value(&mut state.key_draft.gas, g.to_string(), g);
                                }
                            });
                        gas_cb.response.widget_info(|| {
                            WidgetInfo::labeled(Role::ComboBox, true, "Recipe assist gas")
                        });
                        ui.end_row();

                        ui.label("Nozzle");
                        let nz = ui.add(
                            egui::TextEdit::singleline(&mut state.key_draft.nozzle)
                                .desired_width(key_input_w),
                        );
                        nz.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Nozzle"));
                        ui.end_row();

                        ui.label("Power");
                        let pw = ui.add(
                            egui::DragValue::new(&mut state.key_draft.power_w)
                                .range(1..=60000)
                                .suffix(" W"),
                        );
                        pw.widget_info(|| {
                            WidgetInfo::labeled(Role::SpinButton, true, "Laser power (W)")
                        });
                        ui.end_row();

                        ui.label("Density");
                        let dn = ui.add(
                            egui::DragValue::new(&mut state.key_draft.density_g_cm3)
                                .range(0.0..=30.0)
                                .speed(0.05)
                                .suffix(" g/cm³"),
                        );
                        dn.widget_info(|| {
                            WidgetInfo::labeled(Role::SpinButton, true, "Material density (g/cm3)")
                        });
                        ui.end_row();

                        ui.label("Gas flow");
                        let gf = ui.add(
                            egui::DragValue::new(&mut state.key_draft.gas_flow_l_min)
                                .range(0.0..=5000.0)
                                .suffix(" L/min"),
                        );
                        gf.widget_info(|| {
                            WidgetInfo::labeled(Role::SpinButton, true, "Assist gas flow (L/min)")
                        });
                        ui.end_row();

                        ui.label("Status");
                        ui.checkbox(&mut state.key_draft.verified, "Verified");
                        ui.end_row();
                    });

                ui.horizontal(|ui| {
                    ui.label("Note");
                    let note_r = ui.add(
                        egui::TextEdit::singleline(&mut state.key_draft.note)
                            .desired_width((ui.available_width() - 48.0).max(120.0)),
                    );
                    note_r
                        .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Recipe note"));
                });
                ui.separator();

                // Detail sub-tabs: Values | Changes | History
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut state.library_detail_tab, 0, "Values");
                    ui.selectable_value(&mut state.library_detail_tab, 1, "Changes");
                    ui.selectable_value(&mut state.library_detail_tab, 2, "History");
                });
                ui.separator();

                match state.library_detail_tab {
                    1 => {
                        let prev_diff = store.diff_against_previous(&tech.id).ok();
                        let fact_diff = store.diff_factory(&tech.id).ok();
                        show_diff_section(ui, "Changes vs previous version", prev_diff.as_ref());
                        ui.separator();
                        show_diff_section(ui, "Changes vs factory version", fact_diff.as_ref());
                    }
                    2 => {
                        let versions: Vec<TechnologyVersion> =
                            store.list_versions(&tech.id).unwrap_or_default();
                        if versions.is_empty() {
                            ui.label(RichText::new("No version history.").weak());
                        } else {
                            let mut revert_to = None;
                            egui::Grid::new("lib_history_grid")
                                .striped(true)
                                .num_columns(4)
                                .spacing(vec2(12.0, 4.0))
                                .show(ui, |ui| {
                                    ui.strong("Version");
                                    ui.strong("Author");
                                    ui.strong("Note");
                                    ui.strong("");
                                    ui.end_row();
                                    for v in &versions {
                                        ui.label(
                                            RichText::new(format!("v{}", v.version)).monospace(),
                                        );
                                        ui.label(&v.author);
                                        ui.label(RichText::new(&v.note).small());
                                        if v.version != tech.version {
                                            if ui.small_button("Revert").clicked() {
                                                revert_to = Some(v.version);
                                            }
                                        } else {
                                            ui.label(RichText::new("current").small().weak());
                                        }
                                        ui.end_row();
                                    }
                                });
                            if let Some(target_ver) = revert_to {
                                match store.revert_to_version(&tech.id, target_ver) {
                                    Ok(reverted) => {
                                        state.load_recipe_into_editor(store, &reverted.id);
                                        state.library_status = format!(
                                            "Reverted '{}' to v{target_ver} (now v{}).",
                                            reverted.id, reverted.version
                                        );
                                        actions.push(ProcessUiAction::LibraryChanged);
                                    }
                                    Err(e) => {
                                        state.library_status = format!("Revert failed: {e}");
                                    }
                                }
                            }
                        }
                    }
                    _ => {
                        state.library_form.show(ui);
                    }
                }
            } else {
                ui.label(RichText::new("Select a recipe from the library or click New.").weak());
            }
        });
    });
}

fn show_diff_section(ui: &mut egui::Ui, title: &str, diff: Option<&TechnologyDiff>) {
    ui.strong(title);
    let Some(d) = diff else {
        ui.label(RichText::new("No baseline available.").weak());
        return;
    };
    if d.changed.is_empty() {
        ui.label(RichText::new("0 modified parameters").small().weak());
        return;
    }
    egui::Grid::new(("lib_diff_grid", title))
        .striped(true)
        .num_columns(3)
        .spacing(vec2(12.0, 3.0))
        .show(ui, |ui| {
            ui.strong("Key");
            ui.strong("Previous");
            ui.strong("Current");
            ui.end_row();
            for item in &d.changed {
                let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
                ui.label(RichText::new(&item.key).monospace().small());
                ui.label(
                    RichText::new(fmt_json_compact(&item.baseline))
                        .monospace()
                        .small(),
                );
                ui.label(
                    RichText::new(fmt_json_compact(&item.current))
                        .monospace()
                        .small()
                        .color(tokens.warning),
                );
                ui.end_row();
            }
        });
}

fn fmt_json_compact(v: &Value) -> String {
    match v {
        Value::Null => "—".to_string(),
        Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}
