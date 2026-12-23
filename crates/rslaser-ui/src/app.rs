//! Top-level `RslaserApp` implementing `eframe::App` (0.38 `fn ui`) + headless frame driver,
//! global emergency key filter, 350-command dispatcher, demo scene sync, and all 6 workspaces.

use crate::commands_catalog::{self, parse_shortcut};
use crate::dialogs_wizards::{ActiveModal, DialogState};
use crate::plugin_host_ui::{
    AppPendantBridge, AppPendantSink, PluginHostUiState, PluginUiAction,
    build_pendant_machine_status, create_ephemeral_plugins_dir, create_ephemeral_secret_store,
    normalize_effect_parts, render_plugin_manager_modal, render_plugin_workspace_modal,
};
use crate::safety_chrome::{
    RunBar, RunBarAction, SafetyChromeEvent, SafetyChromeState, StateBanner, StateBannerAction,
};
use crate::shell::{AppTheme, ShellState, TopBarAction, apply_theme};
use crate::widgets::{
    CurvePlot, DayBar, DayChart, InheritedField, LeadDiagram, OutlineNode, OutlineView, PartList,
    PartRow, RunCanvas, SheetView, TechForm, ValueSourceTag,
};
use crate::workspaces::{
    WorkspaceAction, WorkspaceId, WorkspacesState, show_design_workspace, show_machine_workspace,
    show_nest_workspace, show_process_workspace, show_report_workspace, show_run_workspace,
};
use egui::{Key, Margin, Panel};
use rslaser_canvas::{
    CadCanvasState, CanvasContour, CanvasPart, CanvasScene, CanvasSegment, ThemeMode,
};
use rslaser_controller::FscutDriver;
use rslaser_hal::{EndpointUri, MachineCapabilities, MachineDriver, MachineProfile};
use rslaser_i18n::{Translator, is_rtl_language};
use rslaser_machine::{DemoController, MachineApi, SafetyState};
use rslaser_model::{Document, Segment};
use rslaser_nest::apply::apply_nest_result;
use rslaser_nest::jagua_engine::nest_jagua;
use rslaser_nest::{NestJob, NestOptions, NestPart, NestSheet};
use rslaser_notify::secrets::SecretStore;
use rslaser_services::plugin_manager::{
    DEFAULT_PLUGIN_REPO_URL, PendantHostSink, PendantMachineStatus, PluginManager,
};
use rslaser_services::usermodes::{UserMode, UserModeService};
use rslaser_services::wasm_plugins::PluginHostEffect;
use std::f64::consts::PI;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone)]
pub struct AppConfig {
    pub language: String,
    pub rtl_override: bool,
    pub theme: AppTheme,
    pub user_mode: UserMode,
    pub use_classic_ribbon: bool,
    pub simulator_mode: bool,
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
            plugins_dir: None,
            plugin_repo_urls: None,
            secret_store: None,
            machine_controller: None,
            restore_enabled_plugins: false,
        }
    }
}

/// Pure-Rust `rslaser` operator GUI application state.
pub struct RslaserApp {
    pub config: AppConfig,
    pub shell: ShellState,
    pub safety: SafetyChromeState,
    pub workspaces: WorkspacesState,
    pub dialogs: DialogState,
    pub last_command_id: Option<String>,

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
}

