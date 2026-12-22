//! MPG axis/mode definitions, preset button labels, and analog response curves.

use crate::config::{ControllerPreset, GamepadButton, GamepadMpgConfig};
use serde::{Deserialize, Serialize};

/// Industrial MPG rotary axis-selector position.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
pub enum MpgAxis {
    #[default]
    Off,
    X,
    Y,
    Z,
    W,
}

impl MpgAxis {
    pub const ALL: [Self; 5] = [Self::Off, Self::X, Self::Y, Self::Z, Self::W];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::X => "X",
            Self::Y => "Y",
            Self::Z => "Z",
            Self::W => "W",
        }
    }

    pub const fn is_motion_axis(self) -> bool {
        !matches!(self, Self::Off)
    }

    pub const fn is_guarded_vertical(self) -> bool {
        matches!(self, Self::Z | Self::W)
    }
}

/// Jog actuation mode selectable via `L3` or UI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MpgJogMode {
    /// Left analog stick drives proportional slow/fast continuous jog; D-Pad emits single rising-edge steps.
    #[default]
    Continuous,
    /// Only rising-edge D-Pad discrete steps are permitted; continuous stick jogging is locked out.
    Step,
}

impl MpgJogMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Continuous => "CONTINUOUS",
            Self::Step => "STEP",
        }
    }

    pub const fn toggled(self) -> Self {
        match self {
            Self::Continuous => Self::Step,
            Self::Step => Self::Continuous,
        }
    }
}

/// Return the preset-specific human-readable label for a canonical button.
pub const fn button_label(button: GamepadButton, preset: ControllerPreset) -> &'static str {
    match preset {
        ControllerPreset::XboxXInput => match button {
            GamepadButton::South => "A",
            GamepadButton::East => "B",
            GamepadButton::West => "X",
            GamepadButton::North => "Y",
            GamepadButton::LeftBumper => "LB",
            GamepadButton::RightBumper => "RB",
            GamepadButton::LeftTrigger2 => "LT",
            GamepadButton::RightTrigger2 => "RT",
            GamepadButton::Select => "Back",
            GamepadButton::Start => "Start",
            GamepadButton::Mode => "Guide",
            GamepadButton::LeftThumb => "LS",
            GamepadButton::RightThumb => "RS",
            GamepadButton::DPadUp => "D-Pad Up",
            GamepadButton::DPadDown => "D-Pad Down",
            GamepadButton::DPadLeft => "D-Pad Left",
            GamepadButton::DPadRight => "D-Pad Right",
        },
        ControllerPreset::DualSensePlayStation => match button {
            GamepadButton::South => "Cross",
            GamepadButton::East => "Circle",
            GamepadButton::West => "Square",
            GamepadButton::North => "Triangle",
            GamepadButton::LeftBumper => "L1",
            GamepadButton::RightBumper => "R1",
            GamepadButton::LeftTrigger2 => "L2",
            GamepadButton::RightTrigger2 => "R2",
            GamepadButton::Select => "Create",
            GamepadButton::Start => "Options",
            GamepadButton::Mode => "PS",
            GamepadButton::LeftThumb => "L3",
            GamepadButton::RightThumb => "R3",
            GamepadButton::DPadUp => "D-Pad Up",
            GamepadButton::DPadDown => "D-Pad Down",
            GamepadButton::DPadLeft => "D-Pad Left",
            GamepadButton::DPadRight => "D-Pad Right",
        },
        ControllerPreset::DirectInputGeneric => match button {
            GamepadButton::South => "Btn 1",
            GamepadButton::East => "Btn 2",
            GamepadButton::West => "Btn 3",
            GamepadButton::North => "Btn 4",
            GamepadButton::LeftBumper => "Btn 5",
            GamepadButton::RightBumper => "Btn 6",
            GamepadButton::LeftTrigger2 => "Btn 7",
            GamepadButton::RightTrigger2 => "Btn 8",
            GamepadButton::Select => "Btn 9",
            GamepadButton::Start => "Btn 10",
            GamepadButton::Mode => "Btn 13",
            GamepadButton::LeftThumb => "Btn 11",
            GamepadButton::RightThumb => "Btn 12",
            GamepadButton::DPadUp => "POV Up",
            GamepadButton::DPadDown => "POV Down",
            GamepadButton::DPadLeft => "POV Left",
            GamepadButton::DPadRight => "POV Right",
        },
    }
}

/// Apply deadzone + outer saturation + cubic expo precision curve to a normalized axis in `[-1.0, 1.0]`.
///
/// Non-finite inputs return `0.0` (fail safe). No FMA contraction is used.
pub fn apply_expo_curve(raw: f32, deadzone: f32, outer_saturation: f32, expo: f32) -> f32 {
    if !raw.is_finite() {
        return 0.0;
    }
    let mag = raw.abs().min(1.0);
    let dz = if deadzone.is_finite() {
        deadzone.clamp(0.0, 0.90)
    } else {
        0.18
    };
    if mag <= dz {
        return 0.0;
    }
    let outer = if outer_saturation.is_finite() {
        outer_saturation.clamp(dz + 0.05, 1.0)
    } else {
        0.95
    };
    let e = if expo.is_finite() {
        expo.clamp(0.0, 1.0)
    } else {
        0.55
    };
    let norm = ((mag - dz) / (outer - dz)).clamp(0.0, 1.0);
    let cubic = norm * norm * norm;
    let curved = ((1.0 - e) * norm + e * cubic).clamp(0.0, 1.0);
    curved.copysign(raw)
}

/// Resolved command magnitude and sign for a single continuous jog axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedAnalog {
    pub direction: i32,
    pub curved: f32,
    pub locked_by_cross_axis: bool,
}

impl ResolvedAnalog {
    pub const ZERO: Self = Self {
        direction: 0,
        curved: 0.0,
        locked_by_cross_axis: false,
    };
}

/// Resolve primary vs orthogonal stick deflection with hysteresis and cross-axis lockout.
pub fn resolve_analog_axis(
    primary: f32,
    orthogonal: f32,
    invert: bool,
    currently_active: bool,
    cfg: &GamepadMpgConfig,
) -> ResolvedAnalog {
    if !primary.is_finite() || !orthogonal.is_finite() {
        return ResolvedAnalog::ZERO;
    }
    let dz = if currently_active {
        cfg.release_deadzone
    } else {
        cfg.inner_deadzone
    };
    let p_abs = primary.abs();
    let o_abs = orthogonal.abs();

    if p_abs <= dz {
        return ResolvedAnalog {
            direction: 0,
            curved: 0.0,
            locked_by_cross_axis: o_abs > cfg.cross_axis_lockout,
        };
    }

    if o_abs > cfg.cross_axis_lockout && o_abs > p_abs {
        return ResolvedAnalog {
            direction: 0,
            curved: 0.0,
            locked_by_cross_axis: true,
        };
    }

    let signed = if invert { -primary } else { primary };
    let curved = apply_expo_curve(signed, dz, cfg.outer_saturation, cfg.expo);
    let direction = if curved > 0.0 {
        1
    } else if curved < 0.0 {
        -1
    } else {
        0
    };
    ResolvedAnalog {
        direction,
        curved,
        locked_by_cross_axis: false,
    }
}

/// Determine whether a given axis respects the configured inversion flag.
pub const fn axis_inverted(axis: MpgAxis, cfg: &GamepadMpgConfig) -> bool {
    match axis {
        MpgAxis::X => cfg.invert_x,
        MpgAxis::Y => cfg.invert_y,
        MpgAxis::Z => cfg.invert_z,
        MpgAxis::W => cfg.invert_w,
        MpgAxis::Off => false,
    }
}
