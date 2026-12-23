//! Configuration types, presets, and validation for the Gamepad MPG Pendant plugin.

use serde::{Deserialize, Serialize};

/// Canonical hardware-agnostic gamepad button identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum GamepadButton {
    South,
    East,
    West,
    North,
    LeftBumper,
    RightBumper,
    LeftTrigger2,
    RightTrigger2,
    Select,
    Start,
    Mode,
    LeftThumb,
    RightThumb,
    DPadUp,
    DPadDown,
    DPadLeft,
    DPadRight,
}

impl GamepadButton {
    /// All canonical buttons in fixed bit-index order (`0..17`).
    pub const ALL: [GamepadButton; 17] = [
        Self::South,
        Self::East,
        Self::West,
        Self::North,
        Self::LeftBumper,
        Self::RightBumper,
        Self::LeftTrigger2,
        Self::RightTrigger2,
        Self::Select,
        Self::Start,
        Self::Mode,
        Self::LeftThumb,
        Self::RightThumb,
        Self::DPadUp,
        Self::DPadDown,
        Self::DPadLeft,
        Self::DPadRight,
    ];

    /// Bit index (`0..17`) inside [`ButtonMask`].
    #[inline]
    pub const fn bit_index(self) -> u32 {
        match self {
            Self::South => 0,
            Self::East => 1,
            Self::West => 2,
            Self::North => 3,
            Self::LeftBumper => 4,
            Self::RightBumper => 5,
            Self::LeftTrigger2 => 6,
            Self::RightTrigger2 => 7,
            Self::Select => 8,
            Self::Start => 9,
            Self::Mode => 10,
            Self::LeftThumb => 11,
            Self::RightThumb => 12,
            Self::DPadUp => 13,
            Self::DPadDown => 14,
            Self::DPadLeft => 15,
            Self::DPadRight => 16,
        }
    }

    #[inline]
    pub const fn mask_bit(self) -> u32 {
        1u32 << self.bit_index()
    }

    #[inline]
    pub const fn is_dpad(self) -> bool {
        matches!(
            self,
            Self::DPadUp | Self::DPadDown | Self::DPadLeft | Self::DPadRight
        )
    }

    /// Preset-specific human-readable label for UI display.
    pub const fn label(self, preset: ControllerPreset) -> &'static str {
        crate::mapping::button_label(self, preset)
    }
}

/// Zero-allocation bitmask storing pressed [`GamepadButton`] flags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ButtonMask(pub u32);

impl ButtonMask {
    pub const EMPTY: Self = Self(0);
    const DPAD_BITS: u32 = GamepadButton::DPadUp.mask_bit()
        | GamepadButton::DPadDown.mask_bit()
        | GamepadButton::DPadLeft.mask_bit()
        | GamepadButton::DPadRight.mask_bit();

    #[inline]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    #[inline]
    pub const fn bits(self) -> u32 {
        self.0
    }

    #[inline]
    pub const fn contains(self, btn: GamepadButton) -> bool {
        (self.0 & btn.mask_bit()) != 0
    }

    #[inline]
    pub const fn with(self, btn: GamepadButton) -> Self {
        Self(self.0 | btn.mask_bit())
    }

    #[inline]
    pub fn insert(&mut self, btn: GamepadButton) {
        self.0 |= btn.mask_bit();
    }

    #[inline]
    pub fn remove(&mut self, btn: GamepadButton) {
        self.0 &= !btn.mask_bit();
    }

    #[inline]
    pub fn set(&mut self, btn: GamepadButton, pressed: bool) {
        if pressed {
            self.insert(btn);
        } else {
            self.remove(btn);
        }
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn has_any_dpad(self) -> bool {
        (self.0 & Self::DPAD_BITS) != 0
    }

    pub fn iter(self) -> impl Iterator<Item = GamepadButton> {
        GamepadButton::ALL
            .into_iter()
            .filter(move |&b| self.contains(b))
    }

    pub fn to_vec(self) -> Vec<GamepadButton> {
        self.iter().collect()
    }
}

/// Controller button-naming preset shown in the `rslaser-ui` HUD and settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ControllerPreset {
    #[default]
    XboxXInput,
    DualSensePlayStation,
    DirectInputGeneric,
}

impl ControllerPreset {
    pub const ALL: [Self; 3] = [
        Self::XboxXInput,
        Self::DualSensePlayStation,
        Self::DirectInputGeneric,
    ];

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::XboxXInput => "Xbox / XInput",
            Self::DualSensePlayStation => "PlayStation / DualSense",
            Self::DirectInputGeneric => "DirectInput / Generic",
        }
    }
}

/// Selection policy for native OS gamepad drivers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DriverPreference {
    /// Prefer `gilrs` (WGI/XInput/evdev/IOKit) and fall back to WinMM/DirectInput on Windows.
    #[default]
    Auto,
    /// Prefer `gilrs` native OS backend only.
    GilrsPreferred,
    /// Use Windows WinMM/DirectInput (`joyGetPosEx`) backend directly.
    WinMmDirectInputOnly,
}

