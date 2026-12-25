//! Dialogs and guided wizards:
//! - Editable & `config.toml`-persisted 13-page `SettingsDialog` (all 1,219 settings + PINs)
//! - Interactive `Procedure`-backed 6 hardware `WizardDialog`s (red `Abort -> safe_halt`) + `SettingsImportDialog`
//! - Real image -> dither/halftone -> `RasterEngravingData` `BitmapDialog`
//! - Real `RepairReport`-backed `ImportReviewDialog`
//! - 6-lesson simulator-only `PracticeCoachDialog`
//! - Dedicated `SafetyIoDialog`, `ApiSettingsDialog`, `NotifyDialog`
//! - Redacted diagnostic ZIP `BundleDialog` & `programs`-backed `DiagProgramDialog`
//! - `PluginManagerDialog`
//! - Offline 23-document Markdown `HelpBrowser` with full-text search, cross-topic links, and Back/Forward history.

use crate::commands_catalog::{self, SETTINGS_PAGES};
use crate::safety_chrome::STOP_RED_FILL;
use crate::shell::{ThemeTokens, current_theme_from_ctx};
use crate::widgets::{CurvePlot, LeadDiagram, OutlineView};
use egui::{Align, Color32, ColorImage, Layout, RichText, Role, TextureOptions, WidgetInfo, vec2};
use rslaser_diag_report::bundle::{BundleEntry, BundleSources, contents, write_bundle};
use rslaser_diag_report::programs::{
    BallBarParams, BurnInParams, InterferometerParams, LightTestParams, MeasureParams, StepProgram,
    generate_ball_bar, generate_burn_in, generate_interferometer, generate_light_test,
    generate_measure,
};
use rslaser_formats_cad::engrave::image_ops::{self, GrayImage};
use rslaser_formats_cad::engrave::raster::{self, RasterMode, RasterParams};
use rslaser_formats_cad::params::XmlParamFile;
use rslaser_machine::SafetyState;
use rslaser_model::{Contour, Craft, Document, LeadParams, Line, Part, Point, Segment};
use rslaser_services::config::{
    AppSettings, UnitsConfig, default_machine_profiles, driver_parameter_specs,
    read_profile_driver_param, write_profile_driver_param,
};
use rslaser_services::practice::{PracticeLessonId, PracticeService};
use rslaser_services::procedures::{
    Procedure, commissioning_procedure, commissioning_procedure_for, edge_seek_procedure,
    focus_home_procedure, follower_cal_procedure, laser_test_procedure, laser_test_procedure_for,
    settings_import_procedure, settings_import_procedure_for,
};
use rslaser_services::repair::{FindingKind, RepairOptions, RepairReport};
use rslaser_services::usermodes::{UserMode, UserModeService};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const MODAL_BTN_HEIGHT: f32 = 28.0;

fn modal_bounds(ctx: &egui::Context, default_size: egui::Vec2) -> (egui::Vec2, egui::Vec2) {
    let max_sz = ctx.content_rect().size() * 0.92;
    let def_sz = vec2(default_size.x.min(max_sz.x), default_size.y.min(max_sz.y));
    (def_sz, max_sz)
}

fn humanize_finding_kind(kind: FindingKind) -> &'static str {
    match kind {
        FindingKind::OpenContour => "Open contour",
        FindingKind::Duplicate => "Duplicate",
        FindingKind::Overlap => "Overlap",
        FindingKind::ZeroLength => "Zero length",
        FindingKind::TinySegment => "Tiny segment",
        FindingKind::TinyObject => "Tiny object",
        FindingKind::SelfIntersection => "Self-intersection",
        FindingKind::Text => "Text",
    }
}

// =============================================================================
// Guided Procedure Wizards (6 hardware wizards + SettingsImportDialog)
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WizardKind {
    Commissioning,
    EdgeSeek,
    FollowerCal,
    FocusHome,
    LaserTest,
    SettingsImport,
}

impl WizardKind {
    pub const ALL: [Self; 6] = [
        Self::Commissioning,
        Self::EdgeSeek,
        Self::FollowerCal,
        Self::FocusHome,
        Self::LaserTest,
        Self::SettingsImport,
    ];

    pub const fn title(self) -> &'static str {
        match self {
            Self::Commissioning => "Commissioning checklist",
            Self::EdgeSeek => "Edge seek",
            Self::FollowerCal => "Follower calibration",
            Self::FocusHome => "Focus homing",
            Self::LaserTest => "Laser test",
            Self::SettingsImport => "Settings import",
        }
    }

    pub fn steps(self) -> &'static [&'static str] {
        match self {
            Self::Commissioning => &[
                "1. Safety & E-stop verification",
                "2. Home all axes",
                "3. Axis direction & soft limits check",
                "4. Assist gas check",
                "5. Sign-off summary",
            ],
            Self::EdgeSeek => &[
                "1. Position over sheet corner",
                "2. Probe X edge",
                "3. Probe Y edge",
                "4. Apply sheet angle & origin",
            ],
            Self::FollowerCal => &[
                "1. Inspect nozzle & capacitance",
                "2. Sweep height curve",
                "3. Verify linearity & save calibration",
            ],
            Self::FocusHome => &[
                "1. Clear cutting head travel",
                "2. Home focus axis",
                "3. Verify zero offset",
            ],
            Self::LaserTest => &[
                "1. Prepare test target & safety glasses",
                "2. Execute low-power test pulse",
                "3. Inspect beam centering",
            ],
            Self::SettingsImport => &[
                "1. Select vendor XML backup",
                "2. Review mapped parameters",
                "3. Apply imported settings",
            ],
        }
    }

    pub fn build_procedure(self) -> Procedure {
        match self {
            Self::Commissioning => commissioning_procedure(),
            Self::EdgeSeek => edge_seek_procedure(),
            Self::FollowerCal => follower_cal_procedure(),
            Self::FocusHome => focus_home_procedure(),
            Self::LaserTest => laser_test_procedure(),
            Self::SettingsImport => settings_import_procedure(),
        }
    }
}

/// Active target machine context passed into [`WizardDialog::show_for_machine`].
#[derive(Debug, Clone, PartialEq)]
pub struct WizardMachineContext {
    pub profile_id: String,
    pub profile_name: String,
    pub driver_kind: String,
    pub driver_badge: String,
    pub laser_label: String,
    pub rated_power_w: f64,
    pub work_area_mm: [f64; 3],
    pub supports_homing: bool,
    pub supports_height_follower: bool,
    pub supports_autofocus: bool,
    pub supports_edge_seek: bool,
    pub has_assist_gas: bool,
}

impl Default for WizardMachineContext {
    fn default() -> Self {
        Self {
            profile_id: "fscut-main".to_string(),
            profile_name: "Fiber Laser (FSCUT)".to_string(),
            driver_kind: "fscut".to_string(),
            driver_badge: "FSCUT".to_string(),
            laser_label: "Fiber".to_string(),
            rated_power_w: 1500.0,
            work_area_mm: [3000.0, 1500.0, 120.0],
            supports_homing: true,
            supports_height_follower: true,
            supports_autofocus: true,
            supports_edge_seek: true,
            has_assist_gas: true,
        }
    }
}

impl WizardMachineContext {
    pub fn from_profile(
        profile: &rslaser_hal::MachineProfile,
        caps: &rslaser_hal::MachineCapabilities,
    ) -> Self {
        Self {
            profile_id: profile.id.clone(),
            profile_name: profile.name.clone(),
            driver_kind: profile.driver_kind.clone(),
            driver_badge: profile.driver_badge().to_string(),
            laser_label: profile.laser_source().label().to_string(),
            rated_power_w: profile.rated_power_w(),
            work_area_mm: profile.work_area_mm,
            supports_homing: caps.supports_homing,
            supports_height_follower: caps.supports_height_follower,
            supports_autofocus: caps.supports_autofocus,
            supports_edge_seek: caps.supports_edge_seek,
            has_assist_gas: profile.has_assist_gas(),
        }
    }
}

/// Interactive action emitted by [`WizardDialog::show_interactive`] / [`WizardDialog::show_for_machine`].
#[derive(Debug, Clone, PartialEq)]
pub enum WizardAction {
    None,
    AbortSafeHalt(String),
    HomeAll,
    HomeAxis(String),
    OpenMachineConfig,
    ProbeEdge { axis: String, step_mm: f64 },
    Frame,
    DryRun,
    LaserTestPulse { duration_s: f64, power_pct: f64 },
    RequestBrowseXml,
    ApplyImportedParams(Vec<(String, String, String)>),
    Finished,
}

#[derive(Debug, Clone)]
pub struct WizardDialog {
    pub kind: WizardKind,
    pub step_index: usize,
    pub open: bool,
    pub procedure: Procedure,
    pub prerequisites_checked: Vec<bool>,
    pub last_action_log: String,
    pub pulse_power_pct: f64,
    pub pulse_duration_ms: f64,
    pub edge_seek_mode: u8,
    pub imported_xml_path: Option<PathBuf>,
    pub imported_params: Vec<(String, String, String)>,
}

impl WizardDialog {
    pub fn new(kind: WizardKind) -> Self {
        let procedure = kind.build_procedure();
        let n = procedure.steps.len();
        Self {
            kind,
            step_index: 0,
            open: false,
            procedure,
            prerequisites_checked: vec![false; n],
            last_action_log: String::new(),
            pulse_power_pct: 10.0,
            pulse_duration_ms: 50.0,
            edge_seek_mode: 2,
            imported_xml_path: None,
            imported_params: Vec::new(),
        }
    }

    pub fn reset_procedure(&mut self) {
        self.procedure = self.kind.build_procedure();
        let _ = self.procedure.start();
        self.step_index = 0;
        self.prerequisites_checked = vec![false; self.procedure.steps.len()];
        self.last_action_log.clear();
    }

    pub fn rebuild_for_machine(
        &mut self,
        profile: &rslaser_hal::MachineProfile,
        caps: &rslaser_hal::MachineCapabilities,
    ) {
        self.procedure = match self.kind {
            WizardKind::Commissioning => commissioning_procedure_for(profile, caps),
            WizardKind::LaserTest => laser_test_procedure_for(profile, caps),
            WizardKind::SettingsImport => settings_import_procedure_for(profile),
            other => other.build_procedure(),
        };
        let _ = self.procedure.start();
        self.step_index = 0;
        self.prerequisites_checked = vec![false; self.procedure.steps.len()];
        self.last_action_log.clear();
    }

    /// Load a CypCut / vendor XML parameter file into `imported_params` for preview and apply.
    pub fn load_xml_file(&mut self, path: &Path) -> Result<usize, String> {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let xml = XmlParamFile::from_bytes(&bytes).map_err(|e| e.to_string())?;
        let mut items = Vec::with_capacity(xml.values.len());
        for ((cat, key), val) in &xml.values {
            items.push((cat.clone(), key.clone(), val.clone()));
        }
        let count = items.len();
        self.imported_xml_path = Some(path.to_path_buf());
        self.imported_params = items;
        self.last_action_log = format!(
            "Loaded {count} parameter(s) from {}",
            path.file_name().and_then(|s| s.to_str()).unwrap_or("XML")
        );
        if self.step_index == 0 && self.procedure.steps.len() > 1 {
            self.step_index = 1;
            self.procedure.current_index = 1;
        }
        Ok(count)
    }

    /// Backwards-compatible wrapper returning `true` if the user clicked the red **Abort** button
    /// (MUST trigger `safe_halt`).
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        simulator_mode: bool,
        curve_plot: &CurvePlot,
        outline_view: &mut OutlineView,
    ) -> bool {
        matches!(
            self.show_interactive(ctx, simulator_mode, curve_plot, outline_view),
            WizardAction::AbortSafeHalt(_)
        )
    }

    /// Full interactive procedure wizard modal emitting real [`WizardAction`] commands.
    pub fn show_interactive(
        &mut self,
        ctx: &egui::Context,
        simulator_mode: bool,
        curve_plot: &CurvePlot,
        outline_view: &mut OutlineView,
    ) -> WizardAction {
        self.show_for_machine(
            ctx,
            simulator_mode,
            &WizardMachineContext::default(),
            curve_plot,
            outline_view,
        )
    }

    /// Capability-aware procedure wizard modal displaying the active target machine banner
    /// and adapting controls/warnings to `machine`.
    pub fn show_for_machine(
        &mut self,
        ctx: &egui::Context,
        simulator_mode: bool,
        machine: &WizardMachineContext,
        curve_plot: &CurvePlot,
        outline_view: &mut OutlineView,
    ) -> WizardAction {
        if !self.open {
            return WizardAction::None;
        }
        let mut action = WizardAction::None;
        let total_steps = self.procedure.steps.len().max(1);
        if self.step_index >= total_steps {
            self.step_index = total_steps.saturating_sub(1);
        }
        self.procedure.current_index = self.step_index;
        if self.prerequisites_checked.len() < total_steps {
            self.prerequisites_checked.resize(total_steps, false);
        }

        let cur_step = self.procedure.steps[self.step_index].clone();
        let step_num = self.step_index + 1;
        let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ctx));

        let unsupported_reason: Option<&'static str> = match self.kind {
            WizardKind::FollowerCal if !machine.supports_height_follower => {
                Some("Requires Capacitive Height Follower (ZF)")
            }
            WizardKind::EdgeSeek if !machine.supports_edge_seek => {
                Some("Requires Capacitive Sheet Edge-Seek Probe")
            }
            WizardKind::FocusHome if !machine.supports_autofocus => {
                Some("Requires Motorized Autofocus (AF)")
            }
            _ => None,
        };
        let cap_supported = unsupported_reason.is_none();

        let (def_sz, max_sz) = modal_bounds(ctx, vec2(620.0, 500.0));
        egui::Window::new(format!("Wizard — {}", self.kind.title()))
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_size(def_sz)
            .max_size(max_sz)
            .show(ctx, |ui| {
                // Crisp Target Machine Banner at the top of EVERY wizard window
                egui::Frame::new()
                    .fill(tokens.alt_base)
                    .stroke(egui::Stroke::new(1.0, tokens.control_border))
                    .corner_radius(egui::CornerRadius::same(4))
                    .inner_margin(egui::Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.set_min_width((ui.available_width() - 4.0).max(200.0));
                        ui.label(
                            RichText::new(format!(
                                "Target Machine: {} ({} · {} {:.0} W · {:.0}×{:.0} mm)",
                                machine.profile_name,
                                machine.driver_badge,
                                machine.laser_label,
                                machine.rated_power_w,
                                machine.work_area_mm[0],
                                machine.work_area_mm[1]
                            ))
                            .small()
                            .strong(),
                        );
                    });
                ui.add_space(4.0);

                if let Some(reason) = unsupported_reason {
                    egui::Frame::new()
                        .fill(tokens.warning_fill)
                        .stroke(egui::Stroke::new(1.0, tokens.warning))
                        .corner_radius(egui::CornerRadius::same(4))
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_min_width((ui.available_width() - 4.0).max(200.0));
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "Unavailable on {}: {reason}.",
                                        machine.profile_name
                                    ))
                                    .strong()
                                    .color(tokens.on_warning),
                                );
                                if ui.button("Configure Machine...").clicked() {
                                    action = WizardAction::OpenMachineConfig;
                                    self.open = false;
                                }
                            });
                        });
                    ui.add_space(4.0);
                }

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "Step {step_num} of {total_steps}: {}",
                            cur_step.title
                        ))
                        .strong(),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let rig = if simulator_mode {
                            "Simulator dry-run rig"
                        } else {
                            "Live hardware"
                        };
                        ui.label(RichText::new(rig).small().weak());
                    });
                });
                ui.add(
                    egui::ProgressBar::new(step_num as f32 / total_steps as f32).show_percentage(),
                );
                ui.label(&cur_step.text);
                ui.separator();

                // Prerequisites checklist for current step
                let checked = &mut self.prerequisites_checked[self.step_index];
                ui.add_enabled(
                    cap_supported,
                    egui::Checkbox::new(
                        checked,
                        format!("Prerequisite verified: {}", cur_step.title),
                    ),
                );
                ui.add_space(6.0);

                match self.kind {
                    WizardKind::FollowerCal => {
                        curve_plot.show(ui);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(
                                    cap_supported,
                                    egui::Button::new("Run step (sweep Zf)"),
                                )
                                .on_disabled_hover_text(
                                    unsupported_reason.unwrap_or("Unavailable"),
                                )
                                .clicked()
                            {
                                self.last_action_log =
                                    "Executed capacitive touch-off sweep.".to_string();
                                action = WizardAction::ProbeEdge {
                                    axis: "Z".to_string(),
                                    step_mm: 5.0,
                                };
                            }
                            if ui
                                .add_enabled(
                                    cap_supported,
                                    egui::Button::new("Confirm calibration"),
                                )
                                .on_disabled_hover_text(
                                    unsupported_reason.unwrap_or("Unavailable"),
                                )
                                .clicked()
                            {
                                self.prerequisites_checked[self.step_index] = true;
                                self.last_action_log = "Calibration curve confirmed.".to_string();
                            }
                        });
                    }
                    WizardKind::EdgeSeek => {
                        ui.horizontal_wrapped(|ui| {
                            for (i, lbl) in ["2-point", "3-point", "4-point", "Corner"]
                                .iter()
                                .enumerate()
                            {
                                ui.add_enabled(
                                    cap_supported,
                                    egui::Button::selectable(self.edge_seek_mode == i as u8, *lbl),
                                )
                                .clicked()
                                .then(|| self.edge_seek_mode = i as u8);
                            }
                        });
                        outline_view.show(ui);
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add_enabled(cap_supported, egui::Button::new("Probe X edge"))
                                .on_disabled_hover_text(
                                    unsupported_reason.unwrap_or("Unavailable"),
                                )
                                .clicked()
                            {
                                self.last_action_log = "Probed sheet X edge.".to_string();
                                action = WizardAction::ProbeEdge {
                                    axis: "X".to_string(),
                                    step_mm: 10.0,
                                };
                            }
                            if ui
                                .add_enabled(cap_supported, egui::Button::new("Probe Y edge"))
                                .on_disabled_hover_text(
                                    unsupported_reason.unwrap_or("Unavailable"),
                                )
                                .clicked()
                            {
                                self.last_action_log = "Probed sheet Y edge.".to_string();
                                action = WizardAction::ProbeEdge {
                                    axis: "Y".to_string(),
                                    step_mm: 10.0,
                                };
                            }
                            if ui
                                .add_enabled(cap_supported, egui::Button::new("Confirm offset"))
                                .on_disabled_hover_text(
                                    unsupported_reason.unwrap_or("Unavailable"),
                                )
                                .clicked()
                            {
                                self.prerequisites_checked[self.step_index] = true;
                                self.last_action_log = "Sheet origin offset confirmed.".to_string();
                            }
                        });
                    }
                    WizardKind::Commissioning => {
                        ui.label(
                            "Verify E-stop circuit, axis polarity, soft limits, and homing sensors.",
                        );
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add_enabled(
                                    machine.supports_homing,
                                    egui::Button::new("Execute Step: Home All"),
                                )
                                .on_disabled_hover_text(
                                    "Active machine kinematics do not use homing switches",
                                )
                                .clicked()
                            {
                                self.last_action_log = "Requested Home All.".to_string();
                                action = WizardAction::HomeAll;
                            }
                            if ui.button("Run Test Frame").clicked() {
                                self.last_action_log = "Requested framing check.".to_string();
                                action = WizardAction::Frame;
                            }
                            if ui.button("Confirm interlock").clicked() {
                                self.prerequisites_checked[self.step_index] = true;
                                self.last_action_log = "Interlock check confirmed.".to_string();
                            }
                        });
                    }
                    WizardKind::FocusHome => {
                        ui.label("Drive autofocus lens to upper reference switch and verify zero.");
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add_enabled(
                                    cap_supported,
                                    egui::Button::new("Execute Step: Home Focus"),
                                )
                                .on_disabled_hover_text(
                                    unsupported_reason.unwrap_or("Unavailable"),
                                )
                                .clicked()
                            {
                                self.last_action_log = "Focus homing initiated.".to_string();
                                action = WizardAction::HomeAxis("Z".to_string());
                            }
                            if ui
                                .add_enabled(
                                    cap_supported,
                                    egui::Button::new("Confirm zero offset"),
                                )
                                .on_disabled_hover_text(
                                    unsupported_reason.unwrap_or("Unavailable"),
                                )
                                .clicked()
                            {
                                self.prerequisites_checked[self.step_index] = true;
                                self.last_action_log = "Focus zero confirmed.".to_string();
                            }
                        });
                    }
                    WizardKind::LaserTest => {
                        ui.label(
                            "Ensure laser safety glasses are worn and enclosure interlocks are closed.",
                        );
                        let est_watts = machine.rated_power_w * (self.pulse_power_pct / 100.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Power:");
                            let pwr_r = ui.add(
                                egui::DragValue::new(&mut self.pulse_power_pct)
                                    .range(1.0..=100.0)
                                    .suffix(" %"),
                            );
                            pwr_r.widget_info(|| {
                                WidgetInfo::labeled(Role::SpinButton, true, "Laser test power (%)")
                            });
                            ui.label(
                                RichText::new(format!("(~{est_watts:.1} W)"))
                                    .small()
                                    .monospace()
                                    .weak(),
                            );
                            ui.label("Duration:");
                            let dur_r = ui.add(
                                egui::DragValue::new(&mut self.pulse_duration_ms)
                                    .range(5.0..=500.0)
                                    .suffix(" ms"),
                            );
                            dur_r.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::SpinButton,
                                    true,
                                    "Laser test duration (ms)",
                                )
                            });
                        });
                        ui.horizontal_wrapped(|ui| {
                            if ui.button("Run Test Pulse").clicked() {
                                self.last_action_log = format!(
                                    "Test pulse: {:.1}% (~{est_watts:.1} W) for {:.0} ms",
                                    self.pulse_power_pct, self.pulse_duration_ms
                                );
                                action = WizardAction::LaserTestPulse {
                                    duration_s: self.pulse_duration_ms / 1000.0,
                                    power_pct: self.pulse_power_pct,
                                };
                            }
                            if ui.button("Confirm beam centered").clicked() {
                                self.prerequisites_checked[self.step_index] = true;
                                self.last_action_log = "Beam centering confirmed.".to_string();
                            }
                        });
                    }
                    WizardKind::SettingsImport => {
                        ui.label(
                            "Maps vendor HardPara.xml / SoftPara.xml / ManuPara.xml files into typed config.",
                        );
                        ui.horizontal(|ui| {
                            if ui.button("Browse XML...").clicked() {
                                action = WizardAction::RequestBrowseXml;
                            }
                            if let Some(ref p) = self.imported_xml_path {
                                ui.label(
                                    RichText::new(
                                        p.file_name()
                                            .and_then(|s| s.to_str())
                                            .unwrap_or("loaded.xml"),
                                    )
                                    .monospace()
                                    .small(),
                                );
                            }
                        });
                        if !self.imported_params.is_empty() {
                            ui.label(
                                RichText::new(format!(
                                    "Preview: {} parameter(s)",
                                    self.imported_params.len()
                                ))
                                .small()
                                .strong(),
                            );
                            egui::ScrollArea::vertical()
                                .max_height(150.0)
                                .show(ui, |ui| {
                                    egui::Grid::new("wiz_xml_import_preview")
                                        .num_columns(3)
                                        .striped(true)
                                        .show(ui, |ui| {
                                            ui.strong("Category");
                                            ui.strong("Key");
                                            ui.strong("Value");
                                            ui.end_row();
                                            for (cat, k, v) in self.imported_params.iter().take(120)
                                            {
                                                ui.label(RichText::new(cat).small());
                                                ui.label(RichText::new(k).monospace().small());
                                                ui.label(RichText::new(v).monospace().small());
                                                ui.end_row();
                                            }
                                        });
                                });
                            if ui.button("Apply Imported Parameters").clicked() {
                                action = WizardAction::ApplyImportedParams(
                                    self.imported_params.clone(),
                                );
                                self.last_action_log = "Applied imported XML parameters.".to_string();
                            }
                        }
                    }
                }

                if !self.last_action_log.is_empty() {
                    ui.add_space(4.0);
                    ui.label(RichText::new(&self.last_action_log).small().weak());
                }

                ui.add_space(10.0);
                ui.separator();
                ui.horizontal(|ui| {
                    let abort_btn = egui::Button::new(
                        RichText::new("Abort").strong().color(Color32::WHITE),
                    )
                    .fill(STOP_RED_FILL)
                    .min_size(vec2(88.0, MODAL_BTN_HEIGHT));
                    let resp = ui.add(abort_btn);
                    resp.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Abort wizard and safe halt")
                    });
                    if resp.clicked() {
                        action = WizardAction::AbortSafeHalt(format!(
                            "WizardAborted:{}",
                            self.kind.title()
                        ));
                        self.open = false;
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let is_last = self.step_index + 1 >= total_steps;
                        if ui
                            .add(
                                egui::Button::new(if is_last { "Finish" } else { "Next ->" })
                                    .min_size(vec2(80.0, MODAL_BTN_HEIGHT)),
                            )
                            .clicked()
                        {
                            if is_last {
                                self.open = false;
                                if matches!(action, WizardAction::None) {
                                    action = WizardAction::Finished;
                                }
                            } else {
                                self.step_index += 1;
                            }
                        }
                        if ui
                            .add_enabled(
                                self.step_index > 0,
                                egui::Button::new("<- Back")
                                    .min_size(vec2(76.0, MODAL_BTN_HEIGHT)),
                            )
                            .on_disabled_hover_text("Already on the first step")
                            .clicked()
                        {
                            self.step_index -= 1;
                        }
                    });
                });
            });

        action
    }
}

