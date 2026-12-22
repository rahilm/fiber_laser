//! Hardware-agnostic gamepad input traits, native `gilrs` backend,
//! combined `NativeGamepadBackend`, and deterministic `VirtualGamepadBackend`.

use crate::config::{ButtonMask, DriverPreference, GamepadButton};
use gilrs::ff::{BaseEffect, BaseEffectType, Effect, EffectBuilder, Repeat, Replay, Ticks};
use gilrs::{Axis, Button, EventType, GamepadId, Gilrs, GilrsBuilder, PowerInfo};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use thiserror::Error;

/// Unique opaque device identifier across native and virtual drivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DeviceId(pub u64);

/// Origin driver providing input for a controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GamepadDriverKind {
    GilrsNative,
    WinMmDirectInput,
    Virtual,
}

impl GamepadDriverKind {
    pub const fn default_label(self) -> &'static str {
        match self {
            Self::GilrsNative => {
                #[cfg(target_os = "windows")]
                {
                    "WGI / XInput"
                }
                #[cfg(target_os = "linux")]
                {
                    "Linux evdev"
                }
                #[cfg(target_os = "macos")]
                {
                    "macOS IOKit HID"
                }
                #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
                {
                    "Native OS (gilrs)"
                }
            }
            Self::WinMmDirectInput => "WinMM / DirectInput",
            Self::Virtual => "Virtual",
        }
    }
}

/// Controller power/battery status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BatteryStatus {
    #[default]
    Unknown,
    Wired,
    Discharging(u8),
    Charging(u8),
    Charged,
}

impl BatteryStatus {
    pub const fn from_gilrs(power: PowerInfo) -> Self {
        match power {
            PowerInfo::Unknown => Self::Unknown,
            PowerInfo::Wired => Self::Wired,
            PowerInfo::Discharging(pct) => Self::Discharging(pct),
            PowerInfo::Charging(pct) => Self::Charging(pct),
            PowerInfo::Charged => Self::Charged,
        }
    }

    pub fn display_text(self) -> String {
        match self {
            Self::Unknown => "Unknown".to_string(),
            Self::Wired => "Wired".to_string(),
            Self::Discharging(pct) => format!("{pct}%"),
            Self::Charging(pct) => format!("{pct}% (charging)"),
            Self::Charged => "100%".to_string(),
        }
    }
}

/// Metadata describing a connected gamepad device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GamepadDeviceInfo {
    pub id: DeviceId,
    pub name: String,
    pub vendor_id: Option<u16>,
    pub product_id: Option<u16>,
    pub driver: GamepadDriverKind,
    pub driver_label: String,
    pub battery: BatteryStatus,
}

/// Normalized, allocation-free snapshot of a controller's controls.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct RawGamepadState {
    pub left_x: f32,
    pub left_y: f32,
    pub right_x: f32,
    pub right_y: f32,
    pub left_trigger: f32,
    pub right_trigger: f32,
    pub dpad_x: i8,
    pub dpad_y: i8,
    pub pressed: ButtonMask,
    pub report_seq: u64,
    pub timestamp_ms: u64,
}

impl RawGamepadState {
    /// Return a fail-safe copy with non-finite floats zeroed and bounds clamped.
    #[inline]
    pub fn sanitized(self) -> Self {
        Self {
            left_x: sanitize_signed(self.left_x),
            left_y: sanitize_signed(self.left_y),
            right_x: sanitize_signed(self.right_x),
            right_y: sanitize_signed(self.right_y),
            left_trigger: sanitize_unit(self.left_trigger),
            right_trigger: sanitize_unit(self.right_trigger),
            dpad_x: self.dpad_x.clamp(-1, 1),
            dpad_y: self.dpad_y.clamp(-1, 1),
            pressed: self.pressed,
            report_seq: self.report_seq,
            timestamp_ms: self.timestamp_ms,
        }
    }

