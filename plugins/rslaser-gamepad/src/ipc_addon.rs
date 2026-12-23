//! Standalone `native-ipc` stdio JSONL protocol server, declarative `RichUiPanelSpec`
//! builder, and `RSLASER_GAMEPAD_VIRTUAL_TCP` test-rig hook for `rslaser-gamepad-addon`.

use crate::backend::{
    DeviceId, GamepadBackend, NativeGamepadBackend, RawGamepadState, VirtualGamepadBackend,
    VirtualGamepadHandle,
};
use crate::config::{
    ButtonMask, ControllerPreset, DriverPreference, GamepadButton, GamepadMpgConfig, JogAxisPolicy,
};
use crate::mapping::{MpgAxis, MpgJogMode, button_label};
use crate::runner::{GamepadHudSnapshot, GamepadPendantService};
use crate::safety_mpg::{GamepadControlSink, GamepadMachineSnapshot, MpgInterlockState};
use parking_lot::{Mutex, RwLock};
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

pub const PLUGIN_ID: &str = "gamepad";
pub const PLUGIN_NAME: &str = "Gamepad MPG Pendant";
pub const PLUGIN_VERSION: &str = "0.2.0";
pub const API_VERSION: &str = "3.0.0";
pub const WORKSPACE_ID: &str = "ws_gamepad";
pub const CMD_ESTOP: &str = "plugin.gamepad.estop";
pub const SETTING_CONFIG_KEY: &str = "plugin.gamepad.config";

const HEARTBEAT_INTERVAL_MS: u64 = 100;
const PANEL_PUSH_INTERVAL_MS: u64 = 66; // ~15 Hz

const PRESET_CHOICES: [&str; 3] = [
    "Xbox / XInput",
    "DualSense / PlayStation",
    "Generic DirectInput",
];
const DRIVER_CHOICES: [&str; 3] = [
    "Auto",
    "Gilrs (XInput / evdev / IOKit)",
    "DirectInput / WinMM",
];
const POLICY_CHOICES: [&str; 2] = ["Single-Axis MPG (Default)", "Dual-Axis X/Y (Z Isolated)"];

/// Thread-safe JSONL line writer backed by `stdout` (or an in-memory sink in tests).
#[derive(Clone)]
pub struct IpcWriter {
    inner: Arc<Mutex<Box<dyn Write + Send>>>,
}

impl IpcWriter {
    pub fn new(writer: Box<dyn Write + Send>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(writer)),
        }
    }

    pub fn stdout() -> Self {
        Self::new(Box::new(io::stdout()))
    }

    pub fn send(&self, msg: &Value) {
        if let Ok(line) = serde_json::to_string(msg) {
            let mut guard = self.inner.lock();
            let _ = guard.write_all(line.as_bytes());
            let _ = guard.write_all(b"\n");
            let _ = guard.flush();
        }
    }
}

/// Zero-emission [`GamepadControlSink`] forwarding all commands over `native-ipc` JSONL.
pub struct IpcControlSink {
    writer: IpcWriter,
    machine: Arc<RwLock<GamepadMachineSnapshot>>,
}

impl IpcControlSink {
    pub fn new(writer: IpcWriter) -> Self {
        Self {
            writer,
            // Fail-closed until the host sends `machine_status` with `connected: true`.
            machine: Arc::new(RwLock::new(GamepadMachineSnapshot::default())),
        }
    }

    pub fn update_machine_status(&self, snapshot: GamepadMachineSnapshot) {
        *self.machine.write() = snapshot;
    }

    fn emit_cmd(&self, cmd: Value) {
        self.writer.send(&json!({
            "op": "pendant_cmd",
            "cmd": cmd,
        }));
    }
}

impl GamepadControlSink for IpcControlSink {
    fn machine_snapshot(&self) -> GamepadMachineSnapshot {
        *self.machine.read()
    }

    fn emergency_stop(&self, reason: &str) {
        self.emit_cmd(json!({
            "kind": "emergency_stop",
            "reason": reason,
        }));
    }

    fn pause_job(&self) {
        self.emit_cmd(json!({
            "kind": "pause_job",
        }));
    }

    fn jog_start(&self, axis: MpgAxis, direction: i32, fast: bool) {
        if !axis.is_motion_axis() || direction == 0 {
            return;
        }
        self.emit_cmd(json!({
            "kind": "jog_start",
            "axis": axis.as_str(),
            "direction": if direction > 0 { 1 } else { -1 },
            "fast": fast,
        }));
    }

