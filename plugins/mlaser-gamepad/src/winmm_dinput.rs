//! Windows DirectInput / WinMM (`winmm.dll`) joystick decoding and native backend fallback.
//!
//! All normalization, 8-way POV hat decoding, and 32-bit `dwButtons` mapping live in
//! pure cross-platform functions so 100% of the decoding logic is unit-tested on Linux,
//! macOS, and Windows. Only the thin `winmm` FFI calls are gated behind `#[cfg(windows)]`.

use crate::backend::DeviceId;
use crate::backend::RawGamepadState;
#[cfg(windows)]
use crate::backend::{
    BackendError, BackendPoll, BatteryStatus, GamepadBackend, GamepadDeviceInfo, GamepadDriverKind,
};
use crate::config::{ButtonMask, GamepadButton};
use serde::{Deserialize, Serialize};

/// Base ID offset reserving space for WinMM/DirectInput slots without colliding with `gilrs`.
pub const WINMM_DEVICE_ID_BASE: u64 = 0x10_000;

/// WinMM `JOY_RETURNALL` flag requesting all axes, buttons, and POV hat state.
pub const JOY_RETURNALL: u32 = 0x00FF;

/// WinMM sentinel indicating the POV hat switch is centered (neutral).
pub const JOY_POVCENTERED: u32 = 0xFFFF;

/// Maximum valid centidegree reading (`359.99°`).
pub const JOY_POV_MAX_CENTIDEG: u32 = 35_999;

/// Returns true if `id` belongs to the WinMM/DirectInput ID namespace.
#[inline]
pub const fn is_winmm_device_id(id: DeviceId) -> bool {
    id.0 >= WINMM_DEVICE_ID_BASE
}

/// Cross-platform mirror of Win32 `JOYINFOEX` fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawJoyInfoEx {
    pub dw_size: u32,
    pub dw_flags: u32,
    pub dw_xpos: u32,
    pub dw_ypos: u32,
    pub dw_zpos: u32,
    pub dw_rpos: u32,
    pub dw_upos: u32,
    pub dw_vpos: u32,
    pub dw_buttons: u32,
    pub dw_button_number: u32,
    pub dw_pov: u32,
    pub dw_reserved1: u32,
    pub dw_reserved2: u32,
}

impl Default for RawJoyInfoEx {
    fn default() -> Self {
        Self {
            dw_size: 52,
            dw_flags: JOY_RETURNALL,
            dw_xpos: 32_767,
            dw_ypos: 32_767,
            dw_zpos: 32_767,
            dw_rpos: 32_767,
            dw_upos: 32_767,
            dw_vpos: 32_767,
            dw_buttons: 0,
            dw_button_number: 0,
            dw_pov: JOY_POVCENTERED,
            dw_reserved1: 0,
            dw_reserved2: 0,
        }
    }
}

/// Cross-platform mirror of relevant Win32 `JOYCAPS` calibration bounds and feature flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoyCapsRange {
    pub x_min: u32,
    pub x_max: u32,
    pub y_min: u32,
    pub y_max: u32,
    pub z_min: u32,
    pub z_max: u32,
    pub r_min: u32,
    pub r_max: u32,
    pub u_min: u32,
    pub u_max: u32,
    pub v_min: u32,
    pub v_max: u32,
    pub has_z: bool,
    pub has_r: bool,
    pub has_u: bool,
    pub has_v: bool,
    pub has_pov: bool,
    pub num_buttons: u32,
}

impl Default for JoyCapsRange {
    fn default() -> Self {
        Self {
            x_min: 0,
            x_max: 65_535,
            y_min: 0,
            y_max: 65_535,
            z_min: 0,
            z_max: 65_535,
            r_min: 0,
            r_max: 65_535,
            u_min: 0,
            u_max: 65_535,
            v_min: 0,
            v_max: 65_535,
            has_z: true,
            has_r: true,
            has_u: true,
            has_v: false,
            has_pov: true,
            num_buttons: 12,
        }
    }
}

