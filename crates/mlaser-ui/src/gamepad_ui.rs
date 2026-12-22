//! Native OS Gamepad MPG Pendant UI HUD, compact status pill, configuration dialog,
//! inline `Machine -> Homing & jog` card, and zero-emission safety bridge to `MlaserApp`.

use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Layout, RichText, Role, Sense, Stroke,
    StrokeKind, WidgetInfo, pos2, vec2,
};
use mlaser_machine::{MachineApi, SafetyState};
use mlaser_plugin_gamepad::{
    ControllerPreset, DriverPreference, GamepadControlSink, GamepadHudSnapshot,
    GamepadMachineSnapshot, GamepadPendantService, JogAxisPolicy, MpgAxis, MpgInterlockState,
    MpgJogMode, button_label,
};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Lock-free bridge allowing [`AppGamepadControlSink`] to observe `MlaserApp`'s live
/// [`SafetyState`] and propagate Gamepad MPG E-Stop edges back to `MlaserApp`.
#[derive(Default)]
pub struct AppSafetyBridge {
    offline: AtomicBool,
    faulted: AtomicBool,
    armed: AtomicBool,
    job_busy: AtomicBool,
    estop_seq: AtomicU64,
    last_estop_reason: Mutex<Option<String>>,
}

impl AppSafetyBridge {
    pub fn sync_from_app(&self, state: &SafetyState) {
        self.offline.store(!state.is_connected(), Ordering::Relaxed);
        self.faulted.store(state.is_faulted(), Ordering::Relaxed);
        self.armed.store(state.is_armed(), Ordering::Relaxed);
        let busy = matches!(
            state,
            SafetyState::Running { .. } | SafetyState::Paused { .. }
        );
        self.job_busy.store(busy, Ordering::Relaxed);
    }

    pub fn record_estop(&self, reason: &str) {
        *self.last_estop_reason.lock() = Some(reason.to_string());
        self.estop_seq.fetch_add(1, Ordering::Relaxed);
    }

    pub fn estop_seq(&self) -> u64 {
        self.estop_seq.load(Ordering::Relaxed)
    }

    pub fn take_estop_reason(&self) -> Option<String> {
        self.last_estop_reason.lock().take()
    }
}

/// Zero-emission [`GamepadControlSink`] combining live `MlaserApp` safety state with
/// any [`MachineApi`] (`DemoController`, `UiController`, etc.).
pub struct AppGamepadControlSink {
    api: Arc<dyn MachineApi>,
    bridge: Arc<AppSafetyBridge>,
}

impl AppGamepadControlSink {
    pub fn new(api: Arc<dyn MachineApi>, bridge: Arc<AppSafetyBridge>) -> Self {
        Self { api, bridge }
    }
}

impl GamepadControlSink for AppGamepadControlSink {
    fn machine_snapshot(&self) -> GamepadMachineSnapshot {
        let state = self.api.snapshot();
        let safety = self.api.safety();
        let phase = self.api.job_phase();
        let api_job_busy = self.api.job_active()
            || phase.is_live()
            || matches!(
                state.mode.as_str(),
                "process" | "dry_run" | "frame" | "origin" | "pause"
            );
        let red_light_on = state.outputs.get("red_light").copied().unwrap_or(false);
        let connected = state.connected
            && safety.state.is_connected()
            && !self.bridge.offline.load(Ordering::Relaxed);
        let faulted = safety.state.is_faulted()
            || !state.fault.is_empty()
            || self.bridge.faulted.load(Ordering::Relaxed);
        let armed = safety.armed || self.bridge.armed.load(Ordering::Relaxed);
        let job_busy = api_job_busy || self.bridge.job_busy.load(Ordering::Relaxed);
        GamepadMachineSnapshot {
            connected,
            faulted,
            armed,
            homed: state.homed,
            require_homed: self.api.require_homed(),
            job_busy,
            red_light_on,
        }
    }

    fn emergency_stop(&self, reason: &str) {
        self.api.safe_halt(reason);
        self.api.stop(false);
        self.bridge.record_estop(reason);
    }

    fn pause_job(&self) {
        self.api.pause();
    }

    fn jog_start(&self, axis: MpgAxis, direction: i32, fast: bool) {
        if !axis.is_motion_axis() || direction == 0 {
            return;
        }
        self.api
            .jog_start(axis.as_str(), if direction > 0 { 1 } else { -1 }, fast);
    }

    fn jog_stop(&self, axis: Option<MpgAxis>) {
        let mapped = match axis {
            Some(MpgAxis::Off) | None => None,
            Some(a) => Some(a.as_str()),
        };
        self.api.jog_stop(mapped);
    }

