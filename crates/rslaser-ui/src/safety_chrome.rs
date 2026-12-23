//! ISA-101 safety chrome: `StateBanner`, wrapping `56px` `RunBar`, global `Esc`/`F12`
//! emergency `safe_halt` (active even inside modal dialogs), `Space` one-way `Hold`
//! (skipped when a text input has focus), `MotionKeyGuard` (`F5`/`F6`/`Shift+F6`),
//! `JogPad` 100 ms dead-man keepalive & multi-touch/focus-loss release, and
//! `HoldToFireButton` 0.5 s armed hold.

use egui::{
    Align, Color32, CornerRadius, Event, Key, Layout, Margin, Rect, RichText, Role, Sense, Stroke,
    TouchPhase, Vec2, WidgetInfo, vec2,
};
use rslaser_machine::SafetyState;
use serde::{Deserialize, Serialize};

pub const RUN_BAR_HEIGHT_PX: f32 = 56.0;
pub const JOG_KEEPALIVE_MS: u64 = 100;
pub const HOLD_TO_FIRE_SECS: f64 = 0.5;
pub const GLOBAL_HALT_KEYS: [Key; 2] = [Key::Escape, Key::F12];

/// Standard danger-red fill shared across every theme for the STOP button (docs/SAFETY.md).
pub const STOP_RED_FILL: Color32 = Color32::from_rgb(0xC6, 0x28, 0x28);
pub const STOP_RED_HOVER: Color32 = Color32::from_rgb(0xD3, 0x2F, 0x2F);
pub const SIMULATOR_VIOLET: Color32 = Color32::from_rgb(0x5B, 0x3C, 0xC4);
pub const ARMED_AMBER: Color32 = Color32::from_rgb(0xF5, 0xB4, 0x00);
pub const FAULT_DARK_RED: Color32 = Color32::from_rgb(0x7F, 0x00, 0x00);
pub const RUNNING_SLATE: Color32 = Color32::from_rgb(0x3D, 0x44, 0x50);
pub const NEUTRAL_GREY: Color32 = Color32::from_rgb(0x35, 0x3A, 0x42);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BannerTone {
    Offline,
    SafeDisarmed,
    ArmedDanger,
    Running,
    PausedWarning,
    FaultCritical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateBannerAction {
    Connect,
    ArmToggle,
    HomeAxes,
    ResetAlarm,
    AlarmDetails,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateBanner {
    pub tone: BannerTone,
    pub headline: String,
    pub detail: String,
    pub accessible_label: String,
}

impl StateBanner {
    pub fn from_safety_state(state: &SafetyState) -> Self {
        match state {
            SafetyState::Offline { latched_fault: None } => Self {
                tone: BannerTone::Offline,
                headline: "OFFLINE".to_string(),
                detail: "Controller not connected. Connect or switch to Simulator mode.".to_string(),
                accessible_label: "Machine state: Offline, controller not connected".to_string(),
            },
            SafetyState::Offline {
                latched_fault: Some(rec),
            } => Self {
                tone: BannerTone::FaultCritical,
                headline: format!("OFFLINE — FAULT: {}", rec.reason),
                detail: "Previous fault remained latched while offline. Inspect alarms before reconnecting.".to_string(),
                accessible_label: format!("Machine state: Offline with latched fault {}", rec.reason),
            },
            SafetyState::Disarmed => Self {
                tone: BannerTone::SafeDisarmed,
                headline: "DISARMED".to_string(),
                detail: "Laser output locked safe. Motion and Dry Run are available.".to_string(),
                accessible_label: "Machine state: Disarmed, laser output locked safe".to_string(),
            },
            SafetyState::Armed {
                keep_after_next_job,
            } => {
                let detail = if *keep_after_next_job {
                    "LASER ARMED (stays armed after next job). Wear safety glasses and clear beam path."
                } else {
                    "LASER ARMED. Wear safety glasses and clear beam path."
                };
                Self {
                    tone: BannerTone::ArmedDanger,
                    headline: "ARMED".to_string(),
                    detail: detail.to_string(),
                    accessible_label: format!("Hazard warning: Laser Armed. {detail}"),
                }
            }
            SafetyState::Running { armed: true } => Self {
                tone: BannerTone::Running,
                headline: "RUNNING — ARMED".to_string(),
                detail: "Active cutting job with laser enabled. Space = Hold, Esc / F12 = STOP.".to_string(),
                accessible_label: "Machine state: Running cutting job with laser armed".to_string(),
            },
            SafetyState::Running { armed: false } => Self {
                tone: BannerTone::Running,
                headline: "DRY RUN".to_string(),
                detail: "Active dry run with laser output locked off. Space = Hold, Esc / F12 = STOP.".to_string(),
                accessible_label: "Machine state: Dry run active, laser disabled".to_string(),
            },
            SafetyState::Paused {
                armed,
                has_breakpoint,
            } => {
                let extra = if *has_breakpoint {
                    " (paused at breakpoint)"
                } else {
                    ""
                };
                let arm_note = if *armed { "laser armed" } else { "laser disarmed" };
                Self {
                    tone: BannerTone::PausedWarning,
                    headline: format!("HOLD{extra}"),
                    detail: format!("Motion paused ({arm_note}). Press Start to resume or Stop to cancel."),
                    accessible_label: format!("Machine state: Hold{extra}, {arm_note}"),
                }
            }
            SafetyState::Fault(rec) => {
                let headline = rslaser_machine::fault_text::headline(&rec.reason);
                Self {
                    tone: BannerTone::FaultCritical,
                    headline: format!("ALARM / FAULT — {headline}"),
                    detail: format!(
                        "{} — Clear the physical hazard, inspect alarm details, then press Reset alarm.",
                        rec.reason
                    ),
                    accessible_label: format!("Critical fault alarm: {}. Remedy required.", rec.reason),
                }
            }
        }
    }

    pub fn palette(&self) -> (Color32, Color32, &'static str) {
        match self.tone {
            BannerTone::Offline => (
                Color32::from_rgb(0x2A, 0x2E, 0x34),
                Color32::from_rgb(0xD8, 0xDD, 0xE3),
                "OFFLINE",
            ),
            BannerTone::SafeDisarmed => (NEUTRAL_GREY, Color32::from_rgb(0xE6, 0xE8, 0xEB), "SAFE"),
            BannerTone::ArmedDanger => (ARMED_AMBER, Color32::BLACK, "HAZARD"),
            BannerTone::Running => (RUNNING_SLATE, Color32::WHITE, "ACTIVE"),
            BannerTone::PausedWarning => {
                (Color32::from_rgb(0x4E, 0x55, 0x62), Color32::WHITE, "HOLD")
            }
            BannerTone::FaultCritical => (FAULT_DARK_RED, Color32::WHITE, "CRITICAL"),
        }
    }

    pub fn show(&self, ui: &mut egui::Ui) {
        let _ = self.show_interactive(ui, false, true, false, None);
    }

    /// Full ISA-101 banner with optional `SIMULATOR` violet chip, `Home axes` prompt,
    /// and expandable Alarm Block (`E-STOP`/`ALARM`/`FAULT`, code, remedy, `Reset alarm`, `Details`).
    pub fn show_interactive(
        &self,
        ui: &mut egui::Ui,
        simulator_mode: bool,
        homed: bool,
        compact_for_run_ws: bool,
        alarm_code: Option<&str>,
    ) -> Option<StateBannerAction> {
        let (bg, fg, badge) = self.palette();
        let mut action = None;

        egui::Frame::new()
            .fill(bg)
            .inner_margin(Margin::symmetric(12, 6))
            .stroke(Stroke::new(
                if matches!(self.tone, BannerTone::ArmedDanger | BannerTone::FaultCritical) {
                    2.0
                } else {
                    1.0
                },
                if self.tone == BannerTone::ArmedDanger {
                    Color32::BLACK
                } else if self.tone == BannerTone::FaultCritical {
                    STOP_RED_FILL
                } else {
                    Color32::from_gray(80)
                },
            ))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    // Crisp icon text badge (never color alone, zero missing-glyph risk)
                    let icon = match self.tone {
                        BannerTone::Offline => "[OFF]",
                        BannerTone::SafeDisarmed => "[OK]",
                        BannerTone::ArmedDanger => "[!]",
                        BannerTone::Running => "[>]",
                        BannerTone::PausedWarning => "[||]",
                        BannerTone::FaultCritical => "[X]",
                    };
                    let head_resp = ui.label(
                        RichText::new(format!("{icon} {badge}: {}", self.headline))
                            .strong()
                            .size(14.0)
                            .color(fg),
                    );
                    let accessible = self.accessible_label.clone();
                    head_resp.widget_info(move || {
                        WidgetInfo::labeled(Role::Label, true, accessible.clone())
                    });

                    if simulator_mode {
                        egui::Frame::new()
                            .fill(SIMULATOR_VIOLET)
                            .corner_radius(CornerRadius::same(4))
                            .inner_margin(Margin::symmetric(6, 2))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new("SIMULATOR")
                                        .small()
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                            });
                    }

                    if !compact_for_run_ws {
                        if let Some(code) = alarm_code {
                            ui.label(
                                RichText::new(format!("[{code}]"))
                                    .monospace()
                                    .small()
                                    .color(fg),
                            );
                        }
                        ui.label(RichText::new(&self.detail).small().color(fg));
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        match self.tone {
                            BannerTone::FaultCritical => {
                                if ui.button(RichText::new("Details").strong()).clicked() {
                                    action = Some(StateBannerAction::AlarmDetails);
                                }
                                if ui
                                    .button(RichText::new("Reset alarm").strong())
                                    .clicked()
                                {
                                    action = Some(StateBannerAction::ResetAlarm);
                                }
                            }
                            BannerTone::Offline => {
                                if ui.button("Connect…").clicked() {
                                    action = Some(StateBannerAction::Connect);
                                }
                            }
                            BannerTone::ArmedDanger => {
                                if ui.button(RichText::new("Disarm").strong()).clicked() {
                                    action = Some(StateBannerAction::ArmToggle);
                                }
                            }
                            BannerTone::SafeDisarmed => {
                                if ui.button("Arm laser").clicked() {
                                    action = Some(StateBannerAction::ArmToggle);
                                }
                            }
                            _ => {}
                        }
                        if !homed && !matches!(self.tone, BannerTone::Offline | BannerTone::FaultCritical) {
                            if ui.button("Home axes").clicked() {
                                action = Some(StateBannerAction::HomeAxes);
                            }
                        }
                    });
                });

                // Expanded Alarm Block for critical faults
                if self.tone == BannerTone::FaultCritical && !compact_for_run_ws {
                    ui.add_space(4.0);
                    egui::Frame::new()
                        .fill(STOP_RED_FILL)
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new("Remedy: Verify E-stop loop, doors, chiller, and gas pressure before resetting.")
                                        .color(Color32::WHITE)
                                        .strong(),
                                );
                            });
                        });
                }
            });

        action
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunBarAction {
    Frame,
    Arm,
    Disarm,
    Start,
    Hold,
    Stop,
    ResetAlarm,
    ResumeBreakpoint,
}

