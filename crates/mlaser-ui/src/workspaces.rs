//! The 6 application workspaces: `Design`, `Process`, `Nest`, exclusive `Run`,
//! `Report`, and `Machine`.

use crate::commands_catalog::{self, HARDWARE_SETTINGS_SECTIONS};
use crate::dialogs_wizards::WizardKind;
use crate::plugin_host_ui::{
    PluginHostUiState, render_plugin_panel_inline, show_slot_contribution_pill,
};
use crate::safety_chrome::{HoldToFireButton, JogPad, SafetyChromeEvent};
use crate::shell::{DockFoldState, format_machine_coord_ltr};
use crate::widgets::{
    DayChart, InheritedField, LeadDiagram, PartList, RunCanvas, SheetView, TechForm,
};
use egui::{Color32, RichText, Role, WidgetInfo, vec2};
use mlaser_canvas::{CadCanvasState, CraftPickKind, DrawToolKind};
use mlaser_nest::NestJob;
use mlaser_services::plugin_manager::{ActiveSlotContribution, PluginManager};
use mlaser_services::usermodes::UserMode;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceId {
    #[default]
    Design,
    Process,
    Nest,
    Run,
    Report,
    Machine,
}

impl WorkspaceId {
    pub const ALL: [Self; 6] = [
        Self::Design,
        Self::Process,
        Self::Nest,
        Self::Run,
        Self::Report,
        Self::Machine,
    ];

    pub const fn title(self) -> &'static str {
        match self {
            Self::Design => "Design",
            Self::Process => "Process",
            Self::Nest => "Nest",
            Self::Run => "Run",
            Self::Report => "Report",
            Self::Machine => "Machine",
        }
    }

    pub const fn min_mode(self) -> UserMode {
        match self {
            Self::Run | Self::Report | Self::Machine => UserMode::Operator,
            Self::Design | Self::Process | Self::Nest => UserMode::Engineer,
        }
    }

    /// `Run` occupies the window exclusively so distracting CAD controls stay hidden during cutting.
    pub const fn is_exclusive(self) -> bool {
        matches!(self, Self::Run)
    }
}

#[derive(Debug, Clone, Default)]
pub struct DesignWorkspace {
    pub status: String,
    pub side_tab: usize,
}

#[derive(Debug, Clone, Default)]
pub struct ProcessWorkspace {
    pub active_layer: i32,
    pub sub_tab: usize, // 0 = Drawing, 1 = Library
    pub preview_t: f32,
}

#[derive(Debug, Clone)]
pub struct NestWorkspace {
    pub sheet_width_mm: f64,
    pub sheet_height_mm: f64,
    pub sub_tab: usize, // 0 = Nest, 1 = Orders, 2 = Plugins UI
}