    /// True when all stick axes are finite and within `release_deadzone` and D-Pad is centered.
    pub fn is_motion_neutral(&self, release_deadzone: f32) -> bool {
        let dz = if release_deadzone.is_finite() {
            release_deadzone.max(0.0)
        } else {
            0.12
        };
        let sticks_finite = self.left_x.is_finite()
            && self.left_y.is_finite()
            && self.right_x.is_finite()
            && self.right_y.is_finite();
        let sticks_centered = self.left_x.abs() <= dz
            && self.left_y.abs() <= dz
            && self.right_x.abs() <= dz
            && self.right_y.abs() <= dz;
        let dpad_centered = self.dpad_x == 0 && self.dpad_y == 0 && !self.pressed.has_any_dpad();
        sticks_finite && sticks_centered && dpad_centered
    }

    /// Effective discrete D-Pad direction `(x, y)` combining axis fields and button flags.
    pub fn effective_dpad(&self) -> (i8, i8) {
        let left = self.dpad_x < 0 || self.pressed.contains(GamepadButton::DPadLeft);
        let right = self.dpad_x > 0 || self.pressed.contains(GamepadButton::DPadRight);
        let up = self.dpad_y > 0 || self.pressed.contains(GamepadButton::DPadUp);
        let down = self.dpad_y < 0 || self.pressed.contains(GamepadButton::DPadDown);
        let x = match (left, right) {
            (true, false) => -1,
            (false, true) => 1,
            _ => 0,
        };
        let y = match (down, up) {
            (true, false) => -1,
            (false, true) => 1,
            _ => 0,
        };
        (x, y)
    }

    /// Whether a button is logically pressed (triggers also check analog deflection >= 0.5).
    #[inline]
    pub fn is_button_active(&self, btn: GamepadButton) -> bool {
        if self.pressed.contains(btn) {
            return true;
        }
        match btn {
            GamepadButton::LeftTrigger2 => {
                self.left_trigger.is_finite() && self.left_trigger >= 0.5
            }
            GamepadButton::RightTrigger2 => {
                self.right_trigger.is_finite() && self.right_trigger >= 0.5
            }
            GamepadButton::DPadLeft => self.dpad_x < 0,
            GamepadButton::DPadRight => self.dpad_x > 0,
            GamepadButton::DPadUp => self.dpad_y > 0,
            GamepadButton::DPadDown => self.dpad_y < 0,
            _ => false,
        }
    }
}