/// Standalone CypCut XML settings import dialog (`machine.import_install`).
#[derive(Debug, Clone, Default)]
pub struct SettingsImportDialog {
    pub open: bool,
    pub xml_path: Option<PathBuf>,
    pub parsed_entries: Vec<(String, String, String)>,
    pub status_msg: String,
}

impl SettingsImportDialog {
    pub fn load_xml(&mut self, path: &Path) -> Result<usize, String> {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let xml = XmlParamFile::from_bytes(&bytes).map_err(|e| e.to_string())?;
        self.parsed_entries = xml
            .values
            .iter()
            .map(|((c, k), v)| (c.clone(), k.clone(), v.clone()))
            .collect();
        self.xml_path = Some(path.to_path_buf());
        self.status_msg = format!("Parsed {} parameter(s).", self.parsed_entries.len());
        Ok(self.parsed_entries.len())
    }

    pub fn show(&mut self, ctx: &egui::Context) -> WizardAction {
        if !self.open {
            return WizardAction::None;
        }
        let mut action = WizardAction::None;
        let (def_sz, max_sz) = modal_bounds(ctx, vec2(560.0, 380.0));
        egui::Window::new("Import Machine Settings (CypCut XML)")
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_size(def_sz)
            .max_size(max_sz)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("Browse XML...").clicked() {
                        action = WizardAction::RequestBrowseXml;
                    }
                    if let Some(ref p) = self.xml_path {
                        ui.label(
                            RichText::new(p.file_name().and_then(|s| s.to_str()).unwrap_or("xml"))
                                .monospace(),
                        );
                    }
                });
                if !self.status_msg.is_empty() {
                    ui.label(RichText::new(&self.status_msg).small().weak());
                }
                ui.separator();
                egui::ScrollArea::vertical()
                    .max_height((ui.available_height() - 48.0).clamp(140.0, 340.0))
                    .show(ui, |ui| {
                        egui::Grid::new("settings_import_grid")
                            .num_columns(3)
                            .striped(true)
                            .show(ui, |ui| {
                                ui.strong("Category");
                                ui.strong("Key");
                                ui.strong("Value");
                                ui.end_row();
                                for (c, k, v) in self.parsed_entries.iter().take(200) {
                                    ui.label(c);
                                    ui.label(RichText::new(k).monospace().small());
                                    ui.label(RichText::new(v).monospace().small());
                                    ui.end_row();
                                }
                            });
                    });
                ui.separator();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            !self.parsed_entries.is_empty(),
                            egui::Button::new("Apply Imported Settings")
                                .min_size(vec2(140.0, MODAL_BTN_HEIGHT)),
                        )
                        .on_disabled_hover_text("Browse and load a CypCut XML file first")
                        .clicked()
                    {
                        action = WizardAction::ApplyImportedParams(self.parsed_entries.clone());
                        self.open = false;
                    }
                    if ui
                        .add(egui::Button::new("Close").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        self.open = false;
                    }
                });
            });
        action
    }
}

// =============================================================================
// Editable & config.toml-persisted SettingsDialog (13 pages / 1,219 schema entries)
// =============================================================================

#[derive(Debug, Clone)]
pub struct SettingsDialog {
    pub open: bool,
    pub active_page: usize,
    pub search: String,
    pub draft: AppSettings,
    pub machine_profiles: Vec<rslaser_hal::MachineProfile>,
    pub engineer_pin_draft: String,
    pub service_pin_draft: String,
    pub pins_dirty: bool,
    pub status_msg: String,
    pub extra_values: BTreeMap<String, Value>,
    pub show_registry_entries: bool,
    pub pending_command: Option<String>,
}

impl Default for SettingsDialog {
    fn default() -> Self {
        Self {
            open: false,
            active_page: 0,
            search: String::new(),
            draft: AppSettings::default(),
            machine_profiles: default_machine_profiles(),
            engineer_pin_draft: String::new(),
            service_pin_draft: String::new(),
            pins_dirty: false,
            status_msg: String::new(),
            extra_values: BTreeMap::new(),
            show_registry_entries: false,
            pending_command: None,
        }
    }
}

impl SettingsDialog {
    pub fn set_machine_profiles(&mut self, profiles: &[rslaser_hal::MachineProfile]) {
        if !profiles.is_empty() {
            self.machine_profiles = profiles.to_vec();
        }
    }

    pub fn selected_machine_profile(&self) -> rslaser_hal::MachineProfile {
        self.machine_profiles
            .iter()
            .find(|p| p.id == self.draft.machine.active_profile_id)
            .cloned()
            .or_else(|| self.machine_profiles.first().cloned())
            .unwrap_or_else(|| {
                rslaser_hal::MachineProfile::fscut_default(
                    "fscut-main",
                    "Fiber Laser (FSCUT)",
                    "10.1.1.168",
                    502,
                )
            })
    }

    pub fn load_from(&mut self, settings: &AppSettings) {
        self.draft = settings.clone();
        self.extra_values = settings
            .extra
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        self.engineer_pin_draft.clear();
        self.service_pin_draft.clear();
        self.pins_dirty = false;
        self.status_msg.clear();
        self.pending_command = None;
    }

    pub fn sync_extra_to_draft(&mut self) {
        self.draft.extra.clear();
        for (k, v) in &self.extra_values {
            if !v.is_null() {
                self.draft.extra.insert(k.clone(), v.clone());
            }
        }
    }

    fn extra_bool(&self, key: &str, default: bool) -> bool {
        self.extra_values
            .get(key)
            .and_then(Value::as_bool)
            .unwrap_or(default)
    }

    fn set_extra_bool(&mut self, key: &str, val: bool) {
        self.extra_values.insert(key.to_string(), Value::Bool(val));
    }

    fn extra_f64(&self, key: &str, default: f64) -> f64 {
        self.extra_values
            .get(key)
            .and_then(Value::as_f64)
            .unwrap_or(default)
    }

    fn set_extra_f64(&mut self, key: &str, val: f64) {
        self.extra_values.insert(key.to_string(), json!(val));
    }

    fn extra_str(&self, key: &str, default: &str) -> String {
        self.extra_values
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or(default)
            .to_string()
    }

    fn set_extra_str(&mut self, key: &str, val: impl Into<String>) {
        self.extra_values
            .insert(key.to_string(), Value::String(val.into()));
    }

    pub fn apply_pins_to(&mut self, user_modes: &mut UserModeService) {
        if !self.pins_dirty {
            return;
        }
        if !self.engineer_pin_draft.is_empty() {
            user_modes.set_pin(UserMode::Engineer, &self.engineer_pin_draft);
            self.draft.users.engineer_pin_hash = user_modes.engineer_pin_hash().to_string();
        }
        if !self.service_pin_draft.is_empty() {
            user_modes.set_pin(UserMode::Service, &self.service_pin_draft);
            self.draft.users.service_pin_hash = user_modes.service_pin_hash().to_string();
        }
        self.pins_dirty = false;
        self.engineer_pin_draft.clear();
        self.service_pin_draft.clear();
    }

    /// Backwards-compatible signature calling the editable 13-page dialog.
    pub fn show(&mut self, ctx: &egui::Context, mode: UserMode) -> Option<bool> {
        let mut dummy_modes = UserModeService::default();
        self.show_editable(ctx, mode, &mut dummy_modes)
    }