#[derive(Debug, Clone, Default)]
pub struct RunBar {
    pub enabled_actions: Vec<RunBarAction>,
    pub wrapping: bool,
    pub progress: f32,
    pub eta_text: String,
    pub hide_duplicates_in_run_ws: bool,
}

impl RunBar {
    pub fn show(&mut self, ui: &mut egui::Ui, state: &SafetyState) -> Option<RunBarAction> {
        self.show_with_options(ui, state, false, self.progress, &self.eta_text.clone())
    }

    /// Persistent bottom bar (`56px` min target height), wrapping cleanly into 1, 2, or 3 rows
    /// at narrow widths with full text labels and AccessKit names. Never inside a scroll area.
    pub fn show_with_options(
        &mut self,
        ui: &mut egui::Ui,
        state: &SafetyState,
        in_run_workspace: bool,
        progress: f32,
        eta_text: &str,
    ) -> Option<RunBarAction> {
        self.hide_duplicates_in_run_ws = in_run_workspace;
        self.progress = progress.clamp(0.0, 1.0);
        self.eta_text = eta_text.to_string();

        let width = ui.available_width();
        self.wrapping = width < 820.0;

        let is_running = matches!(state, SafetyState::Running { .. });
        let is_paused = matches!(state, SafetyState::Paused { .. });
        let has_bp = matches!(
            state,
            SafetyState::Paused {
                has_breakpoint: true,
                ..
            }
        );
        let is_fault = matches!(state, SafetyState::Fault(_));
        let is_offline = matches!(state, SafetyState::Offline { .. });
        let is_armed = state.is_armed();

        self.enabled_actions.clear();
        if !is_offline && !is_fault && !is_running {
            self.enabled_actions.push(RunBarAction::Frame);
            self.enabled_actions.push(RunBarAction::Start);
        }
        if is_running {
            self.enabled_actions.push(RunBarAction::Hold);
        }
        if has_bp {
            self.enabled_actions.push(RunBarAction::ResumeBreakpoint);
        }
        if is_fault {
            self.enabled_actions.push(RunBarAction::ResetAlarm);
        }
        if !is_offline && !is_fault {
            self.enabled_actions.push(if is_armed {
                RunBarAction::Disarm
            } else {
                RunBarAction::Arm
            });
        }
        self.enabled_actions.push(RunBarAction::Stop);

        let mut clicked = None;
        let btn_h = RUN_BAR_HEIGHT_PX - 12.0; // crisp 44px inside 56px padded bar

        egui::Frame::new()
            .fill(ui.visuals().panel_fill)
            .stroke(Stroke::new(
                1.0,
                ui.visuals().widgets.noninteractive.bg_stroke.color,
            ))
            .inner_margin(Margin::symmetric(8, 6))
            .show(ui, |ui| {
                ui.set_min_height(RUN_BAR_HEIGHT_PX - 12.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);

                    // Compact state pill
                    let banner = StateBanner::from_safety_state(state);
                    let (bg, fg, _) = banner.palette();
                    egui::Frame::new()
                        .fill(bg)
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(state.as_str().to_ascii_uppercase())
                                    .strong()
                                    .color(fg),
                            );
                        });