    fn jog_stop(&self, axis: Option<MpgAxis>) {
        let axis_val = match axis {
            Some(a) if a.is_motion_axis() => Value::String(a.as_str().to_string()),
            _ => Value::Null,
        };
        self.emit_cmd(json!({
            "kind": "jog_stop",
            "axis": axis_val,
        }));
    }

    fn jog_keepalive(&self) {
        self.emit_cmd(json!({
            "kind": "jog_keepalive",
        }));
    }

    fn jog_step(&self, axis: MpgAxis, direction: i32, step_mm: f64, fast: bool) {
        if !axis.is_motion_axis() || direction == 0 || !step_mm.is_finite() || step_mm <= 0.0 {
            return;
        }
        self.emit_cmd(json!({
            "kind": "jog_step",
            "axis": axis.as_str(),
            "direction": if direction > 0 { 1 } else { -1 },
            "step_mm": step_mm,
            "fast": fast,
        }));
    }

    fn set_red_light(&self, on: bool) -> Result<(), String> {
        self.emit_cmd(json!({
            "kind": "set_red_light",
            "on": on,
        }));
        Ok(())
    }

    fn home_xy(&self) {
        self.emit_cmd(json!({
            "kind": "home_xy",
        }));
    }
}

/// Build `PluginMetadata` JSON returned in `describe` responses (`plugins/PROTOCOL.md` §§2, 5).
pub fn describe_metadata() -> Value {
    json!({
        "id": PLUGIN_ID,
        "name": PLUGIN_NAME,
        "version": PLUGIN_VERSION,
        "api_version": API_VERSION,
        "summary": "Native OS gamepad driver (XInput, WinMM/DirectInput, evdev, IOKit) with industrial MPG pendant safety features",
        "commands": [
            {
                "id": CMD_ESTOP,
                "label": "Gamepad MPG E-Stop",
                "min_mode": "operator",
                "checkable": false,
                "workspace": "machine"
            }
        ],
        "workspaces": [
            {
                "id": WORKSPACE_ID,
                "title": "MPG Pendant...",
                "icon": "icon.svg",
                "order": 50,
                "min_mode": "operator",
                "slot": "machine.pendant",
                "description": "Industrial MPG pendant controls mapped to native OS gamepad drivers"
            }
        ]
    })
}

fn preset_label(preset: ControllerPreset) -> &'static str {
    match preset {
        ControllerPreset::XboxXInput => PRESET_CHOICES[0],
        ControllerPreset::DualSensePlayStation => PRESET_CHOICES[1],
        ControllerPreset::DirectInputGeneric => PRESET_CHOICES[2],
    }
}

fn parse_preset_label(label: &str) -> Option<ControllerPreset> {
    match label {
        "Xbox / XInput" | "XboxXInput" => Some(ControllerPreset::XboxXInput),
        "DualSense / PlayStation" | "PlayStation / DualSense" | "DualSensePlayStation" => {
            Some(ControllerPreset::DualSensePlayStation)
        }
        "Generic DirectInput" | "DirectInput / Generic" | "DirectInputGeneric" => {
            Some(ControllerPreset::DirectInputGeneric)
        }
        _ => None,
    }
}

fn driver_label(pref: DriverPreference) -> &'static str {
    match pref {
        DriverPreference::Auto => DRIVER_CHOICES[0],
        DriverPreference::GilrsPreferred => DRIVER_CHOICES[1],
        DriverPreference::WinMmDirectInputOnly => DRIVER_CHOICES[2],
    }
}

fn parse_driver_label(label: &str) -> Option<DriverPreference> {
    match label {
        "Auto" | "Auto (Native + DirectInput Fallback)" => Some(DriverPreference::Auto),
        "Gilrs (XInput / evdev / IOKit)" | "GilrsPreferred" => {
            Some(DriverPreference::GilrsPreferred)
        }
        "DirectInput / WinMM" | "Windows DirectInput / WinMM" | "WinMmDirectInputOnly" => {
            Some(DriverPreference::WinMmDirectInputOnly)
        }
        _ => None,
    }
}

fn policy_label(policy: JogAxisPolicy) -> &'static str {
    match policy {
        JogAxisPolicy::SingleAxisMpg => POLICY_CHOICES[0],
        JogAxisPolicy::DualAxisXY => POLICY_CHOICES[1],
    }
}

fn parse_policy_label(label: &str) -> Option<JogAxisPolicy> {
    match label {
        "Single-Axis MPG (Default)" | "Single-Axis MPG Lockout" | "SingleAxisMpg" => {
            Some(JogAxisPolicy::SingleAxisMpg)
        }
        "Dual-Axis X/Y (Z Isolated)" | "Dual-Axis XY (Z/W Locked)" | "DualAxisXY" => {
            Some(JogAxisPolicy::DualAxisXY)
        }
        _ => None,
    }
}