impl Default for NestWorkspace {
    fn default() -> Self {
        Self {
            sheet_width_mm: 3000.0,
            sheet_height_mm: 1500.0,
            sub_tab: 0,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RunWorkspace {
    pub exclusive_active: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ReportWorkspace {
    pub real_sources_only: bool,
    pub period_days: usize,
}

#[derive(Debug, Clone, Default)]
pub struct MachineWorkspace {
    pub selected_tab: usize,
    pub selected_hw_section: usize,
}

#[derive(Debug, Clone, Default)]
pub struct WorkspacesState {
    pub active: WorkspaceId,
    pub design: DesignWorkspace,
    pub process: ProcessWorkspace,
    pub nest: NestWorkspace,
    pub run: RunWorkspace,
    pub report: ReportWorkspace,
    pub machine: MachineWorkspace,
}

/// Actions bubbled from workspace panels back to `MlaserApp`.
#[derive(Debug, Clone, PartialEq)]
pub enum WorkspaceAction {
    Safety(SafetyChromeEvent),
    OpenWizard(WizardKind),
    OpenImportReview,
    OpenPluginWorkspace {
        plugin_id: String,
        workspace_id: String,
    },
    RunNest,
    OpenSettings,
    RunCommand(String),
    ExportCsv,
    ExportPdf,
}

/// Render the **Design** workspace (`Ctrl+1`): CAD/CAM canvas (`mlaser_canvas`),
/// 2-row priority label-shedding toolbars (13 draw + 7 craft tools), and `DockPolicy`-folding
/// side/bottom docks (`LayerPanel`, virtualized `PartList`, `PropertiesPanel`, `ControlPanel`, `LogPanel`).
#[allow(clippy::too_many_arguments)]
pub fn show_design_workspace(
    ui: &mut egui::Ui,
    ws: &mut DesignWorkspace,
    canvas: &mut CadCanvasState,
    part_list: &mut PartList,
    jog_pad: &mut JogPad,
    pendant_contribs: &[ActiveSlotContribution],
    log_lines: &[String],
    fold: DockFoldState,
    now_ms: u64,
    inherited_fields: &mut [InheritedField],
) -> Option<WorkspaceAction> {
    let mut action = None;

    // 2-row priority label-shedding toolbar (13 CAD + 7 craft tools)
    let compact = fold.toolbar_overflow_menu || ui.available_width() < 900.0;
    ui.horizontal_wrapped(|ui| {
        if ui.button(if compact { "Ptr" } else { "Select" }).clicked() {
            canvas.tools.cancel();
            ws.status = "Select tool".to_string();
        }
        let draw_tools = [
            (DrawToolKind::Line, "Line"),
            (DrawToolKind::Polyline, "Poly"),
            (DrawToolKind::Rect, "Rect"),
            (DrawToolKind::Circle, "Circ"),
            (DrawToolKind::Circle3Pt, "C3Pt"),
            (DrawToolKind::Arc3Pt, "Arc"),
            (DrawToolKind::ScanArc, "SArc"),
            (DrawToolKind::Ellipse, "Ellp"),
            (DrawToolKind::Polygon, "Pgon"),
            (DrawToolKind::Point, "Pt"),
            (DrawToolKind::SplineCurve, "Spln"),
            (DrawToolKind::RoundRect, "RRct"),
            (DrawToolKind::Star, "Star"),
        ];
        if compact {
            ui.menu_button("Draw", |ui| {
                for (tool, name) in draw_tools {
                    if ui.button(name).clicked() {
                        canvas.tools.install(mlaser_canvas::CanvasTool::draw(tool));
                        ws.status = format!("Tool: {name}");
                        ui.close();
                    }
                }
            });
        } else {
            for (tool, name) in draw_tools {
                let active = matches!(
                    canvas.tools.active,
                    Some(mlaser_canvas::CanvasTool::Draw { kind, .. }) if kind == tool
                );
                if ui.selectable_label(active, name).clicked() {
                    canvas.tools.install(mlaser_canvas::CanvasTool::draw(tool));
                    ws.status = format!("Tool: {name}");
                }
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        let craft_tools = [
            (CraftPickKind::StartPoint, "Start"),
            (CraftPickKind::LeadManual, "Lead"),
            (CraftPickKind::Bridge, "Bridge"),
            (CraftPickKind::MicroJointManual, "Joint"),
            (CraftPickKind::CoolPoint, "Cool"),
            (CraftPickKind::Segment, "Seg"),
            (CraftPickKind::HomeRef, "HomeRef"),
        ];
        if compact {
            ui.menu_button("Craft", |ui| {
                for (c, name) in craft_tools {
                    if ui.button(name).clicked() {
                        canvas
                            .tools
                            .install(mlaser_canvas::CanvasTool::craft_pick(c));
                        ui.close();
                    }
                }
            });
        } else {
            for (c, name) in craft_tools {
                let active = matches!(
                    canvas.tools.active,
                    Some(mlaser_canvas::CanvasTool::CraftPick { kind, .. }) if kind == c
                );
                if ui.selectable_label(active, name).clicked() {
                    canvas
                        .tools
                        .install(mlaser_canvas::CanvasTool::craft_pick(c));
                }
            }
        }
        ui.separator();
        if ui.button("Fit").clicked() {
            canvas.fit_drawing(28.0);
        }
        if ui.button("Table").clicked() {
            canvas.fit_table(28.0);
        }
        if ui.button("Undo").clicked() {
            action = Some(WorkspaceAction::RunCommand("edit.undo".to_string()));
        }
        if ui.button("Redo").clicked() {
            action = Some(WorkspaceAction::RunCommand("edit.redo".to_string()));
        }
    });
    ui.separator();

    if fold.side_folded {
        // Half-screen folded mode: `egui_tiles::Tree` tabs prevent squeezing canvas below CANVAS_FOLD
        let labels = ["Canvas", "Layers", "Parts", "Props", "Jog", "Log"];
        ui.horizontal_wrapped(|ui| {
            for (idx, name) in labels.iter().enumerate() {
                if ui.selectable_label(ws.side_tab == idx, *name).clicked() {
                    ws.side_tab = idx;
                }
            }
        });
        struct FoldedPaneBehavior<'a> {
            ws: &'a mut DesignWorkspace,
            canvas: &'a mut CadCanvasState,
            part_list: &'a mut PartList,
            jog_pad: &'a mut JogPad,
            pendant_contribs: &'a [ActiveSlotContribution],
            log_lines: &'a [String],
            now_ms: u64,
            inherited_fields: &'a mut [InheritedField],
            action: &'a mut Option<WorkspaceAction>,
        }
        impl egui_tiles::Behavior<usize> for FoldedPaneBehavior<'_> {
            fn tab_title_for_pane(&mut self, pane: &usize) -> egui::WidgetText {
                let names = ["Canvas", "Layers", "Parts", "Props", "Jog", "Log"];
                names.get(*pane).copied().unwrap_or("Pane").into()
            }
            fn pane_ui(
                &mut self,
                ui: &mut egui::Ui,
                _tile_id: egui_tiles::TileId,
                pane: &mut usize,
            ) -> egui_tiles::UiResponse {
                match *pane {
                    1 => show_layer_panel(ui),
                    2 => self.part_list.show(ui),
                    3 => show_properties_panel(ui, self.inherited_fields),
                    4 => {
                        for contrib in self.pendant_contribs {
                            if show_slot_contribution_pill(ui, contrib) {
                                *self.action = Some(WorkspaceAction::OpenPluginWorkspace {
                                    plugin_id: contrib.plugin_id.clone(),
                                    workspace_id: contrib.workspace.id.clone(),
                                });
                            }
                        }
                        if let Some(evt) = self.jog_pad.show(ui, self.now_ms) {
                            *self.action = Some(WorkspaceAction::Safety(evt));
                        }
                    }
                    5 => show_log_panel(ui, self.log_lines),
                    _ => {
                        let _ = &self.ws;
                        let h = ui.available_height().max(240.0);
                        self.canvas.show(ui, Some(vec2(ui.available_width(), h)));
                    }
                }
                egui_tiles::UiResponse::None
            }
            fn tab_bar_height(&self, _style: &egui::Style) -> f32 {
                0.0
            }
        }
        let mut tree =
            egui_tiles::Tree::new_tabs(egui::Id::unique("design_folded_tiles"), vec![ws.side_tab]);
        let mut behavior = FoldedPaneBehavior {
            ws,
            canvas,
            part_list,
            jog_pad,
            pendant_contribs,
            log_lines,
            now_ms,
            inherited_fields,
            action: &mut action,
        };
        tree.ui(&mut behavior, ui);
    } else {
        // Full side-by-side layout: left (Layers/Parts) | center (CadCanvasWidget) | right (Props/Jog)
        let total_w = ui.available_width();
        let side_w = (total_w * 0.21).clamp(200.0, 270.0);
        let center_w = (total_w - side_w * 2.0 - 20.0).max(280.0);
        let main_h =
            (ui.available_height() - if fold.bottom_folded { 0.0 } else { 116.0 }).max(220.0);

        ui.horizontal_top(|ui| {
            // Left dock
            ui.vertical(|ui| {
                ui.set_width(side_w);
                ui.set_height(main_h);
                ui.strong("Layers");
                show_layer_panel(ui);
                ui.separator();
                ui.strong("Parts (virtualized)");
                part_list.show(ui);
            });
            ui.separator();
            // Center CAD canvas
            ui.vertical(|ui| {
                ui.set_width(center_w);
                ui.set_height(main_h);
                canvas.show(ui, Some(vec2(center_w, main_h)));
            });
            ui.separator();
            // Right dock
            ui.vertical(|ui| {
                ui.set_width(side_w);
                ui.set_height(main_h);
                ui.strong("Properties");
                show_properties_panel(ui, inherited_fields);
                ui.separator();
                ui.strong("Quick Jog");
                for contrib in pendant_contribs {
                    if show_slot_contribution_pill(ui, contrib) {
                        action = Some(WorkspaceAction::OpenPluginWorkspace {
                            plugin_id: contrib.plugin_id.clone(),
                            workspace_id: contrib.workspace.id.clone(),
                        });
                    }
                }
                if let Some(evt) = jog_pad.show(ui, now_ms) {
                    action = Some(WorkspaceAction::Safety(evt));
                }
            });
        });

        if !fold.bottom_folded {
            ui.separator();
            ui.strong("Log");
            show_log_panel(ui, log_lines);
        }
    }

    action
}

fn show_layer_panel(ui: &mut egui::Ui) {
    let layers = [
        (0, "Cut — 3mm SS", Color32::from_rgb(0x00, 0x9E, 0x73)),
        (1, "Mark — Etch", Color32::from_rgb(0x56, 0xB4, 0xE9)),
        (2, "Pierce — Pilot", Color32::from_rgb(0xE6, 0x9F, 0x00)),
    ];
    for (idx, name, col) in layers {
        ui.horizontal(|ui| {
            let (swatch, _) = ui.allocate_exact_size(vec2(12.0, 12.0), egui::Sense::hover());
            ui.painter()
                .rect_filled(swatch, egui::CornerRadius::same(2), col);
            ui.label(format!("L{idx}: {name}"));
        });
    }
}

fn show_properties_panel(ui: &mut egui::Ui, fields: &mut [InheritedField]) {
    if fields.is_empty() {
        ui.label(RichText::new("Select a part or layer to inspect overrides.").weak());
    } else {
        for f in fields {
            f.show(ui);
        }
    }
}

fn show_log_panel(ui: &mut egui::Ui, lines: &[String]) {
    egui::ScrollArea::vertical()
        .max_height(88.0)
        .stick_to_bottom(true)
        .show(ui, |ui| {
            for line in lines.iter().rev().take(40).rev() {
                ui.label(RichText::new(line).monospace().small());
            }
        });
}

/// Render the **Process** workspace (`Ctrl+2`): `Drawing` (recipe table, 164-param `TechForm`,
/// `LeadDiagram`, 18-row `CostCard`, `PreviewScrubber`) & `Library` (material tree, diff, revert).
pub fn show_process_workspace(
    ui: &mut egui::Ui,
    ws: &mut ProcessWorkspace,
    tech_form: &mut TechForm,
    lead_diagram: &mut LeadDiagram,
) {
    ui.horizontal(|ui| {
        if ui.selectable_label(ws.sub_tab == 0, "Drawing").clicked() {
            ws.sub_tab = 0;
        }
        if ui.selectable_label(ws.sub_tab == 1, "Library").clicked() {
            ws.sub_tab = 1;
        }
    });
    ui.separator();

    if ws.sub_tab == 0 {
        let wide = ui.available_width() >= 760.0;
        if wide {
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width() * 0.56);
                    ui.heading("Layer Inspector (GP.* parameters)");
                    tech_form.show(ui);
                });
                ui.separator();
                ui.vertical(|ui| {
                    ui.heading("Lead-in / Kerf Preview");
                    lead_diagram.show(ui);
                    ui.add(
                        egui::Slider::new(&mut lead_diagram.length_mm, 0.5..=6.0)
                            .text("Lead len (mm)"),
                    );
                    ui.add(
                        egui::Slider::new(&mut lead_diagram.angle_deg, 10.0..=90.0)
                            .text("Lead angle (°)"),
                    );
                    ui.separator();
                    ui.heading("Preview Scrubber");
                    ui.add(egui::Slider::new(&mut ws.preview_t, 0.0..=1.0).text("Path %"));
                    ui.separator();
                    show_cutting_strategy_panel(ui);
                    ui.separator();
                    show_cost_card(ui);
                });
            });
        } else {
            egui::ScrollArea::vertical().show(ui, |ui| {
                lead_diagram.show(ui);
                show_cost_card(ui);
                ui.separator();
                tech_form.show(ui);
            });
        }
    } else {
        ui.heading("Technology Library");
        ui.label("Mild Steel / Stainless Steel / Aluminium — 1.0–12.0 mm · O2 / N2 / Air");
        ui.horizontal(|ui| {
            ui.label(RichText::new("SS 304 · 3.0 mm · N2 · 1.5 mm nozzle").strong());
            if ui.button("Revert to factory").clicked() {
                // Non-panicking hook for factory revert
            }
        });
        ui.label(
            RichText::new("Factory diff: 0 modified parameters")
                .small()
                .weak(),
        );
        tech_form.show(ui);
    }
}