    fn render_typed_page_controls(&mut self, ui: &mut egui::Ui, mode: UserMode, editable: bool) {
        let is_inch = self.draft.units.length.eq_ignore_ascii_case("in");
        let len_unit = if is_inch { "in" } else { "mm" };
        let len_scale = if is_inch { 1.0 / 25.4 } else { 1.0 };

        match self.active_page {
            // 0: General
            0 => {
                egui::Grid::new("settings_general_typed")
                    .num_columns(2)
                    .spacing(vec2(12.0, 6.0))
                    .show(ui, |ui| {
                        ui.label("Language:");
                        let lang_cb = egui::ComboBox::from_id_salt("settings_lang_combo")
                            .selected_text(&self.draft.shell.language)
                            .show_ui(ui, |ui| {
                                for lang in [
                                    "en", "de", "fr", "es", "it", "pt", "zh", "ja", "ko", "ar",
                                    "he",
                                ] {
                                    ui.selectable_value(
                                        &mut self.draft.shell.language,
                                        lang.to_string(),
                                        lang,
                                    );
                                }
                            });
                        lang_cb.response.widget_info({
                            let lbl = format!("Settings language ({})", self.draft.shell.language);
                            move || WidgetInfo::labeled(Role::ComboBox, true, lbl.clone())
                        });
                        ui.end_row();

                        ui.label("Autosave interval (s):");
                        let r = ui.add_enabled(
                            editable,
                            egui::DragValue::new(&mut self.draft.editor.autosave_secs)
                                .range(10..=3600),
                        );
                        r.widget_info(|| {
                            WidgetInfo::labeled(Role::SpinButton, editable, "Autosave interval (s)")
                        });
                        ui.end_row();

                        ui.label("Grid spacing (mm):");
                        let r = ui.add_enabled(
                            editable,
                            egui::DragValue::new(&mut self.draft.editor.grid_mm)
                                .range(0.5..=500.0)
                                .suffix(" mm"),
                        );
                        r.widget_info(|| {
                            WidgetInfo::labeled(Role::SpinButton, editable, "Grid spacing (mm)")
                        });
                        ui.end_row();

                        ui.label("Snap radius (px):");
                        let r = ui.add_enabled(
                            editable,
                            egui::DragValue::new(&mut self.draft.editor.snap_px)
                                .range(1.0..=64.0)
                                .suffix(" px"),
                        );
                        r.widget_info(|| {
                            WidgetInfo::labeled(Role::SpinButton, editable, "Snap radius (px)")
                        });
                        ui.end_row();

                        ui.label("Nudge step (mm):");
                        let r = ui.add_enabled(
                            editable,
                            egui::DragValue::new(&mut self.draft.editor.nudge_mm)
                                .range(0.01..=100.0)
                                .suffix(" mm"),
                        );
                        r.widget_info(|| {
                            WidgetInfo::labeled(Role::SpinButton, editable, "Nudge step (mm)")
                        });
                        ui.end_row();
                    });

                let mut reopen = self.extra_bool("app.reopen_last", false);
                if ui
                    .add_enabled(
                        editable,
                        egui::Checkbox::new(&mut reopen, "Reopen last file on startup"),
                    )
                    .changed()
                {
                    self.set_extra_bool("app.reopen_last", reopen);
                }

                ui.add_space(6.0);
                ui.strong("Users / PIN Management");
                let can_pin = mode == UserMode::Service;
                if !can_pin {
                    ui.label(
                        RichText::new("Unlock Service mode to change PINs.")
                            .small()
                            .weak(),
                    );
                }
                egui::Grid::new("settings_pins_grid")
                    .num_columns(2)
                    .spacing(vec2(12.0, 6.0))
                    .show(ui, |ui| {
                        ui.label("Engineer PIN:");
                        let eng_pin_r = ui.add_enabled(
                            can_pin,
                            egui::TextEdit::singleline(&mut self.engineer_pin_draft)
                                .password(true)
                                .hint_text("Leave empty to keep"),
                        );
                        eng_pin_r.widget_info(|| {
                            WidgetInfo::labeled(Role::TextInput, can_pin, "Engineer PIN")
                        });
                        if eng_pin_r.changed() {
                            self.pins_dirty = true;
                        }
                        ui.end_row();

                        ui.label("Service PIN:");
                        let svc_pin_r = ui.add_enabled(
                            can_pin,
                            egui::TextEdit::singleline(&mut self.service_pin_draft)
                                .password(true)
                                .hint_text("Leave empty to keep"),
                        );
                        svc_pin_r.widget_info(|| {
                            WidgetInfo::labeled(Role::TextInput, can_pin, "Service PIN")
                        });
                        if svc_pin_r.changed() {
                            self.pins_dirty = true;
                        }
                        ui.end_row();
                    });
                ui.separator();
            }
            // 1: Units
            1 => {
                ui.horizontal_wrapped(|ui| {
                    ui.strong("Preset:");
                    if ui.button("Metric").clicked() {
                        self.draft.units.length = "mm".to_string();
                        self.draft.units.speed = "mm/s".to_string();
                        self.draft.units.pressure = "bar".to_string();
                    }
                    if ui.button("Imperial").clicked() {
                        self.draft.units.length = "in".to_string();
                        self.draft.units.speed = "in/min".to_string();
                        self.draft.units.pressure = "psi".to_string();
                    }
                });
                egui::Grid::new("settings_units_typed")
                    .num_columns(2)
                    .spacing(vec2(12.0, 6.0))
                    .show(ui, |ui| {
                        ui.label("Length:");
                        ui.horizontal(|ui| {
                            for u in ["mm", "in"] {
                                ui.selectable_value(&mut self.draft.units.length, u.to_string(), u);
                            }
                        });
                        ui.end_row();
                        ui.label("Speed:");
                        ui.horizontal(|ui| {
                            for u in ["mm/s", "mm/min", "in/min"] {
                                ui.selectable_value(&mut self.draft.units.speed, u.to_string(), u);
                            }
                        });
                        ui.end_row();
                        ui.label("Pressure:");
                        ui.horizontal(|ui| {
                            for u in ["bar", "MPa", "psi"] {
                                ui.selectable_value(
                                    &mut self.draft.units.pressure,
                                    u.to_string(),
                                    u,
                                );
                            }
                        });
                        ui.end_row();
                    });
                ui.separator();
            }
            // 2: Display
            2 => {
                egui::Grid::new("settings_display_typed")
                    .num_columns(2)
                    .spacing(vec2(12.0, 6.0))
                    .show(ui, |ui| {
                        ui.label("Theme:");
                        ui.horizontal(|ui| {
                            for (k, lbl) in [
                                ("dark", "Dark"),
                                ("light", "Light"),
                                ("high_contrast", "HighContrast"),
                                ("system", "System"),
                            ] {
                                ui.selectable_value(
                                    &mut self.draft.shell.theme,
                                    k.to_string(),
                                    lbl,
                                );
                            }
                        });
                        ui.end_row();
                    });
                ui.checkbox(
                    &mut self.draft.shell.colorblind_palette,
                    "Colorblind-safe Okabe-Ito palette",
                );
                ui.checkbox(
                    &mut self.draft.shell.classic_ribbon,
                    "Use Classic 12-tab Ribbon",
                );
                ui.add_space(4.0);
                ui.strong("Canvas Overlay Defaults");
                ui.horizontal_wrapped(|ui| {
                    for (key, def_v, lbl) in [
                        ("display.show_index", true, "Show cut order numbers"),
                        ("display.show_start", true, "Show pierce/start markers"),
                        ("display.show_direction", false, "Show cut direction arrows"),
                        ("display.show_move_path", false, "Show rapid traverse paths"),
                        ("display.show_bbox", false, "Show bounding boxes"),
                        (
                            "display.unclosed_red",
                            true,
                            "Highlight open contours in red",
                        ),
                    ] {
                        let mut b = self.extra_bool(key, def_v);
                        if ui.checkbox(&mut b, lbl).changed() {
                            self.set_extra_bool(key, b);
                        }
                    }
                });
                ui.separator();
            }
            // 3: Import / Export
            3 => {
                ui.add_enabled_ui(editable, |ui| {
                    egui::Grid::new("settings_import_typed")
                        .num_columns(2)
                        .spacing(vec2(12.0, 6.0))
                        .show(ui, |ui| {
                            ui.label("Default DXF units:");
                            let mut dxf_u = self.extra_str("import.dxf_unit", "auto");
                            let cb = egui::ComboBox::from_id_salt("settings_import_dxf_unit")
                                .selected_text(&dxf_u)
                                .show_ui(ui, |ui| {
                                    for opt in ["auto", "mm", "in", "cm", "m", "ft"] {
                                        if ui
                                            .selectable_value(&mut dxf_u, opt.to_string(), opt)
                                            .changed()
                                        {
                                            self.set_extra_str("import.dxf_unit", dxf_u.clone());
                                        }
                                    }
                                });
                            cb.response.widget_info(|| {
                                WidgetInfo::labeled(Role::ComboBox, editable, "Default DXF units")
                            });
                            ui.end_row();

                            ui.label("Close micro-gaps tolerance:");
                            let mut gap_disp = self.extra_f64("import.close_gap", 0.0) * len_scale;
                            let r = ui.add(
                                egui::DragValue::new(&mut gap_disp)
                                    .range(0.0..=(10.0 * len_scale))
                                    .speed(0.01)
                                    .suffix(format!(" {len_unit}")),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::SpinButton,
                                    editable,
                                    "Close micro-gaps tolerance",
                                )
                            });
                            if r.changed() {
                                self.set_extra_f64("import.close_gap", gap_disp / len_scale);
                            }
                            ui.end_row();

                            ui.label("Endpoint join tolerance:");
                            let mut join_disp =
                                self.extra_f64("import.connect_gate", 0.1) * len_scale;
                            let r = ui.add(
                                egui::DragValue::new(&mut join_disp)
                                    .range(0.0..=(10.0 * len_scale))
                                    .speed(0.01)
                                    .suffix(format!(" {len_unit}")),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::SpinButton,
                                    editable,
                                    "Endpoint join tolerance",
                                )
                            });
                            if r.changed() {
                                self.set_extra_f64("import.connect_gate", join_disp / len_scale);
                            }
                            ui.end_row();

                            ui.label("Orders part recognition:");
                            let mut recog = self.extra_str("plugin.orders.recognition", "nested");
                            let cb = egui::ComboBox::from_id_salt("settings_orders_recog")
                                .selected_text(&recog)
                                .show_ui(ui, |ui| {
                                    for opt in ["nested", "layer", "block", "file", "none"] {
                                        if ui
                                            .selectable_value(&mut recog, opt.to_string(), opt)
                                            .changed()
                                        {
                                            self.set_extra_str(
                                                "plugin.orders.recognition",
                                                recog.clone(),
                                            );
                                        }
                                    }
                                });
                            cb.response.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::ComboBox,
                                    editable,
                                    "Orders part recognition",
                                )
                            });
                            ui.end_row();
                        });

                    ui.horizontal_wrapped(|ui| {
                        for (key, def_v, lbl) in [
                            ("import.cleanup_on_open", false, "Auto-cleanup on open"),
                            ("import.remove_small", true, "Remove tiny segments"),
                            ("import.remove_overlap", true, "Remove overlapping lines"),
                            ("import.smooth", false, "Smooth imported polylines"),
                        ] {
                            let mut b = self.extra_bool(key, def_v);
                            if ui.checkbox(&mut b, lbl).changed() {
                                self.set_extra_bool(key, b);
                            }
                        }
                    });
                });
                ui.separator();
            }
            // 4: Design & CAM defaults
            4 => {
                ui.add_enabled_ui(editable, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for (key, def_v, lbl) in [
                            (
                                "cam.preflight_lead_check",
                                true,
                                "Preflight lead-in collision check",
                            ),
                            (
                                "cam.preflight_tip_check",
                                false,
                                "Preflight tipping risk check",
                            ),
                            ("design.nudge_auto", true, "Auto-scale nudge step with zoom"),
                        ] {
                            let mut b = self.extra_bool(key, def_v);
                            if ui.checkbox(&mut b, lbl).changed() {
                                self.set_extra_bool(key, b);
                            }
                        }
                    });

                    egui::Grid::new("settings_cam_typed")
                        .num_columns(2)
                        .spacing(vec2(12.0, 6.0))
                        .show(ui, |ui| {
                            ui.label("Default lead clearance:");
                            let mut lc = self.extra_f64("cam.lead_clearance_mm", 0.5) * len_scale;
                            let r = ui.add(
                                egui::DragValue::new(&mut lc)
                                    .range(0.0..=(50.0 * len_scale))
                                    .speed(0.05)
                                    .suffix(format!(" {len_unit}")),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::SpinButton,
                                    editable,
                                    "Default lead clearance",
                                )
                            });
                            if r.changed() {
                                self.set_extra_f64("cam.lead_clearance_mm", lc / len_scale);
                            }
                            ui.end_row();

                            ui.label("Default sheet edge clearance:");
                            let mut ec = self.extra_f64("cam.edge_clearance_mm", 2.0) * len_scale;
                            let r = ui.add(
                                egui::DragValue::new(&mut ec)
                                    .range(0.0..=(100.0 * len_scale))
                                    .speed(0.1)
                                    .suffix(format!(" {len_unit}")),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::SpinButton,
                                    editable,
                                    "Default sheet edge clearance",
                                )
                            });
                            if r.changed() {
                                self.set_extra_f64("cam.edge_clearance_mm", ec / len_scale);
                            }
                            ui.end_row();
                        });

                    ui.horizontal(|ui| {
                        let mem_cnt = self.draft.editor.tool_memory.len();
                        if ui
                            .button(format!("Clear Saved CAM Tool Memory ({mem_cnt})"))
                            .clicked()
                        {
                            self.draft.editor.tool_memory.clear();
                            self.status_msg =
                                "Cleared saved CAM tool parameter memory.".to_string();
                        }
                    });
                });
                ui.separator();
            }
            // 5: Nesting
            5 => {
                ui.add_enabled_ui(editable, |ui| {
                    egui::Grid::new("settings_nest_typed")
                        .num_columns(2)
                        .spacing(vec2(12.0, 6.0))
                        .show(ui, |ui| {
                            ui.label("Default nesting engine:");
                            let mut eng = self.extra_str("nest.engine", "jagua");
                            let eng_lbl = if eng == "fft_blf" {
                                "Fast Grid (FFT BLF)"
                            } else {
                                "True-Shape (jagua-rs)"
                            };
                            let cb = egui::ComboBox::from_id_salt("settings_nest_engine")
                                .selected_text(eng_lbl)
                                .show_ui(ui, |ui| {
                                    for (v, l) in [
                                        ("jagua", "True-Shape (jagua-rs)"),
                                        ("fft_blf", "Fast Grid (FFT BLF)"),
                                    ] {
                                        if ui.selectable_value(&mut eng, v.to_string(), l).changed()
                                        {
                                            self.set_extra_str("nest.engine", eng.clone());
                                        }
                                    }
                                });
                            cb.response.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::ComboBox,
                                    editable,
                                    "Default nesting engine",
                                )
                            });
                            ui.end_row();

                            ui.label("Default part spacing:");
                            let mut sp = self.extra_f64("nest.spacing", 3.0) * len_scale;
                            let r = ui.add(
                                egui::DragValue::new(&mut sp)
                                    .range(0.0..=(200.0 * len_scale))
                                    .speed(0.1)
                                    .suffix(format!(" {len_unit}")),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::SpinButton,
                                    editable,
                                    "Default part spacing",
                                )
                            });
                            if r.changed() {
                                self.set_extra_f64("nest.spacing", sp / len_scale);
                            }
                            ui.end_row();

                            ui.label("Default sheet margin:");
                            let mut mg = self.extra_f64("nest.margin", 5.0) * len_scale;
                            let r = ui.add(
                                egui::DragValue::new(&mut mg)
                                    .range(0.0..=(200.0 * len_scale))
                                    .speed(0.1)
                                    .suffix(format!(" {len_unit}")),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::SpinButton,
                                    editable,
                                    "Default sheet margin",
                                )
                            });
                            if r.changed() {
                                self.set_extra_f64("nest.margin", mg / len_scale);
                            }
                            ui.end_row();

                            ui.label("Default stock width:");
                            let mut sw = self.extra_f64("nest.sheet_width", 3000.0) * len_scale;
                            let r = ui.add(
                                egui::DragValue::new(&mut sw)
                                    .range((50.0 * len_scale)..=(20000.0 * len_scale))
                                    .speed(1.0)
                                    .suffix(format!(" {len_unit}")),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::SpinButton,
                                    editable,
                                    "Default stock width",
                                )
                            });
                            if r.changed() {
                                self.set_extra_f64("nest.sheet_width", sw / len_scale);
                            }
                            ui.end_row();

                            ui.label("Default stock height:");
                            let mut sh = self.extra_f64("nest.sheet_height", 1500.0) * len_scale;
                            let r = ui.add(
                                egui::DragValue::new(&mut sh)
                                    .range((50.0 * len_scale)..=(20000.0 * len_scale))
                                    .speed(1.0)
                                    .suffix(format!(" {len_unit}")),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::SpinButton,
                                    editable,
                                    "Default stock height",
                                )
                            });
                            if r.changed() {
                                self.set_extra_f64("nest.sheet_height", sh / len_scale);
                            }
                            ui.end_row();
                        });

                    ui.horizontal_wrapped(|ui| {
                        for (key, def_v, lbl) in [
                            (
                                "nest.allow_part_in_part",
                                true,
                                "Allow part-in-part hole nesting",
                            ),
                            (
                                "nest.fix_lead_collisions",
                                true,
                                "Auto-fix lead-in collisions after nesting",
                            ),
                        ] {
                            let mut b = self.extra_bool(key, def_v);
                            if ui.checkbox(&mut b, lbl).changed() {
                                self.set_extra_bool(key, b);
                            }
                        }
                    });
                });
                ui.separator();
            }
            // 6: Run & Queue
            6 => {
                ui.add_enabled_ui(editable, |ui| {
                    egui::Grid::new("settings_run_typed")
                        .num_columns(2)
                        .spacing(vec2(12.0, 6.0))
                        .show(ui, |ui| {
                            ui.label("Material thickness tolerance (%):");
                            let mut tol = self.extra_f64("material.thickness_tolerance_pct", 3.0);
                            let r = ui.add(
                                egui::DragValue::new(&mut tol)
                                    .range(0.1..=50.0)
                                    .speed(0.1)
                                    .suffix(" %"),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::SpinButton,
                                    editable,
                                    "Material thickness tolerance (%)",
                                )
                            });
                            if r.changed() {
                                self.set_extra_f64("material.thickness_tolerance_pct", tol);
                            }
                            ui.end_row();

                            ui.label("Minimum remnant area (mm²):");
                            let mut min_area =
                                self.extra_f64("plugin.run.remnant_min_area", 40_000.0);
                            let r = ui.add(
                                egui::DragValue::new(&mut min_area)
                                    .range(100.0..=5_000_000.0)
                                    .speed(100.0)
                                    .suffix(" mm²"),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::SpinButton,
                                    editable,
                                    "Minimum remnant area (mm2)",
                                )
                            });
                            if r.changed() {
                                self.set_extra_f64("plugin.run.remnant_min_area", min_area);
                            }
                            ui.end_row();
                        });

                    ui.horizontal_wrapped(|ui| {
                        for (key, def_v, lbl) in [
                            (
                                "plugin.run.remnant_auto",
                                true,
                                "Auto-capture remnants after sheet cut",
                            ),
                            (
                                "plugin.run.monitor_enabled",
                                false,
                                "Enable LAN read-only status monitor",
                            ),
                        ] {
                            let mut b = self.extra_bool(key, def_v);
                            if ui.checkbox(&mut b, lbl).changed() {
                                self.set_extra_bool(key, b);
                            }
                        }
                    });
                });
                ui.separator();
            }
            // 7: Machine connection
            7 => {
                let selected_prof = self.selected_machine_profile();
                let is_fscut_prof = selected_prof.driver_kind.eq_ignore_ascii_case("fscut");
                ui.add_enabled_ui(editable, |ui| {
                    egui::Grid::new("settings_machine_typed")
                        .num_columns(2)
                        .spacing(vec2(12.0, 6.0))
                        .show(ui, |ui| {
                            ui.label("Active machine profile:");
                            let selected_label = self
                                .machine_profiles
                                .iter()
                                .find(|p| p.id == self.draft.machine.active_profile_id)
                                .map(|p| format!("{} ({})", p.name, p.driver_badge()))
                                .unwrap_or_else(|| self.draft.machine.active_profile_id.clone());
                            let prof_cb =
                                egui::ComboBox::from_id_salt("settings_active_profile_combo")
                                    .selected_text(selected_label)
                                    .width(240.0)
                                    .show_ui(ui, |ui| {
                                        for p in &self.machine_profiles {
                                            let lbl = format!("{} ({})", p.name, p.driver_badge());
                                            ui.selectable_value(
                                                &mut self.draft.machine.active_profile_id,
                                                p.id.clone(),
                                                lbl,
                                            );
                                        }
                                    });
                            prof_cb.response.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::ComboBox,
                                    editable,
                                    "Active machine profile",
                                )
                            });
                            ui.end_row();

                            ui.label("Coordinate system:");
                            let cb = egui::ComboBox::from_id_salt("settings_machine_coords")
                                .selected_text(&self.draft.machine.coord_system)
                                .show_ui(ui, |ui| {
                                    for cs in [
                                        "floating", "manual", "tool1", "tool2", "tool3", "tool4",
                                        "tool5", "tool6",
                                    ] {
                                        ui.selectable_value(
                                            &mut self.draft.machine.coord_system,
                                            cs.to_string(),
                                            cs,
                                        );
                                    }
                                });
                            cb.response.widget_info(|| {
                                WidgetInfo::labeled(Role::ComboBox, editable, "Coordinate system")
                            });
                            ui.end_row();

                            ui.label("Bed slat pitch:");
                            let mut pitch = self.extra_f64("bed.slat_pitch", 100.0) * len_scale;
                            let r = ui.add(
                                egui::DragValue::new(&mut pitch)
                                    .range((5.0 * len_scale)..=(500.0 * len_scale))
                                    .speed(0.5)
                                    .suffix(format!(" {len_unit}")),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(Role::SpinButton, editable, "Bed slat pitch")
                            });
                            if r.changed() {
                                self.set_extra_f64("bed.slat_pitch", pitch / len_scale);
                            }
                            ui.end_row();

                            ui.label("Bed slat width:");
                            let mut sw = self.extra_f64("bed.slat_width", 3.0) * len_scale;
                            let r = ui.add(
                                egui::DragValue::new(&mut sw)
                                    .range((0.5 * len_scale)..=(50.0 * len_scale))
                                    .speed(0.1)
                                    .suffix(format!(" {len_unit}")),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(Role::SpinButton, editable, "Bed slat width")
                            });
                            if r.changed() {
                                self.set_extra_f64("bed.slat_width", sw / len_scale);
                            }
                            ui.end_row();
                        });

                    ui.add_space(6.0);
                    let updated_prof = self.selected_machine_profile();
                    let caps = updated_prof.default_capabilities();
                    let wa = updated_prof.work_area_mm;
                    let wa_txt = if is_inch {
                        format!(
                            "{:.1} × {:.1} × {:.1} in",
                            wa[0] * len_scale,
                            wa[1] * len_scale,
                            wa[2] * len_scale
                        )
                    } else {
                        format!("{:.0} × {:.0} × {:.0} mm", wa[0], wa[1], wa[2])
                    };
                    let mut cap_tags: Vec<&'static str> = Vec::new();
                    if caps.supports_homing {
                        cap_tags.push("Homing");
                    }
                    if caps.supports_height_follower {
                        cap_tags.push("ZF Follower");
                    }
                    if caps.supports_autofocus {
                        cap_tags.push("Autofocus");
                    }
                    if caps.supports_edge_seek {
                        cap_tags.push("Edge Seek");
                    }
                    if updated_prof.has_assist_gas() {
                        cap_tags.push("Assist Gas");
                    }
                    if cap_tags.is_empty() {
                        cap_tags.push("2D Scan Field");
                    }
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.strong(format!("Selected Profile — {}", updated_prof.name));
                        egui::Grid::new("settings_selected_profile_summary")
                            .num_columns(2)
                            .spacing(vec2(14.0, 3.0))
                            .show(ui, |ui| {
                                ui.label(RichText::new("Driver:").small().weak());
                                ui.label(
                                    RichText::new(format!(
                                        "{} ({})",
                                        updated_prof.driver_badge(),
                                        updated_prof.driver_kind
                                    ))
                                    .monospace()
                                    .small(),
                                );
                                ui.end_row();
                                ui.label(RichText::new("Laser:").small().weak());
                                ui.label(
                                    RichText::new(format!(
                                        "{} · {:.0} W",
                                        updated_prof.laser_source().label(),
                                        updated_prof.rated_power_w()
                                    ))
                                    .small(),
                                );
                                ui.end_row();
                                ui.label(RichText::new("Work Area:").small().weak());
                                ui.label(RichText::new(wa_txt).monospace().small());
                                ui.end_row();
                                ui.label(RichText::new("Endpoint:").small().weak());
                                ui.label(
                                    RichText::new(updated_prof.endpoint.display_uri())
                                        .monospace()
                                        .small(),
                                );
                                ui.end_row();
                                ui.label(RichText::new("Capabilities:").small().weak());
                                ui.label(RichText::new(cap_tags.join(", ")).small());
                                ui.end_row();
                            });
                    });

                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Open Machine Workspace").clicked() {
                            self.pending_command = Some("workspace.machine".to_string());
                        }
                        if ui.button("Safety I/O & Interlocks...").clicked() {
                            self.pending_command = Some("machine.safety_io".to_string());
                        }
                        if is_fscut_prof {
                            if ui.button("Import CypCut XML...").clicked() {
                                self.pending_command = Some("machine.import_install".to_string());
                            }
                        } else if ui.button("Edit Machine Parameters...").clicked() {
                            self.pending_command = Some("workspace.machine".to_string());
                        }
                    });
                });
                ui.separator();
            }
            // 8: Costing & materials
            8 => {
                egui::Grid::new("settings_cost_typed")
                    .num_columns(2)
                    .spacing(vec2(12.0, 6.0))
                    .show(ui, |ui| {
                        ui.label("Currency:");
                        let r = ui.add_enabled(
                            editable,
                            egui::TextEdit::singleline(&mut self.draft.cost.currency)
                                .desired_width(64.0),
                        );
                        r.widget_info(|| {
                            WidgetInfo::labeled(Role::TextInput, editable, "Currency")
                        });
                        ui.end_row();
                        ui.label("Machine rate (/hr):");
                        let r = ui.add_enabled(
                            editable,
                            egui::DragValue::new(&mut self.draft.cost.machine_per_hour)
                                .range(0.0..=5000.0),
                        );
                        r.widget_info(|| {
                            WidgetInfo::labeled(Role::SpinButton, editable, "Machine rate (/hr)")
                        });
                        ui.end_row();
                        ui.label("Electricity (/kWh):");
                        let r = ui.add_enabled(
                            editable,
                            egui::DragValue::new(&mut self.draft.cost.energy_per_kwh)
                                .range(0.0..=50.0)
                                .speed(0.01),
                        );
                        r.widget_info(|| {
                            WidgetInfo::labeled(Role::SpinButton, editable, "Electricity (/kWh)")
                        });
                        ui.end_row();
                        ui.label("Gas (/m³):");
                        let r = ui.add_enabled(
                            editable,
                            egui::DragValue::new(&mut self.draft.cost.gas_per_m3)
                                .range(0.0..=500.0)
                                .speed(0.1),
                        );
                        r.widget_info(|| {
                            WidgetInfo::labeled(Role::SpinButton, editable, "Gas (/m3)")
                        });
                        ui.end_row();
                        ui.label("Material (/m²):");
                        let r = ui.add_enabled(
                            editable,
                            egui::DragValue::new(&mut self.draft.cost.material_per_m2)
                                .range(0.0..=5000.0),
                        );
                        r.widget_info(|| {
                            WidgetInfo::labeled(Role::SpinButton, editable, "Material (/m2)")
                        });
                        ui.end_row();
                        ui.label("Pierce cost:");
                        let r = ui.add_enabled(
                            editable,
                            egui::DragValue::new(&mut self.draft.cost.per_pierce)
                                .range(0.0..=50.0)
                                .speed(0.005),
                        );
                        r.widget_info(|| {
                            WidgetInfo::labeled(Role::SpinButton, editable, "Pierce cost")
                        });
                        ui.end_row();
                    });
                ui.separator();
            }
            // 9: Notifications
            9 => {
                ui.add_enabled_ui(editable, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .checkbox(&mut self.draft.notify.enabled, "Enable notifications")
                            .changed()
                        {
                            self.set_extra_bool(
                                "plugin.ext_notify.enabled",
                                self.draft.notify.enabled,
                            );
                        }
                        if ui
                            .checkbox(&mut self.draft.notify.on_job_done, "Notify on job finished")
                            .changed()
                        {
                            self.set_extra_bool(
                                "plugin.ext_notify.event_job_finished",
                                self.draft.notify.on_job_done,
                            );
                        }
                        if ui
                            .checkbox(&mut self.draft.notify.on_fault, "Notify on machine fault")
                            .changed()
                        {
                            self.set_extra_bool(
                                "plugin.ext_notify.event_alarm",
                                self.draft.notify.on_fault,
                            );
                        }
                    });
                    egui::Grid::new("settings_notify_typed")
                        .num_columns(2)
                        .spacing(vec2(12.0, 6.0))
                        .show(ui, |ui| {
                            ui.label("Webhook URL:");
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut self.draft.notify.webhook_url)
                                    .hint_text("https://hooks.example.com/rslaser")
                                    .desired_width(280.0),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(Role::TextInput, editable, "Webhook URL")
                            });
                            ui.end_row();

                            ui.label("SMTP host:");
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut self.draft.notify.smtp_host)
                                    .hint_text("smtp.example.com")
                                    .desired_width(220.0),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(Role::TextInput, editable, "SMTP host")
                            });
                            ui.end_row();

                            ui.label("SMTP port:");
                            let r = ui.add(
                                egui::DragValue::new(&mut self.draft.notify.smtp_port)
                                    .range(1..=65535),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(Role::SpinButton, editable, "SMTP port")
                            });
                            ui.end_row();

                            ui.label("SMTP user:");
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut self.draft.notify.smtp_user)
                                    .desired_width(220.0),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(Role::TextInput, editable, "SMTP user")
                            });
                            ui.end_row();

                            ui.label("From email:");
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut self.draft.notify.smtp_from)
                                    .desired_width(220.0),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(Role::TextInput, editable, "From email")
                            });
                            ui.end_row();

                            ui.label("To email:");
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut self.draft.notify.smtp_to)
                                    .desired_width(220.0),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(Role::TextInput, editable, "To email")
                            });
                            ui.end_row();
                        });
                });
                ui.separator();
            }
            // 10: Automation API
            10 => {
                ui.add_enabled_ui(editable, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .checkbox(&mut self.draft.api.enabled, "Enable HTTP Automation API")
                            .changed()
                        {
                            self.set_extra_bool(
                                "plugin.ext_automation.enabled",
                                self.draft.api.enabled,
                            );
                        }
                        ui.checkbox(&mut self.draft.api.require_token, "Require bearer token");
                    });
                    egui::Grid::new("settings_api_typed")
                        .num_columns(2)
                        .spacing(vec2(12.0, 6.0))
                        .show(ui, |ui| {
                            ui.label("Bind host:");
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut self.draft.api.bind_host)
                                    .desired_width(180.0),
                            );
                            if r.changed() {
                                self.set_extra_str(
                                    "plugin.ext_automation.host",
                                    self.draft.api.bind_host.clone(),
                                );
                            }
                            r.widget_info(|| {
                                WidgetInfo::labeled(Role::TextInput, editable, "Bind host")
                            });
                            ui.end_row();

                            ui.label("API port:");
                            let r = ui.add(
                                egui::DragValue::new(&mut self.draft.api.port).range(1024..=65535),
                            );
                            if r.changed() {
                                self.extra_values.insert(
                                    "plugin.ext_automation.port".to_string(),
                                    json!(self.draft.api.port as i64),
                                );
                            }
                            r.widget_info(|| {
                                WidgetInfo::labeled(Role::SpinButton, editable, "API port")
                            });
                            ui.end_row();

                            ui.label("LAN monitor port:");
                            let r = ui.add(
                                egui::DragValue::new(&mut self.draft.api.monitor_port)
                                    .range(1024..=65535),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(Role::SpinButton, editable, "LAN monitor port")
                            });
                            ui.end_row();
                        });
                });
                ui.separator();
            }
            // 11: Plugins
            11 => {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Open Plugin Manager...").clicked() {
                        self.pending_command = Some("app.plugin_manager".to_string());
                    }
                    ui.label(
                        RichText::new(
                            "Install, verify, enable, or disable decoupled .rsplugin add-ons (Onshape, Gamepad, custom).",
                        )
                        .small()
                        .weak(),
                    );
                });
                ui.add_enabled_ui(editable, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for (key, def_v, lbl) in [
                            (
                                "plugin.ext_diag.update_check",
                                false,
                                "Check for add-on updates on startup",
                            ),
                            (
                                "plugin.ext_options.dxf_modern",
                                false,
                                "Use modern DXF R2010 export",
                            ),
                        ] {
                            let mut b = self.extra_bool(key, def_v);
                            if ui.checkbox(&mut b, lbl).changed() {
                                self.set_extra_bool(key, b);
                            }
                        }
                    });
                });
                ui.separator();
            }
            // 12: Advanced
            12 => {
                ui.add_enabled_ui(editable, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let mut kerf_clip =
                            self.extra_bool("plugin.ext_options.kerf_clipper", false);
                        if ui
                            .checkbox(&mut kerf_clip, "Use polygon-offset kerf solver")
                            .changed()
                        {
                            self.set_extra_bool("plugin.ext_options.kerf_clipper", kerf_clip);
                        }

                        if !self.extra_values.is_empty()
                            && ui
                                .button(format!(
                                    "Reset All Extra Overrides ({})",
                                    self.extra_values.len()
                                ))
                                .clicked()
                        {
                            self.extra_values.clear();
                            self.status_msg = "Cleared all extra setting overrides.".to_string();
                        }
                    });
                });
                ui.separator();
            }
            _ => {}
        }
    }

    /// Full editable 13-page Settings dialog bound to [`AppSettings`] + PIN management.
    /// Returns `Some(true)` on Apply/OK (caller persists `self.draft` to `<data_dir>/config.toml`),
    /// `Some(false)` on Cancel, and `None` while still open without action.
    pub fn show_editable(
        &mut self,
        ctx: &egui::Context,
        mode: UserMode,
        user_modes: &mut UserModeService,
    ) -> Option<bool> {
        if !self.open {
            return None;
        }
        let mut closed_with_apply = None;
        let schema = commands_catalog::config_schema();
        let q = self.search.trim().to_ascii_lowercase();

        let (def_sz, max_sz) = modal_bounds(ctx, vec2(860.0, 600.0));
        egui::Window::new("Settings / Preferences")
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_size(def_sz)
            .min_size(vec2(620.0_f32.min(max_sz.x), 420.0_f32.min(max_sz.y)))
            .max_size(max_sz)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let search_r = ui.add(
                        egui::TextEdit::singleline(&mut self.search)
                            .hint_text("Search all 1,219 settings by key, label, or section...")
                            .desired_width((ui.available_width() - 220.0).max(160.0)),
                    );
                    search_r.widget_info(|| {
                        WidgetInfo::labeled(Role::TextInput, true, "Search settings")
                    });
                    if mode == UserMode::Operator {
                        let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
                        ui.label(
                            RichText::new("Operator: read-only except General/Units/Display")
                                .small()
                                .color(tokens.warning),
                        );
                    }
                });
                ui.separator();

                let wide = ui.available_width() >= 520.0;
                if !wide {
                    let page_combo = egui::ComboBox::from_id_salt("settings_page_dropdown")
                        .selected_text(
                            SETTINGS_PAGES[self.active_page.min(SETTINGS_PAGES.len() - 1)],
                        )
                        .show_ui(ui, |ui| {
                            for (i, page) in SETTINGS_PAGES.iter().enumerate() {
                                if ui.selectable_label(self.active_page == i, *page).clicked() {
                                    self.active_page = i;
                                }
                            }
                        });
                    page_combo
                        .response
                        .widget_info(|| WidgetInfo::labeled(Role::ComboBox, true, "Settings page"));
                }

                let body_h = (ui.available_height() - 46.0).max(180.0);
                ui.allocate_ui_with_layout(
                    vec2(ui.available_width(), body_h),
                    Layout::left_to_right(Align::TOP),
                    |ui| {
                        if wide {
                            egui::ScrollArea::vertical()
                                .id_salt("settings_pages_nav_scroll")
                                .max_height(body_h)
                                .show(ui, |ui| {
                                    ui.vertical(|ui| {
                                        ui.set_width(178.0);
                                        for (i, page) in SETTINGS_PAGES.iter().enumerate() {
                                            if ui
                                                .selectable_label(self.active_page == i, *page)
                                                .clicked()
                                            {
                                                self.active_page = i;
                                            }
                                        }
                                    });
                                });
                            ui.separator();
                        }

                        egui::ScrollArea::vertical()
                            .id_salt("settings_right_pane_scroll")
                            .auto_shrink([false, false])
                            .max_height(body_h)
                            .show(ui, |ui| {
                                ui.vertical(|ui| {
                                    let page_name = SETTINGS_PAGES
                                        [self.active_page.min(SETTINGS_PAGES.len() - 1)];
                                    ui.heading(page_name);
                                    let editable =
                                        mode != UserMode::Operator || self.active_page <= 2;

                                    if q.is_empty() {
                                        self.render_typed_page_controls(ui, mode, editable);
                                    }

                                    let selected_prof = self.selected_machine_profile();
                                    let is_fscut =
                                        selected_prof.driver_kind.eq_ignore_ascii_case("fscut");

                                    // Filter schema entries for this page (or global search query)
                                    let page_candidates: Vec<_> = schema
                                        .iter()
                                        .filter(|e| is_fscut || e.source != "registry")
                                        .filter(|e| {
                                            if !q.is_empty() {
                                                let h_lbl =
                                                    commands_catalog::human_setting_label(e)
                                                        .to_ascii_lowercase();
                                                e.key.to_ascii_lowercase().contains(&q)
                                                    || h_lbl.contains(&q)
                                                    || e.section.to_ascii_lowercase().contains(&q)
                                            } else {
                                                commands_catalog::settings_page_index(
                                                    &e.section, &e.home,
                                                ) == self.active_page
                                            }
                                        })
                                        .collect();

                                    let reg_count = page_candidates
                                        .iter()
                                        .filter(|e| e.source == "registry")
                                        .count();
                                    let non_reg_count =
                                        page_candidates.len().saturating_sub(reg_count);

                                    let include_registry = is_fscut
                                        && (!q.is_empty()
                                            || non_reg_count == 0
                                            || self.show_registry_entries);

                                    let entries: Vec<_> = page_candidates
                                        .into_iter()
                                        .filter(|e| include_registry || e.source != "registry")
                                        .take(120)
                                        .collect();

                                    let matched_driver_specs: Vec<_> = if !is_fscut
                                        && (self.active_page == 12 || !q.is_empty())
                                    {
                                        driver_parameter_specs(&selected_prof)
                                            .into_iter()
                                            .filter(|s| {
                                                q.is_empty()
                                                    || s.code.to_ascii_lowercase().contains(&q)
                                                    || s.key.to_ascii_lowercase().contains(&q)
                                                    || s.label.to_ascii_lowercase().contains(&q)
                                                    || s.category.to_ascii_lowercase().contains(&q)
                                                    || s.description
                                                        .to_ascii_lowercase()
                                                        .contains(&q)
                                            })
                                            .collect()
                                    } else {
                                        Vec::new()
                                    };

                                    ui.horizontal_wrapped(|ui| {
                                        if !is_fscut && entries.is_empty() && !matched_driver_specs.is_empty() {
                                            ui.label(
                                                RichText::new(format!(
                                                    "Showing {} entries (driver controller settings for {})",
                                                    matched_driver_specs.len(),
                                                    selected_prof.name
                                                ))
                                                .small()
                                                .weak(),
                                            );
                                        } else {
                                            ui.label(
                                                RichText::new(format!(
                                                    "Showing {} entries (page total from {} schema settings)",
                                                    entries.len() + matched_driver_specs.len(),
                                                    schema.len()
                                                ))
                                                .small()
                                                .weak(),
                                            );
                                        }
                                        if is_fscut
                                            && q.is_empty()
                                            && non_reg_count > 0
                                            && reg_count > 0
                                        {
                                            ui.checkbox(
                                                &mut self.show_registry_entries,
                                                RichText::new(format!(
                                                    "Show controller registers ({reg_count})"
                                                ))
                                                .small(),
                                            );
                                        }
                                    });

                                    egui::Grid::new("settings_schema_grid")
                                        .num_columns(4)
                                        .striped(true)
                                        .spacing(vec2(10.0, 4.0))
                                        .show(ui, |ui| {
                                            for entry in entries {
                                                let human_lbl =
                                                    commands_catalog::human_setting_label(entry);
                                                ui.label(&human_lbl)
                                                    .on_hover_text(&entry.key);
                                                ui.label(
                                                    RichText::new(&entry.key)
                                                        .monospace()
                                                        .small()
                                                        .weak(),
                                                );
                                                let cur = self
                                                    .extra_values
                                                    .get(&entry.key)
                                                    .unwrap_or(&entry.default)
                                                    .clone();
                                                let mut updated: Option<Value> = None;
                                                let mut reset_key = false;
                                                let a11y_label =
                                                    format!("{human_lbl} ({})", entry.key);
                                                ui.add_enabled_ui(editable, |ui| {
                                                    if !entry.options.is_empty() {
                                                        let is_enum_idx = entry.kind == "enum"
                                                            || cur.is_i64()
                                                            || cur.is_u64();
                                                        if is_enum_idx {
                                                            let cur_idx = cur
                                                                .as_u64()
                                                                .map(|n| n as usize)
                                                                .or_else(|| {
                                                                    cur.as_str().and_then(|s| {
                                                                        entry
                                                                            .options
                                                                            .iter()
                                                                            .position(|o| o == s)
                                                                    })
                                                                })
                                                                .unwrap_or(0)
                                                                .min(entry.options.len() - 1);
                                                            let mut chosen_idx = cur_idx;
                                                            let sel_txt = commands_catalog::human_option_label(
                                                                &entry.options[cur_idx],
                                                                cur_idx,
                                                            );
                                                            let cb = egui::ComboBox::from_id_salt(
                                                                ("set_opt_enum", &entry.key),
                                                            )
                                                            .selected_text(sel_txt)
                                                            .width(150.0)
                                                            .show_ui(ui, |ui| {
                                                                for (idx, opt) in
                                                                    entry.options.iter().enumerate()
                                                                {
                                                                    let lbl = commands_catalog::human_option_label(opt, idx);
                                                                    ui.selectable_value(
                                                                        &mut chosen_idx,
                                                                        idx,
                                                                        lbl,
                                                                    );
                                                                }
                                                            });
                                                            let lbl = a11y_label.clone();
                                                            cb.response.widget_info(move || {
                                                                WidgetInfo::labeled(
                                                                    Role::ComboBox,
                                                                    editable,
                                                                    lbl.clone(),
                                                                )
                                                            });
                                                            if chosen_idx != cur_idx {
                                                                updated =
                                                                    Some(json!(chosen_idx as i64));
                                                            }
                                                        } else {
                                                            let cur_s = match &cur {
                                                                Value::String(s) => s.clone(),
                                                                Value::Null => String::new(),
                                                                other => other.to_string(),
                                                            };
                                                            let cur_idx = entry
                                                                .options
                                                                .iter()
                                                                .position(|o| o == &cur_s)
                                                                .unwrap_or(0);
                                                            let sel_txt = commands_catalog::human_option_label(&cur_s, cur_idx);
                                                            let mut chosen = cur_s.clone();
                                                            let cb = egui::ComboBox::from_id_salt(
                                                                ("set_opt_str", &entry.key),
                                                            )
                                                            .selected_text(sel_txt)
                                                            .width(150.0)
                                                            .show_ui(ui, |ui| {
                                                                for (idx, opt) in
                                                                    entry.options.iter().enumerate()
                                                                {
                                                                    let lbl = commands_catalog::human_option_label(opt, idx);
                                                                    ui.selectable_value(
                                                                        &mut chosen,
                                                                        opt.clone(),
                                                                        lbl,
                                                                    );
                                                                }
                                                            });
                                                            let lbl = a11y_label.clone();
                                                            cb.response.widget_info(move || {
                                                                WidgetInfo::labeled(
                                                                    Role::ComboBox,
                                                                    editable,
                                                                    lbl.clone(),
                                                                )
                                                            });
                                                            if chosen != cur_s {
                                                                updated =
                                                                    Some(Value::String(chosen));
                                                            }
                                                        }
                                                    } else if entry.kind == "bool"
                                                        || cur.is_boolean()
                                                    {
                                                        let mut b = cur.as_bool().unwrap_or(false);
                                                        let cb = ui.add(
                                                            egui::Checkbox::without_text(&mut b),
                                                        );
                                                        let lbl = a11y_label.clone();
                                                        cb.widget_info(move || {
                                                            WidgetInfo::labeled(
                                                                    Role::CheckBox,
                                                                    editable,
                                                                    lbl.clone(),
                                                                )
                                                        });
                                                        if cb.changed() {
                                                            updated = Some(Value::Bool(b));
                                                        }
                                                    } else if entry.kind == "int" {
                                                        let mut iv = cur.as_i64().unwrap_or(0);
                                                        let mut dv = egui::DragValue::new(&mut iv);
                                                        if let (Some(lo), Some(hi)) =
                                                            (entry.min, entry.max)
                                                            && hi > lo
                                                        {
                                                            dv = dv.range(lo as i64..=hi as i64);
                                                        }
                                                        let r = ui.add(dv);
                                                        let lbl = a11y_label.clone();
                                                        r.widget_info(move || {
                                                            WidgetInfo::labeled(
                                                                Role::SpinButton,
                                                                editable,
                                                                lbl.clone(),
                                                            )
                                                        });
                                                        if r.changed() {
                                                            updated = Some(json!(iv));
                                                        }
                                                    } else if entry.kind == "float" || cur.is_f64()
                                                    {
                                                        let mut fv = cur.as_f64().unwrap_or(0.0);
                                                        let mut dv = egui::DragValue::new(&mut fv)
                                                            .speed(0.1);
                                                        if let (Some(lo), Some(hi)) =
                                                            (entry.min, entry.max)
                                                            && hi > lo
                                                        {
                                                            dv = dv.range(lo..=hi);
                                                        }
                                                        let r = ui.add(dv);
                                                        let lbl = a11y_label.clone();
                                                        r.widget_info(move || {
                                                            WidgetInfo::labeled(
                                                                Role::SpinButton,
                                                                editable,
                                                                lbl.clone(),
                                                            )
                                                        });
                                                        if r.changed() {
                                                            updated = Some(json!(fv));
                                                        }
                                                    } else if entry.kind == "json"
                                                        || cur.is_object()
                                                        || cur.is_array()
                                                    {
                                                        let summary = match &cur {
                                                            Value::Array(a) => {
                                                                format!("{} item(s)", a.len())
                                                            }
                                                            Value::Object(m) => {
                                                                format!("{} key(s)", m.len())
                                                            }
                                                            _ => "managed".to_string(),
                                                        };
                                                        ui.label(
                                                            RichText::new(summary).small().weak(),
                                                        );
                                                    } else {
                                                        let mut txt = match &cur {
                                                            Value::String(s) => s.clone(),
                                                            Value::Null => String::new(),
                                                            other => other.to_string(),
                                                        };
                                                        let r = ui.add(
                                                            egui::TextEdit::singleline(&mut txt)
                                                                .desired_width(160.0)
                                                                .min_size(vec2(160.0, 0.0)),
                                                        );
                                                        let lbl = a11y_label.clone();
                                                        r.widget_info(move || {
                                                            WidgetInfo::labeled(
                                                                Role::TextInput,
                                                                editable,
                                                                lbl.clone(),
                                                            )
                                                        });
                                                        if r.changed() {
                                                            updated = Some(Value::String(txt));
                                                        }
                                                    }
                                                });
                                                if let Some(nv) = updated {
                                                    self.extra_values.insert(entry.key.clone(), nv);
                                                }
                                                ui.horizontal(|ui| {
                                                    if !entry.unit.is_empty() {
                                                        ui.label(
                                                            RichText::new(&entry.unit)
                                                                .small()
                                                                .weak(),
                                                        );
                                                    }
                                                    if editable
                                                        && self
                                                            .extra_values
                                                            .contains_key(&entry.key)
                                                        && ui.small_button("Reset").clicked()
                                                    {
                                                        reset_key = true;
                                                    }
                                                });
                                                if reset_key {
                                                    self.extra_values.remove(&entry.key);
                                                }
                                                ui.end_row();
                                            }
                                            for spec in &matched_driver_specs {
                                                ui.label(&spec.label)
                                                    .on_hover_text(&spec.description);
                                                ui.label(
                                                    RichText::new(&spec.code)
                                                        .monospace()
                                                        .small()
                                                        .weak(),
                                                );
                                                let fallback_val =
                                                    read_profile_driver_param(&selected_prof, spec);
                                                let mut txt = match self.extra_values.get(&spec.key)
                                                {
                                                    Some(Value::String(s)) => s.clone(),
                                                    Some(Value::Null) | None => fallback_val,
                                                    Some(other) => other.to_string(),
                                                };
                                                let mut changed = false;
                                                let a11y_lbl =
                                                    format!("{} ({})", spec.label, spec.code);
                                                ui.add_enabled_ui(editable, |ui| {
                                                    let r = ui.add(
                                                        egui::TextEdit::singleline(&mut txt)
                                                            .id(egui::Id::unique((
                                                                "settings_drv_spec",
                                                                &selected_prof.id,
                                                                &spec.key,
                                                            )))
                                                            .desired_width(160.0)
                                                            .min_size(vec2(160.0, 0.0)),
                                                    );
                                                    let lbl = a11y_lbl.clone();
                                                    r.widget_info(move || {
                                                        WidgetInfo::labeled(
                                                            Role::TextInput,
                                                            editable,
                                                            lbl.clone(),
                                                        )
                                                    });
                                                    if r.changed() {
                                                        changed = true;
                                                    }
                                                });
                                                if changed {
                                                    self.extra_values.insert(
                                                        spec.key.clone(),
                                                        Value::String(txt.clone()),
                                                    );
                                                    if let Some(mp) = self
                                                        .machine_profiles
                                                        .iter_mut()
                                                        .find(|p| p.id == selected_prof.id)
                                                    {
                                                        write_profile_driver_param(
                                                            mp, &spec.key, &txt,
                                                        );
                                                    }
                                                }
                                                let mut reset_drv = false;
                                                ui.horizontal(|ui| {
                                                    if !spec.unit.is_empty() {
                                                        ui.label(
                                                            RichText::new(&spec.unit)
                                                                .small()
                                                                .weak(),
                                                        );
                                                    }
                                                    if editable
                                                        && self
                                                            .extra_values
                                                            .contains_key(&spec.key)
                                                        && ui.small_button("Reset").clicked()
                                                    {
                                                        reset_drv = true;
                                                    }
                                                });
                                                if reset_drv {
                                                    self.extra_values.remove(&spec.key);
                                                }
                                                ui.end_row();
                                            }
                                        });
                                });
                            });
                    },
                );

                if self.pending_command.is_some() {
                    self.open = false;
                }

                if !self.status_msg.is_empty() {
                    ui.label(RichText::new(&self.status_msg).small().weak());
                }

                ui.separator();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(egui::Button::new("OK").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        self.apply_pins_to(user_modes);
                        self.sync_extra_to_draft();
                        closed_with_apply = Some(true);
                        self.open = false;
                    }
                    if ui
                        .add(egui::Button::new("Apply").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        self.apply_pins_to(user_modes);
                        self.sync_extra_to_draft();
                        self.status_msg = "Applied and queued save to config.toml.".to_string();
                        closed_with_apply = Some(true);
                    }
                    if ui
                        .add(egui::Button::new("Cancel").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        closed_with_apply = Some(false);
                        self.open = false;
                    }
                });
            });

        closed_with_apply
    }
}