fn badge_tone(interlock: MpgInterlockState) -> &'static str {
    match interlock {
        MpgInterlockState::Ready { .. } | MpgInterlockState::Jogging { fast: false, .. } => "safe",
        MpgInterlockState::EStopLatched
        | MpgInterlockState::WatchdogTripped { .. }
        | MpgInterlockState::MachineFaulted => "danger",
        MpgInterlockState::DeadmanReleased
        | MpgInterlockState::NeutralReturnRequired(_)
        | MpgInterlockState::Jogging { fast: true, .. }
        | MpgInterlockState::JobBusyLockout => "warn",
        MpgInterlockState::Disabled
        | MpgInterlockState::NoController
        | MpgInterlockState::AxisOff
        | MpgInterlockState::MachineOffline => "info",
    }
}

fn status_pill_text(snap: &GamepadHudSnapshot, cfg: &GamepadMpgConfig) -> String {
    if !snap.enabled {
        return "MPG: DISABLED".to_string();
    }
    if matches!(snap.interlock, MpgInterlockState::EStopLatched) {
        return "MPG: E-STOP LATCHED".to_string();
    }
    if matches!(snap.interlock, MpgInterlockState::WatchdogTripped { .. }) {
        return "MPG: WATCHDOG HALT".to_string();
    }
    if !snap.connected {
        return "MPG: NO GAMEPAD".to_string();
    }
    if matches!(snap.interlock, MpgInterlockState::MachineFaulted) {
        return "MPG: MACHINE FAULT".to_string();
    }
    if matches!(snap.interlock, MpgInterlockState::JobBusyLockout) {
        return "MPG: JOB LOCKOUT".to_string();
    }
    if snap.active_axis == MpgAxis::Off {
        return format!("MPG: OFF | {}", snap.interlock.badge_label());
    }
    let deadman_str = if snap.deadman_held {
        "DEADMAN HELD".to_string()
    } else {
        format!("HOLD {}", button_label(cfg.mapping.deadman, cfg.preset))
    };
    format!(
        "MPG: {} | {} {:.2} mm | {}",
        snap.active_axis.as_str(),
        snap.jog_mode.as_str(),
        snap.step_mm,
        deadman_str
    )
}

fn button_spec(id: &str, label: &str, enabled: bool, primary: bool, danger: bool) -> Value {
    json!({
        "id": id,
        "label": label,
        "enabled": enabled,
        "primary": primary,
        "danger": danger,
    })
}