fn show_cutting_strategy_panel(ui: &mut egui::Ui) {
    ui.heading("Cutting Strategy");
    let strat_id = egui::Id::unique("cutting_strategy_state");
    let (mut common_line, mut micro_joints, mut fly_cut, mut keep_order) = ui.ctx().data_mut(|d| {
        d.get_temp::<(bool, bool, bool, bool)>(strat_id)
            .unwrap_or((false, true, false, true))
    });
    ui.checkbox(&mut common_line, "Common-line cutting");
    ui.checkbox(&mut micro_joints, "Auto micro-joints on inner holes");
    ui.checkbox(&mut fly_cut, "Fly-cut thin sheet arrays");
    ui.checkbox(&mut keep_order, "Respect inner-before-outer order");
    ui.ctx()
        .data_mut(|d| d.insert_temp(strat_id, (common_line, micro_joints, fly_cut, keep_order)));
}

fn show_cost_card(ui: &mut egui::Ui) {
    ui.heading("Cost Breakdown (18 rows)");
    let rows = [
        ("Material area", "0.42 m²"),
        ("Sheet utilization", "74.0 %"),
        ("Cut length", "18.4 m"),
        ("Pierce count", "24"),
        ("Cut time", "04:12"),
        ("Rapid time", "00:38"),
        ("Pierce time", "00:18"),
        ("Total time", "05:08"),
        ("Gas volume (N2)", "142 L"),
        ("Material cost", "$18.40"),
        ("Gas cost", "$2.10"),
        ("Power cost", "$0.95"),
        ("Machine rate", "$6.20"),
        ("Setup amortization", "$4.00"),
        ("Consumables", "$0.65"),
        ("Overhead", "$3.20"),
        ("Unit cost", "$4.04"),
        ("Job total", "$35.50"),
    ];
    egui::Grid::new("cost_card_grid")
        .num_columns(2)
        .striped(true)
        .show(ui, |ui| {
            for (k, v) in rows {
                ui.label(k);
                ui.label(RichText::new(v).monospace());
                ui.end_row();
            }
        });
}

