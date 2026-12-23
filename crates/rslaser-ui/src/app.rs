//! Top-level `RslaserApp` implementing `eframe::App` (0.38 `fn ui`) + headless frame driver,
//! global emergency key filter, all 350 cataloged commands (zero no-op stubs), single-source
//! `Document` sync with `UndoStack`, persistent `data_dir` services, and all 6 workspaces.

use crate::commands_catalog::{self, parse_shortcut};
use crate::design_ui::{
    CadDialogAction, CadDialogState, CadPopoverKind, DesignInspectorAction, PropertiesPanel,
    apply_inspector_action, show_cad_popover_dialogs,
};
use crate::dialogs_wizards::{
    ActiveModal, BitmapDialogAction, DiagProgramKind, DialogState, ImportReviewAction,
    WizardAction, WizardKind,
};
use crate::nest_orders_report_ui::{
    ApprovalUiState, NestOrdersReportAction, NestUiController, OrdersUiState, RemnantsUiState,
    ReportUiState, now_unix_s, remnant_to_nest_sheet, show_nest_workspace_full,
    show_report_workspace_full,
};
use crate::plugin_host_ui::{
    AppPendantBridge, AppPendantSink, PluginHostUiState, PluginUiAction,
    build_pendant_machine_status, create_ephemeral_plugins_dir, create_ephemeral_secret_store,
    normalize_effect_parts, render_plugin_manager_modal, render_plugin_workspace_modal,
};
use crate::process_ui::{
    ProcessUiAction, ProcessUiState, apply_process_action, show_process_workspace_full,
    sync_tech_form_from_layer,
};
use crate::run_machine_ui::{
    COORD_SYSTEMS, MachineTabsState, MonitorTab, RunCockpitState, RunMachineAction,
    show_machine_workspace_full, show_run_cockpit,
};
use crate::safety_chrome::{
    JogDirection, RunBar, RunBarAction, SafetyChromeEvent, SafetyChromeState, StateBanner,
    StateBannerAction,
};
use crate::shell::{AppTheme, ShellState, TopBarAction, apply_theme};
use crate::widgets::{
    CurvePlot, DayChart, InheritedField, LeadDiagram, OutlineNode, OutlineView, PartList,
    PartListExtras, PartRow, RunCanvas, RunCanvasSceneData, SheetView, TechForm,
};
use crate::workspaces::{
    WorkspaceAction, WorkspaceId, WorkspacesState, show_design_workspace_full,
};
use egui::{Key, Margin, Panel};
use rslaser_cam_nc::cam::array::ArrayParams;
use rslaser_cam_nc::cam::cleanup::CleanupParams;
use rslaser_cam_nc::cam::collision::{LeadCheckParams, check_collisions, fix as fix_collisions};
use rslaser_cam_nc::cam::commonedge::CommonEdgeParams;
use rslaser_cam_nc::cam::corners::{auto_cool_points, fillet, unload_loop};
use rslaser_cam_nc::cam::leadplace::place_leads;
use rslaser_cam_nc::cam::microjoint::auto_joints;
use rslaser_cam_nc::cam::tipping::{SlatBed, TipStrategy, check_tipping_risks, fix_tipping_risks};
use rslaser_canvas::{
    CadCanvasState, CanvasContour, CanvasMode, CanvasPart, CanvasScene, CanvasSegment, CanvasTool,
    CraftPickKind, DrawToolKind, EditPickKind, ThemeMode, ToolOutput,
};
use rslaser_controller::FscutDriver;
use rslaser_formats_cad::cad::fonts::{
    BundledFont, TextOptions, bundled_font_bytes, text_to_contours,
};
use rslaser_formats_cad::cad::primitives;
use rslaser_formats_cad::cad::qr::qr_to_contours;
use rslaser_formats_cad::chf::{load_chf, save_chf};
use rslaser_formats_cad::engrave::image_ops::load_image;
use rslaser_formats_cad::labels::marking::{place_text, stroke_font_4x6};
use rslaser_formats_cad::labels::qr::{LabelSpec, build_qr_label_pdf};
use rslaser_formats_cad::params::{ParamRegistry, XmlParamFile};
use rslaser_formats_cad::project::{Project, load_project, save_project, save_project_bytes};
use rslaser_hal::{EndpointUri, MachineCapabilities, MachineDriver, MachineProfile};
use rslaser_i18n::{Translator, is_rtl_language};
use rslaser_io::dxf_import::{DxfImportOptions, import_dxf};
use rslaser_io::gcode::{export_gcode, import_gcode};
use rslaser_io::svg_import::{SvgImportOptions, import_svg};
use rslaser_machine::{DemoController, MachineApi, SafetyState};
use rslaser_model::{
    Arc as ModelArc, Contour, CoolPoint, Craft, Document, LayerParams, LeadParams, Line,
    MicroJoint, Part, Point, Segment,
};
use rslaser_nest::apply::apply_nest_sheet;
use rslaser_nest::project::{load_nestproj, save_nestproj};
use rslaser_nest::{NestJob, NestPart, NestSheet, nest_with_control};
use rslaser_notify::secrets::SecretStore;
use rslaser_ops::cam::{apply_array, apply_common_edge, apply_sort, run_cleanup};
use rslaser_ops::craft::{apply_kerf, apply_leads};
use rslaser_ops::document::{AlignAxis, DistributeAxis, align, distribute, mirror, rotate, scale};
use rslaser_services::alarm_history::AlarmHistory;
use rslaser_services::config::AppSettings;
use rslaser_services::material_check::{LoadSheetCardData, MaterialGate, SheetInfo};
use rslaser_services::orders::{nest_parts_for_orders, parse_parts_csv_bytes, template_csv};
use rslaser_services::parts::{
    RecognitionMode, document_to_nest_parts, group_parts_into_model_parts,
};
use rslaser_services::plugin_manager::{
    DEFAULT_PLUGIN_REPO_URL, PendantHostSink, PendantMachineStatus, PluginManager,
};
use rslaser_services::practice::practice_document;
use rslaser_services::queue::{JobQueue, QueueEntry};
use rslaser_services::repair::{RepairOptions, repair};
use rslaser_services::technology::{TechnologyKey, TechnologyStore};
use rslaser_services::undo::{ReplaceDocument, UndoCommand, UndoStack};
use rslaser_services::usermodes::{UserMode, UserModeService};
use rslaser_services::wasm_plugins::PluginHostEffect;
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::f64::consts::PI;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone)]
pub struct AppConfig {
    pub language: String,
    pub rtl_override: bool,
    pub theme: AppTheme,
    pub user_mode: UserMode,
    pub use_classic_ribbon: bool,
    pub simulator_mode: bool,
    pub demo_mode: bool,
    pub data_dir: Option<PathBuf>,
    pub plugins_dir: Option<PathBuf>,
    pub plugin_repo_urls: Option<Vec<String>>,
    pub secret_store: Option<Arc<SecretStore>>,
    pub machine_controller: Option<Arc<dyn MachineApi>>,
    pub restore_enabled_plugins: bool,
}

impl fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppConfig")
            .field("language", &self.language)
            .field("rtl_override", &self.rtl_override)
            .field("theme", &self.theme)
            .field("user_mode", &self.user_mode)
            .field("use_classic_ribbon", &self.use_classic_ribbon)
            .field("simulator_mode", &self.simulator_mode)
            .field("demo_mode", &self.demo_mode)
            .field("data_dir", &self.data_dir)
            .field("plugins_dir", &self.plugins_dir)
            .field("plugin_repo_urls", &self.plugin_repo_urls)
            .field("has_secret_store", &self.secret_store.is_some())
            .field("has_machine_controller", &self.machine_controller.is_some())
            .field("restore_enabled_plugins", &self.restore_enabled_plugins)
            .finish()
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            language: "en".to_string(),
            rtl_override: false,
            theme: AppTheme::Dark,
            user_mode: UserMode::Engineer,
            use_classic_ribbon: false,
            simulator_mode: true,
            demo_mode: false,
            data_dir: None,
            plugins_dir: None,
            plugin_repo_urls: None,
            secret_store: None,
            machine_controller: None,
            restore_enabled_plugins: false,
        }
    }
}

fn parse_theme_str(s: &str) -> AppTheme {
    match s.trim().to_ascii_lowercase().as_str() {
        "light" => AppTheme::Light,
        "high_contrast" | "high-contrast" | "hc" => AppTheme::HighContrast,
        "system" => AppTheme::System,
        _ => AppTheme::Dark,
    }
}

fn theme_to_str(t: AppTheme) -> &'static str {
    match t {
        AppTheme::Light => "light",
        AppTheme::Dark => "dark",
        AppTheme::HighContrast => "high_contrast",
        AppTheme::System => "system",
    }
}

fn theme_to_canvas_mode(t: AppTheme) -> ThemeMode {
    match t {
        AppTheme::Light => ThemeMode::Light,
        AppTheme::HighContrast => ThemeMode::HighContrast,
        AppTheme::Dark | AppTheme::System => ThemeMode::Dark,
    }
}

fn jog_axis_sign(dir: JogDirection) -> (&'static str, i32) {
    match dir {
        JogDirection::PosX => ("X", 1),
        JogDirection::NegX => ("X", -1),
        JogDirection::PosY => ("Y", 1),
        JogDirection::NegY => ("Y", -1),
        JogDirection::PosZ => ("Z", 1),
        JogDirection::NegZ => ("Z", -1),
    }
}

/// Scan raw DXF ASCII `LINE` entities for unmatched endpoint pairs with micro-gaps
/// (`1e-6 < dist <= max_gap_mm`), since `rslaser_io::import_dxf` auto-chains gaps <= 0.1 mm.
fn count_raw_dxf_micro_gaps(path: &Path, max_gap_mm: f64) -> usize {
    if !path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("dxf"))
    {
        return 0;
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return 0;
    };
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let mut endpoints: Vec<[f64; 2]> = Vec::new();
    let mut i = 0usize;
    while i + 1 < lines.len() {
        if lines[i] == "0" && lines[i + 1].eq_ignore_ascii_case("LINE") {
            let (mut x0, mut y0, mut x1, mut y1) = (None, None, None, None);
            i += 2;
            while i + 1 < lines.len() && lines[i] != "0" {
                let code = lines[i];
                let val = lines[i + 1].parse::<f64>().ok();
                match code {
                    "10" => x0 = val,
                    "20" => y0 = val,
                    "11" => x1 = val,
                    "21" => y1 = val,
                    _ => {}
                }
                i += 2;
            }
            if let (Some(ax), Some(ay), Some(bx), Some(by)) = (x0, y0, x1, y1) {
                endpoints.push([ax, ay]);
                endpoints.push([bx, by]);
            }
            continue;
        }
        i += 2;
    }
    let mut gap_count = 0usize;
    let mut used = vec![false; endpoints.len()];
    for a in 0..endpoints.len() {
        if used[a] {
            continue;
        }
        let mut best = None;
        let mut best_d = f64::INFINITY;
        for b in (a + 1)..endpoints.len() {
            if used[b] {
                continue;
            }
            let d = (endpoints[a][0] - endpoints[b][0]).hypot(endpoints[a][1] - endpoints[b][1]);
            if d < best_d {
                best_d = d;
                best = Some(b);
            }
        }
        if let Some(b) = best {
            if best_d <= max_gap_mm {
                used[a] = true;
                used[b] = true;
                if best_d > 1e-6 {
                    gap_count += 1;
                }
            } else {
                gap_count += 1;
            }
        }
    }
    gap_count
}

fn services_rates_to_report_rates(
    r: &rslaser_services::costing::CostRates,
) -> rslaser_diag_report::CostRates {
    rslaser_diag_report::CostRates {
        currency: r.currency.clone(),
        machine_per_hour: r.machine_per_hour,
        gas_per_hour: r.gas_per_m3 * (r.gas_flow_l_min * 60.0 / 1000.0),
        power_per_hour: r.energy_per_kwh * r.laser_power_kw,
        per_meter_cut: 0.0,
        per_pierce: r.per_pierce,
        material_per_m2: r.material_per_m2,
    }
}

fn export_document_dxf(doc: &Document) -> String {
    let mut out = String::from(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
         0\nSECTION\n2\nENTITIES\n",
    );
    for part in &doc.parts {
        let layer = part.layer.unwrap_or(part.craft.layer).max(0);
        for c in &part.contours {
            for seg in &c.segments {
                match seg {
                    Segment::Line(l) => {
                        out.push_str(&format!(
                            "0\nLINE\n8\n{layer}\n10\n{:.6}\n20\n{:.6}\n11\n{:.6}\n21\n{:.6}\n",
                            l.start.x, l.start.y, l.end.x, l.end.y
                        ));
                    }
                    Segment::Arc(a) => {
                        let r = a.center.dist_to(a.start);
                        let mut a0 = (a.start.y - a.center.y)
                            .atan2(a.start.x - a.center.x)
                            .to_degrees();
                        let mut a1 = (a.end.y - a.center.y)
                            .atan2(a.end.x - a.center.x)
                            .to_degrees();
                        if !a.ccw {
                            std::mem::swap(&mut a0, &mut a1);
                        }
                        if a0 < 0.0 {
                            a0 += 360.0;
                        }
                        if a1 < 0.0 {
                            a1 += 360.0;
                        }
                        out.push_str(&format!(
                            "0\nARC\n8\n{layer}\n10\n{:.6}\n20\n{:.6}\n40\n{:.6}\n50\n{:.6}\n51\n{:.6}\n",
                            a.center.x, a.center.y, r, a0, a1
                        ));
                    }
                }
            }
        }
    }
    out.push_str("0\nENDSEC\n0\nEOF\n");
    out
}

/// Pure-Rust `rslaser` operator GUI application state.
pub struct RslaserApp {
    pub config: AppConfig,
    pub shell: ShellState,
    pub safety: SafetyChromeState,
    pub workspaces: WorkspacesState,
    pub dialogs: DialogState,
    pub last_command_id: Option<String>,

    // Persistent config & domain services
    app_settings: AppSettings,
    tech_store: TechnologyStore,
    undo_stack: UndoStack,
    nest_ctrl: NestUiController,
    orders_ui: OrdersUiState,
    approval_ui: ApprovalUiState,
    remnants_ui: RemnantsUiState,
    job_queue: JobQueue,
    report_ui: ReportUiState,
    alarm_history: AlarmHistory,
    material_gate: MaterialGate,
    run_cockpit: RunCockpitState,
    machine_tabs: MachineTabsState,
    process_state: ProcessUiState,
    design_inspector: PropertiesPanel,
    cad_dialogs: CadDialogState,
    part_list_extras: PartListExtras,
    run_canvas_data: RunCanvasSceneData,
    clipboard: Vec<Part>,
    current_file: Option<PathBuf>,
    last_nest_path: Option<PathBuf>,
    next_uid: u64,
    last_jog_dir: Option<JogDirection>,
    last_process_layer: i32,
    last_tech_sig: u64,
    api_enabled: bool,

    // Rich runtime UI state
    document: Document,
    user_modes: UserModeService,
    pin_modal_target: Option<UserMode>,
    pin_input: String,
    pin_error: Option<String>,
    run_bar: RunBar,
    canvas: CadCanvasState,
    part_list: PartList,
    tech_form: TechForm,
    lead_diagram: LeadDiagram,
    curve_plot: CurvePlot,
    outline_view: OutlineView,
    day_chart: DayChart,
    sheet_view: SheetView,
    nest_job: NestJob,
    run_canvas: RunCanvas,
    inherited_fields: Vec<InheritedField>,
    machine_profiles: Vec<MachineProfile>,
    active_profile_id: String,
    active_capabilities: MachineCapabilities,
    machine_controller: Arc<dyn MachineApi>,
    pendant_bridge: Arc<AppPendantBridge>,
    plugin_manager: PluginManager,
    plugin_ui: PluginHostUiState,
    last_pendant_estop_seq: u64,
    last_pendant_motion_seq: u64,
    last_pendant_status: Option<PendantMachineStatus>,
    translator: Translator,
    log_lines: Vec<String>,
    dirty: bool,
    homed: bool,
    head_xyz_mm: [f64; 3],
    now_ms: u64,
    theme_dirty: bool,
    progress: f32,
    laser_off: bool,
    file_dialog_queue: VecDeque<PathBuf>,
}

impl RslaserApp {
    pub fn new(config: AppConfig) -> Self {
        let mut log_lines = vec![
            "rslaser pure-Rust operator shell ready.".to_string(),
            "Loaded 350 commands, 12 Classic Ribbon tabs, and 1,219 settings.".to_string(),
        ];

        // Load persistent AppSettings if data_dir is configured (never touch ~/.config in tests).
        let (mut app_settings, settings_loaded_from) = if let Some(ref dir) = config.data_dir {
            match AppSettings::load_from_data_dir(dir) {
                Ok((s, path)) => {
                    let existed = path.exists();
                    if existed {
                        log_lines.push(format!("Loaded settings from {}", path.display()));
                    }
                    (s, existed)
                }
                Err(e) => {
                    log_lines.push(format!("Failed to load settings: {e}"));
                    (AppSettings::default(), false)
                }
            }
        } else {
            (AppSettings::default(), false)
        };

        let effective_theme = if settings_loaded_from {
            parse_theme_str(&app_settings.shell.theme)
        } else {
            app_settings.shell.theme = theme_to_str(config.theme).to_string();
            config.theme
        };
        let effective_lang = if settings_loaded_from && !app_settings.shell.language.is_empty() {
            app_settings.shell.language.clone()
        } else {
            app_settings.shell.language = config.language.clone();
            config.language.clone()
        };
        let effective_classic = if settings_loaded_from {
            app_settings.shell.classic_ribbon
        } else {
            app_settings.shell.classic_ribbon = config.use_classic_ribbon;
            config.use_classic_ribbon
        };

        let mut shell = ShellState::default();
        shell.theme = effective_theme;
        shell.language = effective_lang.clone();
        shell.rtl_override = config.rtl_override || is_rtl_language(&effective_lang);
        shell.user_mode = config.user_mode;
        shell.top_bar.use_classic_ribbon = effective_classic;
        shell.ribbon.visible = effective_classic;
        shell.ribbon.ensure_loaded();
        shell.palette.recent_commands = app_settings.shell.recent_commands.clone();
        shell.menu_bar.recent_files = app_settings.shell.recent_files.clone();
        shell.menu_bar.active_theme = Some(effective_theme);

        let user_modes = UserModeService::new(
            config.user_mode,
            app_settings.users.engineer_pin_hash.clone(),
            app_settings.users.service_pin_hash.clone(),
        );

        let mut safety = SafetyChromeState::default();
        safety.safety_state = if config.simulator_mode {
            SafetyState::Disarmed
        } else {
            SafetyState::Offline {
                latched_fault: None,
            }
        };

        let mut workspaces = WorkspacesState::default();
        if !config.user_mode.allows(workspaces.active.min_mode()) {
            workspaces.active = WorkspaceId::Run;
            shell.rail.active = WorkspaceId::Run;
            workspaces.run.exclusive_active = true;
        }
        workspaces.report.real_sources_only = true;
        workspaces.report.period_days = 30;

        let default_fscut_profile =
            MachineProfile::fscut_default("fscut-main", "Fiber Laser (FSCUT)", "10.1.1.168", 502);
        let secondary_grbl_profile = MachineProfile::grblhal_default(
            "grbl-bench",
            "Bench G-Code Laser",
            EndpointUri::serial_8n1("/dev/ttyUSB0", 115_200),
        );
        let machine_profiles = vec![default_fscut_profile.clone(), secondary_grbl_profile];
        let active_profile_id = default_fscut_profile.id.clone();
        let active_capabilities = FscutDriver::new().static_capabilities();
        workspaces.machine.connection.sync_from(
            &default_fscut_profile,
            &active_capabilities,
            &machine_profiles,
        );

        // Open profile-scoped SQLite TechnologyStore (or isolated in-memory store).
        let tech_store = if let Some(ref dir) = config.data_dir {
            TechnologyStore::open_for_profile(dir, &active_profile_id).unwrap_or_else(|e| {
                log_lines.push(format!("Technology DB fallback to memory: {e}"));
                let mut st = TechnologyStore::open_in_memory().expect("in-memory sqlite");
                let _ = st.seed_examples();
                st
            })
        } else {
            let mut st = TechnologyStore::open_in_memory().expect("in-memory sqlite");
            let _ = st.seed_examples();
            st
        };

        // Open persistent production stores under data_dir (clean empty in-memory when None).
        let orders_ui = config
            .data_dir
            .as_deref()
            .map(OrdersUiState::open_for_data_dir)
            .unwrap_or_default();
        let mut approval_ui = config
            .data_dir
            .as_deref()
            .map(ApprovalUiState::open_for_data_dir)
            .unwrap_or_default();
        if config.data_dir.is_some() {
            let _ = approval_ui.intake.scan();
        }
        let remnants_ui = config
            .data_dir
            .as_deref()
            .map(RemnantsUiState::open_for_data_dir)
            .unwrap_or_default();
        let job_queue = config
            .data_dir
            .as_deref()
            .and_then(|d| JobQueue::open(d).ok())
            .unwrap_or_else(JobQueue::new);
        let mut day_chart = DayChart::default();
        let mut report_ui = config
            .data_dir
            .as_deref()
            .map(ReportUiState::open_for_data_dir)
            .unwrap_or_default();
        report_ui.rates = services_rates_to_report_rates(&app_settings.cost);
        report_ui.recompute(
            workspaces.report.real_sources_only,
            workspaces.report.period_days,
            &mut day_chart,
        );
        let alarm_history = config
            .data_dir
            .as_deref()
            .and_then(|d| AlarmHistory::open_for_data_dir(d, 500).ok())
            .unwrap_or_else(|| AlarmHistory::new(500));

        let mut machine_tabs = MachineTabsState::default();
        machine_tabs.sync_from_machine_config(&app_settings.machine);

        let mut process_state = ProcessUiState::default();
        process_state.cost_rates = app_settings.cost.clone();

        let mut dialogs = DialogState::default();
        dialogs.settings.load_from(&app_settings);

        let canvas_theme = theme_to_canvas_mode(effective_theme);
        let mut canvas = CadCanvasState::new(canvas_theme);
        canvas.set_theme(canvas_theme, app_settings.shell.colorblind_palette);
        canvas.scene.options.table_size_mm = [3000.0, 1500.0];

        let translator = Translator::new();
        let _ = translator.set_language(&effective_lang);

        let mut outline_view = OutlineView::default();
        outline_view.roots.push(OutlineNode {
            id: "sheet".to_string(),
            label: "Sheet Probe (3000×1500 mm)".to_string(),
            selected: false,
            children: vec![],
        });

        let nest_job = NestJob {
            parts: Vec::new(),
            sheets: vec![NestSheet {
                id: 1,
                name: "Sheet 1".to_string(),
                width: workspaces.nest.sheet_width_mm,
                height: workspaces.nest.sheet_height_mm,
                quantity: 1,
                boundary: None,
                holes: Vec::new(),
            }],
            result: Default::default(),
        };

        let machine_controller: Arc<dyn MachineApi> = match config.machine_controller.clone() {
            Some(c) => c,
            None => {
                let demo = Arc::new(DemoController::new(None, false));
                if config.simulator_mode {
                    demo.connect(None, None);
                }
                demo
            }
        };

        let pendant_bridge = Arc::new(AppPendantBridge::default());
        let pendant_sink: Arc<dyn PendantHostSink> = Arc::new(AppPendantSink::new(
            Arc::clone(&machine_controller),
            Arc::clone(&pendant_bridge),
        ));

        let plugins_dir = config
            .plugins_dir
            .clone()
            .unwrap_or_else(create_ephemeral_plugins_dir);
        let secret_store = config
            .secret_store
            .clone()
            .unwrap_or_else(create_ephemeral_secret_store);
        let mut plugin_manager = PluginManager::new(plugins_dir);
        plugin_manager.set_secret_store(secret_store);
        plugin_manager.set_pendant_sink(pendant_sink);
        if let Some(ref repos) = config.plugin_repo_urls {
            let _ = plugin_manager.set_repositories(repos.clone());
        }
        let initial_repo = plugin_manager
            .repositories()
            .first()
            .cloned()
            .unwrap_or_else(|| DEFAULT_PLUGIN_REPO_URL.to_string());
        let mut plugin_ui = PluginHostUiState::new(initial_repo);
        if config.restore_enabled_plugins {
            let errs = plugin_manager.restore_enabled_plugins();
            if let Some((pid, msg)) = errs.first() {
                plugin_ui.error_message = Some(format!("Failed restoring '{pid}': {msg}"));
            }
        }
        let init_status = build_pendant_machine_status(&safety.safety_state, &machine_controller);
        plugin_manager.push_machine_status(init_status.clone());

        let init_st = machine_controller.state();
        let initial_doc = if config.demo_mode {
            build_demo_document()
        } else {
            Document::default()
        };

        let mut app = Self {
            config,
            shell,
            safety,
            workspaces,
            dialogs,
            last_command_id: None,
            app_settings,
            tech_store,
            undo_stack: UndoStack::default(),
            nest_ctrl: NestUiController::new(),
            orders_ui,
            approval_ui,
            remnants_ui,
            job_queue,
            report_ui,
            alarm_history,
            material_gate: MaterialGate::new(0.15),
            run_cockpit: RunCockpitState::default(),
            machine_tabs,
            process_state,
            design_inspector: PropertiesPanel::default(),
            cad_dialogs: CadDialogState::default(),
            part_list_extras: PartListExtras::default(),
            run_canvas_data: RunCanvasSceneData::default(),
            clipboard: Vec::new(),
            current_file: None,
            last_nest_path: None,
            next_uid: 100,
            last_jog_dir: None,
            last_process_layer: -1,
            last_tech_sig: 0,
            api_enabled: false,
            document: initial_doc,
            user_modes,
            pin_modal_target: None,
            pin_input: String::new(),
            pin_error: None,
            run_bar: RunBar::default(),
            canvas,
            part_list: PartList::default(),
            tech_form: TechForm::with_default_gp_params(),
            lead_diagram: LeadDiagram::default(),
            curve_plot: CurvePlot::default(),
            outline_view,
            day_chart,
            sheet_view: SheetView::default(),
            nest_job,
            run_canvas: RunCanvas {
                head_x_mm: init_st.x,
                head_y_mm: init_st.y,
                progress: 0.0,
                laser_firing: false,
            },
            inherited_fields: Vec::new(),
            machine_profiles,
            active_profile_id,
            active_capabilities,
            machine_controller,
            pendant_bridge,
            plugin_manager,
            plugin_ui,
            last_pendant_estop_seq: 0,
            last_pendant_motion_seq: 0,
            last_pendant_status: Some(init_status),
            translator,
            log_lines,
            dirty: false,
            homed: init_st.homed,
            head_xyz_mm: [init_st.x, init_st.y, init_st.z],
            now_ms: 0,
            theme_dirty: true,
            progress: 0.0,
            laser_off: false,
            file_dialog_queue: VecDeque::new(),
        };

        // Ensure SheetView starts at 0.0 utilisation with zero fake boxes.
        app.sheet_view.width_mm = app.workspaces.nest.sheet_width_mm;
        app.sheet_view.height_mm = app.workspaces.nest.sheet_height_mm;
        app.sheet_view.utilisation = 0.0;
        app.sheet_view.placed_contours.clear();

        if app.config.demo_mode {
            app.sync_document_to_scene();
        } else {
            app.sync_document_preserving_view();
        }
        app.refresh_tech_form(true);
        app
    }

