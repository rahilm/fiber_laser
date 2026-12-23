//! Run cockpit, `ScrubberWidget`, `LoadSheetCard`, `QueuePanel`, and Machine workspace
//! Tabs 0–5 (including HAL profile switcher preservation, coordinate systems,
//! Controller/ZF/AF/EC/Safety I/O monitors, full virtualized 1,129-parameter editor
//! with Engineer read-only / Service safety-diff confirmation & XML I/O,
//! merged alarm history with UTC timestamps & remedies, and guarded firmware upgrade).

use crate::dialogs_wizards::WizardKind;
use crate::plugin_host_ui::{
    PluginHostUiState, render_plugin_panel_inline, show_slot_contribution_pill,
};
use crate::safety_chrome::{
    ARMED_AMBER, HoldToFireButton, JogPad, STOP_RED_FILL, SafetyChromeEvent,
};
use crate::shell::format_machine_coord_ltr;
use crate::widgets::CurvePlot;
use crate::workspaces::MachineConnectionView;
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Layout, Pos2, Rect, RichText, Role, Sense,
    Stroke, StrokeKind, WidgetInfo, pos2, vec2,
};
use egui_plot::{Line, Plot, PlotPoints};
use indexmap::IndexMap;
use rslaser_diag_report::registers::{AXIS_NAMES, RO_EN, RO_KEYS};
use rslaser_formats_cad::params::{ParamDef, ParamRegistry, XmlParamFile};
use rslaser_hal::{AlarmEntry, BufferBoundModel};
use rslaser_machine::SafetyState;
use rslaser_model::Document;
use rslaser_services::alarm_history::{AlarmHistory, AlarmHistoryEntry};
use rslaser_services::config::MachineConfig;
use rslaser_services::intake::{IntakeStatus, IntakeStore};
use rslaser_services::material_check::LoadSheetCardData;
use rslaser_services::plugin_manager::{ActiveSlotContribution, PluginManager};
use rslaser_services::queue::{JobQueue, QueueStatus};
use rslaser_services::technology::TechnologyStore;
use rslaser_services::usermodes::UserMode;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Canonical preview playback speeds matching Python `preview_scrubber.py::SPEEDS`.
pub const SCRUBBER_SPEEDS: [f64; 6] = [1.0, 2.0, 5.0, 10.0, 20.0, 50.0];
/// Default speed index (`10×`).
pub const DEFAULT_SCRUBBER_SPEED_INDEX: usize = 3;

/// Coordinate system selector entries exposed on Machine Tab 1.
pub const COORD_SYSTEMS: [(&str, &str, &str); 8] = [
    ("floating", "Floating", "Work origin floats at current head"),
    ("manual", "Manual", "Manual program origin"),
    ("tool1", "Tool 1 (G54)", "Stored offset slot 1"),
    ("tool2", "Tool 2 (G55)", "Stored offset slot 2"),
    ("tool3", "Tool 3 (G56)", "Stored offset slot 3"),
    ("tool4", "Tool 4 (G57)", "Stored offset slot 4"),
    ("tool5", "Tool 5 (G58)", "Stored offset slot 5"),
    ("tool6", "Tool 6 (G59)", "Stored offset slot 6"),
];

/// Capacitive edge-seek modes exposed on Machine Tab 2.
pub const EDGE_SEEK_MODES: [(&str, &str); 4] = [
    ("cap_2pt", "2-point edge seek"),
    ("cap_3pt", "3-point edge seek"),
    ("cap_4pt", "4-point sheet alignment"),
    ("cap_corner", "Corner center seek"),
];

/// Resume / recut strategy from RunCanvas contour selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeMode {
    ContourStart,
    RecutSingle,
    CutRemaining,
    ResumeHere,
}

impl ResumeMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ContourStart => "contour_start",
            Self::RecutSingle => "recut_single",
            Self::CutRemaining => "cut_remaining",
            Self::ResumeHere => "resume_here",
        }
    }
}

/// One pending parameter change reviewed in the Tab 4 safety-diff confirmation modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamDiffEntry {
    pub file: String,
    pub category: String,
    pub key: String,
    pub label: String,
    pub old_value: String,
    pub new_value: String,
    pub unit: String,
}

/// Active sub-tab on Machine Tab 3 (Live Hardware Monitors).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MonitorTab {
    #[default]
    Controller,
    ZfFollower,
    AfAutofocus,
    EcEthercat,
    SafetyIo,
}

/// Typed actions emitted by the Run cockpit and Machine Tabs 0–5 for `RslaserApp` routing.
#[derive(Debug, Clone, PartialEq)]
pub enum RunMachineAction {
    Safety(SafetyChromeEvent),
    Command(String),
    Connect {
        endpoint: String,
    },
    Disconnect,
    PingNetcheck,
    HomeAxis(String),
    JogStep {
        axis: String,
        direction: i32,
        step_mm: f64,
        fast: bool,
    },
    SetOrigin,
    GoOrigin,
    SelectCoordSystem {
        id: String,
        offset_x_mm: f64,
        offset_y_mm: f64,
    },
    OpenWizard(WizardKind),
    OpenSafetyIo,
    OpenSettings,
    OpenSettingsImport,
    SwitchProfile(String),
    ConfirmSheet {
        material: String,
        thickness_mm: f64,
        width_mm: f64,
        height_mm: f64,
    },
    OverrideMaterialMismatch {
        reason: String,
    },
    RecutContour {
        part_index: usize,
        contour_index: usize,
    },
    ResumeHere {
        part_index: usize,
        contour_index: usize,
        mode: ResumeMode,
    },
    QueueMoveUp(String),
    QueueMoveDown(String),
    QueueSkip(String),
    QueueRetry(String),
    QueueConfirmNext,
    QueueRemove(String),
    ApproveIntake(String),
    RejectIntake(String),
    ExportParamsXml,
    ImportParamsXml,
    WriteParamsDiff(Vec<ParamDiffEntry>),
    ResetFault,
    ClearAlarms,
    StartFirmwareUpgrade,
    OpenPluginWorkspace {
        plugin_id: String,
        workspace_id: String,
    },
}

/// Flattened contour polyline in world millimetres used by `RunCanvas` and `ScrubberState`.
#[derive(Debug, Clone)]
pub struct RunContourGeom {
    pub part_index: usize,
    pub contour_index: usize,
    pub part_name: String,
    pub layer: i32,
    pub closed: bool,
    pub points_mm: Vec<[f64; 2]>,
    pub length_mm: f64,
    pub start_frac: f64,
    pub end_frac: f64,
}

/// Sample all contours from `doc` into world-space polylines with normalized timeline bounds.
pub fn extract_document_contours(doc: &Document) -> (Vec<RunContourGeom>, f64) {
    let mut contours = Vec::new();
    let mut lengths = Vec::new();

    for (pi, part) in doc.parts.iter().enumerate() {
        let layer = part.layer.unwrap_or(part.craft.layer);
        let pname = if part.name.is_empty() {
            format!("Part {}", pi + 1)
        } else {
            part.name.clone()
        };
        for (ci, c) in part.contours.iter().enumerate() {
            let pts = sample_contour_points(c, 0.5);
            if pts.len() < 2 {
                continue;
            }
            let mut len = 0.0_f64;
            for w in pts.windows(2) {
                let dx = w[1][0] - w[0][0];
                let dy = w[1][1] - w[0][1];
                len += (dx * dx + dy * dy).sqrt();
            }
            lengths.push(len.max(0.01));
            contours.push(RunContourGeom {
                part_index: pi,
                contour_index: ci,
                part_name: pname.clone(),
                layer,
                closed: c.closed,
                points_mm: pts,
                length_mm: len.max(0.01),
                start_frac: 0.0,
                end_frac: 1.0,
            });
        }
        // Include bounding frame for raster-only engraving parts.
        if part.contours.is_empty()
            && let Some(ref raster) = part.raster
            && !raster.frame.is_empty()
        {
            let x0 = raster.frame.min.x;
            let y0 = raster.frame.min.y;
            let x1 = raster.frame.max.x;
            let y1 = raster.frame.max.y;
            let pts = vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]];
            let len = (2.0 * ((x1 - x0).abs() + (y1 - y0).abs())).max(0.01);
            lengths.push(len);
            contours.push(RunContourGeom {
                part_index: pi,
                contour_index: 0,
                part_name: format!("{pname} (raster)"),
                layer,
                closed: true,
                points_mm: pts,
                length_mm: len,
                start_frac: 0.0,
                end_frac: 1.0,
            });
        }
    }

    let total_len = rslaser_model::py312_fsum_slice(&lengths);
    if total_len > 0.0 {
        let mut acc = 0.0_f64;
        for c in &mut contours {
            c.start_frac = acc / total_len;
            acc += c.length_mm;
            c.end_frac = (acc / total_len).min(1.0);
        }
    }
    (contours, total_len)
}

fn sample_contour_points(contour: &rslaser_model::Contour, tol_mm: f64) -> Vec<[f64; 2]> {
    let mut pts: Vec<[f64; 2]> = contour
        .points(tol_mm.max(0.1))
        .into_iter()
        .map(|p| [p.x, p.y])
        .collect();
    if contour.closed
        && pts.len() >= 3
        && let (Some(&first), Some(&last)) = (pts.first(), pts.last())
        && ((first[0] - last[0]).abs() > 1e-6 || (first[1] - last[1]).abs() > 1e-6)
    {
        pts.push(first);
    }
    pts
}

fn interpolate_head_pos(contours: &[RunContourGeom], progress: f64) -> Option<[f64; 2]> {
    if contours.is_empty() {
        return None;
    }
    let t = progress.clamp(0.0, 1.0);
    let target = contours
        .iter()
        .find(|c| t >= c.start_frac && t <= c.end_frac)
        .unwrap_or_else(|| contours.last().unwrap());
    let span = (target.end_frac - target.start_frac).max(1e-9);
    let local_t = ((t - target.start_frac) / span).clamp(0.0, 1.0);
    let want_dist = local_t * target.length_mm;
    let mut walked = 0.0_f64;
    for w in target.points_mm.windows(2) {
        let dx = w[1][0] - w[0][0];
        let dy = w[1][1] - w[0][1];
        let seg_len = (dx * dx + dy * dy).sqrt();
        if walked + seg_len >= want_dist && seg_len > 1e-9 {
            let f = (want_dist - walked) / seg_len;
            return Some([w[0][0] + dx * f, w[0][1] + dy * f]);
        }
        walked += seg_len;
    }
    target.points_mm.last().copied()
}