// =============================================================================
// BitmapDialog (Real image -> grayscale / dither / halftone -> RasterEngravingData Part)
// =============================================================================

#[derive(Debug, Clone)]
pub enum BitmapDialogAction {
    None,
    RequestOpenImage,
    AddPart(Part),
    Close,
}

#[derive(Debug, Clone)]
pub struct BitmapDialog {
    pub open: bool,
    pub dither_mode: String,
    pub dpi: f64,
    pub image_path: Option<PathBuf>,
    pub width_mm: f64,
    pub height_mm: f64,
    pub lock_aspect: bool,
    pub aspect_ratio: f64,
    pub brightness: i32,
    pub contrast: i32,
    pub invert: bool,
    pub flip_h: bool,
    pub flip_v: bool,
    pub threshold: u8,
    pub rho: i32,
    pub max_power_pct: i32,
    pub scan_speed_mm_s: f64,
    pub source_gray: Option<GrayImage>,
    pub preview_gray: Option<GrayImage>,
    pub preview_rev: u64,
    pub status_msg: String,
}

impl Default for BitmapDialog {
    fn default() -> Self {
        Self {
            open: false,
            dither_mode: "Floyd-Steinberg".to_string(),
            dpi: 300.0,
            image_path: None,
            width_mm: 50.0,
            height_mm: 50.0,
            lock_aspect: true,
            aspect_ratio: 1.0,
            brightness: 100,
            contrast: 100,
            invert: false,
            flip_h: false,
            flip_v: false,
            threshold: 128,
            rho: 2,
            max_power_pct: 50,
            scan_speed_mm_s: 200.0,
            source_gray: None,
            preview_gray: None,
            preview_rev: 0,
            status_msg: String::new(),
        }
    }
}

impl BitmapDialog {
    pub fn load_image_from_path(&mut self, path: &Path) -> Result<(), String> {
        let rgb = image_ops::load_image(path)?;
        let gray = image_ops::to_gray_15bit(&rgb);
        let px_w = gray.width.max(1) as f64;
        let px_h = gray.height.max(1) as f64;
        self.aspect_ratio = (px_w / px_h).max(1e-4);
        let eff_dpi = self.dpi.max(72.0);
        self.width_mm = ((px_w / eff_dpi) * 25.4).max(1.0);
        self.height_mm = ((px_h / eff_dpi) * 25.4).max(1.0);
        self.source_gray = Some(gray);
        self.image_path = Some(path.to_path_buf());
        self.rebuild_preview();
        self.status_msg = format!(
            "Loaded {} ({}×{} px)",
            path.file_name().and_then(|s| s.to_str()).unwrap_or("image"),
            rgb.width,
            rgb.height
        );
        Ok(())
    }

    pub fn rebuild_preview(&mut self) {
        let Some(ref src) = self.source_gray else {
            self.preview_gray = None;
            return;
        };
        let mut g = image_ops::brightness_contrast(src, self.brightness, self.contrast);
        if self.invert {
            g = image_ops::invert(&g);
        }
        if self.flip_h {
            g = image_ops::flip_h(&g);
        }
        if self.flip_v {
            g = image_ops::flip_v(&g);
        }
        let processed = match self.dither_mode.as_str() {
            "Threshold" => image_ops::binarize(&g, self.threshold),
            "Floyd-Steinberg" | "Dither" | "Floyd-Steinberg Dither" => {
                image_ops::floyd_steinberg(&g, self.threshold as f32)
            }
            "Atkinson" => atkinson_dither(&g, self.threshold as f32),
            "Halftone" => image_ops::halftone(&g),
            _ => g, // Grayscale
        };
        self.preview_gray = Some(processed);
        self.preview_rev = self.preview_rev.wrapping_add(1);
    }

    fn raster_mode(&self) -> RasterMode {
        match self.dither_mode.as_str() {
            "Floyd-Steinberg" | "Dither" | "Floyd-Steinberg Dither" | "Atkinson" => {
                RasterMode::Dither
            }
            "Halftone" => RasterMode::Halftone,
            _ => RasterMode::None,
        }
    }

    /// Generate a real [`Part`] containing a bounding contour and [`RasterEngravingData`].
    pub fn build_raster_part(&mut self) -> Result<Part, String> {
        if self.source_gray.is_some() && self.preview_gray.is_none() {
            self.rebuild_preview();
        }
        let img = self
            .preview_gray
            .as_ref()
            .or(self.source_gray.as_ref())
            .ok_or_else(|| "Load an image before adding to drawing.".to_string())?;
        let params = RasterParams {
            mode: self.raster_mode(),
            width_mm: self.width_mm.max(1.0),
            height_mm: self.height_mm.max(1.0),
            rho: self.rho.max(1),
            power: self.max_power_pct.clamp(0, 100),
        };
        // Feed pre-dithered image as RasterMode::None so dithering isn't applied twice.
        let mut rdata_params = params;
        if self.preview_gray.is_some() {
            rdata_params.mode = RasterMode::None;
        }
        let mut rdata = raster::to_raster_engraving_data(img, &rdata_params);
        rdata
            .params
            .insert("dither_mode".to_string(), json!(self.dither_mode.as_str()));
        rdata.params.insert("dpi".to_string(), json!(self.dpi));
        rdata
            .params
            .insert("scan_speed_mm_s".to_string(), json!(self.scan_speed_mm_s));
        rdata
            .params
            .insert("max_power_pct".to_string(), json!(self.max_power_pct));

        let w = params.width_mm;
        let h = params.height_mm;
        let bbox_contour = Contour::new(
            vec![
                Segment::Line(Line::new(Point::new(0.0, 0.0), Point::new(w, 0.0))),
                Segment::Line(Line::new(Point::new(w, 0.0), Point::new(w, h))),
                Segment::Line(Line::new(Point::new(w, h), Point::new(0.0, h))),
                Segment::Line(Line::new(Point::new(0.0, h), Point::new(0.0, 0.0))),
            ],
            true,
        );
        let name = self
            .image_path
            .as_ref()
            .and_then(|p| p.file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or("Bitmap_Engrave")
            .to_string();
        let mut part = Part::new(name, vec![bbox_contour], Craft::default());
        part.raster = Some(rdata);
        part.extra.insert(
            "raster".to_string(),
            json!({
                "mode": self.dither_mode,
                "dpi": self.dpi,
                "rho": self.rho,
                "width_mm": w,
                "height_mm": h,
                "max_power_pct": self.max_power_pct,
                "scan_speed_mm_s": self.scan_speed_mm_s,
            }),
        );
        Ok(part)
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        let _ = self.show_interactive(ctx);
    }

    pub fn show_interactive(&mut self, ctx: &egui::Context) -> BitmapDialogAction {
        if !self.open {
            return BitmapDialogAction::None;
        }
        let mut action = BitmapDialogAction::None;
        let mut dirty = false;

        let (def_sz, max_sz) = modal_bounds(ctx, vec2(640.0, 520.0));
        egui::Window::new("Bitmap Engraving Settings")
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_size(def_sz)
            .min_size(vec2(520.0_f32.min(max_sz.x), 380.0_f32.min(max_sz.y)))
            .max_size(max_sz)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add(
                            egui::Button::new("Open image...")
                                .min_size(vec2(0.0, MODAL_BTN_HEIGHT)),
                        )
                        .clicked()
                    {
                        action = BitmapDialogAction::RequestOpenImage;
                    }
                    if let Some(ref p) = self.image_path {
                        ui.label(
                            RichText::new(
                                p.file_name().and_then(|s| s.to_str()).unwrap_or("image"),
                            )
                            .monospace()
                            .small(),
                        );
                    }
                });
                ui.separator();