                    if !in_run_workspace {
                        let start_enabled = !is_offline && !is_fault;
                        let start_label = if is_paused { "Resume" } else { "Start" };
                        if ui
                            .add_enabled(
                                start_enabled,
                                egui::Button::new(RichText::new(start_label).strong())
                                    .min_size(vec2(78.0, btn_h)),
                            )
                            .on_hover_text("Start job (F5)")
                            .clicked()
                        {
                            clicked = Some(if has_bp {
                                RunBarAction::ResumeBreakpoint
                            } else {
                                RunBarAction::Start
                            });
                        }

                        if ui
                            .add_enabled(
                                is_running,
                                egui::Button::new(RichText::new("Hold").strong())
                                    .min_size(vec2(68.0, btn_h)),
                            )
                            .on_hover_text("One-way Hold (Space)")
                            .clicked()
                        {
                            clicked = Some(RunBarAction::Hold);
                        }
                    }

                    // Extra-wide danger-red STOP button — ALWAYS visible and discoverable via AccessKit label "Stop"
                    let stop_btn = egui::Button::new(
                        RichText::new("Stop")
                            .strong()
                            .size(16.0)
                            .color(Color32::WHITE),
                    )
                    .fill(STOP_RED_FILL)
                    .stroke(Stroke::new(2.0, Color32::WHITE))
                    .min_size(vec2(108.0, btn_h));
                    let stop_resp = ui.add(stop_btn).on_hover_text("Emergency Stop (Esc / F12)");
                    stop_resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Stop"));
                    if stop_resp.clicked() {
                        clicked = Some(RunBarAction::Stop);
                    }