/// Build the declarative `RichUiPanelSpec` JSON matching `plugins/PROTOCOL.md` §3.
pub fn build_gamepad_panel(snap: &GamepadHudSnapshot, cfg: &GamepadMpgConfig) -> Value {
    let device_line = if snap.connected {
        let drv = if snap.driver_label.is_empty() {
            "Native"
        } else {
            snap.driver_label.as_str()
        };
        format!(
            "{} ({drv} · Battery: {})",
            snap.device_name,
            snap.battery.display_text()
        )
    } else if let Some(err) = &snap.last_error {
        format!("No gamepad connected ({err})")
    } else {
        "No native gamepad connected".to_string()
    };
    let subtitle =
        format!("{device_line} — Zero-Emission Boundary: Laser Arm & Fire Physically Unmapped");

    let gauge_status = if !snap.connected {
        "DISCONNECTED"
    } else if snap.active_jog.is_some() {
        "JOGGING"
    } else if snap.curved_output.abs() > 0.0 || snap.dpad != (0, 0) {
        "DEFLECTED"
    } else {
        "NEUTRAL"
    };

    let m = &cfg.mapping;
    let p = cfg.preset;
    let deadman_lbl = button_label(m.deadman, p);
    let fast_lbl = button_label(m.fast_enable, p);
    let estop_lbl = format!(
        "{} / {}",
        button_label(m.estop_primary, p),
        button_label(m.estop_secondary, p)
    );
    let x_lbl = button_label(m.select_x, p);
    let y_lbl = button_label(m.select_y, p);
    let shift_lbl = button_label(m.axis_shift, p);
    let off_lbl = button_label(m.axis_off, p);
    let step_lbl = button_label(m.cycle_step, p);
    let mode_lbl = button_label(m.toggle_mode, p);
    let red_lbl = button_label(m.red_light_toggle, p);
    let home_lbl = format!(
        "{deadman_lbl} + {} + {red_lbl} ({} ms)",
        button_label(m.home_modifier, p),
        cfg.home_hold_confirm_ms
    );

    let mapping_rows = vec![
        json!({"id": "deadman", "cells": ["Deadman Enable", deadman_lbl, "Hold required for motion"], "selected": snap.deadman_held}),
        json!({"id": "estop", "cells": ["Emergency Stop", estop_lbl, "Unconditional (no deadman)"], "selected": matches!(snap.interlock, MpgInterlockState::EStopLatched)}),
        json!({"id": "fast", "cells": ["Fast Jog Enable", format!("{deadman_lbl} + {fast_lbl}"), "Two-handed fast tier"], "selected": snap.fast_enable_held && snap.deadman_held}),
        json!({"id": "sel_x", "cells": ["Select X Axis", x_lbl, "Controls neutral required"], "selected": snap.active_axis == MpgAxis::X}),
        json!({"id": "sel_y", "cells": ["Select Y Axis", y_lbl, "Controls neutral required"], "selected": snap.active_axis == MpgAxis::Y}),
        json!({"id": "sel_z", "cells": ["Select Z Axis", format!("{shift_lbl} + {y_lbl}"), "2-control Z-crash guard"], "selected": snap.active_axis == MpgAxis::Z}),
        json!({"id": "sel_w", "cells": ["Select W Axis", format!("{shift_lbl} + {x_lbl}"), "2-control W guard"], "selected": snap.active_axis == MpgAxis::W}),
        json!({"id": "axis_off", "cells": ["Axis Off / Neutral", off_lbl, "Always stops jog"], "selected": snap.active_axis == MpgAxis::Off}),
        json!({"id": "cycle_step", "cells": ["Cycle Step Size", step_lbl, "0.05..10.0 mm"], "selected": false}),
        json!({"id": "toggle_mode", "cells": ["Toggle Step / Cont.", mode_lbl, "Anti-jump neutral latch"], "selected": false}),
        json!({"id": "red_light", "cells": ["Red-Light / Pause", red_lbl, "Idle+deadman / job pause"], "selected": false}),
        json!({"id": "home_xy", "cells": ["Home XY Chord", home_lbl, "Hold-to-confirm neutral"], "selected": snap.home_chord_progress > 0.0}),
    ];

    let step_buttons = [
        ("step_0_05", "0.05", 0.05_f64),
        ("step_0_1", "0.1", 0.1_f64),
        ("step_1_0", "1.0", 1.0_f64),
        ("step_5_0", "5.0", 5.0_f64),
        ("step_10_0", "10.0", 10.0_f64),
    ]
    .into_iter()
    .map(|(id, lbl, val)| button_spec(id, lbl, true, (snap.step_mm - val).abs() < 1e-4, false))
    .collect::<Vec<_>>();

    json!({
        "title": PLUGIN_NAME,
        "subtitle": subtitle,
        "status_pill": status_pill_text(snap, cfg),
        "close_modal": false,
        "left_elements": [
            {
                "badge": {
                    "tone": badge_tone(snap.interlock),
                    "label": snap.interlock.badge_label(),
                    "detail": snap.interlock.detail_message(),
                }
            },
            {
                "action_button": button_spec("estop", "MPG E-STOP", true, false, true)
            },
            {
                "xy_pad_gauge": {
                    "id": "left_stick",
                    "label": "Left Stick / D-Pad",
                    "x": snap.left_stick.0,
                    "y": snap.left_stick.1,
                    "inner_deadzone": cfg.inner_deadzone,
                    "outer_saturation": cfg.outer_saturation,
                    "curved_output": snap.curved_output,
                    "dpad": [snap.dpad.0, snap.dpad.1],
                    "status": gauge_status,
                }
            },
            { "heading": "Axis Selector" },
            {
                "button_row": [
                    button_spec("axis_off", "OFF", true, snap.active_axis == MpgAxis::Off, false),
                    button_spec("axis_x", "X", true, snap.active_axis == MpgAxis::X, false),
                    button_spec("axis_y", "Y", true, snap.active_axis == MpgAxis::Y, false),
                    button_spec("axis_z", "Z (RT+Y)", true, snap.active_axis == MpgAxis::Z, false),
                    button_spec("axis_w", "W (RT+X)", true, snap.active_axis == MpgAxis::W, false),
                ]
            },
            { "heading": "Mode" },
            {
                "button_row": [
                    button_spec("mode_step", "STEP (Pulses)", true, snap.jog_mode == MpgJogMode::Step, false),
                    button_spec("mode_cont", "CONTINUOUS", true, snap.jog_mode == MpgJogMode::Continuous, false),
                ]
            },
            { "heading": "Step Size (mm)" },
            {
                "button_row": step_buttons
            },
            {
                "paragraph": format!("Last action: {} (dispatched: {})", snap.last_action, snap.commands_dispatched)
            }
        ],
        "elements": [
            { "heading": "Controller & Safety Settings" },
            {
                "form_field": {
                    "id": "enabled",
                    "label": "Enable Gamepad MPG",
                    "kind": { "toggle": true },
                    "value": cfg.enabled.to_string(),
                    "enabled": true,
                }
            },
            {
                "form_field": {
                    "id": "preset",
                    "label": "Controller Preset",
                    "kind": { "choice": PRESET_CHOICES },
                    "value": preset_label(cfg.preset),
                    "enabled": true,
                }
            },
            {
                "form_field": {
                    "id": "driver_preference",
                    "label": "OS Driver Backend",
                    "kind": { "choice": DRIVER_CHOICES },
                    "value": driver_label(cfg.driver_preference),
                    "enabled": true,
                }
            },
            {
                "form_field": {
                    "id": "axis_policy",
                    "label": "Axis Policy",
                    "kind": { "choice": POLICY_CHOICES },
                    "value": policy_label(cfg.axis_policy),
                    "enabled": true,
                }
            },
            {
                "form_field": {
                    "id": "inner_deadzone",
                    "label": "Inner Deadzone",
                    "kind": { "number": 0.18 },
                    "value": format!("{:.2}", cfg.inner_deadzone),
                    "enabled": true,
                }
            },
            {
                "form_field": {
                    "id": "expo",
                    "label": "Stick Expo Curve",
                    "kind": { "number": 0.55 },
                    "value": format!("{:.2}", cfg.expo),
                    "enabled": true,
                }
            },
            {
                "form_field": {
                    "id": "invert_x",
                    "label": "Invert X Axis",
                    "kind": { "toggle": false },
                    "value": cfg.invert_x.to_string(),
                    "enabled": true,
                }
            },
            {
                "form_field": {
                    "id": "invert_y",
                    "label": "Invert Y Axis",
                    "kind": { "toggle": false },
                    "value": cfg.invert_y.to_string(),
                    "enabled": true,
                }
            },
            {
                "form_field": {
                    "id": "invert_z",
                    "label": "Invert Z Axis",
                    "kind": { "toggle": false },
                    "value": cfg.invert_z.to_string(),
                    "enabled": true,
                }
            },
            {
                "form_field": {
                    "id": "rumble_feedback",
                    "label": "Tactile Rumble Feedback",
                    "kind": { "toggle": true },
                    "value": cfg.rumble_feedback.to_string(),
                    "enabled": true,
                }
            },
            "separator",
            { "heading": format!("MPG Control Map ({})", preset_label(cfg.preset)) },
            {
                "table": {
                    "id": "mpg_mapping",
                    "columns": [
                        { "id": "function", "label": "Function", "priority": "primary", "width_px": null },
                        { "id": "control", "label": "Control", "priority": "primary", "width_px": null },
                        { "id": "guard", "label": "Safety Guard", "priority": "secondary", "width_px": null }
                    ],
                    "rows": mapping_rows,
                    "total_rows": 12,
                    "empty_text": "No mappings",
                    "row_selectable": false,
                }
            }
        ]
    })
}