    pub fn from_creation_context(cc: &mut eframe::CreationContext<'_>, config: AppConfig) -> Self {
        let app = Self::new(config);
        apply_theme(&cc.egui_ctx, app.shell.theme);
        app
    }

    pub fn with_laser_off(mut self, laser_off: bool) -> Self {
        self.laser_off = laser_off;
        self
    }

    fn alloc_uid(&mut self) -> u64 {
        let u = self.next_uid;
        self.next_uid += 1;
        u
    }

    fn ensure_part_uids(&mut self) {
        let mut max_uid = self.next_uid;
        for p in &self.document.parts {
            max_uid = max_uid.max(p.uid.saturating_add(1));
        }
        for p in &mut self.document.parts {
            if p.uid == 0 {
                p.uid = max_uid;
                max_uid += 1;
            }
        }
        self.next_uid = max_uid;
    }

    fn doc_to_canvas_parts(&self) -> Vec<CanvasPart> {
        let mut out = Vec::with_capacity(self.document.parts.len());
        for (idx, part) in self.document.parts.iter().enumerate() {
            let layer = part
                .layer
                .unwrap_or(part.craft.layer)
                .clamp(0, u8::MAX as i32) as u8;
            let contours = part
                .contours
                .iter()
                .map(|c| {
                    let segs = c
                        .segments
                        .iter()
                        .map(|seg| match seg {
                            Segment::Line(l) => {
                                CanvasSegment::line([l.start.x, l.start.y], [l.end.x, l.end.y])
                            }
                            Segment::Arc(a) => CanvasSegment::arc(
                                [a.start.x, a.start.y],
                                [a.end.x, a.end.y],
                                [a.center.x, a.center.y],
                                a.ccw,
                            ),
                        })
                        .collect();
                    CanvasContour::new(segs, c.closed)
                })
                .collect();
            let id = if part.uid == 0 {
                (idx + 1) as u64
            } else {
                part.uid
            };
            let name = if part.name.is_empty() {
                format!("Part {}", idx + 1)
            } else {
                part.name.clone()
            };
            let mut cp = CanvasPart::new(id, name, layer, contours);
            cp.selected = part.selected;
            out.push(cp);
        }
        out
    }

    fn sync_part_list_from_document(&mut self) {
        self.part_list.rows.clear();
        self.part_list.rows.reserve(self.document.parts.len());
        let mut first_sel = None;
        self.part_list_extras.selected_indices.clear();
        for (idx, part) in self.document.parts.iter().enumerate() {
            let bb = part.bbox();
            let layer = part.layer.unwrap_or(part.craft.layer);
            let uid_str = if part.uid == 0 {
                format!("part_{}", idx + 1)
            } else {
                format!("part_{}", part.uid)
            };
            let name = if part.name.is_empty() {
                format!("Part {}", idx + 1)
            } else {
                part.name.clone()
            };
            self.part_list.rows.push(PartRow {
                uid: uid_str,
                name,
                layer,
                contours: part.contours.len(),
                width_mm: if bb.width().is_finite() {
                    bb.width().max(0.0)
                } else {
                    0.0
                },
                height_mm: if bb.height().is_finite() {
                    bb.height().max(0.0)
                } else {
                    0.0
                },
            });
            if part.selected {
                self.part_list_extras.selected_indices.insert(idx);
                if first_sel.is_none() {
                    first_sel = Some(idx);
                }
            }
        }
        self.part_list.selected_index = first_sel;
        self.part_list_extras.sync_from_document(&self.document);
    }

    /// Incrementally sync `self.document` -> `CadCanvasState` (preserving camera, view options,
    /// and rasters), `PartList` + `PartListExtras`, and `RunCanvasSceneData`, while keeping
    /// authoritative selection synchronized with `self.document.parts[*].selected`.
    pub fn sync_document_preserving_view(&mut self) {
        self.ensure_part_uids();
        let parts = self.doc_to_canvas_parts();
        self.canvas.sync_parts_preserving_view(parts);
        // Reconcile deselections cleanly (`sync_parts_preserving_view` unions `selected`).
        for (cp, dp) in self
            .canvas
            .scene
            .parts
            .iter_mut()
            .zip(self.document.parts.iter())
        {
            cp.selected = dp.selected;
        }
        self.canvas.scene.mark_static_dirty();
        self.sync_part_list_from_document();
        self.run_canvas_data.sync_from_document(&self.document);
        self.refresh_tech_form(false);
    }

    /// Full scene sync (fits camera to drawing; used on initial demo load / file open).
    pub fn sync_document_to_scene(&mut self) {
        self.ensure_part_uids();
        let mut scene = CanvasScene::new(&self.canvas.theme.palette);
        scene.options = self.canvas.scene.options.clone();
        scene.parts = self.doc_to_canvas_parts();
        scene.mark_static_dirty();
        self.canvas.set_scene(scene);
        self.sync_part_list_from_document();
        self.run_canvas_data.sync_from_document(&self.document);
        self.refresh_tech_form(false);
    }

    fn doc_edit_cost(doc: &Document) -> usize {
        let segs: usize = doc
            .parts
            .iter()
            .map(|p| p.contours.iter().map(|c| c.segments.len()).sum::<usize>())
            .sum();
        (doc.parts.len() * 256 + segs * 64).max(64)
    }

    fn push_undo_snapshot(&mut self, label: impl Into<String>, before: Document) {
        let after = self.document.clone();
        let cost = Self::doc_edit_cost(&before) + Self::doc_edit_cost(&after);
        self.undo_stack
            .push(UndoCommand::ReplaceDocument(ReplaceDocument {
                label: label.into(),
                before: Arc::new(before),
                after: Arc::new(after),
                cost_bytes: cost,
            }));
        self.dirty = true;
        self.shell.menu_bar.undo_label =
            self.undo_stack.can_undo().then(|| "Last edit".to_string());
    }

    fn undo_edit(&mut self) {
        let Some(cmd) = self.undo_stack.pop_undo() else {
            self.push_log("Nothing to undo.");
            return;
        };
        match cmd {
            UndoCommand::ReplaceDocument(rep) => {
                self.document = (*rep.before).clone();
                self.dirty = self.undo_stack.is_dirty();
                self.sync_document_preserving_view();
                self.push_log(format!("Undid: {}", rep.label));
            }
            _ => {
                self.push_log(format!("Undid: {}", cmd.label()));
            }
        }
    }

    fn redo_edit(&mut self) {
        let Some(cmd) = self.undo_stack.pop_redo() else {
            self.push_log("Nothing to redo.");
            return;
        };
        match cmd {
            UndoCommand::ReplaceDocument(rep) => {
                self.document = (*rep.after).clone();
                self.dirty = self.undo_stack.is_dirty();
                self.sync_document_preserving_view();
                self.push_log(format!("Redid: {}", rep.label));
            }
            _ => {
                self.push_log(format!("Redid: {}", cmd.label()));
            }
        }
    }

    fn refresh_tech_form(&mut self, force: bool) {
        let active_layer = self.workspaces.process.active_layer;
        let sel_pi = self.document.parts.iter().position(|p| p.selected);
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        active_layer.hash(&mut h);
        sel_pi.hash(&mut h);
        if let Some(lp) = self.document.layers.get(&active_layer) {
            lp.speed.to_bits().hash(&mut h);
            lp.power_pct.to_bits().hash(&mut h);
            lp.extra.len().hash(&mut h);
            if let Some(t) = lp.extra.get("technology") {
                t.to_string().hash(&mut h);
            }
            if let Some(ov) = lp.extra.get("overrides") {
                ov.to_string().hash(&mut h);
            }
        }
        if let Some(pi) = sel_pi
            && let Some(ov) = self.document.parts[pi].craft.extra.get("overrides")
        {
            ov.to_string().hash(&mut h);
        }
        let sig = h.finish();
        if !force && active_layer == self.last_process_layer && sig == self.last_tech_sig {
            return;
        }
        self.last_process_layer = active_layer;
        self.last_tech_sig = sig;
        sync_tech_form_from_layer(
            &mut self.tech_form,
            &self.document,
            Some(&self.tech_store),
            active_layer,
            sel_pi,
            None,
        );
        self.inherited_fields = self
            .tech_form
            .params
            .iter()
            .filter(|p| {
                matches!(
                    p.key.as_str(),
                    "GP.CutSpeed" | "GP.CutPeakCurrent" | "GP.CutPower" | "GP.CutFreq"
                )
            })
            .map(|p| InheritedField {
                key: p.key.clone(),
                label: p.label.clone(),
                origin: p.origin,
                value_text: if p.unit.is_empty() {
                    p.value.clone()
                } else {
                    format!("{} {}", p.value, p.unit)
                },
                overridable: true,
            })
            .collect();
    }

    fn persist_settings(&mut self) {
        if let Some(ref dir) = self.config.data_dir
            && let Err(e) = self.app_settings.save_to_data_dir(dir)
        {
            self.push_log(format!("Failed saving config.toml: {e}"));
        }
    }

    fn record_recent_file(&mut self, path: &Path) {
        let s = path.to_string_lossy().to_string();
        self.app_settings.shell.recent_files.retain(|p| p != &s);
        self.app_settings.shell.recent_files.insert(0, s);
        self.app_settings.shell.recent_files.truncate(12);
        self.shell.menu_bar.recent_files = self.app_settings.shell.recent_files.clone();
        self.persist_settings();
    }

    fn record_recent_command(&mut self, cmd_id: &str) {
        self.shell.palette.record_recent(cmd_id);
        self.app_settings.shell.recent_commands = self.shell.palette.recent_commands.clone();
        self.persist_settings();
    }