                    if !in_run_workspace {
                        if ui
                            .add_enabled(
                                !is_offline && !is_fault && !is_running,
                                egui::Button::new("Frame").min_size(vec2(68.0, btn_h)),
                            )
                            .on_hover_text("Trace bounding box (F6)")
                            .clicked()
                        {
                            clicked = Some(RunBarAction::Frame);
                        }

                        let dry_btn = egui::Button::new("Dry run").min_size(vec2(74.0, btn_h));
                        if ui
                            .add_enabled(!is_offline && !is_fault && !is_running, dry_btn)
                            .on_hover_text("Run job with laser locked off (Shift+F6)")
                            .clicked()
                        {
                            clicked = Some(RunBarAction::Start);
                        }

                        let arm_label = if is_armed { "Disarm" } else { "Arm" };
                        let arm_btn = if is_armed {
                            egui::Button::new(
                                RichText::new(arm_label).strong().color(Color32::BLACK),
                            )
                            .fill(ARMED_AMBER)
                            .min_size(vec2(74.0, btn_h))
                        } else {
                            egui::Button::new(arm_label).min_size(vec2(74.0, btn_h))
                        };
                        if ui.add_enabled(!is_offline && !is_fault, arm_btn).clicked() {
                            clicked = Some(if is_armed {
                                RunBarAction::Disarm
                            } else {
                                RunBarAction::Arm
                            });
                        }

                        if is_fault
                            && ui
                                .add(egui::Button::new("Reset alarm").min_size(vec2(96.0, btn_h)))
                                .clicked()
                        {
                            clicked = Some(RunBarAction::ResetAlarm);
                        }
                    }

                    // Progress bar & ETA (always visible)
                    let bar_w = if width < 520.0 { 110.0 } else { 150.0 };
                    ui.add(
                        egui::ProgressBar::new(self.progress)
                            .desired_width(bar_w)
                            .show_percentage(),
                    );
                    if !eta_text.is_empty() {
                        ui.label(RichText::new(eta_text).monospace().small());
                    }
                });
            });

        clicked
    }
}