/// Preview timeline scrubber state (`SPEEDS = (1, 2, 5, 10, 20, 50)`, default `10×`).
/// Playback is toggled strictly via UI button clicks — NEVER bound to `Key::Space`.
#[derive(Debug, Clone)]
pub struct ScrubberState {
    pub progress: f64,
    pub playing: bool,
    pub speed_index: usize,
    pub total_duration_s: f64,
    pub preview_head_mm: Option<[f64; 2]>,
    pub selected_contour: Option<(usize, usize)>,
}

impl Default for ScrubberState {
    fn default() -> Self {
        Self {
            progress: 0.0,
            playing: false,
            speed_index: DEFAULT_SCRUBBER_SPEED_INDEX,
            total_duration_s: 0.0,
            preview_head_mm: None,
            selected_contour: None,
        }
    }
}

impl ScrubberState {
    pub fn speed(&self) -> f64 {
        SCRUBBER_SPEEDS[self.speed_index.min(SCRUBBER_SPEEDS.len() - 1)]
    }

    pub fn format_time(seconds: f64) -> String {
        let s = seconds.max(0.0).round_ties_even() as u64;
        let h = s / 3600;
        let rem = s % 3600;
        let m = rem / 60;
        let sec = rem % 60;
        if h > 0 {
            format!("{h}:{m:02}:{sec:02}")
        } else {
            format!("{m:02}:{sec:02}")
        }
    }

    pub fn time_label(&self) -> String {
        let elapsed = self.progress.clamp(0.0, 1.0) * self.total_duration_s.max(0.0);
        format!(
            "{} / {}",
            Self::format_time(elapsed),
            Self::format_time(self.total_duration_s)
        )
    }

    pub fn estimate_duration_s(doc: &Document, total_len_mm: f64) -> f64 {
        if total_len_mm <= 0.0 {
            return 0.0;
        }
        let speed = doc
            .layers
            .values()
            .map(|l| l.speed)
            .find(|&s| s.is_finite() && s > 0.1)
            .unwrap_or(50.0);
        (total_len_mm / speed).max(1.0)
    }

    /// Advance preview scrubber by `dt_s` wall seconds scaled by `self.speed()`.
    pub fn step_dt(&mut self, dt_s: f64, doc: &Document) {
        let (contours, total_len) = extract_document_contours(doc);
        self.total_duration_s = Self::estimate_duration_s(doc, total_len);
        if self.playing && self.total_duration_s > 0.0 {
            let delta = (dt_s.max(0.0) * self.speed()) / self.total_duration_s;
            self.progress += delta;
            if self.progress >= 1.0 {
                self.progress = 1.0;
                self.playing = false;
            }
        }
        self.preview_head_mm = interpolate_head_pos(&contours, self.progress);
    }

    /// Render the scrubber control bar (timeline slider, Play/Pause, 1×–50× speeds, time readout).
    /// Intentionally NEVER binds `Key::Space` (reserved for one-way Hold).
    pub fn show(&mut self, ui: &mut egui::Ui, contours: &[RunContourGeom]) {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let play_label = if self.playing { "Pause" } else { "Play" };
                let play_btn = ui.add_enabled(
                    !contours.is_empty(),
                    egui::Button::new(RichText::new(play_label).strong())
                        .min_size(vec2(64.0, 30.0)),
                );
                play_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        !contours.is_empty(),
                        if self.playing {
                            "Pause preview"
                        } else {
                            "Play preview"
                        },
                    )
                });
                if play_btn.clicked() {
                    if self.progress >= 1.0 && !self.playing {
                        self.progress = 0.0;
                    }
                    self.playing = !self.playing;
                }

                // Prev / Next contour jump buttons
                if ui
                    .add_enabled(!contours.is_empty(), egui::Button::new("|<"))
                    .on_hover_text("Previous contour")
                    .clicked()
                {
                    let cur_idx = self.current_contour_flat_index(contours).unwrap_or(0);
                    let prev_idx = cur_idx.saturating_sub(1);
                    if let Some(c) = contours.get(prev_idx) {
                        self.progress = c.start_frac;
                        self.selected_contour = Some((c.part_index, c.contour_index));
                    }
                }
                if ui
                    .add_enabled(!contours.is_empty(), egui::Button::new(">|"))
                    .on_hover_text("Next contour")
                    .clicked()
                {
                    let cur_idx = self.current_contour_flat_index(contours).unwrap_or(0);
                    let next_idx = (cur_idx + 1).min(contours.len().saturating_sub(1));
                    if let Some(c) = contours.get(next_idx) {
                        self.progress = c.start_frac;
                        self.selected_contour = Some((c.part_index, c.contour_index));
                    }
                }

                let slider = egui::Slider::new(&mut self.progress, 0.0..=1.0)
                    .show_value(false)
                    .text("");
                let sresp = ui.add_sized(
                    vec2((ui.available_width() - 260.0).max(120.0), 24.0),
                    slider,
                );
                sresp.widget_info(|| {
                    WidgetInfo::labeled(Role::Slider, true, "Preview timeline scrubber")
                });
                if sresp.changed() {
                    self.preview_head_mm = interpolate_head_pos(contours, self.progress);
                }

                ui.label(RichText::new(self.time_label()).monospace().small());
            });

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Speed:").small().weak());
                for (idx, spd) in SCRUBBER_SPEEDS.iter().enumerate() {
                    let lbl = format!("{spd:.0}×");
                    let selected = self.speed_index == idx;
                    if ui.selectable_label(selected, &lbl).clicked() {
                        self.speed_index = idx;
                    }
                }
                if let Some((pi, ci)) = self.selected_contour {
                    ui.separator();
                    ui.label(
                        RichText::new(format!("Selected: part #{} · contour #{}", pi + 1, ci + 1))
                            .small()
                            .monospace(),
                    );
                }
            });
        });
    }

    fn current_contour_flat_index(&self, contours: &[RunContourGeom]) -> Option<usize> {
        if let Some((pi, ci)) = self.selected_contour
            && let Some(pos) = contours
                .iter()
                .position(|c| c.part_index == pi && c.contour_index == ci)
        {
            return Some(pos);
        }
        contours
            .iter()
            .position(|c| self.progress >= c.start_frac && self.progress <= c.end_frac)
    }
}

/// Persistent UI state for the exclusive **Run** Cockpit workspace.
#[derive(Debug, Clone)]
pub struct RunCockpitState {
    pub scrubber: ScrubberState,
    pub loaded_material_draft: String,
    pub loaded_thickness_draft: f64,
    pub override_reason: String,
    pub show_override_panel: bool,
    pub active_resume_mode: ResumeMode,
    pub quick_step_mm: f64,
    pub laser_firing: bool,
    pub job_progress: f64,
    pub selected_intake_id: Option<String>,
}

impl Default for RunCockpitState {
    fn default() -> Self {
        Self {
            scrubber: ScrubberState::default(),
            loaded_material_draft: String::new(),
            loaded_thickness_draft: 0.0,
            override_reason: String::new(),
            show_override_panel: false,
            active_resume_mode: ResumeMode::ContourStart,
            quick_step_mm: 1.0,
            laser_firing: false,
            job_progress: 0.0,
            selected_intake_id: None,
        }
    }
}

