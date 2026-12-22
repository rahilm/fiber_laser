//! Industrial MPG pendant safety state machine and compile-time zero-emission sink boundary.
//!
//! Enforces all 8 safety rules deterministically with an injected monotonic clock (`now_ms`):
//! 1. Deadman Hold-to-Move (`LB`/`L1`)
//! 2. Anti-Jump / Neutral-Return Interlock (`NeutralReturnRequired`)
//! 3. Unconditional Instant Emergency Stop (`B`/`East` or `Back`/`Select`)
//! 4. Disconnect & Stale-Report Watchdog Auto-Halt
//! 5. MPG Single-Axis Lockout (`MpgAxis::Off` startup default + `RT + Y`/`RT + X` Z/W guard)
//! 6. Rising-Edge Discrete D-Pad `JogStep` vs Two-Handed `LB + RB` Fast/Slow Continuous Analog Jog
//! 7. Machine State & Job Lockout (`MachineOffline`, `MachineFaulted`, `JobBusyLockout`)
//! 8. Compile-Time Zero-Emission Boundary ([`GamepadControlSink`])

use crate::backend::{BackendPoll, RawGamepadState};
use crate::config::{ButtonMask, GamepadButton, GamepadMpgConfig, JogAxisPolicy};
use crate::mapping::{MpgAxis, MpgJogMode, axis_inverted, resolve_analog_axis};
use mlaser_machine::MachineApi;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Machine state subset read by [`MpgSafetyEngine`] on every tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GamepadMachineSnapshot {
    pub connected: bool,
    pub faulted: bool,
    pub armed: bool,
    pub homed: bool,
    pub require_homed: bool,
    pub job_busy: bool,
    pub red_light_on: bool,
}

/// Specific reason the anti-jump neutral-return interlock latched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NeutralLatchReason {
    DeadmanEngagedWhileDeflected,
    ControllerConnectedWhileDeflected,
    DeviceSwitchedWhileDeflected,
    AxisChangedWhileDeflected,
    ModeChangedWhileDeflected,
    PluginEnabledWhileDeflected,
    RecoveredFromLockoutWhileDeflected,
}

impl NeutralLatchReason {
    pub const fn detail(self) -> &'static str {
        match self {
            Self::DeadmanEngagedWhileDeflected => {
                "Release stick and D-Pad to center after pressing deadman."
            }
            Self::ControllerConnectedWhileDeflected => {
                "Controller connected with motion input deflected — center all controls."
            }
            Self::DeviceSwitchedWhileDeflected => {
                "Active controller switched with motion input deflected — center all controls."
            }
            Self::AxisChangedWhileDeflected => {
                "Axis selector changed while deflected — center all controls before jogging."
            }
            Self::ModeChangedWhileDeflected => {
                "Jog mode changed while deflected — center all controls before jogging."
            }
            Self::PluginEnabledWhileDeflected => {
                "Gamepad plugin enabled while deflected — center all controls."
            }
            Self::RecoveredFromLockoutWhileDeflected => {
                "Lockout cleared while deflected — center all controls before jogging."
            }
        }
    }
}

/// Current interlock state surfaced in the `mlaser-ui` HUD badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MpgInterlockState {
    Disabled,
    NoController,
    MachineOffline,
    MachineFaulted,
    JobBusyLockout,
    EStopLatched,
    WatchdogTripped {
        age_ms: u64,
    },
    NeutralReturnRequired(NeutralLatchReason),
    AxisOff,
    DeadmanReleased,
    Ready {
        axis: MpgAxis,
        mode: MpgJogMode,
    },
    Jogging {
        axis: MpgAxis,
        direction: i32,
        fast: bool,
    },
}

impl MpgInterlockState {
    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::Disabled => "DISABLED",
            Self::NoController => "NO GAMEPAD",
            Self::MachineOffline => "MACHINE OFFLINE",
            Self::MachineFaulted => "MACHINE FAULT",
            Self::JobBusyLockout => "JOB LOCKOUT",
            Self::EStopLatched => "E-STOP LATCHED",
            Self::WatchdogTripped { .. } => "WATCHDOG HALT",
            Self::NeutralReturnRequired(_) => "CENTER STICK",
            Self::AxisOff => "AXIS OFF",
            Self::DeadmanReleased => "HOLD DEADMAN",
            Self::Ready { .. } => "READY",
            Self::Jogging { fast: true, .. } => "JOG FAST",
            Self::Jogging { fast: false, .. } => "JOG SLOW",
        }
    }

    pub fn detail_message(self) -> String {
        match self {
            Self::Disabled => "Gamepad MPG pendant is disabled.".to_string(),
            Self::NoController => "No native gamepad detected.".to_string(),
            Self::MachineOffline => {
                "Machine is offline — motion blocked (E-Stop remains active).".to_string()
            }
            Self::MachineFaulted => {
                "Machine fault active — jog blocked until fault is reset.".to_string()
            }
            Self::JobBusyLockout => {
                "Job active — jogging locked out (E-Stop and Pause remain active).".to_string()
            }
            Self::EStopLatched => {
                "Emergency stop latched — release E-Stop, deadman, and center sticks.".to_string()
            }
            Self::WatchdogTripped { age_ms } => {
                format!("No fresh controller report for {age_ms} ms — motion halted.")
            }
            Self::NeutralReturnRequired(reason) => reason.detail().to_string(),
            Self::AxisOff => "Select an axis (X, Y, RT+Y for Z, RT+X for W) to jog.".to_string(),
            Self::DeadmanReleased => "Hold Deadman (LB/L1) to enable axis motion.".to_string(),
            Self::Ready { axis, mode } => {
                format!(
                    "{} armed in {} mode — deadman held.",
                    axis.as_str(),
                    mode.as_str()
                )
            }
            Self::Jogging {
                axis,
                direction,
                fast,
            } => {
                let sign = if direction >= 0 { "+" } else { "-" };
                let tier = if fast { "FAST" } else { "SLOW" };
                format!("Jogging {sign}{} ({tier})", axis.as_str())
            }
        }
    }

    pub const fn is_motion_allowed(self) -> bool {
        matches!(self, Self::Ready { .. } | Self::Jogging { .. })
    }
}

