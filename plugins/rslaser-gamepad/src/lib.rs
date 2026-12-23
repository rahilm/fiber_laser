//! Standalone Native OS Gamepad MPG Pendant Add-on for `rslaser`.
//!
//! 100% pure Rust (zero C++), zero path dependencies on core `rslaser-*` crates.
//! Integrates native OS gamepad drivers (`gilrs` with Windows XInput, Linux evdev/udev,
//! macOS IOKit HID, plus Windows WinMM/DirectInput fallback) with an industrial MPG pendant
//! safety state machine behind a compile-time zero-emission [`GamepadControlSink`] boundary
//! and the `native-ipc` stdio JSONL protocol (`rslaser-gamepad-addon`).

pub mod backend;
pub mod config;
pub mod ipc_addon;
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
pub use ipc_addon::{
    API_VERSION, CMD_ESTOP, IpcControlSink, IpcWriter, PLUGIN_ID, PLUGIN_NAME, PLUGIN_VERSION,
    SETTING_CONFIG_KEY, WORKSPACE_ID, build_gamepad_panel, describe_metadata, run_stdio_addon,
};
pub use mapping::{
    MpgAxis, MpgJogMode, ResolvedAnalog, apply_expo_curve, axis_inverted, button_label,
    resolve_analog_axis,
};
pub use runner::{GamepadHudSnapshot, GamepadPendantService};
pub use safety_mpg::{
    ActiveJogState, GamepadControlSink, GamepadMachineSnapshot, MpgCommand, MpgInterlockState,
    MpgSafetyEngine, MpgStepOutput, NeutralLatchReason, RumblePulse,
};
#[cfg(windows)]
pub use winmm_dinput::WinMmDirectInputBackend;
pub use winmm_dinput::{
    JOY_POV_MAX_CENTIDEG, JOY_POVCENTERED, JOY_RETURNALL, JoyCapsRange, RawJoyInfoEx,
    WINMM_DEVICE_ID_BASE, decode_pov_hat, decode_winmm_buttons, decode_winmm_joyinfoex,
    is_winmm_device_id, normalize_axis_u32, pressed_button_numbers,
};
