//! Port of `rebuild/tests/test_protocol_enums.py` asserting exact wire/discriminant values.

use rslaser_protocol::enums::{
    AXIS_ALARM_MASK, AlarmWord1Bit, AlarmWord2Bit, AxisAlarm, AxisAlarmBit, FifoCtrl, Func,
    MailboxOp, ManuClass, Op, PierceStage, ProcStatus, SysCmd, SysSub, WaitMode, ZfState,
};
use rslaser_protocol::frames;

#[test]
fn func_codes_match_wire_spec() {
    assert_eq!(Func::WriteBytes as u8, 0x20);
    assert_eq!(Func::WriteBytes2 as u8, 0x21);
    assert_eq!(Func::WriteBytesAt as u8, 0x26);
    assert_eq!(Func::Read as u8, 0x30);
    assert_eq!(Func::Write as u8, 0x40);
}

#[test]
fn op_codes_match_wire_spec() {
    assert_eq!(Op::AxisMove as u16, 3);
    assert_eq!(Op::ZAbs as u16, 103);
    assert_eq!(Op::FollowOn as u16, 104);
    assert_eq!(Op::FollowTo as u16, 105);
    assert_eq!(Op::FrogJump as u16, 106);
    assert_eq!(Op::ZGradual as u16, 108);
    assert_eq!(Op::ZRel as u16, 109);
    assert_eq!(Op::Follow as u16, 118);
    assert_eq!(Op::Wait as u16, 2001);
    assert_eq!(Op::Reg as u16, 2004);
    assert_eq!(Op::Step as u16, 3000);
    assert_eq!(Op::Mark as u16, 3001);
    assert_eq!(Op::Dwell3002 as u16, 3002);
    assert_eq!(Op::Sys as u16, 9999);
}

#[test]
fn mailbox_sys_wait_zf_fifo_enums_match_wire_spec() {
    assert_eq!(MailboxOp::StopAxes as u32, 1);
    assert_eq!(MailboxOp::Jog as u32, 3);
    assert_eq!(MailboxOp::Move as u32, 5);

    assert_eq!(SysCmd::AxisCfg as u32, 1);
    assert_eq!(SysCmd::Outputs as u32, 2);
    assert_eq!(SysCmd::Pwm as u32, 3);
    assert_eq!(SysCmd::Da as u32, 4);
    assert_eq!(SysCmd::Init as u32, 5);
    assert_eq!(SysCmd::Zero as u32, 8);
    assert_eq!(SysCmd::Sys9 as u32, 9);
    assert_eq!(SysCmd::OutputsExt as u32, 13);
    assert_eq!(SysCmd::JobReset as u32, 16);
    assert_eq!(SysCmd::PwmBus as u32, 17);
    assert_eq!(SysCmd::LaserSync as u32, 18);

    assert_eq!(WaitMode::Time as u32, 0);
    assert_eq!(WaitMode::Input as u32, 1);
    assert_eq!(WaitMode::Axis as u32, 2);
    assert_eq!(WaitMode::Zf as u32, 3);

    assert_eq!(ZfState::Arrived as u32, 2);
    assert_eq!(ZfState::Following as u32, 3);
    assert_eq!(ZfState::FollowToDone as u32, 4);

    assert_eq!(FifoCtrl::Clear as u32, 1);
    assert_eq!(FifoCtrl::Start as u32, 2);
    assert_eq!(FifoCtrl::Stop as u32, 3);
}

#[test]
fn manu_class_sys_sub_and_pierce_stage_match_spec() {
    assert_eq!(ManuClass::Motion as u8, 0);
    assert_eq!(ManuClass::Sys as u8, 1);
    assert_eq!(ManuClass::Dwell3002 as u8, 3);
    assert_eq!(ManuClass::PierceStart as u8, 4);
    assert_eq!(ManuClass::PierceEnd as u8, 5);
    assert_eq!(ManuClass::WaitZf as u8, 6);
    assert_eq!(ManuClass::Follow as u8, 7);
    assert_eq!(ManuClass::Lift as u8, 8);
    assert_eq!(ManuClass::FinalLift as u8, 9);
    assert_eq!(ManuClass::FixHeight as u8, 10);
    assert_eq!(ManuClass::Peak as u8, 11);
    assert_eq!(ManuClass::Marker as u8, 14);
    assert_eq!(ManuClass::AdvFixHeight as u8, 17);
    assert_eq!(ManuClass::PreJump as u8, 18);
    assert_eq!(ManuClass::AfterGradual as u8, 19);

    assert_eq!(SysSub::Laser as i32, 1);
    assert_eq!(SysSub::Da as i32, 3);
    assert_eq!(SysSub::Do as i32, 4);
    assert_eq!(SysSub::Delay as i32, 5);
    assert_eq!(SysSub::Crash as i32, 6);
    assert_eq!(SysSub::LaserSync as i32, 8);

    assert_eq!(PierceStage::Smooth as u8, 14);
    assert_eq!(PierceStage::Clean as u8, 15);
}

#[test]
fn alarm_bits_and_proc_status_bitflags_match_spec() {
    assert_eq!(AxisAlarmBit::HardPos as u32, 0);
    assert_eq!(AxisAlarmBit::HardNeg as u32, 1);
    assert_eq!(AxisAlarmBit::SoftPos as u32, 2);
    assert_eq!(AxisAlarmBit::SoftNeg as u32, 3);
    assert_eq!(AxisAlarmBit::Servo as u32, 4);
    assert_eq!(AxisAlarmBit::Dual as u32, 5);
    assert_eq!(AXIS_ALARM_MASK, AxisAlarm::from_bits_truncate(0x3F));

    assert_eq!(AlarmWord1Bit::BusFault as u32, 25);
    assert_eq!(AlarmWord1Bit::OutputFault as u32, 26);
    assert_eq!(AlarmWord1Bit::Servo as u32, 29);
    assert_eq!(AlarmWord1Bit::Estop as u32, 30);

    assert_eq!(AlarmWord2Bit::IllegalCommand as u32, 0);
    assert_eq!(AlarmWord2Bit::InterpLength as u32, 1);
    assert_eq!(AlarmWord2Bit::AxisCommand as u32, 2);
    assert_eq!(AlarmWord2Bit::FtcCommand as u32, 3);
    assert_eq!(AlarmWord2Bit::PlcCommand as u32, 4);
    assert_eq!(AlarmWord2Bit::FifoStarvation as u32, 5);
    assert_eq!(AlarmWord2Bit::ImmediateCommand as u32, 6);
    assert_eq!(AlarmWord2Bit::Overspeed as u32, 7);

    assert_eq!(ProcStatus::ACTIVE.bits(), 0x001);
    assert_eq!(ProcStatus::FIFO_DATA.bits(), 0x100);
    assert_eq!(ProcStatus::EXECUTING.bits(), 0x200);
    assert_eq!(frames::MAX_FRAME, 1448);
    assert_eq!(frames::AX_STATUS, 0);
    assert_eq!(frames::AX_VELOCITY, 1);
    assert_eq!(frames::AX_POSITION, 2);
    assert_eq!(frames::AX_FEEDBACK, 4);
    assert_eq!(frames::AX_LATCH, 6);
    assert_eq!(frames::AX_EDGE_LATCH, 7);
}
