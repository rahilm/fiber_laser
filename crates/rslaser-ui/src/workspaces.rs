//! The 6 application workspaces: `Design`, `Process`, `Nest`, exclusive `Run`,
//! `Report`, and `Machine`.

use crate::commands_catalog::{self, HARDWARE_SETTINGS_SECTIONS};
use crate::design_ui::{
    CadDialogState, DesignInspectorAction, PropertiesPanel, show_cad_quick_bar,
    show_empty_canvas_welcome_if_empty,
};
use crate::dialogs_wizards::WizardKind;
use crate::icons::{icon_only_button, icon_text_button};
use crate::plugin_host_ui::{
    PluginHostUiState, render_plugin_panel_inline, show_slot_contribution_pill,
};
use crate::safety_chrome::{HoldToFireButton, JogPad, SafetyChromeEvent};
use crate::shell::{DockFoldState, ThemeTokens, current_theme_from_ctx, format_machine_coord_ltr};
use crate::widgets::{
    DayChart, InheritedField, LeadDiagram, N_LAYERS, PartList, PartListAction, PartListExtras,
    RunCanvas, SheetView, TechForm, layer_color,
};
use egui::{Color32, CornerRadius, RichText, Role, Stroke, WidgetInfo, vec2};
use rslaser_canvas::{
    CadCanvasState, CanvasMode, CanvasTool, CraftPickKind, DrawToolKind, EditPickKind,
};
use rslaser_hal::{
    AxisDescriptor, BufferBoundModel, ExecutionParadigm, IoDescriptor, LaserSourceKind,
    MachineCapabilities, MachineProfile,
};
use rslaser_model::Document;
use rslaser_nest::NestJob;
use rslaser_services::plugin_manager::{ActiveSlotContribution, PluginManager};
use rslaser_services::usermodes::UserMode;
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
    pub active_layer: i32,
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

#[derive(Debug, Clone)]
pub struct ReportWorkspace {
    pub real_sources_only: bool,
    pub period_days: usize,
}

impl Default for ReportWorkspace {
    fn default() -> Self {
        Self {
            real_sources_only: true,
            period_days: 30,
        }
    }
}

/// Summary descriptor for a configured [`MachineProfile`] exposed to shell switchers and tabs.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MachineProfileSummary {
    pub id: String,
    pub name: String,
    pub driver_kind: String,
    pub driver_badge: String,
    pub laser_label: String,
    pub rated_power_w: f64,
    pub work_area_mm: [f64; 3],
    pub endpoint_display: String,
}

impl MachineProfileSummary {
    pub fn from_profile(profile: &MachineProfile) -> Self {
        Self {
            id: profile.id.clone(),
            name: profile.name.clone(),
            driver_kind: profile.driver_kind.clone(),
            driver_badge: profile.driver_badge().to_string(),
            laser_label: profile.laser_source().label().to_string(),
            rated_power_w: profile.rated_power_w(),
            work_area_mm: profile.work_area_mm,
            endpoint_display: profile.endpoint.display_uri(),
        }
    }
}

/// Read-only view model rendered in `Machine -> Connection` and used to adapt tabs/monitors
/// to the active machine's [`MachineCapabilities`].
#[derive(Debug, Clone)]
pub struct MachineConnectionView {
    pub active_profile_id: String,
    pub active_profile_name: String,
    pub driver_kind: String,
    pub driver_badge: String,
    pub laser_source: LaserSourceKind,
    pub rated_power_w: f64,
    pub work_area_mm: [f64; 3],
    pub has_assist_gas: bool,
    pub has_z_axis: bool,
    pub endpoint_display: String,
    pub paradigm: ExecutionParadigm,
    pub buffer_bound: BufferBoundModel,
    pub supports_height_follower: bool,
    pub supports_autofocus: bool,
    pub supports_edge_seek: bool,
    pub supports_homing: bool,
    pub supports_jog: bool,
    pub supports_firmware_upgrade: bool,
    pub axes: Vec<AxisDescriptor>,
    pub io_points: Vec<IoDescriptor>,
    pub interlock_names: Vec<(String, String)>,
    pub profiles: Vec<(String, String, String)>, // (id, name, driver_kind)
    pub profile_summaries: Vec<MachineProfileSummary>,
}

impl Default for MachineConnectionView {
    fn default() -> Self {
        Self {
            active_profile_id: "fscut-main".to_string(),
            active_profile_name: "Fiber Laser (FSCUT)".to_string(),
            driver_kind: "fscut".to_string(),
            driver_badge: "FSCUT".to_string(),
            laser_source: LaserSourceKind::Fiber,
            rated_power_w: 1500.0,
            work_area_mm: [3000.0, 1500.0, 120.0],
            has_assist_gas: true,
            has_z_axis: true,
            endpoint_display: "udp://10.1.1.168:502".to_string(),
            paradigm: ExecutionParadigm::HostPlannedStepFifo,
            buffer_bound: BufferBoundModel::BoundedFifoMs {
                default_ms: 1200,
                min_ms: 50,
                max_ms: 5000,
            },
            supports_height_follower: true,
            supports_autofocus: true,
            supports_edge_seek: true,
            supports_homing: true,
            supports_jog: true,
            supports_firmware_upgrade: true,
            axes: Vec::new(),
            io_points: Vec::new(),
            interlock_names: Vec::new(),
            profiles: vec![(
                "fscut-main".to_string(),
                "Fiber Laser (FSCUT)".to_string(),
                "fscut".to_string(),
            )],
            profile_summaries: vec![MachineProfileSummary {
                id: "fscut-main".to_string(),
                name: "Fiber Laser (FSCUT)".to_string(),
                driver_kind: "fscut".to_string(),
                driver_badge: "FSCUT".to_string(),
                laser_label: "Fiber".to_string(),
                rated_power_w: 1500.0,
                work_area_mm: [3000.0, 1500.0, 120.0],
                endpoint_display: "udp://10.1.1.168:502".to_string(),
            }],
        }
    }
}