/// Active continuous jog state on a single axis.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ActiveJogState {
    pub axis: MpgAxis,
    pub direction: i32,
    pub fast: bool,
    pub magnitude: f32,
}

/// Tactile force-feedback pulse request emitted by the safety engine.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RumblePulse {
    pub strong: f32,
    pub weak: f32,
    pub duration_ms: u32,
}

/// Pure command emitted by [`MpgSafetyEngine::tick`].
///
/// Contains ZERO laser-emission, arming, job-start, or arbitrary output variants.
#[derive(Debug, Clone, PartialEq)]
pub enum MpgCommand {
    EmergencyStop {
        reason: String,
    },
    PauseJob,
    JogStart {
        axis: MpgAxis,
        direction: i32,
        fast: bool,
    },
    JogStop {
        axis: Option<MpgAxis>,
    },
    JogKeepalive,
    JogStep {
        axis: MpgAxis,
        direction: i32,
        step_mm: f64,
        fast: bool,
    },
    SetRedLight {
        on: bool,
    },
    HomeXY,
}

impl MpgCommand {
    pub fn summary(&self) -> String {
        match self {
            Self::EmergencyStop { reason } => format!("E-Stop ({reason})"),
            Self::PauseJob => "Pause job".to_string(),
            Self::JogStart {
                axis,
                direction,
                fast,
            } => {
                let sign = if *direction >= 0 { "+" } else { "-" };
                let speed = if *fast { "FAST" } else { "SLOW" };
                format!("JogStart {sign}{} ({speed})", axis.as_str())
            }
            Self::JogStop { axis: Some(a) } => format!("JogStop {}", a.as_str()),
            Self::JogStop { axis: None } => "JogStop ALL".to_string(),
            Self::JogKeepalive => "JogKeepalive".to_string(),
            Self::JogStep {
                axis,
                direction,
                step_mm,
                fast,
            } => {
                let sign = if *direction >= 0 { "+" } else { "-" };
                let speed = if *fast { "FAST" } else { "SLOW" };
                format!("JogStep {sign}{} {step_mm:.2} mm ({speed})", axis.as_str())
            }
            Self::SetRedLight { on } => {
                if *on {
                    "Red-light ON".to_string()
                } else {
                    "Red-light OFF".to_string()
                }
            }
            Self::HomeXY => "Home XY".to_string(),
        }
    }
}

/// Complete output of one deterministic safety-engine tick.
#[derive(Debug, Clone)]
pub struct MpgStepOutput {
    pub commands: Vec<MpgCommand>,
    pub rumble: Option<RumblePulse>,
    pub interlock: MpgInterlockState,
    pub active_axis: MpgAxis,
    pub jog_mode: MpgJogMode,
    pub step_mm: f64,
    pub active_jog: Option<ActiveJogState>,
    pub active_jogs: Vec<ActiveJogState>,
    pub deadman_held: bool,
    pub fast_enable_held: bool,
    pub curved_output: f32,
    pub home_chord_progress: f32,
}

/// Compile-time zero-emission control sink boundary.
///
/// This trait deliberately exposes NO methods to arm the laser, start cutting jobs,
/// fire PWM/test pulses, reset faults, weaken safety config, or toggle laser/shutter/gas outputs.
pub trait GamepadControlSink: Send + Sync {
    fn machine_snapshot(&self) -> GamepadMachineSnapshot;
    fn emergency_stop(&self, reason: &str);
    fn pause_job(&self);
    fn jog_start(&self, axis: MpgAxis, direction: i32, fast: bool);
    fn jog_stop(&self, axis: Option<MpgAxis>);
    fn jog_keepalive(&self);
    fn jog_step(&self, axis: MpgAxis, direction: i32, step_mm: f64, fast: bool);
    fn set_red_light(&self, on: bool) -> Result<(), String>;
    fn home_xy(&self);
}

/// [`GamepadControlSink`] backed by any [`MachineApi`] (`DemoController`, `UiController`, etc.).
pub struct MachineApiControlSink {
    api: Arc<dyn MachineApi>,
}

impl MachineApiControlSink {
    pub fn new(api: Arc<dyn MachineApi>) -> Self {
        Self { api }
    }

    pub fn api(&self) -> &Arc<dyn MachineApi> {
        &self.api
    }
}