    fn jog_keepalive(&self) {
        self.api.jog_keepalive();
    }

    fn jog_step(&self, axis: MpgAxis, direction: i32, step_mm: f64, fast: bool) {
        if !axis.is_motion_axis() || direction == 0 || !step_mm.is_finite() || step_mm <= 0.0 {
            return;
        }
        self.api.jog_step(
            axis.as_str(),
            if direction > 0 { 1 } else { -1 },
            step_mm,
            fast,
        );
    }

    fn set_red_light(&self, on: bool) -> Result<(), String> {
        self.api.set_output("red_light", on)
    }

    fn home_xy(&self) {
        self.api.home("XY");
    }
}

/// ISA-101 badge color pair `(fill, text)` for each [`MpgInterlockState`].
pub fn interlock_colors(state: MpgInterlockState) -> (Color32, Color32) {
    match state {
        MpgInterlockState::EStopLatched
        | MpgInterlockState::MachineFaulted
        | MpgInterlockState::WatchdogTripped { .. } => {
            (Color32::from_rgb(0xC6, 0x28, 0x28), Color32::WHITE)
        }
        MpgInterlockState::NeutralReturnRequired(_)
        | MpgInterlockState::JobBusyLockout
        | MpgInterlockState::DeadmanReleased => {
            (Color32::from_rgb(0xF5, 0xB4, 0x00), Color32::BLACK)
        }
        MpgInterlockState::Ready { .. } | MpgInterlockState::Jogging { .. } => {
            (Color32::from_rgb(0x1B, 0x5E, 0x20), Color32::WHITE)
        }
        MpgInterlockState::AxisOff
        | MpgInterlockState::NoController
        | MpgInterlockState::MachineOffline
        | MpgInterlockState::Disabled => (Color32::from_rgb(0x45, 0x5A, 0x64), Color32::WHITE),
    }
}

/// Compact MPG Pendant status pill shown in `Machine -> Homing & jog` and `Design -> Quick Jog`.
/// Returns `true` when the operator clicks `"MPG Pendant…"`.
pub fn show_mpg_status_pill(ui: &mut egui::Ui, snap: Option<&GamepadHudSnapshot>) -> bool {
    let (driver_text, axis_text, badge_text, fill, fg) = if let Some(s) = snap {
        let drv = if !s.connected {
            "Disconnected"
        } else if s.driver_label.is_empty() {
            "Connected"
        } else {
            &s.driver_label
        };
        let (f, t) = interlock_colors(s.interlock);
        (
            drv.to_string(),
            s.active_axis.as_str().to_string(),
            s.interlock.badge_label().to_string(),
            f,
            t,
        )
    } else {
        (
            "Disconnected".to_string(),
            "OFF".to_string(),
            "NO GAMEPAD".to_string(),
            Color32::from_rgb(0x45, 0x5A, 0x64),
            Color32::WHITE,
        )
    };

    let mut open_modal = false;
    egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .stroke(Stroke::new(1.0, Color32::from_gray(85)))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(6, 4))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!("[MPG: {driver_text} | Axis: {axis_text} |"))
                        .monospace()
                        .small(),
                );
                egui::Frame::new()
                    .fill(fill)
                    .corner_radius(CornerRadius::same(3))
                    .inner_margin(egui::Margin::symmetric(5, 1))
                    .show(ui, |ui| {
                        ui.label(RichText::new(&badge_text).small().strong().color(fg));
                    });
                ui.label(RichText::new("]").monospace().small());
                let btn = ui.small_button("MPG Pendant…");
                btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "MPG Pendant…"));
                if btn.clicked() {
                    open_modal = true;
                }
            });
        });
    open_modal
}

/// Render the full Gamepad MPG Pendant configuration modal (`ActiveModal::GamepadPendant`).
/// Returns `(still_open, estop_clicked)`.
pub fn show_gamepad_modal(ctx: &egui::Context, svc: &Arc<GamepadPendantService>) -> (bool, bool) {
    let mut open = true;
    let mut estop_clicked = false;
    egui::Window::new("Gamepad MPG Pendant — Safety & Configuration")
        .collapsible(false)
        .resizable(true)
        .default_size(vec2(760.0, 560.0))
        .open(&mut open)
        .show(ctx, |ui| {
            if show_gamepad_body(ui, svc) {
                estop_clicked = true;
            }
        });
    (open, estop_clicked)
}