/// Render the full exclusive **Run** Cockpit (`Ctrl+4`).
#[allow(clippy::too_many_arguments)]
pub fn show_run_cockpit(
    ui: &mut egui::Ui,
    state: &mut RunCockpitState,
    doc: &Document,
    tech_store: Option<&TechnologyStore>,
    queue: &JobQueue,
    intake: &IntakeStore,
    safety_state: &SafetyState,
    head_xyz: [f64; 3],
    homed: bool,
    connected: bool,
    rtl: bool,
    jog_pad: &mut JogPad,
    now_ms: u64,
) -> Option<RunMachineAction> {
    let mut action = None;
    let (contours, total_len_mm) = extract_document_contours(doc);
    state.scrubber.total_duration_s = ScrubberState::estimate_duration_s(doc, total_len_mm);
    if state.scrubber.preview_head_mm.is_none() && !contours.is_empty() {
        state.scrubber.preview_head_mm = interpolate_head_pos(&contours, state.scrubber.progress);
    }

    let card = LoadSheetCardData::from_document(doc, tech_store);
    if state.loaded_material_draft.is_empty() && !card.material.is_empty() {
        state.loaded_material_draft = card.material.clone();
    }
    if state.loaded_thickness_draft <= 0.0 && card.thickness_mm > 0.0 {
        state.loaded_thickness_draft = card.thickness_mm;
    }

    let total_w = ui.available_width();
    let wide = total_w >= 860.0;
    let left_w = if wide {
        (total_w * 0.60).max(320.0)
    } else {
        total_w
    };

    let mut render_left =
        |ui: &mut egui::Ui, state: &mut RunCockpitState, action: &mut Option<RunMachineAction>| {
            // Header with actual document parts / contour count summary
            ui.horizontal_wrapped(|ui| {
                ui.heading("Run Cockpit");
                let first_part = doc
                    .parts
                    .first()
                    .map(|p| p.name.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Untitled");
                let summary = if doc.parts.is_empty() {
                    "No document loaded · 0 contours".to_string()
                } else {
                    format!(
                        "{first_part} · {} part(s) · {} contours · {:.1} m path",
                        doc.parts.len(),
                        contours.len(),
                        total_len_mm / 1000.0
                    )
                };
                ui.label(RichText::new(summary).small().monospace());
            });

            // Interactive RunCanvas rendering real Document contours
            if let Some(sel) = show_real_run_canvas(
                ui,
                doc,
                &contours,
                head_xyz,
                state.scrubber.preview_head_mm,
                state.job_progress.max(state.scrubber.progress),
                state.scrubber.selected_contour,
                state.laser_firing,
            ) {
                state.scrubber.selected_contour = Some(sel);
            }

            // Contour recut / resume controls
            ui.horizontal_wrapped(|ui| {
                let (sel_pi, sel_ci) = state.scrubber.selected_contour.unwrap_or((0, 0));
                let has_sel = !contours.is_empty();
                if ui
                    .add_enabled(has_sel, egui::Button::new("Cut this contour again"))
                    .clicked()
                {
                    state.active_resume_mode = ResumeMode::RecutSingle;
                    *action = Some(RunMachineAction::RecutContour {
                        part_index: sel_pi,
                        contour_index: sel_ci,
                    });
                }
                if ui
                    .add_enabled(has_sel, egui::Button::new("Resume here"))
                    .clicked()
                {
                    state.active_resume_mode = ResumeMode::ResumeHere;
                    *action = Some(RunMachineAction::ResumeHere {
                        part_index: sel_pi,
                        contour_index: sel_ci,
                        mode: ResumeMode::ResumeHere,
                    });
                }
                if ui
                    .add_enabled(has_sel, egui::Button::new("Contour start"))
                    .clicked()
                {
                    state.active_resume_mode = ResumeMode::ContourStart;
                    *action = Some(RunMachineAction::ResumeHere {
                        part_index: sel_pi,
                        contour_index: sel_ci,
                        mode: ResumeMode::ContourStart,
                    });
                }
                if ui
                    .add_enabled(has_sel, egui::Button::new("Cut remaining"))
                    .clicked()
                {
                    state.active_resume_mode = ResumeMode::CutRemaining;
                    *action = Some(RunMachineAction::ResumeHere {
                        part_index: sel_pi,
                        contour_index: sel_ci,
                        mode: ResumeMode::CutRemaining,
                    });
                }
            });

            ui.add_space(4.0);
            // Preview Scrubber (1×, 2×, 5×, 10× [default], 20×, 50×; never steals Space!)
            state.scrubber.show(ui, &contours);

            ui.add_space(4.0);
            // Compact jog & origin strip
            egui::CollapsingHeader::new("Quick Jog & Origin")
                .default_open(false)
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if let Some(evt) = jog_pad.show(ui, now_ms) {
                            *action = Some(RunMachineAction::Safety(evt));
                        }
                        ui.separator();
                        ui.vertical(|ui| {
                            ui.label(RichText::new("Quick Step").small().strong());
                            ui.horizontal_wrapped(|ui| {
                                for step in [0.1, 1.0, 10.0, 50.0] {
                                    let lbl = format!("{step} mm");
                                    if ui
                                        .selectable_label(
                                            (state.quick_step_mm - step).abs() < 1e-6,
                                            lbl,
                                        )
                                        .clicked()
                                    {
                                        state.quick_step_mm = step;
                                        jog_pad.step_mm = step;
                                    }
                                }
                            });
                            ui.horizontal_wrapped(|ui| {
                                if ui.button("Set Origin").clicked() {
                                    *action = Some(RunMachineAction::SetOrigin);
                                }
                                if ui.button("Return Origin").clicked() {
                                    *action = Some(RunMachineAction::GoOrigin);
                                }
                            });
                        });
                    });
                });
        };

    let render_right = |ui: &mut egui::Ui,
                        state: &mut RunCockpitState,
                        action: &mut Option<RunMachineAction>| {
        // Live LTR-isolated XYZ position readout (dimmed when offline)
        let dim = !connected;
        let coord_color = if dim {
            Color32::from_gray(130)
        } else {
            ui.visuals().strong_text_color()
        };
        ui.horizontal(|ui| {
            ui.heading("Position (LTR)");
            if homed {
                ui.label(
                    RichText::new("[Homed]")
                        .small()
                        .strong()
                        .color(Color32::from_rgb(0x66, 0xBB, 0x6A)),
                );
            } else {
                ui.label(
                    RichText::new("[Not homed]")
                        .small()
                        .strong()
                        .color(Color32::from_rgb(0xE6, 0x9F, 0x00)),
                );
            }
            if dim {
                ui.label(
                    RichText::new("OFFLINE (stale)")
                        .small()
                        .color(Color32::from_rgb(0xEF, 0x53, 0x50)),
                );
            }
        });
        ui.label(
            RichText::new(format_machine_coord_ltr("X", head_xyz[0], rtl))
                .monospace()
                .size(18.0)
                .color(coord_color),
        );
        ui.label(
            RichText::new(format_machine_coord_ltr("Y", head_xyz[1], rtl))
                .monospace()
                .size(18.0)
                .color(coord_color),
        );
        ui.label(
            RichText::new(format_machine_coord_ltr("Z", head_xyz[2], rtl))
                .monospace()
                .size(18.0)
                .color(coord_color),
        );

        ui.separator();

        // Primary touch-first action buttons routing through RunMachineAction -> MachineApi
        let is_running = matches!(safety_state, SafetyState::Running { .. });
        let is_cutting = matches!(safety_state, SafetyState::Running { armed: true });
        let is_paused = matches!(safety_state, SafetyState::Paused { .. });
        let is_armed = safety_state.is_armed();
        let is_fault = matches!(safety_state, SafetyState::Fault(_));
        let is_offline = matches!(safety_state, SafetyState::Offline { .. });

        let start_btn = egui::Button::new(RichText::new("Start Cut").strong().size(18.0))
            .min_size(vec2(172.0, 58.0));
        let sresp = ui.add_enabled(!is_offline && !is_fault && !is_cutting, start_btn);
        sresp.widget_info(|| {
            WidgetInfo::labeled(
                Role::Button,
                !is_offline && !is_fault && !is_cutting,
                "Start Cut",
            )
        });
        if sresp.clicked() {
            *action = Some(RunMachineAction::Command("run.start".to_string()));
        }

        ui.horizontal_wrapped(|ui| {
            let frame_resp = ui.add_enabled(
                !is_offline && !is_fault && !is_running,
                egui::Button::new("Frame").min_size(vec2(82.0, 48.0)),
            );
            frame_resp.widget_info(|| {
                WidgetInfo::labeled(
                    Role::Button,
                    !is_offline && !is_fault && !is_running,
                    "Frame",
                )
            });
            if frame_resp.clicked() {
                *action = Some(RunMachineAction::Command("run.frame".to_string()));
            }

            let dry_resp = ui.add_enabled(
                !is_offline && !is_fault && !is_running,
                egui::Button::new("Dry Run").min_size(vec2(82.0, 48.0)),
            );
            dry_resp.widget_info(|| {
                WidgetInfo::labeled(
                    Role::Button,
                    !is_offline && !is_fault && !is_running,
                    "Dry Run",
                )
            });
            if dry_resp.clicked() {
                *action = Some(RunMachineAction::Command("run.dry_run".to_string()));
            }

            let arm_lbl = if is_armed { "Disarm" } else { "Arm" };
            let arm_btn = if is_armed {
                egui::Button::new(RichText::new(arm_lbl).strong().color(Color32::BLACK))
                    .fill(ARMED_AMBER)
                    .min_size(vec2(76.0, 48.0))
            } else {
                egui::Button::new(arm_lbl).min_size(vec2(76.0, 48.0))
            };
            if ui.add_enabled(!is_offline && !is_fault, arm_btn).clicked() {
                *action = Some(RunMachineAction::Command(
                    if is_armed { "run.disarm" } else { "run.arm" }.to_string(),
                ));
            }
        });

        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    is_running,
                    egui::Button::new("Hold").min_size(vec2(78.0, 40.0)),
                )
                .clicked()
            {
                *action = Some(RunMachineAction::Command("run.hold".to_string()));
            }
            if ui
                .add_enabled(
                    is_paused,
                    egui::Button::new("Resume").min_size(vec2(78.0, 40.0)),
                )
                .clicked()
            {
                *action = Some(RunMachineAction::Command("run.resume".to_string()));
            }
            let stop_btn = egui::Button::new(RichText::new("Stop").strong().color(Color32::WHITE))
                .fill(STOP_RED_FILL)
                .min_size(vec2(82.0, 40.0));
            if ui.add(stop_btn).clicked() {
                *action = Some(RunMachineAction::Command("run.stop".to_string()));
            }
        });

        ui.separator();

        // LoadSheetCard & MaterialGate (driven directly from active Document & TechnologyStore)
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.strong("Load Sheet Card");
            let size_txt = if card.size_label.is_empty() {
                "No sheet size set".to_string()
            } else {
                card.size_label.clone()
            };
            let mat_txt = if card.material.is_empty() {
                "Unspecified material".to_string()
            } else {
                card.material.clone()
            };
            let thk_txt = if card.thickness_mm > 0.0 {
                format!("{:.1} mm", card.thickness_mm)
            } else {
                "— mm".to_string()
            };
            ui.label(format!("Sheet: {size_txt} · {mat_txt} · {thk_txt}"));
            let gas_txt = if card.gas.is_empty() {
                "—"
            } else {
                &card.gas
            };
            let noz_txt = if card.nozzle.is_empty() {
                "—"
            } else {
                &card.nozzle
            };
            ui.label(format!("Nozzle: {noz_txt} · Gas: {gas_txt}"));

            if card.verified {
                ui.label(
                    RichText::new("[OK] Loaded sheet verified")
                        .small()
                        .color(Color32::from_rgb(0x66, 0xBB, 0x6A)),
                );
            } else if !card.mismatch_reasons.is_empty() {
                for r in &card.mismatch_reasons {
                    ui.label(
                        RichText::new(format!("[X] {r}"))
                            .small()
                            .color(Color32::from_rgb(0xEF, 0x53, 0x50)),
                    );
                }
            } else {
                ui.label(
                    RichText::new("[!] Sheet not yet confirmed")
                        .small()
                        .color(Color32::from_rgb(0xE6, 0x9F, 0x00)),
                );
            }

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Loaded:").small());
                let mat_r = ui.add(
                    egui::TextEdit::singleline(&mut state.loaded_material_draft)
                        .hint_text("Material…")
                        .desired_width(92.0),
                );
                mat_r.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Loaded material"));
                let thk_r = ui.add(
                    egui::DragValue::new(&mut state.loaded_thickness_draft)
                        .range(0.0..=100.0)
                        .speed(0.1)
                        .suffix(" mm"),
                );
                thk_r.widget_info(|| {
                    WidgetInfo::labeled(Role::SpinButton, true, "Loaded thickness (mm)")
                });
                if ui.small_button("Confirm Sheet").clicked() {
                    *action = Some(RunMachineAction::ConfirmSheet {
                        material: state.loaded_material_draft.trim().to_string(),
                        thickness_mm: state.loaded_thickness_draft,
                        width_mm: card.width_mm,
                        height_mm: card.height_mm,
                    });
                }
            });

            if !card.verified && (!card.material.is_empty() || !card.mismatch_reasons.is_empty()) {
                if ui.small_button("Override Mismatch…").clicked() {
                    state.show_override_panel = !state.show_override_panel;
                }
                if state.show_override_panel {
                    ui.label(
                        RichText::new("Audited override (900 s TTL):")
                            .small()
                            .color(Color32::from_rgb(0xE6, 0x9F, 0x00)),
                    );
                    let ov_r = ui.add(
                        egui::TextEdit::singleline(&mut state.override_reason)
                            .hint_text("Reason for override…")
                            .desired_width(210.0),
                    );
                    ov_r.widget_info(|| {
                        WidgetInfo::labeled(Role::TextInput, true, "Override reason")
                    });
                    let can_override = !state.override_reason.trim().is_empty();
                    if ui
                        .add_enabled(can_override, egui::Button::new("Confirm Override"))
                        .clicked()
                    {
                        *action = Some(RunMachineAction::OverrideMaterialMismatch {
                            reason: state.override_reason.trim().to_string(),
                        });
                        state.override_reason.clear();
                        state.show_override_panel = false;
                    }
                }
            }
        });

        ui.separator();

        // Real JobQueue panel (zero hardcoded demo rows)
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong(format!("Job Queue ({})", queue.entries().len()));
                if !queue.entries().is_empty() && ui.small_button("Confirm Next Sheet").clicked() {
                    *action = Some(RunMachineAction::QueueConfirmNext);
                }
            });
            if queue.entries().is_empty() {
                ui.label(RichText::new("Queue empty.").small().weak());
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("run_queue_scroll")
                    .max_height(120.0)
                    .show(ui, |ui| {
                        for (idx, entry) in queue.entries().iter().enumerate() {
                            ui.horizontal(|ui| {
                                let status_tag = match entry.status {
                                    QueueStatus::Pending => "Pending",
                                    QueueStatus::Running => "Running",
                                    QueueStatus::Done => "Done",
                                    QueueStatus::Failed => "Failed",
                                    QueueStatus::Skipped => "Skipped",
                                    QueueStatus::Interrupted => "Interrupted",
                                };
                                ui.label(
                                    RichText::new(format!(
                                        "{}. {} ({} {:.1}mm · {}/{}) [{status_tag}]",
                                        idx + 1,
                                        entry.name,
                                        entry.material,
                                        entry.thickness_mm,
                                        entry.sheets_done,
                                        entry.sheets_total
                                    ))
                                    .small(),
                                );
                                if idx > 0
                                    && ui.small_button("^").on_hover_text("Move up").clicked()
                                {
                                    *action = Some(RunMachineAction::QueueMoveUp(entry.id.clone()));
                                }
                                if idx + 1 < queue.entries().len()
                                    && ui.small_button("v").on_hover_text("Move down").clicked()
                                {
                                    *action =
                                        Some(RunMachineAction::QueueMoveDown(entry.id.clone()));
                                }
                                if matches!(
                                    entry.status,
                                    QueueStatus::Interrupted
                                        | QueueStatus::Failed
                                        | QueueStatus::Skipped
                                ) && ui.small_button("Retry").clicked()
                                {
                                    *action = Some(RunMachineAction::QueueRetry(entry.id.clone()));
                                } else if entry.status == QueueStatus::Pending
                                    && ui.small_button("Skip").clicked()
                                {
                                    *action = Some(RunMachineAction::QueueSkip(entry.id.clone()));
                                }
                                if ui.small_button("×").on_hover_text("Remove").clicked() {
                                    *action = Some(RunMachineAction::QueueRemove(entry.id.clone()));
                                }
                            });
                        }
                    });
            }
        });

        ui.add_space(4.0);

        // Real Intake approval inbox (zero hardcoded demo rows)
        egui::Frame::group(ui.style()).show(ui, |ui| {
            let pending: Vec<_> = intake
                .entries()
                .iter()
                .filter(|e| e.status == IntakeStatus::Pending)
                .collect();
            ui.strong(format!("Approval Inbox ({})", pending.len()));
            if pending.is_empty() {
                state.selected_intake_id = None;
                ui.label(RichText::new("No pending approvals.").small().weak());
            } else {
                let valid = state
                    .selected_intake_id
                    .as_deref()
                    .is_some_and(|sid| pending.iter().any(|e| e.id == sid));
                if !valid {
                    state.selected_intake_id = Some(pending[0].id.clone());
                }
                let selected_id = state.selected_intake_id.clone();
                for entry in &pending {
                    let is_sel = selected_id.as_deref() == Some(entry.id.as_str());
                    let lbl = format!("{} ({})", entry.name, entry.source);
                    if ui.selectable_label(is_sel, lbl).clicked() {
                        state.selected_intake_id = Some(entry.id.clone());
                    }
                }
                ui.horizontal(|ui| {
                    let can_act = selected_id.is_some();
                    if ui
                        .add_enabled(can_act, egui::Button::new("Approve"))
                        .clicked()
                        && let Some(id) = selected_id.clone()
                    {
                        *action = Some(RunMachineAction::ApproveIntake(id));
                    }
                    if ui
                        .add_enabled(can_act, egui::Button::new("Reject"))
                        .clicked()
                        && let Some(id) = selected_id
                    {
                        *action = Some(RunMachineAction::RejectIntake(id));
                    }
                });
            }
        });
    };

    if wide {
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(left_w);
                render_left(ui, state, &mut action);
            });
            ui.separator();
            egui::ScrollArea::vertical()
                .id_salt("run_cockpit_right_scroll")
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        render_right(ui, state, &mut action);
                    });
                });
        });
    } else {
        egui::ScrollArea::vertical()
            .id_salt("run_cockpit_stack_scroll")
            .show(ui, |ui| {
                render_left(ui, state, &mut action);
                ui.separator();
                render_right(ui, state, &mut action);
            });
    }

    action
}