#[inline]
fn sanitize_signed(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

#[inline]
fn sanitize_unit(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Result of one non-blocking poll cycle on a [`GamepadBackend`].
#[derive(Debug, Clone, Default)]
pub struct BackendPoll {
    pub devices: Vec<GamepadDeviceInfo>,
    pub active_device_id: Option<DeviceId>,
    pub connected: bool,
    pub state: Option<RawGamepadState>,
    /// True on a poll cycle where the previously active controller disconnected.
    pub disconnected_event: bool,
    /// True on a poll cycle where the active device switched or newly connected.
    pub device_changed: bool,
}

/// Errors produced by native or virtual gamepad drivers.
#[derive(Debug, Error)]
pub enum BackendError {
    #[error("gamepad driver unavailable: {0}")]
    Unavailable(String),
    #[error("gamepad poll failed: {0}")]
    PollFailed(String),
}

/// Hardware-agnostic backend polled on a dedicated synchronous OS thread.
pub trait GamepadBackend: Send {
    fn poll(&mut self, now_ms: u64) -> Result<BackendPoll, BackendError>;
    fn devices(&self) -> &[GamepadDeviceInfo];
    fn active_device(&self) -> Option<&GamepadDeviceInfo>;
    fn set_active_device(&mut self, id: Option<DeviceId>);
    fn set_driver_preference(&mut self, _pref: DriverPreference) {}
    fn rumble(&mut self, strong: f32, weak: f32, duration_ms: u32);
}

/// Native OS gamepad driver built on `gilrs` (WGI + XInput on Windows, evdev/udev on Linux, IOKit on macOS).
pub struct GilrsBackend {
    gilrs: Option<Gilrs>,
    init_error: Option<String>,
    devices: Vec<GamepadDeviceInfo>,
    id_map: BTreeMap<DeviceId, GamepadId>,
    active_id: Option<DeviceId>,
    last_active_id: Option<DeviceId>,
    preferred_id: Option<DeviceId>,
    report_seq: u64,
    active_effect: Option<Effect>,
}

impl GilrsBackend {
    /// Attempt to open native OS gamepad enumeration with default filters disabled so
    /// our own industrial deadzone/hysteresis curve controls motion deterministically.
    ///
    /// Gracefully returns an inactive backend on headless hosts where `/dev/input` or udev is unavailable.
    pub fn new() -> Self {
        match GilrsBuilder::new()
            .with_default_filters(false)
            .with_force_feedback(true)
            .build()
        {
            Ok(gilrs) => {
                let mut backend = Self {
                    gilrs: Some(gilrs),
                    init_error: None,
                    devices: Vec::new(),
                    id_map: BTreeMap::new(),
                    active_id: None,
                    last_active_id: None,
                    preferred_id: None,
                    report_seq: 0,
                    active_effect: None,
                };
                backend.refresh_devices();
                backend
            }
            Err(err) => Self {
                gilrs: None,
                init_error: Some(err.to_string()),
                devices: Vec::new(),
                id_map: BTreeMap::new(),
                active_id: None,
                last_active_id: None,
                preferred_id: None,
                report_seq: 0,
                active_effect: None,
            },
        }
    }

    /// True if the underlying `gilrs` OS backend initialized cleanly.
    pub fn is_available(&self) -> bool {
        self.gilrs.is_some()
    }

    /// Optional driver initialization failure message (e.g., headless CI container without udev).
    pub fn init_error(&self) -> Option<&str> {
        self.init_error.as_deref()
    }

    fn refresh_devices(&mut self) {
        self.devices.clear();
        self.id_map.clear();
        let Some(gilrs) = self.gilrs.as_ref() else {
            self.active_id = None;
            return;
        };

        for (gid, gp) in gilrs.gamepads() {
            let raw_idx: usize = gid.into();
            let id = DeviceId(raw_idx as u64);
            let info = GamepadDeviceInfo {
                id,
                name: gp.name().to_string(),
                vendor_id: gp.vendor_id(),
                product_id: gp.product_id(),
                driver: GamepadDriverKind::GilrsNative,
                driver_label: GamepadDriverKind::GilrsNative.default_label().to_string(),
                battery: BatteryStatus::from_gilrs(gp.power_info()),
            };
            self.id_map.insert(id, gid);
            self.devices.push(info);
        }
        self.devices.sort_by_key(|d| d.id);

        if let Some(pref) = self.preferred_id
            && self.id_map.contains_key(&pref)
        {
            self.active_id = Some(pref);
            return;
        }
        if let Some(cur) = self.active_id
            && self.id_map.contains_key(&cur)
        {
            return;
        }
        self.active_id = self.devices.first().map(|d| d.id);
    }

    fn read_gilrs_state(
        gilrs: &Gilrs,
        gid: GamepadId,
        report_seq: u64,
        now_ms: u64,
    ) -> RawGamepadState {
        let gp = gilrs.gamepad(gid);
        let left_x = gp.value(Axis::LeftStickX);
        let left_y = gp.value(Axis::LeftStickY);
        let right_x = gp.value(Axis::RightStickX);
        let right_y = gp.value(Axis::RightStickY);

        let left_btn_val = gp
            .button_data(Button::LeftTrigger2)
            .map(|d| d.value())
            .unwrap_or(0.0);
        let right_btn_val = gp
            .button_data(Button::RightTrigger2)
            .map(|d| d.value())
            .unwrap_or(0.0);
        let left_z = gp
            .axis_data(Axis::LeftZ)
            .map(|d| ((d.value() + 1.0) * 0.5).clamp(0.0, 1.0))
            .unwrap_or(0.0);
        let right_z = gp
            .axis_data(Axis::RightZ)
            .map(|d| ((d.value() + 1.0) * 0.5).clamp(0.0, 1.0))
            .unwrap_or(0.0);
        let left_trigger = left_btn_val.max(left_z);
        let right_trigger = right_btn_val.max(right_z);

        let dpad_axis_x = gp.axis_data(Axis::DPadX).map(|d| d.value()).unwrap_or(0.0);
        let dpad_axis_y = gp.axis_data(Axis::DPadY).map(|d| d.value()).unwrap_or(0.0);

        let mut pressed = ButtonMask::EMPTY;
        for (gbtn, cbtn) in [
            (Button::South, GamepadButton::South),
            (Button::East, GamepadButton::East),
            (Button::West, GamepadButton::West),
            (Button::North, GamepadButton::North),
            (Button::LeftTrigger, GamepadButton::LeftBumper),
            (Button::RightTrigger, GamepadButton::RightBumper),
            (Button::LeftTrigger2, GamepadButton::LeftTrigger2),
            (Button::RightTrigger2, GamepadButton::RightTrigger2),
            (Button::Select, GamepadButton::Select),
            (Button::Start, GamepadButton::Start),
            (Button::Mode, GamepadButton::Mode),
            (Button::LeftThumb, GamepadButton::LeftThumb),
            (Button::RightThumb, GamepadButton::RightThumb),
            (Button::DPadUp, GamepadButton::DPadUp),
            (Button::DPadDown, GamepadButton::DPadDown),
            (Button::DPadLeft, GamepadButton::DPadLeft),
            (Button::DPadRight, GamepadButton::DPadRight),
        ] {
            if gp.is_pressed(gbtn) {
                pressed.insert(cbtn);
            }
        }
        if left_trigger >= 0.5 {
            pressed.insert(GamepadButton::LeftTrigger2);
        }
        if right_trigger >= 0.5 {
            pressed.insert(GamepadButton::RightTrigger2);
        }

        let dpad_x = if dpad_axis_x < -0.5 || pressed.contains(GamepadButton::DPadLeft) {
            if dpad_axis_x > 0.5 || pressed.contains(GamepadButton::DPadRight) {
                0
            } else {
                -1
            }
        } else if dpad_axis_x > 0.5 || pressed.contains(GamepadButton::DPadRight) {
            1
        } else {
            0
        };
        let dpad_y = if dpad_axis_y > 0.5 || pressed.contains(GamepadButton::DPadUp) {
            if dpad_axis_y < -0.5 || pressed.contains(GamepadButton::DPadDown) {
                0
            } else {
                1
            }
        } else if dpad_axis_y < -0.5 || pressed.contains(GamepadButton::DPadDown) {
            -1
        } else {
            0
        };

        RawGamepadState {
            left_x,
            left_y,
            right_x,
            right_y,
            left_trigger,
            right_trigger,
            dpad_x,
            dpad_y,
            pressed,
            report_seq,
            timestamp_ms: now_ms,
        }
        .sanitized()
    }
}

impl Default for GilrsBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl GamepadBackend for GilrsBackend {
    fn poll(&mut self, now_ms: u64) -> Result<BackendPoll, BackendError> {
        let mut active_disconnected = false;
        let mut topology_changed = false;

        if let Some(gilrs) = self.gilrs.as_mut() {
            while let Some(ev) = gilrs.next_event() {
                match ev.event {
                    EventType::Connected => {
                        topology_changed = true;
                    }
                    EventType::Disconnected => {
                        topology_changed = true;
                        let ev_raw: usize = ev.id.into();
                        if self.last_active_id == Some(DeviceId(ev_raw as u64)) {
                            active_disconnected = true;
                        }
                    }
                    _ => {}
                }
            }
            gilrs.inc();
        }

        if topology_changed {
            self.refresh_devices();
        }

        // Refresh battery info for active devices on every poll (cheap lookup).
        if let Some(gilrs) = self.gilrs.as_ref() {
            for info in &mut self.devices {
                if let Some(&gid) = self.id_map.get(&info.id) {
                    info.battery = BatteryStatus::from_gilrs(gilrs.gamepad(gid).power_info());
                }
            }
        }

        let device_changed = self.active_id != self.last_active_id;
        let disconnected_event =
            active_disconnected || (self.last_active_id.is_some() && self.active_id.is_none());
        self.last_active_id = self.active_id;

        let state = match (self.gilrs.as_ref(), self.active_id) {
            (Some(gilrs), Some(id)) => {
                if let Some(&gid) = self.id_map.get(&id)
                    && gilrs.gamepad(gid).is_connected()
                {
                    self.report_seq = self.report_seq.wrapping_add(1);
                    Some(Self::read_gilrs_state(gilrs, gid, self.report_seq, now_ms))
                } else {
                    None
                }
            }
            _ => None,
        };

        let connected = state.is_some();
        Ok(BackendPoll {
            devices: self.devices.clone(),
            active_device_id: self.active_id,
            connected,
            state,
            disconnected_event,
            device_changed,
        })
    }

    fn devices(&self) -> &[GamepadDeviceInfo] {
        &self.devices
    }

    fn active_device(&self) -> Option<&GamepadDeviceInfo> {
        let id = self.active_id?;
        self.devices.iter().find(|d| d.id == id)
    }

    fn set_active_device(&mut self, id: Option<DeviceId>) {
        self.preferred_id = id;
        if let Some(target) = id {
            if self.id_map.contains_key(&target) {
                self.active_id = Some(target);
            }
        } else {
            self.active_id = self.devices.first().map(|d| d.id);
        }
    }

    fn rumble(&mut self, strong: f32, weak: f32, duration_ms: u32) {
        let Some(id) = self.active_id else {
            return;
        };
        let Some(&gid) = self.id_map.get(&id) else {
            return;
        };
        let Some(gilrs) = self.gilrs.as_mut() else {
            return;
        };
        if !gilrs.gamepad(gid).is_ff_supported() {
            return;
        }
        let s_mag = (sanitize_unit(strong) * u16::MAX as f32) as u16;
        let w_mag = (sanitize_unit(weak) * u16::MAX as f32) as u16;
        let dur = Ticks::from_ms(duration_ms.clamp(50, 2000));
        let scheduling = Replay {
            after: Ticks::from_ms(0),
            play_for: dur,
            with_delay: Ticks::from_ms(0),
        };
        let mut builder = EffectBuilder::new();
        builder
            .add_effect(BaseEffect {
                kind: BaseEffectType::Strong { magnitude: s_mag },
                scheduling,
                envelope: Default::default(),
            })
            .add_effect(BaseEffect {
                kind: BaseEffectType::Weak { magnitude: w_mag },
                scheduling,
                envelope: Default::default(),
            })
            .gamepads(&[gid])
            .repeat(Repeat::For(dur));
        if let Some(prev) = self.active_effect.take() {
            let _ = prev.stop();
        }
        if let Ok(eff) = builder.finish(gilrs) {
            let _ = eff.play();
            self.active_effect = Some(eff);
        }
    }
}

/// Combined native OS backend uniting `gilrs` (WGI/XInput/evdev/IOKit) and
/// Windows `WinMM / DirectInput` fallback.
pub struct NativeGamepadBackend {
    preference: DriverPreference,
    gilrs: GilrsBackend,
    #[cfg(windows)]
    winmm: crate::winmm_dinput::WinMmDirectInputBackend,
    devices: Vec<GamepadDeviceInfo>,
    active_id: Option<DeviceId>,
    last_active_id: Option<DeviceId>,
    preferred_id: Option<DeviceId>,
    using_winmm: bool,
}

impl NativeGamepadBackend {
    pub fn new(preference: DriverPreference) -> Self {
        Self {
            preference,
            gilrs: GilrsBackend::new(),
            #[cfg(windows)]
            winmm: crate::winmm_dinput::WinMmDirectInputBackend::new(),
            devices: Vec::new(),
            active_id: None,
            last_active_id: None,
            preferred_id: None,
            using_winmm: false,
        }
    }

    pub fn preference(&self) -> DriverPreference {
        self.preference
    }

    pub fn set_preference(&mut self, preference: DriverPreference) {
        self.preference = preference;
    }

    pub fn gilrs_init_error(&self) -> Option<&str> {
        self.gilrs.init_error()
    }
}

impl GamepadBackend for NativeGamepadBackend {
    fn poll(&mut self, now_ms: u64) -> Result<BackendPoll, BackendError> {
        #[cfg(not(windows))]
        {
            if self.preference == DriverPreference::WinMmDirectInputOnly {
                let disconnected_event = self.last_active_id.is_some();
                let device_changed = self.last_active_id.is_some();
                self.devices.clear();
                self.active_id = None;
                self.last_active_id = None;
                self.using_winmm = false;
                return Ok(BackendPoll {
                    devices: Vec::new(),
                    active_device_id: None,
                    connected: false,
                    state: None,
                    disconnected_event,
                    device_changed,
                });
            }
            let poll = self.gilrs.poll(now_ms)?;
            self.devices = poll.devices.clone();
            self.active_id = poll.active_device_id;
            self.last_active_id = self.active_id;
            self.using_winmm = false;
            Ok(poll)
        }

        #[cfg(windows)]
        {
            let use_gilrs = self.preference != DriverPreference::WinMmDirectInputOnly;
            let use_winmm = self.preference == DriverPreference::WinMmDirectInputOnly
                || self.preference == DriverPreference::Auto;

            let mut gilrs_poll = if use_gilrs {
                Some(self.gilrs.poll(now_ms)?)
            } else {
                None
            };
            let mut winmm_poll = if use_winmm {
                Some(self.winmm.poll(now_ms)?)
            } else {
                None
            };

            self.devices.clear();
            if let Some(gp) = &gilrs_poll {
                self.devices.extend(gp.devices.iter().cloned());
            }
            if let Some(wp) = &winmm_poll {
                self.devices.extend(wp.devices.iter().cloned());
            }

            let chosen = match self.preference {
                DriverPreference::GilrsPreferred => {
                    gilrs_poll.as_ref().and_then(|p| p.active_device_id)
                }
                DriverPreference::WinMmDirectInputOnly => {
                    winmm_poll.as_ref().and_then(|p| p.active_device_id)
                }
                DriverPreference::Auto => {
                    if let Some(pref) = self.preferred_id
                        && self.devices.iter().any(|d| d.id == pref)
                    {
                        Some(pref)
                    } else if let Some(gid) = gilrs_poll.as_ref().and_then(|p| p.active_device_id) {
                        Some(gid)
                    } else {
                        winmm_poll.as_ref().and_then(|p| p.active_device_id)
                    }
                }
            };

            let is_winmm = chosen
                .map(crate::winmm_dinput::is_winmm_device_id)
                .unwrap_or(false);
            let device_changed = chosen != self.last_active_id;
            let disconnected_event = self.last_active_id.is_some() && chosen.is_none()
                || if is_winmm {
                    winmm_poll.as_ref().is_some_and(|p| p.disconnected_event)
                } else {
                    gilrs_poll.as_ref().is_some_and(|p| p.disconnected_event)
                };

            let state = if is_winmm {
                winmm_poll.take().and_then(|p| p.state)
            } else {
                gilrs_poll.take().and_then(|p| p.state)
            };

            self.active_id = chosen;
            self.last_active_id = chosen;
            self.using_winmm = is_winmm;

            Ok(BackendPoll {
                devices: self.devices.clone(),
                active_device_id: self.active_id,
                connected: state.is_some(),
                state,
                disconnected_event,
                device_changed,
            })
        }
    }

    fn devices(&self) -> &[GamepadDeviceInfo] {
        &self.devices
    }

    fn active_device(&self) -> Option<&GamepadDeviceInfo> {
        let id = self.active_id?;
        self.devices.iter().find(|d| d.id == id)
    }

    fn set_active_device(&mut self, id: Option<DeviceId>) {
        self.preferred_id = id;
        #[cfg(windows)]
        if let Some(target) = id {
            if crate::winmm_dinput::is_winmm_device_id(target) {
                self.winmm.set_active_device(Some(target));
            } else {
                self.gilrs.set_active_device(Some(target));
            }
            return;
        }
        self.gilrs.set_active_device(id);
        #[cfg(windows)]
        self.winmm.set_active_device(id);
    }

    fn set_driver_preference(&mut self, pref: DriverPreference) {
        self.set_preference(pref);
    }

    fn rumble(&mut self, strong: f32, weak: f32, duration_ms: u32) {
        if !self.using_winmm {
            self.gilrs.rumble(strong, weak, duration_ms);
        }
    }
}

/// Recorded tactile rumble pulse emitted to a virtual gamepad.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RumbleRecord {
    pub strong: f32,
    pub weak: f32,
    pub duration_ms: u32,
}

struct VirtualInner {
    devices: BTreeMap<DeviceId, (GamepadDeviceInfo, RawGamepadState)>,
    active_id: Option<DeviceId>,
    last_active_id: Option<DeviceId>,
    pending_disconnect: bool,
    auto_heartbeat: bool,
    rumbles: Vec<RumbleRecord>,
    poll_error: Option<String>,
}

/// Thread-safe handle used by tests and headless UI harnesses to drive [`VirtualGamepadBackend`].
#[derive(Clone)]
pub struct VirtualGamepadHandle {
    inner: Arc<Mutex<VirtualInner>>,
}

impl VirtualGamepadHandle {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(VirtualInner {
                devices: BTreeMap::new(),
                active_id: None,
                last_active_id: None,
                pending_disconnect: false,
                auto_heartbeat: true,
                rumbles: Vec::new(),
                poll_error: None,
            })),
        }
    }

    /// Connect a virtual controller with the given initial state and make it active if none is active.
    pub fn connect(&self, id: DeviceId, name: impl Into<String>, initial_state: RawGamepadState) {
        let mut inner = self.inner.lock();
        let mut st = initial_state.sanitized();
        if st.report_seq == 0 {
            st.report_seq = 1;
        }
        let info = GamepadDeviceInfo {
            id,
            name: name.into(),
            vendor_id: Some(0x045E),
            product_id: Some(0x02EA),
            driver: GamepadDriverKind::Virtual,
            driver_label: "Virtual".to_string(),
            battery: BatteryStatus::Wired,
        };
        inner.devices.insert(id, (info, st));
        if inner.active_id.is_none() {
            inner.active_id = Some(id);
        }
    }

    /// Connect a default neutral virtual controller (`DeviceId(1)`).
    pub fn connect_default(&self, name: impl Into<String>) -> DeviceId {
        let id = DeviceId(1);
        self.connect(id, name, RawGamepadState::default());
        id
    }

    /// Simulate a sudden cable yank / disconnect.
    pub fn disconnect(&self, id: DeviceId) {
        let mut inner = self.inner.lock();
        let was_active = inner.active_id == Some(id);
        inner.devices.remove(&id);
        if was_active {
            inner.active_id = inner.devices.keys().next().copied();
            inner.pending_disconnect = true;
        }
    }

    /// Switch active virtual controller.
    pub fn set_active(&self, id: Option<DeviceId>) {
        let mut inner = self.inner.lock();
        if let Some(target) = id
            && inner.devices.contains_key(&target)
        {
            inner.active_id = Some(target);
        } else if id.is_none() {
            inner.active_id = inner.devices.keys().next().copied();
        }
    }

    /// Mutate the active (or specified) controller's state and advance `report_seq`.
    pub fn update_state<F>(&self, id: DeviceId, f: F)
    where
        F: FnOnce(&mut RawGamepadState),
    {
        let mut inner = self.inner.lock();
        if let Some((_, st)) = inner.devices.get_mut(&id) {
            f(st);
            st.report_seq = st.report_seq.wrapping_add(1);
        }
    }

    /// Replace state of `id` completely, ensuring `report_seq` advances.
    pub fn set_state(&self, id: DeviceId, mut state: RawGamepadState) {
        let mut inner = self.inner.lock();
        if let Some((_, st)) = inner.devices.get_mut(&id) {
            if state.report_seq <= st.report_seq {
                state.report_seq = st.report_seq.wrapping_add(1);
            }
            *st = state.sanitized();
        }
    }

    /// Explicitly advance `report_seq` on `id` (simulating a fresh USB report with unchanged inputs).
    pub fn advance_report_seq(&self, id: DeviceId) {
        let mut inner = self.inner.lock();
        if let Some((_, st)) = inner.devices.get_mut(&id) {
            st.report_seq = st.report_seq.wrapping_add(1);
        }
    }

    /// Control whether `poll()` automatically advances `report_seq` (default `true`).
    /// Setting this to `false` simulates a frozen/stale USB endpoint whose reports stop arriving.
    pub fn set_frozen(&self, frozen: bool) {
        self.inner.lock().auto_heartbeat = !frozen;
    }

    /// Inject a transient driver poll error.
    pub fn set_poll_error(&self, err: Option<String>) {
        self.inner.lock().poll_error = err;
    }

    /// Retrieve and inspect all recorded rumble pulses.
    pub fn rumbles(&self) -> Vec<RumbleRecord> {
        self.inner.lock().rumbles.clone()
    }
}