impl DriverPreference {
    pub const ALL: [Self; 3] = [Self::Auto, Self::GilrsPreferred, Self::WinMmDirectInputOnly];

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Auto => "Auto (Native + DirectInput Fallback)",
            Self::GilrsPreferred => "Native OS (WGI / XInput / evdev / IOKit)",
            Self::WinMmDirectInputOnly => "Windows DirectInput / WinMM",
        }
    }
}

/// MPG axis-lockout policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum JogAxisPolicy {
    /// Industrial MPG rotary axis selector: only the single selected axis (`X`, `Y`, `Z`, `W`) may move.
    #[default]
    SingleAxisMpg,
    /// Allow simultaneous XY analog jogging when `X` or `Y` is selected; `Z` and `W` remain strictly single-axis isolated.
    DualAxisXY,
}

impl JogAxisPolicy {
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::SingleAxisMpg => "Single-Axis MPG Lockout",
            Self::DualAxisXY => "Dual-Axis XY (Z/W Locked)",
        }
    }
}

/// Customizable mapping of industrial MPG functions to canonical gamepad buttons.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ButtonMapping {
    /// Hold-to-move deadman enable switch (`LB` / `L1`).
    pub deadman: GamepadButton,
    /// Secondary fast-jog enable held together with `deadman` (`RB` / `R1`).
    pub fast_enable: GamepadButton,
    /// Primary unconditional emergency stop (`B` / `Circle`).
    pub estop_primary: GamepadButton,
    /// Secondary unconditional emergency stop (`Back` / `Select` / `Create`).
    pub estop_secondary: GamepadButton,
    /// Select `X` axis (or `W` when combined with `axis_shift`).
    pub select_x: GamepadButton,
    /// Select `Y` axis (or `Z` when combined with `axis_shift`).
    pub select_y: GamepadButton,
    /// Guard shift modifier for `Z` (`shift + select_y`) and `W` (`shift + select_x`).
    pub axis_shift: GamepadButton,
    /// Explicitly return active axis selector to `Off`.
    pub axis_off: GamepadButton,
    /// Cycle discrete step increment (`0.05 .. 10.0 mm`).
    pub cycle_step: GamepadButton,
    /// Toggle `Step` vs `Continuous` jog mode.
    pub toggle_mode: GamepadButton,
    /// Toggle red-light aiming pointer while idle + deadman + neutral (or Pause while `job_busy`).
    pub red_light_toggle: GamepadButton,
    /// Modifier held together with `deadman + red_light_toggle` for hold-to-confirm Home XY.
    pub home_modifier: GamepadButton,
    /// Pressing the already-selected axis button toggles it back to `Off`.
    pub toggle_axis_off_on_repress: bool,
}

impl Default for ButtonMapping {
    fn default() -> Self {
        Self {
            deadman: GamepadButton::LeftBumper,
            fast_enable: GamepadButton::RightBumper,
            estop_primary: GamepadButton::East,
            estop_secondary: GamepadButton::Select,
            select_x: GamepadButton::West,
            select_y: GamepadButton::North,
            axis_shift: GamepadButton::RightTrigger2,
            axis_off: GamepadButton::RightThumb,
            cycle_step: GamepadButton::South,
            toggle_mode: GamepadButton::LeftThumb,
            red_light_toggle: GamepadButton::Start,
            home_modifier: GamepadButton::LeftTrigger2,
            toggle_axis_off_on_repress: true,
        }
    }
}

/// Complete serializable configuration for the Gamepad MPG Pendant plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GamepadMpgConfig {
    pub enabled: bool,
    pub preset: ControllerPreset,
    pub driver_preference: DriverPreference,
    pub axis_policy: JogAxisPolicy,
    pub inner_deadzone: f32,
    pub release_deadzone: f32,
    pub outer_saturation: f32,
    pub expo: f32,
    pub cross_axis_lockout: f32,
    pub fast_jog_threshold: f32,
    pub watchdog_timeout_ms: u64,
    pub keepalive_interval_ms: u64,
    pub home_hold_confirm_ms: u64,
    pub step_increments_mm: Vec<f64>,
    pub default_step_index: usize,
    pub invert_x: bool,
    pub invert_y: bool,
    pub invert_z: bool,
    pub invert_w: bool,
    pub rumble_feedback: bool,
    pub mapping: ButtonMapping,
}

impl Default for GamepadMpgConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            preset: ControllerPreset::XboxXInput,
            driver_preference: DriverPreference::Auto,
            axis_policy: JogAxisPolicy::SingleAxisMpg,
            inner_deadzone: 0.18,
            release_deadzone: 0.12,
            outer_saturation: 0.95,
            expo: 0.55,
            cross_axis_lockout: 0.65,
            fast_jog_threshold: 0.75,
            watchdog_timeout_ms: 150,
            keepalive_interval_ms: 50,
            home_hold_confirm_ms: 600,
            step_increments_mm: vec![0.05, 0.1, 1.0, 5.0, 10.0],
            default_step_index: 2,
            invert_x: false,
            invert_y: false,
            invert_z: false,
            invert_w: false,
            rumble_feedback: true,
            mapping: ButtonMapping::default(),
        }
    }
}