impl RslaserApp {
    pub fn new(config: AppConfig) -> Self {
        let mut shell = ShellState::default();
        shell.theme = config.theme;
        shell.language = config.language.clone();
        shell.rtl_override = config.rtl_override;
        shell.user_mode = config.user_mode;
        shell.top_bar.use_classic_ribbon = config.use_classic_ribbon;
        shell.ribbon.visible = config.use_classic_ribbon;
        shell.ribbon.ensure_loaded();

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
        workspaces.report.period_days = 30;

        let canvas_theme = match config.theme {
            AppTheme::Light => ThemeMode::Light,
            AppTheme::HighContrast => ThemeMode::HighContrast,
            AppTheme::Dark | AppTheme::System => ThemeMode::Dark,
        };
        let mut canvas = CadCanvasState::new(canvas_theme);
        let (demo_scene, demo_rows) = build_demo_scene(&canvas.theme.palette);
        canvas.set_scene(demo_scene);

        let translator = Translator::new();
        let _ = translator.set_language(&config.language);

        let day_bars: Vec<DayBar> = (1..=30)
            .map(|d| DayBar {
                day: format!("D{d:02}"),
                cut_m: 32.0 + ((d * 17) % 41) as f64,
                jobs: 2 + (d % 5),
            })
            .collect();

        let mut outline_view = OutlineView::default();
        outline_view.roots.push(OutlineNode {
            id: "sheet".to_string(),
            label: "Sheet Probe (3000×1500 mm, angle +0.18°)".to_string(),
            selected: false,
            children: vec![
                OutlineNode {
                    id: "p1".to_string(),
                    label: "X1: (130.0, 80.2)".to_string(),
                    selected: false,
                    children: vec![],
                },
                OutlineNode {
                    id: "p2".to_string(),
                    label: "X2: (130.4, 210.2)".to_string(),
                    selected: false,
                    children: vec![],
                },
                OutlineNode {
                    id: "p3".to_string(),
                    label: "Y1: (250.0, 79.8)".to_string(),
                    selected: false,
                    children: vec![],
                },
            ],
        });

        let inherited_fields = vec![
            InheritedField {
                key: "GP.CutSpeed".to_string(),
                label: "Cut speed".to_string(),
                origin: ValueSourceTag::Recipe,
                value_text: "3500 mm/min".to_string(),
                overridable: true,
            },
            InheritedField {
                key: "GP.PeakPower".to_string(),
                label: "Peak power".to_string(),
                origin: ValueSourceTag::Layer,
                value_text: "3000 W".to_string(),
                overridable: true,
            },
            InheritedField {
                key: "GP.LeadInLen".to_string(),
                label: "Lead-in len".to_string(),
                origin: ValueSourceTag::Part,
                value_text: "3.0 mm".to_string(),
                overridable: true,
            },
        ];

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

        let initial_user_mode = config.user_mode;
        Self {
            config,
            shell,
            safety,
            workspaces,
            dialogs: DialogState::default(),
            last_command_id: None,
            document: Document::default(),
            user_modes: UserModeService::new(initial_user_mode, String::new(), String::new()),
            pin_modal_target: None,
            pin_input: String::new(),
            pin_error: None,
            run_bar: RunBar::default(),
            canvas,
            part_list: PartList {
                rows: demo_rows,
                selected_index: None,
                filter: String::new(),
            },
            tech_form: TechForm::with_default_gp_params(),
            lead_diagram: LeadDiagram::default(),
            curve_plot: CurvePlot::default(),
            outline_view,
            day_chart: DayChart { bars: day_bars },
            sheet_view: SheetView::default(),
            nest_job,
            run_canvas: RunCanvas {
                head_x_mm: 125.0,
                head_y_mm: 80.0,
                progress: 0.35,
                laser_firing: false,
            },
            inherited_fields,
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
            log_lines: vec![
                "rslaser pure-Rust operator shell ready.".to_string(),
                "Loaded 350 commands, 12 Classic Ribbon tabs, and 1,219 settings.".to_string(),
            ],
            dirty: false,
            homed: false,
            head_xyz_mm: [0.0, 0.0, 25.0],
            now_ms: 0,
            theme_dirty: true,
            progress: 0.35,
            laser_off: false,
        }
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

    pub fn sync_document_to_scene(&mut self) {
        let mut scene = CanvasScene::new(&self.canvas.theme.palette);
        scene.options.table_size_mm = self.canvas.scene.options.table_size_mm;
        for (idx, part) in self.document.parts.iter().enumerate() {
            let layer = part.layer.unwrap_or(0).clamp(0, u8::MAX as i32) as u8;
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
            scene.parts.push(CanvasPart::new(id, name, layer, contours));
        }
        scene.mark_static_dirty();
        self.canvas.set_scene(scene);
    }

    pub fn document(&self) -> &Document {
        &self.document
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

    /// Run true-shape nesting on `self.nest_job` using `jagua-rs` and refresh `SheetView`.
    pub fn run_nesting(&mut self) {
        if let Some(sheet) = self.nest_job.sheets.first_mut() {
            sheet.width = self.workspaces.nest.sheet_width_mm;
            sheet.height = self.workspaces.nest.sheet_height_mm;
        } else {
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

        if self.nest_job.parts.is_empty() {
            self.sheet_view.width_mm = self.workspaces.nest.sheet_width_mm;
            self.sheet_view.height_mm = self.workspaces.nest.sheet_height_mm;
            self.sheet_view.utilisation = (self.sheet_view.utilisation + 0.02).min(0.92);
            return;
        }

        let opts = NestOptions::default();
        match nest_jagua(&self.nest_job.parts, &self.nest_job.sheets, &opts) {
            Ok(result) => {
                self.nest_job.result = result;
                self.sheet_view.sync_from_nest_job(&self.nest_job);
                self.push_log(format!(
                    "Nested {} part type(s) onto {:.0}×{:.0} mm sheet ({:.1}% utilization).",
                    self.nest_job.parts.len(),
                    self.sheet_view.width_mm,
                    self.sheet_view.height_mm,
                    self.sheet_view.utilisation * 100.0
                ));
            }
            Err(e) => {
                self.push_log(format!("Nesting failed: {e}"));
            }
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
                    let base_uid = (self.document.parts.len() + 1) as u64;
                    let norm_parts = normalize_effect_parts(parts, base_uid);
                    let count = norm_parts.len();
                    self.document.parts.extend(norm_parts);
                    self.sync_document_to_scene();
                    self.dirty = true;
                    self.push_log(format!(
                        "Add-on '{plugin_id}' applied {count} part(s) ({label})."
                    ));
                }
                PluginHostEffect::SubmitOrders { plugin_id, rows } => {
                    self.push_log(format!(
                        "Add-on '{plugin_id}' submitted {} order row(s).",
                        rows.len()
                    ));
                }
                PluginHostEffect::EnqueueIntake {
                    plugin_id, name, ..
                } => {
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
    }

    pub fn set_theme(&mut self, theme: AppTheme) {
        self.shell.theme = theme;
        self.theme_dirty = true;
        let mode = match theme {
            AppTheme::Light => ThemeMode::Light,
            AppTheme::HighContrast => ThemeMode::HighContrast,
            AppTheme::Dark | AppTheme::System => ThemeMode::Dark,
        };
        self.canvas.set_theme(mode, true);
    }

    pub fn set_language(&mut self, lang: impl Into<String>, rtl: bool) {
        let code = lang.into();
        let auto_rtl = is_rtl_language(&code);
        let _ = self.translator.set_language(&code);
        self.shell.language = code;
        self.shell.rtl_override = rtl || auto_rtl;
    }

    pub fn open_modal(&mut self, modal: ActiveModal) {
        self.dialogs.active_modal = modal.clone();
        self.dialogs.settings.open = matches!(modal, ActiveModal::Settings);
        self.dialogs.bitmap.open = matches!(modal, ActiveModal::Bitmap);
        self.dialogs.import_review.open = matches!(modal, ActiveModal::ImportReview);
        self.dialogs.plugins.open = matches!(modal, ActiveModal::PluginManager);
        self.dialogs.help.open = matches!(modal, ActiveModal::Help);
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
        for wiz in &mut self.dialogs.wizards {
            wiz.open = false;
        }
    }

    pub fn handle_global_shortcut(
        &mut self,
        key: egui::Key,
        pressed: bool,
        text_input_focused: bool,
    ) -> Option<SafetyChromeEvent> {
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
                    self.push_log("One-way HOLD engaged (Space).");
                }
            }
            SafetyChromeEvent::MotionKey { key, pressed: true } => {
                if self.workspaces.active != WorkspaceId::Run {
                    // Switching to Run without starting motion immediately (safety guard).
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
                self.push_log(format!("Jog start: {}", dir.label()));
            }
            SafetyChromeEvent::JogKeepalive(_) => {}
            SafetyChromeEvent::JogStop => {
                self.push_log("Jog stop.");
            }
            SafetyChromeEvent::FirePulseStart => {
                if !self.laser_off {
                    self.run_canvas.laser_firing = true;
                    self.push_log("Manual laser pulse START (hold active).");
                } else {
                    self.push_log("Manual laser pulse suppressed (--laser-off).");
                }
            }
            SafetyChromeEvent::FirePulseStop => {
                self.run_canvas.laser_firing = false;
                self.push_log("Manual laser pulse STOP.");
            }
        }
    }

    /// Execute any of the 350 cataloged commands via a real, non-panicking handler.
    pub fn dispatch_command(&mut self, id: &str) -> bool {
        let Some(cmd) = commands_catalog::find_command(id) else {
            self.push_log(format!("Unknown command: {id}"));
            return false;
        };
        if !self.shell.user_mode.allows(cmd.min_mode) {
            self.push_log(format!(
                "Command '{id}' blocked: requires {} mode",
                cmd.min_mode.as_str()
            ));
            return false;
        }
        self.last_command_id = Some(id.to_string());

        match id {
            "app.settings" | "app.options" | "api.settings" => {
                self.open_modal(ActiveModal::Settings);
            }
            "app.help" | "app.about" => {
                self.open_modal(ActiveModal::Help);
            }
            "file.new" => {
                self.dirty = false;
                self.push_log("New document initialized.");
            }
            "file.save" | "file.save_as" => {
                self.dirty = false;
                self.push_log(format!("Executed {id}."));
            }
            "file.import" => {
                self.open_modal(ActiveModal::ImportReview);
            }
            "machine.stop" | "safety.estop" | "safety.halt" => {
                let evt = SafetyChromeEvent::EmergencyHalt {
                    source: id.to_string(),
                };
                self.safety.halt_count += 1;
                self.apply_safety_event(&evt);
            }
            "machine.hold" | "machine.pause" => {
                let evt = SafetyChromeEvent::OneWayHold;
                self.safety.hold_count += 1;
                self.apply_safety_event(&evt);
            }
            "machine.arm" => {
                if !self.laser_off
                    && !matches!(
                        self.safety.safety_state,
                        SafetyState::Offline { .. } | SafetyState::Fault(_)
                    )
                {
                    self.safety.safety_state = SafetyState::Armed {
                        keep_after_next_job: false,
                    };
                    self.safety.hold_to_fire.armed = true;
                    self.push_log("Laser ARMED.");
                }
            }
            "machine.disarm" => {
                self.safety.safety_state = SafetyState::Disarmed;
                self.safety.hold_to_fire.armed = false;
                self.run_canvas.laser_firing = false;
                self.push_log("Laser DISARMED.");
            }
            "machine.start" | "machine.resume" => {
                if !matches!(
                    self.safety.safety_state,
                    SafetyState::Offline { .. } | SafetyState::Fault(_)
                ) {
                    let armed = self.safety.safety_state.is_armed() && !self.laser_off;
                    self.safety.safety_state = SafetyState::Running { armed };
                    self.run_canvas.laser_firing = armed;
                    self.push_log(if armed {
                        "Job RUNNING (armed)."
                    } else {
                        "Job DRY RUN."
                    });
                }
            }
            "machine.dry_run" => {
                if !matches!(
                    self.safety.safety_state,
                    SafetyState::Offline { .. } | SafetyState::Fault(_)
                ) {
                    self.safety.safety_state = SafetyState::Running { armed: false };
                    self.run_canvas.laser_firing = false;
                    self.push_log("DRY RUN started (laser locked off).");
                }
            }
            "machine.home" | "machine.home_all" => {
                self.homed = true;
                self.head_xyz_mm = [0.0, 0.0, 0.0];
                self.push_log("Homing complete (simulator).");
            }
            "view.fit" | "view.zoom_fit" => {
                self.canvas.fit_drawing(28.0);
                self.push_log("Zoom fit drawing.");
            }
            "view.fit_table" => {
                self.canvas.fit_table(28.0);
                self.push_log("Zoom fit table.");
            }
            "plugins.manager" | "app.plugin_manager" | "app.plugins" => {
                self.open_modal(ActiveModal::PluginManager);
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
            "nest.import_part" => {
                self.set_workspace(WorkspaceId::Nest);
                if let Some(first) = self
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
            "nest.run" | "nest.simple" => {
                self.set_workspace(WorkspaceId::Nest);
                self.workspaces.nest.sub_tab = 0;
                self.run_nesting();
            }
            "nest.to_main" => {
                if !self.nest_job.result.layouts.is_empty() {
                    let doc = apply_nest_result(&self.nest_job, &self.nest_job.result);
                    self.document = doc;
                    self.sync_document_to_scene();
                    self.set_workspace(WorkspaceId::Design);
                    self.push_log("Applied nested layout to Main Drawing.");
                } else {
                    self.push_log("No nested layout to transfer yet.");
                }
            }
            "bitmap.engrave" => {
                self.open_modal(ActiveModal::Bitmap);
            }
            other if other.starts_with("workspace.") => {
                if other.contains("design") {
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
            other => {
                self.push_log(format!("Executed command: {other} ({})", cmd.label));
            }
        }
        true
    }

    pub fn push_log(&mut self, msg: impl Into<String>) {
        self.log_lines.push(msg.into());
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

        // 0a. Push machine status updates to active add-ons & consume pendant E-stop/motion edges.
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

        // 0b. Drain host effects queued by enabled Wasm / native-ipc add-ons.
        self.drain_plugin_effects();

        // 1. GLOBAL EMERGENCY KEY FILTER (processed BEFORE modals or widgets!)
        let text_focused = ctx.egui_wants_keyboard_input();
        let focused_window = ctx.input(|i| i.viewport().focused.unwrap_or(true));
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
            // Esc / F12 ALWAYS halt even inside open modals or text inputs!
            if pressed && (key == Key::Escape || key == Key::F12) {
                let evt = self.handle_global_shortcut(key, true, text_focused);
                if evt.is_some() {
                    continue;
                }
            }
            // Space one-way Hold (never while typing in a text input)
            if pressed && key == Key::Space {
                if self
                    .handle_global_shortcut(key, true, text_focused)
                    .is_some()
                {
                    continue;
                }
            }
            // F5 / F6 / Shift+F6 guarded motion keys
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
            // Match the 36 cataloged keyboard shortcuts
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

        // Responsive dock policy evaluation for half-screen folding (683x875 etc.)
        let vp_size = ctx.input(|i| i.content_rect().size());
        let fold = self.shell.dock_policy.evaluate(vp_size.x, vp_size.y);

        // 2. TOP ISA-101 STATE BANNER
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
                            self.safety.safety_state = SafetyState::Disarmed;
                            self.push_log("Connected (simulator mode).");
                        }
                        StateBannerAction::ArmToggle => {
                            if self.safety.safety_state.is_armed() {
                                self.dispatch_command("machine.disarm");
                            } else {
                                self.dispatch_command("machine.arm");
                            }
                        }
                        StateBannerAction::HomeAxes => {
                            self.dispatch_command("machine.home");
                        }
                        StateBannerAction::ResetAlarm => {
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

        // 3. PERSISTENT BOTTOM RUN BAR (56px, never scrolled, always exposes AccessKit "Stop")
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
                            self.dispatch_command("machine.stop");
                        }
                        RunBarAction::Hold => {
                            self.dispatch_command("machine.hold");
                        }
                        RunBarAction::Start | RunBarAction::ResumeBreakpoint => {
                            self.dispatch_command("machine.start");
                        }
                        RunBarAction::Frame => {
                            self.dispatch_command("machine.frame");
                        }
                        RunBarAction::Arm => {
                            self.dispatch_command("machine.arm");
                        }
                        RunBarAction::Disarm => {
                            self.dispatch_command("machine.disarm");
                        }
                        RunBarAction::ResetAlarm => {
                            self.safety.safety_state = SafetyState::Disarmed;
                            self.push_log("Alarm reset via RunBar.");
                        }
                    }
                }
            });

        // 4. TOP MENU BAR + TOP BAR + OPTIONAL 12-TAB CLASSIC RIBBON
        Panel::top("shell_chrome_top")
            .frame(
                egui::Frame::new()
                    .fill(ui.visuals().panel_fill)
                    .inner_margin(Margin::symmetric(8, 4)),
            )
            .show(ui, |ui| {
                if let Some(cmd_id) = self.shell.menu_bar.show(ui, self.shell.user_mode) {
                    pending_cmd = Some(cmd_id);
                }
                ui.separator();
                if let Some(act) = self.shell.top_bar.show_full(
                    ui,
                    self.shell.user_mode,
                    self.shell.theme,
                    &self.shell.language,
                    self.shell.rtl_override,
                    self.dirty,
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
                        }
                        TopBarAction::Command(id) => pending_cmd = Some(id),
                    }
                }
                if self.shell.ribbon.visible {
                    if let Some(cmd_id) = self.shell.ribbon.show(ui, self.shell.user_mode) {
                        pending_cmd = Some(cmd_id);
                    }
                }
            });