impl GamepadControlSink for MachineApiControlSink {
    fn machine_snapshot(&self) -> GamepadMachineSnapshot {
        let state = self.api.snapshot();
        let safety = self.api.safety();
        let phase = self.api.job_phase();
        let job_busy = self.api.job_active()
            || phase.is_live()
            || matches!(
                state.mode.as_str(),
                "process" | "dry_run" | "frame" | "origin" | "pause"
            );
        let red_light_on = state.outputs.get("red_light").copied().unwrap_or(false);
        GamepadMachineSnapshot {
            connected: state.connected && safety.state.is_connected(),
            faulted: safety.state.is_faulted() || !state.fault.is_empty(),
            armed: safety.armed,
            homed: state.homed,
            require_homed: self.api.require_homed(),
            job_busy,
            red_light_on,
        }
    }

    fn emergency_stop(&self, reason: &str) {
        self.api.safe_halt(reason);
        self.api.stop(false);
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
            Some(MpgAxis::Off) => None,
            Some(a) => Some(a.as_str()),
            None => None,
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
        // Hardcoded literal ensures only the non-emission aiming pointer can ever be toggled.
        self.api.set_output("red_light", on)
    }

    fn home_xy(&self) {
        self.api.home("XY");
    }
}

/// Pure, deterministic industrial MPG pendant safety state machine.
pub struct MpgSafetyEngine {
    config: GamepadMpgConfig,
    active_axis: MpgAxis,
    jog_mode: MpgJogMode,
    step_index: usize,
    active_jogs: BTreeMap<MpgAxis, ActiveJogState>,
    neutral_latch: Option<NeutralLatchReason>,
    estop_latched: bool,
    watchdog_tripped: bool,
    was_enabled: bool,
    was_connected: bool,
    was_machine_locked: bool,
    prev_deadman: bool,
    prev_buttons: ButtonMask,
    prev_dpad: (i8, i8),
    prev_estop_held: bool,
    last_report_seq: Option<u64>,
    last_fresh_report_ms: u64,
    last_keepalive_ms: u64,
    home_hold_since_ms: Option<u64>,
    home_fired_this_hold: bool,
    home_chord_progress: f32,
    curved_output: f32,
    last_interlock: MpgInterlockState,
}

impl MpgSafetyEngine {
    pub fn new(config: GamepadMpgConfig) -> Self {
        let cfg = config.validate_and_clamp();
        let step_index = cfg.default_step_index;
        let initial_interlock = if cfg.enabled {
            MpgInterlockState::NoController
        } else {
            MpgInterlockState::Disabled
        };
        let was_enabled = cfg.enabled;
        Self {
            config: cfg,
            active_axis: MpgAxis::Off,
            jog_mode: MpgJogMode::Continuous,
            step_index,
            active_jogs: BTreeMap::new(),
            neutral_latch: None,
            estop_latched: false,
            watchdog_tripped: false,
            was_enabled,
            was_connected: false,
            was_machine_locked: false,
            prev_deadman: false,
            prev_buttons: ButtonMask::EMPTY,
            prev_dpad: (0, 0),
            prev_estop_held: false,
            last_report_seq: None,
            last_fresh_report_ms: 0,
            last_keepalive_ms: 0,
            home_hold_since_ms: None,
            home_fired_this_hold: false,
            home_chord_progress: 0.0,
            curved_output: 0.0,
            last_interlock: initial_interlock,
        }
    }

    pub fn config(&self) -> &GamepadMpgConfig {
        &self.config
    }

    pub fn set_config(&mut self, config: GamepadMpgConfig) -> Vec<MpgCommand> {
        let was_enabled = self.config.enabled;
        let clamped = config.validate_and_clamp();
        self.config = clamped;
        if self.step_index >= self.config.step_increments_mm.len() {
            self.step_index = 0;
        }
        let mut cmds = Vec::new();
        if was_enabled && !self.config.enabled {
            self.stop_all_jogs(&mut cmds);
            self.reset_home_chord();
            self.was_enabled = false;
            self.last_interlock = MpgInterlockState::Disabled;
        }
        cmds
    }

    pub fn active_axis(&self) -> MpgAxis {
        self.active_axis
    }

    pub fn jog_mode(&self) -> MpgJogMode {
        self.jog_mode
    }

    pub fn current_step_mm(&self) -> f64 {
        self.config
            .step_increments_mm
            .get(self.step_index)
            .copied()
            .unwrap_or(1.0)
    }

    pub fn is_jogging(&self) -> bool {
        !self.active_jogs.is_empty()
    }

    pub fn interlock(&self) -> MpgInterlockState {
        self.last_interlock
    }

    /// UI-initiated axis change; stops any active jog and latches neutral-return if currently deflected.
    pub fn select_axis_from_ui(
        &mut self,
        axis: MpgAxis,
        last_state: Option<&RawGamepadState>,
    ) -> Vec<MpgCommand> {
        let mut cmds = Vec::new();
        if axis == MpgAxis::Off {
            self.stop_all_jogs(&mut cmds);
            self.active_axis = MpgAxis::Off;
            return cmds;
        }
        let neutral = last_state
            .map(|s| s.is_motion_neutral(self.config.release_deadzone))
            .unwrap_or(true);
        if !neutral {
            self.stop_all_jogs(&mut cmds);
            self.neutral_latch = Some(NeutralLatchReason::AxisChangedWhileDeflected);
            return cmds;
        }
        if axis != self.active_axis {
            self.stop_all_jogs(&mut cmds);
            self.active_axis = axis;
        }
        cmds
    }