                let body_h = (ui.available_height() - 62.0).clamp(180.0, 520.0);
                let total_w = ui.available_width().max(260.0);
                let overhead = ui.spacing().item_spacing.x * 2.0 + 10.0;
                let left_w = ((total_w - overhead) * 0.54).clamp(240.0, 340.0);
                let right_w = (total_w - overhead - left_w).max(160.0);
                ui.allocate_ui_with_layout(
                    vec2(total_w, body_h),
                    Layout::left_to_right(Align::TOP),
                    |ui| {
                        ui.allocate_ui_with_layout(
                            vec2(left_w, body_h),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_max_width(left_w);
                                egui::ScrollArea::vertical()
                                    .id_salt("bitmap_controls_scroll")
                                    .auto_shrink([false, false])
                                    .max_width(left_w)
                                    .max_height(body_h)
                                    .show(ui, |ui| {
                                        ui.set_max_width((left_w - 14.0).max(160.0));
                                        ui.label("Mode:");
                                        ui.horizontal_wrapped(|ui| {
                                            for m in [
                                                "Grayscale",
                                                "Threshold",
                                                "Floyd-Steinberg",
                                                "Atkinson",
                                                "Halftone",
                                            ] {
                                                if ui
                                                    .selectable_label(self.dither_mode == m, m)
                                                    .clicked()
                                                {
                                                    self.dither_mode = m.to_string();
                                                    dirty = true;
                                                }
                                            }
                                        });
                                        dirty |= ui
                                            .add(
                                                egui::Slider::new(&mut self.brightness, 0..=200)
                                                    .text("Brightness"),
                                            )
                                            .changed();
                                        dirty |= ui
                                            .add(
                                                egui::Slider::new(&mut self.contrast, 10..=300)
                                                    .text("Contrast"),
                                            )
                                            .changed();
                                        dirty |= ui
                                            .add(
                                                egui::Slider::new(&mut self.threshold, 1..=254)
                                                    .text("Threshold"),
                                            )
                                            .changed();
                                        ui.horizontal_wrapped(|ui| {
                                            dirty |=
                                                ui.checkbox(&mut self.invert, "Invert").changed();
                                            dirty |=
                                                ui.checkbox(&mut self.flip_h, "Flip H").changed();
                                            dirty |=
                                                ui.checkbox(&mut self.flip_v, "Flip V").changed();
                                        });
                                        ui.separator();
                                        ui.checkbox(&mut self.lock_aspect, "Lock aspect ratio");
                                        ui.horizontal_wrapped(|ui| {
                                            ui.label("Width:");
                                            let wr = ui.add(
                                                egui::DragValue::new(&mut self.width_mm)
                                                    .range(1.0..=2000.0)
                                                    .suffix(" mm"),
                                            );
                                            if wr.changed()
                                                && self.lock_aspect
                                                && self.aspect_ratio > 1e-4
                                            {
                                                self.height_mm =
                                                    (self.width_mm / self.aspect_ratio).max(1.0);
                                            }
                                            ui.label("Height:");
                                            let hr = ui.add(
                                                egui::DragValue::new(&mut self.height_mm)
                                                    .range(1.0..=2000.0)
                                                    .suffix(" mm"),
                                            );
                                            if hr.changed()
                                                && self.lock_aspect
                                                && self.aspect_ratio > 1e-4
                                            {
                                                self.width_mm =
                                                    (self.height_mm * self.aspect_ratio).max(1.0);
                                            }
                                        });
                                        ui.horizontal_wrapped(|ui| {
                                            ui.label("DPI:");
                                            let dpi_r = ui.add(
                                                egui::DragValue::new(&mut self.dpi)
                                                    .range(72.0..=1200.0)
                                                    .suffix(" DPI"),
                                            );
                                            if dpi_r.changed() {
                                                if let Some(ref src) = self.source_gray {
                                                    let eff_dpi = self.dpi.max(72.0);
                                                    self.width_mm = ((src.width.max(1) as f64
                                                        / eff_dpi)
                                                        * 25.4)
                                                        .max(1.0);
                                                    self.height_mm = ((src.height.max(1) as f64
                                                        / eff_dpi)
                                                        * 25.4)
                                                        .max(1.0);
                                                }
                                                dirty = true;
                                            }
                                            ui.label("Rho:");
                                            let rho_r = ui.add(
                                                egui::DragValue::new(&mut self.rho)
                                                    .range(1..=20)
                                                    .suffix(" l/mm"),
                                            );
                                            if rho_r.changed() {
                                                dirty = true;
                                            }
                                        });
                                        ui.horizontal_wrapped(|ui| {
                                            ui.label("Power:");
                                            ui.add(
                                                egui::DragValue::new(&mut self.max_power_pct)
                                                    .range(1..=100)
                                                    .suffix(" %"),
                                            );
                                            ui.label("Speed:");
                                            ui.add(
                                                egui::DragValue::new(&mut self.scan_speed_mm_s)
                                                    .range(10.0..=2000.0)
                                                    .suffix(" mm/s"),
                                            );
                                        });
                                    });
                            },
                        );

                        ui.separator();

                        // Live grayscale / dithered preview texture
                        ui.allocate_ui_with_layout(
                            vec2(right_w, body_h),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_max_width(right_w);
                                ui.strong("Preview");
                                if let Some(ref prev) = self.preview_gray {
                                    let tex_key = egui::Id::unique("bitmap_preview_tex_cache");
                                    let rev_key = egui::Id::unique("bitmap_preview_tex_rev");
                                    let cached_rev = ctx.data_mut(|d| {
                                        d.get_temp::<u64>(rev_key).unwrap_or(u64::MAX)
                                    });
                                    let tex = if cached_rev != self.preview_rev {
                                        let pixels: Vec<Color32> = prev
                                            .data
                                            .iter()
                                            .map(|&v| Color32::from_gray(v))
                                            .collect();
                                        let cimg =
                                            ColorImage::new([prev.width, prev.height], pixels);
                                        let handle = ctx.load_texture(
                                            "bitmap_engrave_preview",
                                            cimg,
                                            TextureOptions::NEAREST,
                                        );
                                        ctx.data_mut(|d| {
                                            d.insert_temp(tex_key, handle.clone());
                                            d.insert_temp(rev_key, self.preview_rev);
                                        });
                                        handle
                                    } else {
                                        ctx.data_mut(|d| d.get_temp::<egui::TextureHandle>(tex_key))
                                            .unwrap_or_else(|| {
                                                let pixels: Vec<Color32> = prev
                                                    .data
                                                    .iter()
                                                    .map(|&v| Color32::from_gray(v))
                                                    .collect();
                                                let cimg = ColorImage::new(
                                                    [prev.width, prev.height],
                                                    pixels,
                                                );
                                                let handle = ctx.load_texture(
                                                    "bitmap_engrave_preview",
                                                    cimg,
                                                    TextureOptions::NEAREST,
                                                );
                                                ctx.data_mut(|d| {
                                                    d.insert_temp(tex_key, handle.clone())
                                                });
                                                handle
                                            })
                                    };
                                    let max_dim = right_w.min(240.0).max(80.0);
                                    let asp =
                                        (prev.width.max(1) as f32) / (prev.height.max(1) as f32);
                                    let sz = if asp >= 1.0 {
                                        vec2(max_dim, (max_dim / asp).max(32.0))
                                    } else {
                                        vec2((max_dim * asp).max(32.0), max_dim)
                                    };
                                    ui.image((tex.id(), sz));
                                } else {
                                    ui.label(
                                        RichText::new(
                                            "No image loaded. Pick a PNG, JPG, or BMP file.",
                                        )
                                        .small()
                                        .weak(),
                                    );
                                }
                            },
                        );
                    },
                );

                if !self.status_msg.is_empty() {
                    ui.label(RichText::new(&self.status_msg).small().weak());
                }

                ui.separator();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let can_add = self.source_gray.is_some();
                    if ui
                        .add_enabled(
                            can_add,
                            egui::Button::new("Add to drawing")
                                .min_size(vec2(110.0, MODAL_BTN_HEIGHT)),
                        )
                        .on_disabled_hover_text("Load a source image first")
                        .clicked()
                    {
                        match self.build_raster_part() {
                            Ok(part) => {
                                action = BitmapDialogAction::AddPart(part);
                                self.open = false;
                            }
                            Err(e) => self.status_msg = e,
                        }
                    }
                    if ui
                        .add(egui::Button::new("Close").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        self.open = false;
                        if matches!(action, BitmapDialogAction::None) {
                            action = BitmapDialogAction::Close;
                        }
                    }
                });
            });

        if dirty {
            self.rebuild_preview();
        }
        action
    }
}

/// True Bill Atkinson error-diffusion dithering: distributes 1/8 of quantization error to
/// `(x+1,y), (x+2,y), (x-1,y+1), (x,y+1), (x+1,y+1), (x,y+2)` (discarding 2/8 for crisp contrast).
fn atkinson_dither(src: &GrayImage, threshold: f32) -> GrayImage {
    let w = src.width;
    let h = src.height;
    let mut buf: Vec<f32> = src.data.iter().map(|&v| v as f32).collect();
    let mut out = vec![0u8; w * h];
    let offsets: [(isize, isize); 6] = [(1, 0), (2, 0), (-1, 1), (0, 1), (1, 1), (0, 2)];
    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            let old = buf[idx];
            let new_val = if old >= threshold { 255.0 } else { 0.0 };
            out[idx] = new_val as u8;
            let err_eighth = (old - new_val) / 8.0;
            for (dx, dy) in offsets {
                let nx = x as isize + dx;
                let ny = y as isize + dy;
                if nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h {
                    let ni = ny as usize * w + nx as usize;
                    buf[ni] = (buf[ni] + err_eighth).clamp(0.0, 255.0);
                }
            }
        }
    }
    GrayImage {
        width: w,
        height: h,
        data: out,
    }
}

// =============================================================================
// ImportReviewDialog (Real RepairReport & pending Document)
// =============================================================================

#[derive(Debug, Clone)]
pub enum ImportReviewAction {
    None,
    BrowseFile,
    Accept {
        doc: Option<Document>,
        target_nest: bool,
        auto_repair: bool,
        options: RepairOptions,
    },
    Cancel,
}

#[derive(Debug, Clone, Default)]
pub struct ImportReviewDialog {
    pub open: bool,
    pub findings_count: usize,
    pub report: Option<RepairReport>,
    pub pending_doc: Option<Document>,
    pub target_nest: bool,
    pub source_label: String,
    pub options: RepairOptions,
}

impl ImportReviewDialog {
    pub fn load_pending(
        &mut self,
        doc: Document,
        report: RepairReport,
        target_nest: bool,
        source_label: impl Into<String>,
    ) {
        self.findings_count = report.findings.len();
        self.report = Some(report);
        self.pending_doc = Some(doc);
        self.target_nest = target_nest;
        self.source_label = source_label.into();
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        let _ = self.show_interactive(ctx);
    }

    pub fn show_interactive(&mut self, ctx: &egui::Context) -> ImportReviewAction {
        if !self.open {
            return ImportReviewAction::None;
        }
        let mut action = ImportReviewAction::None;
        let title = if self.source_label.is_empty() {
            "DXF Import Repair Review".to_string()
        } else {
            format!("Import Repair Review — {}", self.source_label)
        };
        let (def_sz, max_sz) = modal_bounds(ctx, vec2(580.0, 400.0));
        egui::Window::new(title)
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_size(def_sz)
            .max_size(max_sz)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let browse_lbl = if self.pending_doc.is_none() {
                        "Browse DXF/SVG..."
                    } else {
                        "Choose Another File..."
                    };
                    if ui
                        .add(egui::Button::new(browse_lbl).min_size(vec2(0.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        action = ImportReviewAction::BrowseFile;
                    }
                    if self.pending_doc.is_some() {
                        ui.label(
                            RichText::new(format!(
                                "{} geometry findings detected.",
                                self.findings_count
                            ))
                            .strong(),
                        );
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut self.options.fix_open, "Close micro-gaps");
                    ui.checkbox(&mut self.options.merge_connected, "Merge open segments");
                    ui.checkbox(&mut self.options.fix_duplicates, "Remove duplicates");
                    ui.checkbox(&mut self.options.fix_tiny_segments, "Drop tiny segments");
                });
                ui.separator();

                let scroll_h = (ui.available_height() - 48.0).clamp(120.0, 320.0);
                if self.pending_doc.is_none() && self.report.is_none() {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space(12.0);
                            ui.label(RichText::new("No drawing loaded for review.").strong());
                            ui.label(
                                RichText::new(
                                    "Pick a DXF or SVG file to inspect open contours, duplicates, and micro-gaps before importing.",
                                )
                                .small()
                                .weak(),
                            );
                            ui.add_space(8.0);
                            if ui
                                .add(
                                    egui::Button::new("Browse DXF/SVG...")
                                        .min_size(vec2(140.0, MODAL_BTN_HEIGHT)),
                                )
                                .clicked()
                            {
                                action = ImportReviewAction::BrowseFile;
                            }
                            ui.add_space(12.0);
                        });
                    });
                } else if let Some(ref rep) = self.report {
                    if rep.findings.is_empty() {
                        ui.label("No geometry issues found — ready to import cleanly.");
                    } else {
                        egui::ScrollArea::vertical()
                            .max_height(scroll_h)
                            .show(ui, |ui| {
                                egui::Grid::new("import_findings_grid")
                                    .num_columns(4)
                                    .striped(true)
                                    .show(ui, |ui| {
                                        ui.strong("Kind");
                                        ui.strong("Part/Cnt");
                                        ui.strong("Message");
                                        ui.strong("Auto");
                                        ui.end_row();
                                        for f in &rep.findings {
                                            ui.label(humanize_finding_kind(f.kind));
                                            let loc = if f.part_index == usize::MAX {
                                                format!("T{}", f.contour_index)
                                            } else {
                                                format!(
                                                    "P{}/C{}",
                                                    f.part_index + 1,
                                                    f.contour_index + 1
                                                )
                                            };
                                            ui.label(RichText::new(loc).monospace().small());
                                            ui.label(&f.message);
                                            ui.label(if f.auto_fixable { "Yes" } else { "No" });
                                            ui.end_row();
                                        }
                                    });
                            });
                    }
                } else {
                    ui.label("Auto-repair options: close micro-gaps, remove duplicate segments, convert splines.");
                }

                ui.separator();
                let has_pending = self.pending_doc.is_some();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            has_pending,
                            egui::Button::new("Auto-Repair & Import")
                                .min_size(vec2(132.0, MODAL_BTN_HEIGHT)),
                        )
                        .on_disabled_hover_text("Browse and load a DXF/SVG file first")
                        .clicked()
                    {
                        action = ImportReviewAction::Accept {
                            doc: self.pending_doc.take(),
                            target_nest: self.target_nest,
                            auto_repair: true,
                            options: self.options.clone(),
                        };
                        self.open = false;
                    }
                    if ui
                        .add_enabled(
                            has_pending,
                            egui::Button::new("Accept & Import")
                                .min_size(vec2(112.0, MODAL_BTN_HEIGHT)),
                        )
                        .on_disabled_hover_text("Browse and load a DXF/SVG file first")
                        .clicked()
                    {
                        action = ImportReviewAction::Accept {
                            doc: self.pending_doc.take(),
                            target_nest: self.target_nest,
                            auto_repair: false,
                            options: self.options.clone(),
                        };
                        self.open = false;
                    }
                    if ui
                        .add(egui::Button::new("Cancel").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        self.pending_doc = None;
                        self.open = false;
                        action = ImportReviewAction::Cancel;
                    }
                });
            });
        action
    }
}

// =============================================================================
// PracticeCoachDialog (6 simulator-only training lessons)
// =============================================================================

/// Typed action returned by [`PracticeCoachDialog::show_with_actions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PracticeCoachAction {
    None,
    Close,
    Abort,
}

#[derive(Debug, Clone)]
pub struct PracticeCoachDialog {
    pub open: bool,
    pub service: PracticeService,
    pub selected_lesson_idx: usize,
    pub step_done: Vec<bool>,
    pub status_msg: String,
    pub aborted: bool,
}

impl Default for PracticeCoachDialog {
    fn default() -> Self {
        let mut service = PracticeService::new();
        let _ = service.start_lesson(PracticeLessonId::LoadSheet, true);
        let n_steps = service
            .lessons()
            .first()
            .map_or(0, |l| l.procedure.steps.len());
        Self {
            open: false,
            service,
            selected_lesson_idx: 0,
            step_done: vec![false; n_steps],
            status_msg: String::new(),
            aborted: false,
        }
    }
}

impl PracticeCoachDialog {
    /// Observe live application/simulator state and automatically mark matching lesson steps done.
    pub fn auto_observe(
        &mut self,
        has_parts: bool,
        has_recipe: bool,
        framed: bool,
        dry_ran: bool,
        cut_completed: bool,
    ) {
        let (lesson_id, lesson_title, n_steps) = {
            let lessons = self.service.lessons();
            let idx = self
                .selected_lesson_idx
                .min(lessons.len().saturating_sub(1));
            let Some(lesson) = lessons.get(idx) else {
                return;
            };
            (
                lesson.id,
                lesson.title.clone(),
                lesson.procedure.steps.len(),
            )
        };
        if self.step_done.len() != n_steps {
            self.step_done = vec![false; n_steps];
        }
        match lesson_id {
            PracticeLessonId::LoadSheet => {
                if has_parts && let Some(s) = self.step_done.get_mut(0) {
                    *s = true;
                }
                if has_recipe && let Some(s) = self.step_done.get_mut(1) {
                    *s = true;
                }
            }
            PracticeLessonId::Frame => {
                if has_parts && let Some(s) = self.step_done.get_mut(0) {
                    *s = true;
                }
                if (framed || dry_ran)
                    && let Some(s) = self.step_done.get_mut(1)
                {
                    *s = true;
                }
            }
            PracticeLessonId::FirstCut => {
                if (framed || dry_ran)
                    && let Some(s) = self.step_done.get_mut(0)
                {
                    *s = true;
                }
                if cut_completed {
                    for s in &mut self.step_done {
                        *s = true;
                    }
                }
            }
            PracticeLessonId::Hold | PracticeLessonId::Alarm | PracticeLessonId::Resume => {
                if cut_completed && let Some(s) = self.step_done.get_mut(1) {
                    *s = true;
                }
            }
        }
        if !self.step_done.is_empty() && self.step_done.iter().all(|&b| b) {
            self.service.complete_active(30.0);
            self.status_msg = format!("Lesson '{lesson_title}' auto-completed!");
        }
    }

    pub fn take_aborted(&mut self) -> bool {
        std::mem::take(&mut self.aborted)
    }

    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        !matches!(self.show_with_actions(ctx), PracticeCoachAction::None)
    }

    pub fn show_with_actions(&mut self, ctx: &egui::Context) -> PracticeCoachAction {
        if !self.open {
            return PracticeCoachAction::None;
        }
        let mut out_action = PracticeCoachAction::None;
        let mut select_lesson: Option<(usize, PracticeLessonId, usize)> = None;
        let mut complete_active_title: Option<String> = None;
        let mut advance_next = false;

        let (def_sz, max_sz) = modal_bounds(ctx, vec2(640.0, 440.0));
        egui::Window::new("Practice Coach (Simulator Only — 6 Lessons)")
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_size(def_sz)
            .max_size(max_sz)
            .show(ctx, |ui| {
                let body_h = (ui.available_height() - 56.0).clamp(160.0, 480.0);
                let total_w = ui.available_width().max(260.0);
                let overhead = ui.spacing().item_spacing.x * 2.0 + 10.0;
                let left_w = ((total_w - overhead) * 0.34).clamp(160.0, 210.0);
                let right_w = (total_w - overhead - left_w).max(180.0);
                ui.allocate_ui_with_layout(
                    vec2(total_w, body_h),
                    Layout::left_to_right(Align::TOP),
                    |ui| {
                        // Left list: all 6 practice lessons
                        ui.allocate_ui_with_layout(
                            vec2(left_w, body_h),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_max_width(left_w);
                                egui::ScrollArea::vertical()
                                    .id_salt("practice_lessons_scroll")
                                    .auto_shrink([false, false])
                                    .max_width(left_w)
                                    .max_height(body_h)
                                    .show(ui, |ui| {
                                        ui.set_max_width((left_w - 14.0).max(120.0));
                                        ui.strong("Lessons (6)");
                                        for (idx, lesson) in
                                            self.service.lessons().iter().enumerate()
                                        {
                                            let passed = self
                                                .service
                                                .progress()
                                                .get(lesson.id.as_str())
                                                .is_some_and(|p| p.passed);
                                            let lbl = if passed {
                                                format!("[OK] {}", lesson.title)
                                            } else {
                                                lesson.title.clone()
                                            };
                                            if ui
                                                .selectable_label(
                                                    self.selected_lesson_idx == idx,
                                                    lbl,
                                                )
                                                .clicked()
                                            {
                                                select_lesson = Some((
                                                    idx,
                                                    lesson.id,
                                                    lesson.procedure.steps.len(),
                                                ));
                                            }
                                        }
                                    });
                            },
                        );
                        ui.separator();

                        // Right pane: active lesson step checklist
                        ui.allocate_ui_with_layout(
                            vec2(right_w, body_h),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_max_width(right_w);
                                egui::ScrollArea::vertical()
                                    .id_salt("practice_steps_scroll")
                                    .auto_shrink([false, false])
                                    .max_width(right_w)
                                    .max_height(body_h)
                                    .show(ui, |ui| {
                                        ui.set_max_width((right_w - 14.0).max(120.0));
                                        let lessons = self.service.lessons();
                                        let idx = self
                                            .selected_lesson_idx
                                            .min(lessons.len().saturating_sub(1));
                                        if let Some(lesson) = lessons.get(idx) {
                                            ui.heading(&lesson.title);
                                            ui.label(&lesson.summary);
                                            ui.separator();
                                            if self.step_done.len() != lesson.procedure.steps.len()
                                            {
                                                self.step_done =
                                                    vec![false; lesson.procedure.steps.len()];
                                            }
                                            for (si, st) in
                                                lesson.procedure.steps.iter().enumerate()
                                            {
                                                ui.checkbox(
                                                    &mut self.step_done[si],
                                                    format!(
                                                        "{}. {} — {}",
                                                        si + 1,
                                                        st.title,
                                                        st.text
                                                    ),
                                                );
                                            }
                                            let next_incomplete =
                                                self.step_done.iter().position(|&b| !b);
                                            ui.add_space(8.0);
                                            ui.horizontal_wrapped(|ui| {
                                                if ui
                                                    .add(
                                                        egui::Button::new("Complete Step")
                                                            .min_size(vec2(0.0, MODAL_BTN_HEIGHT)),
                                                    )
                                                    .clicked()
                                                {
                                                    if let Some(pos) = next_incomplete {
                                                        self.step_done[pos] = true;
                                                        self.status_msg =
                                                            format!("Completed step {}.", pos + 1);
                                                    } else {
                                                        complete_active_title =
                                                            Some(lesson.title.clone());
                                                    }
                                                }
                                                if ui
                                                    .add(
                                                        egui::Button::new("Next Lesson")
                                                            .min_size(vec2(0.0, MODAL_BTN_HEIGHT)),
                                                    )
                                                    .clicked()
                                                {
                                                    advance_next = true;
                                                }
                                            });
                                        }
                                    });
                            },
                        );
                    },
                );

                if !self.status_msg.is_empty() {
                    ui.label(RichText::new(&self.status_msg).small().weak());
                }
                ui.separator();
                ui.horizontal(|ui| {
                    let abort_btn =
                        egui::Button::new(RichText::new("Abort").strong().color(Color32::WHITE))
                            .fill(STOP_RED_FILL)
                            .min_size(vec2(78.0, MODAL_BTN_HEIGHT));
                    if ui
                        .add(abort_btn)
                        .on_hover_text("Abort practice lesson and halt motion")
                        .clicked()
                    {
                        self.aborted = true;
                        self.open = false;
                        out_action = PracticeCoachAction::Abort;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new("Exit Practice")
                                    .min_size(vec2(96.0, MODAL_BTN_HEIGHT)),
                            )
                            .clicked()
                        {
                            self.open = false;
                            out_action = PracticeCoachAction::Close;
                        }
                    });
                });
            });

        if let Some((idx, id, n)) = select_lesson {
            self.selected_lesson_idx = idx;
            let _ = self.service.start_lesson(id, true);
            self.step_done = vec![false; n];
        }
        if let Some(title) = complete_active_title {
            self.service.complete_active(30.0);
            self.status_msg = format!("Lesson '{title}' completed!");
        }
        if advance_next {
            self.service.complete_active(30.0);
            let next_idx = self.selected_lesson_idx + 1;
            if let Some((nid, nn)) = self
                .service
                .lessons()
                .get(next_idx)
                .map(|l| (l.id, l.procedure.steps.len()))
            {
                self.selected_lesson_idx = next_idx;
                let _ = self.service.start_lesson(nid, true);
                self.step_done = vec![false; nn];
            }
        }
        out_action
    }
}

// =============================================================================
// SafetyIoDialog, ApiSettingsDialog, NotifyDialog
// =============================================================================

#[derive(Debug, Clone)]
pub struct SafetyIoDialog {
    pub open: bool,
    pub estop_input: i32,
    pub door_input: i32,
    pub door_fitted: bool,
    pub chiller_input: i32,
    pub gas_input: i32,
    pub laser_ready_input: i32,
    pub heartbeat_output: i32,
    pub heartbeat_hz: f64,
    pub connected: bool,
    pub safety_state: Option<SafetyState>,
    pub status_msg: String,
}

impl Default for SafetyIoDialog {
    fn default() -> Self {
        Self {
            open: false,
            estop_input: 1,
            door_input: 2,
            door_fitted: true,
            chiller_input: 3,
            gas_input: 4,
            laser_ready_input: 5,
            heartbeat_output: 1,
            heartbeat_hz: 10.0,
            connected: false,
            safety_state: None,
            status_msg: String::new(),
        }
    }
}

impl SafetyIoDialog {
    pub fn show(&mut self, ctx: &egui::Context) {
        let live_state = self.safety_state.clone().unwrap_or(if self.connected {
            SafetyState::Disarmed
        } else {
            SafetyState::Offline {
                latched_fault: None,
            }
        });
        let _ = self.show_live(ctx, self.connected, &live_state);
    }