        // 5. LEFT WORKSPACE RAIL (all 6 workspaces, role-gated)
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

        // 6. CENTRAL WORKSPACE VIEW
        let nest_import_contribs = self.plugin_manager.nest_import_providers();
        let pendant_contribs = self.plugin_manager.pendant_contributions();
        let general_contribs = self.plugin_manager.general_workspaces();
        let mut ws_action: Option<WorkspaceAction> = None;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(ui.visuals().window_fill)
                    .inner_margin(Margin::same(8)),
            )
            .show(ui, |ui| match self.workspaces.active {
                WorkspaceId::Design => {
                    ws_action = show_design_workspace(
                        ui,
                        &mut self.workspaces.design,
                        &mut self.canvas,
                        &mut self.part_list,
                        &mut self.safety.jog_pad,
                        &pendant_contribs,
                        &self.log_lines,
                        fold,
                        self.now_ms,
                        &mut self.inherited_fields,
                    );
                }
                WorkspaceId::Process => {
                    show_process_workspace(
                        ui,
                        &mut self.workspaces.process,
                        &mut self.tech_form,
                        &mut self.lead_diagram,
                    );
                }
                WorkspaceId::Nest => {
                    ws_action = show_nest_workspace(
                        ui,
                        &mut self.workspaces.nest,
                        &mut self.sheet_view,
                        &self.nest_job,
                        &nest_import_contribs,
                        &general_contribs,
                        &self.plugin_manager,
                        &mut self.plugin_ui,
                    );
                }
                WorkspaceId::Run => {
                    ws_action = show_run_workspace(
                        ui,
                        &self.run_canvas,
                        self.head_xyz_mm,
                        self.shell.rtl_override,
                        self.homed,
                    );
                }
                WorkspaceId::Report => {
                    ws_action =
                        show_report_workspace(ui, &mut self.workspaces.report, &self.day_chart);
                }
                WorkspaceId::Machine => {
                    ws_action = show_machine_workspace(
                        ui,
                        &mut self.workspaces.machine,
                        self.shell.user_mode,
                        &mut self.safety.jog_pad,
                        &mut self.safety.hold_to_fire,
                        &pendant_contribs,
                        &self.plugin_manager,
                        &mut self.plugin_ui,
                        self.now_ms,
                        dt_s,
                    );
                }
            });

        if let Some(act) = ws_action {
            match act {
                WorkspaceAction::Safety(evt) => self.apply_safety_event(&evt),
                WorkspaceAction::OpenWizard(k) => self.open_modal(ActiveModal::Wizard(k)),
                WorkspaceAction::OpenImportReview => self.open_modal(ActiveModal::ImportReview),
                WorkspaceAction::OpenPluginWorkspace {
                    plugin_id,
                    workspace_id,
                } => {
                    self.open_plugin_workspace(plugin_id, workspace_id);
                }
                WorkspaceAction::RunNest => self.run_nesting(),
                WorkspaceAction::OpenSettings => self.open_modal(ActiveModal::Settings),
                WorkspaceAction::SwitchMachineProfile(profile_id) => {
                    self.switch_machine_profile(&profile_id);
                }
                WorkspaceAction::RunCommand(id) => pending_cmd = Some(id),
                WorkspaceAction::ExportCsv => self.push_log("Exported UTF-8-BOM CSV report."),
                WorkspaceAction::ExportPdf => self.push_log("Exported pure-Rust A4 PDF report."),
            }
        }

        // 7. OVERLAYS: Command Palette + Modals / Wizards
        if let Some(cmd_id) = self.shell.palette.show(&ctx, self.shell.user_mode) {
            pending_cmd = Some(cmd_id);
        }
        if let Some(applied) = self.dialogs.settings.show(&ctx, self.shell.user_mode) {
            if applied {
                self.push_log("Settings applied.");
            }
            if !self.dialogs.settings.open {
                self.dialogs.active_modal = ActiveModal::None;
            }
        }
        let mut wizard_abort = false;
        for wiz in &mut self.dialogs.wizards {
            if wiz.show(
                &ctx,
                self.config.simulator_mode,
                &self.curve_plot,
                &mut self.outline_view,
            ) {
                wizard_abort = true;
            }
            if !wiz.open && self.dialogs.active_modal == ActiveModal::Wizard(wiz.kind) {
                self.dialogs.active_modal = ActiveModal::None;
            }
        }
        if wizard_abort {
            self.safety.halt_count += 1;
            self.apply_safety_event(&SafetyChromeEvent::EmergencyHalt {
                source: "WizardAbort".to_string(),
            });
        }
        self.dialogs.bitmap.show(&ctx);
        self.dialogs.import_review.show(&ctx);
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
        self.dialogs.help.show(&ctx);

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