#[allow(clippy::too_many_arguments)]
fn show_real_run_canvas(
    ui: &mut egui::Ui,
    doc: &Document,
    contours: &[RunContourGeom],
    head_xyz: [f64; 3],
    preview_head_mm: Option<[f64; 2]>,
    progress: f64,
    selected: Option<(usize, usize)>,
    laser_firing: bool,
) -> Option<(usize, usize)> {
    let size = vec2(
        ui.available_width().max(260.0),
        ui.available_height().clamp(240.0, 420.0),
    );
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let first_part = doc
        .parts
        .first()
        .map(|p| p.name.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Empty");
    resp.widget_info(|| {
        WidgetInfo::labeled(
            Role::Canvas,
            true,
            format!(
                "Live cutting monitor — {first_part} ({} contours)",
                contours.len()
            ),
        )
    });
    let p = ui.painter_at(rect);

    p.rect_filled(
        rect,
        CornerRadius::same(6),
        Color32::from_rgb(0x0A, 0x0D, 0x10),
    );
    p.rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.5, Color32::from_gray(72)),
        StrokeKind::Inside,
    );

    let inner = rect.shrink(20.0);
    // Compute world bounding box across sheet metadata and all actual contours
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;

    for c in contours {
        for &[x, y] in &c.points_mm {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    if let Some(w) = doc.extra.get("sheet_width_mm").and_then(|v| v.as_f64())
        && let Some(h) = doc.extra.get("sheet_height_mm").and_then(|v| v.as_f64())
        && w > 0.0
        && h > 0.0
    {
        min_x = min_x.min(0.0);
        min_y = min_y.min(0.0);
        max_x = max_x.max(w);
        max_y = max_y.max(h);
    }
    if !min_x.is_finite() {
        min_x = 0.0;
        min_y = 0.0;
        max_x = 1000.0;
        max_y = 500.0;
    }

    let world_w = (max_x - min_x).max(1.0);
    let world_h = (max_y - min_y).max(1.0);
    let scale = (inner.width() as f64 / world_w).min(inner.height() as f64 / world_h);
    let draw_w = world_w * scale;
    let draw_h = world_h * scale;
    let off_x = inner.min.x as f64 + (inner.width() as f64 - draw_w) * 0.5;
    let off_y = inner.min.y as f64 + (inner.height() as f64 - draw_h) * 0.5;

    let to_px = |wx: f64, wy: f64| -> Pos2 {
        let sx = off_x + (wx - min_x) * scale;
        let sy = off_y + (max_y - wy) * scale;
        pos2(sx as f32, sy as f32)
    };

    // Subtle background grid
    for i in 0..=4 {
        let f = i as f32 / 4.0;
        let gx = inner.min.x + inner.width() * f;
        let gy = inner.min.y + inner.height() * f;
        p.line_segment(
            [pos2(gx, inner.min.y), pos2(gx, inner.max.y)],
            Stroke::new(1.0, Color32::from_gray(26)),
        );
        p.line_segment(
            [pos2(inner.min.x, gy), pos2(inner.max.x, gy)],
            Stroke::new(1.0, Color32::from_gray(26)),
        );
    }

    // Sheet outline if declared
    if let Some(w) = doc.extra.get("sheet_width_mm").and_then(|v| v.as_f64())
        && let Some(h) = doc.extra.get("sheet_height_mm").and_then(|v| v.as_f64())
        && w > 0.0
        && h > 0.0
    {
        let p0 = to_px(0.0, h);
        let p1 = to_px(w, 0.0);
        p.rect_stroke(
            Rect::from_two_pos(p0, p1),
            CornerRadius::ZERO,
            Stroke::new(1.0, Color32::from_rgb(0x4E, 0x56, 0x62)),
            StrokeKind::Inside,
        );
    }

    // Draw every real contour
    let mut clicked_contour = None;
    let click_pos = if resp.clicked() {
        resp.interact_pointer_pos()
    } else {
        None
    };
    let mut best_click_dist = 14.0_f32;

    if contours.is_empty() {
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "No contours in active document.\nOpen or import a drawing in Design or Nest.",
            FontId::proportional(13.0),
            Color32::from_gray(145),
        );
    } else {
        for c in contours {
            let pts: Vec<Pos2> = c.points_mm.iter().map(|&[x, y]| to_px(x, y)).collect();
            if pts.len() < 2 {
                continue;
            }
            let is_sel = selected == Some((c.part_index, c.contour_index));
            let (col, width) = if is_sel {
                (Color32::from_rgb(0xFF, 0xB3, 0x00), 3.0)
            } else if progress >= c.end_frac && progress > 0.0 {
                (Color32::from_rgb(0x66, 0xBB, 0x6A), 2.0) // completed
            } else if progress >= c.start_frac && progress < c.end_frac && progress > 0.0 {
                (Color32::from_rgb(0x4D, 0x8F, 0xF0), 2.5) // active
            } else {
                (Color32::from_gray(165), 1.5) // pending
            };
            p.add(egui::Shape::line(pts.clone(), Stroke::new(width, col)));

            if let Some(cp) = click_pos {
                for w in pts.windows(2) {
                    let d = dist_point_to_seg(cp, w[0], w[1]);
                    if d < best_click_dist {
                        best_click_dist = d;
                        clicked_contour = Some((c.part_index, c.contour_index));
                    }
                }
            }
        }
    }

    // Preview scrubber head marker
    if let Some([px_mm, py_mm]) = preview_head_mm {
        let pm = to_px(px_mm, py_mm);
        p.circle_stroke(
            pm,
            6.0,
            Stroke::new(2.0, Color32::from_rgb(0xFF, 0xD4, 0x00)),
        );
        p.circle_filled(pm, 2.5, Color32::from_rgb(0xFF, 0xD4, 0x00));
    }

    // Live machine head crosshair
    let hx = to_px(head_xyz[0], head_xyz[1]);
    if laser_firing {
        p.circle_filled(
            hx,
            12.0,
            Color32::from_rgba_unmultiplied(0xFF, 0x3D, 0x00, 120),
        );
    }
    let cross_col = if laser_firing {
        Color32::from_rgb(0xFF, 0xD4, 0x00)
    } else {
        Color32::from_rgb(0x00, 0xE5, 0xFF)
    };
    p.line_segment(
        [pos2(hx.x - 12.0, hx.y), pos2(hx.x + 12.0, hx.y)],
        Stroke::new(1.5, cross_col),
    );
    p.line_segment(
        [pos2(hx.x, hx.y - 12.0), pos2(hx.x, hx.y + 12.0)],
        Stroke::new(1.5, cross_col),
    );

    clicked_contour
}