/// Guards `F5`/`F6`/`Shift+F6` motion keys against accidental repeat or unfocused triggers.
#[derive(Debug, Clone, Default)]
pub struct MotionKeyGuard {
    pub f5_active: bool,
    pub f6_active: bool,
}

impl MotionKeyGuard {
    pub fn handle_key(
        &mut self,
        key: Key,
        pressed: bool,
        text_focused: bool,
    ) -> Option<SafetyChromeEvent> {
        self.handle_key_with_shift(key, pressed, text_focused, false)
    }

    pub fn handle_key_with_shift(
        &mut self,
        key: Key,
        pressed: bool,
        text_focused: bool,
        shift: bool,
    ) -> Option<SafetyChromeEvent> {
        if text_focused {
            return None;
        }
        match key {
            Key::F5 => {
                if pressed {
                    if self.f5_active {
                        return None; // ignore key-repeat
                    }
                    self.f5_active = true;
                    Some(SafetyChromeEvent::MotionKey {
                        key: "F5".to_string(),
                        pressed: true,
                    })
                } else if self.f5_active {
                    self.f5_active = false;
                    Some(SafetyChromeEvent::MotionKey {
                        key: "F5".to_string(),
                        pressed: false,
                    })
                } else {
                    None
                }
            }
            Key::F6 => {
                let label = if shift { "Shift+F6" } else { "F6" };
                if pressed {
                    if self.f6_active {
                        return None; // ignore key-repeat
                    }
                    self.f6_active = true;
                    Some(SafetyChromeEvent::MotionKey {
                        key: label.to_string(),
                        pressed: true,
                    })
                } else if self.f6_active {
                    self.f6_active = false;
                    Some(SafetyChromeEvent::MotionKey {
                        key: label.to_string(),
                        pressed: false,
                    })
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JogDirection {
    PosX,
    NegX,
    PosY,
    NegY,
    PosZ,
    NegZ,
}

impl JogDirection {
    pub const fn label(self) -> &'static str {
        match self {
            Self::PosX => "X+",
            Self::NegX => "X-",
            Self::PosY => "Y+",
            Self::NegY => "Y-",
            Self::PosZ => "Z+",
            Self::NegZ => "Z-",
        }
    }

    pub const fn accessible_name(self) -> &'static str {
        match self {
            Self::PosX => "Jog X plus",
            Self::NegX => "Jog X minus",
            Self::PosY => "Jog Y plus",
            Self::NegY => "Jog Y minus",
            Self::PosZ => "Jog Z plus",
            Self::NegZ => "Jog Z minus",
        }
    }
}

/// Touch/pointer jog pad with `52×52px` targets, 100 ms dead-man keepalive,
/// multi-touch `Event::Touch` handling, and immediate focus-loss cutoff.
#[derive(Debug, Clone)]
pub struct JogPad {
    pub active_dir: Option<JogDirection>,
    pub last_keepalive_ms: u64,
    pub step_mm: f64,
    pub speed_mm_s: f64,
    pub fast_mode: bool,
    pub imperial: bool,
    pub active_touch_id: Option<u64>,
    pub origin_clicked: bool,
}

impl Default for JogPad {
    fn default() -> Self {
        Self {
            active_dir: None,
            last_keepalive_ms: 0,
            step_mm: 0.0, // 0.0 = Continuous
            speed_mm_s: 50.0,
            fast_mode: false,
            imperial: false,
            active_touch_id: None,
            origin_clicked: false,
        }
    }
}

impl JogPad {
    pub fn press(&mut self, dir: JogDirection, now_ms: u64) -> SafetyChromeEvent {
        self.active_dir = Some(dir);
        self.last_keepalive_ms = now_ms;
        SafetyChromeEvent::JogStart(dir)
    }

    pub fn tick(&mut self, now_ms: u64, window_focused: bool) -> Option<SafetyChromeEvent> {
        let dir = self.active_dir?;
        if !window_focused {
            return self.release();
        }
        if now_ms.saturating_sub(self.last_keepalive_ms) >= JOG_KEEPALIVE_MS {
            self.last_keepalive_ms = now_ms;
            return Some(SafetyChromeEvent::JogKeepalive(dir));
        }
        None
    }

    pub fn release(&mut self) -> Option<SafetyChromeEvent> {
        self.active_touch_id = None;
        if self.active_dir.take().is_some() {
            Some(SafetyChromeEvent::JogStop)
        } else {
            None
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, now_ms: u64) -> Option<SafetyChromeEvent> {
        let mut emitted: Option<SafetyChromeEvent> = None;
        let window_focused = ui.ctx().input(|i| i.viewport().focused.unwrap_or(true));
        self.origin_clicked = false;

        // Collect raw touch events so multi-touch Start/Move/End/Cancel immediately drive dead-man.
        let touch_events: Vec<(u64, TouchPhase, egui::Pos2)> = ui.ctx().input(|i| {
            i.events
                .iter()
                .filter_map(|ev| match ev {
                    Event::Touch { id, phase, pos, .. } => Some((id.0, *phase, *pos)),
                    _ => None,
                })
                .collect()
        });

        let cell = vec2(52.0, 52.0);
        let mut cell_rects: Vec<(JogDirection, Rect)> = Vec::with_capacity(6);
        let mut any_held_now = false;

        // Machine axes NEVER mirror in RTL languages (X+ stays right, Y+ up).
        ui.with_layout(Layout::top_down(Align::Center), |ui| {
            ui.allocate_ui_with_layout(
                vec2(cell.x * 4.5 + 24.0, cell.y * 3.0 + 16.0),
                Layout::left_to_right(Align::Min),
                |ui| {
                    // 3x3 cross grid for Y+, X-, Origin, X+, Y-
                    egui::Grid::new("jog_pad_cross_grid")
                        .spacing(vec2(4.0, 4.0))
                        .show(ui, |ui| {
                            // Row 0: [ ] [Y+] [ ]
                            ui.allocate_space(cell);
                            if let Some((r, evt)) =
                                self.draw_cell(ui, cell, JogDirection::PosY, now_ms)
                            {
                                cell_rects.push((JogDirection::PosY, r));
                                if evt.is_some() {
                                    emitted = evt;
                                }
                            }
                            if self.active_dir == Some(JogDirection::PosY) {
                                any_held_now = true;
                            }
                            ui.allocate_space(cell);
                            ui.end_row();

                            // Row 1: [X-] [Origin] [X+]
                            if let Some((r, evt)) =
                                self.draw_cell(ui, cell, JogDirection::NegX, now_ms)
                            {
                                cell_rects.push((JogDirection::NegX, r));
                                if evt.is_some() {
                                    emitted = evt;
                                }
                            }
                            if self.active_dir == Some(JogDirection::NegX) {
                                any_held_now = true;
                            }

                            let origin_resp = ui
                                .add(egui::Button::new("Origin").min_size(cell))
                                .on_hover_text("Go to program origin (0, 0)");
                            origin_resp.widget_info(|| {
                                WidgetInfo::labeled(Role::Button, true, "Go to program origin")
                            });
                            if origin_resp.clicked() {
                                self.origin_clicked = true;
                            }

                            if let Some((r, evt)) =
                                self.draw_cell(ui, cell, JogDirection::PosX, now_ms)
                            {
                                cell_rects.push((JogDirection::PosX, r));
                                if evt.is_some() {
                                    emitted = evt;
                                }
                            }
                            if self.active_dir == Some(JogDirection::PosX) {
                                any_held_now = true;
                            }
                            ui.end_row();

                            // Row 2: [ ] [Y-] [ ]
                            ui.allocate_space(cell);
                            if let Some((r, evt)) =
                                self.draw_cell(ui, cell, JogDirection::NegY, now_ms)
                            {
                                cell_rects.push((JogDirection::NegY, r));
                                if evt.is_some() {
                                    emitted = evt;
                                }
                            }
                            if self.active_dir == Some(JogDirection::NegY) {
                                any_held_now = true;
                            }
                            ui.allocate_space(cell);
                            ui.end_row();
                        });

                    ui.add_space(12.0);

                    // Z column
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                        if let Some((r, evt)) = self.draw_cell(ui, cell, JogDirection::PosZ, now_ms)
                        {
                            cell_rects.push((JogDirection::PosZ, r));
                            if evt.is_some() {
                                emitted = evt;
                            }
                        }
                        if self.active_dir == Some(JogDirection::PosZ) {
                            any_held_now = true;
                        }
                        ui.allocate_space(cell);
                        if let Some((r, evt)) = self.draw_cell(ui, cell, JogDirection::NegZ, now_ms)
                        {
                            cell_rects.push((JogDirection::NegZ, r));
                            if evt.is_some() {
                                emitted = evt;
                            }
                        }
                        if self.active_dir == Some(JogDirection::NegZ) {
                            any_held_now = true;
                        }
                    });
                },
            );

            ui.add_space(6.0);
            // Step selector: Continuous · 0.1 · 1 · 10 mm (or 0.005 · 0.05 · 0.5 in)
            let steps: [(f64, &str); 4] = if self.imperial {
                [
                    (0.0, "Cont."),
                    (0.005 * 25.4, "0.005\""),
                    (0.05 * 25.4, "0.05\""),
                    (0.5 * 25.4, "0.5\""),
                ]
            } else {
                [
                    (0.0, "Cont."),
                    (0.1, "0.1 mm"),
                    (1.0, "1 mm"),
                    (10.0, "10 mm"),
                ]
            };
            ui.horizontal_wrapped(|ui| {
                for (val, label) in steps {
                    let selected = (self.step_mm - val).abs() < 1e-6;
                    if ui.selectable_label(selected, label).clicked() {
                        self.step_mm = val;
                    }
                }
            });

            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut self.fast_mode, "Fast");
                ui.label("Speed:");
                ui.add(
                    egui::DragValue::new(&mut self.speed_mm_s)
                        .range(1.0..=500.0)
                        .suffix(" mm/s"),
                );
            });
        });

