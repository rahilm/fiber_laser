//! Native OS Gamepad MPG Pendant Plugin for `mlaser`.
//!
//! 100% pure Rust (zero C++). Integrates native OS gamepad drivers (`gilrs` with
//! Windows WGI/XInput, Linux evdev/udev, macOS IOKit HID, plus Windows WinMM/DirectInput
//! fallback) with an industrial MPG pendant safety state machine behind a compile-time
//! zero-emission [`GamepadControlSink`] boundary.

pub mod backend;
pub mod config;
pub mod mapping;
pub mod runner;
pub mod safety_mpg;
pub mod winmm_dinput;

pub use backend::{
    BackendError, BackendPoll, BatteryStatus, DeviceId, GamepadBackend, GamepadDeviceInfo,
    GamepadDriverKind, GilrsBackend, NativeGamepadBackend, RawGamepadState, RumbleRecord,
    VirtualGamepadBackend, VirtualGamepadHandle,
};
pub use config::{
    ButtonMapping, ButtonMask, ControllerPreset, DriverPreference, GamepadButton, GamepadMpgConfig,
    JogAxisPolicy,
};
pub use mapping::{
    MpgAxis, MpgJogMode, ResolvedAnalog, apply_expo_curve, axis_inverted, button_label,
    resolve_analog_axis,
};
pub use runner::{GamepadHudSnapshot, GamepadPendantService};
pub use safety_mpg::{
    ActiveJogState, GamepadControlSink, GamepadMachineSnapshot, MachineApiControlSink, MpgCommand,
    MpgInterlockState, MpgSafetyEngine, MpgStepOutput, NeutralLatchReason, RumblePulse,
};
#[cfg(windows)]
pub use winmm_dinput::WinMmDirectInputBackend;
pub use winmm_dinput::{
    JOY_POV_MAX_CENTIDEG, JOY_POVCENTERED, JOY_RETURNALL, JoyCapsRange, RawJoyInfoEx,
    WINMM_DEVICE_ID_BASE, decode_pov_hat, decode_winmm_buttons, decode_winmm_joyinfoex,
    is_winmm_device_id, normalize_axis_u32, pressed_button_numbers,
};
