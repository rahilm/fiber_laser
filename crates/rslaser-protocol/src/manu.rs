//! MainApp's 28-byte `ManuItem` intermediate process/motion record and binary pack/unpack.
//!
//! Layout confirmed from `NCModule` `FUN_100352b0` (`_tempManuItem.olpf` dump) and
//! `docs/re/protocol.md`:
//! - `+0x00`: `a: i32` (dX or class-1 sub-op)
//! - `+0x04`: `b: i32` (dY or port/channel)
//! - `+0x08`: `power: u16` (default `0xFFFF`, followed by 2 pad bytes)
//! - `+0x0C`: `c: i32`
//! - `+0x10`: `w10: u16`
//! - `+0x12`: `duty: u8` (followed by 1 pad byte)
//! - `+0x14`: `freq: u16`
//! - `+0x16`: `cls: u8` (`ManuClass`, followed by 1 pad byte)
//! - `+0x18`: `value: i32` (flags: low nibble layer, bits 4..7 pierce stage, bits 8..11 first-stage flag)

use crate::enums::{ManuClass, PierceStage, SysSub};
use serde::{Deserialize, Serialize};

pub const MANU_ITEM_SIZE: usize = 28;

pub const CLS_MOTION: u8 = ManuClass::Motion as u8;
pub const CLS_SYS: u8 = ManuClass::Sys as u8;
pub const CLS_DWELL_3002: u8 = ManuClass::Dwell3002 as u8;
pub const CLS_PIERCE_START: u8 = ManuClass::PierceStart as u8;
pub const CLS_PIERCE_END: u8 = ManuClass::PierceEnd as u8;
pub const CLS_WAIT_ZF: u8 = ManuClass::WaitZf as u8;
pub const CLS_FOLLOW: u8 = ManuClass::Follow as u8;
pub const CLS_LIFT: u8 = ManuClass::Lift as u8;
pub const CLS_FINAL_LIFT: u8 = ManuClass::FinalLift as u8;
pub const CLS_FIX_HEIGHT: u8 = ManuClass::FixHeight as u8;
pub const CLS_PEAK: u8 = ManuClass::Peak as u8;
pub const CLS_MARKER: u8 = ManuClass::Marker as u8;
pub const CLS_ADV_FIX_HEIGHT: u8 = ManuClass::AdvFixHeight as u8;
pub const CLS_PRE_JUMP: u8 = ManuClass::PreJump as u8;
pub const CLS_AFTER_GRADUAL: u8 = ManuClass::AfterGradual as u8;

pub const SUB_LASER: i32 = SysSub::Laser as i32;
pub const SUB_DA: i32 = SysSub::Da as i32;
pub const SUB_DO: i32 = SysSub::Do as i32;
pub const SUB_DELAY: i32 = SysSub::Delay as i32;
pub const SUB_CRASH: i32 = SysSub::Crash as i32;
pub const SUB_LASER_SYNC: i32 = SysSub::LaserSync as i32;

pub const STAGE_SMOOTH: u8 = PierceStage::Smooth as u8;
pub const STAGE_CLEAN: u8 = PierceStage::Clean as u8;

/// 28-byte process/motion intermediate record fed to the NC encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManuItem {
    /// `+0x16`: `ManuClass` value.
    pub cls: u8,
    /// `+0x00`: dX or class-1 sub-op.
    pub a: i32,
    /// `+0x04`: dY or port/channel.
    pub b: i32,
    /// `+0x08`: power/DA word (default `0xFFFF`).
    pub power: u16,
    /// `+0x0C`.
    pub c: i32,
    /// `+0x10`.
    pub w10: u16,
    /// `+0x12`: PWM duty byte.
    pub duty: u8,
    /// `+0x14`: PWM frequency Hz.
    pub freq: u16,
    /// `+0x18`: packed flags or class-1 argument.
    pub value: i32,
}

impl Default for ManuItem {
    fn default() -> Self {
        Self {
            cls: CLS_MOTION,
            a: 0,
            b: 0,
            power: 0xFFFF,
            c: 0,
            w10: 0,
            duty: 0,
            freq: 0,
            value: 0,
        }
    }
}

impl ManuItem {
    #[inline]
    pub const fn layer(&self) -> u8 {
        (self.value & 0xF) as u8
    }

    #[inline]
    pub const fn stage(&self) -> u8 {
        ((self.value >> 4) & 0xF) as u8
    }

    #[inline]
    pub const fn first(&self) -> u8 {
        ((self.value >> 8) & 0xF) as u8
    }

    /// Pack into the exact 28-byte little-endian layout used by `NCModule`.
    pub fn pack(&self) -> [u8; MANU_ITEM_SIZE] {
        let mut buf = [0u8; MANU_ITEM_SIZE];
        buf[0x00..0x04].copy_from_slice(&self.a.to_le_bytes());
        buf[0x04..0x08].copy_from_slice(&self.b.to_le_bytes());
        buf[0x08..0x0A].copy_from_slice(&self.power.to_le_bytes());
        buf[0x0C..0x10].copy_from_slice(&self.c.to_le_bytes());
        buf[0x10..0x12].copy_from_slice(&self.w10.to_le_bytes());
        buf[0x12] = self.duty;
        buf[0x14..0x16].copy_from_slice(&self.freq.to_le_bytes());
        buf[0x16] = self.cls;
        buf[0x18..0x1C].copy_from_slice(&self.value.to_le_bytes());
        buf
    }

    /// Unpack from the 28-byte little-endian `NCModule` layout.
    pub fn unpack(bytes: &[u8; MANU_ITEM_SIZE]) -> Self {
        Self {
            a: i32::from_le_bytes([bytes[0x00], bytes[0x01], bytes[0x02], bytes[0x03]]),
            b: i32::from_le_bytes([bytes[0x04], bytes[0x05], bytes[0x06], bytes[0x07]]),
            power: u16::from_le_bytes([bytes[0x08], bytes[0x09]]),
            c: i32::from_le_bytes([bytes[0x0C], bytes[0x0D], bytes[0x0E], bytes[0x0F]]),
            w10: u16::from_le_bytes([bytes[0x10], bytes[0x11]]),
            duty: bytes[0x12],
            freq: u16::from_le_bytes([bytes[0x14], bytes[0x15]]),
            cls: bytes[0x16],
            value: i32::from_le_bytes([bytes[0x18], bytes[0x19], bytes[0x1A], bytes[0x1B]]),
        }
    }
}

/// Construct a class-1 (`CLS_SYS`) `ManuItem`.
pub fn sys_cmd(sub: SysSub, b: i32, value: i32, duty: u8, freq: u16) -> ManuItem {
    ManuItem {
        cls: CLS_SYS,
        a: sub as i32,
        b,
        power: 0xFFFF,
        c: 0,
        w10: 0,
        duty,
        freq,
        value,
    }
}