        // Handle raw multi-touch phases explicitly (Cancel/End always kill jog immediately).
        for (id, phase, pos) in touch_events {
            match phase {
                TouchPhase::Start => {
                    if let Some((dir, _)) = cell_rects.iter().find(|(_, r)| r.contains(pos)) {
                        self.active_touch_id = Some(id);
                        emitted = Some(self.press(*dir, now_ms));
                        any_held_now = true;
                    }
                }
                TouchPhase::Move => {
                    if self.active_touch_id == Some(id) {
                        let still_inside = self
                            .active_dir
                            .and_then(|d| cell_rects.iter().find(|(cd, _)| *cd == d))
                            .is_some_and(|(_, r)| r.contains(pos));
                        if still_inside {
                            any_held_now = true;
                        } else {
                            emitted = self.release();
                        }
                    }
                }
                TouchPhase::End | TouchPhase::Cancel => {
                    if self.active_touch_id == Some(id) || self.active_dir.is_some() {
                        emitted = self.release();
                    }
                }
            }
        }

        // Check dead-man keepalive or focus-loss / release cutoff.
        if emitted.is_none() {
            if self.active_dir.is_some() && (!window_focused || !any_held_now) {
                emitted = self.release();
            } else {
                emitted = self.tick(now_ms, window_focused);
            }
        }