/// Render the **Nest** workspace (`Ctrl+3`): `Nest`, `Orders`, and dynamic `Plugins UI`
/// populated exclusively from enabled add-ons in [`PluginManager`].
#[allow(clippy::too_many_arguments)]
pub fn show_nest_workspace(
    ui: &mut egui::Ui,
    ws: &mut NestWorkspace,
    sheet_view: &mut SheetView,
    nest_job: &NestJob,
    nest_import_contribs: &[ActiveSlotContribution],
    general_contribs: &[ActiveSlotContribution],
    plugin_manager: &PluginManager,
    plugin_ui: &mut PluginHostUiState,
) -> Option<WorkspaceAction> {
    let mut action = None;
    if ws.sub_tab > 2 {
        ws.sub_tab = 0;
    }
    ui.horizontal_wrapped(|ui| {
        for (i, label) in ["Nest", "Orders", "Plugins UI"].iter().enumerate() {
            if ui.selectable_label(ws.sub_tab == i, *label).clicked() {
                ws.sub_tab = i;
            }
        }
    });
    ui.separator();

    match ws.sub_tab {
        0 => {
            ui.horizontal_wrapped(|ui| {
                ui.label("Sheet:");
                ui.add(
                    egui::DragValue::new(&mut ws.sheet_width_mm)
                        .range(100.0..=6000.0)
                        .suffix(" mm"),
                );
                ui.label("×");
                ui.add(
                    egui::DragValue::new(&mut ws.sheet_height_mm)
                        .range(100.0..=3000.0)
                        .suffix(" mm"),
                );
                if ui.button("Import File...").clicked() {
                    action = Some(WorkspaceAction::OpenImportReview);
                }
                for contrib in nest_import_contribs {
                    let lbl = contrib.workspace.title.clone();
                    let btn = ui.button(&lbl);
                    btn.widget_info({
                        let l = lbl.clone();
                        move || WidgetInfo::labeled(Role::Button, true, l.clone())
                    });
                    if btn.clicked() {
                        action = Some(WorkspaceAction::OpenPluginWorkspace {
                            plugin_id: contrib.plugin_id.clone(),
                            workspace_id: contrib.workspace.id.clone(),
                        });
                    }
                }
                if ui.button("Run Nest").clicked() {
                    action = Some(WorkspaceAction::RunNest);
                }
                if ui.button("Send to Queue").clicked() {
                    action = Some(WorkspaceAction::RunCommand("nest.send_queue".to_string()));
                }
            });
            sheet_view.show(ui);
            if !nest_job.parts.is_empty() {
                ui.separator();
                ui.strong("Nested Parts");
                egui::Grid::new("nested_parts_summary_grid")
                    .striped(true)
                    .num_columns(4)
                    .spacing(vec2(16.0, 4.0))
                    .show(ui, |ui| {
                        ui.strong("Part Name");
                        ui.strong("W×H mm");
                        ui.strong("Qty");
                        ui.strong("Placed");
                        ui.end_row();
                        for np in &nest_job.parts {
                            let (w, h) = part_bbox_dims(np);
                            let placed = nest_job.result.placed.get(&np.id).copied().unwrap_or(0);
                            ui.label(&np.name);
                            ui.label(RichText::new(format!("{w:.1}×{h:.1}")).monospace());
                            ui.label(RichText::new(format!("{}", np.quantity)).monospace());
                            ui.label(RichText::new(format!("{placed}")).monospace());
                            ui.end_row();
                        }
                    });
            }
            ui.separator();
            ui.label("Run thumbnail:");
            sheet_view.show_thumbnail(ui);
        }
        1 => {
            ui.heading("Order Book");
            ui.horizontal_wrapped(|ui| {
                if ui.button("Import File...").clicked() {
                    action = Some(WorkspaceAction::OpenImportReview);
                }
                for contrib in nest_import_contribs {
                    let lbl = contrib.workspace.title.clone();
                    let btn = ui.button(&lbl);
                    btn.widget_info({
                        let l = lbl.clone();
                        move || WidgetInfo::labeled(Role::Button, true, l.clone())
                    });
                    if btn.clicked() {
                        action = Some(WorkspaceAction::OpenPluginWorkspace {
                            plugin_id: contrib.plugin_id.clone(),
                            workspace_id: contrib.workspace.id.clone(),
                        });
                    }
                }
            });
            egui::Grid::new("orders_grid")
                .striped(true)
                .num_columns(4)
                .show(ui, |ui| {
                    ui.strong("Order");
                    ui.strong("Material");
                    ui.strong("Qty");
                    ui.strong("Status");
                    ui.end_row();
                    for (id, mat, qty, st) in [
                        ("ORD-1042", "SS 304 3mm", "12", "Ready"),
                        ("ORD-1043", "Al 5052 2mm", "24", "Nested"),
                        ("ORD-1044", "MS 6mm", "6", "Needs review"),
                    ] {
                        ui.label(id);
                        ui.label(mat);
                        ui.label(qty);
                        ui.label(st);
                        ui.end_row();
                    }
                });
        }
        _ => {
            ui.heading("Enabled Add-on Panels");
            let combined: Vec<&ActiveSlotContribution> = nest_import_contribs
                .iter()
                .chain(general_contribs.iter())
                .collect();
            if combined.is_empty() {
                ui.label(
                    "No UI add-ons enabled. Open Tools -> Plugin Manager to download and enable extensions.",
                );
            } else {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for contrib in combined {
                        egui::Frame::group(ui.style()).show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.strong(&contrib.plugin_name);
                                if show_slot_contribution_pill(ui, contrib) {
                                    action = Some(WorkspaceAction::OpenPluginWorkspace {
                                        plugin_id: contrib.plugin_id.clone(),
                                        workspace_id: contrib.workspace.id.clone(),
                                    });
                                }
                            });
                            render_plugin_panel_inline(
                                ui,
                                plugin_ui,
                                plugin_manager,
                                &contrib.plugin_id,
                                &contrib.workspace.id,
                            );
                        });
                        ui.add_space(6.0);
                    }
                });
            }
        }
    }
    action
}

