//! Peripheral drivers, wire codecs, transports, simulators, and XHC wireless HID pendant.
//! Mirrors `rebuild/rslaser/devices/`.

pub mod autofocus;
pub mod codecs;
pub mod ethercat;
pub mod follower;
pub mod laser;
pub mod modbus_rtu;
pub mod pendant;
pub mod transport;

pub use autofocus::{
    AFSimulator, AutoFocus, CARD_REG_PROPS, CARD_REG_STATUS, CMD_ABS, CMD_HOME, CMD_MOVE, CMD_STOP,
    CONTROL_HELLO, CONTROL_SAVE, CardAutoFocus, N_STATUS as AF_N_STATUS, REG_COMMAND, REG_CONTROL,
    REG_ORIGIN, REG_PROPS as AF_REG_PROPS, REG_STATUS as AF_REG_STATUS,
};
pub use codecs::{
    CodecError, ERR_LENGTH, ERR_SHORT, ERR_SLAVE, EXCEPTION_FLAG, EXT_CARD_MODBUS, FTC61_MODBUS,
    FUNC_BYTES_AT, FUNC_READ_HOLDING, FUNC_TUNNEL, FUNC_TUNNEL_REPLY, FUNC_WRITE_MULTI, Ftc61Codec,
    IPG_RAW, RAYCUS_RAW, RawCodec, RtuCodec, SERIAL_MODBUS, STD_MODBUS, StdModbusCodec,
    encode_std_modbus, join_u32, rtu_crc, rtu_crc_ok, split_u32,
};
pub use ethercat::{EcSimulator, EtherCatBridge, HIGH_OFFSET, REG_PWM_DUTY, REG_PWM_FREQ};
pub use follower::{
    AuxBridgeRegAccess, CMD_CALIBRATE, CMD_CANCEL, CURVE_CHUNK, CalibrationTable, CardRegAccess,
    FollowerModel, FollowerStatus, NetworkFollower, OnBoardFollower, PROP_FIELDS, REG_COMMIT,
    REG_CURVE, REG_CURVE_COUNT, REG_FLAG, STATUS_FIELDS, SUB_CALIBRATE, SUB_FOLLOW,
};
pub use laser::{
    CONTROL_IO, CONTROL_MCC_SERIAL, CONTROL_NET, CONTROL_NONE, CONTROL_PC_SERIAL, EmissionGuardFn,
    IPG_EMISSION_COMMANDS, IPG_QUERY_GUARDED, IPG_SEPARATORS, IpgCommands, IpgLaser, LASER_IPG,
    LASER_RAYCUS, LaserClient, LaserError, LaserSimulator, RaycusCommands, RaycusLaser,
    check_emission, emission_guards_count, ipg_emits, ipg_tokens, raycus_status_ok,
    register_emission_guard, set_emission_guard, unregister_emission_guard,
};
pub use modbus_rtu::{
    DeviceError, ERR_EXCEPTION_BASE, ERR_MISMATCH, ERR_NO_REPLY, OK as RTU_OK, RtuClient,
    RtuSimulator,
};
pub use pendant::{
    FEATURE_LEN, FEATURE_REPORT_ID, FN_KEYMAP, FakeHidDevice, HidDevice, INPUT_LEN,
    INPUT_REPORT_ID, KEY_FN, KEYMAP, PIDS, POOR_RSSI, Pendant, PendantAction, PendantEvent,
    PendantJogController, PendantJogMapper, PendantStatus, RealHidDevice, VID, checksum_ok,
    day_sync_report, decode_input, fid_report, find_pendants, led_mask, make_checksum,
    output_report, raw_reports, utc_day, utc_day_from_unix,
};
pub use transport::{
    DeviceSettings, LoopbackTransport, NetTransport, SERIAL_BAUDS, SerialTransport, Transport,
    TransportError, UdpServer, Validator,
};