impl Default for VirtualGamepadHandle {
    fn default() -> Self {
        Self::new()
    }
}

/// Deterministic virtual backend paired with a [`VirtualGamepadHandle`].
pub struct VirtualGamepadBackend {
    handle: VirtualGamepadHandle,
    cached_devices: Vec<GamepadDeviceInfo>,
    cached_active: Option<DeviceId>,
}

impl VirtualGamepadBackend {
    pub fn new(handle: VirtualGamepadHandle) -> Self {
        Self {
            handle,
            cached_devices: Vec::new(),
            cached_active: None,
        }
    }

    pub fn pair() -> (Self, VirtualGamepadHandle) {
        let handle = VirtualGamepadHandle::new();
        (Self::new(handle.clone()), handle)
    }

    pub fn handle(&self) -> VirtualGamepadHandle {
        self.handle.clone()
    }
}

impl GamepadBackend for VirtualGamepadBackend {
    fn poll(&mut self, now_ms: u64) -> Result<BackendPoll, BackendError> {
        let mut inner = self.handle.inner.lock();
        if let Some(err) = inner.poll_error.clone() {
            return Err(BackendError::PollFailed(err));
        }
        let devices: Vec<GamepadDeviceInfo> =
            inner.devices.values().map(|(i, _)| i.clone()).collect();
        let active_id = inner.active_id;
        let disconnected_event =
            inner.pending_disconnect || (inner.last_active_id.is_some() && active_id.is_none());
        let device_changed = active_id != inner.last_active_id;
        inner.pending_disconnect = false;
        inner.last_active_id = active_id;

        let auto_heartbeat = inner.auto_heartbeat;
        let state = if let Some(id) = active_id {
            if let Some((_, st)) = inner.devices.get_mut(&id) {
                if auto_heartbeat {
                    st.report_seq = st.report_seq.wrapping_add(1);
                    st.timestamp_ms = now_ms;
                }
                Some(*st)
            } else {
                None
            }
        } else {
            None
        };

        self.cached_devices = devices.clone();
        self.cached_active = active_id;

        Ok(BackendPoll {
            devices,
            active_device_id: active_id,
            connected: state.is_some(),
            state,
            disconnected_event,
            device_changed,
        })
    }

    fn devices(&self) -> &[GamepadDeviceInfo] {
        &self.cached_devices
    }

    fn active_device(&self) -> Option<&GamepadDeviceInfo> {
        let id = self.cached_active?;
        self.cached_devices.iter().find(|d| d.id == id)
    }

    fn set_active_device(&mut self, id: Option<DeviceId>) {
        self.handle.set_active(id);
    }

    fn rumble(&mut self, strong: f32, weak: f32, duration_ms: u32) {
        self.handle.inner.lock().rumbles.push(RumbleRecord {
            strong: sanitize_unit(strong),
            weak: sanitize_unit(weak),
            duration_ms,
        });
    }
}