impl GamepadMpgConfig {
    /// Minimum permitted inner deadzone to reject stick noise and drift.
    pub const MIN_INNER_DEADZONE: f32 = 0.05;
    /// Maximum permitted inner deadzone.
    pub const MAX_INNER_DEADZONE: f32 = 0.60;
    /// Minimum permitted release hysteresis deadzone.
    pub const MIN_RELEASE_DEADZONE: f32 = 0.02;
    /// Maximum permitted watchdog timeout (strictly inside `UiController`'s 500 ms `jog_deadman_s`).
    pub const MAX_WATCHDOG_TIMEOUT_MS: u64 = 400;
    /// Minimum permitted watchdog timeout.
    pub const MIN_WATCHDOG_TIMEOUT_MS: u64 = 30;
    /// Minimum permitted keepalive interval.
    pub const MIN_KEEPALIVE_INTERVAL_MS: u64 = 10;
    /// Minimum permitted hold-to-confirm homing duration.
    pub const MIN_HOME_HOLD_MS: u64 = 200;
    /// Maximum permitted hold-to-confirm homing duration.
    pub const MAX_HOME_HOLD_MS: u64 = 3000;
    /// Maximum permitted discrete step increment (mm).
    pub const MAX_STEP_MM: f64 = 100.0;

    /// Validate and clamp every safety-critical parameter so malformed JSON cannot weaken interlocks.
    pub fn validate_and_clamp(mut self) -> Self {
        let def = Self::default();

        if !self.inner_deadzone.is_finite() {
            self.inner_deadzone = def.inner_deadzone;
        }
        self.inner_deadzone = self
            .inner_deadzone
            .clamp(Self::MIN_INNER_DEADZONE, Self::MAX_INNER_DEADZONE);

        if !self.release_deadzone.is_finite() {
            self.release_deadzone = def.release_deadzone;
        }
        self.release_deadzone = self
            .release_deadzone
            .clamp(Self::MIN_RELEASE_DEADZONE, self.inner_deadzone);

        if !self.outer_saturation.is_finite() {
            self.outer_saturation = def.outer_saturation;
        }
        let min_outer = (self.inner_deadzone + 0.10).min(0.95);
        self.outer_saturation = self.outer_saturation.clamp(min_outer, 1.0);

        if !self.expo.is_finite() {
            self.expo = def.expo;
        }
        self.expo = self.expo.clamp(0.0, 1.0);

        if !self.cross_axis_lockout.is_finite() {
            self.cross_axis_lockout = def.cross_axis_lockout;
        }
        self.cross_axis_lockout = self.cross_axis_lockout.clamp(0.25, 0.95);

        if !self.fast_jog_threshold.is_finite() {
            self.fast_jog_threshold = def.fast_jog_threshold;
        }
        self.fast_jog_threshold = self.fast_jog_threshold.clamp(0.30, 1.0);

        self.watchdog_timeout_ms = self
            .watchdog_timeout_ms
            .clamp(Self::MIN_WATCHDOG_TIMEOUT_MS, Self::MAX_WATCHDOG_TIMEOUT_MS);

        let max_keepalive = (self.watchdog_timeout_ms / 2).max(Self::MIN_KEEPALIVE_INTERVAL_MS);
        self.keepalive_interval_ms = self
            .keepalive_interval_ms
            .clamp(Self::MIN_KEEPALIVE_INTERVAL_MS, max_keepalive);

        self.home_hold_confirm_ms = self
            .home_hold_confirm_ms
            .clamp(Self::MIN_HOME_HOLD_MS, Self::MAX_HOME_HOLD_MS);

        self.step_increments_mm
            .retain(|v| v.is_finite() && *v > 0.0);
        if self.step_increments_mm.is_empty() {
            self.step_increments_mm = def.step_increments_mm;
        } else {
            for v in &mut self.step_increments_mm {
                *v = v.clamp(0.001, Self::MAX_STEP_MM);
            }
        }

        if self.default_step_index >= self.step_increments_mm.len() {
            self.default_step_index = 0;
        }

        self
    }

    /// Parse JSON configuration and clamp all bounds defensively.
    pub fn from_json_str(json: &str) -> Result<Self, serde_json::Error> {
        let cfg: Self = serde_json::from_str(json)?;
        Ok(cfg.validate_and_clamp())
    }

    /// Serialize configuration as pretty JSON.
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Return the configured initial step increment in mm.
    pub fn default_step_mm(&self) -> f64 {
        self.step_increments_mm
            .get(self.default_step_index)
            .copied()
            .or_else(|| self.step_increments_mm.first().copied())
            .unwrap_or(1.0)
    }
}
