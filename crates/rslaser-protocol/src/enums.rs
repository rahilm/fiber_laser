//! Named codes and bitflags of the MCC100 protocol and the NC `ManuItem` stream.
//! Matches `rebuild/rslaser/protocol/enums.py`.

use bitflags::bitflags;
use serde::{Deserialize, Serialize};

/// Frame function codes (byte 7 of a `CExtModbus` frame).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Func {
    WriteBytes = 0x20,
    WriteBytes2 = 0x21,
    WriteBytesAt = 0x26,
    Read = 0x30,
    Write = 0x40,
}

impl Func {
    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            0x20 => Some(Self::WriteBytes),
            0x21 => Some(Self::WriteBytes2),
            0x26 => Some(Self::WriteBytesAt),
            0x30 => Some(Self::Read),
            0x40 => Some(Self::Write),
            _ => None,
        }
    }
}

/// FIFO item opcodes (low 16 bits of an item header).
#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Op {
    AxisMove = 3,
    ZAbs = 103,
    FollowOn = 104,
    FollowTo = 105,
    FrogJump = 106,
    ZGradual = 108,
    ZRel = 109,
    Follow = 118,
    Wait = 2001,
    Reg = 2004,
    Step = 3000,
    Mark = 3001,
    Dwell3002 = 3002,
    Sys = 9999,
}

impl Op {
    pub const fn from_u16(value: u16) -> Option<Self> {
        match value {
            3 => Some(Self::AxisMove),
            103 => Some(Self::ZAbs),
            104 => Some(Self::FollowOn),
            105 => Some(Self::FollowTo),
            106 => Some(Self::FrogJump),
            108 => Some(Self::ZGradual),
            109 => Some(Self::ZRel),
            118 => Some(Self::Follow),
            2001 => Some(Self::Wait),
            2004 => Some(Self::Reg),
            3000 => Some(Self::Step),
            3001 => Some(Self::Mark),
            3002 => Some(Self::Dwell3002),
            9999 => Some(Self::Sys),
            _ => None,
        }
    }
}

/// Immediate commands written to mailbox register 101 (besides `Op::Sys` / `Op::Follow`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MailboxOp {
    StopAxes = 1,
    Jog = 3,
    Move = 5,
}

/// Sub-commands of `Op::Sys` (9999), mailbox and FIFO.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SysCmd {
    AxisCfg = 1,
    Outputs = 2,
    Pwm = 3,
    Da = 4,
    Init = 5,
    Zero = 8,
    Sys9 = 9,
    OutputsExt = 13,
    JobReset = 16,
    PwmBus = 17,
    LaserSync = 18,
}

impl SysCmd {
    pub const fn from_u32(value: u32) -> Option<Self> {
        match value {
            1 => Some(Self::AxisCfg),
            2 => Some(Self::Outputs),
            3 => Some(Self::Pwm),
            4 => Some(Self::Da),
            5 => Some(Self::Init),
            8 => Some(Self::Zero),
            9 => Some(Self::Sys9),
            13 => Some(Self::OutputsExt),
            16 => Some(Self::JobReset),
            17 => Some(Self::PwmBus),
            18 => Some(Self::LaserSync),
            _ => None,
        }
    }
}

/// `Op::Wait` condition modes (`FUN_1003ec20`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WaitMode {
    Time = 0,
    Input = 1,
    Axis = 2,
    Zf = 3,
}

/// Follower states waited for with `WaitMode::Zf`.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ZfState {
    Arrived = 2,
    Following = 3,
    FollowToDone = 4,
}

/// Values written to FIFO control register 103.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FifoCtrl {
    Clear = 1,
    Start = 2,
    Stop = 3,
}

/// MainApp `ManuItem` classes (`ManuItem +0x16`).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ManuClass {
    Motion = 0,
    Sys = 1,
    Dwell3002 = 3,
    PierceStart = 4,
    PierceEnd = 5,
    WaitZf = 6,
    Follow = 7,
    Lift = 8,
    FinalLift = 9,
    FixHeight = 0xA,
    Peak = 0xB,
    Marker = 0xE,
    AdvFixHeight = 0x11,
    PreJump = 0x12,
    AfterGradual = 0x13,
}