/// Render the inline Gamepad MPG Pendant card in `Machine -> Homing & jog`.
/// Returns `(estop_clicked, open_modal_clicked)`.
pub fn show_gamepad_inline_panel(
    ui: &mut egui::Ui,
    svc: &Arc<GamepadPendantService>,
) -> (bool, bool) {
    let mut estop_clicked = false;
    let mut open_modal = false;
    let snap = svc.snapshot();
    if show_mpg_status_pill(ui, Some(&snap)) {
        open_modal = true;
    }
    ui.add_space(4.0);
    egui::Frame::group(ui.style()).show(ui, |ui| {
        if show_gamepad_body(ui, svc) {
            estop_clicked = true;
        }
    });
    (estop_clicked, open_modal)
}

/// Render the shared MPG pendant safety header, driver selector, axis/step controls,
/// live stick telemetry, calibration sliders, and preset button map.
/// Returns `true` if the red `"MPG E-STOP"` button was clicked.
pub fn show_gamepad_body(ui: &mut egui::Ui, svc: &Arc<GamepadPendantService>) -> bool {
    let mut estop_clicked = false;
    let snap = svc.snapshot();
    let mut cfg = svc.config();
    let mut cfg_changed = false;

    // 1. Safety Status Header
    let (fill, fg) = interlock_colors(snap.interlock);
    egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .stroke(Stroke::new(1.0, fill))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                egui::Frame::new()
                    .fill(fill)
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(egui::Margin::symmetric(8, 3))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(snap.interlock.badge_label())
                                .strong()
                                .color(fg),
                        );
                    });
                ui.label(snap.interlock.detail_message());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let estop_btn = egui::Button::new(
                        RichText::new("MPG E-STOP").strong().color(Color32::WHITE),
                    )
                    .fill(Color32::from_rgb(0xC6, 0x28, 0x28))
                    .min_size(vec2(108.0, 30.0));
                    let resp = ui.add(estop_btn);
                    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, "MPG E-STOP"));
                    if resp.clicked() {
                        svc.trigger_estop_from_ui();
                        estop_clicked = true;
                    }
                });
            });
            ui.label(
                RichText::new("Laser Arm & Emission Physically Unmapped (Zero-Emission Sink)")
                    .small()
                    .color(Color32::from_rgb(0x66, 0xBB, 0x6A)),
            );
        });

    ui.add_space(6.0);

    // 2. Native Driver & Device Bar
    ui.horizontal_wrapped(|ui| {
        let mut enabled = cfg.enabled;
        if ui.checkbox(&mut enabled, "Enable MPG Pendant").changed() {
            cfg.enabled = enabled;
            svc.set_enabled(enabled);
        }
        ui.separator();
        ui.label("Device:");
        let active_name = if snap.connected {
            snap.device_name.clone()
        } else {
            "No controller".to_string()
        };
        egui::ComboBox::from_id_salt("mpg_device_combo")
            .selected_text(active_name)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(snap.active_device_id.is_none(), "Auto (First Connected)")
                    .clicked()
                {
                    svc.set_active_device(None);
                }
                for dev in &snap.devices {
                    if ui
                        .selectable_label(snap.active_device_id == Some(dev.id), &dev.name)
                        .clicked()
                    {
                        svc.set_active_device(Some(dev.id));
                    }
                }
            });

        let drv_label = if snap.driver_label.is_empty() {
            "No driver active"
        } else {
            &snap.driver_label
        };
        ui.label(RichText::new(format!("Driver: {drv_label}")).small().weak());
        ui.label(
            RichText::new(format!("Battery: {}", snap.battery.display_text()))
                .small()
                .weak(),
        );
    });
    ui.horizontal_wrapped(|ui| {
        ui.label("Driver preference:");
        egui::ComboBox::from_id_salt("mpg_driver_pref_combo")
            .selected_text(cfg.driver_preference.display_name())
            .show_ui(ui, |ui| {
                for pref in DriverPreference::ALL {
                    if ui
                        .selectable_label(cfg.driver_preference == pref, pref.display_name())
                        .clicked()
                    {
                        cfg.driver_preference = pref;
                        svc.set_driver_preference(pref);
                    }
                }
            });
    });

    ui.separator();

    // 3. MPG Selector Controls
    ui.horizontal_wrapped(|ui| {
        ui.strong("Active Axis:");
        for (axis, lbl) in [
            (MpgAxis::Off, "OFF"),
            (MpgAxis::X, "X"),
            (MpgAxis::Y, "Y"),
            (MpgAxis::Z, "Z (RT+Y)"),
            (MpgAxis::W, "W (RT+X)"),
        ] {
            let active = snap.active_axis == axis;
            let resp = ui.selectable_label(active, lbl);
            if resp.clicked() {
                svc.select_axis_from_ui(axis);
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.strong("Mode:");
        if ui
            .selectable_label(snap.jog_mode == MpgJogMode::Step, "STEP (Discrete Pulses)")
            .clicked()
        {
            svc.set_mode_from_ui(MpgJogMode::Step);
        }
        if ui
            .selectable_label(
                snap.jog_mode == MpgJogMode::Continuous,
                "CONTINUOUS (Analog Stick)",
            )
            .clicked()
        {
            svc.set_mode_from_ui(MpgJogMode::Continuous);
        }
        ui.separator();
        ui.strong("Step:");
        for step in [0.05, 0.1, 1.0, 5.0, 10.0] {
            let active = (snap.step_mm - step).abs() < 1e-6;
            if ui.selectable_label(active, format!("{step} mm")).clicked() {
                svc.set_step_mm_from_ui(step);
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.strong("Lockout:");
        if ui
            .selectable_label(
                cfg.axis_policy == JogAxisPolicy::SingleAxisMpg,
                "Single-Axis MPG (Default)",
            )
            .clicked()
        {
            cfg.axis_policy = JogAxisPolicy::SingleAxisMpg;
            cfg_changed = true;
        }
        if ui
            .selectable_label(
                cfg.axis_policy == JogAxisPolicy::DualAxisXY,
                "Dual-Axis X/Y (Z Isolated)",
            )
            .clicked()
        {
            cfg.axis_policy = JogAxisPolicy::DualAxisXY;
            cfg_changed = true;
        }
    });

    ui.separator();

    // 4. Live Dual-Stick, Trigger & D-Pad Telemetry + Calibration
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            ui.strong("Left Stick & Deadzone");
            draw_stick_box(
                ui,
                snap.left_stick,
                cfg.inner_deadzone,
                cfg.outer_saturation,
            );
            ui.label(
                RichText::new(format!(
                    "L: ({:+.2}, {:+.2})  R: ({:+.2}, {:+.2})",
                    snap.left_stick.0, snap.left_stick.1, snap.right_stick.0, snap.right_stick.1
                ))
                .monospace()
                .small(),
            );
            ui.label(
                RichText::new(format!(
                    "Triggers LT {:.2} / RT {:.2} · D-Pad ({:+}, {:+})",
                    snap.triggers.0, snap.triggers.1, snap.dpad.0, snap.dpad.1
                ))
                .monospace()
                .small(),
            );
            ui.add(
                egui::ProgressBar::new(snap.curved_output.abs().clamp(0.0, 1.0))
                    .desired_width(140.0)
                    .text(format!("Curved {:+.2}", snap.curved_output)),
            );
        });
        ui.separator();
        ui.vertical(|ui| {
            ui.strong("Calibration");
            if ui
                .add(egui::Slider::new(&mut cfg.inner_deadzone, 0.05..=0.45).text("Inner Deadzone"))
                .changed()
            {
                cfg_changed = true;
            }
            if ui
                .add(egui::Slider::new(&mut cfg.expo, 0.0..=1.0).text("Precision Expo"))
                .changed()
            {
                cfg_changed = true;
            }
            ui.horizontal_wrapped(|ui| {
                cfg_changed |= ui.checkbox(&mut cfg.invert_x, "Invert X").changed();
                cfg_changed |= ui.checkbox(&mut cfg.invert_y, "Invert Y").changed();
                cfg_changed |= ui.checkbox(&mut cfg.invert_z, "Invert Z").changed();
                cfg_changed |= ui
                    .checkbox(&mut cfg.rumble_feedback, "Tactile Rumble")
                    .changed();
            });
            ui.label(
                RichText::new(format!("Last action: {}", snap.last_action))
                    .small()
                    .weak(),
            );
            if let Some(ref err) = snap.last_error {
                ui.label(
                    RichText::new(format!("Driver error: {err}"))
                        .small()
                        .color(Color32::from_rgb(0xEF, 0x53, 0x50)),
                );
            }
        });
    });

    ui.separator();

    // 5. Controller Preset & MPG Safety Button Map
    ui.horizontal_wrapped(|ui| {
        ui.strong("Controller Preset:");
        for preset in ControllerPreset::ALL {
            if ui
                .selectable_label(cfg.preset == preset, preset.display_name())
                .clicked()
            {
                cfg.preset = preset;
                cfg_changed = true;
            }
        }
    });

    let p = cfg.preset;
    let m = &cfg.mapping;
    egui::Grid::new("mpg_button_map_grid")
        .num_columns(2)
        .striped(true)
        .spacing(vec2(18.0, 2.0))
        .show(ui, |ui| {
            let rows = [
                (
                    "Deadman Hold-to-Move",
                    button_label(m.deadman, p).to_string(),
                ),
                (
                    "Unconditional Emergency Stop",
                    format!(
                        "{} or {}",
                        button_label(m.estop_primary, p),
                        button_label(m.estop_secondary, p)
                    ),
                ),
                (
                    "Two-Handed Fast Jog",
                    format!(
                        "{} + {}",
                        button_label(m.deadman, p),
                        button_label(m.fast_enable, p)
                    ),
                ),
                (
                    "Axis Select (X / Y / Z / W / Off)",
                    format!(
                        "{} / {} / {}+{} / {}+{} / {}",
                        button_label(m.select_x, p),
                        button_label(m.select_y, p),
                        button_label(m.axis_shift, p),
                        button_label(m.select_y, p),
                        button_label(m.axis_shift, p),
                        button_label(m.select_x, p),
                        button_label(m.axis_off, p)
                    ),
                ),
                ("Step Cycle", button_label(m.cycle_step, p).to_string()),
                (
                    "Step / Continuous Toggle",
                    button_label(m.toggle_mode, p).to_string(),
                ),
                (
                    "Red-Light Pointer",
                    format!(
                        "{} + {}",
                        button_label(m.deadman, p),
                        button_label(m.red_light_toggle, p)
                    ),
                ),
                (
                    "Guarded Home XY (hold 0.6s)",
                    format!(
                        "{} + {} + {}",
                        button_label(m.deadman, p),
                        button_label(m.home_modifier, p),
                        button_label(m.red_light_toggle, p)
                    ),
                ),
            ];
            for (desc, bind) in rows {
                ui.label(desc);
                ui.label(RichText::new(bind).monospace().small());
                ui.end_row();
            }
        });

    if cfg_changed {
        svc.set_config(cfg);
    }

    estop_clicked
}