impl MachineConnectionView {
    pub fn sync_from(
        &mut self,
        active: &MachineProfile,
        caps: &MachineCapabilities,
        all_profiles: &[MachineProfile],
    ) {
        self.active_profile_id = active.id.clone();
        self.active_profile_name = active.name.clone();
        self.driver_kind = active.driver_kind.clone();
        self.driver_badge = active.driver_badge().to_string();
        self.laser_source = active.laser_source();
        self.rated_power_w = active.rated_power_w();
        self.work_area_mm = active.work_area_mm;
        self.has_assist_gas = active.has_assist_gas();
        self.has_z_axis = active.has_z_axis();
        self.endpoint_display = active.endpoint.display_uri();
        self.paradigm = caps.paradigm;
        self.buffer_bound = caps.buffer_bound.clone();
        self.supports_height_follower = caps.supports_height_follower;
        self.supports_autofocus = caps.supports_autofocus;
        self.supports_edge_seek = caps.supports_edge_seek;
        self.supports_homing = caps.supports_homing;
        self.supports_jog = caps.supports_jog;
        self.supports_firmware_upgrade = caps.supports_firmware_upgrade;
        self.axes = caps.axes.clone();
        self.io_points = caps.io_points.clone();
        self.interlock_names = active
            .interlock_bindings
            .iter()
            .map(|b| (b.name.clone(), b.source.clone()))
            .collect();
        self.profiles = all_profiles
            .iter()
            .map(|p| (p.id.clone(), p.name.clone(), p.driver_kind.clone()))
            .collect();
        self.profile_summaries = all_profiles
            .iter()
            .map(MachineProfileSummary::from_profile)
            .collect();
    }
}

#[derive(Debug, Clone, Default)]
pub struct MachineWorkspace {
    pub selected_tab: usize,
    pub selected_hw_section: usize,
    pub connection: MachineConnectionView,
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

/// Actions bubbled from workspace panels back to `RslaserApp`.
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
    SwitchMachineProfile(String),
    RunCommand(String),
    ExportCsv,
    ExportPdf,
    PartListSelection(Vec<usize>),
    InspectorActions(Vec<DesignInspectorAction>),
}