/// Normalize a raw unsigned WinMM axis value within `[min, max]` to `[-1.0, 1.0]`.
///
/// Returns `0.0` for degenerate ranges (`max <= min`). When `invert` is true, flips sign
/// (used for Y axes where WinMM `0` is top/up and `65535` is bottom/down).
pub fn normalize_axis_u32(value: u32, min: u32, max: u32, invert: bool) -> f32 {
    if max <= min {
        return 0.0;
    }
    let span = (max as f64) - (min as f64);
    let clamped = (value as f64).clamp(min as f64, max as f64);
    let norm = ((clamped - min as f64) / span) * 2.0 - 1.0;
    // Snap exact center of 16-bit unsigned sticks (32767 or 32768) cleanly to 0.0.
    let raw = if min == 0 && max == 65_535 && (value == 32_767 || value == 32_768) {
        0.0
    } else {
        norm as f32
    };
    let signed = if invert { -raw } else { raw };
    signed.clamp(-1.0, 1.0)
}

/// Decode an 8-way WinMM POV hat angle in centidegrees (`0..=35999`) or `JOY_POVCENTERED (0xFFFF)`
/// into `(dpad_x, dpad_y)` where `+x = Right` and `+y = Up`.
pub fn decode_pov_hat(dw_pov: u32) -> (i8, i8) {
    if dw_pov == JOY_POVCENTERED || dw_pov > JOY_POV_MAX_CENTIDEG {
        return (0, 0);
    }
    match dw_pov {
        0..=2_249 | 33_750..=35_999 => (0, 1), // Up (0°)
        2_250..=6_749 => (1, 1),               // Up-Right (45°)
        6_750..=11_249 => (1, 0),              // Right (90°)
        11_250..=15_749 => (1, -1),            // Down-Right (135°)
        15_750..=20_249 => (0, -1),            // Down (180°)
        20_250..=24_749 => (-1, -1),           // Down-Left (225°)
        24_750..=29_249 => (-1, 0),            // Left (270°)
        29_250..=33_749 => (-1, 1),            // Up-Left (315°)
        _ => (0, 0),
    }
}

/// Map the 32-bit WinMM `dwButtons` bitmask onto canonical [`GamepadButton`] flags.
pub fn decode_winmm_buttons(dw_buttons: u32) -> ButtonMask {
    const MAP: [(u32, GamepadButton); 13] = [
        (0, GamepadButton::South),
        (1, GamepadButton::East),
        (2, GamepadButton::West),
        (3, GamepadButton::North),
        (4, GamepadButton::LeftBumper),
        (5, GamepadButton::RightBumper),
        (6, GamepadButton::LeftTrigger2),
        (7, GamepadButton::RightTrigger2),
        (8, GamepadButton::Select),
        (9, GamepadButton::Start),
        (10, GamepadButton::LeftThumb),
        (11, GamepadButton::RightThumb),
        (12, GamepadButton::Mode),
    ];
    let mut mask = ButtonMask::EMPTY;
    for (bit, btn) in MAP {
        if (dw_buttons & (1u32 << bit)) != 0 {
            mask.insert(btn);
        }
    }
    mask
}

/// Return all active 1-based button numbers present in a 32-bit `dwButtons` field.
pub fn pressed_button_numbers(dw_buttons: u32) -> Vec<u8> {
    (0u32..32)
        .filter(|&bit| (dw_buttons & (1u32 << bit)) != 0)
        .map(|bit| (bit + 1) as u8)
        .collect()
}