    /// Render the Safety I/O dialog reflecting live connection & [`SafetyState`].
    /// Returns `true` when the operator clicks `"Save"`.
    pub fn show_live(
        &mut self,
        ctx: &egui::Context,
        connected: bool,
        safety_state: &SafetyState,
    ) -> bool {
        if !self.open {
            return false;
        }
        let mut saved = false;
        let is_fault = matches!(safety_state, SafetyState::Fault(_));
        let is_offline = !connected || matches!(safety_state, SafetyState::Offline { .. });
        let is_armed = safety_state.is_armed();
        let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ctx));
        let ok_col = tokens.success;
        let warn_col = tokens.warning;
        let err_col = tokens.danger;

        let (estop_txt, estop_col) = if is_fault {
            ("FAULT / TRIPPED", err_col)
        } else if is_offline {
            ("OFFLINE — no telemetry", warn_col)
        } else {
            ("OK (closed)", ok_col)
        };
        let (door_txt, door_col) = if !self.door_fitted {
            ("Bypassed (not fitted)", warn_col)
        } else if is_fault {
            ("FAULT / TRIPPED", err_col)
        } else if is_offline {
            ("OFFLINE — no telemetry", warn_col)
        } else {
            ("OK (closed)", ok_col)
        };
        let (util_txt, util_col) = if is_fault {
            ("FAULT — verify", err_col)
        } else if is_offline {
            ("OFFLINE — no telemetry", warn_col)
        } else {
            ("Nominal", ok_col)
        };
        let (ready_txt, ready_col) = if is_fault {
            ("Inhibited (fault)", err_col)
        } else if is_offline {
            ("OFFLINE — no telemetry", warn_col)
        } else if is_armed {
            ("Armed", warn_col)
        } else {
            ("Ready (disarmed)", ok_col)
        };

        let (def_sz, max_sz) = modal_bounds(ctx, vec2(520.0, 380.0));
        egui::Window::new("Safety I/O & Interlocks")
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_size(def_sz)
            .max_size(max_sz)
            .show(ctx, |ui| {
                ui.label("Hardware interlock input mapping and live watchdog status:");
                ui.separator();
                egui::Grid::new("safety_io_dlg_grid")
                    .num_columns(3)
                    .striped(true)
                    .show(ui, |ui| {
                        ui.strong("Interlock");
                        ui.strong("Input #");
                        ui.strong("Live Status");
                        ui.end_row();

                        ui.label("E-stop loop");
                        ui.add(egui::DragValue::new(&mut self.estop_input).range(0..=32));
                        ui.label(RichText::new(estop_txt).color(estop_col));
                        ui.end_row();

                        ui.label("Door Interlock");
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut self.door_input).range(0..=32));
                            ui.checkbox(&mut self.door_fitted, "Fitted");
                        });
                        ui.label(RichText::new(door_txt).color(door_col));
                        ui.end_row();

                        ui.label("Chiller OK");
                        ui.add(egui::DragValue::new(&mut self.chiller_input).range(0..=32));
                        ui.label(RichText::new(util_txt).color(util_col));
                        ui.end_row();

                        ui.label("Gas Pressure OK");
                        ui.add(egui::DragValue::new(&mut self.gas_input).range(0..=32));
                        ui.label(RichText::new(util_txt).color(util_col));
                        ui.end_row();

                        ui.label("Laser Ready");
                        ui.add(egui::DragValue::new(&mut self.laser_ready_input).range(0..=32));
                        ui.label(RichText::new(ready_txt).color(ready_col));
                        ui.end_row();
                    });
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("Heartbeat output #:");
                    ui.add(egui::DragValue::new(&mut self.heartbeat_output).range(0..=32));
                    ui.label("Hz:");
                    ui.add(egui::DragValue::new(&mut self.heartbeat_hz).range(1.0..=100.0));
                });
                if !self.status_msg.is_empty() {
                    ui.label(RichText::new(&self.status_msg).small().weak());
                }
                ui.separator();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(egui::Button::new("Save").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        saved = true;
                        self.status_msg = "Safety I/O mapping saved.".to_string();
                    }
                    if ui
                        .add(egui::Button::new("Close").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        self.open = false;
                    }
                });
            });
        saved
    }
}

#[derive(Debug, Clone)]
pub struct ApiSettingsDialog {
    pub open: bool,
    pub enabled: bool,
    pub bind_host: String,
    pub port: u16,
    pub bearer_token: String,
    pub read_only_monitor: bool,
    pub intake_approval_required: bool,
    pub status_msg: String,
}

impl Default for ApiSettingsDialog {
    fn default() -> Self {
        Self {
            open: false,
            enabled: false,
            bind_host: "127.0.0.1".to_string(),
            port: 8766,
            bearer_token: String::new(),
            read_only_monitor: true,
            intake_approval_required: true,
            status_msg: String::new(),
        }
    }
}

impl ApiSettingsDialog {
    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        if !self.open {
            return false;
        }
        let mut saved = false;
        let (def_sz, max_sz) = modal_bounds(ctx, vec2(500.0, 320.0));
        egui::Window::new("Automation API & LAN Monitor Settings")
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_size(def_sz)
            .max_size(max_sz)
            .show(ctx, |ui| {
                ui.checkbox(&mut self.enabled, "Enable HTTP / WebSocket Automation API");
                egui::Grid::new("api_settings_grid")
                    .num_columns(2)
                    .spacing(vec2(12.0, 6.0))
                    .show(ui, |ui| {
                        ui.label("Bind host:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.bind_host).desired_width(180.0),
                        );
                        ui.end_row();
                        ui.label("Port:");
                        ui.add(egui::DragValue::new(&mut self.port).range(1024..=65535));
                        ui.end_row();
                        ui.label("Bearer token:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.bearer_token)
                                .password(true)
                                .hint_text("Required for write/intake endpoints"),
                        );
                        ui.end_row();
                    });
                ui.checkbox(
                    &mut self.read_only_monitor,
                    "Expose read-only LAN status monitor",
                );
                ui.add_enabled(
                    false,
                    egui::Checkbox::new(
                        &mut self.intake_approval_required,
                        "Require operator approval for intake jobs (safety invariant)",
                    ),
                )
                .on_disabled_hover_text(
                    "Always enforced: external intake jobs require operator approval",
                );
                if !self.status_msg.is_empty() {
                    ui.label(RichText::new(&self.status_msg).small().weak());
                }
                ui.separator();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(egui::Button::new("Save").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        saved = true;
                        self.status_msg = "API settings saved.".to_string();
                        self.open = false;
                    }
                    if ui
                        .add(egui::Button::new("Close").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        self.open = false;
                    }
                });
            });
        saved
    }
}

#[derive(Debug, Clone)]
pub struct NotifyDialog {
    pub open: bool,
    pub ntfy_url: String,
    pub ntfy_topic: String,
    pub webhook_url: String,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_from: String,
    pub smtp_to: String,
    pub on_sheet_done: bool,
    pub on_queue_wait: bool,
    pub on_alarm: bool,
    pub on_job_aborted: bool,
    pub status_msg: String,
}

impl Default for NotifyDialog {
    fn default() -> Self {
        Self {
            open: false,
            ntfy_url: "https://ntfy.sh".to_string(),
            ntfy_topic: String::new(),
            webhook_url: String::new(),
            smtp_host: String::new(),
            smtp_port: 587,
            smtp_from: String::new(),
            smtp_to: String::new(),
            on_sheet_done: true,
            on_queue_wait: true,
            on_alarm: true,
            on_job_aborted: true,
            status_msg: String::new(),
        }
    }
}

impl NotifyDialog {
    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        if !self.open {
            return false;
        }
        let mut saved = false;
        let (def_sz, max_sz) = modal_bounds(ctx, vec2(520.0, 380.0));
        egui::Window::new("Notification Settings (ntfy / Webhook / SMTP)")
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_size(def_sz)
            .max_size(max_sz)
            .show(ctx, |ui| {
                egui::Grid::new("notify_settings_grid")
                    .num_columns(2)
                    .spacing(vec2(12.0, 6.0))
                    .show(ui, |ui| {
                        ui.label("ntfy server URL:");
                        let r = ui.text_edit_singleline(&mut self.ntfy_url);
                        r.widget_info(|| {
                            WidgetInfo::labeled(Role::TextInput, true, "ntfy server URL")
                        });
                        ui.end_row();
                        ui.label("ntfy topic:");
                        let r = ui.text_edit_singleline(&mut self.ntfy_topic);
                        r.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "ntfy topic"));
                        ui.end_row();
                        ui.label("Webhook URL:");
                        let r = ui.text_edit_singleline(&mut self.webhook_url);
                        r.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Webhook URL"));
                        ui.end_row();
                        ui.label("SMTP host:");
                        let r = ui.text_edit_singleline(&mut self.smtp_host);
                        r.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "SMTP host"));
                        ui.end_row();
                        ui.label("SMTP port:");
                        let r = ui.add(egui::DragValue::new(&mut self.smtp_port).range(1..=65535));
                        r.widget_info(|| WidgetInfo::labeled(Role::SpinButton, true, "SMTP port"));
                        ui.end_row();
                        ui.label("SMTP from:");
                        let r = ui.text_edit_singleline(&mut self.smtp_from);
                        r.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "SMTP from"));
                        ui.end_row();
                        ui.label("SMTP to:");
                        let r = ui.text_edit_singleline(&mut self.smtp_to);
                        r.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "SMTP to"));
                        ui.end_row();
                    });
                ui.separator();
                ui.strong("Event triggers");
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut self.on_sheet_done, "Sheet done");
                    ui.checkbox(&mut self.on_queue_wait, "Queue waiting");
                    ui.checkbox(&mut self.on_alarm, "Alarm / Fault");
                    ui.checkbox(&mut self.on_job_aborted, "Job aborted");
                });
                if !self.status_msg.is_empty() {
                    ui.label(RichText::new(&self.status_msg).small().weak());
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new("Send Test Notification")
                                .min_size(vec2(0.0, MODAL_BTN_HEIGHT)),
                        )
                        .clicked()
                    {
                        self.status_msg = "Queued dry-run test notification.".to_string();
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(egui::Button::new("Save").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                            .clicked()
                        {
                            saved = true;
                            self.open = false;
                        }
                        if ui
                            .add(egui::Button::new("Close").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                            .clicked()
                        {
                            self.open = false;
                        }
                    });
                });
            });
        saved
    }
}

// =============================================================================
// BundleDialog (Redacted diagnostic ZIP export) & DiagProgramDialog (5 Step Programs)
// =============================================================================

#[derive(Debug, Clone, Default)]
pub struct BundleDialog {
    pub open: bool,
    pub include_drawing: bool,
    pub status_msg: String,
    pub last_saved_path: Option<PathBuf>,
}

impl BundleDialog {
    /// Write a real redacted diagnostic ZIP archive via [`rslaser_diag_report::bundle::write_bundle`].
    pub fn write_redacted_zip(
        &mut self,
        out_path: &Path,
        log_lines: &[String],
        config_map: Option<BTreeMap<String, Value>>,
        alarm_history: Vec<Value>,
        drawing_bytes: Option<Vec<u8>>,
        drawing_name: &str,
    ) -> Result<Vec<BundleEntry>, String> {
        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp_dir = std::env::temp_dir().join(format!(
            "rslaser_diag_bundle_{}_{}",
            std::process::id(),
            stamp
        ));
        std::fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
        let tmp_guard = TempDirGuard(tmp_dir);
        let log_file = tmp_guard.0.join("rslaser_ui.log");
        let joined = log_lines.join("\n");
        std::fs::write(&log_file, joined.as_bytes()).map_err(|e| e.to_string())?;

        let sources = BundleSources {
            ui_log_dirs: vec![tmp_guard.0.clone()],
            config: config_map,
            alarm_history,
            include_drawing: self.include_drawing,
            drawing_bytes,
            drawing_name: drawing_name.to_string(),
            ..BundleSources::default()
        };
        let entries = write_bundle(&sources, out_path).map_err(|e| e.to_string())?;
        self.last_saved_path = Some(out_path.to_path_buf());
        self.status_msg = format!(
            "Saved {} entries to {}",
            entries.len(),
            out_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("diag_bundle.zip")
        );
        Ok(entries)
    }

    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        if !self.open {
            return false;
        }
        let mut request_save = false;
        let preview_sources = BundleSources {
            include_drawing: self.include_drawing,
            ..BundleSources::default()
        };
        let preview = contents(&preview_sources);

        let (def_sz, max_sz) = modal_bounds(ctx, vec2(520.0, 380.0));
        egui::Window::new("Export Diagnostic Bundle (.zip)")
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_size(def_sz)
            .max_size(max_sz)
            .show(ctx, |ui| {
                ui.label(
                    "All secrets, Bearer tokens, passwords, home paths, and non-card IPv4 addresses are automatically redacted.",
                );
                ui.checkbox(
                    &mut self.include_drawing,
                    "Include current drawing geometry (opt-in)",
                );
                ui.separator();
                egui::ScrollArea::vertical()
                    .max_height((ui.available_height() - 56.0).clamp(140.0, 320.0))
                    .show(ui, |ui| {
                        egui::Grid::new("diag_bundle_preview_grid")
                            .num_columns(2)
                            .striped(true)
                            .show(ui, |ui| {
                                ui.strong("Entry");
                                ui.strong("Description");
                                ui.end_row();
                                for e in preview {
                                    ui.label(RichText::new(e.archive_path).monospace().small());
                                    ui.label(RichText::new(e.description).small());
                                    ui.end_row();
                                }
                            });
                    });
                if !self.status_msg.is_empty() {
                    ui.label(RichText::new(&self.status_msg).small().weak());
                }
                ui.separator();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new("Save Bundle...")
                                .min_size(vec2(108.0, MODAL_BTN_HEIGHT)),
                        )
                        .clicked()
                    {
                        request_save = true;
                    }
                    if ui
                        .add(egui::Button::new("Close").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        self.open = false;
                    }
                });
            });
        request_save
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagProgramKind {
    Measure,
    LightTest,
    BurnIn,
    BallArm,
    Interferometer,
}

impl DiagProgramKind {
    pub const fn title(self) -> &'static str {
        match self {
            Self::Measure => "Axis Measurement Program",
            Self::LightTest => "Light / Alignment Pulse Test",
            Self::BurnIn => "Burn-In Endurance Test",
            Self::BallArm => "Ball-Bar Circularity Test",
            Self::Interferometer => "Laser Interferometer Program",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DiagProgramDialog {
    pub open: bool,
    pub kind: DiagProgramKind,
    pub measure: MeasureParams,
    pub light_test: LightTestParams,
    pub burn_in: BurnInParams,
    pub ball_bar: BallBarParams,
    pub interferometer: InterferometerParams,
    pub generated: Option<StepProgram>,
    pub error_msg: String,
}

impl Default for DiagProgramDialog {
    fn default() -> Self {
        Self {
            open: false,
            kind: DiagProgramKind::Measure,
            measure: MeasureParams::default(),
            light_test: LightTestParams::default(),
            burn_in: BurnInParams::default(),
            ball_bar: BallBarParams::default(),
            interferometer: InterferometerParams::default(),
            generated: None,
            error_msg: String::new(),
        }
    }
}

impl DiagProgramDialog {
    pub fn open_kind(&mut self, kind: DiagProgramKind) {
        self.kind = kind;
        self.open = true;
        self.error_msg.clear();
        self.regenerate();
    }

    pub fn regenerate(&mut self) {
        let res = match self.kind {
            DiagProgramKind::Measure => generate_measure(&self.measure),
            DiagProgramKind::LightTest => generate_light_test(&self.light_test),
            DiagProgramKind::BurnIn => generate_burn_in(&self.burn_in),
            DiagProgramKind::BallArm => generate_ball_bar(&self.ball_bar),
            DiagProgramKind::Interferometer => generate_interferometer(&self.interferometer),
        };
        match res {
            Ok(prog) => {
                self.generated = Some(prog);
                self.error_msg.clear();
            }
            Err(e) => {
                self.generated = None;
                self.error_msg = e.to_string();
            }
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Option<StepProgram> {
        if !self.open {
            return None;
        }
        let mut run_program = None;
        let (def_sz, max_sz) = modal_bounds(ctx, vec2(580.0, 440.0));
        egui::Window::new(self.kind.title())
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_size(def_sz)
            .max_size(max_sz)
            .show(ctx, |ui| {
                let mut changed = false;
                match self.kind {
                    DiagProgramKind::Measure => {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Axis:");
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut self.measure.axis)
                                    .desired_width(60.0),
                            );
                            r.widget_info(|| {
                                WidgetInfo::labeled(Role::TextInput, true, "Measurement axis")
                            });
                            changed |= r.changed();
                            ui.label("Distance:");
                            let dr = ui.add(
                                egui::DragValue::new(&mut self.measure.distance_mm).suffix(" mm"),
                            );
                            dr.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::SpinButton,
                                    true,
                                    "Measurement distance (mm)",
                                )
                            });
                            changed |= dr.changed();
                            ui.label("Speed:");
                            let sr = ui.add(
                                egui::DragValue::new(&mut self.measure.speed_mm_s)
                                    .range(1.0..=500.0)
                                    .suffix(" mm/s"),
                            );
                            sr.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::SpinButton,
                                    true,
                                    "Measurement speed (mm/s)",
                                )
                            });
                            changed |= sr.changed();
                            ui.label("Repeats:");
                            let rr = ui
                                .add(egui::DragValue::new(&mut self.measure.repeats).range(1..=50));
                            rr.widget_info(|| {
                                WidgetInfo::labeled(Role::SpinButton, true, "Measurement repeats")
                            });
                            changed |= rr.changed();
                        });
                    }
                    DiagProgramKind::LightTest => {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Pulse duration:");
                            let pr = ui.add(
                                egui::DragValue::new(&mut self.light_test.pulse_ms)
                                    .range(1.0..=2000.0)
                                    .suffix(" ms"),
                            );
                            pr.widget_info(|| {
                                WidgetInfo::labeled(Role::SpinButton, true, "Pulse duration (ms)")
                            });
                            changed |= pr.changed();
                            ui.label("Pulses:");
                            let nr = ui.add(
                                egui::DragValue::new(&mut self.light_test.pulses).range(1..=50),
                            );
                            nr.widget_info(|| {
                                WidgetInfo::labeled(Role::SpinButton, true, "Pulse count")
                            });
                            changed |= nr.changed();
                            ui.label("Duty:");
                            let dr = ui.add(
                                egui::DragValue::new(&mut self.light_test.duty_pct)
                                    .range(0.0..=100.0)
                                    .suffix(" %"),
                            );
                            dr.widget_info(|| {
                                WidgetInfo::labeled(Role::SpinButton, true, "Duty (%)")
                            });
                            changed |= dr.changed();
                        });
                    }
                    DiagProgramKind::BurnIn => {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Width:");
                            let wr = ui.add(
                                egui::DragValue::new(&mut self.burn_in.width_mm)
                                    .range(10.0..=5000.0)
                                    .suffix(" mm"),
                            );
                            wr.widget_info(|| {
                                WidgetInfo::labeled(Role::SpinButton, true, "Burn-in width (mm)")
                            });
                            changed |= wr.changed();
                            ui.label("Height:");
                            let hr = ui.add(
                                egui::DragValue::new(&mut self.burn_in.height_mm)
                                    .range(10.0..=5000.0)
                                    .suffix(" mm"),
                            );
                            hr.widget_info(|| {
                                WidgetInfo::labeled(Role::SpinButton, true, "Burn-in height (mm)")
                            });
                            changed |= hr.changed();
                            ui.label("Speed:");
                            let sr = ui.add(
                                egui::DragValue::new(&mut self.burn_in.speed_mm_s)
                                    .range(1.0..=1000.0)
                                    .suffix(" mm/s"),
                            );
                            sr.widget_info(|| {
                                WidgetInfo::labeled(Role::SpinButton, true, "Burn-in speed (mm/s)")
                            });
                            changed |= sr.changed();
                            ui.label("Cycles:");
                            let cr = ui
                                .add(egui::DragValue::new(&mut self.burn_in.cycles).range(1..=200));
                            cr.widget_info(|| {
                                WidgetInfo::labeled(Role::SpinButton, true, "Burn-in cycles")
                            });
                            changed |= cr.changed();
                        });
                    }
                    DiagProgramKind::BallArm => {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Radius:");
                            let rr = ui.add(
                                egui::DragValue::new(&mut self.ball_bar.radius_mm)
                                    .range(10.0..=1000.0)
                                    .suffix(" mm"),
                            );
                            rr.widget_info(|| {
                                WidgetInfo::labeled(Role::SpinButton, true, "Ball-bar radius (mm)")
                            });
                            changed |= rr.changed();
                            ui.label("Speed:");
                            let sr = ui.add(
                                egui::DragValue::new(&mut self.ball_bar.speed_mm_s)
                                    .range(1.0..=500.0)
                                    .suffix(" mm/s"),
                            );
                            sr.widget_info(|| {
                                WidgetInfo::labeled(Role::SpinButton, true, "Ball-bar speed (mm/s)")
                            });
                            changed |= sr.changed();
                            ui.label("Loops:");
                            let lr = ui
                                .add(egui::DragValue::new(&mut self.ball_bar.loops).range(1..=20));
                            lr.widget_info(|| {
                                WidgetInfo::labeled(Role::SpinButton, true, "Ball-bar loops")
                            });
                            changed |= lr.changed();
                            changed |= ui
                                .checkbox(&mut self.ball_bar.bidirectional, "Bidirectional")
                                .changed();
                        });
                    }
                    DiagProgramKind::Interferometer => {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Axis:");
                            let ar = ui.add(
                                egui::TextEdit::singleline(&mut self.interferometer.axis)
                                    .desired_width(60.0),
                            );
                            ar.widget_info(|| {
                                WidgetInfo::labeled(Role::TextInput, true, "Interferometer axis")
                            });
                            changed |= ar.changed();
                            ui.label("Step:");
                            let st = ui.add(
                                egui::DragValue::new(&mut self.interferometer.step_mm)
                                    .range(1.0..=500.0)
                                    .suffix(" mm"),
                            );
                            st.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::SpinButton,
                                    true,
                                    "Interferometer step (mm)",
                                )
                            });
                            changed |= st.changed();
                            ui.label("Speed:");
                            let sr = ui.add(
                                egui::DragValue::new(&mut self.interferometer.speed_mm_s)
                                    .range(1.0..=500.0)
                                    .suffix(" mm/s"),
                            );
                            sr.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::SpinButton,
                                    true,
                                    "Interferometer speed (mm/s)",
                                )
                            });
                            changed |= sr.changed();
                            ui.label("Runs:");
                            let rr = ui.add(
                                egui::DragValue::new(&mut self.interferometer.runs).range(1..=20),
                            );
                            rr.widget_info(|| {
                                WidgetInfo::labeled(Role::SpinButton, true, "Interferometer runs")
                            });
                            changed |= rr.changed();
                        });
                    }
                }
                if changed {
                    self.regenerate();
                }

                ui.separator();
                if !self.error_msg.is_empty() {
                    let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
                    ui.label(RichText::new(&self.error_msg).color(tokens.danger));
                } else if let Some(ref prog) = self.generated {
                    ui.label(
                        RichText::new(format!(
                            "{} step(s) · Estimated duration: {:.1} s{}",
                            prog.steps.len(),
                            prog.total_estimated_s,
                            if prog.requires_laser_armed {
                                " · REQUIRES LASER ARMED"
                            } else {
                                ""
                            }
                        ))
                        .strong()
                        .small(),
                    );
                    egui::ScrollArea::vertical()
                        .max_height(210.0)
                        .show(ui, |ui| {
                            egui::Grid::new("diag_prog_steps_grid")
                                .num_columns(5)
                                .striped(true)
                                .show(ui, |ui| {
                                    ui.strong("#");
                                    ui.strong("Step");
                                    ui.strong("Target (mm)");
                                    ui.strong("Speed");
                                    ui.strong("Dwell / Beam");
                                    ui.end_row();
                                    for st in prog.steps.iter().take(120) {
                                        ui.label(
                                            RichText::new(st.index.to_string()).monospace().small(),
                                        );
                                        ui.label(RichText::new(&st.label).monospace().small());
                                        let tgt = format!(
                                            "{}/{}/{}",
                                            st.x_mm.map_or("—".into(), |v| format!("{v:.1}")),
                                            st.y_mm.map_or("—".into(), |v| format!("{v:.1}")),
                                            st.z_mm.map_or("—".into(), |v| format!("{v:.1}")),
                                        );
                                        ui.label(RichText::new(tgt).monospace().small());
                                        ui.label(
                                            RichText::new(
                                                st.feed_mm_s
                                                    .map_or("—".into(), |v| format!("{v:.0}")),
                                            )
                                            .monospace()
                                            .small(),
                                        );
                                        ui.label(
                                            RichText::new(format!(
                                                "{:.2}s {}",
                                                st.dwell_s,
                                                if st.laser_on { "ON" } else { "OFF" }
                                            ))
                                            .small(),
                                        );
                                        ui.end_row();
                                    }
                                });
                        });
                }

                ui.separator();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            self.generated.is_some(),
                            egui::Button::new("Run in Simulator")
                                .min_size(vec2(118.0, MODAL_BTN_HEIGHT)),
                        )
                        .on_disabled_hover_text("Enter valid diagnostic parameters first")
                        .clicked()
                    {
                        run_program = self.generated.clone();
                    }
                    if ui
                        .add(egui::Button::new("Close").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        self.open = false;
                    }
                });
            });
        run_program
    }
}