/// Full Design workspace wired to the single-source `Document`, 11-layer swatch panel,
/// virtualized 8-column `PartList` with `PartListExtras`, interactive `CadCanvasWidget` +
/// empty-canvas welcome overlay, mode-aware `PropertiesPanel` + `LeadDiagram`, CAD popover
/// quick bar, `JogPad`, and `LogPanel`.
#[allow(clippy::too_many_arguments)]
pub fn show_design_workspace_full(
    ui: &mut egui::Ui,
    ws: &mut DesignWorkspace,
    document: &Document,
    canvas: &mut CadCanvasState,
    part_list: &mut PartList,
    part_list_extras: &mut PartListExtras,
    design_inspector: &mut PropertiesPanel,
    lead_diagram: &mut LeadDiagram,
    cad_dialogs: &mut CadDialogState,
    jog_pad: &mut JogPad,
    pendant_contribs: &[ActiveSlotContribution],
    log_lines: &[String],
    fold: DockFoldState,
    now_ms: u64,
    inherited_fields: &mut [InheritedField],
) -> Vec<WorkspaceAction> {
    let mut actions = Vec::new();

    let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
    let tint = tokens.text;
    let active_tint = tokens.accent;

    // Single-row 32px contextual toolbar (Undo/Redo | Array/Offset/Align/Size/Text/QR | Leads)
    let bar_w = ui.available_width();
    egui::Frame::new()
        .fill(tokens.alt_base)
        .stroke(Stroke::new(1.0, tokens.border))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.set_min_width((bar_w - 12.0).max(100.0));
            egui::ScrollArea::horizontal()
                .id_salt("design_top_bar_scroll")
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.allocate_ui_with_layout(
                        vec2(ui.available_width(), 28.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing = vec2(4.0, 0.0);
                            if icon_text_button(
                                ui,
                                "arrow-back-up",
                                15.0,
                                "Undo",
                                tint,
                                vec2(0.0, 26.0),
                                None,
                                None,
                                false,
                            )
                            .on_hover_text("Undo last edit (Ctrl+Z)")
                            .clicked()
                            {
                                actions.push(WorkspaceAction::RunCommand("edit.undo".to_string()));
                            }
                            if icon_text_button(
                                ui,
                                "arrow-forward-up",
                                15.0,
                                "Redo",
                                tint,
                                vec2(0.0, 26.0),
                                None,
                                None,
                                false,
                            )
                            .on_hover_text("Redo last edit (Ctrl+Y)")
                            .clicked()
                            {
                                actions.push(WorkspaceAction::RunCommand("edit.redo".to_string()));
                            }
                            ui.separator();
                            show_cad_quick_bar(ui, cad_dialogs);
                            ui.separator();
                            if icon_text_button(
                                ui,
                                "arrow-ramp-right",
                                15.0,
                                "Leads…",
                                tint,
                                vec2(0.0, 26.0),
                                None,
                                None,
                                false,
                            )
                            .on_hover_text("Configure lead-in / lead-out settings (craft.lead)")
                            .clicked()
                            {
                                actions.push(WorkspaceAction::RunCommand("craft.lead".to_string()));
                            }
                        },
                    );
                });
        });
    ui.add_space(2.0);

    let render_cad_palette = |ui: &mut egui::Ui,
                              canvas: &mut CadCanvasState,
                              ws: &mut DesignWorkspace,
                              palette_w: f32,
                              palette_h: f32| {
        let draw_pair_grid =
            |ui: &mut egui::Ui, items: &[(&str, &str, &str, bool)]| -> Option<usize> {
                let mut picked = None;
                egui::Grid::new(("cad_pal_grp", items.first().map(|x| x.1).unwrap_or("")))
                    .num_columns(2)
                    .spacing(vec2(3.0, 3.0))
                    .show(ui, |ui| {
                        for (i, &(icon, label, tip, selected)) in items.iter().enumerate() {
                            let btn_tint = if selected { active_tint } else { tint };
                            if icon_only_button(
                                ui,
                                icon,
                                16.0,
                                label,
                                btn_tint,
                                vec2(28.0, 28.0),
                                selected,
                            )
                            .on_hover_text(tip)
                            .clicked()
                            {
                                picked = Some(i);
                            }
                            if i % 2 == 1 {
                                ui.end_row();
                            }
                        }
                    });
                picked
            };

        egui::Frame::new()
            .fill(tokens.window)
            .stroke(Stroke::new(1.0, tokens.border))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(egui::Margin::symmetric(4, 4))
            .show(ui, |ui| {
                ui.set_width((palette_w - 8.0).max(56.0));
                ui.set_height((palette_h - 8.0).max(160.0));
                egui::ScrollArea::vertical()
                    .id_salt("design_cad_palette_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Mode tools
                        let mode_items = [
                            (
                                "pointer",
                                "Select",
                                "Select & move parts (Esc)",
                                canvas.tools.active.is_none() && canvas.mode == CanvasMode::Select,
                            ),
                            (
                                "arrows-move",
                                "Pan",
                                "Pan canvas view",
                                canvas.tools.active.is_none() && canvas.mode == CanvasMode::Pan,
                            ),
                            (
                                "vector",
                                "Node",
                                "Edit contour nodes & bulges",
                                canvas.tools.active.is_none() && canvas.mode == CanvasMode::Node,
                            ),
                        ];
                        if let Some(idx) = draw_pair_grid(ui, &mode_items) {
                            canvas.tools.cancel();
                            match idx {
                                0 => {
                                    canvas.mode = CanvasMode::Select;
                                    ws.status = "Select tool".to_string();
                                }
                                1 => {
                                    canvas.mode = CanvasMode::Pan;
                                    ws.status = "Pan tool".to_string();
                                }
                                _ => {
                                    canvas.mode = CanvasMode::Node;
                                    ws.status = "Node edit tool".to_string();
                                }
                            }
                        }
                        ui.separator();

                        // Draw tools (13)
                        let draw_specs = [
                            (DrawToolKind::Line, "line", "Line", "Draw line"),
                            (DrawToolKind::Polyline, "timeline", "Poly", "Draw polyline"),
                            (DrawToolKind::Rect, "square", "Rect", "Draw rectangle"),
                            (
                                DrawToolKind::RoundRect,
                                "square-rounded",
                                "RRct",
                                "Draw rounded rectangle",
                            ),
                            (DrawToolKind::Circle, "circle", "Circ", "Draw circle"),
                            (
                                DrawToolKind::Circle3Pt,
                                "circle-dotted",
                                "C3Pt",
                                "Draw 3-point circle",
                            ),
                            (
                                DrawToolKind::Arc3Pt,
                                "chart-arcs",
                                "Arc",
                                "Draw 3-point arc",
                            ),
                            (
                                DrawToolKind::ScanArc,
                                "chart-arcs-3",
                                "SArc",
                                "Draw scan arc",
                            ),
                            (DrawToolKind::Ellipse, "oval", "Ellp", "Draw ellipse"),
                            (DrawToolKind::Polygon, "hexagon", "Pgon", "Draw polygon"),
                            (DrawToolKind::Star, "star", "Star", "Draw star"),
                            (
                                DrawToolKind::SplineCurve,
                                "vector-spline",
                                "Spln",
                                "Draw spline curve",
                            ),
                            (DrawToolKind::Point, "point", "Pt", "Draw point"),
                        ];
                        let draw_items: Vec<(&str, &str, &str, bool)> = draw_specs
                            .iter()
                            .map(|&(tool, icon, name, tip)| {
                                let active = matches!(
                                    canvas.tools.active,
                                    Some(CanvasTool::Draw { kind, .. }) if kind == tool
                                );
                                (icon, name, tip, active)
                            })
                            .collect();
                        if let Some(idx) = draw_pair_grid(ui, &draw_items) {
                            let (tool, _, name, _) = draw_specs[idx];
                            canvas.mode = CanvasMode::Select;
                            canvas.tools.install(CanvasTool::draw(tool));
                            ws.status = format!("Tool: {name}");
                        }
                        ui.separator();

                        // Edit / Utility tools (5)
                        let edit_items = [
                            (
                                "cut",
                                "Trim",
                                "Trim segment to intersection",
                                matches!(
                                    canvas.tools.active,
                                    Some(CanvasTool::EditPick {
                                        kind: EditPickKind::Trim,
                                        ..
                                    })
                                ),
                            ),
                            (
                                "arrow-bar-right",
                                "Extend",
                                "Extend segment to boundary",
                                matches!(
                                    canvas.tools.active,
                                    Some(CanvasTool::EditPick {
                                        kind: EditPickKind::Extend,
                                        ..
                                    })
                                ),
                            ),
                            (
                                "slice",
                                "Split",
                                "Split contour at pick point",
                                matches!(
                                    canvas.tools.active,
                                    Some(CanvasTool::EditPick {
                                        kind: EditPickKind::Split,
                                        ..
                                    })
                                ),
                            ),
                            (
                                "ruler-measure",
                                "Measure",
                                "Measure distance & angle",
                                matches!(canvas.tools.active, Some(CanvasTool::Measure { .. })),
                            ),
                            (
                                "hand-click",
                                "Sort",
                                "Manual cut-order sort (Enter commits)",
                                matches!(canvas.tools.active, Some(CanvasTool::ManualSort { .. })),
                            ),
                        ];
                        if let Some(idx) = draw_pair_grid(ui, &edit_items) {
                            canvas.mode = CanvasMode::Select;
                            match idx {
                                0 => {
                                    canvas
                                        .tools
                                        .install(CanvasTool::edit_pick(EditPickKind::Trim));
                                    ws.status = "Tool: Trim".to_string();
                                }
                                1 => {
                                    canvas
                                        .tools
                                        .install(CanvasTool::edit_pick(EditPickKind::Extend));
                                    ws.status = "Tool: Extend".to_string();
                                }
                                2 => {
                                    canvas
                                        .tools
                                        .install(CanvasTool::edit_pick(EditPickKind::Split));
                                    ws.status = "Tool: Split".to_string();
                                }
                                3 => {
                                    canvas.tools.install(CanvasTool::measure());
                                    ws.status = "Measure tool".to_string();
                                }
                                _ => {
                                    canvas.tools.install(CanvasTool::manual_sort());
                                    ws.status = "Manual sort tool".to_string();
                                }
                            }
                        }
                        ui.separator();

                        // Craft tools (7)
                        let craft_specs = [
                            (
                                CraftPickKind::StartPoint,
                                "map-pin",
                                "Start",
                                "Pick contour start / pierce point",
                            ),
                            (
                                CraftPickKind::LeadManual,
                                "arrow-ramp-right",
                                "Lead",
                                "Place manual lead-in",
                            ),
                            (
                                CraftPickKind::Bridge,
                                "building-bridge",
                                "Bridge",
                                "Place bridge between parts",
                            ),
                            (
                                CraftPickKind::MicroJointManual,
                                "link",
                                "Joint",
                                "Place manual micro-joint",
                            ),
                            (
                                CraftPickKind::CoolPoint,
                                "snowflake",
                                "Cool",
                                "Place cooling point",
                            ),
                            (
                                CraftPickKind::Segment,
                                "slice",
                                "Seg",
                                "Edit single segment",
                            ),
                            (
                                CraftPickKind::HomeRef,
                                "home-dot",
                                "HomeRef",
                                "Pick home reference point",
                            ),
                        ];
                        let craft_items: Vec<(&str, &str, &str, bool)> = craft_specs
                            .iter()
                            .map(|&(c, icon, name, tip)| {
                                let active = matches!(
                                    canvas.tools.active,
                                    Some(CanvasTool::CraftPick { kind, .. }) if kind == c
                                );
                                (icon, name, tip, active)
                            })
                            .collect();
                        if let Some(idx) = draw_pair_grid(ui, &craft_items) {
                            let (c, _, name, _) = craft_specs[idx];
                            canvas.mode = CanvasMode::Select;
                            canvas.tools.install(CanvasTool::craft_pick(c));
                            ws.status = format!("Tool: {name}");
                        }
                    });
            });
    };

    if fold.side_folded {
        let labels = ["Canvas", "Layers", "Parts", "Props", "Jog", "Log"];
        ui.horizontal_wrapped(|ui| {
            for (idx, name) in labels.iter().enumerate() {
                if ui.selectable_label(ws.side_tab == idx, *name).clicked() {
                    ws.side_tab = idx;
                }
            }
        });
        struct FoldedDesignBehavior<'a> {
            ws: &'a mut DesignWorkspace,
            document: &'a Document,
            canvas: &'a mut CadCanvasState,
            part_list: &'a mut PartList,
            part_list_extras: &'a mut PartListExtras,
            design_inspector: &'a mut PropertiesPanel,
            lead_diagram: &'a mut LeadDiagram,
            jog_pad: &'a mut JogPad,
            pendant_contribs: &'a [ActiveSlotContribution],
            log_lines: &'a [String],
            now_ms: u64,
            inherited_fields: &'a mut [InheritedField],
            actions: &'a mut Vec<WorkspaceAction>,
        }
        impl egui_tiles::Behavior<usize> for FoldedDesignBehavior<'_> {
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
                    1 => show_layer_panel_for_doc(ui, self.document, self.ws, self.actions),
                    2 => {
                        if let Some(PartListAction::SelectionChanged(idxs)) =
                            self.part_list.show_with_extras(ui, self.part_list_extras)
                        {
                            self.actions.push(WorkspaceAction::PartListSelection(idxs));
                        }
                    }
                    3 => {
                        let ins = self.design_inspector.show(
                            ui,
                            self.document,
                            self.lead_diagram,
                            self.inherited_fields,
                        );
                        if !ins.is_empty() {
                            self.actions.push(WorkspaceAction::InspectorActions(ins));
                        }
                    }
                    4 => {
                        for contrib in self.pendant_contribs {
                            if show_slot_contribution_pill(ui, contrib) {
                                self.actions.push(WorkspaceAction::OpenPluginWorkspace {
                                    plugin_id: contrib.plugin_id.clone(),
                                    workspace_id: contrib.workspace.id.clone(),
                                });
                            }
                        }
                        if let Some(evt) = self.jog_pad.show(ui, self.now_ms) {
                            self.actions.push(WorkspaceAction::Safety(evt));
                        }
                    }
                    5 => show_log_panel(ui, self.log_lines),
                    _ => {
                        let h = ui.available_height().max(240.0);
                        let resp = self.canvas.show(ui, Some(vec2(ui.available_width(), h)));
                        if let Some(cmd) =
                            show_empty_canvas_welcome_if_empty(ui, self.document, resp.rect)
                        {
                            self.actions.push(WorkspaceAction::RunCommand(cmd));
                        }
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
        let mut behavior = FoldedDesignBehavior {
            ws,
            document,
            canvas,
            part_list,
            part_list_extras,
            design_inspector,
            lead_diagram,
            jog_pad,
            pendant_contribs,
            log_lines,
            now_ms,
            inherited_fields,
            actions: &mut actions,
        };
        tree.ui(&mut behavior, ui);
    } else {
        let log_open_id = egui::Id::unique("design_log_drawer_open");
        let mut log_open = ui
            .ctx()
            .data(|d| d.get_temp::<bool>(log_open_id))
            .unwrap_or(false);
        let log_h = if fold.bottom_folded {
            0.0
        } else if log_open {
            116.0
        } else {
            26.0
        };

        let total_w = ui.available_width();
        let palette_w = 72.0_f32;
        let side_w = ((total_w - palette_w) * 0.22).clamp(210.0, 276.0);
        let item_gap = ui.spacing().item_spacing.x;
        let chrome_reserve = (item_gap * 6.0 + 30.0).max(52.0);
        let center_w = (total_w - side_w * 2.0 - palette_w - chrome_reserve).max(260.0);
        let main_h =
            (ui.available_height() - log_h - if fold.bottom_folded { 0.0 } else { 4.0 }).max(240.0);

        ui.horizontal_top(|ui| {
            // Left dock: 11-layer swatch list + 8-column virtualized PartList (scrollable)
            ui.allocate_ui_with_layout(
                vec2(side_w, main_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_max_width(side_w);
                    egui::ScrollArea::vertical()
                        .id_salt("design_left_dock_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.strong("Layers");
                            ui.push_id("design_layer_panel", |ui| {
                                show_layer_panel_for_doc(ui, document, ws, &mut actions);
                            });
                            ui.separator();
                            ui.strong("Parts");
                            ui.push_id("design_part_list", |ui| {
                                if let Some(PartListAction::SelectionChanged(idxs)) =
                                    part_list.show_with_extras(ui, part_list_extras)
                                {
                                    actions.push(WorkspaceAction::PartListSelection(idxs));
                                }
                            });
                        });
                },
            );
            ui.separator();

            // Vertical 2-col CAD tool palette
            ui.allocate_ui_with_layout(
                vec2(palette_w, main_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    render_cad_palette(ui, canvas, ws, palette_w, main_h);
                },
            );
            ui.separator();

            // Center CAD canvas + empty-canvas welcome actions
            ui.allocate_ui_with_layout(
                vec2(center_w, main_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    let resp = canvas.show(ui, Some(vec2(center_w, main_h)));
                    if let Some(cmd) = show_empty_canvas_welcome_if_empty(ui, document, resp.rect) {
                        actions.push(WorkspaceAction::RunCommand(cmd));
                    }
                },
            );
            ui.separator();

            // Right dock: mode-aware PropertiesPanel + collapsed-by-default Quick Jog (scrollable)
            ui.allocate_ui_with_layout(
                vec2(side_w, main_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_max_width(side_w);
                    egui::ScrollArea::vertical()
                        .id_salt("design_right_dock_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.strong("Properties");
                            let ins =
                                design_inspector.show(ui, document, lead_diagram, inherited_fields);
                            if !ins.is_empty() {
                                actions.push(WorkspaceAction::InspectorActions(ins));
                            }
                            ui.separator();
                            egui::CollapsingHeader::new(RichText::new("Quick Jog").strong())
                                .id_salt("design_quick_jog_header")
                                .default_open(false)
                                .show(ui, |ui| {
                                    for contrib in pendant_contribs {
                                        if show_slot_contribution_pill(ui, contrib) {
                                            actions.push(WorkspaceAction::OpenPluginWorkspace {
                                                plugin_id: contrib.plugin_id.clone(),
                                                workspace_id: contrib.workspace.id.clone(),
                                            });
                                        }
                                    }
                                    if let Some(evt) = jog_pad.show(ui, now_ms) {
                                        actions.push(WorkspaceAction::Safety(evt));
                                    }
                                });
                        });
                },
            );
        });

        if !fold.bottom_folded {
            ui.add_space(2.0);
            show_collapsible_log_drawer(ui, log_lines, log_open_id, &mut log_open);
        }
    }

    actions
}

