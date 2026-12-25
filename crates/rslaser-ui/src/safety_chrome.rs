//! ISA-101 safety chrome: `StateBanner`, wrapping `56px` `RunBar`, global `Esc`/`F12`
//! emergency `safe_halt` (active even inside modal dialogs), `Space` one-way `Hold`
//! (skipped when a text input has focus), `MotionKeyGuard` (`F5`/`F6`/`Shift+F6`),
//! `JogPad` 100 ms dead-man keepalive & multi-touch/focus-loss release, and
//! `HoldToFireButton` 0.5 s armed hold.

use crate::icons;
use crate::shell::{AppTheme, ThemeTokens, current_theme_from_ctx, state_tokens};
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
    pub machine_label: String,
    pub has_chiller_and_gas: bool,
}

impl StateBanner {
    pub fn from_safety_state(state: &SafetyState) -> Self {
        match state {
            SafetyState::Offline { latched_fault: None } => Self {
                tone: BannerTone::Offline,
                headline: "OFFLINE".to_string(),
                detail: "Controller not connected. Connect or switch to Simulator mode.".to_string(),
                accessible_label: "Machine state: Offline, controller not connected".to_string(),
                machine_label: String::new(),
                has_chiller_and_gas: true,
            },
            SafetyState::Offline {
                latched_fault: Some(rec),
            } => Self {
                tone: BannerTone::FaultCritical,
                headline: format!("OFFLINE — FAULT: {}", rec.reason),
                detail: "Previous fault remained latched while offline. Inspect alarms before reconnecting.".to_string(),
                accessible_label: format!("Machine state: Offline with latched fault {}", rec.reason),
                machine_label: String::new(),
                has_chiller_and_gas: true,
            },
            SafetyState::Disarmed => Self {
                tone: BannerTone::SafeDisarmed,
                headline: "DISARMED".to_string(),
                detail: "Laser output locked safe. Motion and Dry Run are available.".to_string(),
                accessible_label: "Machine state: Disarmed, laser output locked safe".to_string(),
                machine_label: String::new(),
                has_chiller_and_gas: true,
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
                    machine_label: String::new(),
                    has_chiller_and_gas: true,
                }
            }
            SafetyState::Running { armed: true } => Self {
                tone: BannerTone::Running,
                headline: "RUNNING — ARMED".to_string(),
                detail: "Active cutting job with laser enabled. Space = Hold, Esc / F12 = STOP.".to_string(),
                accessible_label: "Machine state: Running cutting job with laser armed".to_string(),
                machine_label: String::new(),
                has_chiller_and_gas: true,
            },
            SafetyState::Running { armed: false } => Self {
                tone: BannerTone::Running,
                headline: "DRY RUN".to_string(),
                detail: "Active dry run with laser output locked off. Space = Hold, Esc / F12 = STOP.".to_string(),
                accessible_label: "Machine state: Dry run active, laser disabled".to_string(),
                machine_label: String::new(),
                has_chiller_and_gas: true,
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
                    machine_label: String::new(),
                    has_chiller_and_gas: true,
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
                    machine_label: String::new(),
                    has_chiller_and_gas: true,
                }
            }
        }
    }

    pub fn with_machine_context(
        mut self,
        label: impl Into<String>,
        has_chiller_and_gas: bool,
    ) -> Self {
        self.machine_label = label.into();
        self.has_chiller_and_gas = has_chiller_and_gas;
        self
    }

    pub fn palette(&self) -> (Color32, Color32, &'static str) {
        self.palette_for_theme(AppTheme::Dark)
    }

    pub fn palette_for_theme(&self, theme: AppTheme) -> (Color32, Color32, &'static str) {
        let (kind, badge) = match self.tone {
            BannerTone::Offline => ("OFFLINE", "OFFLINE"),
            BannerTone::SafeDisarmed => ("DISARMED", "SAFE"),
            BannerTone::ArmedDanger => ("ARMED", "HAZARD"),
            BannerTone::Running => ("RUNNING", "ACTIVE"),
            BannerTone::PausedWarning => ("HOLD", "HOLD"),
            BannerTone::FaultCritical => ("FAULT", "CRITICAL"),
        };
        let (bg, fg) = state_tokens(theme, kind);
        (bg, fg, badge)
    }

    pub const fn icon_key(&self) -> &'static str {
        match self.tone {
            BannerTone::Offline => "offline",
            BannerTone::SafeDisarmed => "disarmed",
            BannerTone::ArmedDanger => "armed",
            BannerTone::Running => "running",
            BannerTone::PausedWarning => "hold",
            BannerTone::FaultCritical => "fault",
        }
    }

    pub fn show(&self, ui: &mut egui::Ui) {
        let _ = self.show_interactive(ui, false, true, false, None);
    }

    /// Full ISA-101 banner with theme-aware `STATE_TOKENS`, Tabler SVG `STATE_ICONS`,
    /// optional `SIMULATOR` violet chip, `Home axes` prompt, and expandable Alarm Block.
    pub fn show_interactive(
        &self,
        ui: &mut egui::Ui,
        simulator_mode: bool,
        homed: bool,
        compact_for_run_ws: bool,
        alarm_code: Option<&str>,
    ) -> Option<StateBannerAction> {
        let theme = current_theme_from_ctx(ui.ctx());
        let (bg, fg, badge) = self.palette_for_theme(theme);
        let tokens = ThemeTokens::for_theme(theme);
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
                    fg
                } else if self.tone == BannerTone::FaultCritical {
                    STOP_RED_FILL
                } else {
                    tokens.border
                },
            ))
            .show(ui, |ui| {
                let avail_w = ui.available_width();
                ui.set_min_width(avail_w);
                ui.scope(|ui| {
                    ui.visuals_mut().override_text_color = Some(fg);
                    ui.allocate_ui_with_layout(
                        vec2(avail_w, 26.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
                            let icon_name =
                                icons::state_icon_name(self.icon_key()).unwrap_or("circle-dot");
                            icons::show_icon(ui, icon_name, 18.0, fg);

                            let headline_text = if self.headline.eq_ignore_ascii_case(badge)
                                || self.headline.starts_with(&format!("{badge} "))
                                || self.headline.starts_with(&format!("{badge}—"))
                            {
                                self.headline.clone()
                            } else {
                                format!("{badge}: {}", self.headline)
                            };
                            let head_resp = ui
                                .add(
                                    egui::Label::new(
                                        RichText::new(headline_text)
                                            .strong()
                                            .size(13.5)
                                            .color(fg),
                                    )
                                    .wrap_mode(egui::TextWrapMode::Extend),
                                )
                                .on_hover_text(&self.detail);
                            let accessible = self.accessible_label.clone();
                            head_resp.widget_info(move || {
                                WidgetInfo::labeled(Role::Label, true, accessible.clone())
                            });

                            if simulator_mode {
                                let (sim_bg, sim_fg) = state_tokens(theme, "SIMULATOR");
                                icons::state_chip(
                                    ui,
                                    icons::state_icon_name("simulator").unwrap_or("device-desktop"),
                                    "SIMULATOR",
                                    sim_bg,
                                    sim_fg,
                                    14.0,
                                );
                            }

                            if !self.machine_label.trim().is_empty() {
                                let mach_txt = self.machine_label.trim();
                                egui::Frame::new()
                                    .stroke(Stroke::new(1.0, fg))
                                    .corner_radius(CornerRadius::same(4))
                                    .inner_margin(Margin::symmetric(6, 2))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 4.0;
                                            icons::show_icon(ui, "cpu", 13.0, fg);
                                            ui.label(
                                                RichText::new(mach_txt)
                                                    .small()
                                                    .strong()
                                                    .color(fg),
                                            );
                                        });
                                    });
                            }

                            let show_actions = !compact_for_run_ws;
                            let reserve_right_w = if show_actions { 200.0 } else { 8.0 };

                            if !compact_for_run_ws {
                                if let Some(code) = alarm_code {
                                    ui.label(
                                        RichText::new(code)
                                            .monospace()
                                            .small()
                                            .color(fg),
                                    );
                                }
                                let detail_max_w =
                                    (ui.available_width() - reserve_right_w).max(60.0);
                                let short_detail = self
                                    .detail
                                    .split(". ")
                                    .next()
                                    .unwrap_or(&self.detail)
                                    .trim_end_matches('.');
                                ui.add_sized(
                                    [detail_max_w, 20.0],
                                    egui::Label::new(
                                        RichText::new(short_detail).small().color(fg),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&self.detail);
                            }

                            if show_actions {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.visuals_mut().override_text_color = None;
                                    match self.tone {
                                        BannerTone::FaultCritical => {
                                            if ui
                                                .button(RichText::new("Details").strong())
                                                .clicked()
                                            {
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
                                            if ui
                                                .button(RichText::new("Disarm").strong())
                                                .clicked()
                                            {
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
                                    if !homed
                                        && !matches!(
                                            self.tone,
                                            BannerTone::Offline | BannerTone::FaultCritical
                                        )
                                    {
                                        if ui.button("Home axes").clicked() {
                                            action = Some(StateBannerAction::HomeAxes);
                                        }
                                    }
                                });
                            }
                        },
                    );
                });

                // Expanded Alarm Block for critical faults
                if self.tone == BannerTone::FaultCritical && !compact_for_run_ws {
                    let remedy_text = if self.has_chiller_and_gas {
                        "Remedy: Verify E-stop loop, doors, chiller, and gas pressure before resetting."
                    } else {
                        "Remedy: Verify E-stop / reset switch, enclosure door interlock, and travel limits before resetting."
                    };
                    ui.add_space(4.0);
                    egui::Frame::new()
                        .fill(STOP_RED_FILL)
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                icons::show_icon(ui, "alert-triangle", 16.0, Color32::WHITE);
                                ui.label(
                                    RichText::new(remedy_text)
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
    DryRun,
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
    pub active_mode_label: String,
}

impl RunBar {
    pub fn show(&mut self, ui: &mut egui::Ui, state: &SafetyState) -> Option<RunBarAction> {
        self.show_with_options(ui, state, false, self.progress, &self.eta_text.clone())
    }

    /// Persistent bottom bar with `56px` touch-target action buttons, Tabler SVG icons,
    /// wrapping cleanly at narrow widths with full AccessKit names. Never inside a scroll area.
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
        let theme = current_theme_from_ctx(ui.ctx());
        let tokens = ThemeTokens::for_theme(theme);

        let is_running = matches!(state, SafetyState::Running { .. });
        let is_cutting = matches!(state, SafetyState::Running { armed: true });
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

        // Publish live safety state so sibling workspaces (e.g. Machine profile switcher)
        // can reflect Armed/Running/Paused locks without changing public signatures.
        ui.ctx().data_mut(|d| {
            d.insert_temp(egui::Id::unique("rslaser_live_safety_state"), state.clone());
        });

        let non_run_enabled = !is_offline && !is_fault && !is_cutting && !is_paused;
        let start_enabled = !is_offline && !is_fault && !is_cutting;
        self.enabled_actions.clear();
        if non_run_enabled {
            self.enabled_actions.push(RunBarAction::Frame);
            self.enabled_actions.push(RunBarAction::DryRun);
        }
        if start_enabled {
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

        // RunCockpit already renders Start, Hold, Stop, Frame, Dry Run, Arm, and progress.
        // Do not render RunBar inside the Run workspace to avoid duplicate Stop / controls.
        if in_run_workspace {
            return None;
        }

        let start_disabled_reason = if is_offline {
            "Connect controller first"
        } else if is_fault {
            "Reset active fault first"
        } else {
            "Job is already running"
        };
        let non_run_disabled_reason = if is_offline {
            "Connect controller first"
        } else if is_fault {
            "Reset active fault first"
        } else if is_paused {
            "Paused — click Resume or Stop first"
        } else {
            "Stop active job first"
        };
        let offline_or_fault_reason = if is_offline {
            "Connect controller first"
        } else {
            "Reset active fault first"
        };

        let mut clicked = None;
        let btn_h = RUN_BAR_HEIGHT_PX; // >= 56.0 px touch target on every RunBar button

        egui::Frame::new()
            .fill(tokens.window)
            .stroke(Stroke::new(1.0, tokens.border))
            .inner_margin(Margin::symmetric(10, 4))
            .show(ui, |ui| {
                let bar_avail_w = ui.available_width();
                ui.set_min_width(bar_avail_w);
                ui.set_min_height(RUN_BAR_HEIGHT_PX);

                let render_items = |ui: &mut egui::Ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);

                    // Compact theme-aware state pill with SVG icon
                    let banner = StateBanner::from_safety_state(state);
                    let (bg, fg, _) = banner.palette_for_theme(theme);
                    let st_icon = icons::state_icon_name(banner.icon_key()).unwrap_or("circle-dot");
                    let chip_text =
                        if (is_running || is_paused) && !self.active_mode_label.is_empty() {
                            self.active_mode_label.as_str().to_string()
                        } else {
                            state.as_str().to_ascii_uppercase()
                        };
                    icons::state_chip(ui, st_icon, &chip_text, bg, fg, 16.0);

                    let start_label = if is_paused { "Resume" } else { "Start" };
                    let start_hover = if is_paused {
                        "Resume paused job (F5)"
                    } else {
                        "Start job (F5)"
                    };
                    let start_resp = ui
                        .add_enabled_ui(start_enabled, |ui| {
                            icons::icon_text_button(
                                ui,
                                "player-play",
                                20.0,
                                RichText::new(start_label).strong(),
                                tokens.success,
                                vec2(82.0, btn_h),
                                None,
                                None,
                                false,
                            )
                        })
                        .inner
                        .on_hover_text(start_hover)
                        .on_disabled_hover_text(start_disabled_reason);
                    if start_resp.clicked() {
                        clicked = Some(if has_bp {
                            RunBarAction::ResumeBreakpoint
                        } else {
                            RunBarAction::Start
                        });
                    }

                    let hold_resp = ui
                        .add_enabled_ui(is_running, |ui| {
                            icons::icon_text_button(
                                ui,
                                "player-pause",
                                20.0,
                                RichText::new("Hold").strong(),
                                tokens.warning,
                                vec2(72.0, btn_h),
                                None,
                                None,
                                false,
                            )
                        })
                        .inner
                        .on_hover_text("One-way Hold (Space)")
                        .on_disabled_hover_text("Only available while a job or dry run is running");
                    if hold_resp.clicked() {
                        clicked = Some(RunBarAction::Hold);
                    }

                    // Extra-wide danger-red STOP button — ALWAYS visible, >= 80px and wider than Frame
                    let stop_resp = icons::icon_text_button(
                        ui,
                        "player-stop",
                        22.0,
                        RichText::new("Stop")
                            .strong()
                            .size(16.0)
                            .color(Color32::WHITE),
                        Color32::WHITE,
                        vec2(116.0, btn_h),
                        Some(STOP_RED_FILL),
                        Some(Stroke::new(2.0, Color32::WHITE)),
                        false,
                    )
                    .on_hover_text("Emergency Stop (Esc / F12)");
                    stop_resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Stop"));
                    if stop_resp.clicked() {
                        clicked = Some(RunBarAction::Stop);
                    }

                    let frame_resp = ui
                        .add_enabled_ui(non_run_enabled, |ui| {
                            icons::icon_text_button(
                                ui,
                                "frame",
                                18.0,
                                "Frame",
                                tokens.text,
                                vec2(78.0, btn_h),
                                None,
                                None,
                                false,
                            )
                        })
                        .inner
                        .on_hover_text("Trace bounding box (F6)")
                        .on_disabled_hover_text(non_run_disabled_reason);
                    if frame_resp.clicked() {
                        clicked = Some(RunBarAction::Frame);
                    }

                    // P0 SAFETY FIX: Dry run MUST emit RunBarAction::DryRun (NEVER Start!)
                    let dry_resp = ui
                        .add_enabled_ui(non_run_enabled, |ui| {
                            icons::icon_text_button(
                                ui,
                                "route",
                                18.0,
                                "Dry run",
                                tokens.text,
                                vec2(84.0, btn_h),
                                None,
                                None,
                                false,
                            )
                        })
                        .inner
                        .on_hover_text("Run job with laser locked off (Shift+F6)")
                        .on_disabled_hover_text(non_run_disabled_reason);
                    if dry_resp.clicked() {
                        clicked = Some(RunBarAction::DryRun);
                    }

                    let arm_label = if is_armed { "Disarm" } else { "Arm" };
                    let arm_icon = if is_armed { "bolt-off" } else { "bolt" };
                    let (armed_bg, armed_fg) = state_tokens(theme, "ARMED");
                    let arm_resp = ui
                        .add_enabled_ui(!is_offline && !is_fault, |ui| {
                            if is_armed {
                                icons::icon_text_button(
                                    ui,
                                    arm_icon,
                                    18.0,
                                    RichText::new(arm_label).strong().color(armed_fg),
                                    armed_fg,
                                    vec2(82.0, btn_h),
                                    Some(armed_bg),
                                    Some(Stroke::new(1.5, armed_fg)),
                                    false,
                                )
                            } else {
                                icons::icon_text_button(
                                    ui,
                                    arm_icon,
                                    18.0,
                                    arm_label,
                                    tokens.text,
                                    vec2(78.0, btn_h),
                                    None,
                                    None,
                                    false,
                                )
                            }
                        })
                        .inner
                        .on_hover_text(if is_armed {
                            "Disarm laser output"
                        } else {
                            "Arm laser for live emission"
                        })
                        .on_disabled_hover_text(offline_or_fault_reason);
                    if arm_resp.clicked() {
                        clicked = Some(if is_armed {
                            RunBarAction::Disarm
                        } else {
                            RunBarAction::Arm
                        });
                    }

                    if is_fault
                        && icons::icon_text_button(
                            ui,
                            "refresh",
                            18.0,
                            "Reset alarm",
                            tokens.text,
                            vec2(104.0, btn_h),
                            None,
                            None,
                            false,
                        )
                        .clicked()
                    {
                        clicked = Some(RunBarAction::ResetAlarm);
                    }

                    // Clean unclipped progress track + fill + centered percentage/ETA label
                    let bar_w = if bar_avail_w < 520.0 {
                        100.0
                    } else {
                        (ui.available_width() - 8.0).clamp(130.0, 220.0)
                    };
                    let pct_text = format!("{:.0}%", (self.progress * 100.0).clamp(0.0, 100.0));
                    let bar_label = if eta_text.is_empty() {
                        pct_text.clone()
                    } else {
                        format!("{pct_text} · {eta_text}")
                    };
                    let (pb_rect, pb_resp) =
                        ui.allocate_exact_size(vec2(bar_w, 22.0), Sense::hover());
                    pb_resp.widget_info({
                        let pt = pct_text.clone();
                        move || WidgetInfo::labeled(Role::ProgressIndicator, true, pt.clone())
                    });
                    if ui.is_rect_visible(pb_rect) {
                        ui.painter().rect(
                            pb_rect,
                            CornerRadius::same(4),
                            tokens.base,
                            Stroke::new(1.0, tokens.control_border),
                            egui::StrokeKind::Inside,
                        );
                        let fill_w = (pb_rect.width() * self.progress.clamp(0.0, 1.0)).max(0.0);
                        if fill_w >= 1.0 {
                            let inner_rect = pb_rect.shrink(1.0);
                            let clip_rect = Rect::from_min_size(
                                inner_rect.min,
                                vec2(fill_w.min(inner_rect.width()), inner_rect.height()),
                            );
                            ui.painter_at(clip_rect).rect_filled(
                                clip_rect,
                                CornerRadius::same(3),
                                tokens.accent,
                            );
                        }
                        ui.painter().text(
                            pb_rect.center(),
                            egui::Align2::CENTER_CENTER,
                            &bar_label,
                            egui::FontId::monospace(11.5),
                            tokens.text,
                        );
                    }
                };

                if self.wrapping {
                    ui.horizontal_wrapped(render_items);
                } else {
                    ui.allocate_ui_with_layout(
                        vec2(bar_avail_w, RUN_BAR_HEIGHT_PX),
                        Layout::left_to_right(Align::Center),
                        render_items,
                    );
                }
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
    pub show_z: bool,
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
            show_z: true,
        }
    }
}

impl JogPad {
    pub fn new() -> Self {
        Self::default()
    }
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
        let window_focused = ui.ctx().input(|i| {
            i.viewport().focused.unwrap_or(true)
                && !i
                    .events
                    .iter()
                    .any(|e| matches!(e, Event::WindowFocused(false)))
        });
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

        let avail_w = ui.available_width();
        let cell_sz = if avail_w < 264.0 {
            ((avail_w - 28.0) / 4.2).clamp(32.0, 52.0)
        } else {
            52.0
        };
        let z_gap = if cell_sz < 46.0 { 6.0 } else { 12.0 };
        let cell = vec2(cell_sz, cell_sz);
        let mut cell_rects: Vec<(JogDirection, Rect)> = Vec::with_capacity(6);
        let mut any_held_now = false;

        // Machine axes NEVER mirror in RTL languages (X+ stays right, Y+ up).
        ui.with_layout(Layout::top_down(Align::Center), |ui| {
            let pad_w = if self.show_z {
                cell.x * 4.0 + z_gap + 16.0
            } else {
                cell.x * 3.0 + 12.0
            };
            ui.allocate_ui_with_layout(
                vec2(pad_w, cell.y * 3.0 + 12.0),
                Layout::left_to_right(Align::Min),
                |ui| {
                    // 3x3 cross grid for Y+, X-, Origin, X+, Y-
                    egui::Grid::new("jog_pad_cross_grid")
                        .spacing(vec2(4.0, 4.0))
                        .show(ui, |ui| {
                            // Row 0: [ ] [Y+] [ ]
                            ui.allocate_space(cell);
                            if let Some((r, held, evt)) =
                                self.draw_cell(ui, cell, JogDirection::PosY, now_ms)
                            {
                                cell_rects.push((JogDirection::PosY, r));
                                if held {
                                    any_held_now = true;
                                }
                                if evt.is_some() {
                                    emitted = evt;
                                }
                            }
                            ui.allocate_space(cell);
                            ui.end_row();

                            // Row 1: [X-] [Origin] [X+]
                            if let Some((r, held, evt)) =
                                self.draw_cell(ui, cell, JogDirection::NegX, now_ms)
                            {
                                cell_rects.push((JogDirection::NegX, r));
                                if held {
                                    any_held_now = true;
                                }
                                if evt.is_some() {
                                    emitted = evt;
                                }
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

                            if let Some((r, held, evt)) =
                                self.draw_cell(ui, cell, JogDirection::PosX, now_ms)
                            {
                                cell_rects.push((JogDirection::PosX, r));
                                if held {
                                    any_held_now = true;
                                }
                                if evt.is_some() {
                                    emitted = evt;
                                }
                            }
                            ui.end_row();

                            // Row 2: [ ] [Y-] [ ]
                            ui.allocate_space(cell);
                            if let Some((r, held, evt)) =
                                self.draw_cell(ui, cell, JogDirection::NegY, now_ms)
                            {
                                cell_rects.push((JogDirection::NegY, r));
                                if held {
                                    any_held_now = true;
                                }
                                if evt.is_some() {
                                    emitted = evt;
                                }
                            }
                            ui.allocate_space(cell);
                            ui.end_row();
                        });

                    if self.show_z {
                        ui.add_space(z_gap);

                        // Z column
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                            if let Some((r, held, evt)) =
                                self.draw_cell(ui, cell, JogDirection::PosZ, now_ms)
                            {
                                cell_rects.push((JogDirection::PosZ, r));
                                if held {
                                    any_held_now = true;
                                }
                                if evt.is_some() {
                                    emitted = evt;
                                }
                            }
                            ui.allocate_space(cell);
                            if let Some((r, held, evt)) =
                                self.draw_cell(ui, cell, JogDirection::NegZ, now_ms)
                            {
                                cell_rects.push((JogDirection::NegZ, r));
                                if held {
                                    any_held_now = true;
                                }
                                if evt.is_some() {
                                    emitted = evt;
                                }
                            }
                        });
                    }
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
                let spd_unit = ui
                    .ctx()
                    .data(|d| d.get_temp::<String>(egui::Id::unique("rslaser_live_speed_unit")))
                    .unwrap_or_else(|| {
                        if self.imperial {
                            "in/min".to_string()
                        } else {
                            "mm/s".to_string()
                        }
                    });
                let (spd_mul, spd_suffix) = if spd_unit.eq_ignore_ascii_case("mm/min") {
                    (60.0_f64, " mm/min")
                } else if spd_unit.eq_ignore_ascii_case("in/min") {
                    (60.0 / 25.4, " in/min")
                } else {
                    (1.0_f64, " mm/s")
                };
                let mut disp_spd = self.speed_mm_s * spd_mul;
                let resp = ui.add(
                    egui::DragValue::new(&mut disp_spd)
                        .range((1.0 * spd_mul)..=(500.0 * spd_mul))
                        .suffix(spd_suffix),
                );
                if resp.changed() {
                    self.speed_mm_s = (disp_spd / spd_mul).clamp(1.0, 500.0);
                }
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
    ) -> Option<(Rect, bool, Option<SafetyChromeEvent>)> {
        let is_active = self.active_dir == Some(dir);
        let btn = egui::Button::new(RichText::new(dir.label()).strong().size(15.0))
            .min_size(size)
            .selected(is_active)
            .sense(Sense::click_and_drag());
        let resp = ui.add(btn).on_hover_text(dir.accessible_name());
        resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, dir.accessible_name()));

        let held = resp.is_pointer_button_down_on();
        let mut evt = None;
        if held {
            if self.active_dir != Some(dir) {
                evt = Some(self.press(dir, now_ms));
            }
        } else if is_active
            && self.active_touch_id.is_none()
            && (resp.drag_stopped()
                || resp.clicked()
                || ui.ctx().input(|i| i.pointer.any_released()))
        {
            evt = self.release();
        }
        Some((resp.rect, held, evt))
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
        let window_focused = ui.ctx().input(|i| {
            i.viewport().focused.unwrap_or(true)
                && !i
                    .events
                    .iter()
                    .any(|e| matches!(e, Event::WindowFocused(false)))
        });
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

        let resp = ui
            .add_enabled(
                self.armed,
                egui::Button::new(RichText::new(label).strong().color(fg))
                    .fill(fill)
                    .min_size(vec2(180.0, 48.0))
                    .sense(Sense::click_and_drag()),
            )
            .on_hover_text("Hold continuously for 0.5 s while armed to emit a manual pulse")
            .on_disabled_hover_text("Arm laser first before firing a manual pulse");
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
    /// Returns `true` when a job (running or paused), active jog, or manual laser pulse is in progress.
    pub fn is_motion_or_job_active(&self) -> bool {
        matches!(
            self.safety_state,
            SafetyState::Running { .. } | SafetyState::Paused { .. }
        ) || self.jog_pad.active_dir.is_some()
            || self.hold_to_fire.firing
    }

    /// Context-aware global safety key filter:
    /// - `F12` ALWAYS emits `EmergencyHalt`, even when idle, in a modal, or typing.
    /// - `Escape` emits `EmergencyHalt` ONLY when `job_or_motion_active` is `true`; when idle,
    ///   returns `None` so callers can close palette/modals or cancel the active draw tool.
    /// - `Space` triggers one-way `Hold` strictly when running and NO text input has focus.
    /// - `F5` / `F6` are forwarded to `MotionKeyGuard` (ignoring repeats and text focus).
    pub fn process_key_event_contextual(
        &mut self,
        key: Key,
        pressed: bool,
        text_input_focused: bool,
        modal_open: bool,
        job_or_motion_active: bool,
    ) -> Option<SafetyChromeEvent> {
        self.process_key_event_contextual_with_mods(
            key,
            pressed,
            text_input_focused,
            modal_open,
            job_or_motion_active,
            false,
        )
    }

    pub fn process_key_event_contextual_with_mods(
        &mut self,
        key: Key,
        pressed: bool,
        text_input_focused: bool,
        modal_open: bool,
        job_or_motion_active: bool,
        shift: bool,
    ) -> Option<SafetyChromeEvent> {
        if pressed && key == Key::F12 {
            self.halt_count += 1;
            let _ = self.jog_pad.release();
            self.hold_to_fire.armed = false;
            let _ = self.hold_to_fire.update(false, false, 0.0);
            let evt = SafetyChromeEvent::EmergencyHalt {
                source: "F12".to_string(),
            };
            self.last_event = Some(evt.clone());
            return Some(evt);
        }

        if pressed && key == Key::Escape {
            if job_or_motion_active {
                self.halt_count += 1;
                let _ = self.jog_pad.release();
                self.hold_to_fire.armed = false;
                let _ = self.hold_to_fire.update(false, false, 0.0);
                let evt = SafetyChromeEvent::EmergencyHalt {
                    source: "Escape".to_string(),
                };
                self.last_event = Some(evt.clone());
                return Some(evt);
            }
            return None;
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

        if (!modal_open || !pressed)
            && let Some(evt) =
                self.motion_keys
                    .handle_key_with_shift(key, pressed, text_input_focused, shift)
        {
            self.last_event = Some(evt.clone());
            return Some(evt);
        }

        None
    }

    /// Backwards-compatible wrapper that derives `job_or_motion_active` from
    /// [`Self::is_motion_or_job_active`].
    pub fn process_key_event(
        &mut self,
        key: Key,
        pressed: bool,
        text_input_focused: bool,
        modal_open: bool,
    ) -> Option<SafetyChromeEvent> {
        let active = self.is_motion_or_job_active();
        self.process_key_event_contextual(key, pressed, text_input_focused, modal_open, active)
    }

    pub fn process_key_event_with_mods(
        &mut self,
        key: Key,
        pressed: bool,
        text_input_focused: bool,
        modal_open: bool,
        shift: bool,
    ) -> Option<SafetyChromeEvent> {
        let active = self.is_motion_or_job_active();
        self.process_key_event_contextual_with_mods(
            key,
            pressed,
            text_input_focused,
            modal_open,
            active,
            shift,
        )
    }
}