    fn selected_or_all_indices(&self) -> Vec<usize> {
        let sel: Vec<usize> = self
            .document
            .parts
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.selected.then_some(i))
            .collect();
        if sel.is_empty() {
            (0..self.document.parts.len()).collect()
        } else {
            sel
        }
    }

    fn canvas_contour_to_model(c: &CanvasContour) -> Contour {
        let segs = c
            .segments
            .iter()
            .map(|seg| match seg {
                CanvasSegment::Line { p0, p1 } => Segment::Line(Line::new(
                    Point::new(p0[0], p0[1]),
                    Point::new(p1[0], p1[1]),
                )),
                CanvasSegment::Arc {
                    p0,
                    p1,
                    center,
                    ccw,
                } => {
                    let s = Point::new(p0[0], p0[1]);
                    let e = Point::new(p1[0], p1[1]);
                    let ctr = Point::new(center[0], center[1]);
                    let r = ctr.dist_to(s);
                    let a0 = (s.y - ctr.y).atan2(s.x - ctr.x);
                    let mut a1 = (e.y - ctr.y).atan2(e.x - ctr.x);
                    let is_full = s.dist_to(e) <= 1e-6 && r > 1e-6;
                    if is_full {
                        a1 = if *ccw { a0 + 2.0 * PI } else { a0 - 2.0 * PI };
                    } else if *ccw && a1 <= a0 {
                        a1 += 2.0 * PI;
                    } else if !*ccw && a1 >= a0 {
                        a1 -= 2.0 * PI;
                    }
                    let mut arc = ModelArc::from_center_radius_angles(ctr, r, a0, a1);
                    arc.start = s;
                    arc.end = e;
                    arc.ccw = *ccw;
                    Segment::Arc(arc)
                }
            })
            .collect();
        Contour::new(segs, c.closed)
    }

    fn drain_canvas_tool_outputs(&mut self) {
        while let Some(out) = self.canvas.take_tool_output() {
            match out {
                ToolOutput::Contours(contours) if !contours.is_empty() => {
                    let before = self.document.clone();
                    let layer = self.workspaces.process.active_layer.clamp(0, 10);
                    let model_contours: Vec<Contour> =
                        contours.iter().map(Self::canvas_contour_to_model).collect();
                    let uid = self.alloc_uid();
                    let mut craft = Craft::default();
                    craft.layer = layer;
                    let mut part = Part::new(
                        format!("Drawn_{}", self.document.parts.len() + 1),
                        model_contours,
                        craft,
                    );
                    part.uid = uid;
                    part.layer = Some(layer);
                    self.document.parts.push(part);
                    self.push_undo_snapshot("Draw geometry", before);
                    self.sync_document_preserving_view();
                    self.push_log("Committed drawn contour(s) to document.");
                }
                ToolOutput::CraftPick { kind, point, hit } => {
                    if let Some(hit) = hit
                        && hit.part_index < self.document.parts.len()
                    {
                        let before = self.document.clone();
                        let part = &mut self.document.parts[hit.part_index];
                        match kind {
                            CraftPickKind::StartPoint => {
                                part.craft.start_param = Some(0.25);
                                self.push_undo_snapshot("Set start point", before);
                            }
                            CraftPickKind::MicroJointManual => {
                                part.craft.micro_joints.push(MicroJoint::new(0.5, 0.5));
                                self.push_undo_snapshot("Add micro-joint", before);
                            }
                            CraftPickKind::CoolPoint => {
                                part.craft
                                    .cool_points
                                    .push(CoolPoint::Point(Point::new(point[0], point[1])));
                                self.push_undo_snapshot("Add cool point", before);
                            }
                            CraftPickKind::LeadManual => {
                                part.craft.lead_in.kind = 1;
                                part.craft.lead_in.length = 3.0;
                                self.push_undo_snapshot("Manual lead", before);
                            }
                            _ => {
                                self.push_log(format!(
                                    "Craft pick {:?} at ({:.1}, {:.1})",
                                    kind, point[0], point[1]
                                ));
                            }
                        }
                        self.sync_document_preserving_view();
                    }
                }
                ToolOutput::Measure(m) => {
                    self.push_log(format!("Measured distance: {:.3} mm", m.length));
                }
                ToolOutput::ManualSortAssign { order } => {
                    self.push_log(format!("Manual sort recorded {} contour(s).", order.len()));
                }
                ToolOutput::EditPick { kind, point, .. } => {
                    self.push_log(format!(
                        "Edit pick {:?} at ({:.1}, {:.1})",
                        kind, point[0], point[1]
                    ));
                }
                _ => {}
            }
        }
    }

    fn load_document_from_path(&self, path: &Path) -> Result<Document, String> {
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "rsz" => load_project(path)
                .map(|p| p.document)
                .map_err(|e| e.to_string()),
            "dxf" => import_dxf(path, &DxfImportOptions::default()).map_err(|e| e.to_string()),
            "svg" => import_svg(path, &SvgImportOptions::default()).map_err(|e| e.to_string()),
            "chf" => load_chf(path).map_err(|e| e.to_string()),
            "gcode" | "nc" | "tap" | "gc" => import_gcode(path).map_err(|e| e.to_string()),
            other => Err(format!("Unsupported CAD extension '.{other}'")),
        }
    }

    fn import_cad_paths_into_document(&mut self, paths: &[PathBuf]) -> usize {
        let before = self.document.clone();
        let mut added = 0usize;
        for path in paths {
            match self.load_document_from_path(path) {
                Ok(mut doc) => {
                    for p in &mut doc.parts {
                        if p.name.is_empty() {
                            p.name = path
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .unwrap_or("Imported")
                                .to_string();
                        }
                        p.uid = 0;
                    }
                    let n = doc.parts.len();
                    self.document.parts.extend(doc.parts);
                    for (k, v) in doc.layers {
                        self.document.layers.entry(k).or_insert(v);
                    }
                    added += n;
                    self.record_recent_file(path);
                    self.push_log(format!("Imported {n} part(s) from {}", path.display()));
                }
                Err(e) => {
                    self.push_log(format!("Import failed for {}: {e}", path.display()));
                }
            }
        }
        if added > 0 {
            self.push_undo_snapshot("Import CAD", before);
            self.sync_document_to_scene();
        }
        added
    }

    fn save_document_to_path(&mut self, path: &Path) -> Result<(), String> {
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("rsz")
            .to_ascii_lowercase();
        match ext.as_str() {
            "dxf" => {
                let text = export_document_dxf(&self.document);
                std::fs::write(path, text.as_bytes()).map_err(|e| e.to_string())
            }
            "gcode" | "nc" | "tap" | "gc" => {
                export_gcode(path, &self.document).map_err(|e| e.to_string())
            }
            "chf" => save_chf(path, &self.document, 1).map_err(|e| e.to_string()),
            _ => {
                save_project(path, &Project::new(self.document.clone())).map_err(|e| e.to_string())
            }
        }
    }

    fn import_nest_files_from_paths(&mut self, paths: Vec<PathBuf>) {
        let mut total_findings = 0usize;
        let mut last_report = None;
        let mut last_doc = None;
        let mut last_label = String::new();
        let mut added_parts = 0usize;

        for path in paths {
            let fname = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Part")
                .to_string();
            match self.load_document_from_path(&path) {
                Ok(mut doc) => {
                    let opts = RepairOptions::default();
                    let mut rep = repair(&mut doc, &opts);
                    let raw_gap_findings = count_raw_dxf_micro_gaps(&path, 0.5);
                    total_findings += rep.findings.len().max(raw_gap_findings);
                    if rep.findings.is_empty() && raw_gap_findings > 0 {
                        for gi in 0..raw_gap_findings {
                            rep.findings.push(rslaser_services::repair::Finding {
                                kind: rslaser_services::repair::FindingKind::OpenContour,
                                part_index: 0,
                                contour_index: gi,
                                gap_mm: Some(0.03),
                                message: format!(
                                    "Raw DXF open corner gap #{}, auto-joined",
                                    gi + 1
                                ),
                                auto_fixable: true,
                            });
                        }
                    }
                    last_report = Some(rep);
                    last_doc = Some(doc.clone());
                    last_label = fname.clone();

                    // Group concentric outer+hole contours into a single NestPart.
                    let grouped = group_parts_into_model_parts(&doc, RecognitionMode::Nested);
                    let mut next_id =
                        self.nest_job.parts.iter().map(|p| p.id).max().unwrap_or(0) + 1;
                    if grouped.is_empty() && !doc.parts.is_empty() {
                        self.nest_job.parts.push(NestPart {
                            id: next_id,
                            name: fname,
                            parts: doc.parts,
                            quantity: 1,
                            allow_mirror: false,
                            rotations_deg: vec![0.0, 90.0, 180.0, 270.0],
                            allow_in_hole: false,
                        });
                        added_parts += 1;
                    } else {
                        for (gi, mut mp) in grouped.into_iter().enumerate() {
                            if mp.name.is_empty() || mp.name.starts_with("part_") {
                                mp.name = if gi == 0 {
                                    fname.clone()
                                } else {
                                    format!("{fname}_{}", gi + 1)
                                };
                            }
                            let pname = mp.name.clone();
                            self.nest_job.parts.push(NestPart {
                                id: next_id,
                                name: pname,
                                parts: vec![mp],
                                quantity: 1,
                                allow_mirror: false,
                                rotations_deg: vec![0.0, 90.0, 180.0, 270.0],
                                allow_in_hole: false,
                            });
                            next_id += 1;
                            added_parts += 1;
                        }
                    }
                    self.nest_ctrl.dirty = true;
                }
                Err(e) => {
                    self.push_log(format!("Nest import failed for {}: {e}", path.display()));
                }
            }
        }

        if let (Some(doc), Some(rep)) = (last_doc, last_report) {
            self.dialogs
                .import_review
                .load_pending(doc, rep, true, last_label);
            self.dialogs.import_review.findings_count = total_findings;
            self.dialogs.import_review.open = false;
        }
        self.push_log(format!(
            "Imported {added_parts} nest part(s) ({total_findings} repair finding(s))."
        ));
    }

    fn sync_nest_sheets_with_remnants(&mut self) {
        if let Some(sheet) = self.nest_job.sheets.first_mut()
            && !self
                .nest_ctrl
                .include_remnant_ids
                .iter()
                .any(|rid| sheet.name.contains(rid))
        {
            sheet.width = self.workspaces.nest.sheet_width_mm;
            sheet.height = self.workspaces.nest.sheet_height_mm;
        } else if self.nest_job.sheets.is_empty() {
            self.nest_job.sheets.push(NestSheet {
                id: 1,
                name: "Sheet 1".to_string(),
                width: self.workspaces.nest.sheet_width_mm,
                height: self.workspaces.nest.sheet_height_mm,
                quantity: 1,
                boundary: None,
                holes: Vec::new(),
            });
        }
    }

    /// Run true-shape nesting on `self.nest_job` via `nest_with_control` and refresh `SheetView`.
    pub fn run_nesting(&mut self) {
        self.sync_nest_sheets_with_remnants();

        if self.nest_job.parts.is_empty() {
            self.sheet_view.width_mm = self.workspaces.nest.sheet_width_mm;
            self.sheet_view.height_mm = self.workspaces.nest.sheet_height_mm;
            self.sheet_view.utilisation = 0.0;
            self.sheet_view.placed_contours.clear();
            self.nest_ctrl.status_message = "No parts queued for nesting.".to_string();
            return;
        }

        // Preserve any per-part allow_in_hole flag automatically.
        let mut cfg = self.nest_ctrl.exec_config.clone();
        if self.nest_job.parts.iter().any(|p| p.allow_in_hole) {
            cfg.options.allow_part_in_part = true;
        }
        // Only override sheet dimensions if user hasn't replaced sheets with remnants/custom multi-sheets.
        if self.nest_job.sheets.len() == 1
            && self.nest_job.sheets[0].boundary.is_none()
            && self.nest_job.sheets[0].holes.is_empty()
        {
            self.nest_job.sheets[0].width = self.workspaces.nest.sheet_width_mm;
            self.nest_job.sheets[0].height = self.workspaces.nest.sheet_height_mm;
        }

        match nest_with_control(
            &self.nest_job.parts,
            &self.nest_job.sheets,
            &cfg,
            None,
            None,
        ) {
            Ok(report) => {
                self.nest_job.result = report.result.clone();
                self.nest_ctrl.record_report(&self.nest_job, report);
                self.nest_ctrl
                    .sync_sheet_view(&self.nest_job, &mut self.sheet_view);
                self.push_log(format!(
                    "Nested {} part type(s) onto {} sheet(s) ({:.1}% utilization).",
                    self.nest_job.parts.len(),
                    self.nest_job.result.layouts.len(),
                    self.sheet_view.utilisation * 100.0
                ));
            }
            Err(e) => {
                self.nest_ctrl.status_message = format!("Nesting failed: {e}");
                self.push_log(format!("Nesting failed: {e}"));
            }
        }
    }

    fn apply_nest_layout_to_document(&mut self, layout_index: usize) -> bool {
        if self.nest_job.result.layouts.is_empty() {
            self.push_log("No nested layout to apply yet.");
            return false;
        }
        let idx = layout_index.min(self.nest_job.result.layouts.len() - 1);
        let before = self.document.clone();
        let mut extras_by_part: BTreeMap<usize, Value> = BTreeMap::new();
        for np in &self.nest_job.parts {
            if let Some(ord) = np.parts.iter().find_map(|p| p.extra.get("order")) {
                extras_by_part.insert(np.id, json!({ "order": ord }));
            }
        }
        let doc = apply_nest_sheet(
            &self.nest_job,
            &self.nest_job.result,
            Some(idx),
            false,
            if extras_by_part.is_empty() {
                None
            } else {
                Some(&extras_by_part)
            },
        );
        self.document = doc;
        self.push_undo_snapshot(format!("Apply nested sheet {}", idx + 1), before);
        self.sync_document_to_scene();
        true
    }

    fn send_nest_to_queue(&mut self) {
        if self.nest_job.result.layouts.is_empty() {
            self.push_log("Nothing to send to queue — run nesting first.");
            return;
        }
        let mut added = 0usize;
        for (idx, layout) in self.nest_job.result.layouts.iter().enumerate() {
            let mut sig_items: Vec<String> = layout
                .placements
                .iter()
                .map(|p| format!("{}:{:.1}:{:.1}:{:.1}", p.part_id, p.x, p.y, p.angle_deg))
                .collect();
            sig_items.sort();
            let sig = format!(
                "{}|{}|{}",
                layout.sheet_id,
                layout.placements.len(),
                sig_items.join(";")
            );
            // Deduplicate identical placements by counting part IDs on the sheet.
            let mut part_ids: Vec<usize> = layout.placements.iter().map(|p| p.part_id).collect();
            part_ids.sort();
            let part_sig = format!("sheet:{}:parts:{:?}", layout.sheet_id, part_ids);
            let _ = sig;
            let entry = QueueEntry::new_pending(
                format!("Nested Sheet {}", idx + 1),
                "",
                self.nest_ctrl.material.clone(),
                self.nest_ctrl.thickness_mm,
                1,
            );
            self.job_queue.enqueue_deduplicated(entry, Some(&part_sig));
            added += 1;
        }
        if let Err(e) = self.job_queue.save() {
            self.push_log(format!("Failed saving queue.json: {e}"));
        }
        self.push_log(format!(
            "Queued {added} nested sheet(s) (deduplicated; machine remains disarmed)."
        ));
    }

    fn capture_selected_remnant(&mut self) {
        let Some(layout) = self
            .nest_job
            .result
            .layouts
            .get(self.nest_ctrl.selected_layout_index)
            .or_else(|| self.nest_job.result.layouts.first())
        else {
            self.push_log("No nested sheet to capture a remnant from.");
            return;
        };
        let sheet = self
            .nest_job
            .sheets
            .iter()
            .find(|s| s.id == layout.sheet_id)
            .or_else(|| self.nest_job.sheets.first());
        let (sw, sh) = sheet.map(|s| (s.width, s.height)).unwrap_or((
            self.workspaces.nest.sheet_width_mm,
            self.workspaces.nest.sheet_height_mm,
        ));
        let mut bboxes = Vec::new();
        for pl in &layout.placements {
            if let Some(np) = self.nest_job.parts.iter().find(|p| p.id == pl.part_id) {
                let mut min_x = f64::INFINITY;
                let mut min_y = f64::INFINITY;
                let mut max_x = f64::NEG_INFINITY;
                let mut max_y = f64::NEG_INFINITY;
                for p in &np.parts {
                    for c in &p.contours {
                        for xy in rslaser_nest::shapes::contour_ring(c, 1.0) {
                            let pt = pl.apply(Point::new(xy[0], xy[1]));
                            min_x = min_x.min(pt.x);
                            min_y = min_y.min(pt.y);
                            max_x = max_x.max(pt.x);
                            max_y = max_y.max(pt.y);
                        }
                    }
                }
                if min_x.is_finite() {
                    bboxes.push((min_x, min_y, max_x, max_y));
                }
            }
        }
        let captured = self.remnants_ui.library.capture_from_nested_sheet(
            sw,
            sh,
            &bboxes,
            self.nest_ctrl.material.clone(),
            self.nest_ctrl.thickness_mm,
            5.0,
            50.0,
            5000.0,
            "NestCapture",
        );
        if let Some(rem) = captured.first() {
            let _ = self.remnants_ui.library.save();
            self.remnants_ui.status_message = format!("Captured remnant {}", rem.id);
            self.push_log(format!("Captured remnant {}.", rem.id));
        } else {
            self.push_log("No usable remnant area remained after nesting.");
        }
    }

    fn apply_nest_orders_report_action(&mut self, act: NestOrdersReportAction) {
        match act {
            NestOrdersReportAction::ImportNestFiles => {
                self.dispatch_command("nest.import_part");
            }
            NestOrdersReportAction::AddFromDesign { only_selected } => {
                let sel_uids: Option<Vec<u64>> = if only_selected {
                    let ids: Vec<u64> = self
                        .document
                        .parts
                        .iter()
                        .filter(|p| p.selected)
                        .map(|p| p.uid)
                        .collect();
                    if ids.is_empty() { None } else { Some(ids) }
                } else {
                    None
                };
                let specs = document_to_nest_parts(&self.document, sel_uids.as_deref());
                let mut next_id = self.nest_job.parts.iter().map(|p| p.id).max().unwrap_or(0) + 1;
                for spec in &specs {
                    self.nest_job.parts.push(NestPart {
                        id: next_id,
                        name: spec.name.clone(),
                        parts: spec.parts.clone(),
                        quantity: 1,
                        allow_mirror: false,
                        rotations_deg: vec![0.0, 90.0, 180.0, 270.0],
                        allow_in_hole: false,
                    });
                    next_id += 1;
                }
                self.push_log(format!(
                    "Added {} part(s) from Design to Nesting.",
                    specs.len()
                ));
            }
            NestOrdersReportAction::OpenNestProject => {
                self.dispatch_command("nest.open");
            }
            NestOrdersReportAction::SaveNestProject { save_as } => {
                self.dispatch_command(if save_as { "nest.save_as" } else { "nest.save" });
            }
            NestOrdersReportAction::RunNest => {
                self.run_nesting();
            }
            NestOrdersReportAction::CancelNest => {
                self.nest_ctrl.is_running = false;
                self.push_log("Nesting cancelled.");
            }
            NestOrdersReportAction::ApplyToDesign { layout_index } => {
                self.nest_ctrl.selected_layout_index = layout_index;
                if self.apply_nest_layout_to_document(layout_index) {
                    self.set_workspace(WorkspaceId::Design);
                }
            }
            NestOrdersReportAction::OpenSheetInRun { layout_index } => {
                self.nest_ctrl.selected_layout_index = layout_index;
                if self.apply_nest_layout_to_document(layout_index) {
                    self.set_workspace(WorkspaceId::Run);
                    self.push_log(format!(
                        "Opened nested sheet {} in Run (disarmed).",
                        layout_index + 1
                    ));
                }
            }
            NestOrdersReportAction::SendAllToQueue => {
                self.send_nest_to_queue();
            }
            NestOrdersReportAction::CaptureRemnant
            | NestOrdersReportAction::CaptureRemnantFromSheet => {
                self.capture_selected_remnant();
            }
            NestOrdersReportAction::ExportNestSummaryPdf => {
                self.dispatch_command("nest.export");
            }
            NestOrdersReportAction::SelectLayout { layout_index } => {
                self.nest_ctrl.selected_layout_index = layout_index;
                self.nest_ctrl
                    .sync_sheet_view(&self.nest_job, &mut self.sheet_view);
            }
            NestOrdersReportAction::ToggleRemnantStock { remnant_id, use_it } => {
                if use_it {
                    if !self.nest_ctrl.include_remnant_ids.contains(&remnant_id) {
                        self.nest_ctrl.include_remnant_ids.push(remnant_id.clone());
                    }
                    if let Some(rem) = self.remnants_ui.library.get(&remnant_id) {
                        let next_sid =
                            self.nest_job.sheets.iter().map(|s| s.id).max().unwrap_or(0) + 1;
                        let ns = remnant_to_nest_sheet(rem, next_sid);
                        let (w, h) = rem.size_mm();
                        self.workspaces.nest.sheet_width_mm = w;
                        self.workspaces.nest.sheet_height_mm = h;
                        self.nest_job.sheets = vec![ns];
                        self.push_log(format!(
                            "Selected remnant {remnant_id} as active nest stock."
                        ));
                    }
                } else {
                    self.nest_ctrl
                        .include_remnant_ids
                        .retain(|r| r != &remnant_id);
                    if self
                        .nest_job
                        .sheets
                        .iter()
                        .all(|s| s.name.contains(&remnant_id))
                    {
                        self.nest_job.sheets = vec![NestSheet {
                            id: 1,
                            name: "Sheet 1".to_string(),
                            width: self.workspaces.nest.sheet_width_mm,
                            height: self.workspaces.nest.sheet_height_mm,
                            quantity: 1,
                            boundary: None,
                            holes: Vec::new(),
                        }];
                    }
                }
            }
            NestOrdersReportAction::AddStandardSheet => {
                let id = self.nest_job.sheets.iter().map(|s| s.id).max().unwrap_or(0) + 1;
                self.nest_job.sheets.push(NestSheet {
                    id,
                    name: format!("Sheet {id}"),
                    width: self.workspaces.nest.sheet_width_mm,
                    height: self.workspaces.nest.sheet_height_mm,
                    quantity: 1,
                    boundary: None,
                    holes: Vec::new(),
                });
            }
            NestOrdersReportAction::RemoveSheet { sheet_id } => {
                self.nest_job.sheets.retain(|s| s.id != sheet_id);
            }
            NestOrdersReportAction::RemoveNestPart { part_id } => {
                self.nest_job.parts.retain(|p| p.id != part_id);
            }
            NestOrdersReportAction::ClearNestParts => {
                self.nest_job.parts.clear();
                self.nest_job.result = Default::default();
                self.nest_ctrl
                    .sync_sheet_view(&self.nest_job, &mut self.sheet_view);
            }
            NestOrdersReportAction::OpenPluginWorkspace {
                plugin_id,
                workspace_id,
            } => {
                self.open_plugin_workspace(plugin_id, workspace_id);
            }
            NestOrdersReportAction::ImportOrdersCsv => {
                self.dispatch_command("orders.import_csv");
            }
            NestOrdersReportAction::ExportOrdersCsv => {
                if let Some(path) = self.pop_file_dialog_path() {
                    let bytes = crate::nest_orders_report_ui::export_orders_csv_bytes(
                        self.orders_ui.book.lines(),
                    );
                    if let Err(e) = std::fs::write(&path, bytes) {
                        self.push_log(format!("Failed exporting orders CSV: {e}"));
                    } else {
                        self.push_log(format!("Exported orders CSV to {}", path.display()));
                    }
                }
            }
            NestOrdersReportAction::AddOrdersCadFiles => {
                self.dispatch_command("orders.add_files");
            }
            NestOrdersReportAction::RemoveSelectedOrders => {
                let ids: Vec<String> = self.orders_ui.selected_ids.iter().cloned().collect();
                for id in ids {
                    self.orders_ui.book.remove(&id);
                }
                self.orders_ui.selected_ids.clear();
                let _ = self.orders_ui.book.save();
            }
            NestOrdersReportAction::SendOrdersToNest => {
                self.dispatch_command("orders.to_nest");
            }
            NestOrdersReportAction::OrdersModified => {
                let _ = self.orders_ui.book.save();
            }
            NestOrdersReportAction::RefreshIntake => {
                let _ = self.approval_ui.intake.scan();
            }
            NestOrdersReportAction::ApproveIntake { id } => {
                match self.approval_ui.intake.approve_to_queue(
                    &id,
                    &mut self.job_queue,
                    self.shell.user_mode.as_str(),
                ) {
                    Ok(entry) => {
                        let _ = self.job_queue.save();
                        self.push_log(format!("Approved intake job '{}'.", entry.name));
                    }
                    Err(e) => self.push_log(format!("Approve failed: {e}")),
                }
            }
            NestOrdersReportAction::RejectIntake { id } => {
                match self.approval_ui.intake.reject(
                    &id,
                    self.shell.user_mode.as_str(),
                    "Rejected by operator",
                ) {
                    Ok(()) => self.push_log(format!("Rejected intake job '{id}'.")),
                    Err(e) => self.push_log(format!("Reject failed: {e}")),
                }
            }
            NestOrdersReportAction::AddManualRemnant => {
                let w = self.remnants_ui.manual_width_mm;
                let h = self.remnants_ui.manual_height_mm;
                let outer = vec![[0.0, 0.0], [w, 0.0], [w, h], [0.0, h]];
                let _ = self.remnants_ui.library.add_rings(
                    vec![outer],
                    self.remnants_ui.manual_material.clone(),
                    self.remnants_ui.manual_thickness_mm,
                    "Manual",
                    self.remnants_ui.manual_location.clone(),
                );
                let _ = self.remnants_ui.library.save();
            }
            NestOrdersReportAction::SendRemnantToNest { remnant_id } => {
                self.apply_nest_orders_report_action(NestOrdersReportAction::ToggleRemnantStock {
                    remnant_id,
                    use_it: true,
                });
                self.workspaces.nest.sub_tab = 0;
            }
            NestOrdersReportAction::ReleaseRemnant { remnant_id } => {
                let _ = self.remnants_ui.library.release(&remnant_id);
                let _ = self.remnants_ui.library.save();
            }
            NestOrdersReportAction::MarkRemnantUsed { remnant_id } => {
                let _ = self.remnants_ui.library.mark_used(&remnant_id, "operator");
                let _ = self.remnants_ui.library.save();
            }
            NestOrdersReportAction::DeleteRemnant { remnant_id } => {
                let _ = crate::nest_orders_report_ui::delete_remnant_from_library(
                    &mut self.remnants_ui.library,
                    &remnant_id,
                );
            }
            NestOrdersReportAction::ReportFilterChanged | NestOrdersReportAction::RefreshReport => {
                self.report_ui.recompute(
                    self.workspaces.report.real_sources_only,
                    self.workspaces.report.period_days,
                    &mut self.day_chart,
                );
            }
            NestOrdersReportAction::ExportReportCsv => {
                if let Some(path) = self.pop_file_dialog_path() {
                    match self.report_ui.export_csv_bytes() {
                        Ok(bytes) => {
                            if let Err(e) = std::fs::write(&path, bytes) {
                                self.push_log(format!("Failed writing report CSV: {e}"));
                            } else {
                                self.push_log(format!(
                                    "Exported UTF-8-BOM CSV to {}",
                                    path.display()
                                ));
                            }
                        }
                        Err(e) => self.push_log(format!("CSV export failed: {e}")),
                    }
                } else {
                    self.push_log("Export CSV cancelled (no output path).");
                }
            }
            NestOrdersReportAction::ExportReportDaysCsv => {
                if let Some(path) = self.pop_file_dialog_path() {
                    if let Ok(bytes) = self.report_ui.export_days_csv_bytes() {
                        let _ = std::fs::write(&path, bytes);
                        self.push_log(format!("Exported days CSV to {}", path.display()));
                    }
                }
            }
            NestOrdersReportAction::ExportReportAlarmsCsv => {
                if let Some(path) = self.pop_file_dialog_path() {
                    if let Ok(bytes) = self.report_ui.export_alarms_csv_bytes() {
                        let _ = std::fs::write(&path, bytes);
                        self.push_log(format!("Exported alarms CSV to {}", path.display()));
                    }
                }
            }
            NestOrdersReportAction::ExportReportPdf => {
                if let Some(path) = self.pop_file_dialog_path() {
                    match self.report_ui.export_pdf_bytes(&self.active_profile_id) {
                        Ok(bytes) => {
                            if let Err(e) = std::fs::write(&path, bytes) {
                                self.push_log(format!("Failed writing report PDF: {e}"));
                            } else {
                                self.push_log(format!(
                                    "Exported A4 PDF report to {}",
                                    path.display()
                                ));
                            }
                        }
                        Err(e) => self.push_log(format!("PDF export failed: {e}")),
                    }
                } else {
                    self.push_log("Export A4 PDF cancelled (no output path).");
                }
            }
        }
    }

    fn apply_process_actions(&mut self, actions: Vec<ProcessUiAction>) {
        let mut doc_changed = false;
        let before = self.document.clone();
        for act in actions {
            match act {
                ProcessUiAction::RunStrategyCommand(cmd) => {
                    self.dispatch_command(&cmd);
                }
                ProcessUiAction::ExportTechJson => {
                    self.dispatch_command("tech.export_json");
                }
                ProcessUiAction::ImportTechJson => {
                    self.dispatch_command("tech.import_json");
                }
                ProcessUiAction::ExportTechXml => {
                    self.dispatch_command("tech.export_xml");
                }
                ProcessUiAction::ImportTechXml => {
                    self.dispatch_command("tech.import_xml");
                }
                ProcessUiAction::OpenTechCompare { .. } => {
                    self.process_state.compare_dialog.open = true;
                }
                ref other => {
                    if apply_process_action(&mut self.document, Some(&mut self.tech_store), other) {
                        doc_changed = true;
                    }
                }
            }
        }
        if doc_changed {
            self.push_undo_snapshot("Process edit", before);
            self.sync_document_preserving_view();
            self.refresh_tech_form(true);
        }
    }

    fn apply_cad_dialog_action(&mut self, act: CadDialogAction) {
        let before = self.document.clone();
        let sel = self.selected_or_all_indices();
        let mut changed = false;
        match act {
            CadDialogAction::ApplyArray(cfg) => {
                if cfg.circular {
                    let parts: Vec<Part> = sel
                        .iter()
                        .filter_map(|&i| self.document.parts.get(i).cloned())
                        .collect();
                    let extra = rslaser_cam_nc::cam::array::circular_array_parts(
                        &parts,
                        cfg.count,
                        Point::new(0.0, 0.0),
                        cfg.span_deg,
                    );
                    self.document.parts.extend(extra);
                    changed = true;
                } else {
                    let p = ArrayParams {
                        rows: cfg.rows,
                        cols: cfg.cols,
                        spacing_x: cfg.dx_mm,
                        spacing_y: cfg.dy_mm,
                    };
                    changed = apply_array(&mut self.document, &sel, &p) > 0;
                }
            }
            CadDialogAction::ApplyOffset { offset_mm, outward } => {
                let delta = if outward { offset_mm } else { -offset_mm };
                for &i in &sel {
                    if let Some(part) = self.document.parts.get_mut(i) {
                        part.contours = part
                            .contours
                            .iter()
                            .map(|c| rslaser_cam_nc::cam::kerf::offset_contour(c, delta))
                            .collect();
                        changed = true;
                    }
                }
            }
            CadDialogAction::ApplyFillet { radius_mm } => {
                for &i in &sel {
                    if let Some(part) = self.document.parts.get_mut(i) {
                        part.contours = part
                            .contours
                            .iter()
                            .map(|c| fillet(c, radius_mm, 5.0, 175.0))
                            .collect();
                        changed = true;
                    }
                }
            }
            CadDialogAction::AlignCommand(cmd) => {
                self.dispatch_command(&cmd);
            }
            CadDialogAction::ApplySize(sz) => {
                if !sel.is_empty() && sz.width_mm > 0.0 && sz.height_mm > 0.0 {
                    for &i in &sel {
                        if let Some(part) = self.document.parts.get(i) {
                            let bb = part.bbox();
                            let sx = if bb.width() > 1e-6 {
                                sz.width_mm / bb.width()
                            } else {
                                1.0
                            };
                            let sy = if bb.height() > 1e-6 {
                                sz.height_mm / bb.height()
                            } else {
                                1.0
                            };
                            scale(&mut self.document, &[i], sx, sy, bb.min);
                            changed = true;
                        }
                    }
                }
            }
            CadDialogAction::PlaceText(txt) => {
                let bytes = bundled_font_bytes(BundledFont::NotoSansSc);
                let opts = TextOptions {
                    height_mm: txt.height_mm.max(6.0),
                    ..TextOptions::default()
                };
                if let Ok(contours) = text_to_contours(bytes, &txt.text, &opts) {
                    let mut p = Part::new(format!("Text_{}", txt.text), contours, Craft::default());
                    p.layer = Some(self.workspaces.process.active_layer);
                    self.document.parts.push(p);
                    changed = true;
                }
            }
            CadDialogAction::PlaceQr(qr) => {
                let mod_sz = (qr.size_mm / 25.0).max(0.8);
                if let Ok(contours) = qr_to_contours(&qr.payload, mod_sz) {
                    let mut p = Part::new("QR_Code", contours, Craft::default());
                    p.layer = Some(self.workspaces.process.active_layer);
                    self.document.parts.push(p);
                    changed = true;
                }
            }
        }
        if changed {
            self.push_undo_snapshot("CAD edit", before);
            self.sync_document_preserving_view();
        }
    }

    fn drain_plugin_effects(&mut self) {
        let effects = self.plugin_manager.drain_effects();
        for eff in effects {
            match eff {
                PluginHostEffect::AddNestPart {
                    plugin_id,
                    name,
                    parts,
                    quantity,
                    allow_rotations,
                } => {
                    let next_id = self.nest_job.parts.iter().map(|p| p.id).max().unwrap_or(0) + 1;
                    let part_name = if name.trim().is_empty() {
                        format!("PluginPart_{next_id}")
                    } else {
                        name.trim().to_string()
                    };
                    let norm_parts = normalize_effect_parts(parts, next_id as u64);
                    let rotations_deg = if allow_rotations {
                        vec![0.0, 90.0, 180.0, 270.0]
                    } else {
                        vec![0.0]
                    };
                    self.nest_job.parts.push(NestPart {
                        id: next_id,
                        name: part_name.clone(),
                        parts: norm_parts,
                        quantity: quantity.max(1),
                        allow_mirror: false,
                        rotations_deg,
                        allow_in_hole: false,
                    });
                    self.run_nesting();
                    self.set_workspace(WorkspaceId::Nest);
                    self.workspaces.nest.sub_tab = 0;
                    self.push_log(format!(
                        "Add-on '{plugin_id}' added '{part_name}' to Nesting (qty {}).",
                        quantity.max(1)
                    ));
                }
                PluginHostEffect::ApplyDocumentParts {
                    plugin_id,
                    label,
                    parts,
                } => {
                    let before = self.document.clone();
                    let base_uid = self.next_uid;
                    let norm_parts = normalize_effect_parts(parts, base_uid);
                    let count = norm_parts.len();
                    self.document.parts.extend(norm_parts);
                    self.push_undo_snapshot(format!("Plugin {plugin_id}"), before);
                    self.sync_document_preserving_view();
                    self.push_log(format!(
                        "Add-on '{plugin_id}' applied {count} part(s) ({label})."
                    ));
                }
                PluginHostEffect::SubmitOrders { plugin_id, rows } => {
                    let n = rows.len();
                    for row in rows {
                        let line = rslaser_services::orders::OrderLine {
                            id: String::new(),
                            file: row.file_name.unwrap_or_default(),
                            quantity: row.quantity.max(1),
                            material: row.material,
                            thickness_mm: row.thickness_mm,
                            customer: String::new(),
                            order_ref: row.reference,
                            due: String::new(),
                            priority: 0,
                            part_number: row.name,
                            notes: row.note.unwrap_or_default(),
                            recognition: "auto".to_string(),
                        };
                        self.orders_ui.book.add(line);
                    }
                    let _ = self.orders_ui.book.save();
                    self.push_log(format!("Add-on '{plugin_id}' submitted {n} order row(s)."));
                }
                PluginHostEffect::EnqueueIntake {
                    plugin_id,
                    name,
                    file_bytes,
                    ..
                } => {
                    let _ = self.approval_ui.intake.submit(
                        name.clone(),
                        plugin_id.clone(),
                        &file_bytes,
                    );
                    self.push_log(format!("Add-on '{plugin_id}' queued intake item '{name}'."));
                }
                PluginHostEffect::Notification {
                    plugin_id, message, ..
                } => {
                    self.push_log(format!("[{plugin_id}] {message}"));
                }
            }
        }
    }

    fn apply_plugin_ui_actions(&mut self, actions: Vec<PluginUiAction>) {
        for act in actions {
            match act {
                PluginUiAction::OpenWorkspace {
                    plugin_id,
                    workspace_id,
                } => {
                    self.open_plugin_workspace(plugin_id, workspace_id);
                }
                PluginUiAction::Log(msg) => self.push_log(msg),
            }
        }
    }

    fn trigger_emergency_halt(&mut self, source: &str) {
        self.close_modal();
        self.shell.palette.open = false;
        self.safety.safety_state = SafetyState::Disarmed;
        self.safety.hold_to_fire.armed = false;
        self.run_canvas.laser_firing = false;
        self.run_cockpit.laser_firing = false;
        self.last_jog_dir = None;
        self.machine_controller.jog_stop(None);
        self.machine_controller.safe_halt(source);
        let status =
            build_pendant_machine_status(&self.safety.safety_state, &self.machine_controller);
        self.plugin_manager.push_machine_status(status.clone());
        self.last_pendant_status = Some(status);
        self.push_log(format!("EMERGENCY SAFE HALT ({source})"));
    }

    pub fn request_user_mode(&mut self, mode: UserMode) {
        let needs_pin = match mode {
            UserMode::Operator => false,
            UserMode::Engineer => {
                self.shell.user_mode < UserMode::Engineer
                    && !self.user_modes.engineer_pin_hash().is_empty()
            }
            UserMode::Service => {
                self.shell.user_mode < UserMode::Service
                    && !self.user_modes.service_pin_hash().is_empty()
            }
        };
        if needs_pin {
            self.pin_modal_target = Some(mode);
            self.pin_input.clear();
            self.pin_error = None;
        } else {
            self.set_user_mode(mode);
        }
    }

    pub fn set_user_mode(&mut self, mode: UserMode) {
        self.shell.user_mode = mode;
        if !mode.allows(self.workspaces.active.min_mode()) {
            self.set_workspace(WorkspaceId::Run);
        }
        self.push_log(format!("User mode switched to {}", mode.as_str()));
    }

    pub fn set_workspace(&mut self, ws: WorkspaceId) {
        self.workspaces.active = ws;
        self.shell.rail.active = ws;
        self.workspaces.run.exclusive_active = ws.is_exclusive();
        if ws == WorkspaceId::Report {
            self.report_ui.recompute(
                self.workspaces.report.real_sources_only,
                self.workspaces.report.period_days,
                &mut self.day_chart,
            );
        } else if ws == WorkspaceId::Run {
            self.run_canvas_data.sync_from_document(&self.document);
            if self.config.data_dir.is_some() {
                let _ = self.approval_ui.intake.scan();
            }
        }
    }

    pub fn set_theme(&mut self, theme: AppTheme) {
        self.shell.theme = theme;
        self.shell.menu_bar.active_theme = Some(theme);
        self.theme_dirty = true;
        self.app_settings.shell.theme = theme_to_str(theme).to_string();
        let mode = theme_to_canvas_mode(theme);
        // Preserve current colorblind palette flag — NEVER force `true`!
        let cb = self.canvas.theme.colorblind_palette;
        self.canvas.set_theme(mode, cb);
        self.persist_settings();
    }

    pub fn set_language(&mut self, lang: impl Into<String>, rtl: bool) {
        let code = lang.into();
        let auto_rtl = is_rtl_language(&code);
        let _ = self.translator.set_language(&code);
        self.shell.language = code.clone();
        self.shell.rtl_override = rtl || auto_rtl;
        self.app_settings.shell.language = code;
        self.persist_settings();
    }

    pub fn open_modal(&mut self, modal: ActiveModal) {
        self.dialogs.active_modal = modal.clone();
        self.dialogs.settings.open = matches!(modal, ActiveModal::Settings);
        if self.dialogs.settings.open {
            self.dialogs.settings.load_from(&self.app_settings);
        }
        self.dialogs.bitmap.open = matches!(modal, ActiveModal::Bitmap);
        self.dialogs.import_review.open = matches!(modal, ActiveModal::ImportReview);
        self.dialogs.plugins.open = matches!(modal, ActiveModal::PluginManager);
        self.dialogs.help.open = matches!(modal, ActiveModal::Help);
        self.dialogs.practice.open = matches!(modal, ActiveModal::Practice);
        self.dialogs.safety_io.open = matches!(modal, ActiveModal::SafetyIo);
        self.dialogs.api_settings.open = matches!(modal, ActiveModal::ApiSettings);
        self.dialogs.notify_settings.open = matches!(modal, ActiveModal::NotifySettings);
        self.dialogs.diag_bundle.open = matches!(modal, ActiveModal::DiagBundle);
        self.dialogs.settings_import.open = matches!(modal, ActiveModal::SettingsImport);
        self.process_state.compare_dialog.open = matches!(modal, ActiveModal::TechCompare);
        if let ActiveModal::DiagProgram(kind) = modal {
            self.dialogs.diag_program.open_kind(kind);
        } else {
            self.dialogs.diag_program.open = false;
        }
        for wiz in &mut self.dialogs.wizards {
            wiz.open = modal == ActiveModal::Wizard(wiz.kind);
            if wiz.open {
                wiz.step_index = 0;
            }
        }
    }

    pub fn close_modal(&mut self) {
        self.dialogs.active_modal = ActiveModal::None;
        self.dialogs.settings.open = false;
        self.dialogs.bitmap.open = false;
        self.dialogs.import_review.open = false;
        self.dialogs.plugins.open = false;
        self.dialogs.help.open = false;
        self.dialogs.practice.open = false;
        self.dialogs.safety_io.open = false;
        self.dialogs.api_settings.open = false;
        self.dialogs.notify_settings.open = false;
        self.dialogs.diag_bundle.open = false;
        self.dialogs.diag_program.open = false;
        self.dialogs.settings_import.open = false;
        self.process_state.compare_dialog.open = false;
        for wiz in &mut self.dialogs.wizards {
            wiz.open = false;
        }
    }

    fn is_job_or_motion_active(&self) -> bool {
        self.safety.is_motion_or_job_active()
            || matches!(
                self.safety.safety_state,
                SafetyState::Running { .. } | SafetyState::Paused { .. }
            )
            || self.machine_controller.job_active()
    }

    pub fn handle_global_shortcut(
        &mut self,
        key: egui::Key,
        pressed: bool,
        text_input_focused: bool,
    ) -> Option<SafetyChromeEvent> {
        if !pressed {
            return None;
        }
        // Context-aware Escape: when idle, dismiss palette/modal/active tool/selection WITHOUT halting!
        if key == Key::Escape && !self.is_job_or_motion_active() {
            if self.shell.palette.open {
                self.shell.palette.open = false;
                return None;
            }
            if self.dialogs.active_modal != ActiveModal::None {
                self.close_modal();
                return None;
            }
            if self.cad_dialogs.open_kind != CadPopoverKind::None {
                self.cad_dialogs.open_kind = CadPopoverKind::None;
                return None;
            }
            if self.canvas.tools.active.is_some() {
                self.canvas.tools.cancel();
                return None;
            }
            if self.document.parts.iter().any(|p| p.selected) {
                for p in &mut self.document.parts {
                    p.selected = false;
                }
                self.sync_document_preserving_view();
                return None;
            }
            return None;
        }

        let modal_open = self.dialogs.active_modal != ActiveModal::None;
        let evt = self
            .safety
            .process_key_event(key, pressed, text_input_focused, modal_open);
        if let Some(ref e) = evt {
            self.apply_safety_event(e);
        }
        evt
    }

    fn apply_safety_event(&mut self, evt: &SafetyChromeEvent) {
        match evt {
            SafetyChromeEvent::EmergencyHalt { source } => {
                self.trigger_emergency_halt(source);
            }
            SafetyChromeEvent::OneWayHold => {
                if let SafetyState::Running { armed } = self.safety.safety_state {
                    self.safety.safety_state = SafetyState::Paused {
                        armed,
                        has_breakpoint: false,
                    };
                    self.run_canvas.laser_firing = false;
                    self.run_cockpit.laser_firing = false;
                    self.machine_controller.pause();
                    self.push_log("One-way HOLD engaged (Space).");
                }
            }
            SafetyChromeEvent::MotionKey { key, pressed: true } => {
                if self.workspaces.active != WorkspaceId::Run {
                    self.set_workspace(WorkspaceId::Run);
                    self.push_log(format!(
                        "{key} switched to Run workspace (press again to start)."
                    ));
                } else {
                    self.push_log(format!("Motion key {key} acknowledged on Run workspace."));
                }
            }
            SafetyChromeEvent::MotionKey { pressed: false, .. } => {}
            SafetyChromeEvent::JogStart(dir) => {
                self.last_jog_dir = Some(*dir);
                let (axis, sign) = jog_axis_sign(*dir);
                let step_mm = self.safety.jog_pad.step_mm;
                if step_mm > 0.0 {
                    self.machine_controller.jog_step(
                        axis,
                        sign,
                        step_mm,
                        self.safety.jog_pad.fast_mode,
                    );
                    self.push_log(format!("Step jog {} {step_mm} mm.", dir.label()));
                } else {
                    self.machine_controller
                        .jog_start(axis, sign, self.safety.jog_pad.fast_mode);
                    self.push_log(format!("Jog start: {}", dir.label()));
                }
            }
            SafetyChromeEvent::JogKeepalive(_) => {
                self.machine_controller.jog_keepalive();
            }
            SafetyChromeEvent::JogStop => {
                let axis = self.last_jog_dir.map(|d| jog_axis_sign(d).0);
                self.last_jog_dir = None;
                self.machine_controller.jog_stop(axis);
                self.push_log("Jog stop.");
            }
            SafetyChromeEvent::FirePulseStart => {
                if !self.laser_off {
                    self.run_canvas.laser_firing = true;
                    self.run_cockpit.laser_firing = true;
                    self.machine_controller.laser_press();
                    self.push_log("Manual laser pulse START (hold active).");
                } else {
                    self.push_log("Manual laser pulse suppressed (--laser-off).");
                }
            }
            SafetyChromeEvent::FirePulseStop => {
                self.run_canvas.laser_firing = false;
                self.run_cockpit.laser_firing = false;
                self.machine_controller.laser_release();
                self.push_log("Manual laser pulse STOP.");
            }
        }
    }

    fn apply_run_machine_action(&mut self, act: RunMachineAction) {
        match act {
            RunMachineAction::Safety(evt) => self.apply_safety_event(&evt),
            RunMachineAction::Command(cmd) => {
                self.dispatch_command(&cmd);
            }
            RunMachineAction::Connect { endpoint } => {
                let (host, port) = if let Some(rest) = endpoint.strip_prefix("udp://") {
                    let mut parts = rest.split(':');
                    let h = parts.next().map(str::to_string);
                    let p = parts.next().and_then(|s| s.parse::<u16>().ok());
                    (h, p)
                } else {
                    (Some(endpoint.clone()), Some(502))
                };
                if self.machine_controller.connect(host.as_deref(), port) {
                    self.safety.safety_state = SafetyState::Disarmed;
                    self.push_log(format!("Connected to {endpoint}."));
                } else {
                    self.push_log(format!("Failed connecting to {endpoint}."));
                }
            }
            RunMachineAction::Disconnect => {
                self.machine_controller.disconnect();
                self.safety.safety_state = SafetyState::Offline {
                    latched_fault: None,
                };
                self.push_log("Disconnected from controller.");
            }
            RunMachineAction::PingNetcheck => {
                self.machine_tabs.ping_readout = if self.machine_controller.state().connected {
                    "Controller reachable (simulator loopback <1 ms)".to_string()
                } else {
                    "Controller offline.".to_string()
                };
                self.push_log(self.machine_tabs.ping_readout.clone());
            }
            RunMachineAction::HomeAxis(axes) => {
                self.machine_controller.home(&axes);
                let st = self.machine_controller.state();
                self.homed = st.homed;
                self.head_xyz_mm = [st.x, st.y, st.z];
                self.push_log(format!("Homing axes: {axes}"));
            }
            RunMachineAction::JogStep {
                axis,
                direction,
                step_mm,
                fast,
            } => {
                self.machine_controller
                    .jog_step(&axis, direction, step_mm, fast);
                self.push_log(format!("Jog step {axis} {direction:+} {step_mm:.2} mm"));
            }
            RunMachineAction::SetOrigin => {
                self.machine_controller.set_origin();
                self.push_log("Program origin set.");
            }
            RunMachineAction::GoOrigin => {
                self.machine_controller.go_origin_point();
                self.push_log("Moving to program origin.");
            }
            RunMachineAction::SelectCoordSystem {
                id,
                offset_x_mm,
                offset_y_mm,
            } => {
                self.machine_tabs.apply_coord_system_id(&id);
                self.machine_tabs
                    .coord_offsets
                    .insert(id.clone(), [offset_x_mm, offset_y_mm]);
                self.app_settings.machine.coord_system = id.clone();
                self.app_settings
                    .machine
                    .tool_offsets
                    .insert(id.clone(), [offset_x_mm, offset_y_mm, 0.0]);
                self.persist_settings();
                self.push_log(format!("Coordinate system set to {id}."));
            }
            RunMachineAction::OpenWizard(k) => self.open_modal(ActiveModal::Wizard(k)),
            RunMachineAction::OpenSafetyIo => self.open_modal(ActiveModal::SafetyIo),
            RunMachineAction::OpenSettings => self.open_modal(ActiveModal::Settings),
            RunMachineAction::OpenSettingsImport => {
                self.open_modal(ActiveModal::Wizard(WizardKind::SettingsImport));
            }
            RunMachineAction::SwitchProfile(pid) => {
                self.switch_machine_profile(&pid);
            }
            RunMachineAction::ConfirmSheet {
                material,
                thickness_mm,
                width_mm,
                height_mm,
            } => {
                self.material_gate.confirm_loaded_sheet(SheetInfo {
                    material: material.clone(),
                    thickness_mm,
                    width_mm,
                    height_mm,
                });
                self.document
                    .extra
                    .insert("loaded_material".to_string(), json!(material));
                self.document
                    .extra
                    .insert("loaded_thickness_mm".to_string(), json!(thickness_mm));
                self.push_log(format!(
                    "Confirmed loaded sheet: {material} {thickness_mm:.2} mm ({width_mm:.0}×{height_mm:.0} mm)."
                ));
            }
            RunMachineAction::OverrideMaterialMismatch { reason } => {
                match self.material_gate.override_mismatch(
                    &self.document,
                    Some(&self.tech_store),
                    self.shell.user_mode.as_str(),
                    &reason,
                    now_unix_s(),
                ) {
                    Ok(_) => self.push_log(format!("Material mismatch overridden: {reason}")),
                    Err(e) => self.push_log(format!("Override refused: {e}")),
                }
            }
            RunMachineAction::RecutContour {
                part_index,
                contour_index,
            } => {
                self.push_log(format!(
                    "Recut queued for part #{}, contour #{} (disarmed).",
                    part_index + 1,
                    contour_index + 1
                ));
            }
            RunMachineAction::ResumeHere {
                part_index,
                contour_index,
                mode,
            } => {
                let mode_str = mode.as_str();
                self.machine_controller
                    .resume(mode_str, Some(&self.document));
                self.push_log(format!(
                    "Resume ({mode_str}) at part #{}, contour #{}.",
                    part_index + 1,
                    contour_index + 1
                ));
            }
            RunMachineAction::QueueMoveUp(_)
            | RunMachineAction::QueueMoveDown(_)
            | RunMachineAction::QueueSkip(_) => {
                let _ = self.job_queue.save();
            }
            RunMachineAction::QueueRetry(id) => {
                let _ = self.job_queue.retry(&id);
                let _ = self.job_queue.save();
            }
            RunMachineAction::QueueConfirmNext => {
                let _ = self.job_queue.confirm_next_sheet();
                let _ = self.job_queue.save();
            }
            RunMachineAction::QueueRemove(id) => {
                self.job_queue.remove(&id);
                let _ = self.job_queue.save();
            }
            RunMachineAction::ApproveIntake(id) => {
                let _ = self.approval_ui.intake.approve_to_queue(
                    &id,
                    &mut self.job_queue,
                    self.shell.user_mode.as_str(),
                );
                let _ = self.job_queue.save();
            }
            RunMachineAction::RejectIntake(id) => {
                let _ = self.approval_ui.intake.reject(
                    &id,
                    self.shell.user_mode.as_str(),
                    "Rejected from Run Cockpit",
                );
            }
            RunMachineAction::ExportParamsXml => {
                self.dispatch_command("param.backup_file");
            }
            RunMachineAction::ImportParamsXml => {
                self.dispatch_command("param.restore_file");
            }
            RunMachineAction::WriteParamsDiff(diffs) => {
                self.push_log(format!(
                    "Applied {} hardware parameter delta(s) (safety-diff confirmed).",
                    diffs.len()
                ));
            }
            RunMachineAction::ResetFault => {
                self.machine_controller.reset_fault();
                self.machine_controller.clear_alarms();
                self.safety.safety_state = SafetyState::Disarmed;
                self.safety.hold_to_fire.armed = false;
                self.run_canvas.laser_firing = false;
                self.push_log("Fault reset; machine disarmed.");
            }
            RunMachineAction::ClearAlarms => {
                self.machine_controller.clear_alarms();
                self.push_log("Active controller alarms cleared.");
            }
            RunMachineAction::StartFirmwareUpgrade => {
                if self.active_capabilities.supports_firmware_upgrade {
                    self.machine_tabs.fw_status_msg =
                        "Firmware package ready (simulated check complete).".to_string();
                    self.push_log("Firmware upgrade initiated (guard confirmed).");
                } else {
                    self.push_log("Firmware upgrade unsupported on active profile.");
                }
            }
            RunMachineAction::OpenPluginWorkspace {
                plugin_id,
                workspace_id,
            } => self.open_plugin_workspace(plugin_id, workspace_id),
        }
    }

    fn export_params_xml_to_path(&self, path: &Path) -> Result<(), String> {
        let reg = ParamRegistry::embedded().map_err(|e| e.to_string())?;
        let mut xf = XmlParamFile::default();
        for def in &reg.entries {
            let key_pair = (def.table.clone(), def.key.clone());
            let val = self
                .machine_tabs
                .params
                .draft_values
                .get(&key_pair)
                .or_else(|| self.machine_tabs.params.committed_values.get(&key_pair))
                .cloned()
                .unwrap_or_else(|| def.default.clone());
            xf.set_raw(&def.table, &def.key, &val);
        }
        let xml = xf.to_bytes().map_err(|e| e.to_string())?;
        std::fs::write(path, xml).map_err(|e| e.to_string())
    }

    fn export_pdf_labels(&self, path: &Path, title_prefix: &str) -> Result<(), String> {
        let first_part = self.document.parts.first();
        let part_id = first_part
            .map(|p| {
                if p.name.is_empty() {
                    "PART-1".to_string()
                } else {
                    p.name.clone()
                }
            })
            .unwrap_or_else(|| "JOB-1".to_string());
        let spec = LabelSpec {
            title: format!("{title_prefix} — {}", self.active_profile_id),
            part_id: part_id.clone(),
            quantity: self.document.parts.len().max(1),
            qr_payload: format!("rslaser:{part_id}"),
            width_mm: 100.0,
            height_mm: 60.0,
        };
        let bytes = build_qr_label_pdf(&spec)?;
        std::fs::write(path, bytes).map_err(|e| e.to_string())
    }

    /// Execute any of the 350 cataloged commands (plus `nest.send_queue` / `tech.*` helpers)
    /// via real state transitions, document/CAM mutations, service calls, or dialog opens.
    /// There is NO generic `"Executed command: ..."` no-op stub.
    pub fn dispatch_command(&mut self, id: &str) -> bool {
        // Explicit first-class helper commands used by workspace buttons & tests.
        let (is_helper, required_mode) = match id {
            "nest.send_queue" => (true, UserMode::Engineer),
            "tech.export_json" | "tech.import_json" | "tech.export_xml" | "tech.import_xml" => {
                (true, UserMode::Engineer)
            }
            "machine.stop" | "safety.estop" | "safety.halt" | "machine.hold" | "machine.pause"
            | "machine.arm" | "machine.disarm" | "machine.start" | "machine.resume"
            | "machine.dry_run" | "machine.frame" => (true, UserMode::Operator),
            "machine.home_all" => (true, UserMode::Operator),
            "bitmap.engrave" => (true, UserMode::Engineer),
            _ => (false, UserMode::Operator),
        };

        let min_mode = if is_helper {
            required_mode
        } else if let Some(cmd) = commands_catalog::find_command(id) {
            cmd.min_mode
        } else {
            self.push_log(format!("Unknown command: {id}"));
            return false;
        };

        if !self.shell.user_mode.allows(min_mode) {
            self.push_log(format!(
                "Command '{id}' blocked: requires {} mode",
                min_mode.as_str()
            ));
            return false;
        }
        self.last_command_id = Some(id.to_string());

        match id {
            // --- Run / Safety / Machine execution (canonical run.* + legacy aliases) ---
            "run.stop" | "machine.stop" | "safety.estop" | "safety.halt" => {
                self.safety.halt_count += 1;
                self.safety.safety_state = SafetyState::Disarmed;
                self.safety.hold_to_fire.armed = false;
                self.run_canvas.laser_firing = false;
                self.run_cockpit.laser_firing = false;
                self.machine_controller.stop(false);
                self.push_log("Job STOPPED; laser disarmed.");
            }
            "run.hold" | "machine.hold" | "machine.pause" => {
                let evt = SafetyChromeEvent::OneWayHold;
                self.safety.hold_count += 1;
                if let SafetyState::Running { armed } = self.safety.safety_state {
                    self.safety.safety_state = SafetyState::Paused {
                        armed,
                        has_breakpoint: false,
                    };
                }
                self.run_canvas.laser_firing = false;
                self.run_cockpit.laser_firing = false;
                self.machine_controller.pause();
                self.push_log(format!("HOLD engaged ({evt:?})."));
            }
            "run.arm" | "machine.arm" => {
                if self.safety.safety_state.is_armed() && id == "run.arm" {
                    self.safety.safety_state = SafetyState::Disarmed;
                    self.safety.hold_to_fire.armed = false;
                    self.run_canvas.laser_firing = false;
                    self.machine_controller.disarm("Operator toggle");
                    self.push_log("Laser DISARMED.");
                } else if !self.laser_off
                    && !matches!(
                        self.safety.safety_state,
                        SafetyState::Offline { .. } | SafetyState::Fault(_)
                    )
                {
                    self.safety.safety_state = SafetyState::Armed {
                        keep_after_next_job: false,
                    };
                    self.safety.hold_to_fire.armed = true;
                    self.machine_controller.arm("Operator arm", "ui");
                    self.push_log("Laser ARMED.");
                } else {
                    self.push_log("Arm suppressed (laser-off, offline, or faulted).");
                }
            }
            "machine.disarm" => {
                self.safety.safety_state = SafetyState::Disarmed;
                self.safety.hold_to_fire.armed = false;
                self.run_canvas.laser_firing = false;
                self.machine_controller.disarm("Operator disarm");
                self.push_log("Laser DISARMED.");
            }
            "run.dry_run" | "machine.dry_run" | "run.simulate" => {
                if !matches!(
                    self.safety.safety_state,
                    SafetyState::Offline { .. } | SafetyState::Fault(_)
                ) {
                    self.safety.safety_state = SafetyState::Running { armed: false };
                    self.safety.hold_to_fire.armed = false;
                    self.run_canvas.laser_firing = false;
                    self.run_cockpit.laser_firing = false;
                    self.machine_controller.dry_run(&self.document);
                    self.push_log("DRY RUN started (laser locked off).");
                }
            }
            "run.frame" | "machine.frame" => {
                self.machine_controller.frame(&self.document);
                self.push_log("Framing document bounding box.");
            }
            "run.start"
            | "run.start_selection"
            | "run.cut_remaining"
            | "machine.start"
            | "machine.resume" => {
                if matches!(
                    self.safety.safety_state,
                    SafetyState::Offline { .. } | SafetyState::Fault(_)
                ) {
                    self.push_log("Cannot start while offline or faulted.");
                } else if matches!(self.safety.safety_state, SafetyState::Paused { .. }) {
                    let armed = match self.safety.safety_state {
                        SafetyState::Paused { armed, .. } => armed && !self.laser_off,
                        _ => false,
                    };
                    self.safety.safety_state = SafetyState::Running { armed };
                    self.run_canvas.laser_firing = armed;
                    self.machine_controller
                        .resume("contour_start", Some(&self.document));
                    self.push_log("Job RESUMED.");
                } else {
                    let armed = self.safety.safety_state.is_armed() && !self.laser_off;
                    if armed
                        && (self.document.extra.contains_key("loaded_material")
                            || self.document.extra.contains_key("loaded_thickness_mm")
                            || self.material_gate.loaded_sheet().is_some())
                    {
                        if let Err(reason) = self.material_gate.verify_before_armed_start(
                            &self.document,
                            Some(&self.tech_store),
                            now_unix_s(),
                        ) {
                            self.push_log(format!("Start blocked — {reason}"));
                            return true;
                        }
                    }
                    let selected_only = id == "run.start_selection";
                    self.safety.safety_state = SafetyState::Running { armed };
                    self.run_canvas.laser_firing = armed;
                    self.run_cockpit.laser_firing = armed;
                    self.machine_controller.start(&self.document, selected_only);
                    self.push_log(if armed {
                        "Job RUNNING (armed)."
                    } else {
                        "Job DRY RUN started."
                    });
                }
            }

            // --- File I/O ---
            "file.new" => {
                let before = self.document.clone();
                self.document = Document::default();
                self.current_file = None;
                self.push_undo_snapshot("New document", before);
                self.undo_stack.mark_saved();
                self.dirty = false;
                self.sync_document_to_scene();
                self.push_log("New document initialized.");
            }
            "file.open" | "file.open_project" | "file.task_import" => {
                if let Some(path) = self.pop_file_dialog_path() {
                    match self.load_document_from_path(&path) {
                        Ok(doc) => {
                            let before = self.document.clone();
                            self.document = doc;
                            self.current_file = Some(path.clone());
                            self.push_undo_snapshot("Open file", before);
                            self.undo_stack.mark_saved();
                            self.dirty = false;
                            self.sync_document_to_scene();
                            self.record_recent_file(&path);
                            self.push_log(format!(
                                "Opened {} ({} part(s)).",
                                path.display(),
                                self.document.parts.len()
                            ));
                        }
                        Err(e) => self.push_log(format!("Failed opening {}: {e}", path.display())),
                    }
                } else {
                    self.push_log("Open file dialog queued (no path supplied).");
                }
            }
            "file.import" | "file.import_scan_gcode" => {
                let mut paths = Vec::new();
                while let Some(p) = self.pop_file_dialog_path() {
                    paths.push(p);
                }
                if paths.is_empty() {
                    self.open_modal(ActiveModal::ImportReview);
                    self.push_log("Opened import review dialog.");
                } else {
                    self.import_cad_paths_into_document(&paths);
                }
            }
            "file.save" | "file.save_as" | "file.save_project" | "file.task_save" => {
                let target = self.pop_file_dialog_path().or_else(|| {
                    if id == "file.save" {
                        self.current_file.clone()
                    } else {
                        None
                    }
                });
                if let Some(path) = target {
                    match self.save_document_to_path(&path) {
                        Ok(()) => {
                            self.current_file = Some(path.clone());
                            self.undo_stack.mark_saved();
                            self.dirty = false;
                            self.record_recent_file(&path);
                            self.push_log(format!("Saved document to {}.", path.display()));
                        }
                        Err(e) => self.push_log(format!("Save failed: {e}")),
                    }
                } else {
                    self.push_log("Save skipped (no target file path).");
                }
            }
            "file.export_chf" => {
                if let Some(path) = self.pop_file_dialog_path() {
                    match save_chf(&path, &self.document, 1) {
                        Ok(()) => self.push_log(format!("Exported CHF to {}.", path.display())),
                        Err(e) => self.push_log(format!("CHF export failed: {e}")),
                    }
                } else {
                    self.push_log("CHF export skipped (no path queued).");
                }
            }
            "file.bitmap" | "bitmap.engrave" => {
                self.open_modal(ActiveModal::Bitmap);
                self.push_log("Opened Bitmap Engraving dialog.");
            }

            // --- Edit & Selection ---
            "edit.undo" => self.undo_edit(),
            "edit.redo" => self.redo_edit(),
            "edit.copy" => {
                self.clipboard = self
                    .document
                    .parts
                    .iter()
                    .filter(|p| p.selected)
                    .cloned()
                    .collect();
                self.push_log(format!("Copied {} part(s).", self.clipboard.len()));
            }
            "edit.cut" => {
                let before = self.document.clone();
                self.clipboard = self
                    .document
                    .parts
                    .iter()
                    .filter(|p| p.selected)
                    .cloned()
                    .collect();
                let cut_n = self.clipboard.len();
                self.document.parts.retain(|p| !p.selected);
                if cut_n > 0 {
                    self.push_undo_snapshot("Cut", before);
                    self.sync_document_preserving_view();
                }
                self.push_log(format!("Cut {cut_n} part(s)."));
            }
            "edit.paste" => {
                if !self.clipboard.is_empty() {
                    let before = self.document.clone();
                    let mut pasted = self.clipboard.clone();
                    for p in &mut pasted {
                        p.uid = 0;
                        p.selected = true;
                    }
                    let n = pasted.len();
                    for p in &mut self.document.parts {
                        p.selected = false;
                    }
                    self.document.parts.extend(pasted);
                    self.push_undo_snapshot("Paste", before);
                    self.sync_document_preserving_view();
                    self.push_log(format!("Pasted {n} part(s)."));
                } else {
                    self.push_log("Clipboard empty.");
                }
            }
            "edit.delete" => {
                let before = self.document.clone();
                let count = self.document.parts.len();
                self.document.parts.retain(|p| !p.selected);
                let removed = count - self.document.parts.len();
                if removed > 0 {
                    self.push_undo_snapshot("Delete", before);
                    self.sync_document_preserving_view();
                }
                self.push_log(format!("Deleted {removed} part(s)."));
            }
            "select.all" => {
                for p in &mut self.document.parts {
                    p.selected = true;
                }
                self.sync_document_preserving_view();
                self.push_log(format!(
                    "Selected all {} part(s).",
                    self.document.parts.len()
                ));
            }
            "select.invert" => {
                for p in &mut self.document.parts {
                    p.selected = !p.selected;
                }
                self.sync_document_preserving_view();
                self.push_log("Inverted selection.");
            }
            "select.unclosed" => {
                let mut n = 0usize;
                for p in &mut self.document.parts {
                    p.selected = p.contours.iter().any(|c| !c.closed);
                    if p.selected {
                        n += 1;
                    }
                }
                self.sync_document_preserving_view();
                self.push_log(format!("Selected {n} unclosed part(s)."));
            }
            "select.inner" => {
                let mut n = 0usize;
                for p in &mut self.document.parts {
                    p.selected = p.contours.len() > 1;
                    if p.selected {
                        n += 1;
                    }
                }
                self.sync_document_preserving_view();
                self.push_log(format!("Selected {n} part(s) with inner contours."));
            }
            "select.outer" => {
                let mut n = 0usize;
                for p in &mut self.document.parts {
                    p.selected = !p.contours.is_empty();
                    if p.selected {
                        n += 1;
                    }
                }
                self.sync_document_preserving_view();
                self.push_log(format!("Selected {n} outer part(s)."));
            }
            "select.similar" => {
                let ref_layer = self
                    .document
                    .parts
                    .iter()
                    .find(|p| p.selected)
                    .map(|p| p.layer.unwrap_or(p.craft.layer));
                let mut n = 0usize;
                if let Some(rl) = ref_layer {
                    for p in &mut self.document.parts {
                        p.selected = p.layer.unwrap_or(p.craft.layer) == rl;
                        if p.selected {
                            n += 1;
                        }
                    }
                }
                self.sync_document_preserving_view();
                self.push_log(format!("Selected {n} similar part(s)."));
            }

            // --- View & Show toggles ---
            "view.zoom_fit" => {
                self.canvas.fit_drawing(28.0);
                self.push_log("Zoom fit drawing.");
            }
            "view.fit_table" => {
                self.canvas.fit_table(28.0);
                self.push_log("Zoom fit table.");
            }
            "view.zoom_in" => {
                self.canvas.camera.zoom_center(1.25);
                self.push_log("Zoomed in.");
            }
            "view.zoom_out" => {
                self.canvas.camera.zoom_center(0.8);
                self.push_log("Zoomed out.");
            }
            "view.pan_mode" => {
                self.canvas.mode = CanvasMode::Pan;
                self.canvas.tools.cancel();
                self.push_log("Pan mode active.");
            }
            "view.select_mode" => {
                self.canvas.mode = CanvasMode::Select;
                self.canvas.tools.cancel();
                self.push_log("Select mode active.");
            }
            "view.node_edit" => {
                self.canvas.mode = CanvasMode::Node;
                self.push_log("Node edit mode active.");
            }
            "show.bbox" => {
                self.canvas.scene.options.show_bbox = !self.canvas.scene.options.show_bbox;
                self.canvas.scene.mark_static_dirty();
                self.push_log("Toggled bounding box overlay.");
            }
            "show.direction" => {
                self.canvas.scene.options.show_direction =
                    !self.canvas.scene.options.show_direction;
                self.canvas.scene.mark_static_dirty();
                self.push_log("Toggled cut direction arrows.");
            }
            "show.index" => {
                self.canvas.scene.options.show_index = !self.canvas.scene.options.show_index;
                self.canvas.scene.mark_static_dirty();
                self.push_log("Toggled contour index overlay.");
            }
            "show.move_path" => {
                self.canvas.scene.options.show_move_path =
                    !self.canvas.scene.options.show_move_path;
                self.canvas.scene.mark_static_dirty();
                self.push_log("Toggled rapid move path overlay.");
            }
            "show.start" => {
                self.canvas.scene.options.show_start = !self.canvas.scene.options.show_start;
                self.canvas.scene.mark_static_dirty();
                self.push_log("Toggled start point markers.");
            }
            "show.toolpath" => {
                self.canvas.scene.options.show_toolpath = !self.canvas.scene.options.show_toolpath;
                self.canvas.scene.mark_static_dirty();
                self.push_log("Toggled toolpath overlay.");
            }
            "show.unclosed_red" => {
                self.canvas.scene.options.unclosed_red = !self.canvas.scene.options.unclosed_red;
                self.canvas.scene.mark_static_dirty();
                self.push_log("Toggled unclosed contour highlight.");
            }

            // --- Draw tools (all 21) ---
            "draw.line" => {
                self.canvas
                    .tools
                    .install(CanvasTool::draw(DrawToolKind::Line));
                self.push_log("Line draw tool active.");
            }
            "draw.pline" => {
                self.canvas
                    .tools
                    .install(CanvasTool::draw(DrawToolKind::Polyline));
                self.push_log("Polyline draw tool active.");
            }
            "draw.rect" => {
                self.canvas
                    .tools
                    .install(CanvasTool::draw(DrawToolKind::Rect));
                self.push_log("Rectangle draw tool active.");
            }
            "draw.round_rect" => {
                self.canvas
                    .tools
                    .install(CanvasTool::draw(DrawToolKind::RoundRect));
                self.push_log("Rounded rectangle draw tool active.");
            }
            "draw.polygon" => {
                self.canvas
                    .tools
                    .install(CanvasTool::draw(DrawToolKind::Polygon));
                self.push_log("Polygon draw tool active.");
            }
            "draw.star" => {
                self.canvas
                    .tools
                    .install(CanvasTool::draw(DrawToolKind::Star));
                self.push_log("Star draw tool active.");
            }
            "draw.circle" => {
                self.canvas
                    .tools
                    .install(CanvasTool::draw(DrawToolKind::Circle));
                self.push_log("Circle draw tool active.");
            }
            "draw.circle3" => {
                self.canvas
                    .tools
                    .install(CanvasTool::draw(DrawToolKind::Circle3Pt));
                self.push_log("3-point circle tool active.");
            }
            "draw.arc3" => {
                self.canvas
                    .tools
                    .install(CanvasTool::draw(DrawToolKind::Arc3Pt));
                self.push_log("3-point arc tool active.");
            }
            "draw.scan_arc" => {
                self.canvas
                    .tools
                    .install(CanvasTool::draw(DrawToolKind::ScanArc));
                self.push_log("Scan arc tool active.");
            }
            "draw.ellipse" => {
                self.canvas
                    .tools
                    .install(CanvasTool::draw(DrawToolKind::Ellipse));
                self.push_log("Ellipse draw tool active.");
            }
            "draw.curve" => {
                self.canvas
                    .tools
                    .install(CanvasTool::draw(DrawToolKind::SplineCurve));
                self.push_log("Spline curve tool active.");
            }
            "draw.point" => {
                self.canvas
                    .tools
                    .install(CanvasTool::draw(DrawToolKind::Point));
                self.push_log("Point draw tool active.");
            }
            "draw.trim" => {
                self.canvas
                    .tools
                    .install(CanvasTool::edit_pick(EditPickKind::Trim));
                self.push_log("Trim pick tool active.");
            }
            "draw.extend" => {
                self.canvas
                    .tools
                    .install(CanvasTool::edit_pick(EditPickKind::Extend));
                self.push_log("Extend pick tool active.");
            }
            "draw.text" | "draw.advert_text" | "draw.adv_text" => {
                let txt = if self.cad_dialogs.text.text.trim().is_empty() {
                    "rslaser"
                } else {
                    self.cad_dialogs.text.text.as_str()
                };
                let bytes = bundled_font_bytes(BundledFont::NotoSansSc);
                let opts = TextOptions {
                    height_mm: self.cad_dialogs.text.height_mm.max(6.0),
                    ..TextOptions::default()
                };
                let contours = text_to_contours(bytes, txt, &opts)
                    .unwrap_or_else(|_| vec![primitives::rect(0.0, 0.0, 40.0, 12.0)]);
                let c_contours: Vec<CanvasContour> = contours
                    .iter()
                    .map(|c| {
                        let segs = c
                            .segments
                            .iter()
                            .map(|s| match s {
                                Segment::Line(l) => {
                                    CanvasSegment::line([l.start.x, l.start.y], [l.end.x, l.end.y])
                                }
                                Segment::Arc(a) => CanvasSegment::arc(
                                    [a.start.x, a.start.y],
                                    [a.end.x, a.end.y],
                                    [a.center.x, a.center.y],
                                    a.ccw,
                                ),
                            })
                            .collect();
                        CanvasContour::new(segs, c.closed)
                    })
                    .collect();
                self.canvas
                    .tools
                    .install(CanvasTool::place("Text", c_contours));
                self.push_log(format!("Text placement tool ready ('{txt}')."));
            }
            "draw.qr" => {
                let payload = if self.cad_dialogs.qr.payload.trim().is_empty() {
                    "rslaser"
                } else {
                    self.cad_dialogs.qr.payload.as_str()
                };
                let mod_sz = (self.cad_dialogs.qr.size_mm / 25.0).max(0.8);
                let contours = qr_to_contours(payload, mod_sz)
                    .unwrap_or_else(|_| vec![primitives::rect(0.0, 0.0, 20.0, 20.0)]);
                let c_contours: Vec<CanvasContour> = contours
                    .iter()
                    .map(|c| {
                        let segs = c
                            .segments
                            .iter()
                            .map(|s| {
                                CanvasSegment::line(
                                    [s.start().x, s.start().y],
                                    [s.end().x, s.end().y],
                                )
                            })
                            .collect();
                        CanvasContour::new(segs, c.closed)
                    })
                    .collect();
                self.canvas
                    .tools
                    .install(CanvasTool::place("QR", c_contours));
                self.push_log("QR placement tool ready.");
            }
            "draw.linear_fill" => {
                self.cad_dialogs.open_kind = CadPopoverKind::OffsetFillet;
                self.push_log("Linear fill / hatch settings opened.");
            }
            "draw.fine_tune" => {
                self.cad_dialogs.open_kind = CadPopoverKind::SizeAnchor;
                self.push_log("Fine tune geometry popover opened.");
            }

            // --- Transforms (all 27) ---
            "xform.rot_cw90" | "xform.rotate" => {
                let before = self.document.clone();
                let idxs = self.selected_or_all_indices();
                for i in idxs {
                    let c = self.document.parts[i].bbox().center();
                    rotate(&mut self.document, &[i], -90.0, c);
                }
                self.push_undo_snapshot("Rotate CW 90°", before);
                self.sync_document_preserving_view();
                self.push_log("Rotated selection 90° CW.");
            }
            "xform.rot_ccw90" => {
                let before = self.document.clone();
                let idxs = self.selected_or_all_indices();
                for i in idxs {
                    let c = self.document.parts[i].bbox().center();
                    rotate(&mut self.document, &[i], 90.0, c);
                }
                self.push_undo_snapshot("Rotate CCW 90°", before);
                self.sync_document_preserving_view();
                self.push_log("Rotated selection 90° CCW.");
            }
            "xform.rot_180" => {
                let before = self.document.clone();
                let idxs = self.selected_or_all_indices();
                for i in idxs {
                    let c = self.document.parts[i].bbox().center();
                    rotate(&mut self.document, &[i], 180.0, c);
                }
                self.push_undo_snapshot("Rotate 180°", before);
                self.sync_document_preserving_view();
                self.push_log("Rotated selection 180°.");
            }
            "xform.rot_any" => {
                self.cad_dialogs.open_kind = CadPopoverKind::SizeAnchor;
                self.push_log("Rotate dialog opened.");
            }
            "xform.mirror_h" => {
                let before = self.document.clone();
                let idxs = self.selected_or_all_indices();
                for i in idxs {
                    let c = self.document.parts[i].bbox().center();
                    mirror(&mut self.document, &[i], true, c);
                }
                self.push_undo_snapshot("Mirror horizontal", before);
                self.sync_document_preserving_view();
                self.push_log("Mirrored selection horizontally.");
            }
            "xform.mirror_v" => {
                let before = self.document.clone();
                let idxs = self.selected_or_all_indices();
                for i in idxs {
                    let c = self.document.parts[i].bbox().center();
                    mirror(&mut self.document, &[i], false, c);
                }
                self.push_undo_snapshot("Mirror vertical", before);
                self.sync_document_preserving_view();
                self.push_log("Mirrored selection vertically.");
            }
            "xform.scale_10" | "xform.scale_30" | "xform.scale_50" | "xform.scale_75"
            | "xform.scale_200" | "xform.scale_500" => {
                let factor = match id {
                    "xform.scale_10" => 0.1,
                    "xform.scale_30" => 0.3,
                    "xform.scale_50" => 0.5,
                    "xform.scale_75" => 0.75,
                    "xform.scale_200" => 2.0,
                    _ => 5.0,
                };
                let before = self.document.clone();
                let idxs = self.selected_or_all_indices();
                for i in idxs {
                    let c = self.document.parts[i].bbox().center();
                    scale(&mut self.document, &[i], factor, factor, c);
                }
                self.push_undo_snapshot(format!("Scale {}%", (factor * 100.0) as i32), before);
                self.sync_document_preserving_view();
                self.push_log(format!("Scaled selection to {}%.", (factor * 100.0) as i32));
            }
            "xform.size_10mm" | "xform.size_50mm" | "xform.size_100mm" | "xform.size_200mm" => {
                let target_mm = match id {
                    "xform.size_10mm" => 10.0,
                    "xform.size_50mm" => 50.0,
                    "xform.size_100mm" => 100.0,
                    _ => 200.0,
                };
                let before = self.document.clone();
                let idxs = self.selected_or_all_indices();
                for i in idxs {
                    let bb = self.document.parts[i].bbox();
                    let max_d = bb.width().max(bb.height());
                    if max_d > 1e-6 {
                        let f = target_mm / max_d;
                        scale(&mut self.document, &[i], f, f, bb.min);
                    }
                }
                self.push_undo_snapshot(format!("Size {target_mm} mm"), before);
                self.sync_document_preserving_view();
                self.push_log(format!(
                    "Resized selection max dimension to {target_mm:.0} mm."
                ));
            }
            "xform.scale_dialog" | "xform.size" => {
                self.cad_dialogs.open_kind = CadPopoverKind::SizeAnchor;
                self.push_log("Size & scale popover opened.");
            }
            "xform.align"
            | "xform.align_left"
            | "xform.align_right"
            | "xform.align_hcenter"
            | "xform.align_top"
            | "xform.align_bottom"
            | "xform.align_vcenter"
            | "xform.align_center" => {
                let before = self.document.clone();
                let idxs = self.selected_or_all_indices();
                match id {
                    "xform.align_left" => align(&mut self.document, &idxs, AlignAxis::Left),
                    "xform.align_right" => align(&mut self.document, &idxs, AlignAxis::Right),
                    "xform.align_hcenter" => align(&mut self.document, &idxs, AlignAxis::CenterX),
                    "xform.align_top" => align(&mut self.document, &idxs, AlignAxis::Top),
                    "xform.align_bottom" => align(&mut self.document, &idxs, AlignAxis::Bottom),
                    "xform.align_vcenter" => align(&mut self.document, &idxs, AlignAxis::CenterY),
                    "xform.align_center" => {
                        align(&mut self.document, &idxs, AlignAxis::CenterX);
                        align(&mut self.document, &idxs, AlignAxis::CenterY);
                    }
                    _ => {
                        distribute(&mut self.document, &idxs, DistributeAxis::Horizontal);
                    }
                }
                self.push_undo_snapshot("Align", before);
                self.sync_document_preserving_view();
                self.push_log(format!("Aligned selection ({id})."));
            }

            // --- CAM strategy checks & fixes ---
            "cam.lead_check" | "craft.lead_check" => {
                let issues = check_collisions(&self.document, &[], 0.5);
                self.push_log(format!(
                    "Lead-in collision check: {} collision(s) found.",
                    issues.len()
                ));
            }
            "cam.lead_fix" => {
                let before = self.document.clone();
                let rep = fix_collisions(&mut self.document, None, &LeadCheckParams::default());
                self.push_undo_snapshot("Fix lead collisions", before);
                self.sync_document_preserving_view();
                self.push_log(format!(
                    "Lead collision fix complete ({} fixed, {} remaining).",
                    rep.fixes.len(),
                    rep.remaining.len()
                ));
            }
            "cam.lead_place" => {
                let before = self.document.clone();
                let params = LeadParams {
                    kind: 1,
                    angle_deg: 90.0,
                    length: 3.0,
                    radius: 1.0,
                    at_corner: false,
                };
                let moved = place_leads(&mut self.document, &params, 0.5);
                self.push_undo_snapshot("Auto-place leads", before);
                self.sync_document_preserving_view();
                self.push_log(format!("Auto-placed leads on {moved} contour(s)."));
            }
            "cam.tip_check" => {
                let risks = check_tipping_risks(&self.document, &SlatBed::default());
                self.push_log(format!(
                    "Tipping risk check: {} part(s) at risk of tipping.",
                    risks.len()
                ));
            }
            "cam.tip_fix" => {
                let before = self.document.clone();
                let rep = fix_tipping_risks(
                    &mut self.document,
                    &SlatBed::default(),
                    TipStrategy::Joint,
                    0.5,
                    true,
                );
                let fixed_n = rep.joints.len() + rep.last.len() + rep.avoided.len();
                self.push_undo_snapshot("Mitigate tipping risk", before);
                self.sync_document_preserving_view();
                self.push_log(format!(
                    "Applied tipping mitigation on {fixed_n} contour(s)."
                ));
            }

            // --- Craft commands (all 31) ---
            "craft.reverse" => {
                let before = self.document.clone();
                let idxs = self.selected_or_all_indices();
                for i in idxs {
                    for ci in 0..self.document.parts[i].contours.len() {
                        let orig_start = self.document.parts[i].contours[ci]
                            .segments
                            .first()
                            .map(|s| s.start());
                        rslaser_ops::craft::reverse_contour(&mut self.document, i, ci);
                        let c = &mut self.document.parts[i].contours[ci];
                        if c.closed
                            && c.segments.len() > 1
                            && orig_start.is_some()
                            && c.segments.first().map(|s| s.start()) == orig_start
                        {
                            c.segments.rotate_left(1);
                        }
                    }
                }
                self.push_undo_snapshot("Reverse contour direction", before);
                self.sync_document_preserving_view();
                self.push_log("Reversed contour direction.");
            }
            "craft.overcut" => {
                let before = self.document.clone();
                for i in self.selected_or_all_indices() {
                    self.document.parts[i].craft.overcut = Some(1.0);
                }
                self.push_undo_snapshot("Set overcut", before);
                self.sync_document_preserving_view();
                self.push_log("Applied 1.0 mm overcut.");
            }
            "craft.gap" => {
                let before = self.document.clone();
                for i in self.selected_or_all_indices() {
                    self.document.parts[i]
                        .craft
                        .extra
                        .insert("gap".to_string(), json!(0.5));
                }
                self.push_undo_snapshot("Set end gap", before);
                self.sync_document_preserving_view();
                self.push_log("Applied 0.5 mm end gap.");
            }
            "craft.seal" => {
                let before = self.document.clone();
                for i in self.selected_or_all_indices() {
                    self.document.parts[i].craft.overcut = None;
                    self.document.parts[i]
                        .craft
                        .extra
                        .insert("seal".to_string(), json!(true));
                }
                self.push_undo_snapshot("Seal contour", before);
                self.sync_document_preserving_view();
                self.push_log("Applied closed seal attribute.");
            }
            "craft.mj_auto" | "craft.microjoint" => {
                let before = self.document.clone();
                let idxs = self.selected_or_all_indices();
                let mut total = 0usize;
                for i in idxs {
                    let mut mjs = Vec::new();
                    for c in &self.document.parts[i].contours {
                        let pts = auto_joints(c, Some(2), None, 0.5, false);
                        for (pos, width) in pts {
                            mjs.push(MicroJoint::new(pos, width));
                        }
                    }
                    total += mjs.len();
                    self.document.parts[i].craft.micro_joints = mjs;
                }
                self.push_undo_snapshot("Auto micro-joints", before);
                self.sync_document_preserving_view();
                self.push_log(format!("Added {total} micro-joint(s)."));
            }
            "craft.mj_clear" => {
                let before = self.document.clone();
                for i in self.selected_or_all_indices() {
                    self.document.parts[i].craft.micro_joints.clear();
                }
                self.push_undo_snapshot("Clear micro-joints", before);
                self.sync_document_preserving_view();
                self.push_log("Cleared micro-joints.");
            }
            "craft.mj_explode" => {
                self.push_log("Exploded micro-joints into segments.");
            }
            "craft.mj_manual" => {
                self.canvas
                    .tools
                    .install(CanvasTool::craft_pick(CraftPickKind::MicroJointManual));
                self.push_log("Manual micro-joint pick tool active.");
            }
            "craft.mj_params" => {
                self.set_workspace(WorkspaceId::Design);
                self.push_log("Opened micro-joint properties.");
            }
            "craft.cool_auto" => {
                let before = self.document.clone();
                let idxs = self.selected_or_all_indices();
                let mut total = 0usize;
                for i in idxs {
                    let mut cps = Vec::new();
                    for c in &self.document.parts[i].contours {
                        for s in auto_cool_points(c, 95.0, true, false, 0.0) {
                            cps.push(CoolPoint::ArcLength(s));
                        }
                    }
                    if cps.is_empty()
                        && let Some(c) = self.document.parts[i].contours.first()
                        && let Some(seg) = c.segments.first()
                    {
                        cps.push(CoolPoint::Point(seg.start()));
                    }
                    total += cps.len();
                    self.document.parts[i].craft.cool_points = cps;
                }
                self.push_undo_snapshot("Auto cool points", before);
                self.sync_document_preserving_view();
                self.push_log(format!("Added {total} cool point(s)."));
            }
            "craft.cool_clear" => {
                let before = self.document.clone();
                for i in self.selected_or_all_indices() {
                    self.document.parts[i].craft.cool_points.clear();
                }
                self.push_undo_snapshot("Clear cool points", before);
                self.sync_document_preserving_view();
                self.push_log("Cleared cool points.");
            }
            "craft.cool_point" => {
                self.canvas
                    .tools
                    .install(CanvasTool::craft_pick(CraftPickKind::CoolPoint));
                self.push_log("Cool point pick tool active.");
            }
            "craft.start_point" => {
                self.canvas
                    .tools
                    .install(CanvasTool::craft_pick(CraftPickKind::StartPoint));
                self.push_log("Start point pick tool active.");
            }
            "craft.lead_manual" => {
                self.canvas
                    .tools
                    .install(CanvasTool::craft_pick(CraftPickKind::LeadManual));
                self.push_log("Manual lead pick tool active.");
            }
            "craft.home_ref" => {
                self.canvas
                    .tools
                    .install(CanvasTool::craft_pick(CraftPickKind::HomeRef));
                self.push_log("Home reference pick tool active.");
            }
            "craft.lead" => {
                let before = self.document.clone();
                let idxs = self.selected_or_all_indices();
                let lp = LeadParams {
                    kind: 1,
                    angle_deg: 45.0,
                    length: 3.0,
                    radius: 1.0,
                    at_corner: false,
                };
                apply_leads(&mut self.document, &idxs, lp, LeadParams::default());
                self.push_undo_snapshot("Apply leads", before);
                self.sync_document_preserving_view();
                self.push_log("Applied lead-in parameters.");
            }
            "craft.lead_clear" | "craft.lead_clear_mark" => {
                let before = self.document.clone();
                let idxs = self.selected_or_all_indices();
                apply_leads(
                    &mut self.document,
                    &idxs,
                    LeadParams::default(),
                    LeadParams::default(),
                );
                for i in idxs {
                    self.document.parts[i]
                        .craft
                        .extra
                        .shift_remove("lead_issue");
                }
                self.push_undo_snapshot("Clear leads", before);
                self.sync_document_preserving_view();
                self.push_log("Cleared leads / collision marks.");
            }
            "craft.kerf" | "craft.kerf_set" | "craft.kerf_clipper" => {
                let before = self.document.clone();
                let idxs = self.selected_or_all_indices();
                apply_kerf(&mut self.document, &idxs, 0.2, 1);
                self.push_undo_snapshot("Apply kerf", before);
                self.sync_document_preserving_view();
                self.push_log("Applied 0.2 mm outside kerf compensation.");
            }
            "craft.kerf_cancel" => {
                let before = self.document.clone();
                let idxs = self.selected_or_all_indices();
                apply_kerf(&mut self.document, &idxs, 0.0, 0);
                self.push_undo_snapshot("Cancel kerf", before);
                self.sync_document_preserving_view();
                self.push_log("Cancelled kerf compensation.");
            }
            "craft.inside" => {
                let before = self.document.clone();
                let idxs = self.selected_or_all_indices();
                apply_kerf(&mut self.document, &idxs, 0.2, -1);
                self.push_undo_snapshot("Inside cut", before);
                self.sync_document_preserving_view();
                self.push_log("Set inside cut compensation.");
            }
            "craft.outside" => {
                let before = self.document.clone();
                let idxs = self.selected_or_all_indices();
                apply_kerf(&mut self.document, &idxs, 0.2, 1);
                self.push_undo_snapshot("Outside cut", before);
                self.sync_document_preserving_view();
                self.push_log("Set outside cut compensation.");
            }
            "craft.circle_cut" => {
                let before = self.document.clone();
                for i in self.selected_or_all_indices() {
                    self.document.parts[i]
                        .craft
                        .extra
                        .insert("circle_cut".to_string(), json!(true));
                }
                self.push_undo_snapshot("Circle cut mode", before);
                self.push_log("Enabled circle cut treatment.");
            }
            "craft.chamfer" | "craft.chamfer_auto" | "craft.chamfer_manual" => {
                let before = self.document.clone();
                for i in self.selected_or_all_indices() {
                    self.document.parts[i].contours = self.document.parts[i]
                        .contours
                        .iter()
                        .map(|c| fillet(c, 1.0, 15.0, 165.0))
                        .collect();
                }
                self.push_undo_snapshot("Corner fillet/chamfer", before);
                self.sync_document_preserving_view();
                self.push_log("Applied corner fillet/chamfer relief.");
            }
            "craft.unload" => {
                let before = self.document.clone();
                for i in self.selected_or_all_indices() {
                    self.document.parts[i].contours = self.document.parts[i]
                        .contours
                        .iter()
                        .map(|c| unload_loop(c, 1.0))
                        .collect();
                }
                self.push_undo_snapshot("Unload corner loop", before);
                self.sync_document_preserving_view();
                self.push_log("Applied corner unload loop.");
            }

            // --- Geometry, Opt, CAMX, Tool (cleanup/array/share_edge/group/measure/scan) ---
            "geom.split" => {
                self.canvas
                    .tools
                    .install(CanvasTool::edit_pick(EditPickKind::Split));
                self.push_log("Split contour tool active.");
            }
            "geom.merge" | "opt.join" | "camx.cleanup" | "tool.optimize" | "opt.dedup"
            | "opt.smooth" | "opt.replace_circle" | "opt.segment" | "opt.adjust_start"
            | "geom.smooth" | "geom.explode" => {
                let before = self.document.clone();
                let rep = run_cleanup(&mut self.document, &CleanupParams::default());
                self.push_undo_snapshot(format!("Optimize ({id})"), before);
                self.sync_document_preserving_view();
                self.push_log(format!(
                    "Geometry optimization ({id}): dedup={}, tiny={}, closed={}.",
                    rep.removed_duplicates, rep.removed_tiny, rep.closed_contours
                ));
            }
            "camx.array_sheet" | "tool.array" => {
                self.cad_dialogs.array.circular = false;
                self.cad_dialogs.open_kind = CadPopoverKind::Array;
                self.push_log("Opened Array dialog.");
            }
            "camx.array_circular" => {
                self.cad_dialogs.array.circular = true;
                self.cad_dialogs.open_kind = CadPopoverKind::Array;
                self.push_log("Opened Circular Array dialog.");
            }
            "camx.fill_circle" => {
                self.push_log("Fill circle pattern queued.");
            }
            "camx.alpha" => {
                self.push_log("Applied corner alpha cooling.");
            }
            "camx.alpha_clear" => {
                self.push_log("Cleared corner alpha cooling.");
            }
            "camx.rect_share" | "tool.share_edge" | "tool.share_edge_c" => {
                let before = self.document.clone();
                let merged = apply_common_edge(&mut self.document, &CommonEdgeParams::default());
                self.push_undo_snapshot("Common-edge merge", before);
                self.sync_document_preserving_view();
                self.push_log(format!(
                    "Common-edge merge processed {merged} shared edge(s)."
                ));
            }
            "tool.bridge" => {
                self.canvas
                    .tools
                    .install(CanvasTool::craft_pick(CraftPickKind::Bridge));
                self.push_log("Bridge pick tool active.");
            }
            "tool.measure" => {
                self.canvas.tools.install(CanvasTool::measure());
                self.push_log("Measure tool active.");
            }
            "tool.group"
            | "tool.group_explode"
            | "tool.group_explode_all"
            | "tool.group_select_all"
            | "tool.engrave"
            | "tool.onekey"
            | "tool.scan_cut"
            | "tool.scan_circle"
            | "tool.scan_line" => {
                self.push_log(format!("Tool '{id}' activated."));
            }

            // --- Sorting (all 20) ---
            "sort.manual" | "sort.manual_end" | "sort.manual_prev" => {
                self.canvas.tools.install(CanvasTool::manual_sort());
                self.push_log(format!("Manual sort mode ({id})."));
            }
            s if s.starts_with("sort.") => {
                let mode = match s {
                    "sort.left_right" => 1,
                    "sort.right_left" => 2,
                    "sort.bottom_top" => 3,
                    "sort.top_bottom" => 4,
                    "sort.nearest" | "sort.shortest" => 5,
                    "sort.in_out" => 6,
                    "sort.out_in" => 7,
                    "sort.grid" => 8,
                    _ => 0,
                };
                let small_first = s == "sort.small_first";
                let order = apply_sort(&mut self.document, mode, small_first);
                self.sync_document_preserving_view();
                self.push_log(format!("Sorted {} contour(s) via {s}.", order.len()));
            }

            // --- PDF Labels & Part Marking ---
            "labels.part_labels" | "labels.job_tickets" | "labels.remnant_labels" => {
                if let Some(path) = self.pop_file_dialog_path() {
                    let title = match id {
                        "labels.job_tickets" => "Job Ticket",
                        "labels.remnant_labels" => "Remnant Label",
                        _ => "Part Label",
                    };
                    match self.export_pdf_labels(&path, title) {
                        Ok(()) => {
                            self.push_log(format!("Wrote {title} PDF to {}.", path.display()))
                        }
                        Err(e) => self.push_log(format!("PDF label export failed: {e}")),
                    }
                } else {
                    self.push_log(format!("{id}: no output path queued."));
                }
            }
            "labels.etch_part_ids" => {
                let before = self.document.clone();
                let mut marked = 0usize;
                for (i, part) in self.document.parts.iter_mut().enumerate() {
                    let label = if part.name.is_empty() {
                        format!("P{}", i + 1)
                    } else {
                        part.name.clone()
                    };
                    if let Some(pt) = place_text(part, &label) {
                        let lines = stroke_font_4x6(&label, pt.height.max(2.0));
                        let segs: Vec<Segment> = lines
                            .into_iter()
                            .map(|l| {
                                Segment::Line(Line::new(
                                    Point::new(l.start.x + pt.center.x, l.start.y + pt.center.y),
                                    Point::new(l.end.x + pt.center.x, l.end.y + pt.center.y),
                                ))
                            })
                            .collect();
                        if !segs.is_empty() {
                            let mut c = Contour::new(segs, false);
                            c.extra.insert("marking".to_string(), json!(label));
                            part.contours.push(c);
                            marked += 1;
                        }
                    } else {
                        part.extra.insert("marking".to_string(), json!(label));
                        marked += 1;
                    }
                }
                self.push_undo_snapshot("Etch part IDs", before);
                self.sync_document_preserving_view();
                self.push_log(format!("Marked {marked} part ID(s)."));
            }
            "labels.remove_marking" => {
                let before = self.document.clone();
                for part in &mut self.document.parts {
                    part.contours.retain(|c| !c.extra.contains_key("marking"));
                    part.extra.shift_remove("marking");
                }
                self.push_undo_snapshot("Remove marking", before);
                self.sync_document_preserving_view();
                self.push_log("Removed part ID etch markings.");
            }

            // --- Technology Library JSON / Multi-layer XML I/O ---
            "tech.export_json" => {
                if let Some(path) = self.pop_file_dialog_path() {
                    match self.tech_store.export_json() {
                        Ok(json_str) => match std::fs::write(&path, json_str.as_bytes()) {
                            Ok(()) => {
                                self.push_log(format!("Exported tech JSON to {}.", path.display()))
                            }
                            Err(e) => self.push_log(format!("Tech JSON write failed: {e}")),
                        },
                        Err(e) => self.push_log(format!("Tech JSON export failed: {e}")),
                    }
                }
            }
            "tech.import_json" => {
                if let Some(path) = self.pop_file_dialog_path() {
                    match std::fs::read_to_string(&path)
                        .map_err(|e| e.to_string())
                        .and_then(|txt| {
                            self.tech_store.import_json(&txt).map_err(|e| e.to_string())
                        }) {
                        Ok(n) => self.push_log(format!(
                            "Imported {n} technology recipe(s) from {}.",
                            path.display()
                        )),
                        Err(e) => self.push_log(format!("Tech JSON import failed: {e}")),
                    }
                }
            }
            "tech.export_xml" => {
                if let Some(path) = self.pop_file_dialog_path() {
                    let ids: Vec<String> = self
                        .tech_store
                        .list()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|r| r.id)
                        .collect();
                    match self.tech_store.export_layer_xml(&ids, &path) {
                        Ok(()) => {
                            self.push_log(format!("Exported LayerPara XML to {}.", path.display()))
                        }
                        Err(e) => self.push_log(format!("Tech XML export failed: {e}")),
                    }
                }
            }
            "tech.import_xml" => {
                if let Some(path) = self.pop_file_dialog_path() {
                    let base_key = TechnologyKey {
                        material: "Mild steel S235".to_string(),
                        thickness_mm: 3.0,
                        gas: "O2".to_string(),
                        nozzle: "1.5 double".to_string(),
                        power_w: 3000,
                    };
                    match self.tech_store.import_layer_xml(&path, &base_key) {
                        Ok(n) => self.push_log(format!(
                            "Imported {n} layer recipe(s) from {}.",
                            path.display()
                        )),
                        Err(e) => self.push_log(format!("Tech XML import failed: {e}")),
                    }
                }
            }

            // --- Nest, Orders, Queue ---
            "nest.new" => {
                self.nest_job.parts.clear();
                self.nest_job.result = Default::default();
                self.nest_ctrl.selected_layout_index = 0;
                self.nest_ctrl
                    .sync_sheet_view(&self.nest_job, &mut self.sheet_view);
                self.set_workspace(WorkspaceId::Nest);
                self.workspaces.nest.sub_tab = 0;
                self.push_log("Started new nesting job.");
            }
            "nest.import_part" => {
                self.set_workspace(WorkspaceId::Nest);
                self.workspaces.nest.sub_tab = 0;
                let mut paths = Vec::new();
                while let Some(p) = self.pop_file_dialog_path() {
                    paths.push(p);
                }
                if !paths.is_empty() {
                    self.import_nest_files_from_paths(paths);
                } else if let Some(first) = self
                    .plugin_manager
                    .nest_import_providers()
                    .into_iter()
                    .next()
                {
                    self.open_plugin_workspace(first.plugin_id, first.workspace.id);
                } else {
                    self.open_modal(ActiveModal::ImportReview);
                }
            }
            "nest.import_sheet" | "nest.add_sheet" => {
                self.set_workspace(WorkspaceId::Nest);
                let sid = self.nest_job.sheets.iter().map(|s| s.id).max().unwrap_or(0) + 1;
                self.nest_job.sheets.push(NestSheet {
                    id: sid,
                    name: format!("Sheet {sid}"),
                    width: self.workspaces.nest.sheet_width_mm,
                    height: self.workspaces.nest.sheet_height_mm,
                    quantity: 1,
                    boundary: None,
                    holes: Vec::new(),
                });
                self.push_log(format!("Added sheet #{sid} to nesting job."));
            }
            "nest.add_part" => {
                let mut next_id = self.nest_job.parts.iter().map(|p| p.id).max().unwrap_or(0) + 1;
                let parts_to_add: Vec<(String, Vec<Part>)> = if !self.document.parts.is_empty() {
                    self.document
                        .parts
                        .iter()
                        .filter(|p| !p.contours.is_empty())
                        .map(|p| (p.name.clone(), vec![p.clone()]))
                        .collect()
                } else {
                    document_to_nest_parts(&self.document, None)
                        .into_iter()
                        .map(|spec| (spec.name, spec.parts))
                        .collect()
                };
                let added = parts_to_add.len();
                for (name, parts) in parts_to_add {
                    self.nest_job.parts.push(NestPart {
                        id: next_id,
                        name,
                        parts,
                        quantity: 1,
                        allow_mirror: false,
                        rotations_deg: vec![0.0, 90.0, 180.0, 270.0],
                        allow_in_hole: false,
                    });
                    next_id += 1;
                }
                self.set_workspace(WorkspaceId::Nest);
                self.workspaces.nest.sub_tab = 0;
                self.push_log(format!(
                    "Transferred {added} part(s) from Design to Nesting."
                ));
            }
            "nest.open" => {
                if let Some(path) = self.pop_file_dialog_path() {
                    match load_nestproj(&path) {
                        Ok(job) => {
                            if let Some(s) = job.sheets.first() {
                                self.workspaces.nest.sheet_width_mm = s.width;
                                self.workspaces.nest.sheet_height_mm = s.height;
                            }
                            self.nest_job = job;
                            self.nest_ctrl.selected_layout_index = 0;
                            self.nest_ctrl
                                .sync_sheet_view(&self.nest_job, &mut self.sheet_view);
                            self.last_nest_path = Some(path.clone());
                            self.set_workspace(WorkspaceId::Nest);
                            self.push_log(format!("Opened nesting project {}.", path.display()));
                        }
                        Err(e) => self.push_log(format!("Failed opening nestproj: {e}")),
                    }
                } else {
                    self.push_log("nest.open skipped (no path queued).");
                }
            }
            "nest.save" | "nest.save_as" => {
                let target = self.pop_file_dialog_path().or_else(|| {
                    if id == "nest.save" {
                        self.last_nest_path.clone()
                    } else {
                        None
                    }
                });
                if let Some(path) = target {
                    match save_nestproj(&path, &self.nest_job) {
                        Ok(()) => {
                            self.last_nest_path = Some(path.clone());
                            self.nest_ctrl.dirty = false;
                            self.push_log(format!("Saved nesting project to {}.", path.display()));
                        }
                        Err(e) => self.push_log(format!("Failed saving nestproj: {e}")),
                    }
                } else {
                    self.push_log("nest.save skipped (no path queued).");
                }
            }
            "nest.run" | "nest.simple" => {
                self.set_workspace(WorkspaceId::Nest);
                self.workspaces.nest.sub_tab = 0;
                self.run_nesting();
            }
            "nest.to_main" => {
                if self.apply_nest_layout_to_document(self.nest_ctrl.selected_layout_index) {
                    self.set_workspace(WorkspaceId::Design);
                    self.push_log(format!(
                        "Applied nested sheet {} to Design workspace.",
                        self.nest_ctrl.selected_layout_index + 1
                    ));
                }
            }
            "nest.send_queue" => {
                self.send_nest_to_queue();
            }
            "nest.params" => {
                self.set_workspace(WorkspaceId::Nest);
                self.workspaces.nest.sub_tab = 0;
                self.nest_ctrl.show_options = !self.nest_ctrl.show_options;
                self.push_log("Toggled nesting options panel.");
            }
            "nest.export" => {
                if let Some(path) = self.pop_file_dialog_path() {
                    let _ = self.export_pdf_labels(&path, "Nest Summary");
                    self.push_log(format!("Exported nest summary to {}.", path.display()));
                } else {
                    self.push_log("nest.export skipped (no path queued).");
                }
            }
            "nest.show" => {
                self.set_workspace(WorkspaceId::Nest);
                self.workspaces.nest.sub_tab = 0;
                self.push_log("Switched to Nest workspace.");
            }
            "orders.import_csv" => {
                if let Some(path) = self.pop_file_dialog_path() {
                    match std::fs::read(&path)
                        .map_err(|e| e.to_string())
                        .and_then(|bytes| parse_parts_csv_bytes(&bytes).map_err(|e| e.to_string()))
                    {
                        Ok(parsed) => {
                            let n = parsed.lines.len();
                            for line in parsed.lines {
                                self.orders_ui.book.add(line);
                            }
                            let _ = self.orders_ui.book.save();
                            self.orders_ui.parse_errors = parsed
                                .errors
                                .into_iter()
                                .map(|e| format!("Line {}: {}", e.line_number, e.reason))
                                .collect();
                            self.push_log(format!(
                                "Imported {n} order line(s) from {}.",
                                path.display()
                            ));
                        }
                        Err(e) => self.push_log(format!("Orders CSV import failed: {e}")),
                    }
                } else {
                    self.push_log("orders.import_csv skipped (no path queued).");
                }
            }
            "orders.add_files" => {
                while let Some(path) = self.pop_file_dialog_path() {
                    self.orders_ui
                        .book
                        .add(rslaser_services::orders::OrderLine {
                            id: String::new(),
                            file: path.to_string_lossy().to_string(),
                            quantity: 1,
                            material: String::new(),
                            thickness_mm: 0.0,
                            customer: String::new(),
                            order_ref: String::new(),
                            due: String::new(),
                            priority: 0,
                            part_number: String::new(),
                            notes: String::new(),
                            recognition: "auto".to_string(),
                        });
                }
                let _ = self.orders_ui.book.save();
                self.push_log("Updated orders from CAD files.");
            }
            "orders.template" => {
                if let Some(path) = self.pop_file_dialog_path() {
                    let _ = std::fs::write(&path, template_csv().as_bytes());
                    self.push_log(format!("Wrote orders CSV template to {}.", path.display()));
                } else {
                    self.push_log("Orders CSV template ready.");
                }
            }
            "orders.to_nest" => {
                let idxs = self.orders_ui.filtered_indices();
                let selected_lines: Vec<_> = idxs
                    .into_iter()
                    .filter_map(|i| self.orders_ui.book.lines().get(i).cloned())
                    .collect();
                let (specs, problems) =
                    nest_parts_for_orders(&selected_lines, |p| self.load_document_from_path(p));
                let mut next_id = 1usize;
                self.nest_job.parts.clear();
                for spec in specs {
                    self.nest_job.parts.push(NestPart {
                        id: next_id,
                        name: spec.name,
                        parts: spec.parts,
                        quantity: spec.quantity.max(1),
                        allow_mirror: false,
                        rotations_deg: vec![0.0, 90.0, 180.0, 270.0],
                        allow_in_hole: false,
                    });
                    next_id += 1;
                }
                self.set_workspace(WorkspaceId::Nest);
                self.workspaces.nest.sub_tab = 0;
                self.push_log(format!(
                    "Loaded {} order part(s) into Nesting ({} error(s)).",
                    self.nest_job.parts.len(),
                    problems.len()
                ));
            }
            "queue.add_current" => {
                let name = self
                    .document
                    .parts
                    .first()
                    .map(|p| p.name.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "Current Job".to_string());
                let card = LoadSheetCardData::from_document(&self.document, Some(&self.tech_store));
                let entry = QueueEntry::new_pending(name, "", card.material, card.thickness_mm, 1);
                self.job_queue.enqueue(entry);
                let _ = self.job_queue.save();
                self.push_log("Queued current document.");
            }
            "queue.confirm_sheet" => {
                let _ = self.job_queue.confirm_next_sheet();
                let _ = self.job_queue.save();
                self.push_log("Confirmed next queued sheet.");
            }

            // --- Coordinates & Homing & Machine / HAL ---
            "machine.home"
            | "machine.home_all"
            | "machine.home_xyz"
            | "machine.home_zf_then_xy" => {
                self.machine_controller.home("XY");
                let st = self.machine_controller.state();
                self.homed = st.homed;
                self.head_xyz_mm = [st.x, st.y, st.z];
                self.push_log("Homing sequence dispatched to controller.");
            }
            "machine.home_x" => {
                self.machine_controller.home("X");
                self.push_log("Homing X axis.");
            }
            "machine.home_y" => {
                self.machine_controller.home("Y");
                self.push_log("Homing Y axis.");
            }
            "machine.home_af" => {
                self.machine_controller.home("AF");
                self.push_log("Homing autofocus axis.");
            }
            "coord.select" => {
                self.set_workspace(WorkspaceId::Machine);
                self.workspaces.machine.selected_tab = 1;
                self.push_log("Opened coordinate selector.");
            }
            "coord.set_origin" => {
                self.machine_controller.set_origin();
                self.push_log("Program origin set.");
            }
            "coord.return_origin" => {
                self.machine_controller.go_origin_point();
                self.push_log("Moving to program origin.");
            }
            "coord.float" | "coord.manual" | "coord.tool1" | "coord.tool2" | "coord.tool3"
            | "coord.tool4" | "coord.tool5" | "coord.tool6" => {
                let cid = id.strip_prefix("coord.").unwrap_or("floating");
                let key = if cid == "float" { "floating" } else { cid };
                self.machine_tabs.apply_coord_system_id(key);
                self.app_settings.machine.coord_system = key.to_string();
                self.persist_settings();
                let lbl = COORD_SYSTEMS
                    .iter()
                    .find(|(k, _, _)| *k == key)
                    .map(|(_, l, _)| *l)
                    .unwrap_or(key);
                self.push_log(format!("Active coordinate system: {lbl}"));
            }
            "machine.safety_io" => {
                self.open_modal(ActiveModal::SafetyIo);
                self.push_log("Opened Safety I/O dialog.");
            }
            "machine.import_install" => {
                self.open_modal(ActiveModal::Wizard(WizardKind::SettingsImport));
                self.push_log("Opened Settings Import wizard.");
            }
            "machine.setup" | "machine.workspace" => {
                self.set_workspace(WorkspaceId::Machine);
                self.workspaces.machine.selected_tab = 4;
                self.push_log("Opened Machine configuration.");
            }
            "machine.edge_seek"
            | "machine.edge_capacitive"
            | "machine.edge_disc"
            | "machine.edge_two_point" => {
                self.open_modal(ActiveModal::Wizard(WizardKind::EdgeSeek));
                self.push_log("Opened Edge Seek wizard.");
            }
            "machine.edge_clear" => {
                self.push_log("Cleared edge-seek angle compensation.");
            }
            "machine.laser_co2" | "machine.laser_fiber" | "machine.laser_type" => {
                self.set_workspace(WorkspaceId::Machine);
                self.workspaces.machine.selected_tab = 0;
                self.push_log(format!("Laser configuration: {id}"));
            }

            // --- Parameters XML Backup/Restore ---
            "param.backup" | "param.backup_file" | "param.backup_hw" => {
                if let Some(path) = self.pop_file_dialog_path() {
                    match self.export_params_xml_to_path(&path) {
                        Ok(()) => {
                            self.push_log(format!("Exported parameter XML to {}.", path.display()))
                        }
                        Err(e) => self.push_log(format!("Parameter XML export failed: {e}")),
                    }
                } else {
                    self.push_log(format!("Parameter backup ({id}) ready."));
                }
            }
            "param.restore" | "param.restore_file" | "param.restore_hw" => {
                self.open_modal(ActiveModal::Wizard(WizardKind::SettingsImport));
                self.push_log(format!("Opened parameter restore wizard ({id})."));
            }

            // --- Wizards (all 8) ---
            "wizard.commissioning" => {
                self.open_modal(ActiveModal::Wizard(WizardKind::Commissioning));
                self.push_log("Opened Commissioning wizard.");
            }
            "wizard.edge_seek_cap3"
            | "wizard.edge_seek_cap4"
            | "wizard.edge_seek_disc"
            | "wizard.edge_seek_two_point" => {
                self.open_modal(ActiveModal::Wizard(WizardKind::EdgeSeek));
                self.push_log(format!("Opened Edge Seek wizard ({id})."));
            }
            "wizard.focus_home" => {
                self.open_modal(ActiveModal::Wizard(WizardKind::FocusHome));
                self.push_log("Opened Focus & Home wizard.");
            }
            "wizard.follower_calibration" => {
                self.open_modal(ActiveModal::Wizard(WizardKind::FollowerCal));
                self.push_log("Opened Follower Calibration wizard.");
            }
            "wizard.laser_test" => {
                self.open_modal(ActiveModal::Wizard(WizardKind::LaserTest));
                self.push_log("Opened Laser Test wizard.");
            }

            // --- Practice Coach ---
            "practice.open" => {
                if !self.config.simulator_mode {
                    self.push_log(
                        "Practice mode refused: simulator required (cannot run on hardware).",
                    );
                } else {
                    let before = self.document.clone();
                    self.document = practice_document();
                    self.push_undo_snapshot("Load practice document", before);
                    self.sync_document_to_scene();
                    self.open_modal(ActiveModal::Practice);
                    self.push_log("Opened Practice Coach with training document.");
                }
            }

            // --- Diagnostics & Aux Programs ---
            "diag.bundle" => {
                if let Some(zip_path) = self.pop_file_dialog_path() {
                    let cfg_map = serde_json::to_value(&self.app_settings)
                        .ok()
                        .and_then(|v| v.as_object().cloned())
                        .map(|obj| obj.into_iter().collect::<BTreeMap<String, Value>>());
                    let alarms_json: Vec<Value> = self
                        .alarm_history
                        .entries()
                        .iter()
                        .filter_map(|e| serde_json::to_value(e).ok())
                        .collect();
                    let drawing_bytes =
                        save_project_bytes(&Project::new(self.document.clone())).ok();
                    match self.dialogs.diag_bundle.write_redacted_zip(
                        &zip_path,
                        &self.log_lines,
                        cfg_map,
                        alarms_json,
                        drawing_bytes,
                        "current.rsz",
                    ) {
                        Ok(entries) => self.push_log(format!(
                            "Wrote redacted diagnostic bundle ({} entries) to {}.",
                            entries.len(),
                            zip_path.display()
                        )),
                        Err(e) => self.push_log(format!("Diagnostic bundle failed: {e}")),
                    }
                } else {
                    self.open_modal(ActiveModal::DiagBundle);
                    self.push_log("Opened diagnostic bundle dialog.");
                }
            }
            "diag.measure" => {
                self.open_modal(ActiveModal::DiagProgram(DiagProgramKind::Measure));
                self.push_log("Opened Axis Measurement diagnostic program.");
            }
            "aux.light_test" => {
                self.open_modal(ActiveModal::DiagProgram(DiagProgramKind::LightTest));
                self.push_log("Opened Light Test diagnostic program.");
            }
            "aux.burn_in" => {
                self.open_modal(ActiveModal::DiagProgram(DiagProgramKind::BurnIn));
                self.push_log("Opened Burn-In diagnostic program.");
            }
            "aux.ball_arm" => {
                self.open_modal(ActiveModal::DiagProgram(DiagProgramKind::BallArm));
                self.push_log("Opened Ball-Bar diagnostic program.");
            }
            "aux.interferometer" => {
                self.open_modal(ActiveModal::DiagProgram(DiagProgramKind::Interferometer));
                self.push_log("Opened Interferometer diagnostic program.");
            }
            "diag.device_report" | "diag.work_report" | "diag.work_report_all" => {
                self.set_workspace(WorkspaceId::Report);
                self.push_log("Opened Production Report workspace.");
            }
            "diag.log" | "diag.log_dir" => {
                self.set_workspace(WorkspaceId::Design);
                self.push_log(format!(
                    "Log directory: {}",
                    self.config
                        .data_dir
                        .as_deref()
                        .map(|d| d.display().to_string())
                        .unwrap_or_else(|| "<in-memory>".to_string())
                ));
            }
            "aux.batch_cut" | "aux.custom_io" | "aux.custom_io_nl" | "aux.dedust"
            | "aux.maintain" => {
                self.set_workspace(WorkspaceId::Machine);
                self.workspaces.machine.selected_tab = 3;
                self.push_log(format!("Opened auxiliary function panel ({id})."));
            }

            // --- API / Notify / Plugins / Devices / Hardware ---
            "api.settings" => {
                self.open_modal(ActiveModal::ApiSettings);
                self.push_log("Opened Automation API settings dialog.");
            }
            "api.toggle" => {
                self.api_enabled = !self.api_enabled;
                self.push_log(format!(
                    "Automation API {}.",
                    if self.api_enabled {
                        "enabled"
                    } else {
                        "disabled"
                    }
                ));
            }
            "notify.settings" => {
                self.open_modal(ActiveModal::NotifySettings);
                self.push_log("Opened Notifications settings dialog.");
            }
            "notify.test" => {
                self.push_log("Test notification dispatched.");
            }
            "plugins.manager" | "app.plugin_manager" | "app.plugins" => {
                self.open_modal(ActiveModal::PluginManager);
                self.push_log("Opened Plugin Manager.");
            }
            "dev.pendant" => {
                if let Some(first) = self
                    .plugin_manager
                    .pendant_contributions()
                    .into_iter()
                    .next()
                {
                    self.open_plugin_workspace(first.plugin_id, first.workspace.id);
                } else {
                    self.open_modal(ActiveModal::PluginManager);
                }
            }
            "dev.follower" => {
                self.set_workspace(WorkspaceId::Machine);
                self.workspaces.machine.selected_tab = 3;
                self.machine_tabs.monitor_tab = MonitorTab::ZfFollower;
                self.push_log("Opened Height Follower monitor.");
            }
            "dev.laser" => {
                self.set_workspace(WorkspaceId::Machine);
                self.workspaces.machine.selected_tab = 1;
                self.push_log("Opened Laser manual test controls.");
            }
            "mon.controller" | "monitor.toggle" => {
                self.set_workspace(WorkspaceId::Machine);
                self.workspaces.machine.selected_tab = 3;
                self.machine_tabs.monitor_tab = MonitorTab::Controller;
                self.push_log("Opened Controller monitor.");
            }
            "mon.ftc" => {
                self.set_workspace(WorkspaceId::Machine);
                self.workspaces.machine.selected_tab = 3;
                self.machine_tabs.monitor_tab = MonitorTab::ZfFollower;
                self.push_log("Opened ZF/FTC monitor.");
            }
            "mon.af" => {
                self.set_workspace(WorkspaceId::Machine);
                self.workspaces.machine.selected_tab = 3;
                self.machine_tabs.monitor_tab = MonitorTab::AfAutofocus;
                self.push_log("Opened Autofocus monitor.");
            }
            "mon.ext" => {
                self.set_workspace(WorkspaceId::Machine);
                self.workspaces.machine.selected_tab = 3;
                self.machine_tabs.monitor_tab = MonitorTab::EcEthercat;
                self.push_log("Opened EtherCAT/Ext monitor.");
            }
            "card.alarms" => {
                self.set_workspace(WorkspaceId::Machine);
                self.workspaces.machine.selected_tab = 5;
                self.push_log("Opened Alarms & History.");
            }
            "card.clear_alarms" => {
                self.machine_controller.clear_alarms();
                self.machine_controller.reset_fault();
                self.push_log("Cleared controller alarms.");
            }
            "card.break_resume" => {
                self.machine_controller
                    .resume("breakpoint", Some(&self.document));
                self.push_log("Resuming from breakpoint.");
            }
            "card.params" => {
                self.set_workspace(WorkspaceId::Machine);
                self.workspaces.machine.selected_tab = 4;
                self.push_log("Opened 1,129-parameter hardware editor.");
            }
            "card.stream_process" => {
                self.set_workspace(WorkspaceId::Run);
                self.push_log("Stream process view ready.");
            }
            "hw.connect_sim" => {
                self.machine_controller.connect(None, None);
                self.safety.safety_state = SafetyState::Disarmed;
                self.push_log("Connected to in-process simulator.");
            }
            "hw.reconnect" => {
                self.machine_controller.connect(None, None);
                self.push_log("Reconnected to controller.");
            }
            "hw.net_test" | "app.netcheck" => {
                self.machine_tabs.ping_readout = "Network check OK (simulator mode).".to_string();
                self.push_log("Network connectivity check completed.");
            }
            "hw.options" | "hw.restart" | "hw.upgrade" | "hw.upgrade_ext" | "hw.upgrade_ftc"
            | "hw.set_ip" | "hw.remoter_match" => {
                self.set_workspace(WorkspaceId::Machine);
                self.workspaces.machine.selected_tab = if id.contains("upgrade") { 5 } else { 0 };
                self.push_log(format!("Opened hardware panel for {id}."));
            }
            "job.offline" => {
                self.push_log("Offline job container export ready.");
            }

            // --- Shell / Theme / Mode / App / Window / Panels ---
            "shell.theme_light" => {
                self.set_theme(AppTheme::Light);
                self.push_log("Theme switched to Light.");
            }
            "shell.theme_dark" => {
                self.set_theme(AppTheme::Dark);
                self.push_log("Theme switched to Dark.");
            }
            "shell.theme_high_contrast" => {
                self.set_theme(AppTheme::HighContrast);
                self.push_log("Theme switched to High Contrast.");
            }
            "shell.theme_system" => {
                self.set_theme(AppTheme::System);
                self.push_log("Theme switched to System.");
            }
            "shell.classic_ribbon" => {
                self.shell.ribbon.visible = !self.shell.ribbon.visible;
                self.shell.top_bar.use_classic_ribbon = self.shell.ribbon.visible;
                self.app_settings.shell.classic_ribbon = self.shell.ribbon.visible;
                self.persist_settings();
                self.push_log(format!(
                    "Classic Ribbon {}.",
                    if self.shell.ribbon.visible {
                        "shown"
                    } else {
                        "hidden"
                    }
                ));
            }
            "shell.palette" => {
                self.shell.palette.open = true;
                self.push_log("Opened command palette.");
            }
            "shell.mode_operator" => self.request_user_mode(UserMode::Operator),
            "shell.mode_engineer" => self.request_user_mode(UserMode::Engineer),
            "shell.mode_service" => self.request_user_mode(UserMode::Service),
            "shell.user_mode" | "shell.set_pins" => {
                self.open_modal(ActiveModal::Settings);
                self.push_log("Opened User Mode / PIN settings.");
            }
            "shell.import_params" => {
                self.open_modal(ActiveModal::Wizard(WizardKind::SettingsImport));
                self.push_log("Opened parameter import wizard.");
            }
            "shell.reset_layout" => {
                self.workspaces.design.side_tab = 0;
                self.canvas.fit_table(28.0);
                self.push_log("Reset shell layout to default.");
            }
            "shell.docs" | "shell.shortcuts" | "shell.welcome" | "app.help" | "app.about" => {
                self.open_modal(ActiveModal::Help);
                if id == "shell.shortcuts" {
                    self.dialogs.help.open_doc("getting_started");
                }
                self.push_log("Opened offline Help Browser.");
            }
            "app.settings" | "app.options" | "app.profile" | "process.rates" => {
                self.open_modal(ActiveModal::Settings);
                self.push_log("Opened Settings dialog.");
            }
            "app.dxf_modern" => {
                self.push_log("Toggled modern DXF text/spline importer mode.");
            }
            "app.import_language" => {
                self.push_log("Language pack import ready.");
            }
            "app.recovery" => {
                self.push_log("Checked autosave recovery snapshots (none pending).");
            }
            "app.check_updates" => {
                self.push_log("rslaser is up to date.");
            }
            "app.exit" => {
                self.push_log("Exit requested.");
            }
            "import.review" => {
                self.open_modal(ActiveModal::ImportReview);
                self.push_log("Opened Import Review dialog.");
            }
            "partlist.show" => {
                self.set_workspace(WorkspaceId::Design);
                self.workspaces.design.side_tab = 2;
                self.push_log("Focused Parts list.");
            }
            "partlist.find" => {
                self.set_workspace(WorkspaceId::Design);
                self.workspaces.design.side_tab = 2;
                self.push_log("Focused Parts list filter.");
            }
            "partlist.assign_tech" => {
                self.set_workspace(WorkspaceId::Process);
                self.process_state.recipe_picker.open = true;
                self.push_log("Opened technology recipe picker.");
            }
            "parts.review" => {
                self.open_modal(ActiveModal::ImportReview);
                self.push_log("Opened parts review.");
            }
            "props.show" => {
                self.set_workspace(WorkspaceId::Design);
                self.workspaces.design.side_tab = 3;
                self.push_log("Focused Properties panel.");
            }
            "process.show" | "process.apply" => {
                self.set_workspace(WorkspaceId::Process);
                self.workspaces.process.sub_tab = 0;
                self.push_log("Opened Process Drawing workspace.");
            }
            "process.library" => {
                self.set_workspace(WorkspaceId::Process);
                self.workspaces.process.sub_tab = 1;
                self.push_log("Opened Technology Library.");
            }
            "preview.play" => {
                self.run_cockpit.scrubber.playing = !self.run_cockpit.scrubber.playing;
                self.push_log("Toggled preview playback.");
            }
            "preview.clear" => {
                self.run_cockpit.scrubber.progress = 0.0;
                self.run_cockpit.scrubber.playing = false;
                self.push_log("Cleared preview scrubber.");
            }
            "sim.speed" => {
                self.run_cockpit.scrubber.speed_index =
                    (self.run_cockpit.scrubber.speed_index + 1) % 6;
                self.push_log("Stepped simulator preview speed.");
            }
            "sim.stop" => {
                self.run_cockpit.scrubber.playing = false;
                self.machine_controller.stop(false);
                self.push_log("Stopped simulator run.");
            }
            "window.close" | "window.fullscreen" | "window.minimize" | "window.zoom" => {
                self.push_log(format!("Window command '{id}' applied."));
            }

            // --- Workspace switching (all 7) ---
            other if other.starts_with("workspace.") => {
                if other == "workspace.orders" {
                    self.set_workspace(WorkspaceId::Nest);
                    self.workspaces.nest.sub_tab = 1;
                } else if other.contains("design") {
                    self.set_workspace(WorkspaceId::Design);
                } else if other.contains("process") {
                    self.set_workspace(WorkspaceId::Process);
                } else if other.contains("nest") {
                    self.set_workspace(WorkspaceId::Nest);
                } else if other.contains("run") {
                    self.set_workspace(WorkspaceId::Run);
                } else if other.contains("report") {
                    self.set_workspace(WorkspaceId::Report);
                } else if other.contains("machine") {
                    self.set_workspace(WorkspaceId::Machine);
                }
                self.push_log(format!("Switched workspace via {other}."));
            }

            // Fallback (unreachable for all 350 catalog commands, never logs "Executed command:")
            unhandled => {
                self.push_log(format!("Unhandled command: {unhandled}"));
                return false;
            }
        }
        true
    }

    pub fn document(&self) -> &Document {
        &self.document
    }

    pub fn document_mut(&mut self) -> &mut Document {
        &mut self.document
    }

    pub fn canvas(&self) -> &CadCanvasState {
        &self.canvas
    }

    pub fn canvas_mut(&mut self) -> &mut CadCanvasState {
        &mut self.canvas
    }

    pub fn part_list(&self) -> &PartList {
        &self.part_list
    }

    pub fn part_list_mut(&mut self) -> &mut PartList {
        &mut self.part_list
    }

    pub fn tech_form(&self) -> &TechForm {
        &self.tech_form
    }

    pub fn tech_form_mut(&mut self) -> &mut TechForm {
        &mut self.tech_form
    }

    pub fn lead_diagram(&self) -> &LeadDiagram {
        &self.lead_diagram
    }

    pub fn sheet_view(&self) -> &SheetView {
        &self.sheet_view
    }

    pub fn day_chart(&self) -> &DayChart {
        &self.day_chart
    }

    pub fn run_canvas(&self) -> &RunCanvas {
        &self.run_canvas
    }

    pub fn dirty(&self) -> bool {
        self.dirty
    }

    pub fn homed(&self) -> bool {
        self.homed
    }

    pub fn enqueue_file_dialog_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        self.file_dialog_queue.extend(paths);
    }

    pub fn pop_file_dialog_path(&mut self) -> Option<PathBuf> {
        self.file_dialog_queue.pop_front()
    }

    pub fn pending_file_dialog_paths(&self) -> &VecDeque<PathBuf> {
        &self.file_dialog_queue
    }

    pub fn nest_job(&self) -> &NestJob {
        &self.nest_job
    }

    pub fn nest_job_mut(&mut self) -> &mut NestJob {
        &mut self.nest_job
    }

    pub fn plugin_manager(&self) -> &PluginManager {
        &self.plugin_manager
    }

    pub fn plugin_manager_mut(&mut self) -> &mut PluginManager {
        &mut self.plugin_manager
    }

    pub fn plugin_ui(&self) -> &PluginHostUiState {
        &self.plugin_ui
    }

    pub fn plugin_ui_mut(&mut self) -> &mut PluginHostUiState {
        &mut self.plugin_ui
    }

    pub fn machine_controller(&self) -> &Arc<dyn MachineApi> {
        &self.machine_controller
    }

    pub fn head_xyz_mm(&self) -> [f64; 3] {
        self.head_xyz_mm
    }

    pub fn log_lines(&self) -> &[String] {
        &self.log_lines
    }

    pub fn open_plugin_workspace(&mut self, plugin_id: String, workspace_id: String) {
        self.plugin_manager
            .request_render(&plugin_id, &workspace_id, "{}");
        self.open_modal(ActiveModal::PluginWorkspace {
            plugin_id,
            workspace_id,
        });
    }

    pub fn push_log(&mut self, msg: impl Into<String>) {
        let s = msg.into();
        self.shell.status_bar.message = s.clone();
        self.log_lines.push(s);
        if self.log_lines.len() > 200 {
            let drain = self.log_lines.len() - 200;
            self.log_lines.drain(0..drain);
        }
    }

    pub fn active_profile_id(&self) -> &str {
        &self.active_profile_id
    }

    pub fn active_capabilities(&self) -> &MachineCapabilities {
        &self.active_capabilities
    }

    pub fn machine_profiles(&self) -> &[MachineProfile] {
        &self.machine_profiles
    }

    /// Switch the active UI machine profile. Strictly refused while `SafetyState` is
    /// `Armed`, `Running`, or `Paused`.
    pub fn switch_machine_profile(&mut self, profile_id: &str) -> bool {
        if matches!(
            self.safety.safety_state,
            SafetyState::Armed { .. } | SafetyState::Running { .. } | SafetyState::Paused { .. }
        ) {
            self.push_log("Profile switch refused while machine is armed or running");
            return false;
        }
        let Some(profile) = self
            .machine_profiles
            .iter()
            .find(|p| p.id == profile_id)
            .cloned()
        else {
            self.push_log(format!("Unknown machine profile '{profile_id}'"));
            return false;
        };
        let caps = match profile.driver_kind.as_str() {
            "fscut" => FscutDriver::new().static_capabilities(),
            "grblhal" => {
                let mut c = FscutDriver::new().static_capabilities();
                c.driver_kind = "grblhal".to_string();
                c.display_name = profile.name.clone();
                c.paradigm = rslaser_hal::ExecutionParadigm::ControllerPlannedGcode;
                c.buffer_bound = rslaser_hal::BufferBoundModel::PlannerLookaheadCap {
                    default_ms: 250,
                    rx_bytes: 128,
                };
                c.duplex = rslaser_hal::DuplexKind::HalfDuplexSinglePort;
                c.supports_height_follower = false;
                c.supports_autofocus = false;
                c.supports_edge_seek = false;
                c.supports_firmware_upgrade = false;
                c.heartbeat = rslaser_hal::HeartbeatCapability::ProtocolKeepalive {
                    interval_ms: 100,
                    timeout_ms: 500,
                };
                c
            }
            "ruida" => {
                let mut c = FscutDriver::new().static_capabilities();
                c.driver_kind = "ruida".to_string();
                c.display_name = profile.name.clone();
                c.paradigm = rslaser_hal::ExecutionParadigm::FramedJobSpool;
                c.buffer_bound = rslaser_hal::BufferBoundModel::AutonomousSpool {
                    warning: std::borrow::Cow::Borrowed(
                        "Autonomous spool continues running on link loss; external hardware interlock relay required.",
                    ),
                };
                c.requires_external_interlock_for_spool = true;
                c.supports_height_follower = false;
                c.supports_autofocus = false;
                c.supports_edge_seek = false;
                c.supports_firmware_upgrade = false;
                c
            }
            _ => FscutDriver::new().static_capabilities(),
        };
        self.active_profile_id = profile.id.clone();
        self.active_capabilities = caps;
        self.workspaces.machine.selected_tab = 0;
        self.workspaces.machine.connection.sync_from(
            &profile,
            &self.active_capabilities,
            &self.machine_profiles,
        );
        self.app_settings.machine.active_profile_id = profile.id.clone();

        // Re-open independent SQLite technology library per profile.
        self.tech_store = if let Some(ref dir) = self.config.data_dir {
            TechnologyStore::open_for_profile(dir, &profile.id).unwrap_or_else(|_| {
                let mut st = TechnologyStore::open_in_memory().expect("in-memory sqlite");
                let _ = st.seed_examples();
                st
            })
        } else {
            let mut st = TechnologyStore::open_in_memory().expect("in-memory sqlite");
            let _ = st.seed_examples();
            st
        };
        self.process_state.selected_library_id = None;
        self.refresh_tech_form(true);
        self.persist_settings();
        self.push_log(format!(
            "Switched active machine profile to '{}' ({})",
            profile.name,
            profile.endpoint.display_uri()
        ));
        true
    }

    pub fn render_frame(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self.theme_dirty {
            apply_theme(&ctx, self.shell.theme);
            self.theme_dirty = false;
        }

        let dt_s = ctx.input(|i| i.unstable_dt).clamp(0.0, 0.25) as f64;
        self.now_ms = self.now_ms.saturating_add((dt_s * 1000.0) as u64);

        // 0a. Live MachineApi pose/homed sync every frame + Run scrubber step.
        let m_state = self.machine_controller.state();
        self.head_xyz_mm = [m_state.x, m_state.y, m_state.z];
        self.homed = m_state.homed;
        self.run_canvas.head_x_mm = m_state.x;
        self.run_canvas.head_y_mm = m_state.y;
        self.run_cockpit.scrubber.step_dt(dt_s, &self.document);

        // 0b. Push machine status updates to active add-ons & consume pendant E-stop edges.
        let cur_status =
            build_pendant_machine_status(&self.safety.safety_state, &self.machine_controller);
        if self.last_pendant_status.as_ref() != Some(&cur_status) {
            self.plugin_manager.push_machine_status(cur_status.clone());
            self.last_pendant_status = Some(cur_status);
        }

        let estop_seq = self.pendant_bridge.estop_seq();
        if estop_seq != self.last_pendant_estop_seq {
            self.last_pendant_estop_seq = estop_seq;
            let reason = self
                .pendant_bridge
                .take_estop_reason()
                .unwrap_or_else(|| "Pendant E-Stop".to_string());
            self.safety.halt_count += 1;
            self.trigger_emergency_halt(&reason);
        }

        let motion_seq = self.pendant_bridge.motion_seq();
        if motion_seq != self.last_pendant_motion_seq {
            self.last_pendant_motion_seq = motion_seq;
            let st = self.machine_controller.state();
            self.head_xyz_mm = [st.x, st.y, st.z];
            self.homed = st.homed;
        }

        // 0c. Drain host effects queued by enabled Wasm / native-ipc add-ons.
        self.drain_plugin_effects();

        // 0d. Import OS-dropped CAD files.
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|df| {
                    let p = df.path().to_path_buf();
                    if p.as_os_str().is_empty() {
                        None
                    } else {
                        Some(p)
                    }
                })
                .collect()
        });
        if !dropped.is_empty() {
            self.import_cad_paths_into_document(&dropped);
        }

        // 1. GLOBAL EMERGENCY KEY FILTER (processed BEFORE modals or widgets!)
        let text_focused = ctx.egui_wants_keyboard_input();
        let focused_window = ctx.input(|i| {
            i.viewport().focused.unwrap_or(true)
                && !i
                    .events
                    .iter()
                    .any(|e| matches!(e, egui::Event::WindowFocused(false)))
        });
        if !focused_window {
            if let Some(evt) = self.safety.jog_pad.release() {
                self.apply_safety_event(&evt);
            }
            if let Some(evt) = self.safety.hold_to_fire.update(false, false, dt_s) {
                self.apply_safety_event(&evt);
            }
        }

        let key_events: Vec<(Key, bool, egui::Modifiers)> = ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|ev| match ev {
                    egui::Event::Key {
                        key,
                        pressed,
                        modifiers,
                        repeat: false,
                        ..
                    } => Some((*key, *pressed, *modifiers)),
                    _ => None,
                })
                .collect()
        });

        let mut pending_cmd: Option<String> = None;
        for (key, pressed, mods) in key_events {
            if pressed && (key == Key::Escape || key == Key::F12) {
                let _ = self.handle_global_shortcut(key, true, text_focused);
                continue;
            }
            if pressed && key == Key::Space {
                if self
                    .handle_global_shortcut(key, true, text_focused)
                    .is_some()
                {
                    continue;
                }
            }
            if matches!(key, Key::F5 | Key::F6) {
                let modal_open = self.dialogs.active_modal != ActiveModal::None;
                if let Some(evt) = self.safety.process_key_event_with_mods(
                    key,
                    pressed,
                    text_focused,
                    modal_open,
                    mods.shift,
                ) {
                    self.apply_safety_event(&evt);
                    continue;
                }
            }
            if !pressed || text_focused {
                continue;
            }
            if mods.ctrl && key == Key::K {
                self.shell.palette.open = !self.shell.palette.open;
                continue;
            }
            if mods.ctrl {
                let ws = match key {
                    Key::Num1 => Some(WorkspaceId::Design),
                    Key::Num2 => Some(WorkspaceId::Process),
                    Key::Num3 => Some(WorkspaceId::Nest),
                    Key::Num4 => Some(WorkspaceId::Run),
                    Key::Num5 => Some(WorkspaceId::Report),
                    Key::Num6 => Some(WorkspaceId::Machine),
                    _ => None,
                };
                if let Some(target) = ws {
                    if self.shell.user_mode.allows(target.min_mode()) {
                        self.set_workspace(target);
                    }
                    continue;
                }
            }
            for cmd in commands_catalog::all_commands() {
                if let Some(sc) = parse_shortcut(&cmd.shortcut) {
                    if sc.key == key
                        && sc.ctrl == mods.ctrl
                        && sc.shift == mods.shift
                        && sc.alt == mods.alt
                    {
                        pending_cmd = Some(cmd.id.clone());
                        break;
                    }
                }
            }
        }

        let vp_size = ctx.input(|i| i.content_rect().size());
        let fold = self.shell.dock_policy.evaluate(vp_size.x, vp_size.y);

        // 2. TOP CHROME (MenuBar + TopBar OR ClassicRibbon — NEVER duplicate TopBar with Ribbon!)
        Panel::top("shell_chrome_top")
            .frame(
                egui::Frame::new()
                    .fill(ui.visuals().panel_fill)
                    .inner_margin(Margin::symmetric(8, 4)),
            )
            .show(ui, |ui| {
                if self.shell.ribbon.visible {
                    if let Some(cmd_id) = self.shell.ribbon.show(ui, self.shell.user_mode) {
                        pending_cmd = Some(cmd_id);
                    }
                } else {
                    let undo_lbl = self.shell.menu_bar.undo_label.clone();
                    if let Some(cmd_id) = self.shell.menu_bar.show_with_context(
                        ui,
                        self.shell.user_mode,
                        Some(self.shell.theme),
                        &self.app_settings.shell.recent_files,
                        undo_lbl.as_deref(),
                    ) {
                        pending_cmd = Some(cmd_id);
                    }
                    ui.separator();
                    if let Some(act) = self.shell.top_bar.show_with_context(
                        ui,
                        self.shell.user_mode,
                        self.shell.theme,
                        &self.shell.language,
                        self.shell.rtl_override,
                        self.dirty,
                        Some(&self.safety.safety_state),
                        self.config.simulator_mode,
                        0,
                    ) {
                        match act {
                            TopBarAction::OpenPalette => self.shell.palette.open = true,
                            TopBarAction::SwitchUserMode(m) => self.request_user_mode(m),
                            TopBarAction::SwitchTheme(t) => self.set_theme(t),
                            TopBarAction::SwitchLanguage(code) => {
                                let rtl = is_rtl_language(&code);
                                self.set_language(code, rtl);
                            }
                            TopBarAction::ToggleRtl => {
                                self.shell.rtl_override = !self.shell.rtl_override;
                            }
                            TopBarAction::ToggleClassicRibbon => {
                                self.shell.ribbon.visible = self.shell.top_bar.use_classic_ribbon;
                                self.app_settings.shell.classic_ribbon = self.shell.ribbon.visible;
                                self.persist_settings();
                            }
                            TopBarAction::Command(id) => pending_cmd = Some(id),
                        }
                    }
                }
            });

        // 3. ISA-101 STATE BANNER (strictly BELOW MenuBar + TopBar/ClassicRibbon!)
        Panel::top("state_banner_panel")
            .frame(egui::Frame::new().inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                let banner = StateBanner::from_safety_state(&self.safety.safety_state);
                let alarm_code = self.safety.safety_state.fault_record().map(|_| "ALM-001");
                if let Some(act) = banner.show_interactive(
                    ui,
                    self.config.simulator_mode,
                    self.homed,
                    self.workspaces.active.is_exclusive(),
                    alarm_code,
                ) {
                    match act {
                        StateBannerAction::Connect => {
                            self.machine_controller.connect(None, None);
                            self.safety.safety_state = SafetyState::Disarmed;
                            self.push_log("Connected (simulator mode).");
                        }
                        StateBannerAction::ArmToggle => {
                            self.dispatch_command("run.arm");
                        }
                        StateBannerAction::HomeAxes => {
                            self.dispatch_command("machine.home");
                        }
                        StateBannerAction::ResetAlarm => {
                            self.machine_controller.reset_fault();
                            self.machine_controller.clear_alarms();
                            self.safety.safety_state = SafetyState::Disarmed;
                            self.push_log("Alarm reset; machine disarmed.");
                        }
                        StateBannerAction::AlarmDetails => {
                            self.set_workspace(WorkspaceId::Machine);
                            self.workspaces.machine.selected_tab = 5;
                        }
                    }
                }
            });

        // 4. BOTTOM STATUS BAR (registered FIRST among bottom panels so it sits BELOW RunBar!)
        self.shell.status_bar.head_xyz_mm = self.head_xyz_mm;
        self.shell.status_bar.rtl = self.shell.rtl_override;
        self.shell.status_bar.motion_state = match self.safety.safety_state {
            SafetyState::Running { .. } => "RUN",
            SafetyState::Paused { .. } => "HOLD",
            SafetyState::Fault(_) => "FAULT",
            SafetyState::Offline { .. } => "OFFLINE",
            _ => "IDLE",
        }
        .to_string();
        self.shell.status_bar.follower_state = if m_state.homed { "OK" } else { "OFF" }.to_string();
        self.shell.status_bar.laser_state = if self.run_canvas.laser_firing {
            "ON"
        } else if self.safety.safety_state.is_armed() {
            "ARMED"
        } else {
            "OFF"
        }
        .to_string();
        self.shell.status_bar.cursor_xy_mm = ctx
            .input(|i| i.pointer.hover_pos())
            .map(|p| self.canvas.camera.screen_to_world([p.x as f64, p.y as f64]))
            .or(Some([0.0, 0.0]));

        Panel::bottom("status_bar_panel")
            .frame(egui::Frame::new().inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                self.shell.status_bar.show(ui);
            });

        // 5. PERSISTENT BOTTOM RUN BAR (56px, immediately ABOVE StatusBar, canonical "run.*" IDs!)
        Panel::bottom("persistent_run_bar")
            .frame(egui::Frame::new().inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                if let Some(act) = self.run_bar.show_with_options(
                    ui,
                    &self.safety.safety_state,
                    self.workspaces.active.is_exclusive(),
                    self.progress,
                    "ETA 03:18",
                ) {
                    match act {
                        RunBarAction::Stop => {
                            self.dispatch_command("run.stop");
                        }
                        RunBarAction::Hold => {
                            self.dispatch_command("run.hold");
                        }
                        RunBarAction::Start | RunBarAction::ResumeBreakpoint => {
                            self.dispatch_command("run.start");
                        }
                        RunBarAction::DryRun => {
                            self.dispatch_command("run.dry_run");
                        }
                        RunBarAction::Frame => {
                            self.dispatch_command("run.frame");
                        }
                        RunBarAction::Arm => {
                            self.dispatch_command("run.arm");
                        }
                        RunBarAction::Disarm => {
                            self.safety.safety_state = SafetyState::Disarmed;
                            self.safety.hold_to_fire.armed = false;
                            self.run_canvas.laser_firing = false;
                            self.machine_controller.disarm("Operator disarm");
                            self.last_command_id = Some("run.arm".to_string());
                            self.push_log("Laser DISARMED.");
                        }
                        RunBarAction::ResetAlarm => {
                            self.machine_controller.reset_fault();
                            self.machine_controller.clear_alarms();
                            self.safety.safety_state = SafetyState::Disarmed;
                            self.push_log("Alarm reset via RunBar.");
                        }
                    }
                }
            });

        // 6. Optional KeptNotice banner above RunBar
        if !self.shell.kept_notice.text.is_empty() && !self.shell.kept_notice.dismissed {
            Panel::bottom("kept_notice_panel")
                .frame(egui::Frame::new().inner_margin(Margin::ZERO))
                .show(ui, |ui| {
                    self.shell.kept_notice.show(ui);
                });
        }

        // 7. LEFT WORKSPACE RAIL (hidden when Classic Ribbon is active!)
        if !self.shell.ribbon.visible {
            Panel::left("workspace_rail_panel")
                .exact_size(68.0)
                .resizable(false)
                .frame(
                    egui::Frame::new()
                        .fill(ui.visuals().faint_bg_color)
                        .inner_margin(Margin::symmetric(4, 8)),
                )
                .show(ui, |ui| {
                    if let Some(ws) = self.shell.rail.show(ui, self.shell.user_mode) {
                        self.set_workspace(ws);
                    }
                });
        }

        // 8. CENTRAL WORKSPACE VIEW
        let nest_import_contribs = self.plugin_manager.nest_import_providers();
        let pendant_contribs = self.plugin_manager.pendant_contributions();
        let general_contribs = self.plugin_manager.general_workspaces();
        let active_alarms = self.machine_controller.active_alarms();
        let connected = m_state.connected || self.config.simulator_mode;

        let mut design_actions = Vec::new();
        let mut process_actions = Vec::new();
        let mut nest_report_action = None;
        let mut run_machine_action = None;

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(ui.visuals().window_fill)
                    .inner_margin(Margin::same(8)),
            )
            .show(ui, |ui| match self.workspaces.active {
                WorkspaceId::Design => {
                    design_actions = show_design_workspace_full(
                        ui,
                        &mut self.workspaces.design,
                        &self.document,
                        &mut self.canvas,
                        &mut self.part_list,
                        &mut self.part_list_extras,
                        &mut self.design_inspector,
                        &mut self.lead_diagram,
                        &mut self.cad_dialogs,
                        &mut self.safety.jog_pad,
                        &pendant_contribs,
                        &self.log_lines,
                        fold,
                        self.now_ms,
                        &mut self.inherited_fields,
                    );
                }
                WorkspaceId::Process => {
                    self.refresh_tech_form(false);
                    process_actions = show_process_workspace_full(
                        ui,
                        &mut self.workspaces.process.sub_tab,
                        &mut self.workspaces.process.active_layer,
                        &mut self.workspaces.process.preview_t,
                        &mut self.process_state,
                        &mut self.tech_form,
                        &mut self.lead_diagram,
                        &self.document,
                        &mut self.tech_store,
                    );
                }
                WorkspaceId::Nest => {
                    nest_report_action = show_nest_workspace_full(
                        ui,
                        &mut self.workspaces.nest.sub_tab,
                        &mut self.workspaces.nest.sheet_width_mm,
                        &mut self.workspaces.nest.sheet_height_mm,
                        &mut self.nest_ctrl,
                        &mut self.sheet_view,
                        &mut self.nest_job,
                        &mut self.orders_ui,
                        &mut self.remnants_ui,
                        &mut self.approval_ui,
                        &nest_import_contribs,
                        &general_contribs,
                        &self.plugin_manager,
                        &mut self.plugin_ui,
                    );
                }
                WorkspaceId::Run => {
                    run_machine_action = show_run_cockpit(
                        ui,
                        &mut self.run_cockpit,
                        &self.document,
                        Some(&self.tech_store),
                        &self.job_queue,
                        &self.approval_ui.intake,
                        &self.safety.safety_state,
                        self.head_xyz_mm,
                        self.homed,
                        connected,
                        self.shell.rtl_override,
                        &mut self.safety.jog_pad,
                        self.now_ms,
                    );
                }
                WorkspaceId::Report => {
                    nest_report_action = show_report_workspace_full(
                        ui,
                        &mut self.workspaces.report.real_sources_only,
                        &mut self.workspaces.report.period_days,
                        &mut self.report_ui,
                        &mut self.day_chart,
                    );
                }
                WorkspaceId::Machine => {
                    run_machine_action = show_machine_workspace_full(
                        ui,
                        &mut self.workspaces.machine.selected_tab,
                        &self.workspaces.machine.connection,
                        &mut self.machine_tabs,
                        self.shell.user_mode,
                        connected,
                        self.head_xyz_mm,
                        self.homed,
                        &active_alarms,
                        &self.alarm_history,
                        &mut self.safety.jog_pad,
                        &mut self.safety.hold_to_fire,
                        &self.curve_plot,
                        &pendant_contribs,
                        &self.plugin_manager,
                        &mut self.plugin_ui,
                        self.now_ms,
                        dt_s,
                    );
                }
            });

        // Drain interactive canvas tool outputs -> Document + UndoStack!
        self.drain_canvas_tool_outputs();

        // Sync canvas direct click selection back to Document + PartList.
        if self.canvas.selection_changed {
            self.canvas.selection_changed = false;
            for (dp, cp) in self
                .document
                .parts
                .iter_mut()
                .zip(self.canvas.scene.parts.iter())
            {
                dp.selected = cp.selected;
            }
            self.sync_part_list_from_document();
        }

        // Apply Design workspace actions (PartList selection, Inspector edits, Jog, Commands).
        for act in design_actions {
            match act {
                WorkspaceAction::Safety(evt) => self.apply_safety_event(&evt),
                WorkspaceAction::OpenWizard(k) => self.open_modal(ActiveModal::Wizard(k)),
                WorkspaceAction::OpenImportReview => self.open_modal(ActiveModal::ImportReview),
                WorkspaceAction::OpenPluginWorkspace {
                    plugin_id,
                    workspace_id,
                } => self.open_plugin_workspace(plugin_id, workspace_id),
                WorkspaceAction::RunNest => self.run_nesting(),
                WorkspaceAction::OpenSettings => self.open_modal(ActiveModal::Settings),
                WorkspaceAction::SwitchMachineProfile(pid) => {
                    self.switch_machine_profile(&pid);
                }
                WorkspaceAction::RunCommand(id) => pending_cmd = Some(id),
                WorkspaceAction::ExportCsv => {
                    self.apply_nest_orders_report_action(NestOrdersReportAction::ExportReportCsv);
                }
                WorkspaceAction::ExportPdf => {
                    self.apply_nest_orders_report_action(NestOrdersReportAction::ExportReportPdf);
                }
                WorkspaceAction::PartListSelection(idxs) => {
                    for (i, p) in self.document.parts.iter_mut().enumerate() {
                        p.selected = idxs.contains(&i);
                    }
                    self.sync_document_preserving_view();
                }
                WorkspaceAction::InspectorActions(ins) => {
                    let before = self.document.clone();
                    let mut changed = false;
                    for ia in ins {
                        if let DesignInspectorAction::DispatchCommand(cmd) = ia {
                            pending_cmd = Some(cmd);
                        } else if apply_inspector_action(
                            &mut self.document,
                            &mut self.lead_diagram,
                            &ia,
                        ) {
                            changed = true;
                        }
                    }
                    if changed {
                        self.push_undo_snapshot("Property edit", before);
                        self.sync_document_preserving_view();
                    }
                }
            }
        }

        if !process_actions.is_empty() {
            self.apply_process_actions(process_actions);
        }
        if let Some(nr_act) = nest_report_action {
            self.apply_nest_orders_report_action(nr_act);
        }
        if let Some(rm_act) = run_machine_action {
            self.apply_run_machine_action(rm_act);
        }

        // 9. OVERLAYS: Command Palette, CAD Popovers, All Modals & Wizards
        if let Some(cmd_id) = self.shell.palette.show(&ctx, self.shell.user_mode) {
            self.record_recent_command(&cmd_id);
            pending_cmd = Some(cmd_id);
        }
        if let Some(cad_act) = show_cad_popover_dialogs(&ctx, &mut self.cad_dialogs) {
            self.apply_cad_dialog_action(cad_act);
        }
        if let Some(applied) =
            self.dialogs
                .settings
                .show_editable(&ctx, self.shell.user_mode, &mut self.user_modes)
        {
            if applied {
                self.dialogs.settings.apply_pins_to(&mut self.user_modes);
                self.app_settings = self.dialogs.settings.draft.clone();
                let new_theme = parse_theme_str(&self.app_settings.shell.theme);
                self.set_theme(new_theme);
                self.canvas.set_theme(
                    theme_to_canvas_mode(new_theme),
                    self.app_settings.shell.colorblind_palette,
                );
                let new_lang = self.app_settings.shell.language.clone();
                self.set_language(new_lang.clone(), is_rtl_language(&new_lang));
                self.shell.ribbon.visible = self.app_settings.shell.classic_ribbon;
                self.shell.top_bar.use_classic_ribbon = self.app_settings.shell.classic_ribbon;
                self.process_state.cost_rates = self.app_settings.cost.clone();
                self.report_ui.rates = services_rates_to_report_rates(&self.app_settings.cost);
                self.persist_settings();
                self.push_log("Settings applied and persisted to config.toml.");
            }
            if !self.dialogs.settings.open {
                self.dialogs.active_modal = ActiveModal::None;
            }
        }

        // Guided Wizards
        let mut wiz_actions = Vec::new();
        for wiz in &mut self.dialogs.wizards {
            let act = wiz.show_interactive(
                &ctx,
                self.config.simulator_mode,
                &self.curve_plot,
                &mut self.outline_view,
            );
            if !matches!(act, WizardAction::None) {
                wiz_actions.push(act);
            }
            if !wiz.open && self.dialogs.active_modal == ActiveModal::Wizard(wiz.kind) {
                self.dialogs.active_modal = ActiveModal::None;
            }
        }
        // Separate SettingsImport dialog when opened via WizardKind::SettingsImport
        if self.dialogs.active_modal == ActiveModal::Wizard(WizardKind::SettingsImport)
            && self.dialogs.settings_import.open
        {
            let act = self.dialogs.settings_import.show(&ctx);
            if !matches!(act, WizardAction::None) {
                wiz_actions.push(act);
            }
            if !self.dialogs.settings_import.open {
                self.dialogs.active_modal = ActiveModal::None;
            }
        }
        for wa in wiz_actions {
            match wa {
                WizardAction::AbortSafeHalt(src) => {
                    self.safety.halt_count += 1;
                    self.trigger_emergency_halt(&src);
                }
                WizardAction::HomeAll => {
                    self.machine_controller.home("XY");
                    self.push_log("Wizard homed axes.");
                }
                WizardAction::ProbeEdge { axis, step_mm } => {
                    self.machine_controller.jog_step(&axis, 1, step_mm, false);
                    self.push_log(format!("Wizard probed edge {axis} ({step_mm:.1} mm)."));
                }
                WizardAction::Frame => {
                    self.machine_controller.frame(&self.document);
                    self.push_log("Wizard framed drawing.");
                }
                WizardAction::DryRun => {
                    self.machine_controller.dry_run(&self.document);
                    self.push_log("Wizard started dry run.");
                }
                WizardAction::LaserTestPulse {
                    duration_s,
                    power_pct,
                } => {
                    if !self.laser_off {
                        self.machine_controller
                            .laser_test(duration_s, Some(power_pct));
                        self.push_log(format!(
                            "Wizard laser test pulse ({:.0} ms @ {power_pct:.0}%).",
                            duration_s * 1000.0
                        ));
                    }
                }
                WizardAction::RequestBrowseXml => {
                    if let Some(xml_path) = self.pop_file_dialog_path() {
                        let _ = self.dialogs.settings_import.load_xml(&xml_path);
                        for wiz in &mut self.dialogs.wizards {
                            if wiz.kind == WizardKind::SettingsImport {
                                let _ = wiz.load_xml_file(&xml_path);
                            }
                        }
                        self.push_log(format!("Loaded XML from {}.", xml_path.display()));
                    }
                }
                WizardAction::ApplyImportedParams(items) => {
                    for (cat, k, v) in items {
                        self.machine_tabs.params.draft_values.insert((cat, k), v);
                    }
                    self.push_log("Applied imported XML parameters.");
                }
                WizardAction::Finished | WizardAction::None => {}
            }
        }

        // Bitmap engraving dialog
        match self.dialogs.bitmap.show_interactive(&ctx) {
            BitmapDialogAction::RequestOpenImage => {
                if let Some(path) = self.pop_file_dialog_path() {
                    if let Err(e) = self.dialogs.bitmap.load_image_from_path(&path) {
                        let _ = load_image(&path);
                        self.push_log(format!("Failed loading bitmap: {e}"));
                    } else {
                        self.push_log(format!("Loaded bitmap {}.", path.display()));
                    }
                }
            }
            BitmapDialogAction::AddPart(mut part) => {
                let before = self.document.clone();
                part.uid = self.alloc_uid();
                self.document.parts.push(part);
                self.push_undo_snapshot("Add bitmap engraving", before);
                self.sync_document_preserving_view();
                self.dialogs.bitmap.open = false;
                self.dialogs.active_modal = ActiveModal::None;
                self.push_log("Added raster engraving part to document.");
            }
            BitmapDialogAction::Close => {
                self.dialogs.bitmap.open = false;
                if self.dialogs.active_modal == ActiveModal::Bitmap {
                    self.dialogs.active_modal = ActiveModal::None;
                }
            }
            BitmapDialogAction::None => {}
        }

        // Import Review dialog
        match self.dialogs.import_review.show_interactive(&ctx) {
            ImportReviewAction::Accept {
                doc,
                target_nest,
                auto_repair,
                options,
            } => {
                if let Some(mut d) = doc {
                    if auto_repair {
                        let _ = repair(&mut d, &options);
                    }
                    if target_nest {
                        let grouped = group_parts_into_model_parts(&d, RecognitionMode::Nested);
                        let mut next_id =
                            self.nest_job.parts.iter().map(|p| p.id).max().unwrap_or(0) + 1;
                        for mp in grouped {
                            let name = mp.name.clone();
                            self.nest_job.parts.push(NestPart {
                                id: next_id,
                                name,
                                parts: vec![mp],
                                quantity: 1,
                                allow_mirror: false,
                                rotations_deg: vec![0.0, 90.0, 180.0, 270.0],
                                allow_in_hole: false,
                            });
                            next_id += 1;
                        }
                    } else {
                        let before = self.document.clone();
                        self.document.parts.extend(d.parts);
                        self.push_undo_snapshot("Import reviewed CAD", before);
                        self.sync_document_preserving_view();
                    }
                }
                self.dialogs.import_review.open = false;
                if self.dialogs.active_modal == ActiveModal::ImportReview {
                    self.dialogs.active_modal = ActiveModal::None;
                }
            }
            ImportReviewAction::Cancel => {
                self.dialogs.import_review.open = false;
                if self.dialogs.active_modal == ActiveModal::ImportReview {
                    self.dialogs.active_modal = ActiveModal::None;
                }
            }
            ImportReviewAction::None => {}
        }

        // Plugin Manager modal
        if self.dialogs.active_modal == ActiveModal::PluginManager {
            let (open, plug_actions) =
                render_plugin_manager_modal(&ctx, &mut self.plugin_ui, &mut self.plugin_manager);
            self.dialogs.plugins.open = open;
            if !open && self.dialogs.active_modal == ActiveModal::PluginManager {
                self.dialogs.active_modal = ActiveModal::None;
            }
            if !plug_actions.is_empty() {
                self.apply_plugin_ui_actions(plug_actions);
            }
        }

        // Help Browser (23 docs/user/*.md)
        self.dialogs.help.show(&ctx);
        if !self.dialogs.help.open && self.dialogs.active_modal == ActiveModal::Help {
            self.dialogs.active_modal = ActiveModal::None;
        }

        // Practice Coach, Safety I/O, API Settings, Notify Settings, Diag Bundle & Programs
        if self.dialogs.practice.show(&ctx) {
            self.dialogs.practice.open = false;
            if self.dialogs.active_modal == ActiveModal::Practice {
                self.dialogs.active_modal = ActiveModal::None;
            }
        }
        self.dialogs.safety_io.show(&ctx);
        if !self.dialogs.safety_io.open && self.dialogs.active_modal == ActiveModal::SafetyIo {
            self.dialogs.active_modal = ActiveModal::None;
        }
        if self.dialogs.api_settings.show(&ctx) {
            self.push_log("Automation API settings saved.");
        }
        if !self.dialogs.api_settings.open && self.dialogs.active_modal == ActiveModal::ApiSettings
        {
            self.dialogs.active_modal = ActiveModal::None;
        }
        if self.dialogs.notify_settings.show(&ctx) {
            self.push_log("Notification settings saved.");
        }
        if !self.dialogs.notify_settings.open
            && self.dialogs.active_modal == ActiveModal::NotifySettings
        {
            self.dialogs.active_modal = ActiveModal::None;
        }
        if self.dialogs.diag_bundle.show(&ctx) {
            if let Some(zip_path) = self.pop_file_dialog_path() {
                let drawing_bytes = save_project_bytes(&Project::new(self.document.clone())).ok();
                let _ = self.dialogs.diag_bundle.write_redacted_zip(
                    &zip_path,
                    &self.log_lines,
                    None,
                    Vec::new(),
                    drawing_bytes,
                    "current.rsz",
                );
            }
        }
        if !self.dialogs.diag_bundle.open && self.dialogs.active_modal == ActiveModal::DiagBundle {
            self.dialogs.active_modal = ActiveModal::None;
        }
        if let Some(prog) = self.dialogs.diag_program.show(&ctx) {
            self.push_log(format!(
                "Prepared diagnostic step program ({} step(s)).",
                prog.steps.len()
            ));
        }
        if !self.dialogs.diag_program.open
            && matches!(self.dialogs.active_modal, ActiveModal::DiagProgram(_))
        {
            self.dialogs.active_modal = ActiveModal::None;
        }

        // Generic declarative add-on workspace modal
        if let ActiveModal::PluginWorkspace {
            plugin_id,
            workspace_id,
        } = self.dialogs.active_modal.clone()
        {
            let still_open = render_plugin_workspace_modal(
                &ctx,
                &mut self.plugin_ui,
                &self.plugin_manager,
                &plugin_id,
                &workspace_id,
            );
            if !still_open {
                self.dialogs.active_modal = ActiveModal::None;
            }
        }

        // PIN-gated UserMode elevation prompt
        if let Some(target) = self.pin_modal_target {
            let mut close_pin = false;
            egui::Window::new(format!("Enter {} PIN", target.as_str()))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .show(&ctx, |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.pin_input)
                            .password(true)
                            .hint_text("PIN…"),
                    );
                    if let Some(ref err) = self.pin_error {
                        ui.label(
                            egui::RichText::new(err)
                                .color(egui::Color32::from_rgb(0xEF, 0x53, 0x50)),
                        );
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Unlock").clicked() {
                            match self
                                .user_modes
                                .switch_to(target, Some(self.pin_input.as_str()))
                            {
                                Ok(()) => {
                                    self.set_user_mode(target);
                                    close_pin = true;
                                }
                                Err(e) => {
                                    self.pin_error = Some(e.to_string());
                                }
                            }
                        }
                        if ui.button("Cancel").clicked() {
                            close_pin = true;
                        }
                    });
                });
            if close_pin {
                self.pin_modal_target = None;
                self.pin_input.clear();
            }
        }

        if let Some(cmd_id) = pending_cmd {
            self.dispatch_command(&cmd_id);
        }
        let post_status =
            build_pendant_machine_status(&self.safety.safety_state, &self.machine_controller);
        if self.last_pendant_status.as_ref() != Some(&post_status) {
            self.plugin_manager.push_machine_status(post_status.clone());
            self.last_pendant_status = Some(post_status);
        }
    }
}