fn parse_bool(val: &Value) -> Option<bool> {
    match val {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Some(true),
            "false" | "0" | "no" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn parse_f32(val: &Value) -> Option<f32> {
    match val {
        Value::Number(n) => n.as_f64().map(|v| v as f32),
        Value::String(s) => s.trim().parse::<f32>().ok(),
        _ => None,
    }
}

fn apply_config_field(cfg: &mut GamepadMpgConfig, field: &str, value: &Value) -> bool {
    match field {
        "enabled" => {
            if let Some(b) = parse_bool(value) {
                cfg.enabled = b;
                return true;
            }
        }
        "preset" => {
            if let Some(s) = value.as_str()
                && let Some(preset) = parse_preset_label(s)
            {
                cfg.preset = preset;
                return true;
            }
        }
        "driver_preference" => {
            if let Some(s) = value.as_str()
                && let Some(pref) = parse_driver_label(s)
            {
                cfg.driver_preference = pref;
                return true;
            }
        }
        "axis_policy" => {
            if let Some(s) = value.as_str()
                && let Some(policy) = parse_policy_label(s)
            {
                cfg.axis_policy = policy;
                return true;
            }
        }
        "inner_deadzone" => {
            if let Some(v) = parse_f32(value) {
                cfg.inner_deadzone = v;
                return true;
            }
        }
        "expo" => {
            if let Some(v) = parse_f32(value) {
                cfg.expo = v;
                return true;
            }
        }
        "invert_x" => {
            if let Some(b) = parse_bool(value) {
                cfg.invert_x = b;
                return true;
            }
        }
        "invert_y" => {
            if let Some(b) = parse_bool(value) {
                cfg.invert_y = b;
                return true;
            }
        }
        "invert_z" => {
            if let Some(b) = parse_bool(value) {
                cfg.invert_z = b;
                return true;
            }
        }
        "rumble_feedback" => {
            if let Some(b) = parse_bool(value) {
                cfg.rumble_feedback = b;
                return true;
            }
        }
        _ => {}
    }
    false
}

fn load_config_from_settings(settings: &Value) -> Option<GamepadMpgConfig> {
    let val = settings.get(SETTING_CONFIG_KEY)?;
    if let Some(s) = val.as_str() {
        GamepadMpgConfig::from_json_str(s).ok()
    } else {
        serde_json::from_value::<GamepadMpgConfig>(val.clone())
            .ok()
            .map(GamepadMpgConfig::validate_and_clamp)
    }
}

fn parse_button_name(name: &str) -> Option<GamepadButton> {
    match name {
        "South" => Some(GamepadButton::South),
        "East" => Some(GamepadButton::East),
        "West" => Some(GamepadButton::West),
        "North" => Some(GamepadButton::North),
        "LeftBumper" => Some(GamepadButton::LeftBumper),
        "RightBumper" => Some(GamepadButton::RightBumper),
        "LeftTrigger2" => Some(GamepadButton::LeftTrigger2),
        "RightTrigger2" => Some(GamepadButton::RightTrigger2),
        "Select" => Some(GamepadButton::Select),
        "Start" => Some(GamepadButton::Start),
        "Mode" => Some(GamepadButton::Mode),
        "LeftThumb" => Some(GamepadButton::LeftThumb),
        "RightThumb" => Some(GamepadButton::RightThumb),
        "DPadUp" => Some(GamepadButton::DPadUp),
        "DPadDown" => Some(GamepadButton::DPadDown),
        "DPadLeft" => Some(GamepadButton::DPadLeft),
        "DPadRight" => Some(GamepadButton::DPadRight),
        _ => None,
    }
}

fn spawn_virtual_tcp_bridge(addr: String, handle: VirtualGamepadHandle) {
    let Ok(stream) = TcpStream::connect(&addr) else {
        eprintln!("rslaser-gamepad-addon: failed to connect RSLASER_GAMEPAD_VIRTUAL_TCP={addr}");
        return;
    };
    let _ = stream.set_nodelay(true);
    let _ = thread::Builder::new()
        .name("gamepad-virtual-tcp".to_string())
        .spawn(move || {
            let reader = BufReader::new(stream);
            let mut active_id = DeviceId(1);
            for line in reader.lines() {
                let Ok(line) = line else {
                    break;
                };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                let target_id = val
                    .get("id")
                    .and_then(|v| v.as_u64())
                    .map(DeviceId)
                    .unwrap_or(active_id);

                if let Some(name) = val.get("connect").and_then(|v| v.as_str()) {
                    active_id = target_id;
                    let init_state = val
                        .get("state")
                        .map(parse_virtual_state)
                        .unwrap_or_default();
                    handle.connect(target_id, name, init_state);
                    continue;
                }
                if val.get("disconnect").and_then(|v| v.as_bool()) == Some(true) {
                    handle.disconnect(target_id);
                    continue;
                }
                if let Some(auto_hb) = val.get("auto_heartbeat").and_then(|v| v.as_bool()) {
                    handle.set_frozen(!auto_hb);
                }
                if val.get("advance_seq").and_then(|v| v.as_bool()) == Some(true) {
                    handle.advance_report_seq(target_id);
                }
                if let Some(state_val) = val.get("state") {
                    let st = parse_virtual_state(state_val);
                    handle.set_state(target_id, st);
                }
            }
        });
}

fn parse_virtual_state(val: &Value) -> RawGamepadState {
    let mut pressed = ButtonMask::EMPTY;
    if let Some(arr) = val.get("buttons").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(name) = item.as_str()
                && let Some(btn) = parse_button_name(name)
            {
                pressed.insert(btn);
            }
        }
    }
    RawGamepadState {
        left_x: val.get("left_x").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
        left_y: val.get("left_y").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
        right_x: val.get("right_x").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
        right_y: val.get("right_y").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
        left_trigger: val
            .get("left_trigger")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as f32,
        right_trigger: val
            .get("right_trigger")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as f32,
        dpad_x: val.get("dpad_x").and_then(|v| v.as_i64()).unwrap_or(0) as i8,
        dpad_y: val.get("dpad_y").and_then(|v| v.as_i64()).unwrap_or(0) as i8,
        pressed,
        report_seq: 0,
        timestamp_ms: 0,
    }
    .sanitized()
}