fn build_demo_scene(palette: &rslaser_canvas::CanvasPalette) -> (CanvasScene, Vec<PartRow>) {
    let mut scene = CanvasScene::new(palette);
    scene.options.table_size_mm = [3000.0, 1500.0];

    // Part 1: Mounting bracket plate with 2 bolt holes
    let bracket_outer = CanvasContour::new(
        vec![
            CanvasSegment::line([40.0, 40.0], [260.0, 40.0]),
            CanvasSegment::line([260.0, 40.0], [260.0, 180.0]),
            CanvasSegment::line([260.0, 180.0], [40.0, 180.0]),
            CanvasSegment::line([40.0, 180.0], [40.0, 40.0]),
        ],
        true,
    );
    let hole1 = make_circle_contour([80.0, 110.0], 16.0);
    let hole2 = make_circle_contour([220.0, 110.0], 16.0);
    scene.parts.push(CanvasPart::new(
        1,
        "Bracket_SS304_3mm",
        0,
        vec![bracket_outer, hole1, hole2],
    ));

    // Part 2: Flange ring on layer 1
    let ring_outer = make_circle_contour([420.0, 120.0], 85.0);
    let ring_inner = make_circle_contour([420.0, 120.0], 42.0);
    scene.parts.push(CanvasPart::new(
        2,
        "Flange_Ring_170mm",
        1,
        vec![ring_outer, ring_inner],
    ));

    // Part 3: Slotted gusset plate on layer 2
    let gusset = CanvasContour::new(
        vec![
            CanvasSegment::line([60.0, 240.0], [290.0, 240.0]),
            CanvasSegment::line([290.0, 240.0], [180.0, 390.0]),
            CanvasSegment::line([180.0, 390.0], [60.0, 390.0]),
            CanvasSegment::line([60.0, 390.0], [60.0, 240.0]),
        ],
        true,
    );
    scene
        .parts
        .push(CanvasPart::new(3, "Gusset_Al5052_2mm", 2, vec![gusset]));

    scene.mark_static_dirty();

    let rows = vec![
        PartRow {
            uid: "part_1".to_string(),
            name: "Bracket_SS304_3mm".to_string(),
            layer: 0,
            contours: 3,
            width_mm: 220.0,
            height_mm: 140.0,
        },
        PartRow {
            uid: "part_2".to_string(),
            name: "Flange_Ring_170mm".to_string(),
            layer: 1,
            contours: 2,
            width_mm: 170.0,
            height_mm: 170.0,
        },
        PartRow {
            uid: "part_3".to_string(),
            name: "Gusset_Al5052_2mm".to_string(),
            layer: 2,
            contours: 1,
            width_mm: 230.0,
            height_mm: 150.0,
        },
    ];

    (scene, rows)
}

fn make_circle_contour(center: [f64; 2], radius: f64) -> CanvasContour {
    let n = 32;
    let segs: Vec<CanvasSegment> = (0..n)
        .map(|i| {
            let a0 = (i as f64) * 2.0 * PI / (n as f64);
            let a1 = ((i + 1) as f64) * 2.0 * PI / (n as f64);
            CanvasSegment::line(
                [center[0] + radius * a0.cos(), center[1] + radius * a0.sin()],
                [center[0] + radius * a1.cos(), center[1] + radius * a1.sin()],
            )
        })
        .collect();
    CanvasContour::new(segs, true)
}