    /// UI-initiated mode change; stops any active jog and latches neutral-return if deflected.
    pub fn set_mode_from_ui(
        &mut self,
        mode: MpgJogMode,
        last_state: Option<&RawGamepadState>,
    ) -> Vec<MpgCommand> {
        let mut cmds = Vec::new();
        if mode != self.jog_mode {
            self.stop_all_jogs(&mut cmds);
            self.jog_mode = mode;
            let neutral = last_state
                .map(|s| s.is_motion_neutral(self.config.release_deadzone))
                .unwrap_or(true);
            if !neutral {
                self.neutral_latch = Some(NeutralLatchReason::ModeChangedWhileDeflected);
            }
        }
        cmds
    }

    /// UI-initiated step increment selection.
    pub fn set_step_mm_from_ui(&mut self, step_mm: f64) {
        if !step_mm.is_finite() || step_mm <= 0.0 {
            return;
        }
        if let Some((idx, _)) = self
            .config
            .step_increments_mm
            .iter()
            .enumerate()
            .find(|(_, v)| (**v - step_mm).abs() < 1e-6)
        {
            self.step_index = idx;
        } else {
            // Find closest configured increment deterministically.
            if let Some((idx, _)) = self
                .config
                .step_increments_mm
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| (**a - step_mm).abs().total_cmp(&(**b - step_mm).abs()))
            {
                self.step_index = idx;
            }
        }
    }

    /// UI-initiated unconditional emergency stop.
    pub fn trigger_estop_from_ui(&mut self, reason: &str) -> Vec<MpgCommand> {
        let mut cmds = Vec::new();
        self.stop_all_jogs(&mut cmds);
        self.active_axis = MpgAxis::Off;
        self.estop_latched = true;
        self.reset_home_chord();
        cmds.push(MpgCommand::EmergencyStop {
            reason: reason.to_string(),
        });
        self.last_interlock = MpgInterlockState::EStopLatched;
        cmds
    }

    /// Reset all active jogs cleanly (e.g., on shutdown).
    pub fn force_stop_all(&mut self) -> Vec<MpgCommand> {
        let mut cmds = Vec::new();
        self.stop_all_jogs(&mut cmds);
        self.reset_home_chord();
        self.curved_output = 0.0;
        cmds
    }

    /// Execute one deterministic safety-engine tick.
    pub fn tick(
        &mut self,
        poll: &BackendPoll,
        machine: &GamepadMachineSnapshot,
        now_ms: u64,
    ) -> MpgStepOutput {
        let mut commands = Vec::new();
        let mut rumble: Option<RumblePulse> = None;

        // Disabled state stops motion immediately and suppresses controller input.
        if !self.config.enabled {
            self.stop_all_jogs(&mut commands);
            self.reset_home_chord();
            self.curved_output = 0.0;
            self.was_enabled = false;
            self.prev_deadman = false;
            self.prev_buttons = ButtonMask::EMPTY;
            self.prev_dpad = (0, 0);
            self.prev_estop_held = false;
            self.last_interlock = MpgInterlockState::Disabled;
            return self.make_output(commands, None, false, false);
        }

        let just_enabled = !self.was_enabled;
        self.was_enabled = true;

        // Rule 4a: Controller disconnected / absent.
        let Some(raw_uncleaned) = poll.state else {
            if !self.active_jogs.is_empty() || poll.disconnected_event {
                self.stop_all_jogs_force(&mut commands, poll.disconnected_event);
            }
            self.active_axis = MpgAxis::Off;
            self.last_report_seq = None;
            self.watchdog_tripped = false;
            self.neutral_latch = None;
            self.was_connected = false;
            self.prev_deadman = false;
            self.prev_buttons = ButtonMask::EMPTY;
            self.prev_dpad = (0, 0);
            self.prev_estop_held = false;
            self.curved_output = 0.0;
            self.reset_home_chord();
            self.last_interlock = MpgInterlockState::NoController;
            return self.make_output(commands, None, false, false);
        };
        if !poll.connected {
            if !self.active_jogs.is_empty() || poll.disconnected_event {
                self.stop_all_jogs_force(&mut commands, poll.disconnected_event);
            }
            self.active_axis = MpgAxis::Off;
            self.last_report_seq = None;
            self.watchdog_tripped = false;
            self.neutral_latch = None;
            self.was_connected = false;
            self.prev_deadman = false;
            self.prev_buttons = ButtonMask::EMPTY;
            self.prev_dpad = (0, 0);
            self.prev_estop_held = false;
            self.curved_output = 0.0;
            self.reset_home_chord();
            self.last_interlock = MpgInterlockState::NoController;
            return self.make_output(commands, None, false, false);
        }

        let raw = raw_uncleaned.sanitized();
        let mapping = self.config.mapping.clone();
        let neutral = raw_uncleaned.is_motion_neutral(self.config.release_deadzone);
        let deadman_held = raw.is_button_active(mapping.deadman);
        let fast_enable_held = raw.is_button_active(mapping.fast_enable);
        let estop_held = raw.is_button_active(mapping.estop_primary)
            || raw.is_button_active(mapping.estop_secondary);
        let shift_held = raw.is_button_active(mapping.axis_shift);
        let home_mod_held = raw.is_button_active(mapping.home_modifier);
        let start_held = raw.is_button_active(mapping.red_light_toggle);

        // Compute rising edges BEFORE updating previous snapshots.
        let estop_edge = estop_held && !self.prev_estop_held;
        let deadman_edge = deadman_held && !self.prev_deadman;
        let select_x_edge = self.rising_btn(&raw, mapping.select_x);
        let select_y_edge = self.rising_btn(&raw, mapping.select_y);
        let axis_off_edge = self.rising_btn(&raw, mapping.axis_off);
        let cycle_step_edge = self.rising_btn(&raw, mapping.cycle_step);
        let toggle_mode_edge = self.rising_btn(&raw, mapping.toggle_mode);
        let red_light_edge = self.rising_btn(&raw, mapping.red_light_toggle);

        let cur_dpad = raw.effective_dpad();
        let dpad_left_edge = cur_dpad.0 < 0 && self.prev_dpad.0 >= 0;
        let dpad_right_edge = cur_dpad.0 > 0 && self.prev_dpad.0 <= 0;
        let dpad_down_edge = cur_dpad.1 < 0 && self.prev_dpad.1 >= 0;
        let dpad_up_edge = cur_dpad.1 > 0 && self.prev_dpad.1 <= 0;

        // Track report freshness for watchdog.
        let first_report = self.last_report_seq.is_none();
        let seq_changed = self.last_report_seq != Some(raw.report_seq);
        if first_report || seq_changed {
            self.last_report_seq = Some(raw.report_seq);
            self.last_fresh_report_ms = now_ms;
        }
        let report_age_ms = now_ms.saturating_sub(self.last_fresh_report_ms);
        let stale = report_age_ms > self.config.watchdog_timeout_ms;

        // Rule 2b: Hot-plug connect or active device switch while deflected.
        if first_report || !self.was_connected || poll.device_changed {
            if poll.device_changed && self.was_connected {
                self.stop_all_jogs(&mut commands);
                self.active_axis = MpgAxis::Off;
                if !neutral {
                    self.neutral_latch = Some(NeutralLatchReason::DeviceSwitchedWhileDeflected);
                }
            } else if !neutral {
                self.neutral_latch = Some(NeutralLatchReason::ControllerConnectedWhileDeflected);
            }
        }
        self.was_connected = true;

        // Rule 2d: Plugin transitioned disabled -> enabled while deflected.
        if just_enabled && !neutral {
            self.neutral_latch = Some(NeutralLatchReason::PluginEnabledWhileDeflected);
        }

        // Update previous button/dpad state for next tick's edge detection.
        self.prev_buttons = Self::effective_button_mask(&raw);
        self.prev_dpad = cur_dpad;
        self.prev_deadman = deadman_held;
        self.prev_estop_held = estop_held;

        // Rule 3: Unconditional Instant Emergency Stop — highest priority in EVERY state.
        if estop_edge {
            self.stop_all_jogs(&mut commands);
            self.active_axis = MpgAxis::Off;
            self.estop_latched = true;
            self.reset_home_chord();
            self.curved_output = 0.0;
            commands.push(MpgCommand::EmergencyStop {
                reason: "gamepad MPG E-Stop".to_string(),
            });
            rumble = self.maybe_rumble(1.0, 0.8, 220);
            self.last_interlock = MpgInterlockState::EStopLatched;
            return self.make_output(commands, rumble, deadman_held, fast_enable_held);
        }

        // Rule 4b: Stale-report watchdog auto-halt.
        if stale {
            self.stop_all_jogs(&mut commands);
            self.active_axis = MpgAxis::Off;
            self.watchdog_tripped = true;
            self.reset_home_chord();
            self.curved_output = 0.0;
            self.last_interlock = MpgInterlockState::WatchdogTripped {
                age_ms: report_age_ms,
            };
            return self.make_output(commands, None, deadman_held, fast_enable_held);
        }

        if self.watchdog_tripped {
            self.watchdog_tripped = false;
            if !neutral {
                self.neutral_latch = Some(NeutralLatchReason::RecoveredFromLockoutWhileDeflected);
            }
        }

        // E-Stop latch persists until E-Stop, Deadman, and all motion inputs are released.
        if self.estop_latched {
            self.stop_all_jogs(&mut commands);
            self.reset_home_chord();
            self.curved_output = 0.0;
            if !estop_held && !deadman_held && neutral {
                self.estop_latched = false;
            } else {
                self.last_interlock = MpgInterlockState::EStopLatched;
                return self.make_output(commands, None, deadman_held, fast_enable_held);
            }
        }

        // Rule 7: Machine state & job lockouts.
        if !machine.connected {
            self.stop_all_jogs(&mut commands);
            self.reset_home_chord();
            self.curved_output = 0.0;
            self.was_machine_locked = true;
            self.last_interlock = MpgInterlockState::MachineOffline;
            return self.make_output(commands, None, deadman_held, fast_enable_held);
        }
        if machine.faulted {
            self.stop_all_jogs(&mut commands);
            self.reset_home_chord();
            self.curved_output = 0.0;
            self.was_machine_locked = true;
            self.last_interlock = MpgInterlockState::MachineFaulted;
            return self.make_output(commands, None, deadman_held, fast_enable_held);
        }
        if machine.job_busy {
            self.stop_all_jogs(&mut commands);
            self.reset_home_chord();
            self.curved_output = 0.0;
            self.was_machine_locked = true;
            if red_light_edge {
                commands.push(MpgCommand::PauseJob);
                rumble = self.maybe_rumble(0.4, 0.2, 80);
            }
            self.last_interlock = MpgInterlockState::JobBusyLockout;
            return self.make_output(commands, rumble, deadman_held, fast_enable_held);
        }

        // Rule 2e: Machine recovered from offline/fault/job_busy while deflected.
        if self.was_machine_locked {
            self.was_machine_locked = false;
            if !neutral {
                self.neutral_latch = Some(NeutralLatchReason::RecoveredFromLockoutWhileDeflected);
            }
        }

        // Rule 2a: Deadman engaged while motion input already deflected (preserve earlier root-cause latch).
        if deadman_edge && !neutral {
            self.stop_all_jogs(&mut commands);
            if self.neutral_latch.is_none() {
                self.neutral_latch = Some(NeutralLatchReason::DeadmanEngagedWhileDeflected);
            }
        }

        // Button actions (axis selector, step size, mode toggle).
        if axis_off_edge {
            self.stop_all_jogs(&mut commands);
            self.active_axis = MpgAxis::Off;
            rumble = self.maybe_rumble(0.25, 0.2, 60);
        }

        if select_x_edge || select_y_edge {
            let target = if select_y_edge {
                if shift_held { MpgAxis::Z } else { MpgAxis::Y }
            } else if shift_held {
                MpgAxis::W
            } else {
                MpgAxis::X
            };
            if target == self.active_axis && mapping.toggle_axis_off_on_repress {
                self.stop_all_jogs(&mut commands);
                self.active_axis = MpgAxis::Off;
                rumble = self.maybe_rumble(0.25, 0.15, 60);
            } else if target != self.active_axis {
                if !neutral {
                    // Guard: never switch active axis (especially Z/W) while deflected.
                    self.stop_all_jogs(&mut commands);
                    self.neutral_latch = Some(NeutralLatchReason::AxisChangedWhileDeflected);
                } else {
                    self.stop_all_jogs(&mut commands);
                    self.active_axis = target;
                    rumble = if target.is_guarded_vertical() {
                        self.maybe_rumble(0.6, 0.4, 110)
                    } else {
                        self.maybe_rumble(0.3, 0.2, 65)
                    };
                }
            }
        }

        if cycle_step_edge {
            let len = self.config.step_increments_mm.len().max(1);
            self.step_index = (self.step_index + 1) % len;
            rumble = self.maybe_rumble(0.2, 0.35, 55);
        }

        if toggle_mode_edge {
            self.stop_all_jogs(&mut commands);
            self.jog_mode = self.jog_mode.toggled();
            if !neutral {
                self.neutral_latch = Some(NeutralLatchReason::ModeChangedWhileDeflected);
            }
            rumble = self.maybe_rumble(0.3, 0.3, 75);
        }

        // Hold-to-confirm Home XY chord (`Deadman + LT + Start` held while neutral).
        if deadman_held && home_mod_held && start_held && neutral {
            let start_ms = *self.home_hold_since_ms.get_or_insert(now_ms);
            let elapsed = now_ms.saturating_sub(start_ms);
            let target_ms = self.config.home_hold_confirm_ms.max(1);
            self.home_chord_progress = (elapsed as f32 / target_ms as f32).clamp(0.0, 1.0);
            if elapsed >= target_ms && !self.home_fired_this_hold {
                self.stop_all_jogs(&mut commands);
                commands.push(MpgCommand::HomeXY);
                self.home_fired_this_hold = true;
                rumble = self.maybe_rumble(0.8, 0.6, 150);
            }
        } else {
            self.reset_home_chord();
        }

        // Red-light aiming pointer toggle (`Idle + Deadman + !LT + Start + neutral`).
        if red_light_edge && deadman_held && !home_mod_held && neutral {
            commands.push(MpgCommand::SetRedLight {
                on: !machine.red_light_on,
            });
            rumble = self.maybe_rumble(0.2, 0.2, 50);
        }

        // Rule 2: Active neutral-return latch blocks all motion until 1 neutral tick completes.
        if let Some(reason) = self.neutral_latch {
            self.stop_all_jogs(&mut commands);
            self.curved_output = 0.0;
            if neutral {
                self.neutral_latch = None;
            }
            self.last_interlock = MpgInterlockState::NeutralReturnRequired(reason);
            return self.make_output(commands, rumble, deadman_held, fast_enable_held);
        }

        // Rule 1: Deadman Hold-to-Move required for ALL motion.
        if !deadman_held {
            self.stop_all_jogs(&mut commands);
            self.curved_output = 0.0;
            self.last_interlock = if self.active_axis == MpgAxis::Off {
                MpgInterlockState::AxisOff
            } else {
                MpgInterlockState::DeadmanReleased
            };
            return self.make_output(commands, rumble, false, fast_enable_held);
        }

        // Rule 5: Startup `AxisOff` lockout.
        if self.active_axis == MpgAxis::Off {
            self.stop_all_jogs(&mut commands);
            self.curved_output = 0.0;
            self.last_interlock = MpgInterlockState::AxisOff;
            return self.make_output(commands, rumble, deadman_held, fast_enable_held);
        }

        // Suppress jogging while the operator is holding the homing chord.
        if home_mod_held && start_held {
            self.stop_all_jogs(&mut commands);
            self.curved_output = 0.0;
            self.last_interlock = MpgInterlockState::Ready {
                axis: self.active_axis,
                mode: self.jog_mode,
            };
            return self.make_output(commands, rumble, deadman_held, fast_enable_held);
        }

        // Rule 6a: Rising-edge D-Pad discrete steps when left stick is neutral.
        let stick_neutral = raw.left_x.abs() <= self.config.release_deadzone
            && raw.left_y.abs() <= self.config.release_deadzone;
        let dpad_edge_x = if dpad_right_edge {
            1
        } else if dpad_left_edge {
            -1
        } else {
            0
        };
        let dpad_edge_y = if dpad_up_edge {
            1
        } else if dpad_down_edge {
            -1
        } else {
            0
        };

        if stick_neutral && (dpad_edge_x != 0 || dpad_edge_y != 0) {
            self.stop_all_jogs(&mut commands);
            self.curved_output = 0.0;
            let step_fast = deadman_held && fast_enable_held;
            let step_mm = self.current_step_mm();
            let step_cmd = match (self.config.axis_policy, self.active_axis) {
                (JogAxisPolicy::DualAxisXY, MpgAxis::X | MpgAxis::Y) => {
                    if dpad_edge_x != 0 && dpad_edge_y == 0 {
                        let dir = if self.config.invert_x {
                            -dpad_edge_x
                        } else {
                            dpad_edge_x
                        };
                        Some((MpgAxis::X, dir))
                    } else if dpad_edge_y != 0 && dpad_edge_x == 0 {
                        let dir = if self.config.invert_y {
                            -dpad_edge_y
                        } else {
                            dpad_edge_y
                        };
                        Some((MpgAxis::Y, dir))
                    } else {
                        None
                    }
                }
                (_, MpgAxis::X) if dpad_edge_x != 0 && dpad_edge_y == 0 => {
                    let dir = if self.config.invert_x {
                        -dpad_edge_x
                    } else {
                        dpad_edge_x
                    };
                    Some((MpgAxis::X, dir))
                }
                (_, axis @ (MpgAxis::Y | MpgAxis::Z | MpgAxis::W))
                    if dpad_edge_y != 0 && dpad_edge_x == 0 =>
                {
                    let dir = if axis_inverted(axis, &self.config) {
                        -dpad_edge_y
                    } else {
                        dpad_edge_y
                    };
                    Some((axis, dir))
                }
                _ => None,
            };
            if let Some((axis, direction)) = step_cmd {
                commands.push(MpgCommand::JogStep {
                    axis,
                    direction,
                    step_mm,
                    fast: step_fast,
                });
                if rumble.is_none() {
                    rumble = self.maybe_rumble(0.18, 0.25, 50);
                }
            }
            self.last_interlock = MpgInterlockState::Ready {
                axis: self.active_axis,
                mode: self.jog_mode,
            };
            return self.make_output(commands, rumble, deadman_held, fast_enable_held);
        }

        // Rule 6b: Continuous analog stick jogging (only in `MpgJogMode::Continuous`).
        if self.jog_mode == MpgJogMode::Step {
            self.stop_all_jogs(&mut commands);
            self.curved_output = 0.0;
            self.last_interlock = MpgInterlockState::Ready {
                axis: self.active_axis,
                mode: self.jog_mode,
            };
            return self.make_output(commands, rumble, deadman_held, fast_enable_held);
        }

        let mut desired: Vec<(MpgAxis, i32, bool, f32)> = Vec::new();
        let display_curved = match (self.config.axis_policy, self.active_axis) {
            (JogAxisPolicy::DualAxisXY, MpgAxis::X | MpgAxis::Y) => {
                let rx = resolve_analog_axis(
                    raw.left_x,
                    0.0,
                    self.config.invert_x,
                    self.active_jogs.contains_key(&MpgAxis::X),
                    &self.config,
                );
                let ry = resolve_analog_axis(
                    raw.left_y,
                    0.0,
                    self.config.invert_y,
                    self.active_jogs.contains_key(&MpgAxis::Y),
                    &self.config,
                );
                if rx.direction != 0 {
                    let fast = deadman_held
                        && fast_enable_held
                        && rx.curved.abs() >= self.config.fast_jog_threshold;
                    desired.push((MpgAxis::X, rx.direction, fast, rx.curved));
                }
                if ry.direction != 0 {
                    let fast = deadman_held
                        && fast_enable_held
                        && ry.curved.abs() >= self.config.fast_jog_threshold;
                    desired.push((MpgAxis::Y, ry.direction, fast, ry.curved));
                }
                if rx.curved.abs() >= ry.curved.abs() {
                    rx.curved
                } else {
                    ry.curved
                }
            }
            (_, axis) => {
                let (primary, ortho) = match axis {
                    MpgAxis::X => (raw.left_x, raw.left_y),
                    MpgAxis::Y | MpgAxis::Z | MpgAxis::W => (raw.left_y, raw.left_x),
                    MpgAxis::Off => (0.0, 0.0),
                };
                let res = resolve_analog_axis(
                    primary,
                    ortho,
                    axis_inverted(axis, &self.config),
                    self.active_jogs.contains_key(&axis),
                    &self.config,
                );
                if res.direction != 0 {
                    let fast = deadman_held
                        && fast_enable_held
                        && res.curved.abs() >= self.config.fast_jog_threshold;
                    desired.push((axis, res.direction, fast, res.curved));
                }
                res.curved
            }
        };
        self.curved_output = display_curved;

        // Reconcile active jogs with desired state (stops before reversals!).
        let was_empty = self.active_jogs.is_empty();
        let to_stop: Vec<MpgAxis> = self
            .active_jogs
            .keys()
            .copied()
            .filter(|ax| !desired.iter().any(|(d_ax, _, _, _)| d_ax == ax))
            .collect();
        for ax in to_stop {
            self.active_jogs.remove(&ax);
            commands.push(MpgCommand::JogStop { axis: Some(ax) });
        }

        let mut started_any = false;
        for (ax, dir, fast, mag) in desired {
            match self.active_jogs.get(&ax).copied() {
                Some(prev) if prev.direction != dir => {
                    // Always stop before reversing direction.
                    commands.push(MpgCommand::JogStop { axis: Some(ax) });
                    commands.push(MpgCommand::JogStart {
                        axis: ax,
                        direction: dir,
                        fast,
                    });
                    self.active_jogs.insert(
                        ax,
                        ActiveJogState {
                            axis: ax,
                            direction: dir,
                            fast,
                            magnitude: mag.abs(),
                        },
                    );
                    started_any = true;
                }
                Some(prev) if prev.fast != fast => {
                    commands.push(MpgCommand::JogStart {
                        axis: ax,
                        direction: dir,
                        fast,
                    });
                    self.active_jogs.insert(
                        ax,
                        ActiveJogState {
                            axis: ax,
                            direction: dir,
                            fast,
                            magnitude: mag.abs(),
                        },
                    );
                    started_any = true;
                }
                Some(_) => {
                    if let Some(entry) = self.active_jogs.get_mut(&ax) {
                        entry.magnitude = mag.abs();
                    }
                }
                None => {
                    commands.push(MpgCommand::JogStart {
                        axis: ax,
                        direction: dir,
                        fast,
                    });
                    self.active_jogs.insert(
                        ax,
                        ActiveJogState {
                            axis: ax,
                            direction: dir,
                            fast,
                            magnitude: mag.abs(),
                        },
                    );
                    started_any = true;
                }
            }
        }

        if started_any && was_empty {
            self.last_keepalive_ms = now_ms;
        } else if !self.active_jogs.is_empty()
            && !started_any
            && now_ms.saturating_sub(self.last_keepalive_ms) >= self.config.keepalive_interval_ms
        {
            commands.push(MpgCommand::JogKeepalive);
            self.last_keepalive_ms = now_ms;
        }

        self.last_interlock = if let Some(first) = self.active_jogs.values().next().copied() {
            MpgInterlockState::Jogging {
                axis: first.axis,
                direction: first.direction,
                fast: self.active_jogs.values().any(|j| j.fast),
            }
        } else {
            MpgInterlockState::Ready {
                axis: self.active_axis,
                mode: self.jog_mode,
            }
        };

        self.make_output(commands, rumble, deadman_held, fast_enable_held)
    }

    fn rising_btn(&self, raw: &RawGamepadState, btn: GamepadButton) -> bool {
        raw.is_button_active(btn) && !self.prev_buttons.contains(btn)
    }

    fn effective_button_mask(raw: &RawGamepadState) -> ButtonMask {
        let mut mask = raw.pressed;
        if raw.left_trigger >= 0.5 {
            mask.insert(GamepadButton::LeftTrigger2);
        }
        if raw.right_trigger >= 0.5 {
            mask.insert(GamepadButton::RightTrigger2);
        }
        if raw.dpad_x < 0 {
            mask.insert(GamepadButton::DPadLeft);
        } else if raw.dpad_x > 0 {
            mask.insert(GamepadButton::DPadRight);
        }
        if raw.dpad_y > 0 {
            mask.insert(GamepadButton::DPadUp);
        } else if raw.dpad_y < 0 {
            mask.insert(GamepadButton::DPadDown);
        }
        mask
    }

    fn stop_all_jogs(&mut self, cmds: &mut Vec<MpgCommand>) {
        if !self.active_jogs.is_empty() {
            self.active_jogs.clear();
            cmds.push(MpgCommand::JogStop { axis: None });
        }
    }

    fn stop_all_jogs_force(&mut self, cmds: &mut Vec<MpgCommand>, force_disconnect_stop: bool) {
        let had_active = !self.active_jogs.is_empty();
        self.active_jogs.clear();
        if had_active || force_disconnect_stop {
            cmds.push(MpgCommand::JogStop { axis: None });
        }
    }

    fn reset_home_chord(&mut self) {
        self.home_hold_since_ms = None;
        self.home_fired_this_hold = false;
        self.home_chord_progress = 0.0;
    }

    fn maybe_rumble(&self, strong: f32, weak: f32, duration_ms: u32) -> Option<RumblePulse> {
        self.config.rumble_feedback.then_some(RumblePulse {
            strong,
            weak,
            duration_ms,
        })
    }

    fn make_output(
        &self,
        commands: Vec<MpgCommand>,
        rumble: Option<RumblePulse>,
        deadman_held: bool,
        fast_enable_held: bool,
    ) -> MpgStepOutput {
        let active_jogs: Vec<ActiveJogState> = self.active_jogs.values().copied().collect();
        let active_jog = active_jogs.first().copied();
        MpgStepOutput {
            commands,
            rumble,
            interlock: self.last_interlock,
            active_axis: self.active_axis,
            jog_mode: self.jog_mode,
            step_mm: self.current_step_mm(),
            active_jog,
            active_jogs,
            deadman_held,
            fast_enable_held,
            curved_output: self.curved_output,
            home_chord_progress: self.home_chord_progress,
        }
    }
}