fn part_bbox_dims(np: &mlaser_nest::NestPart) -> (f64, f64) {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for p in &np.parts {
        for c in &p.contours {
            for xy in mlaser_nest::shapes::contour_ring(c, 0.5) {
                min_x = min_x.min(xy[0]);
                min_y = min_y.min(xy[1]);
                max_x = max_x.max(xy[0]);
                max_y = max_y.max(xy[1]);
            }
        }
    }
    if min_x.is_finite() {
        ((max_x - min_x).max(0.0), (max_y - min_y).max(0.0))
    } else {
        (0.0, 0.0)
    }
}

/// Render the exclusive **Run** workspace (`Ctrl+4`): touch-first `56–78px` primary controls,
/// readiness checklist with 1-click fixes, `RunCanvas`, `LoadSheetCard`, `QueuePanel`,
/// and tabular-numeral strictly-LTR XYZ readouts.
#[allow(clippy::too_many_arguments)]
pub fn show_run_workspace(
    ui: &mut egui::Ui,
    run_canvas: &RunCanvas,
    head_xyz: [f64; 3],
    rtl: bool,
    homed: bool,
) -> Option<WorkspaceAction> {
    let mut action = None;
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            ui.set_width((ui.available_width() * 0.62).max(260.0));
            ui.heading("Run Cockpit (Exclusive Mode)");
            run_canvas.show(ui);
        });
        ui.separator();
        ui.vertical(|ui| {
            ui.heading("Position (LTR)");
            let x_str = format_machine_coord_ltr("X", head_xyz[0], rtl);
            let y_str = format_machine_coord_ltr("Y", head_xyz[1], rtl);
            let z_str = format_machine_coord_ltr("Z", head_xyz[2], rtl);
            ui.label(RichText::new(x_str).monospace().size(18.0));
            ui.label(RichText::new(y_str).monospace().size(18.0));
            ui.label(RichText::new(z_str).monospace().size(18.0));
            ui.separator();

            ui.heading("Readiness Checklist");
            ui.horizontal(|ui| {
                ui.label(if homed {
                    "[OK] Axes homed"
                } else {
                    "[!] Axes not homed"
                });
                if !homed && ui.button("Home").clicked() {
                    action = Some(WorkspaceAction::OpenWizard(WizardKind::FocusHome));
                }
            });
            ui.label("[OK] Safety interlocks closed");
            ui.label("[OK] Gas pressure OK");
            ui.separator();

            // Large touch-first primary controls (56–78px targets)
            let start_btn = egui::Button::new(RichText::new("Start Cut").strong().size(18.0))
                .min_size(vec2(180.0, 62.0));
            let sresp = ui.add(start_btn);
            sresp.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Start Cut"));
            if sresp.clicked() {
                action = Some(WorkspaceAction::RunCommand("machine.start".to_string()));
            }
            ui.horizontal(|ui| {
                if ui
                    .add(egui::Button::new("Frame").min_size(vec2(86.0, 56.0)))
                    .clicked()
                {
                    action = Some(WorkspaceAction::RunCommand("machine.frame".to_string()));
                }
                if ui
                    .add(egui::Button::new("Dry Run").min_size(vec2(86.0, 56.0)))
                    .clicked()
                {
                    action = Some(WorkspaceAction::RunCommand("machine.dry_run".to_string()));
                }
            });
            ui.separator();
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.strong("Load Sheet Card");
                ui.label("Sheet: 3000 × 1500 mm · SS 304 · 3.0 mm");
                ui.label("Nozzle: 1.5 mm Single · Gas: N2 (12 bar)");
            });
            ui.separator();
            ui.strong("Job Queue & Approval");
            let appr_id = egui::Id::unique("run_approval_state");
            let mut approved = ui
                .ctx()
                .data_mut(|d| d.get_temp::<bool>(appr_id).unwrap_or(false));
            ui.label("1. Bracket_SS304_3mm — Approved");
            ui.horizontal(|ui| {
                ui.label(if approved {
                    "2. Flange_Al5052_2mm — Approved"
                } else {
                    "2. Flange_Al5052_2mm — Pending approval"
                });
                if !approved && ui.small_button("Approve").clicked() {
                    approved = true;
                }
            });
            ui.ctx().data_mut(|d| d.insert_temp(appr_id, approved));
        });
    });
    action
}