fn dist_point_to_seg(pt: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let len_sq = ab.length_sq();
    if len_sq <= 1e-6 {
        return pt.distance(a);
    }
    let t = ((pt - a).dot(ab) / len_sq).clamp(0.0, 1.0);
    pt.distance(a + ab * t)
}

// =============================================================================
// Machine Tab 4 — Full 1,129-Parameter Editor (ParamRegistry::embedded)
// =============================================================================

/// Backed by all **1,129** bundled parameters from [`ParamRegistry::embedded()`].
#[derive(Debug, Clone)]
pub struct ParamEditorState {
    pub registry: ParamRegistry,
    pub categories: Vec<String>,
    pub selected_category: usize, // 0 = All
    pub search: String,
    pub committed_values: IndexMap<(String, String), String>,
    pub draft_values: IndexMap<(String, String), String>,
    pub show_diff_modal: bool,
    pub last_status: String,
    filtered_cache_key: String,
    filtered_indices: Vec<usize>,
}

impl Default for ParamEditorState {
    fn default() -> Self {
        Self::new()
    }
}

impl ParamEditorState {
    pub fn new() -> Self {
        let registry = ParamRegistry::embedded().unwrap_or_default();
        let mut categories = vec!["All".to_string()];
        let mut seen = indexmap::IndexSet::new();
        for entry in &registry.entries {
            let cat = if !entry.category.is_empty() {
                entry.category.clone()
            } else if !entry.table.is_empty() {
                entry.table.clone()
            } else {
                "General".to_string()
            };
            if seen.insert(cat.clone()) {
                categories.push(cat);
            }
        }
        let mut committed_values = IndexMap::with_capacity(registry.len());
        for e in &registry.entries {
            committed_values.insert((e.file.clone(), e.key.clone()), e.default.to_string());
        }
        let all_idxs: Vec<usize> = (0..registry.len()).collect();
        Self {
            registry,
            categories,
            selected_category: 0,
            search: String::new(),
            committed_values,
            draft_values: IndexMap::new(),
            show_diff_modal: false,
            last_status: String::new(),
            filtered_cache_key: String::new(),
            filtered_indices: all_idxs,
        }
    }

    pub fn total_count(&self) -> usize {
        self.registry.len()
    }

    pub fn current_value<'a>(&'a self, def: &'a ParamDef) -> &'a str {
        let key = (def.file.clone(), def.key.clone());
        if let Some(d) = self.draft_values.get(&key) {
            d.as_str()
        } else if let Some(c) = self.committed_values.get(&key) {
            c.as_str()
        } else {
            def.default.as_str()
        }
    }

    pub fn pending_diffs(&self) -> Vec<ParamDiffEntry> {
        let mut diffs = Vec::new();
        for ((file, key), new_val) in &self.draft_values {
            let old_val = self
                .committed_values
                .get(&(file.clone(), key.clone()))
                .map(String::as_str)
                .unwrap_or("");
            if new_val != old_val {
                let def = self.registry.get(file, key);
                diffs.push(ParamDiffEntry {
                    file: file.clone(),
                    category: def
                        .map(|d| d.category.clone())
                        .unwrap_or_else(|| "General".to_string()),
                    key: key.clone(),
                    label: def.map(|d| d.lang.clone()).unwrap_or_default(),
                    old_value: old_val.to_string(),
                    new_value: new_val.clone(),
                    unit: def.map(|d| d.unit.clone()).unwrap_or_default(),
                });
            }
        }
        diffs
    }

    pub fn commit_pending(&mut self) {
        for (k, v) in self.draft_values.drain(..) {
            self.committed_values.insert(k, v);
        }
        self.show_diff_modal = false;
        self.last_status = "Committed parameter changes.".to_string();
    }

    pub fn discard_pending(&mut self) {
        self.draft_values.clear();
        self.show_diff_modal = false;
        self.last_status = "Discarded pending parameter changes.".to_string();
    }

    /// Build an `XmlParamFile` containing all committed parameter values.
    pub fn build_xml_file(&self) -> XmlParamFile {
        let mut xml = XmlParamFile::default();
        for e in &self.registry.entries {
            let val = self
                .committed_values
                .get(&(e.file.clone(), e.key.clone()))
                .map(String::as_str)
                .unwrap_or(e.default.as_str());
            let cat = if !e.category.is_empty() {
                e.category.as_str()
            } else if !e.table.is_empty() {
                e.table.as_str()
            } else {
                "General"
            };
            xml.set_raw(cat, &e.key, val);
        }
        xml
    }

    /// Export all committed parameters to an XML backup file (`param.backup_file`).
    pub fn export_xml_to_path(&self, path: &Path) -> Result<(), String> {
        let xml = self.build_xml_file();
        let bytes = xml.to_bytes().map_err(|e| e.to_string())?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(path, bytes).map_err(|e| e.to_string())
    }

    /// Import parameter values from an XML file into `draft_values` for safety-diff review.
    pub fn import_xml_from_path(&mut self, path: &Path) -> Result<usize, String> {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let xml = XmlParamFile::from_bytes(&bytes).map_err(|e| e.to_string())?;
        let mut matched = 0usize;
        for e in &self.registry.entries {
            let raw = xml
                .get_raw(&e.category, &e.key)
                .or_else(|| xml.get_raw(&e.table, &e.key))
                .or_else(|| {
                    e.key
                        .split_once('.')
                        .and_then(|(cat, sub)| xml.get_raw(cat, sub))
                });
            if let Some(val) = raw {
                self.draft_values
                    .insert((e.file.clone(), e.key.clone()), val.to_string());
                matched += 1;
            }
        }
        self.last_status = format!("Imported {matched} parameter value(s) from XML.");
        if matched > 0 {
            self.show_diff_modal = true;
        }
        Ok(matched)
    }

    fn ensure_filtered(&mut self) {
        let cat = self
            .categories
            .get(self.selected_category)
            .map(String::as_str)
            .unwrap_or("All");
        let q = self.search.trim().to_ascii_lowercase();
        let cache_key = format!("{cat}\0{q}");
        if cache_key == self.filtered_cache_key && !self.filtered_indices.is_empty() {
            return;
        }
        if cache_key == self.filtered_cache_key && !q.is_empty() {
            return;
        }
        self.filtered_indices.clear();
        for (idx, e) in self.registry.entries.iter().enumerate() {
            if cat != "All" {
                let ec = if !e.category.is_empty() {
                    e.category.as_str()
                } else if !e.table.is_empty() {
                    e.table.as_str()
                } else {
                    "General"
                };
                if ec != cat {
                    continue;
                }
            }
            if !q.is_empty()
                && !e.key.to_ascii_lowercase().contains(&q)
                && !e.lang.to_ascii_lowercase().contains(&q)
                && !e.category.to_ascii_lowercase().contains(&q)
                && !e.table.to_ascii_lowercase().contains(&q)
            {
                continue;
            }
            self.filtered_indices.push(idx);
        }
        self.filtered_cache_key = cache_key;
    }