/// Decode a WinMM/DirectInput `JOYINFOEX` sample using device `JOYCAPS` calibration ranges.
///
/// Convention matches `gilrs`: `left_y` / `right_y` are `+1.0` Up and `-1.0` Down.
pub fn decode_winmm_joyinfoex(
    info: &RawJoyInfoEx,
    caps: &JoyCapsRange,
    report_seq: u64,
    timestamp_ms: u64,
) -> RawGamepadState {
    let left_x = normalize_axis_u32(info.dw_xpos, caps.x_min, caps.x_max, false);
    let left_y = normalize_axis_u32(info.dw_ypos, caps.y_min, caps.y_max, true);

    let (right_x, right_y) = if caps.has_u && caps.has_r {
        (
            normalize_axis_u32(info.dw_upos, caps.u_min, caps.u_max, false),
            normalize_axis_u32(info.dw_rpos, caps.r_min, caps.r_max, true),
        )
    } else if caps.has_r {
        (
            normalize_axis_u32(info.dw_rpos, caps.r_min, caps.r_max, false),
            0.0,
        )
    } else {
        (0.0, 0.0)
    };

    let mut pressed = decode_winmm_buttons(info.dw_buttons);

    // On standard XInput-over-WinMM devices, Z encodes split triggers (LT > center, RT < center).
    let (mut left_trigger, mut right_trigger) = if caps.has_z {
        let z = normalize_axis_u32(info.dw_zpos, caps.z_min, caps.z_max, false);
        if z > 0.0 {
            (z, 0.0)
        } else if z < 0.0 {
            (0.0, -z)
        } else {
            (0.0, 0.0)
        }
    } else {
        (0.0, 0.0)
    };
    if pressed.contains(GamepadButton::LeftTrigger2) && left_trigger < 1.0 {
        left_trigger = 1.0;
    }
    if pressed.contains(GamepadButton::RightTrigger2) && right_trigger < 1.0 {
        right_trigger = 1.0;
    }

    let (dpad_x, dpad_y) = if caps.has_pov {
        decode_pov_hat(info.dw_pov)
    } else {
        (0, 0)
    };
    if dpad_x < 0 {
        pressed.insert(GamepadButton::DPadLeft);
    } else if dpad_x > 0 {
        pressed.insert(GamepadButton::DPadRight);
    }
    if dpad_y > 0 {
        pressed.insert(GamepadButton::DPadUp);
    } else if dpad_y < 0 {
        pressed.insert(GamepadButton::DPadDown);
    }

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
        timestamp_ms,
    }
    .sanitized()
}

#[cfg(windows)]
mod win_ffi {
    use super::*;