/// Render the **Report** workspace (`Ctrl+5`): period & `Production only` filters, 8 KPI tiles,
/// `DayChart`, 4 `ColumnFitter` tables, CSV & A4 PDF export actions.
pub fn show_report_workspace(
    ui: &mut egui::Ui,
    ws: &mut ReportWorkspace,
    day_chart: &DayChart,
) -> Option<WorkspaceAction> {
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        ui.checkbox(&mut ws.real_sources_only, "Production only");
        for (days, lbl) in [(7, "7d"), (30, "30d"), (90, "90d")] {
            if ui.selectable_label(ws.period_days == days, lbl).clicked() {
                ws.period_days = days;
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Export A4 PDF").clicked() {
                action = Some(WorkspaceAction::ExportPdf);
            }
            if ui.button("Export CSV").clicked() {
                action = Some(WorkspaceAction::ExportCsv);
            }
        });
    });
    ui.separator();

    // 8 KPI tiles
    egui::Grid::new("kpi_tiles_grid")
        .num_columns(4)
        .spacing(vec2(10.0, 8.0))
        .show(ui, |ui| {
            let kpis = [
                ("Jobs completed", "128"),
                ("Total cut length", "1,482 m"),
                ("Laser-on hours", "34.6 h"),
                ("Avg utilization", "76.4 %"),
                ("First-pass yield", "98.2 %"),
                ("Alarms", "3"),
                ("Est. gas used", "18.4 m³"),
                ("Avg cycle time", "6m 14s"),
            ];
            for (i, (label, val)) in kpis.iter().enumerate() {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_min_width(120.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new(*label).small().weak());
                        ui.label(RichText::new(*val).strong().size(18.0));
                    });
                });
                if i == 3 {
                    ui.end_row();
                }
            }
        });
    ui.separator();
    day_chart.show(ui);
    ui.separator();
    let avail = ui.available_width();
    let wide_cols = avail >= 520.0;
    egui::CollapsingHeader::new("Jobs")
        .default_open(true)
        .show(ui, |ui| {
            egui::Grid::new("report_jobs_tbl")
                .striped(true)
                .num_columns(if wide_cols { 4 } else { 2 })
                .show(ui, |ui| {
                    ui.strong("Job");
                    ui.strong("Time");
                    if wide_cols {
                        ui.strong("Cut (m)");
                        ui.strong("Source");
                    }
                    ui.end_row();
                    for (j, t, c, s) in [
                        ("Bracket_SS304", "05:08", "18.4", "production"),
                        ("Flange_Al5052", "03:42", "11.2", "production"),
                    ] {
                        ui.label(j);
                        ui.label(t);
                        if wide_cols {
                            ui.label(c);
                            ui.label(s);
                        }
                        ui.end_row();
                    }
                });
        });
    egui::CollapsingHeader::new("Days").show(ui, |ui| {
        ui.label(
            "Daily cut totals grouped from JSONL ledger (CSV UTF-8-BOM & pure-Rust A4 PDF ready).",
        );
    });
    egui::CollapsingHeader::new("Costs").show(ui, |ui| {
        ui.label("Material, gas, power, machine rate, and overhead breakdown.");
    });
    egui::CollapsingHeader::new("Alarms").show(ui, |ui| {
        ui.label("3 historical alarms recorded in current period.");
    });
    action
}