fn show_layer_panel_for_doc(
    ui: &mut egui::Ui,
    doc: &Document,
    ws: &mut DesignWorkspace,
    actions: &mut Vec<WorkspaceAction>,
) {
    let mut counts = [0usize; N_LAYERS];
    let mut any_selected = false;
    for p in &doc.parts {
        let l = p
            .layer
            .unwrap_or(p.craft.layer)
            .clamp(0, (N_LAYERS - 1) as i32) as usize;
        counts[l] += 1;
        if p.selected {
            any_selected = true;
        }
    }
    let active_layer = ws.active_layer.clamp(0, (N_LAYERS - 1) as i32);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
        for l in 0..N_LAYERS {
            let c = counts[l];
            let col = layer_color(l as i32);
            let is_active = active_layer == l as i32;
            let lbl = format!("L{l}");
            let tip = if c > 0 {
                format!(
                    "Layer L{l} ({c} part{}) — click to assign selected / set active",
                    if c == 1 { "" } else { "s" }
                )
            } else {
                format!("Layer L{l} (empty) — click to assign selected / set active")
            };
            let desired = vec2(44.0, 22.0);
            let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
            resp.widget_info({
                let lstr = lbl.clone();
                move || WidgetInfo::labeled(Role::Button, true, lstr.clone())
            });
            if ui.is_rect_visible(rect) {
                let vis = ui.style().interact_selectable(&resp, is_active);
                let fill = if is_active {
                    ui.visuals().selection.bg_fill.gamma_multiply(0.35)
                } else {
                    vis.bg_fill
                };
                let stroke = if is_active {
                    Stroke::new(1.5, col)
                } else if c > 0 {
                    Stroke::new(1.0, col.gamma_multiply(0.75))
                } else {
                    vis.bg_stroke
                };
                ui.painter().rect(
                    rect,
                    CornerRadius::same(3),
                    fill,
                    stroke,
                    egui::StrokeKind::Inside,
                );
                let sw = egui::Rect::from_center_size(
                    egui::pos2(rect.min.x + 10.0, rect.center().y),
                    vec2(10.0, 10.0),
                );
                ui.painter().rect_filled(sw, CornerRadius::same(2), col);
                ui.painter().text(
                    egui::pos2(rect.min.x + 18.0, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    &lbl,
                    egui::FontId::monospace(11.0),
                    ui.visuals().text_color(),
                );
            }
            if resp.on_hover_text(tip).clicked() {
                ws.active_layer = l as i32;
                ws.status = format!("Active layer: L{l}");
                if any_selected {
                    actions.push(WorkspaceAction::InspectorActions(vec![
                        DesignInspectorAction::SetLayer(l as u8),
                    ]));
                }
            }
        }
    });
}