impl ManuClass {
    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Motion),
            1 => Some(Self::Sys),
            3 => Some(Self::Dwell3002),
            4 => Some(Self::PierceStart),
            5 => Some(Self::PierceEnd),
            6 => Some(Self::WaitZf),
            7 => Some(Self::Follow),
            8 => Some(Self::Lift),
            9 => Some(Self::FinalLift),
            0xA => Some(Self::FixHeight),
            0xB => Some(Self::Peak),
            0xE => Some(Self::Marker),
            0x11 => Some(Self::AdvFixHeight),
            0x12 => Some(Self::PreJump),
            0x13 => Some(Self::AfterGradual),
            _ => None,
        }
    }
}

/// Sub-ops of `ManuClass::Sys` items (`ManuItem +0`).
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SysSub {
    Laser = 1,
    Da = 3,
    Do = 4,
    Delay = 5,
    Crash = 6,
    LaserSync = 8,
}

/// Special stage nibbles of a pierce `ManuItem` (`flags` bits 4..7).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PierceStage {
    Smooth = 0xE,
    Clean = 0xF,
}

/// Bits of an axis status word raised as per-axis alarms (`8100 + 32*axis + bit`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AxisAlarmBit {
    HardPos = 0,
    HardNeg = 1,
    SoftPos = 2,
    SoftNeg = 3,
    Servo = 4,
    Dual = 5,
}

/// Named bits of alarm word 1 (`RO[6]`, code `8000 + bit`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AlarmWord1Bit {
    BusFault = 25,
    OutputFault = 26,
    Servo = 29,
    Estop = 30,
}

/// Bits of alarm word 2 (`RO[7]`, code `9000 + bit`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AlarmWord2Bit {
    IllegalCommand = 0,
    InterpLength = 1,
    AxisCommand = 2,
    FtcCommand = 3,
    PlcCommand = 4,
    FifoStarvation = 5,
    ImmediateCommand = 6,
    Overspeed = 7,
}

bitflags! {
    /// Bitmask view of [`AxisAlarmBit`] in an axis status word.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct AxisAlarm: u32 {
        const HARD_POS = 1 << AxisAlarmBit::HardPos as u32;
        const HARD_NEG = 1 << AxisAlarmBit::HardNeg as u32;
        const SOFT_POS = 1 << AxisAlarmBit::SoftPos as u32;
        const SOFT_NEG = 1 << AxisAlarmBit::SoftNeg as u32;
        const SERVO    = 1 << AxisAlarmBit::Servo as u32;
        const DUAL     = 1 << AxisAlarmBit::Dual as u32;
    }

    /// Named bitflags for alarm word 1 (`RO[6]`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct AlarmWord1: u32 {
        const BUS_FAULT    = 1 << AlarmWord1Bit::BusFault as u32;
        const OUTPUT_FAULT = 1 << AlarmWord1Bit::OutputFault as u32;
        const SERVO        = 1 << AlarmWord1Bit::Servo as u32;
        const ESTOP        = 1 << AlarmWord1Bit::Estop as u32;
    }

    /// Bitflags for alarm word 2 (`RO[7]`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct AlarmWord2: u32 {
        const ILLEGAL_COMMAND   = 1 << AlarmWord2Bit::IllegalCommand as u32;
        const INTERP_LENGTH     = 1 << AlarmWord2Bit::InterpLength as u32;
        const AXIS_COMMAND      = 1 << AlarmWord2Bit::AxisCommand as u32;
        const FTC_COMMAND       = 1 << AlarmWord2Bit::FtcCommand as u32;
        const PLC_COMMAND       = 1 << AlarmWord2Bit::PlcCommand as u32;
        const FIFO_STARVATION   = 1 << AlarmWord2Bit::FifoStarvation as u32;
        const IMMEDIATE_COMMAND = 1 << AlarmWord2Bit::ImmediateCommand as u32;
        const OVERSPEED         = 1 << AlarmWord2Bit::Overspeed as u32;
    }

    /// Processing status bitfield in `RO[19]` (0 idle, 0x100 loaded, 0x301 running, 0x001 drained).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct ProcStatus: u32 {
        const ACTIVE    = 0x001;
        const FIFO_DATA = 0x100;
        const EXECUTING = 0x200;
    }
}

pub const AXIS_ALARM_MASK: AxisAlarm = AxisAlarm::all();