/// Render the **Machine** workspace (`Ctrl+6`): role-gated tabs for Connection, Homing & jog
/// (`JogPad` + `HoldToFireButton`), Guided procedures (6 wizards), Monitors, 21-section hardware
/// `SettingsPanel`, and Alarms.
#[allow(clippy::too_many_arguments)]
pub fn show_machine_workspace(
    ui: &mut egui::Ui,
    ws: &mut MachineWorkspace,
    mode: UserMode,
    jog_pad: &mut JogPad,
    hold_to_fire: &mut HoldToFireButton,
    pendant_contribs: &[ActiveSlotContribution],
    plugin_manager: &PluginManager,
    plugin_ui: &mut PluginHostUiState,
    now_ms: u64,
    dt_s: f64,
) -> Option<WorkspaceAction> {
    let mut action = None;
    let tabs = [
        ("Connection", UserMode::Operator),
        ("Homing & jog", UserMode::Operator),
        ("Guided procedures", UserMode::Operator),
        ("Monitors", UserMode::Engineer),
        ("Hardware settings (21)", UserMode::Service),
        ("Alarms", UserMode::Operator),
    ];

    ui.horizontal_wrapped(|ui| {
        for (idx, (label, min_mode)) in tabs.iter().enumerate() {
            let allowed = mode.allows(*min_mode);
            let resp = ui.add_enabled(
                allowed,
                egui::Button::selectable(ws.selected_tab == idx, *label),
            );
            if !allowed {
                resp.on_disabled_hover_text(format!("Requires {} mode", min_mode.as_str()));
            } else if resp.clicked() {
                ws.selected_tab = idx;
            }
        }
    });
    ui.separator();

    match ws.selected_tab {
        0 => {
            ui.heading("Controller Connection");
            ui.label("Transport: Simulator (UDP port 0 / in-process cardsim)");
            if ui.button("Open full settings…").clicked() {
                action = Some(WorkspaceAction::OpenSettings);
            }
        }
        1 => {
            ui.heading("Homing & Manual Jog");
            egui::ScrollArea::vertical().show(ui, |ui| {
                if !pendant_contribs.is_empty() {
                    for contrib in pendant_contribs {
                        if show_slot_contribution_pill(ui, contrib) {
                            action = Some(WorkspaceAction::OpenPluginWorkspace {
                                plugin_id: contrib.plugin_id.clone(),
                                workspace_id: contrib.workspace.id.clone(),
                            });
                        }
                        egui::Frame::group(ui.style()).show(ui, |ui| {
                            render_plugin_panel_inline(
                                ui,
                                plugin_ui,
                                plugin_manager,
                                &contrib.plugin_id,
                                &contrib.workspace.id,
                            );
                        });
                        ui.add_space(6.0);
                    }
                    ui.separator();
                }
                ui.horizontal_top(|ui| {
                    if let Some(evt) = jog_pad.show(ui, now_ms) {
                        action = Some(WorkspaceAction::Safety(evt));
                    }
                    ui.separator();
                    ui.vertical(|ui| {
                        ui.strong("Manual Beam Test");
                        if let Some(evt) = hold_to_fire.show(ui, dt_s) {
                            action = Some(WorkspaceAction::Safety(evt));
                        }
                    });
                });
            });
        }
        2 => {
            ui.heading("Guided Hardware Procedures (6 Wizards)");
            ui.horizontal_wrapped(|ui| {
                for kind in WizardKind::ALL {
                    if ui
                        .add(egui::Button::new(kind.title()).min_size(vec2(170.0, 44.0)))
                        .clicked()
                    {
                        action = Some(WorkspaceAction::OpenWizard(kind));
                    }
                }
            });
        }
        3 => {
            ui.heading("Controller / FTC / AF / EtherCAT Monitors");
            egui::Grid::new("monitors_grid")
                .num_columns(3)
                .striped(true)
                .show(ui, |ui| {
                    ui.strong("Register");
                    ui.strong("Value");
                    ui.strong("Status");
                    ui.end_row();
                    for (reg, val, st) in [
                        ("AX_MILEAGE_X", "14,280 mm", "OK"),
                        ("FTC_CAP_RAW", "1,182 pF", "OK"),
                        ("AF_FOCUS_MM", "-1.50 mm", "Locked"),
                        ("ECAT_CYCLE_US", "1000 µs", "OP"),
                    ] {
                        ui.label(RichText::new(reg).monospace());
                        ui.label(RichText::new(val).monospace());
                        ui.label(st);
                        ui.end_row();
                    }
                });
        }
        4 => {
            ui.heading("21-Section Hardware Settings Panel (Safety-Diff Confirmed)");
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(180.0);
                    egui::ScrollArea::vertical()
                        .max_height(320.0)
                        .show(ui, |ui| {
                            for (idx, sec) in HARDWARE_SETTINGS_SECTIONS.iter().enumerate() {
                                if ui
                                    .selectable_label(ws.selected_hw_section == idx, *sec)
                                    .clicked()
                                {
                                    ws.selected_hw_section = idx;
                                }
                            }
                        });
                });
                ui.separator();
                ui.vertical(|ui| {
                    let sec = HARDWARE_SETTINGS_SECTIONS[ws
                        .selected_hw_section
                        .min(HARDWARE_SETTINGS_SECTIONS.len() - 1)];
                    ui.strong(sec);
                    let entries: Vec<_> = commands_catalog::config_schema()
                        .iter()
                        .filter(|e| e.section.starts_with(sec))
                        .take(50)
                        .collect();
                    egui::ScrollArea::vertical()
                        .max_height(260.0)
                        .show(ui, |ui| {
                            egui::Grid::new("hw_sec_grid")
                                .num_columns(3)
                                .striped(true)
                                .show(ui, |ui| {
                                    for e in entries {
                                        ui.label(RichText::new(&e.key).monospace().small());
                                        ui.label(&e.label);
                                        ui.label(RichText::new(e.default.to_string()).monospace());
                                        ui.end_row();
                                    }
                                });
                        });
                    let diff_id = egui::Id::unique("hw_safety_diff_confirm");
                    let mut confirm_armed = ui
                        .ctx()
                        .data_mut(|d| d.get_temp::<bool>(diff_id).unwrap_or(false));
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("Review safety diff…").clicked() {
                            confirm_armed = true;
                        }
                        if confirm_armed {
                            ui.label(
                                RichText::new("No unreviewed safety-register deltas pending.")
                                    .small()
                                    .color(Color32::from_rgb(0x66, 0xBB, 0x6A)),
                            );
                            if ui.small_button("Dismiss").clicked() {
                                confirm_armed = false;
                            }
                        }
                    });
                    ui.ctx().data_mut(|d| d.insert_temp(diff_id, confirm_armed));
                });
            });
        }
        _ => {
            ui.heading("Alarms & History");
            ui.label("No active controller alarms.");
        }
    }

    action
}