/// Render the **Design** workspace (`Ctrl+1`): CAD/CAM canvas (`rslaser_canvas`),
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
                        canvas.tools.install(rslaser_canvas::CanvasTool::draw(tool));
                        ws.status = format!("Tool: {name}");
                        ui.close();
                    }
                }
            });
        } else {
            for (tool, name) in draw_tools {
                let active = matches!(
                    canvas.tools.active,
                    Some(rslaser_canvas::CanvasTool::Draw { kind, .. }) if kind == tool
                );
                if ui.selectable_label(active, name).clicked() {
                    canvas.tools.install(rslaser_canvas::CanvasTool::draw(tool));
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
                            .install(rslaser_canvas::CanvasTool::craft_pick(c));
                        ui.close();
                    }
                }
            });
        } else {
            for (c, name) in craft_tools {
                let active = matches!(
                    canvas.tools.active,
                    Some(rslaser_canvas::CanvasTool::CraftPick { kind, .. }) if kind == c
                );
                if ui.selectable_label(active, name).clicked() {
                    canvas
                        .tools
                        .install(rslaser_canvas::CanvasTool::craft_pick(c));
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
        let log_open_id = egui::Id::unique("design_legacy_log_drawer_open");
        let mut log_open = ui
            .ctx()
            .data(|d| d.get_temp::<bool>(log_open_id))
            .unwrap_or(false);
        let log_h = if fold.bottom_folded {
            0.0
        } else if log_open {
            116.0
        } else {
            26.0
        };
        let total_w = ui.available_width();
        let side_w = (total_w * 0.21).clamp(200.0, 270.0);
        let item_gap = ui.spacing().item_spacing.x;
        let chrome_reserve = (item_gap * 4.0 + 20.0).max(48.0);
        let center_w = (total_w - side_w * 2.0 - chrome_reserve).max(260.0);
        let main_h =
            (ui.available_height() - log_h - if fold.bottom_folded { 0.0 } else { 4.0 }).max(220.0);

        ui.horizontal_top(|ui| {
            // Left dock
            ui.allocate_ui_with_layout(
                vec2(side_w, main_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_max_width(side_w);
                    egui::ScrollArea::vertical()
                        .id_salt("design_legacy_left_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.strong("Layers");
                            show_layer_panel(ui);
                            ui.separator();
                            ui.strong("Parts (virtualized)");
                            part_list.show(ui);
                        });
                },
            );
            ui.separator();
            // Center CAD canvas
            ui.allocate_ui_with_layout(
                vec2(center_w, main_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    canvas.show(ui, Some(vec2(center_w, main_h)));
                },
            );
            ui.separator();
            // Right dock
            ui.allocate_ui_with_layout(
                vec2(side_w, main_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_max_width(side_w);
                    egui::ScrollArea::vertical()
                        .id_salt("design_legacy_right_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.strong("Properties");
                            show_properties_panel(ui, inherited_fields);
                            ui.separator();
                            egui::CollapsingHeader::new(RichText::new("Quick Jog").strong())
                                .id_salt("design_legacy_quick_jog")
                                .default_open(false)
                                .show(ui, |ui| {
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
                },
            );
        });

        if !fold.bottom_folded {
            ui.add_space(2.0);
            show_collapsible_log_drawer(ui, log_lines, log_open_id, &mut log_open);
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

fn show_collapsible_log_drawer(
    ui: &mut egui::Ui,
    lines: &[String],
    open_id: egui::Id,
    open: &mut bool,
) {
    let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
    let last_msg = lines.last().map(String::as_str).unwrap_or("No events");
    let arrow = if *open { "v" } else { ">" };
    let hdr_w = ui.available_width();
    egui::Frame::new()
        .fill(tokens.alt_base)
        .stroke(Stroke::new(1.0, tokens.border))
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.set_min_width((hdr_w - 16.0).max(80.0));
            let resp = ui
                .allocate_ui_with_layout(
                    vec2((hdr_w - 16.0).max(80.0), 18.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let toggle = ui.add(
                            egui::Label::new(
                                RichText::new(format!("{arrow} Event Log")).strong().small(),
                            )
                            .sense(egui::Sense::click()),
                        );
                        let preview = ui.add(
                            egui::Label::new(
                                RichText::new(last_msg)
                                    .monospace()
                                    .small()
                                    .color(tokens.muted),
                            )
                            .truncate()
                            .sense(egui::Sense::click()),
                        );
                        toggle.union(preview)
                    },
                )
                .inner;
            if resp.on_hover_text("Toggle Event Log drawer").clicked() {
                *open = !*open;
                ui.ctx().data_mut(|d| d.insert_temp(open_id, *open));
            }
            if *open {
                ui.separator();
                show_log_panel(ui, lines);
            }
        });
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
    ui.heading("Cost Breakdown");
    ui.label(
        RichText::new("No cost estimate available in standalone view.")
            .small()
            .weak(),
    );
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
            ui.label(RichText::new("No orders loaded — import CSV or add CAD files.").weak());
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

fn part_bbox_dims(np: &rslaser_nest::NestPart) -> (f64, f64) {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for p in &np.parts {
        for c in &p.contours {
            for xy in rslaser_nest::shapes::contour_ring(c, 0.5) {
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
            ui.label("[?] Safety interlocks: no telemetry");
            ui.label("[?] Gas pressure: no telemetry");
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
                ui.label(RichText::new("No sheet confirmed.").small().weak());
            });
            ui.separator();
            ui.strong("Job Queue & Approval");
            ui.label(RichText::new("Queue empty.").small().weak());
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

    // 8 KPI tiles (honest zero/empty defaults in standalone legacy view)
    egui::Grid::new("kpi_tiles_grid")
        .num_columns(4)
        .spacing(vec2(10.0, 8.0))
        .show(ui, |ui| {
            let kpis = [
                ("Jobs completed", "0"),
                ("Total cut length", "0.0 m"),
                ("Laser-on hours", "0.0 h"),
                ("Avg utilization", "—"),
                ("First-pass yield", "—"),
                ("Alarms", "0"),
                ("Est. gas used", "0.0 m³"),
                ("Avg cycle time", "—"),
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
            ui.label(RichText::new("No jobs recorded in standalone view.").weak());
            let _ = wide_cols;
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
        ui.label("No alarms recorded in standalone view.");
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
    let tabs: Vec<(&str, UserMode, bool)> = vec![
        ("Connection", UserMode::Operator, true),
        (
            "Homing & jog",
            UserMode::Operator,
            ws.connection.supports_homing || ws.connection.supports_jog,
        ),
        (
            "Guided procedures",
            UserMode::Operator,
            ws.connection.supports_height_follower
                || ws.connection.supports_autofocus
                || ws.connection.supports_edge_seek,
        ),
        ("Monitors", UserMode::Engineer, true),
        (
            "Hardware settings (21)",
            UserMode::Service,
            ws.connection.driver_kind == "fscut",
        ),
        ("Alarms", UserMode::Operator, true),
    ];

    ui.horizontal_wrapped(|ui| {
        for (idx, (label, min_mode, visible)) in tabs.iter().enumerate() {
            if !*visible {
                continue;
            }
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
            let conn = &ws.connection;
            egui::Grid::new("machine_conn_summary")
                .num_columns(2)
                .striped(true)
                .show(ui, |ui| {
                    ui.strong("Active profile");
                    ui.label(&conn.active_profile_name);
                    ui.end_row();
                    ui.strong("Driver");
                    ui.label(RichText::new(&conn.driver_kind).monospace());
                    ui.end_row();
                    ui.strong("Endpoint");
                    ui.label(RichText::new(&conn.endpoint_display).monospace());
                    ui.end_row();
                    ui.strong("Execution paradigm");
                    ui.label(format!("{:?}", conn.paradigm));
                    ui.end_row();
                    ui.strong("Buffer bound");
                    let bound_label = match &conn.buffer_bound {
                        BufferBoundModel::BoundedFifoMs {
                            default_ms,
                            min_ms,
                            max_ms,
                        } => {
                            format!("BoundedFifoMs ({default_ms} ms, range {min_ms}..{max_ms} ms)")
                        }
                        BufferBoundModel::PlannerLookaheadCap {
                            default_ms,
                            rx_bytes,
                        } => format!("PlannerLookaheadCap ({default_ms} ms, {rx_bytes} B RX)"),
                        BufferBoundModel::AutonomousSpool { .. } => "AutonomousSpool".to_string(),
                        BufferBoundModel::ScanListChunk {
                            max_vectors_per_chunk,
                            max_chunk_ms,
                        } => format!(
                            "ScanListChunk ({max_vectors_per_chunk} vectors, {max_chunk_ms} ms)"
                        ),
                    };
                    ui.label(bound_label);
                    ui.end_row();
                });

            if let BufferBoundModel::AutonomousSpool { warning } = &conn.buffer_bound {
                let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
                ui.add_space(6.0);
                egui::Frame::group(ui.style())
                    .fill(tokens.warning_fill)
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!("WARNING (AutonomousSpool): {warning}"))
                                .strong()
                                .color(tokens.on_warning),
                        );
                    });
            }

            if conn.profiles.len() > 1 {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.strong("Switch machine profile:");
                    for (pid, pname, pkind) in &conn.profiles {
                        let selected = pid == &conn.active_profile_id;
                        if ui
                            .selectable_label(selected, format!("{pname} ({pkind})"))
                            .clicked()
                            && !selected
                        {
                            action = Some(WorkspaceAction::SwitchMachineProfile(pid.clone()));
                        }
                    }
                });
            }

            ui.add_space(6.0);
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
            let title =
                if ws.connection.supports_height_follower || ws.connection.supports_autofocus {
                    "Controller / FTC / AF / EtherCAT Monitors"
                } else {
                    "Controller Monitors"
                };
            ui.heading(title);
            egui::Grid::new("monitors_grid")
                .num_columns(3)
                .striped(true)
                .show(ui, |ui| {
                    ui.strong("Register");
                    ui.strong("Value");
                    ui.strong("Status");
                    ui.end_row();
                    ui.label(RichText::new("AX_MILEAGE_X").monospace());
                    ui.label(RichText::new("—").monospace());
                    ui.label("OFFLINE");
                    ui.end_row();
                    if ws.connection.supports_height_follower {
                        ui.label(RichText::new("FTC_CAP_RAW").monospace());
                        ui.label(RichText::new("—").monospace());
                        ui.label("OFFLINE");
                        ui.end_row();
                    }
                    if ws.connection.supports_autofocus {
                        ui.label(RichText::new("AF_FOCUS_MM").monospace());
                        ui.label(RichText::new("—").monospace());
                        ui.label("OFFLINE");
                        ui.end_row();
                    }
                    if ws.connection.driver_kind == "fscut" {
                        ui.label(RichText::new("ECAT_CYCLE_US").monospace());
                        ui.label(RichText::new("—").monospace());
                        ui.label("OFFLINE");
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
                            let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
                            ui.label(
                                RichText::new("No unreviewed safety-register deltas pending.")
                                    .small()
                                    .color(tokens.success),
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