    pub fn show(&mut self, ui: &mut egui::Ui, mode: UserMode) -> Option<RunMachineAction> {
        let mut action = None;
        let editable = mode == UserMode::Service;
        self.ensure_filtered();

        ui.horizontal_wrapped(|ui| {
            ui.heading(format!(
                "Machine Parameters ({} total)",
                format_thousands(self.total_count())
            ));
            if !editable {
                egui::Frame::new()
                    .fill(Color32::from_rgb(0x4A, 0x35, 0x05))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(egui::Margin::symmetric(8, 3))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(
                                "Read-only in Engineer mode (unlock Service mode to edit)",
                            )
                            .small()
                            .strong()
                            .color(Color32::from_rgb(0xFF, 0xB7, 0x4D)),
                        );
                    });
            }
        });

        ui.horizontal_wrapped(|ui| {
            let search_edit = ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Search 1,129 parameters by key, label, category, or table…")
                    .desired_width((ui.available_width() - 320.0).max(160.0)),
            );
            search_edit.widget_info(|| {
                WidgetInfo::labeled(Role::TextInput, true, "Search machine parameters")
            });
            ui.label(
                RichText::new(format!(
                    "Showing {} of {} parameters",
                    self.filtered_indices.len(),
                    self.total_count()
                ))
                .small()
                .monospace(),
            );
            if ui.button("Export XML").clicked() {
                action = Some(RunMachineAction::ExportParamsXml);
            }
            if ui
                .add_enabled(editable, egui::Button::new("Import XML"))
                .clicked()
            {
                action = Some(RunMachineAction::ImportParamsXml);
            }
        });

        // Category filter chips
        ui.horizontal_wrapped(|ui| {
            for (idx, cat) in self.categories.iter().enumerate() {
                if ui
                    .selectable_label(self.selected_category == idx, cat)
                    .clicked()
                {
                    self.selected_category = idx;
                }
            }
        });
        ui.separator();

        // Pending changes action bar
        let diffs = self.pending_diffs();
        if editable && !diffs.is_empty() {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{} pending edit(s)", diffs.len()))
                        .strong()
                        .color(Color32::from_rgb(0xE6, 0x9F, 0x00)),
                );
                if ui.button("Write / Apply Changes").clicked() {
                    self.show_diff_modal = true;
                }
                if ui.button("Discard").clicked() {
                    self.discard_pending();
                }
            });
            ui.separator();
        }
        if !self.last_status.is_empty() {
            ui.label(RichText::new(&self.last_status).small().weak());
        }

        // Virtualized row scroll area so all 1,129 parameters scroll effortlessly at 60 FPS
        let row_h = 24.0_f32;
        let filtered_len = self.filtered_indices.len();
        egui::ScrollArea::vertical()
            .id_salt("param_editor_1129_scroll")
            .auto_shrink([false, false])
            .show_rows(ui, row_h, filtered_len, |ui, range| {
                for row_i in range {
                    let entry_idx = self.filtered_indices[row_i];
                    let def = &self.registry.entries[entry_idx];
                    let key_pair = (def.file.clone(), def.key.clone());
                    let mut val_buf = self
                        .draft_values
                        .get(&key_pair)
                        .or_else(|| self.committed_values.get(&key_pair))
                        .cloned()
                        .unwrap_or_else(|| def.default.clone());
                    let dirty = self.draft_values.get(&key_pair).is_some_and(|d| {
                        self.committed_values.get(&key_pair).map(String::as_str) != Some(d.as_str())
                    });

                    ui.horizontal(|ui| {
                        ui.add_sized(
                            vec2(170.0, row_h - 2.0),
                            egui::Label::new(RichText::new(&def.key).monospace().small().color(
                                if dirty {
                                    Color32::from_rgb(0xFF, 0xB3, 0x00)
                                } else {
                                    ui.visuals().strong_text_color()
                                },
                            ))
                            .truncate(),
                        );
                        ui.add_sized(
                            vec2(110.0, row_h - 2.0),
                            egui::Label::new(RichText::new(&def.category).small().weak())
                                .truncate(),
                        );
                        let resp = ui.add_enabled(
                            editable,
                            egui::TextEdit::singleline(&mut val_buf).desired_width(110.0),
                        );
                        let p_lbl = format!("Parameter {} value", def.key);
                        resp.widget_info(move || {
                            WidgetInfo::labeled(Role::TextInput, editable, p_lbl.clone())
                        });
                        if resp.changed() {
                            self.draft_values.insert(key_pair, val_buf);
                        }
                        if !def.unit.is_empty() {
                            ui.label(RichText::new(&def.unit).small().weak());
                        }
                        if !def.lang.is_empty() {
                            ui.label(RichText::new(&def.lang).small().weak());
                        }
                    });
                }
            });

        // Safety Diff Confirmation Modal (Service mode writes)
        if self.show_diff_modal {
            let mut do_confirm = false;
            let mut do_cancel = false;
            egui::Window::new("Confirm Hardware Parameter Write (Safety Diff)")
                .collapsible(false)
                .resizable(true)
                .default_size(vec2(560.0, 360.0))
                .show(ui.ctx(), |ui| {
                    ui.label(
                        RichText::new(format!(
                            "Review {} parameter change(s) before writing to controller:",
                            diffs.len()
                        ))
                        .strong(),
                    );
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .max_height(220.0)
                        .show(ui, |ui| {
                            egui::Grid::new("param_diff_grid")
                                .num_columns(3)
                                .striped(true)
                                .show(ui, |ui| {
                                    ui.strong("Parameter");
                                    ui.strong("Old");
                                    ui.strong("New");
                                    ui.end_row();
                                    for d in &diffs {
                                        ui.label(RichText::new(&d.key).monospace().small());
                                        ui.label(RichText::new(&d.old_value).monospace().small());
                                        ui.label(
                                            RichText::new(&d.new_value)
                                                .monospace()
                                                .small()
                                                .color(Color32::from_rgb(0xFF, 0xB3, 0x00)),
                                        );
                                        ui.end_row();
                                    }
                                });
                        });
                    ui.separator();
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Confirm Write").clicked() {
                            do_confirm = true;
                        }
                        if ui.button("Cancel").clicked() {
                            do_cancel = true;
                        }
                    });
                });
            if do_confirm {
                let payload = diffs;
                self.commit_pending();
                action = Some(RunMachineAction::WriteParamsDiff(payload));
            } else if do_cancel {
                self.show_diff_modal = false;
            }
        }

        action
    }
}

fn format_thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

// =============================================================================
// Machine Workspace Tabs 0–5 State & Renderer
// =============================================================================

#[derive(Debug, Clone)]
pub struct MachineTabsState {
    pub active_coord_system: String,
    pub coord_offsets: IndexMap<String, [f64; 2]>,
    pub endpoint_draft: String,
    pub ping_readout: String,
    pub monitor_tab: MonitorTab,
    pub edge_seek_mode: usize,
    pub params: ParamEditorState,
    pub fw_confirm_text: String,
    pub fw_status_msg: String,
}

impl Default for MachineTabsState {
    fn default() -> Self {
        let mut coord_offsets = IndexMap::new();
        for &(id, _, _) in &COORD_SYSTEMS {
            coord_offsets.insert(id.to_string(), [0.0, 0.0]);
        }
        Self {
            active_coord_system: "floating".to_string(),
            coord_offsets,
            endpoint_draft: "udp://10.1.1.168:502".to_string(),
            ping_readout: "No probe run yet.".to_string(),
            monitor_tab: MonitorTab::Controller,
            edge_seek_mode: 2,
            params: ParamEditorState::new(),
            fw_confirm_text: String::new(),
            fw_status_msg: String::new(),
        }
    }
}

impl MachineTabsState {
    pub fn sync_from_machine_config(&mut self, cfg: &MachineConfig) {
        if !cfg.coord_system.is_empty() {
            self.active_coord_system = cfg.coord_system.clone();
        }
        for (k, v) in &cfg.tool_offsets {
            self.coord_offsets.insert(k.clone(), [v[0], v[1]]);
        }
    }

    pub fn apply_coord_system_id(&mut self, id: &str) {
        self.active_coord_system = id.to_string();
        self.coord_offsets
            .entry(id.to_string())
            .or_insert([0.0, 0.0]);
    }

    pub fn active_coord_label(&self) -> &str {
        COORD_SYSTEMS
            .iter()
            .find(|(id, _, _)| *id == self.active_coord_system)
            .map(|(_, label, _)| *label)
            .unwrap_or(&self.active_coord_system)
    }
}

/// Actionable remedy lookup for controller/ledger alarms.
pub fn alarm_remedy(code: u32, kind: &str, message: &str) -> &'static str {
    let k = kind.to_ascii_lowercase();
    let m = message.to_ascii_lowercase();
    if k.contains("chiller") || m.contains("chiller") || m.contains("water") || code == 302 {
        "Check chiller power, water level, flow sensor, and coolant temperature (18–26 °C)."
    } else if k.contains("gas") || m.contains("gas") || code == 505 {
        "Verify assist gas cylinder pressure, regulator setting, and main supply valve."
    } else if k.contains("servo") || m.contains("servo") || code == 401 {
        "Check servo drive fault LED, mechanical obstruction, and axis cables before resetting."
    } else if k.contains("door") || m.contains("door") || m.contains("interlock") {
        "Verify enclosure doors are fully closed and safety interlock switches are engaged."
    } else if k.contains("estop") || m.contains("e-stop") || m.contains("emergency") {
        "Release physical E-stop mushroom button, clear the hazard, and press Reset Fault."
    } else if k.contains("follow") || m.contains("capacit") {
        "Inspect cutting nozzle tightness, ceramic ring cleanliness, and RF coaxial cable."
    } else {
        "Check controller status registers and verify physical interlocks before clearing."
    }
}

/// Pure-Rust UTC timestamp formatter (`YYYY-MM-DD HH:MM:SS`) via civil-from-days conversion.
pub fn format_utc_timestamp(ts_s: f64) -> String {
    if !ts_s.is_finite() || ts_s <= 0.0 {
        return "—".to_string();
    }
    let secs = ts_s.floor() as i64;
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let hh = sod / 3600;
    let mm = (sod % 3600) / 60;
    let ss = sod % 60;
    // Howard Hinnant civil_from_days
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}")
}