        emitted
    }

    fn draw_cell(
        &mut self,
        ui: &mut egui::Ui,
        size: Vec2,
        dir: JogDirection,
        now_ms: u64,
    ) -> Option<(Rect, Option<SafetyChromeEvent>)> {
        let is_active = self.active_dir == Some(dir);
        let btn = egui::Button::new(RichText::new(dir.label()).strong().size(15.0))
            .min_size(size)
            .selected(is_active)
            .sense(Sense::click_and_drag());
        let resp = ui.add(btn).on_hover_text(dir.accessible_name());
        resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, dir.accessible_name()));

        let mut evt = None;
        if resp.is_pointer_button_down_on() {
            if self.active_dir != Some(dir) {
                evt = Some(self.press(dir, now_ms));
            }
        } else if is_active && resp.drag_stopped() {
            evt = self.release();
        }
        Some((resp.rect, evt))
    }
}

/// Safety button requiring a continuous 0.5 s hold while armed to emit a laser pulse.
#[derive(Debug, Clone, Default)]
pub struct HoldToFireButton {
    pub armed: bool,
    pub holding: bool,
    pub hold_elapsed_s: f64,
    pub firing: bool,
}

impl HoldToFireButton {
    pub fn update(
        &mut self,
        pressed: bool,
        window_focused: bool,
        dt_s: f64,
    ) -> Option<SafetyChromeEvent> {
        if !self.armed || !pressed || !window_focused {
            self.holding = false;
            self.hold_elapsed_s = 0.0;
            if self.firing {
                self.firing = false;
                return Some(SafetyChromeEvent::FirePulseStop);
            }
            return None;
        }

        self.holding = true;
        self.hold_elapsed_s += dt_s.max(0.0);
        if !self.firing && self.hold_elapsed_s >= HOLD_TO_FIRE_SECS {
            self.firing = true;
            return Some(SafetyChromeEvent::FirePulseStart);
        }
        None
    }