fn draw_stick_box(
    ui: &mut egui::Ui,
    stick: (f32, f32),
    inner_deadzone: f32,
    outer_saturation: f32,
) {
    let size = vec2(124.0, 124.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    resp.widget_info(|| WidgetInfo::labeled(Role::Image, true, "Left analog stick telemetry"));
    let painter = ui.painter_at(rect);

    painter.rect_filled(
        rect,
        CornerRadius::same(4),
        Color32::from_rgb(0x12, 0x16, 0x1C),
    );
    painter.rect_stroke(
        rect,
        CornerRadius::same(4),
        Stroke::new(1.0, Color32::from_gray(85)),
        StrokeKind::Inside,
    );

    let center = rect.center();
    let radius = rect.width() * 0.44;
    // Crosshairs
    painter.line_segment(
        [
            pos2(rect.min.x + 6.0, center.y),
            pos2(rect.max.x - 6.0, center.y),
        ],
        Stroke::new(1.0, Color32::from_gray(42)),
    );
    painter.line_segment(
        [
            pos2(center.x, rect.min.y + 6.0),
            pos2(center.x, rect.max.y - 6.0),
        ],
        Stroke::new(1.0, Color32::from_gray(42)),
    );
    // Outer saturation ring
    painter.circle_stroke(
        center,
        radius * outer_saturation.clamp(0.1, 1.0),
        Stroke::new(1.0, Color32::from_rgb(0x56, 0xB4, 0xE9)),
    );
    // Inner deadzone ring
    painter.circle_stroke(
        center,
        radius * inner_deadzone.clamp(0.02, 0.9),
        Stroke::new(1.0, Color32::from_rgb(0xF5, 0xB4, 0x00)),
    );
    // Live stick dot (Y upward)
    let sx = stick.0.clamp(-1.0, 1.0);
    let sy = stick.1.clamp(-1.0, 1.0);
    let dot = pos2(center.x + sx * radius, center.y - sy * radius);
    let outside_dz = (sx * sx + sy * sy).sqrt() > inner_deadzone;
    let dot_col = if outside_dz {
        Color32::from_rgb(0x00, 0xE5, 0xB0)
    } else {
        Color32::from_gray(190)
    };
    painter.circle_filled(dot, 5.0, dot_col);
    painter.text(
        pos2(rect.min.x + 4.0, rect.min.y + 8.0),
        Align2::LEFT_CENTER,
        "DZ",
        FontId::monospace(9.0),
        Color32::from_rgb(0xF5, 0xB4, 0x00),
    );
}