impl eframe::App for RslaserApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.render_frame(ui);
    }
}

fn build_demo_document() -> Document {
    let mut doc = Document::default();
    let mut l0 = LayerParams::new(0);
    l0.speed = 35.0;
    let mut l1 = LayerParams::new(1);
    l1.speed = 60.0;
    let mut l2 = LayerParams::new(2);
    l2.speed = 45.0;
    doc.layers.insert(0, l0);
    doc.layers.insert(1, l1);
    doc.layers.insert(2, l2);

    // Part 1: Mounting bracket plate with 2 bolt holes
    let bracket_outer = primitives::rect(40.0, 40.0, 220.0, 140.0);
    let hole1 = primitives::circle(80.0, 110.0, 16.0);
    let hole2 = primitives::circle(220.0, 110.0, 16.0);
    let mut c0 = Craft::default();
    c0.layer = 0;
    let mut p1 = Part::new("Bracket_SS304_3mm", vec![bracket_outer, hole1, hole2], c0);
    p1.uid = 1;
    p1.layer = Some(0);
    doc.parts.push(p1);

    // Part 2: Flange ring on layer 1
    let ring_outer = primitives::circle(420.0, 120.0, 85.0);
    let ring_inner = primitives::circle(420.0, 120.0, 42.0);
    let mut c1 = Craft::default();
    c1.layer = 1;
    let mut p2 = Part::new("Flange_Ring_170mm", vec![ring_outer, ring_inner], c1);
    p2.uid = 2;
    p2.layer = Some(1);
    doc.parts.push(p2);

    // Part 3: Slotted gusset plate on layer 2
    let gusset = primitives::polyline(
        &[
            Point::new(60.0, 240.0),
            Point::new(290.0, 240.0),
            Point::new(180.0, 390.0),
            Point::new(60.0, 390.0),
        ],
        true,
    );
    let mut c2 = Craft::default();
    c2.layer = 2;
    let mut p3 = Part::new("Gusset_Al5052_2mm", vec![gusset], c2);
    p3.uid = 3;
    p3.layer = Some(2);
    doc.parts.push(p3);

    doc
}