// =============================================================================
// PluginManagerDialog
// =============================================================================

#[derive(Debug, Clone, Default)]
pub struct PluginManagerDialog {
    pub open: bool,
    pub installed_ids: Vec<String>,
}

impl PluginManagerDialog {
    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        let (def_sz, max_sz) = modal_bounds(ctx, vec2(480.0, 280.0));
        egui::Window::new("Plugin Manager")
            .collapsible(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_size(def_sz)
            .max_size(max_sz)
            .show(ctx, |ui| {
                if self.installed_ids.is_empty() {
                    ui.label("No add-ons installed.");
                } else {
                    for id in &self.installed_ids {
                        ui.label(RichText::new(id).monospace());
                    }
                }
                ui.separator();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(egui::Button::new("Close").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        self.open = false;
                    }
                });
            });
    }
}

// =============================================================================
// Offline 23-Doc Markdown HelpBrowser (embedded from docs/user/*.md)
// =============================================================================

struct HelpDoc {
    filename: &'static str,
    title: &'static str,
    body: &'static str,
}

const HELP_DOCS: [HelpDoc; 23] = [
    HelpDoc {
        filename: "README.md",
        title: "Overview",
        body: include_str!("../../../docs/user/README.md"),
    },
    HelpDoc {
        filename: "getting-started.md",
        title: "Getting started",
        body: include_str!("../../../docs/user/getting-started.md"),
    },
    HelpDoc {
        filename: "shell.md",
        title: "Window & shell",
        body: include_str!("../../../docs/user/shell.md"),
    },
    HelpDoc {
        filename: "design.md",
        title: "Design",
        body: include_str!("../../../docs/user/design.md"),
    },
    HelpDoc {
        filename: "import.md",
        title: "Import & repair",
        body: include_str!("../../../docs/user/import.md"),
    },
    HelpDoc {
        filename: "process.md",
        title: "Process",
        body: include_str!("../../../docs/user/process.md"),
    },
    HelpDoc {
        filename: "cutting-strategy.md",
        title: "Cutting strategy",
        body: include_str!("../../../docs/user/cutting-strategy.md"),
    },
    HelpDoc {
        filename: "nest.md",
        title: "Nest",
        body: include_str!("../../../docs/user/nest.md"),
    },
    HelpDoc {
        filename: "run.md",
        title: "Run",
        body: include_str!("../../../docs/user/run.md"),
    },
    HelpDoc {
        filename: "report.md",
        title: "Report",
        body: include_str!("../../../docs/user/report.md"),
    },
    HelpDoc {
        filename: "labels.md",
        title: "Labels & tickets",
        body: include_str!("../../../docs/user/labels.md"),
    },
    HelpDoc {
        filename: "machine.md",
        title: "Machine",
        body: include_str!("../../../docs/user/machine.md"),
    },
    HelpDoc {
        filename: "safety.md",
        title: "Safety",
        body: include_str!("../../../docs/user/safety.md"),
    },
    HelpDoc {
        filename: "settings.md",
        title: "Settings",
        body: include_str!("../../../docs/user/settings.md"),
    },
    HelpDoc {
        filename: "units.md",
        title: "Units",
        body: include_str!("../../../docs/user/units.md"),
    },
    HelpDoc {
        filename: "keyboard.md",
        title: "Keyboard shortcuts",
        body: include_str!("../../../docs/user/keyboard.md"),
    },
    HelpDoc {
        filename: "importing-rslaser-setup.md",
        title: "Importing Rslaser setup",
        body: include_str!("../../../docs/user/importing-rslaser-setup.md"),
    },
    HelpDoc {
        filename: "practice.md",
        title: "Practice",
        body: include_str!("../../../docs/user/practice.md"),
    },
    HelpDoc {
        filename: "automation.md",
        title: "Automation",
        body: include_str!("../../../docs/user/automation.md"),
    },
    HelpDoc {
        filename: "lan_monitor.md",
        title: "LAN monitor",
        body: include_str!("../../../docs/user/lan_monitor.md"),
    },
    HelpDoc {
        filename: "notifications.md",
        title: "Notifications",
        body: include_str!("../../../docs/user/notifications.md"),
    },
    HelpDoc {
        filename: "plugins.md",
        title: "Plugins",
        body: include_str!("../../../docs/user/plugins.md"),
    },
    HelpDoc {
        filename: "faq.md",
        title: "FAQ",
        body: include_str!("../../../docs/user/faq.md"),
    },
];

#[derive(Debug, Clone)]
pub struct HelpBrowser {
    pub open: bool,
    pub active_topic: String,
    pub markdown_source: String,
    pub search_query: String,
    pub history: Vec<String>,
    pub history_pos: usize,
}

impl Default for HelpBrowser {
    fn default() -> Self {
        Self {
            open: false,
            active_topic: HELP_DOCS[0].title.to_string(),
            markdown_source: HELP_DOCS[0].body.to_string(),
            search_query: String::new(),
            history: vec![HELP_DOCS[0].filename.to_string()],
            history_pos: 0,
        }
    }
}

impl HelpBrowser {
    pub const fn doc_count() -> usize {
        HELP_DOCS.len()
    }

    pub fn open_doc(&mut self, filename_or_title: &str) {
        let stripped = filename_or_title
            .split('#')
            .next()
            .unwrap_or(filename_or_title)
            .trim()
            .trim_start_matches("./")
            .trim_start_matches("docs/user/");
        let norm_lower = stripped.to_ascii_lowercase().replace('_', "-");
        let aliased = match norm_lower.as_str() {
            "shortcuts" | "keyboard" | "keyboard-shortcuts" | "hotkeys" | "shortcuts.md" => {
                "keyboard.md"
            }
            other => other,
        };
        let aliased_stem = aliased.strip_suffix(".md").unwrap_or(aliased);
        let Some(doc) = HELP_DOCS.iter().find(|d| {
            let df = d.filename.to_ascii_lowercase().replace('_', "-");
            let df_stem = df.strip_suffix(".md").unwrap_or(&df);
            df == aliased
                || df_stem == aliased_stem
                || d.filename.eq_ignore_ascii_case(stripped)
                || d.title.eq_ignore_ascii_case(stripped)
                || d.title.to_ascii_lowercase().replace(' ', "-") == aliased_stem
        }) else {
            return;
        };
        if self.history.get(self.history_pos).map(String::as_str) != Some(doc.filename) {
            self.history.truncate(self.history_pos + 1);
            self.history.push(doc.filename.to_string());
            self.history_pos = self.history.len() - 1;
        }
        self.active_topic = doc.title.to_string();
        self.markdown_source = doc.body.to_string();
    }

    pub fn go_back(&mut self) {
        if self.history_pos > 0 {
            self.history_pos -= 1;
            let fname = self.history[self.history_pos].clone();
            if let Some(doc) = HELP_DOCS.iter().find(|d| d.filename == fname) {
                self.active_topic = doc.title.to_string();
                self.markdown_source = doc.body.to_string();
            }
        }
    }

    pub fn go_forward(&mut self) {
        if self.history_pos + 1 < self.history.len() {
            self.history_pos += 1;
            let fname = self.history[self.history_pos].clone();
            if let Some(doc) = HELP_DOCS.iter().find(|d| d.filename == fname) {
                self.active_topic = doc.title.to_string();
                self.markdown_source = doc.body.to_string();
            }
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        let mut nav_target: Option<String> = None;

        let (def_sz, max_sz) = modal_bounds(ctx, vec2(840.0, 620.0));
        egui::Window::new(format!("Offline Help Browser ({} topics)", HELP_DOCS.len()))
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_size(def_sz)
            .max_size(max_sz)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let can_back = self.history_pos > 0;
                    let back_btn = ui
                        .add_enabled(can_back, egui::Button::new("Back"))
                        .on_disabled_hover_text("No earlier help topic in history");
                    back_btn.widget_info(|| WidgetInfo::labeled(Role::Button, can_back, "Back"));
                    if back_btn.clicked() {
                        self.go_back();
                    }

                    let can_fwd = self.history_pos + 1 < self.history.len();
                    let fwd_btn = ui
                        .add_enabled(can_fwd, egui::Button::new("Forward"))
                        .on_disabled_hover_text("No later help topic in history");
                    fwd_btn.widget_info(|| WidgetInfo::labeled(Role::Button, can_fwd, "Forward"));
                    if fwd_btn.clicked() {
                        self.go_forward();
                    }

                    ui.separator();
                    ui.label("Query:");
                    let search_edit = ui.add(
                        egui::TextEdit::singleline(&mut self.search_query)
                            .hint_text("Full-text search across all 23 offline user docs…")
                            .desired_width((ui.available_width() - 190.0).max(120.0)),
                    );
                    search_edit.widget_info(|| {
                        WidgetInfo::labeled(Role::TextInput, true, "Search help topics")
                    });
                });
                ui.separator();

                let q = self.search_query.trim().to_ascii_lowercase();
                let visible_docs: Vec<&HelpDoc> = HELP_DOCS
                    .iter()
                    .filter(|d| {
                        q.is_empty()
                            || d.title.to_ascii_lowercase().contains(&q)
                            || d.filename.to_ascii_lowercase().contains(&q)
                            || d.body.to_ascii_lowercase().contains(&q)
                    })
                    .collect();

                let body_h = (ui.available_height() - 44.0).max(200.0);
                let total_w = ui.available_width().max(320.0);
                let overhead = ui.spacing().item_spacing.x * 2.0 + 10.0;
                let left_w = ((total_w - overhead) * 0.25).clamp(155.0, 200.0);
                let right_w = (total_w - overhead - left_w).max(140.0);
                ui.allocate_ui_with_layout(
                    vec2(total_w, body_h),
                    Layout::left_to_right(Align::TOP),
                    |ui| {
                        // Left TOC listing all matching topics (all 23 visible by default)
                        ui.allocate_ui_with_layout(
                            vec2(left_w, body_h),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_max_width(left_w);
                                egui::ScrollArea::vertical()
                                    .id_salt("help_toc_scroll")
                                    .auto_shrink([false, false])
                                    .max_width(left_w)
                                    .max_height(body_h)
                                    .show(ui, |ui| {
                                        ui.set_max_width((left_w - 14.0).max(110.0));
                                        for doc in &visible_docs {
                                            let selected = self.active_topic == doc.title;
                                            if ui.selectable_label(selected, doc.title).clicked() {
                                                nav_target = Some(doc.filename.to_string());
                                            }
                                        }
                                        if visible_docs.is_empty() {
                                            ui.label(
                                                RichText::new("No matching topics").small().weak(),
                                            );
                                        }
                                    });
                            },
                        );
                        ui.separator();

                        // Right pane: rich Markdown renderer with clickable cross-topic links
                        ui.allocate_ui_with_layout(
                            vec2(right_w, body_h),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_max_width(right_w);
                                egui::ScrollArea::vertical()
                                    .id_salt("help_body_scroll")
                                    .auto_shrink([false, false])
                                    .max_width(right_w)
                                    .max_height(body_h)
                                    .show(ui, |ui| {
                                        ui.set_max_width((right_w - 14.0).max(120.0));
                                        if let Some(target) =
                                            render_markdown(ui, &self.markdown_source, &q)
                                        {
                                            nav_target = Some(target);
                                        }
                                    });
                            },
                        );
                    },
                );

                ui.separator();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(egui::Button::new("Close").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        self.open = false;
                    }
                });
            });

        if let Some(target) = nav_target {
            self.open_doc(&target);
        }
    }
}

fn sanitize_md_glyphs(md: &str) -> String {
    let mut out = String::with_capacity(md.len());
    for ch in md.chars() {
        match ch {
            '▶' => out.push_str(">"),
            '▲' => out.push('^'),
            '▾' => out.push('v'),
            '◆' | '●' | '★' => out.push('*'),
            '◌' => out.push('o'),
            '▤' | '▦' => out.push('#'),
            '⚙' => out.push_str("[gear]"),
            '⚠' => out.push_str("[!]"),
            '✎' => out.push_str("[edit]"),
            '✖' => out.push('x'),
            '🔧' => out.push_str("[tool]"),
            '⌃' => out.push_str("Ctrl+"),
            '⌘' => out.push_str("Cmd+"),
            '⌥' => out.push_str("Alt+"),
            '⌦' => out.push_str("Del"),
            '⌫' => out.push_str("Bksp"),
            '⇥' => out.push_str("Tab"),
            '⇧' => out.push_str("Shift+"),
            _ => out.push(ch),
        }
    }
    out
}

fn is_md_table_separator(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.contains('-') {
        return false;
    }
    let inner = trimmed.trim_start_matches('|').trim_end_matches('|');
    if inner.trim().is_empty() {
        return false;
    }
    inner.split('|').all(|cell| {
        let c = cell.trim();
        !c.is_empty() && c.chars().all(|ch| ch == '-' || ch == ':' || ch == ' ')
    })
}

fn split_md_table_row(line: &str) -> Vec<String> {
    let inner = line.trim().trim_start_matches('|').trim_end_matches('|');
    inner.split('|').map(|c| c.trim().to_string()).collect()
}

fn strip_inline_markers_simple(text: &str) -> String {
    text.replace("**", "").replace('`', "")
}

fn is_numbered_list_item(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim_start();
    let dot = trimmed.find(". ")?;
    let num = &trimmed[..dot];
    if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
        Some((num, &trimmed[dot + 2..]))
    } else {
        None
    }
}

fn render_markdown(ui: &mut egui::Ui, md: &str, query_lower: &str) -> Option<String> {
    let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
    let clean_md = sanitize_md_glyphs(md);
    let lines: Vec<&str> = clean_md.lines().collect();
    let mut clicked_link = None;
    let mut in_code_block = false;
    let mut i = 0usize;
    let mut table_id = 0usize;

    while i < lines.len() {
        let raw_line = lines[i];
        let trimmed = raw_line.trim_end();
        if trimmed.starts_with("```") {
            in_code_block = !in_code_block;
            i += 1;
            continue;
        }
        if in_code_block {
            ui.label(
                RichText::new(raw_line)
                    .monospace()
                    .small()
                    .color(tokens.text)
                    .background_color(tokens.alt_base),
            );
            i += 1;
            continue;
        }
        if trimmed.trim().is_empty() {
            ui.add_space(4.0);
            i += 1;
            continue;
        }
        // Markdown pipe table block: skip separator rows (`| --- | --- |`) and render in Grid
        if trimmed.trim_start().starts_with('|') {
            let mut rows: Vec<(bool, Vec<String>)> = Vec::new();
            let mut saw_separator = false;
            while i < lines.len() && lines[i].trim_start().starts_with('|') {
                let row_line = lines[i].trim();
                if is_md_table_separator(row_line) {
                    if let Some(prev) = rows.last_mut() {
                        prev.0 = true; // mark preceding row as header
                    }
                    saw_separator = true;
                } else {
                    rows.push((false, split_md_table_row(row_line)));
                }
                i += 1;
            }
            if !rows.is_empty() {
                if !saw_separator && rows.len() > 1 {
                    rows[0].0 = true;
                }
                let ncols = rows.iter().map(|(_, r)| r.len()).max().unwrap_or(1);
                table_id += 1;
                egui::Grid::new(("help_md_table", table_id))
                    .num_columns(ncols)
                    .striped(true)
                    .spacing(vec2(12.0, 4.0))
                    .show(ui, |ui| {
                        for (is_hdr, cells) in &rows {
                            for col_idx in 0..ncols {
                                let cell_txt = cells.get(col_idx).map(String::as_str).unwrap_or("");
                                if *is_hdr {
                                    ui.label(
                                        RichText::new(strip_inline_markers_simple(cell_txt))
                                            .strong(),
                                    );
                                } else if let Some(link) =
                                    render_inline_md(ui, cell_txt, query_lower)
                                {
                                    clicked_link = Some(link);
                                }
                            }
                            ui.end_row();
                        }
                    });
                ui.add_space(4.0);
            }
            continue;
        }
        if let Some(h1) = trimmed.strip_prefix("# ") {
            ui.heading(strip_inline_markers_simple(h1));
        } else if let Some(h2) = trimmed.strip_prefix("## ") {
            ui.add_space(4.0);
            ui.label(
                RichText::new(strip_inline_markers_simple(h2))
                    .strong()
                    .size(16.0),
            );
        } else if let Some(h3) = trimmed.strip_prefix("### ") {
            ui.label(
                RichText::new(strip_inline_markers_simple(h3))
                    .strong()
                    .size(14.0),
            );
        } else if let Some(h4) = trimmed.strip_prefix("#### ") {
            ui.label(
                RichText::new(strip_inline_markers_simple(h4))
                    .strong()
                    .size(13.0),
            );
        } else if let Some(bq) = trimmed.strip_prefix("> ") {
            egui::Frame::new()
                .fill(tokens.alt_base)
                .stroke(egui::Stroke::new(1.0, tokens.border))
                .inner_margin(egui::Margin::symmetric(8, 3))
                .show(ui, |ui| {
                    if let Some(link) = render_inline_md(ui, bq, query_lower) {
                        clicked_link = Some(link);
                    }
                });
        } else if let Some(item) = trimmed
            .trim_start()
            .strip_prefix("* ")
            .or_else(|| trimmed.trim_start().strip_prefix("- "))
        {
            ui.horizontal_wrapped(|ui| {
                ui.label("•");
                if let Some(link) = render_inline_md(ui, item, query_lower) {
                    clicked_link = Some(link);
                }
            });
        } else if let Some((num, item)) = is_numbered_list_item(trimmed) {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("{num}."));
                if let Some(link) = render_inline_md(ui, item, query_lower) {
                    clicked_link = Some(link);
                }
            });
        } else if let Some(link) = render_inline_md(ui, trimmed, query_lower) {
            clicked_link = Some(link);
        }
        i += 1;
    }
    clicked_link
}

enum InlineSpan {
    Plain(String),
    Bold(String),
    Italic(String),
    Code(String),
    Link { label: String, href: String },
}

fn parse_inline_md_spans(line: &str) -> Vec<InlineSpan> {
    let mut spans = Vec::new();
    let mut plain = String::new();
    let bytes = line.as_bytes();
    let mut i = 0usize;

    let flush_plain = |buf: &mut String, out: &mut Vec<InlineSpan>| {
        if !buf.is_empty() {
            out.push(InlineSpan::Plain(std::mem::take(buf)));
        }
    };

    while i < bytes.len() {
        // Inline code: `...`
        if bytes[i] == b'`'
            && let Some(end_rel) = line[i + 1..].find('`')
        {
            flush_plain(&mut plain, &mut spans);
            let content = &line[i + 1..i + 1 + end_rel];
            spans.push(InlineSpan::Code(content.to_string()));
            i += end_rel + 2;
            continue;
        }
        // Bold: **...**
        if bytes[i] == b'*'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'*'
            && let Some(end_rel) = line[i + 2..].find("**")
        {
            flush_plain(&mut plain, &mut spans);
            let content = strip_inline_markers_simple(&line[i + 2..i + 2 + end_rel]);
            spans.push(InlineSpan::Bold(content));
            i += end_rel + 4;
            continue;
        }
        // Link: [label](href)
        if bytes[i] == b'['
            && let Some(mid_rel) = line[i + 1..].find("](")
            && let Some(close_rel) = line[i + 1 + mid_rel + 2..].find(')')
        {
            flush_plain(&mut plain, &mut spans);
            let label = strip_inline_markers_simple(&line[i + 1..i + 1 + mid_rel]);
            let href_start = i + 1 + mid_rel + 2;
            let href = line[href_start..href_start + close_rel].to_string();
            spans.push(InlineSpan::Link { label, href });
            i = href_start + close_rel + 1;
            continue;
        }
        // Italic: *...*
        if bytes[i] == b'*'
            && i + 1 < bytes.len()
            && bytes[i + 1] != b' '
            && let Some(end_rel) = line[i + 1..].find('*')
            && end_rel > 0
        {
            flush_plain(&mut plain, &mut spans);
            let content = &line[i + 1..i + 1 + end_rel];
            spans.push(InlineSpan::Italic(content.to_string()));
            i += end_rel + 2;
            continue;
        }
        let ch = line[i..].chars().next().unwrap();
        plain.push(ch);
        i += ch.len_utf8();
    }
    flush_plain(&mut plain, &mut spans);
    spans
}

fn sanitize_help_glyphs(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '←' => out.push_str("<-"),
            '→' => out.push_str("->"),
            '↑' => out.push_str("Up"),
            '↓' => out.push_str("Down"),
            '↔' => out.push_str("<->"),
            '⇥' => out.push_str("Tab"),
            '⇧' => out.push_str("Shift"),
            '⌃' => out.push_str("Ctrl"),
            '⌘' => out.push_str("Cmd"),
            '⌥' => out.push_str("Opt"),
            '⌦' => out.push_str("Del"),
            '⌫' => out.push_str("Bksp"),
            '▶' | '▸' | '▾' | '▲' => out.push('>'),
            '★' => out.push('*'),
            '◆' | '◌' | '●' | '▤' | '▦' => out.push('o'),
            '⚙' | '✎' | '🔧' => out.push(' '),
            '✖' => out.push('x'),
            '⚠' => out.push('!'),
            '─' | '│' | '┌' | '┐' | '└' | '┘' | '├' | '┤' | '┬' => out.push('-'),
            '≤' => out.push_str("<="),
            '≥' => out.push_str(">="),
            '≈' => out.push('~'),
            'Δ' => out.push_str("Delta"),
            'α' => out.push_str("alpha"),
            '²' => out.push_str("^2"),
            '³' => out.push_str("^3"),
            other => out.push(other),
        }
    }
    out
}

fn render_inline_md(ui: &mut egui::Ui, line: &str, query_lower: &str) -> Option<String> {
    let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
    let clean_line = sanitize_help_glyphs(line);
    let highlight =
        !query_lower.is_empty() && clean_line.to_ascii_lowercase().contains(query_lower);
    let hl_bg = tokens.warning_fill;
    let hl_fg = tokens.on_warning;
    let code_bg = tokens.alt_base;
    let code_fg = tokens.text;
    let spans = parse_inline_md_spans(&clean_line);

    if spans.len() == 1
        && let InlineSpan::Plain(ref txt) = spans[0]
    {
        let rt = RichText::new(txt);
        let rt = if highlight {
            rt.strong().color(hl_fg).background_color(hl_bg)
        } else {
            rt
        };
        ui.label(rt);
        return None;
    }

    let mut clicked = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for sp in spans {
            match sp {
                InlineSpan::Plain(txt) => {
                    let rt = RichText::new(txt);
                    ui.label(if highlight {
                        rt.color(hl_fg).background_color(hl_bg)
                    } else {
                        rt
                    });
                }
                InlineSpan::Bold(txt) => {
                    let rt = RichText::new(txt).strong();
                    ui.label(if highlight {
                        rt.color(hl_fg).background_color(hl_bg)
                    } else {
                        rt
                    });
                }
                InlineSpan::Italic(txt) => {
                    let rt = RichText::new(txt).italics();
                    ui.label(if highlight {
                        rt.color(hl_fg).background_color(hl_bg)
                    } else {
                        rt
                    });
                }
                InlineSpan::Code(txt) => {
                    ui.label(
                        RichText::new(format!(" {txt} "))
                            .monospace()
                            .small()
                            .color(code_fg)
                            .background_color(code_bg),
                    );
                }
                InlineSpan::Link { label, href } => {
                    if href.contains(".md") {
                        let lbl_for_ak = format!("See topic: {label}");
                        let resp = ui.link(label);
                        resp.widget_info(move || {
                            WidgetInfo::labeled(Role::Link, true, lbl_for_ak.clone())
                        });
                        if resp.clicked() {
                            clicked = Some(href);
                        }
                    } else {
                        ui.label(RichText::new(label).underline());
                    }
                }
            }
        }
    });
    clicked
}