    pub fn show(&mut self, ui: &mut egui::Ui, dt_s: f64) -> Option<SafetyChromeEvent> {
        let window_focused = ui.ctx().input(|i| i.viewport().focused.unwrap_or(true));
        let label = if !self.armed {
            "Hold to fire (disarmed)"
        } else if self.firing {
            "FIRING — release to cut"
        } else if self.holding {
            "Holding to fire…"
        } else {
            "Hold 0.5s to fire"
        };

        let fill = if self.firing {
            STOP_RED_FILL
        } else if self.armed {
            ARMED_AMBER
        } else {
            ui.visuals().widgets.inactive.bg_fill
        };
        let fg = if self.firing {
            Color32::WHITE
        } else if self.armed {
            Color32::BLACK
        } else {
            ui.visuals().text_color()
        };

        let resp = ui.add_enabled(
            self.armed,
            egui::Button::new(RichText::new(label).strong().color(fg))
                .fill(fill)
                .min_size(vec2(180.0, 48.0))
                .sense(Sense::click_and_drag()),
        );
        resp.widget_info(|| {
            WidgetInfo::labeled(Role::Button, self.armed, "Hold to fire manual laser")
        });

        let pressed = self.armed && resp.is_pointer_button_down_on();
        let evt = self.update(pressed, window_focused, dt_s);

        // Live bottom progress fill while holding (0 -> 0.5 s)
        let frac = (self.hold_elapsed_s / HOLD_TO_FIRE_SECS).clamp(0.0, 1.0) as f32;
        if frac > 0.0 {
            let bar_h = 6.0;
            let r = resp.rect;
            let fill_rect = Rect::from_min_size(
                egui::pos2(r.min.x, r.max.y - bar_h),
                vec2(r.width() * frac, bar_h),
            );
            ui.painter()
                .rect_filled(fill_rect, CornerRadius::ZERO, STOP_RED_FILL);
            ui.ctx().request_repaint();
        }

        evt
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SafetyChromeEvent {
    EmergencyHalt { source: String },
    OneWayHold,
    MotionKey { key: String, pressed: bool },
    JogStart(JogDirection),
    JogKeepalive(JogDirection),
    JogStop,
    FirePulseStart,
    FirePulseStop,
}

#[derive(Debug, Clone, Default)]
pub struct SafetyChromeState {
    pub safety_state: SafetyState,
    pub motion_keys: MotionKeyGuard,
    pub jog_pad: JogPad,
    pub hold_to_fire: HoldToFireButton,
    pub halt_count: usize,
    pub hold_count: usize,
    pub last_event: Option<SafetyChromeEvent>,
}

impl SafetyChromeState {
    /// Handle global safety shortcuts:
    /// - `Esc` / `F12` ALWAYS fire `EmergencyHalt` even inside open modal dialogs or focused text edits.
    /// - `Space` triggers one-way `Hold` strictly when a job is active and NO text input has focus.
    /// - `F5` / `F6` are forwarded to `MotionKeyGuard` (ignoring repeats and text focus).
    pub fn process_key_event(
        &mut self,
        key: Key,
        pressed: bool,
        text_input_focused: bool,
        modal_open: bool,
    ) -> Option<SafetyChromeEvent> {
        self.process_key_event_with_mods(key, pressed, text_input_focused, modal_open, false)
    }

    pub fn process_key_event_with_mods(
        &mut self,
        key: Key,
        pressed: bool,
        text_input_focused: bool,
        _modal_open: bool,
        shift: bool,
    ) -> Option<SafetyChromeEvent> {
        if pressed && GLOBAL_HALT_KEYS.contains(&key) {
            let source = match key {
                Key::Escape => "Escape",
                Key::F12 => "F12",
                _ => "GlobalHalt",
            };
            self.halt_count += 1;
            let _ = self.jog_pad.release();
            self.hold_to_fire.armed = false;
            let _ = self.hold_to_fire.update(false, false, 0.0);
            let evt = SafetyChromeEvent::EmergencyHalt {
                source: source.to_string(),
            };
            self.last_event = Some(evt.clone());
            return Some(evt);
        }

        if pressed && key == Key::Space {
            if text_input_focused {
                return None;
            }
            if matches!(self.safety_state, SafetyState::Running { .. }) {
                self.hold_count += 1;
                let evt = SafetyChromeEvent::OneWayHold;
                self.last_event = Some(evt.clone());
                return Some(evt);
            }
            return None;
        }

        if let Some(evt) =
            self.motion_keys
                .handle_key_with_shift(key, pressed, text_input_focused, shift)
        {
            self.last_event = Some(evt.clone());
            return Some(evt);
        }

        None
    }
}