    const JOYERR_NOERROR: u32 = 0;
    const JOYCAPS_HASZ: u32 = 0x0001;
    const JOYCAPS_HASR: u32 = 0x0002;
    const JOYCAPS_HASU: u32 = 0x0004;
    const JOYCAPS_HASV: u32 = 0x0008;
    const JOYCAPS_HASPOV: u32 = 0x0010;
    const MAX_SLOTS: u32 = 16;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct WinJoyInfoEx {
        dw_size: u32,
        dw_flags: u32,
        dw_xpos: u32,
        dw_ypos: u32,
        dw_zpos: u32,
        dw_rpos: u32,
        dw_upos: u32,
        dw_vpos: u32,
        dw_buttons: u32,
        dw_button_number: u32,
        dw_pov: u32,
        dw_reserved1: u32,
        dw_reserved2: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct WinJoyCapsW {
        w_mid: u16,
        w_pid: u16,
        sz_pname: [u16; 32],
        w_xmin: u32,
        w_xmax: u32,
        w_ymin: u32,
        w_ymax: u32,
        w_zmin: u32,
        w_zmax: u32,
        w_num_buttons: u32,
        w_period_min: u32,
        w_period_max: u32,
        w_rmin: u32,
        w_rmax: u32,
        w_umin: u32,
        w_umax: u32,
        w_vmin: u32,
        w_vmax: u32,
        w_caps: u32,
        w_max_axes: u32,
        w_num_axes: u32,
        w_max_buttons: u32,
        sz_reg_key: [u16; 32],
        sz_oem_vxd: [u16; 260],
    }

    #[link(name = "winmm")]
    unsafe extern "system" {
        fn joyGetNumDevs() -> u32;
        fn joyGetDevCapsW(u_joy_id: usize, pjc: *mut WinJoyCapsW, cbjc: u32) -> u32;
        fn joyGetPosEx(u_joy_id: u32, pji: *mut WinJoyInfoEx) -> u32;
    }

    fn decode_utf16_nul(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len]).trim().to_string()
    }

    /// Native Windows WinMM / DirectInput joystick backend (`winmm.dll`, zero C++).
    pub struct WinMmDirectInputBackend {
        devices: Vec<GamepadDeviceInfo>,
        caps_by_id: std::collections::BTreeMap<DeviceId, (u32, JoyCapsRange)>,
        active_id: Option<DeviceId>,
        last_active_id: Option<DeviceId>,
        preferred_id: Option<DeviceId>,
        report_seq: u64,
        last_scan_ms: u64,
    }

    impl WinMmDirectInputBackend {
        pub fn new() -> Self {
            let mut backend = Self {
                devices: Vec::new(),
                caps_by_id: std::collections::BTreeMap::new(),
                active_id: None,
                last_active_id: None,
                preferred_id: None,
                report_seq: 0,
                last_scan_ms: 0,
            };
            backend.scan_devices();
            backend
        }

        fn scan_devices(&mut self) {
            self.devices.clear();
            self.caps_by_id.clear();

            // SAFETY: joyGetNumDevs takes no pointers and returns the WinMM joystick slot count.
            let max_devs = unsafe { joyGetNumDevs() }.min(MAX_SLOTS);
            for slot in 0..max_devs {
                let mut caps: WinJoyCapsW = unsafe { std::mem::zeroed() };
                let caps_size = std::mem::size_of::<WinJoyCapsW>() as u32;
                // SAFETY: `caps` is validly initialized zeroed POD matching Win32 `JOYCAPSW`.
                if unsafe { joyGetDevCapsW(slot as usize, &mut caps, caps_size) } != JOYERR_NOERROR
                {
                    continue;
                }
                let mut probe = WinJoyInfoEx {
                    dw_size: std::mem::size_of::<WinJoyInfoEx>() as u32,
                    dw_flags: JOY_RETURNALL,
                    dw_xpos: 0,
                    dw_ypos: 0,
                    dw_zpos: 0,
                    dw_rpos: 0,
                    dw_upos: 0,
                    dw_vpos: 0,
                    dw_buttons: 0,
                    dw_button_number: 0,
                    dw_pov: JOY_POVCENTERED,
                    dw_reserved1: 0,
                    dw_reserved2: 0,
                };
                // SAFETY: `probe` matches Win32 `JOYINFOEX` with `dwSize` set.
                if unsafe { joyGetPosEx(slot, &mut probe) } != JOYERR_NOERROR {
                    continue;
                }

                let id = DeviceId(WINMM_DEVICE_ID_BASE + slot as u64);
                let parsed_name = decode_utf16_nul(&caps.sz_pname);
                let name = if parsed_name.is_empty() {
                    format!("DirectInput Joystick #{slot}")
                } else {
                    parsed_name
                };
                let range = JoyCapsRange {
                    x_min: caps.w_xmin,
                    x_max: caps.w_xmax,
                    y_min: caps.w_ymin,
                    y_max: caps.w_ymax,
                    z_min: caps.w_zmin,
                    z_max: caps.w_zmax,
                    r_min: caps.w_rmin,
                    r_max: caps.w_rmax,
                    u_min: caps.w_umin,
                    u_max: caps.w_umax,
                    v_min: caps.w_vmin,
                    v_max: caps.w_vmax,
                    has_z: (caps.w_caps & JOYCAPS_HASZ) != 0,
                    has_r: (caps.w_caps & JOYCAPS_HASR) != 0,
                    has_u: (caps.w_caps & JOYCAPS_HASU) != 0,
                    has_v: (caps.w_caps & JOYCAPS_HASV) != 0,
                    has_pov: (caps.w_caps & JOYCAPS_HASPOV) != 0,
                    num_buttons: caps.w_num_buttons,
                };
                self.caps_by_id.insert(id, (slot, range));
                self.devices.push(GamepadDeviceInfo {
                    id,
                    name,
                    vendor_id: if caps.w_mid != 0 {
                        Some(caps.w_mid)
                    } else {
                        None
                    },
                    product_id: if caps.w_pid != 0 {
                        Some(caps.w_pid)
                    } else {
                        None
                    },
                    driver: GamepadDriverKind::WinMmDirectInput,
                    driver_label: GamepadDriverKind::WinMmDirectInput
                        .default_label()
                        .to_string(),
                    battery: BatteryStatus::Wired,
                });
            }

            if let Some(pref) = self.preferred_id
                && self.caps_by_id.contains_key(&pref)
            {
                self.active_id = Some(pref);
            } else if self
                .active_id
                .is_none_or(|cur| !self.caps_by_id.contains_key(&cur))
            {
                self.active_id = self.devices.first().map(|d| d.id);
            }
        }
    }

    impl Default for WinMmDirectInputBackend {
        fn default() -> Self {
            Self::new()
        }
    }

    impl GamepadBackend for WinMmDirectInputBackend {
        fn poll(&mut self, now_ms: u64) -> Result<BackendPoll, BackendError> {
            if self.devices.is_empty() || now_ms.saturating_sub(self.last_scan_ms) >= 1_000 {
                self.scan_devices();
                self.last_scan_ms = now_ms;
            }

            let mut disconnected_event = false;
            let mut state = None;

            if let Some(id) = self.active_id
                && let Some(&(slot, caps)) = self.caps_by_id.get(&id)
            {
                let mut info = WinJoyInfoEx {
                    dw_size: std::mem::size_of::<WinJoyInfoEx>() as u32,
                    dw_flags: JOY_RETURNALL,
                    dw_xpos: 0,
                    dw_ypos: 0,
                    dw_zpos: 0,
                    dw_rpos: 0,
                    dw_upos: 0,
                    dw_vpos: 0,
                    dw_buttons: 0,
                    dw_button_number: 0,
                    dw_pov: JOY_POVCENTERED,
                    dw_reserved1: 0,
                    dw_reserved2: 0,
                };
                // SAFETY: `info` matches Win32 `JOYINFOEX` with `dwSize` set.
                let rc = unsafe { joyGetPosEx(slot, &mut info) };
                if rc == JOYERR_NOERROR {
                    self.report_seq = self.report_seq.wrapping_add(1);
                    let raw = RawJoyInfoEx {
                        dw_size: info.dw_size,
                        dw_flags: info.dw_flags,
                        dw_xpos: info.dw_xpos,
                        dw_ypos: info.dw_ypos,
                        dw_zpos: info.dw_zpos,
                        dw_rpos: info.dw_rpos,
                        dw_upos: info.dw_upos,
                        dw_vpos: info.dw_vpos,
                        dw_buttons: info.dw_buttons,
                        dw_button_number: info.dw_button_number,
                        dw_pov: info.dw_pov,
                        dw_reserved1: info.dw_reserved1,
                        dw_reserved2: info.dw_reserved2,
                    };
                    state = Some(decode_winmm_joyinfoex(&raw, &caps, self.report_seq, now_ms));
                } else {
                    disconnected_event = true;
                    self.scan_devices();
                }
            } else if self.last_active_id.is_some() {
                disconnected_event = true;
            }

            let device_changed = self.active_id != self.last_active_id;
            self.last_active_id = self.active_id;

            Ok(BackendPoll {
                devices: self.devices.clone(),
                active_device_id: self.active_id,
                connected: state.is_some(),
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
            if let Some(target) = id
                && self.caps_by_id.contains_key(&target)
            {
                self.active_id = Some(target);
            } else if id.is_none() {
                self.active_id = self.devices.first().map(|d| d.id);
            }
        }

        fn rumble(&mut self, _strong: f32, _weak: f32, _duration_ms: u32) {
            // Classic WinMM joystick API does not expose force-feedback rumble motors.
        }
    }
}

#[cfg(windows)]
pub use win_ffi::WinMmDirectInputBackend;