fn handle_ui_event(
    svc: &GamepadPendantService,
    writer: &IpcWriter,
    event_json: &str,
) -> Result<Value, String> {
    let ev: Value =
        serde_json::from_str(event_json).map_err(|e| format!("invalid ui_event JSON: {e}"))?;
    let ev_type = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match ev_type {
        "button" => {
            let id = ev.get("id").and_then(|v| v.as_str()).unwrap_or("");
            match id {
                "estop" => svc.trigger_estop_from_ui(),
                "axis_off" => svc.select_axis_from_ui(MpgAxis::Off),
                "axis_x" => svc.select_axis_from_ui(MpgAxis::X),
                "axis_y" => svc.select_axis_from_ui(MpgAxis::Y),
                "axis_z" => svc.select_axis_from_ui(MpgAxis::Z),
                "axis_w" => svc.select_axis_from_ui(MpgAxis::W),
                "mode_step" => svc.set_mode_from_ui(MpgJogMode::Step),
                "mode_cont" => svc.set_mode_from_ui(MpgJogMode::Continuous),
                "step_0_05" => svc.set_step_mm_from_ui(0.05),
                "step_0_1" => svc.set_step_mm_from_ui(0.1),
                "step_1_0" => svc.set_step_mm_from_ui(1.0),
                "step_5_0" => svc.set_step_mm_from_ui(5.0),
                "step_10_0" => svc.set_step_mm_from_ui(10.0),
                other => return Err(format!("unknown button id: {other}")),
            }
        }
        "change" => {
            let field = ev.get("field").and_then(|v| v.as_str()).unwrap_or("");
            let value = ev.get("value").unwrap_or(&Value::Null);
            let mut cfg = svc.config();
            if apply_config_field(&mut cfg, field, value) {
                let clamped = cfg.validate_and_clamp();
                svc.set_config(clamped.clone());
                if let Ok(cfg_val) = serde_json::to_value(&clamped) {
                    writer.send(&json!({
                        "op": "save_setting",
                        "key": SETTING_CONFIG_KEY,
                        "value": cfg_val,
                    }));
                }
            }
        }
        _ => {}
    }
    let snap = svc.snapshot();
    let cfg = svc.config();
    Ok(build_gamepad_panel(&snap, &cfg))
}

