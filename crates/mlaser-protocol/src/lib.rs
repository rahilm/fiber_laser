//! MCC100 wire protocol: frame codec, FIFO item encoders, enums, and 28-byte `ManuItem`.

pub mod enums;
pub mod frames;
pub mod manu;

pub use enums::{
    AXIS_ALARM_MASK, AlarmWord1, AlarmWord1Bit, AlarmWord2, AlarmWord2Bit, AxisAlarm, AxisAlarmBit,
    FifoCtrl, Func, MailboxOp, ManuClass, Op, PierceStage, ProcStatus, SysCmd, SysSub, WaitMode,
    ZfState,
};
pub use frames::{
    CrcOrder, DecodedWait, FrameError, HEADER_LEN, MAX_FRAME, Request, Response, crc_ok,
    crc16_modbus, decode_request, decode_response, decode_step, decode_wait, encode_end,
    encode_mark, encode_reg, encode_reg_wait, encode_reg_write, encode_request, encode_request_tx,
    encode_response, encode_response_rx, encode_step, encode_wait, output_bit,
};
pub use manu::{MANU_ITEM_SIZE, ManuItem, sys_cmd};