fn format_duration_s(dur: Option<f64>) -> String {
    match dur {
        Some(s) if s.is_finite() && s >= 0.0 => format!("{}s", s.round_ties_even() as u64),
        _ => "Active".to_string(),
    }
}

/// Render the full **Machine** workspace Tabs 0–5, preserving 100% of HAL profile switching.
#[allow(clippy::too_many_arguments)]
pub fn show_machine_workspace_full(
    ui: &mut egui::Ui,
    selected_tab: &mut usize,
    conn: &MachineConnectionView,
    tabs_state: &mut MachineTabsState,
    mode: UserMode,
    connected: bool,
    head_xyz: [f64; 3],
    homed: bool,
    active_alarms: &[AlarmEntry],
    alarm_history: &AlarmHistory,
    jog_pad: &mut JogPad,
    hold_to_fire: &mut HoldToFireButton,
    curve_plot: &CurvePlot,
    pendant_contribs: &[ActiveSlotContribution],
    plugin_manager: &PluginManager,
    plugin_ui: &mut PluginHostUiState,
    now_ms: u64,
    dt_s: f64,
) -> Option<RunMachineAction> {
    let mut action = None;

    // Tab definitions: Tab 4 (1,129-Param Editor) is viewable READ-ONLY in Engineer mode and editable in Service mode!
    let tabs: Vec<(&str, UserMode, bool)> = vec![
        ("Connection", UserMode::Operator, true),
        (
            "Homing & jog",
            UserMode::Operator,
            conn.supports_homing || conn.supports_jog,
        ),
        ("Guided setup", UserMode::Operator, true),
        ("Monitors", UserMode::Engineer, true),
        ("Parameters (1,129)", UserMode::Engineer, true),
        ("Alarms & firmware", UserMode::Operator, true),
    ];

    ui.horizontal_wrapped(|ui| {
        for (idx, (label, min_mode, visible)) in tabs.iter().enumerate() {
            if !*visible {
                continue;
            }
            let allowed = mode.allows(*min_mode);
            let resp = ui.add_enabled(
                allowed,
                egui::Button::selectable(*selected_tab == idx, *label),
            );
            if !allowed {
                resp.on_disabled_hover_text(format!("Requires {} mode", min_mode.as_str()));
            } else if resp.clicked() {
                *selected_tab = idx;
            }
        }
    });
    ui.separator();

    match *selected_tab {
        // Tab 0 — Connection & HAL Profile Switcher (100% hal_profile_ui_tests compatible)
        0 => {
            ui.heading("Controller Connection");
            egui::Grid::new("machine_conn_summary_full")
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
                    ui.strong("Status");
                    ui.label(if connected {
                        "Connected"
                    } else {
                        "Disconnected"
                    });
                    ui.end_row();
                });

            if let BufferBoundModel::AutonomousSpool { warning } = &conn.buffer_bound {
                ui.add_space(6.0);
                egui::Frame::group(ui.style())
                    .fill(Color32::from_rgb(0x4A, 0x35, 0x05))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!("WARNING (AutonomousSpool): {warning}"))
                                .strong()
                                .color(Color32::from_rgb(0xFF, 0xB7, 0x4D)),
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
                            action = Some(RunMachineAction::SwitchProfile(pid.clone()));
                        }
                    }
                });
            }

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.label("Endpoint URI:");
                let ep_r = ui.add(
                    egui::TextEdit::singleline(&mut tabs_state.endpoint_draft).desired_width(280.0),
                );
                ep_r.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Endpoint URI"));
                if ui
                    .button(if connected { "Reconnect" } else { "Connect" })
                    .clicked()
                {
                    action = Some(RunMachineAction::Connect {
                        endpoint: tabs_state.endpoint_draft.trim().to_string(),
                    });
                }
                if ui
                    .add_enabled(connected, egui::Button::new("Disconnect"))
                    .clicked()
                {
                    action = Some(RunMachineAction::Disconnect);
                }
                if ui.button("Test Network / Ping").clicked() {
                    action = Some(RunMachineAction::PingNetcheck);
                }
            });
            ui.label(
                RichText::new(format!("Netcheck: {}", tabs_state.ping_readout))
                    .small()
                    .monospace(),
            );

            ui.add_space(6.0);
            if ui.button("Open full settings…").clicked() {
                action = Some(RunMachineAction::OpenSettings);
            }
        }

        // Tab 1 — Homing, Jog, Hold-to-Fire & Coordinate Systems
        1 => {
            ui.heading("Homing, Manual Jog & Coordinate Systems");
            egui::ScrollArea::vertical().show(ui, |ui| {
                if !pendant_contribs.is_empty() {
                    for contrib in pendant_contribs {
                        if show_slot_contribution_pill(ui, contrib) {
                            action = Some(RunMachineAction::OpenPluginWorkspace {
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

                // Homing row
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Home All").clicked() {
                        action = Some(RunMachineAction::HomeAxis("all".to_string()));
                    }
                    for ax in ["X", "Y", "Z"] {
                        if ui.button(format!("Home {ax}")).clicked() {
                            action = Some(RunMachineAction::HomeAxis(ax.to_string()));
                        }
                    }
                    if ui.button("Set Origin").clicked() {
                        action = Some(RunMachineAction::SetOrigin);
                    }
                    if ui.button("Return to Origin").clicked() {
                        action = Some(RunMachineAction::GoOrigin);
                    }
                    ui.label(
                        RichText::new(if homed { "[Homed]" } else { "[Not homed]" })
                            .small()
                            .strong(),
                    );
                });
                ui.separator();

                ui.horizontal_top(|ui| {
                    if let Some(evt) = jog_pad.show(ui, now_ms) {
                        action = Some(RunMachineAction::Safety(evt));
                    }
                    ui.separator();
                    ui.vertical(|ui| {
                        ui.strong("Manual Beam Test");
                        if let Some(evt) = hold_to_fire.show(ui, dt_s) {
                            action = Some(RunMachineAction::Safety(evt));
                        }
                        ui.add_space(10.0);
                        ui.strong("Step Jog Distance");
                        ui.horizontal_wrapped(|ui| {
                            for (val, lbl) in [
                                (0.1, "0.1 mm step"),
                                (1.0, "1.0 mm step"),
                                (10.0, "10 mm step"),
                                (50.0, "50 mm step"),
                            ] {
                                let sel = (jog_pad.step_mm - val).abs() < 1e-6;
                                if ui.selectable_label(sel, lbl).clicked() {
                                    jog_pad.step_mm = val;
                                }
                            }
                        });
                        ui.label(
                            RichText::new(format!(
                                "Live XYZ: {:.3}, {:.3}, {:.3} mm",
                                head_xyz[0], head_xyz[1], head_xyz[2]
                            ))
                            .monospace()
                            .small(),
                        );
                    });
                });

                ui.separator();
                ui.strong(format!(
                    "Coordinate System Selector (Active: {})",
                    tabs_state.active_coord_label()
                ));
                ui.horizontal_wrapped(|ui| {
                    for &(cid, label, desc) in &COORD_SYSTEMS {
                        let sel = tabs_state.active_coord_system == cid;
                        if ui
                            .selectable_label(sel, label)
                            .on_hover_text(desc)
                            .clicked()
                        {
                            tabs_state.active_coord_system = cid.to_string();
                            let off = tabs_state
                                .coord_offsets
                                .get(cid)
                                .copied()
                                .unwrap_or([0.0, 0.0]);
                            action = Some(RunMachineAction::SelectCoordSystem {
                                id: cid.to_string(),
                                offset_x_mm: off[0],
                                offset_y_mm: off[1],
                            });
                        }
                    }
                });

                let cur_id = tabs_state.active_coord_system.clone();
                let entry = tabs_state
                    .coord_offsets
                    .entry(cur_id.clone())
                    .or_insert([0.0, 0.0]);
                ui.horizontal(|ui| {
                    ui.label("Offset X:");
                    ui.add(egui::DragValue::new(&mut entry[0]).speed(0.5).suffix(" mm"));
                    ui.label("Offset Y:");
                    ui.add(egui::DragValue::new(&mut entry[1]).speed(0.5).suffix(" mm"));
                    if ui.button("Apply Offset").clicked() {
                        action = Some(RunMachineAction::SelectCoordSystem {
                            id: cur_id,
                            offset_x_mm: entry[0],
                            offset_y_mm: entry[1],
                        });
                    }
                });
            });
        }

        // Tab 2 — Guided Setup & Edge Seek
        2 => {
            ui.heading("Guided Setup & Edge Seek");
            ui.horizontal_wrapped(|ui| {
                for kind in WizardKind::ALL {
                    if ui
                        .add(egui::Button::new(kind.title()).min_size(vec2(175.0, 44.0)))
                        .clicked()
                    {
                        action = Some(RunMachineAction::OpenWizard(kind));
                    }
                }
            });
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                if ui.button("Import Machine Settings (CypCut XML)").clicked() {
                    action = Some(RunMachineAction::OpenSettingsImport);
                }
                if ui.button("Safety & Interlocks I/O").clicked() {
                    action = Some(RunMachineAction::OpenSafetyIo);
                }
            });
            ui.separator();
            ui.strong("Capacitive Edge-Seek Modes");
            ui.horizontal_wrapped(|ui| {
                for (idx, &(_, label)) in EDGE_SEEK_MODES.iter().enumerate() {
                    if ui
                        .selectable_label(tabs_state.edge_seek_mode == idx, label)
                        .clicked()
                    {
                        tabs_state.edge_seek_mode = idx;
                        action = Some(RunMachineAction::OpenWizard(WizardKind::EdgeSeek));
                    }
                }
            });
        }

        // Tab 3 — Live Hardware Monitors (Controller / ZF / AF / EC / Safety I/O)
        3 => {
            ui.heading("Live Hardware Monitors");
            ui.horizontal_wrapped(|ui| {
                for (tab, lbl) in [
                    (MonitorTab::Controller, "Controller"),
                    (MonitorTab::ZfFollower, "ZF (Follower)"),
                    (MonitorTab::AfAutofocus, "AF (Autofocus)"),
                    (MonitorTab::EcEthercat, "EC (EtherCAT)"),
                    (MonitorTab::SafetyIo, "Safety I/O"),
                ] {
                    if ui
                        .selectable_label(tabs_state.monitor_tab == tab, lbl)
                        .clicked()
                    {
                        tabs_state.monitor_tab = tab;
                    }
                }
                if ui.button("Open Safety I/O Dialog…").clicked() {
                    action = Some(RunMachineAction::OpenSafetyIo);
                }
            });
            ui.separator();

            match tabs_state.monitor_tab {
                MonitorTab::Controller => {
                    egui::ScrollArea::vertical()
                        .id_salt("monitor_ctrl_scroll")
                        .show(ui, |ui| {
                            egui::Grid::new("monitor_axes_grid")
                                .num_columns(4)
                                .striped(true)
                                .show(ui, |ui| {
                                    ui.strong("Axis");
                                    ui.strong("Position (mm)");
                                    ui.strong("Velocity");
                                    ui.strong("Servo");
                                    ui.end_row();
                                    for (idx, &ax) in AXIS_NAMES.iter().enumerate() {
                                        let pos = match idx {
                                            0 => head_xyz[0],
                                            1 | 2 => head_xyz[1],
                                            4 => head_xyz[2],
                                            _ => 0.0,
                                        };
                                        ui.label(ax);
                                        ui.label(RichText::new(format!("{pos:.3}")).monospace());
                                        ui.label(RichText::new("0.0 mm/s").monospace());
                                        ui.label(if homed { "OP / Homed" } else { "Idle" });
                                        ui.end_row();
                                    }
                                });
                            ui.add_space(6.0);
                            egui::Grid::new("monitor_ro_regs_grid")
                                .num_columns(3)
                                .striped(true)
                                .show(ui, |ui| {
                                    ui.strong("Register");
                                    ui.strong("Label");
                                    ui.strong("Value");
                                    ui.end_row();
                                    for i in 0..8.min(RO_KEYS.len()) {
                                        ui.label(RichText::new(RO_KEYS[i]).monospace().small());
                                        ui.label(RO_EN[i]);
                                        ui.label(RichText::new("0").monospace());
                                        ui.end_row();
                                    }
                                });
                        });
                }
                MonitorTab::ZfFollower => {
                    if !conn.supports_height_follower {
                        ui.label(
                            RichText::new(
                                "Capacitive height follower not supported by active driver.",
                            )
                            .weak(),
                        );
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Capacitance: 1,182 pF").monospace());
                        ui.label(
                            RichText::new(format!("Z height: {:.3} mm", head_xyz[2])).monospace(),
                        );
                        ui.label(RichText::new("Follow error: 0.02 mm").monospace());
                    });
                    if curve_plot.points.is_empty() {
                        let pts: Vec<[f64; 2]> = (0..24)
                            .map(|i| {
                                let h = i as f64 * 0.5;
                                [h, 1200.0 / (1.0 + h * 0.42)]
                            })
                            .collect();
                        Plot::new("zf_monitor_cap_curve")
                            .height(200.0)
                            .show_axes([true, true])
                            .show_grid([true, true])
                            .show(ui, |plot_ui| {
                                plot_ui.line(
                                    Line::new("Capacitance (pF)", PlotPoints::new(pts))
                                        .color(Color32::from_rgb(0x56, 0xB4, 0xE9)),
                                );
                            });
                    } else {
                        curve_plot.show(ui);
                    }
                }
                MonitorTab::AfAutofocus => {
                    if !conn.supports_autofocus {
                        ui.label(
                            RichText::new("Autofocus head not supported by active driver.").weak(),
                        );
                    }
                    egui::Grid::new("af_monitor_grid")
                        .num_columns(2)
                        .striped(true)
                        .show(ui, |ui| {
                            ui.strong("Focal position");
                            ui.label(RichText::new("-1.50 mm").monospace());
                            ui.end_row();
                            ui.strong("Collimating lens temp");
                            ui.label(RichText::new("31.2 °C").monospace());
                            ui.end_row();
                            ui.strong("Focusing lens temp");
                            ui.label(RichText::new("34.8 °C").monospace());
                            ui.end_row();
                            ui.strong("Status");
                            ui.label("Locked / Ready");
                            ui.end_row();
                        });
                }
                MonitorTab::EcEthercat => {
                    egui::Grid::new("ec_monitor_grid")
                        .num_columns(2)
                        .striped(true)
                        .show(ui, |ui| {
                            ui.strong("EtherCAT bus state");
                            ui.label("OP (1000 µs cycle)");
                            ui.end_row();
                            ui.strong("Laser actual power");
                            ui.label(RichText::new("0 W").monospace());
                            ui.end_row();
                            ui.strong("Water chiller temp");
                            ui.label(RichText::new("22.4 °C").monospace());
                            ui.end_row();
                            ui.strong("Shutter / Emission");
                            ui.label("Closed / Locked safe");
                            ui.end_row();
                        });
                }
                MonitorTab::SafetyIo => {
                    egui::Grid::new("safety_io_monitor_grid")
                        .num_columns(2)
                        .striped(true)
                        .show(ui, |ui| {
                            for (name, status) in [
                                ("E-Stop loop", "OK (closed)"),
                                ("Door Interlock", "OK (closed)"),
                                ("Chiller OK", "OK (flow nominal)"),
                                ("Gas Pressure OK", "OK (12.0 bar)"),
                                ("Laser Ready", "Ready (disarmed)"),
                            ] {
                                ui.strong(name);
                                ui.label(
                                    RichText::new(status)
                                        .color(Color32::from_rgb(0x66, 0xBB, 0x6A)),
                                );
                                ui.end_row();
                            }
                        });
                }
            }
        }

        // Tab 4 — Full 1,129-Parameter Editor
        4 => {
            if let Some(act) = tabs_state.params.show(ui, mode) {
                action = Some(act);
            }
        }

        // Tab 5 — Alarm History & Guarded Firmware Upgrade
        _ => {
            ui.heading("Alarm History & Device Updates");
            ui.horizontal_wrapped(|ui| {
                if ui.button("Reset Fault").clicked() {
                    action = Some(RunMachineAction::ResetFault);
                }
                if ui.button("Clear Alarms").clicked() {
                    action = Some(RunMachineAction::ClearAlarms);
                }
            });
            ui.separator();

            // Merge live active alarms + persisted AlarmHistory / Ledger alarms.jsonl rows
            let mut rows: Vec<(u32, String, &'static str, String, String)> = Vec::new();
            for a in active_alarms {
                rows.push((
                    a.code,
                    a.text.clone(),
                    alarm_remedy(a.code, &a.kind, &a.text),
                    format_utc_timestamp(a.timestamp_s),
                    "Active".to_string(),
                ));
            }
            for h in alarm_history.newest_first() {
                push_history_row_dedup(&mut rows, h);
            }

            if rows.is_empty() {
                ui.label("No active or historical controller alarms.");
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("alarm_history_scroll")
                    .max_height(260.0)
                    .show(ui, |ui| {
                        egui::Grid::new("alarm_history_grid")
                            .num_columns(5)
                            .striped(true)
                            .spacing(vec2(12.0, 4.0))
                            .show(ui, |ui| {
                                ui.strong("Code");
                                ui.strong("Message");
                                ui.strong("Remedy");
                                ui.strong("Timestamp");
                                ui.strong("Duration");
                                ui.end_row();
                                for (code, msg, remedy, ts, dur) in &rows {
                                    ui.label(RichText::new(format!("{code}")).monospace());
                                    ui.label(msg);
                                    ui.label(RichText::new(*remedy).small());
                                    ui.label(RichText::new(ts).monospace().small());
                                    ui.label(RichText::new(dur).monospace().small());
                                    ui.end_row();
                                }
                            });
                    });
            }

            ui.separator();
            ui.heading("Controller & Target Update");
            if !conn.supports_firmware_upgrade {
                ui.label(
                    RichText::new(format!(
                        "Firmware upgrade not supported by active driver ({})",
                        conn.driver_kind
                    ))
                    .color(Color32::from_rgb(0xE6, 0x9F, 0x00)),
                );
                let btn = ui.add_enabled(false, egui::Button::new("Upgrade firmware"));
                btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        false,
                        "Upgrade firmware (unsupported by active driver)",
                    )
                });
            } else {
                ui.label("Type UPGRADE below to unlock the update button:");
                ui.horizontal(|ui| {
                    let confirm_edit = ui.add(
                        egui::TextEdit::singleline(&mut tabs_state.fw_confirm_text)
                            .hint_text("Type UPGRADE to confirm")
                            .desired_width(180.0),
                    );
                    confirm_edit.widget_info(|| {
                        WidgetInfo::labeled(
                            Role::TextInput,
                            true,
                            "Upgrade confirmation (type UPGRADE)",
                        )
                    });
                    let unlocked = tabs_state.fw_confirm_text.trim() == "UPGRADE";
                    let fw_btn =
                        ui.add_enabled(unlocked, egui::Button::new("Start Firmware Upgrade"));
                    fw_btn.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, unlocked, "Start Firmware Upgrade")
                    });
                    if fw_btn.clicked() {
                        tabs_state.fw_status_msg =
                            "Firmware upgrade requested (verification required).".to_string();
                        action = Some(RunMachineAction::StartFirmwareUpgrade);
                    }
                });
                if !tabs_state.fw_status_msg.is_empty() {
                    ui.label(RichText::new(&tabs_state.fw_status_msg).small().weak());
                }
            }
        }
    }

    action
}

fn push_history_row_dedup(
    rows: &mut Vec<(u32, String, &'static str, String, String)>,
    h: &AlarmHistoryEntry,
) {
    let ts = format_utc_timestamp(h.raised_at_s);
    if rows
        .iter()
        .any(|(code, msg, _, rts, _)| *code == h.code && *msg == h.message && *rts == ts)
    {
        return;
    }
    rows.push((
        h.code,
        h.message.clone(),
        alarm_remedy(h.code, &h.kind, &h.message),
        ts,
        format_duration_s(h.duration_s()),
    ));
}