fn send_response_ok_json(writer: &IpcWriter, req_id: u64, value: &Value) {
    let result_json = serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string());
    writer.send(&json!({
        "op": "response",
        "req_id": req_id,
        "ok": true,
        "result_json": result_json,
    }));
}

fn send_response_err(writer: &IpcWriter, req_id: u64, err: impl Into<String>) {
    writer.send(&json!({
        "op": "response",
        "req_id": req_id,
        "ok": false,
        "error": err.into(),
    }));
}

/// Run the full `native-ipc` JSONL loop over `stdin`/`stdout` (fail-closed on EOF or `shutdown`).
pub fn run_stdio_addon() -> i32 {
    let writer = IpcWriter::stdout();
    let sink = Arc::new(IpcControlSink::new(writer.clone()));
    let initial_cfg = GamepadMpgConfig::default();

    let backend: Box<dyn GamepadBackend> = match std::env::var("RSLASER_GAMEPAD_VIRTUAL_TCP") {
        Ok(addr) if !addr.trim().is_empty() => {
            let (vb, handle) = VirtualGamepadBackend::pair();
            spawn_virtual_tcp_bridge(addr.trim().to_string(), handle);
            Box::new(vb)
        }
        _ => Box::new(NativeGamepadBackend::new(initial_cfg.driver_preference)),
    };

    let svc = GamepadPendantService::start_with_backend(
        backend,
        sink.clone() as Arc<dyn GamepadControlSink>,
        initial_cfg,
    );

    let stop_flag = Arc::new(AtomicBool::new(false));
    let pub_stop = Arc::clone(&stop_flag);
    let pub_writer = writer.clone();
    let pub_svc = Arc::clone(&svc);
    let publisher = thread::Builder::new()
        .name("gamepad-ipc-pub".to_string())
        .spawn(move || {
            let start = Instant::now();
            let mut last_hb_ms = 0u64;
            let mut last_panel_ms = 0u64;
            let mut last_panel_json = String::new();
            while !pub_stop.load(Ordering::SeqCst) {
                let now_ms = start.elapsed().as_millis() as u64;
                if (now_ms == 0 || now_ms.saturating_sub(last_hb_ms) >= HEARTBEAT_INTERVAL_MS)
                    && pub_svc.mpg_tick_age_ms() < 500
                {
                    last_hb_ms = now_ms;
                    pub_writer.send(&json!({
                        "op": "heartbeat",
                        "ts_ms": now_ms,
                    }));
                }
                if last_panel_json.is_empty()
                    || now_ms.saturating_sub(last_panel_ms) >= PANEL_PUSH_INTERVAL_MS
                {
                    last_panel_ms = now_ms;
                    let snap = pub_svc.snapshot();
                    let cfg = pub_svc.config();
                    let panel = build_gamepad_panel(&snap, &cfg);
                    if let Ok(serialized) = serde_json::to_string(&panel)
                        && serialized != last_panel_json
                    {
                        last_panel_json = serialized;
                        pub_writer.send(&json!({
                            "op": "panel_push",
                            "workspace_id": WORKSPACE_ID,
                            "panel": panel,
                        }));
                    }
                }
                thread::sleep(Duration::from_millis(16));
            }
        })
        .expect("spawn gamepad-ipc-pub thread");

    let stdin = io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let op = msg.get("op").and_then(|v| v.as_str()).unwrap_or("");
        let req_id = msg.get("req_id").and_then(|v| v.as_u64()).unwrap_or(0);

        match op {
            "init" => {
                if let Some(settings) = msg.get("settings")
                    && let Some(cfg) = load_config_from_settings(settings)
                {
                    svc.set_config(cfg);
                }
                let snap = svc.snapshot();
                let cfg = svc.config();
                writer.send(&json!({
                    "op": "panel_push",
                    "workspace_id": WORKSPACE_ID,
                    "panel": build_gamepad_panel(&snap, &cfg),
                }));
            }
            "describe" => {
                writer.send(&json!({
                    "op": "response",
                    "req_id": req_id,
                    "ok": true,
                    "metadata": describe_metadata(),
                }));
            }
            "activate" => {
                send_response_ok_json(&writer, req_id, &json!({"ok": true}));
            }
            "render_workspace" => {
                let ws_id = msg
                    .get("workspace_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or(WORKSPACE_ID);
                if ws_id == WORKSPACE_ID {
                    let snap = svc.snapshot();
                    let cfg = svc.config();
                    send_response_ok_json(&writer, req_id, &build_gamepad_panel(&snap, &cfg));
                } else {
                    send_response_err(&writer, req_id, format!("unknown workspace: {ws_id}"));
                }
            }
            "ui_event" => {
                let event_json = msg
                    .get("event_json")
                    .and_then(|v| v.as_str())
                    .unwrap_or("{}");
                match handle_ui_event(&svc, &writer, event_json) {
                    Ok(panel) => send_response_ok_json(&writer, req_id, &panel),
                    Err(err) => send_response_err(&writer, req_id, err),
                }
            }
            "invoke_command" => {
                let cmd_id = msg.get("cmd_id").and_then(|v| v.as_str()).unwrap_or("");
                if cmd_id == CMD_ESTOP {
                    svc.trigger_estop_from_ui();
                    send_response_ok_json(&writer, req_id, &json!({"ok": true}));
                } else {
                    send_response_err(&writer, req_id, format!("unknown command: {cmd_id}"));
                }
            }
            "machine_status" => {
                let snap = GamepadMachineSnapshot {
                    connected: msg
                        .get("connected")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    faulted: msg
                        .get("faulted")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    armed: msg.get("armed").and_then(|v| v.as_bool()).unwrap_or(false),
                    homed: msg.get("homed").and_then(|v| v.as_bool()).unwrap_or(false),
                    require_homed: msg
                        .get("require_homed")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    job_busy: msg
                        .get("job_busy")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    red_light_on: msg
                        .get("red_light_on")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                };
                sink.update_machine_status(snap);
            }
            "shutdown" => {
                break;
            }
            _ => {}
        }
    }

    // Fail-closed teardown: stop publisher, join worker, and guarantee final `jog_stop(None)`.
    stop_flag.store(true, Ordering::SeqCst);
    let _ = publisher.join();
    svc.stop();
    0
}