// =============================================================================
// Dedicated AboutDialog, UnsavedChangesDialog & LogViewerDialog
// =============================================================================

/// Dedicated About modal (`ActiveModal::About`), distinct from `HelpBrowser`.
#[derive(Debug, Clone, Default)]
pub struct AboutDialog {
    pub open: bool,
}

impl AboutDialog {
    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        let (def_sz, max_sz) = modal_bounds(ctx, vec2(460.0, 290.0));
        egui::Window::new("About rslaser")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_size(def_sz)
            .max_size(max_sz)
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.heading("rslaser v0.1.0");
                    ui.label(
                        RichText::new("100% Pure-Rust CAD/CAM & Multi-Machine Laser Control Suite")
                            .strong(),
                    );
                    ui.add_space(6.0);
                    ui.label(RichText::new("License: MIT").small().weak());
                });
                ui.separator();
                ui.label("Architecture & pure-Rust credits:");
                ui.label(
                    RichText::new(
                        "• UI shell: egui / eframe 0.38 with Tabler SVG icon rasterization\n\
                         • 2D rendering & geometry: tiny-skia, usvg, kurbo, earcutr\n\
                         • Nesting engine: jagua-rs & FFT bottom-left-fill\n\
                         • Storage & reports: pure-Rust JSONL ledger, PDF 1.4, bundled SQLite\n\
                         • Safety chrome: ISA-101 banners, Esc/F12 halt, dead-man jog",
                    )
                    .small(),
                );
                ui.separator();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(egui::Button::new("Close").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        self.open = false;
                    }
                });
            });
    }
}

/// Decision returned by [`UnsavedChangesDialog::show`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsavedDecision {
    Save,
    Discard,
    Cancel,
}

/// Confirmation prompt before wiping/replacing a dirty document (`ActiveModal::UnsavedChanges`).
#[derive(Debug, Clone)]
pub struct UnsavedChangesDialog {
    pub open: bool,
    pub document_name: String,
    pub prompt: String,
}

impl Default for UnsavedChangesDialog {
    fn default() -> Self {
        Self {
            open: false,
            document_name: "Untitled".to_string(),
            prompt: "You have unsaved changes. Do you want to save them before continuing?"
                .to_string(),
        }
    }
}

impl UnsavedChangesDialog {
    pub fn show(&mut self, ctx: &egui::Context) -> Option<UnsavedDecision> {
        if !self.open {
            return None;
        }
        let mut decision = None;
        let (def_sz, max_sz) = modal_bounds(ctx, vec2(420.0, 160.0));
        egui::Window::new("Unsaved Changes")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_size(def_sz)
            .max_size(max_sz)
            .show(ctx, |ui| {
                ui.strong(format!("Save changes to '{}'?", self.document_name));
                ui.add_space(4.0);
                ui.label(&self.prompt);
                ui.separator();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new("Save Changes")
                                .min_size(vec2(104.0, MODAL_BTN_HEIGHT)),
                        )
                        .clicked()
                    {
                        decision = Some(UnsavedDecision::Save);
                        self.open = false;
                    }
                    if ui
                        .add(egui::Button::new("Don't Save").min_size(vec2(92.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        decision = Some(UnsavedDecision::Discard);
                        self.open = false;
                    }
                    if ui
                        .add(egui::Button::new("Cancel").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        decision = Some(UnsavedDecision::Cancel);
                        self.open = false;
                    }
                });
            });
        decision
    }
}

/// Filterable application & machine log viewer (`ActiveModal::LogViewer` / `diag.log`).
#[derive(Debug, Clone, Default)]
pub struct LogViewerDialog {
    pub open: bool,
    pub filter: String,
}

impl LogViewerDialog {
    pub fn show(&mut self, ctx: &egui::Context, log_lines: &mut Vec<String>) {
        if !self.open {
            return;
        }
        let q = self.filter.trim().to_ascii_lowercase();
        let filtered: Vec<String> = log_lines
            .iter()
            .filter(|l| q.is_empty() || l.to_ascii_lowercase().contains(&q))
            .cloned()
            .collect();
        let mut do_clear = false;
        let (def_sz, max_sz) = modal_bounds(ctx, vec2(720.0, 440.0));
        egui::Window::new("Application & Machine Logs")
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_size(def_sz)
            .max_size(max_sz)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Filter:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.filter)
                            .hint_text("Filter log lines…")
                            .desired_width((ui.available_width() - 220.0).max(140.0)),
                    );
                    if ui
                        .add(egui::Button::new("Copy").min_size(vec2(0.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        ctx.copy_text(filtered.join("\n"));
                    }
                    if ui
                        .add(egui::Button::new("Clear").min_size(vec2(0.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        do_clear = true;
                    }
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .id_salt("log_viewer_scroll")
                    .max_height((ui.available_height() - 48.0).max(120.0))
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        if filtered.is_empty() {
                            ui.label(RichText::new("No matching log entries.").small().weak());
                        } else {
                            for line in &filtered {
                                ui.label(RichText::new(line).monospace().small());
                            }
                        }
                    });
                ui.separator();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(egui::Button::new("Close").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                        .clicked()
                    {
                        self.open = false;
                    }
                });
            });
        if do_clear {
            log_lines.clear();
        }
    }
}

// =============================================================================
// LeadLinesDialog (Lead-In / Lead-Out Settings with live LeadDiagram preview)
// =============================================================================

#[derive(Debug, Clone)]
pub enum LeadLinesAction {
    None,
    Apply {
        lead_in: rslaser_model::LeadParams,
        lead_out: rslaser_model::LeadParams,
        selected_only: bool,
        closed_only: bool,
        target_outers: bool,
        target_holes: bool,
        small_hole_max_mm: Option<f64>,
        small_hole_lead_len_mm: f64,
    },
    Clear {
        selected_only: bool,
    },
    Close,
}

#[derive(Debug, Clone)]
pub struct LeadLinesDialog {
    pub open: bool,
    pub lead_in: LeadParams,
    pub lead_out: LeadParams,
    pub selected_only: bool,
    /// `0` = All contours, `1` = Outer contours only, `2` = Inner holes only.
    pub contour_scope: u8,
    pub closed_only: bool,
    pub shrink_small_holes: bool,
    pub small_hole_max_mm: f64,
    pub small_hole_lead_len_mm: f64,
    pub preview_inside: bool,
    pub selected_count: usize,
    pub total_parts: usize,
    /// When `true`, applying/clearing leads targets `nest_job.parts` instead of `document.parts`.
    pub target_nest: bool,
}

impl Default for LeadLinesDialog {
    fn default() -> Self {
        Self {
            open: false,
            lead_in: LeadParams {
                kind: 1,
                angle_deg: 45.0,
                length: 3.0,
                radius: 1.0,
                at_corner: false,
            },
            lead_out: LeadParams {
                kind: 0,
                angle_deg: 45.0,
                length: 2.0,
                radius: 1.0,
                at_corner: false,
            },
            selected_only: true,
            contour_scope: 0,
            closed_only: true,
            shrink_small_holes: false,
            small_hole_max_mm: 10.0,
            small_hole_lead_len_mm: 1.5,
            preview_inside: false,
            selected_count: 0,
            total_parts: 0,
            target_nest: false,
        }
    }
}

fn lead_kind_label(kind: i32) -> &'static str {
    match kind {
        0 => "None",
        1 => "Line",
        2 => "Arc",
        _ => "Line+Arc",
    }
}

fn render_lead_params_grid(
    ui: &mut egui::Ui,
    id_salt: &str,
    params: &mut LeadParams,
    len_fac: f64,
    len_unit: &str,
) {
    let has_lead = params.kind != 0;
    let uses_angle = has_lead;
    let uses_radius = params.kind == 2 || params.kind == 3;
    let suffix = format!(" {len_unit}");

    ui.push_id(id_salt, |ui| {
        egui::Grid::new(id_salt)
            .num_columns(2)
            .spacing(vec2(12.0, 6.0))
            .show(ui, |ui| {
                ui.label("Type:");
                ui.horizontal_wrapped(|ui| {
                    for (k, lbl) in [(0, "None"), (1, "Line"), (2, "Arc"), (3, "Line+Arc")] {
                        if ui.selectable_label(params.kind == k, lbl).clicked() {
                            params.kind = k;
                        }
                    }
                });
                ui.end_row();

                ui.label("Length:");
                let mut disp_len = params.length * len_fac;
                let len_r = ui.add_enabled(
                    has_lead,
                    egui::DragValue::new(&mut disp_len)
                        .range(0.0..=(100.0 * len_fac))
                        .speed(0.1 * len_fac)
                        .suffix(&suffix),
                );
                if len_r.changed() {
                    params.length = (disp_len / len_fac).max(0.0);
                }
                ui.end_row();

                ui.label("Angle (°):");
                ui.add_enabled(
                    uses_angle,
                    egui::DragValue::new(&mut params.angle_deg)
                        .range(0.0..=180.0)
                        .speed(1.0)
                        .suffix("°"),
                );
                ui.end_row();

                ui.label("Radius:");
                let mut disp_rad = params.radius * len_fac;
                let rad_r = ui.add_enabled(
                    uses_radius,
                    egui::DragValue::new(&mut disp_rad)
                        .range((0.05 * len_fac)..=(100.0 * len_fac))
                        .speed(0.1 * len_fac)
                        .suffix(&suffix),
                );
                if rad_r.changed() {
                    params.radius = (disp_rad / len_fac).max(0.05);
                }
                ui.end_row();
            });
    });
}

impl LeadLinesDialog {
    /// Seed the dialog from the document's selected parts (falling back to the first part or defaults).
    pub fn open_from_document(&mut self, doc: &Document, selected: &[usize]) {
        self.open = true;
        self.target_nest = false;
        self.total_parts = doc.parts.len();
        let first_sel = selected.iter().copied().find(|&i| i < doc.parts.len());
        self.selected_count = selected.iter().filter(|&&i| i < doc.parts.len()).count();
        self.selected_only = self.selected_count > 0;
        let sample_part = first_sel
            .and_then(|i| doc.parts.get(i))
            .or_else(|| doc.parts.first());
        self.seed_from_sample_part(sample_part);
    }

    /// Seed the dialog directly from `nest_job.parts` so operators working in **Nest** can
    /// configure Line / Arc / Line+Arc leads even when `Design` `document.parts` is empty.
    pub fn open_from_nest_parts(
        &mut self,
        nest_parts: &[rslaser_nest::NestPart],
        selected_row: Option<usize>,
    ) {
        self.open = true;
        self.target_nest = true;
        self.total_parts = nest_parts.len();
        let valid_sel = selected_row.filter(|&i| i < nest_parts.len());
        self.selected_count = usize::from(valid_sel.is_some());
        self.selected_only = self.selected_count > 0;
        let sample_part = valid_sel
            .and_then(|i| nest_parts.get(i))
            .or_else(|| nest_parts.first())
            .and_then(|np| np.parts.first());
        self.seed_from_sample_part(sample_part);
    }

    fn seed_from_sample_part(&mut self, sample_part: Option<&rslaser_model::Part>) {
        if let Some(part) = sample_part {
            self.lead_in = part.craft.lead_in;
            self.lead_out = part.craft.lead_out;
            if self.lead_in.length < 0.05 && self.lead_in.kind == 0 {
                self.lead_in.length = 3.0;
                self.lead_in.angle_deg = 45.0;
            }
            if self.lead_out.length < 0.05 && self.lead_out.kind == 0 {
                self.lead_out.length = 2.0;
                self.lead_out.angle_deg = 45.0;
            }
            if self.lead_in.radius < 0.05 {
                self.lead_in.radius = 1.0;
            }
            if self.lead_out.radius < 0.05 {
                self.lead_out.radius = 1.0;
            }
        } else {
            self.lead_in = LeadParams {
                kind: 1,
                angle_deg: 45.0,
                length: 3.0,
                radius: 1.0,
                at_corner: false,
            };
            self.lead_out = LeadParams {
                kind: 0,
                angle_deg: 45.0,
                length: 2.0,
                radius: 1.0,
                at_corner: false,
            };
        }
    }

    /// Render the interactive Lead-In / Lead-Out Settings dialog with live `LeadDiagram` preview.
    pub fn show_interactive(
        &mut self,
        ctx: &egui::Context,
        units: &UnitsConfig,
    ) -> LeadLinesAction {
        if !self.open {
            return LeadLinesAction::None;
        }
        let mut action = LeadLinesAction::None;
        let (len_fac, len_unit) = if units.length.eq_ignore_ascii_case("in") {
            (1.0 / 25.4, "in")
        } else {
            (1.0, "mm")
        };
        let suffix = format!(" {len_unit}");
        let (def_sz, max_sz) = modal_bounds(ctx, vec2(760.0, 520.0));

        egui::Window::new("Lead-In / Lead-Out Settings")
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_size(def_sz)
            .min_size(vec2(560.0_f32.min(max_sz.x), 400.0_f32.min(max_sz.y)))
            .max_size(max_sz)
            .show(ctx, |ui| {
                let body_h = (ui.available_height() - 48.0).clamp(200.0, 580.0);
                let total_w = ui.available_width().max(320.0);
                let overhead = ui.spacing().item_spacing.x * 2.0 + 10.0;
                let left_w = ((total_w - overhead) * 0.56).clamp(240.0, 440.0);
                let right_w = (total_w - overhead - left_w).max(180.0);

                ui.allocate_ui_with_layout(
                    vec2(total_w, body_h),
                    Layout::left_to_right(Align::TOP),
                    |ui| {
                        // Left column: Scope, Lead-In, Lead-Out, Small Holes
                        ui.allocate_ui_with_layout(
                            vec2(left_w, body_h),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_max_width(left_w);
                                egui::ScrollArea::vertical()
                                    .id_salt("lead_lines_controls_scroll")
                                    .auto_shrink([false, false])
                                    .max_width(left_w)
                                    .max_height(body_h)
                                    .show(ui, |ui| {
                                        ui.set_max_width((left_w - 14.0).max(180.0));

                                        let scope_cell_max_w = (left_w - 96.0).max(140.0);
                                        ui.strong("Scope");
                                        egui::Grid::new("lead_scope_grid")
                                            .num_columns(2)
                                            .max_col_width(scope_cell_max_w)
                                            .spacing(vec2(12.0, 6.0))
                                            .show(ui, |ui| {
                                                ui.label("Apply to:");
                                                ui.horizontal_wrapped(|ui| {
                                                    ui.set_max_width(scope_cell_max_w);
                                                    let sel_lbl = if self.selected_count > 0 {
                                                        format!(
                                                            "Selected ({})",
                                                            self.selected_count
                                                        )
                                                    } else {
                                                        "Selected".to_string()
                                                    };
                                                    if ui
                                                        .selectable_label(
                                                            self.selected_only,
                                                            sel_lbl,
                                                        )
                                                        .clicked()
                                                    {
                                                        self.selected_only = true;
                                                    }
                                                    let all_lbl = if self.total_parts > 0 {
                                                        format!("All ({})", self.total_parts)
                                                    } else {
                                                        "All".to_string()
                                                    };
                                                    if ui
                                                        .selectable_label(
                                                            !self.selected_only,
                                                            all_lbl,
                                                        )
                                                        .clicked()
                                                    {
                                                        self.selected_only = false;
                                                    }
                                                });
                                                ui.end_row();

                                                ui.label("Contours:");
                                                ui.horizontal_wrapped(|ui| {
                                                    ui.set_max_width(scope_cell_max_w);
                                                    for (code, lbl) in [
                                                        (0u8, "All"),
                                                        (1, "Outer"),
                                                        (2, "Holes"),
                                                    ] {
                                                        if ui
                                                            .selectable_label(
                                                                self.contour_scope == code,
                                                                lbl,
                                                            )
                                                            .clicked()
                                                        {
                                                            self.contour_scope = code;
                                                        }
                                                    }
                                                });
                                                ui.end_row();
                                            });
                                        ui.checkbox(
                                            &mut self.closed_only,
                                            "Closed contours only",
                                        );

                                        ui.separator();
                                        ui.strong("Lead-In");
                                        render_lead_params_grid(
                                            ui,
                                            "lead_in_params_grid",
                                            &mut self.lead_in,
                                            len_fac,
                                            len_unit,
                                        );

                                        ui.separator();
                                        ui.strong("Lead-Out");
                                        render_lead_params_grid(
                                            ui,
                                            "lead_out_params_grid",
                                            &mut self.lead_out,
                                            len_fac,
                                            len_unit,
                                        );

                                        ui.separator();
                                        ui.strong("Small Holes");
                                        ui.checkbox(
                                            &mut self.shrink_small_holes,
                                            "Shrink leads on small holes",
                                        );
                                        egui::Grid::new("lead_small_holes_grid")
                                            .num_columns(2)
                                            .spacing(vec2(12.0, 6.0))
                                            .show(ui, |ui| {
                                                ui.label("Max hole size:");
                                                let mut max_disp = self.small_hole_max_mm * len_fac;
                                                let mr = ui.add_enabled(
                                                    self.shrink_small_holes,
                                                    egui::DragValue::new(&mut max_disp)
                                                        .range((0.5 * len_fac)..=(200.0 * len_fac))
                                                        .speed(0.5 * len_fac)
                                                        .suffix(&suffix),
                                                );
                                                if mr.changed() {
                                                    self.small_hole_max_mm =
                                                        (max_disp / len_fac).max(0.5);
                                                }
                                                ui.end_row();

                                                ui.label("Hole lead length:");
                                                let mut hole_len_disp =
                                                    self.small_hole_lead_len_mm * len_fac;
                                                let hr = ui.add_enabled(
                                                    self.shrink_small_holes,
                                                    egui::DragValue::new(&mut hole_len_disp)
                                                        .range(0.0..=(50.0 * len_fac))
                                                        .speed(0.1 * len_fac)
                                                        .suffix(&suffix),
                                                );
                                                if hr.changed() {
                                                    self.small_hole_lead_len_mm =
                                                        (hole_len_disp / len_fac).max(0.0);
                                                }
                                                ui.end_row();
                                            });
                                    });
                            },
                        );

                        ui.separator();

                        // Right column: Live LeadDiagram preview + Outer / Inner hole toggle
                        ui.allocate_ui_with_layout(
                            vec2(right_w, body_h),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_max_width(right_w);
                                ui.strong("Live Preview");
                                ui.horizontal_wrapped(|ui| {
                                    if ui
                                        .selectable_label(!self.preview_inside, "Outer")
                                        .clicked()
                                    {
                                        self.preview_inside = false;
                                    }
                                    if ui
                                        .selectable_label(self.preview_inside, "Inner hole")
                                        .clicked()
                                    {
                                        self.preview_inside = true;
                                    }
                                });
                                let mut diagram = LeadDiagram {
                                    inside: self.preview_inside,
                                    ..LeadDiagram::default()
                                };
                                diagram.set_leads(&self.lead_in, &self.lead_out);
                                diagram.show(ui);
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new(format!(
                                        "Lead-In: {} ({:.2} {len_unit}, {:.0}°, R {:.2} {len_unit})",
                                        lead_kind_label(self.lead_in.kind),
                                        self.lead_in.length * len_fac,
                                        self.lead_in.angle_deg,
                                        self.lead_in.radius * len_fac,
                                    ))
                                    .small()
                                    .weak(),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "Lead-Out: {} ({:.2} {len_unit}, {:.0}°, R {:.2} {len_unit})",
                                        lead_kind_label(self.lead_out.kind),
                                        self.lead_out.length * len_fac,
                                        self.lead_out.angle_deg,
                                        self.lead_out.radius * len_fac,
                                    ))
                                    .small()
                                    .weak(),
                                );
                                if self.shrink_small_holes {
                                    ui.label(
                                        RichText::new(format!(
                                            "Small holes <= {:.1} {len_unit} -> {:.2} {len_unit}",
                                            self.small_hole_max_mm * len_fac,
                                            self.small_hole_lead_len_mm * len_fac,
                                        ))
                                        .small()
                                        .weak(),
                                    );
                                }
                            },
                        );
                    },
                );

                ui.separator();
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new("Clear Leads").min_size(vec2(92.0, MODAL_BTN_HEIGHT)),
                        )
                        .clicked()
                    {
                        action = LeadLinesAction::Clear {
                            selected_only: self.selected_only,
                        };
                        self.open = false;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let apply_btn = egui::Button::new(
                            RichText::new("Apply Leads").strong().color(Color32::WHITE),
                        )
                        .fill(Color32::from_rgb(0x00, 0x79, 0x6B))
                        .min_size(vec2(102.0, MODAL_BTN_HEIGHT));
                        if ui.add(apply_btn).clicked() {
                            action = LeadLinesAction::Apply {
                                lead_in: self.lead_in,
                                lead_out: self.lead_out,
                                selected_only: self.selected_only,
                                closed_only: self.closed_only,
                                target_outers: self.contour_scope != 2,
                                target_holes: self.contour_scope != 1,
                                small_hole_max_mm: self
                                    .shrink_small_holes
                                    .then_some(self.small_hole_max_mm),
                                small_hole_lead_len_mm: self.small_hole_lead_len_mm,
                            };
                            self.open = false;
                        }
                        if ui
                            .add(egui::Button::new("Cancel").min_size(vec2(76.0, MODAL_BTN_HEIGHT)))
                            .clicked()
                        {
                            action = LeadLinesAction::Close;
                            self.open = false;
                        }
                    });
                });
            });

        action
    }
}

// =============================================================================
// ActiveModal & DialogState
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveModal {
    None,
    Settings,
    Wizard(WizardKind),
    Bitmap,
    ImportReview,
    LeadLines,
    PluginManager,
    PluginWorkspace {
        plugin_id: String,
        workspace_id: String,
    },
    Help,
    About,
    UnsavedChanges,
    LogViewer,
    Practice,
    SafetyIo,
    ApiSettings,
    NotifySettings,
    DiagBundle,
    DiagProgram(DiagProgramKind),
    SettingsImport,
    TechCompare,
}

#[derive(Debug, Clone)]
pub struct DialogState {
    pub active_modal: ActiveModal,
    pub settings: SettingsDialog,
    pub wizards: Vec<WizardDialog>,
    pub bitmap: BitmapDialog,
    pub import_review: ImportReviewDialog,
    pub lead_lines: LeadLinesDialog,
    pub plugins: PluginManagerDialog,
    pub help: HelpBrowser,
    pub about: AboutDialog,
    pub unsaved_changes: UnsavedChangesDialog,
    pub log_viewer: LogViewerDialog,
    pub practice: PracticeCoachDialog,
    pub safety_io: SafetyIoDialog,
    pub api_settings: ApiSettingsDialog,
    pub notify_settings: NotifyDialog,
    pub diag_bundle: BundleDialog,
    pub diag_program: DiagProgramDialog,
    pub settings_import: SettingsImportDialog,
}

impl Default for DialogState {
    fn default() -> Self {
        Self {
            active_modal: ActiveModal::None,
            settings: SettingsDialog::default(),
            wizards: WizardKind::ALL
                .iter()
                .map(|&k| WizardDialog::new(k))
                .collect(),
            bitmap: BitmapDialog::default(),
            import_review: ImportReviewDialog::default(),
            lead_lines: LeadLinesDialog::default(),
            plugins: PluginManagerDialog::default(),
            help: HelpBrowser::default(),
            about: AboutDialog::default(),
            unsaved_changes: UnsavedChangesDialog::default(),
            log_viewer: LogViewerDialog::default(),
            practice: PracticeCoachDialog::default(),
            safety_io: SafetyIoDialog::default(),
            api_settings: ApiSettingsDialog::default(),
            notify_settings: NotifyDialog::default(),
            diag_bundle: BundleDialog::default(),
            diag_program: DiagProgramDialog::default(),
            settings_import: SettingsImportDialog::default(),
        }
    }
}
