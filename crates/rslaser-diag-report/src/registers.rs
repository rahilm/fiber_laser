//! MCC100 controller monitor register tables (`1000+`, `2000+`, `50000+`, `50200+`,
//! `1050..1052`) matching `rebuild/rslaser/diag/registers.py`.

use rslaser_protocol::frames::{REG_AXIS_RO, REG_STATUS_RO, REG_SYS_RW};
use serde::{Deserialize, Serialize};

pub const N_STATUS_RO: usize = 36;
pub const N_AXES: usize = 5;
pub const N_AXIS_RO: usize = 10;
pub const N_SYS_RW: usize = 26;
pub const N_AXIS_RW: usize = 14;
pub const REG_RUN_INFO: u32 = 1050;
pub const AX_MILEAGE: usize = 6;

pub const AXIS_NAMES: [&str; N_AXES] = ["X", "Y1", "Y2", "W", "Z"];

pub const RO_KEYS: [&str; N_STATUS_RO] = [
    "RORegName_1",
    "RORegName_2",
    "RORegName_3",
    "RORegName_4",
    "RORegName_5",
    "RORegName_6",
    "RORegName_7",
    "RORegName_8",
    "RORegName_9",
    "RORegName_10",
    "RORegName_11",
    "RORegName_12",
    "RORegName_13",
    "RORegName_14",
    "RORegName_15",
    "RORegName_16",
    "RORegName_17",
    "RORegName_18",
    "RORegName_19",
    "RORegName_20",
    "RORegName_21",
    "RORegName_22",
    "RORegName_23",
    "RORegName_24",
    "RORegName_25",
    "RORegName_26",
    "RORegName_27",
    "RORegName_28",
    "RORegName_29",
    "RORegName_30",
    "RORegName_31",
    "RORegName_32",
    "A241105_0",
    "A241105_1",
    "A250516_5",
    "A250516_6",
];

pub const RO_EN: [&str; N_STATUS_RO] = [
    "Program Identification",
    "Program Version",
    "date",
    "time",
    "Input Status",
    "Output Status",
    "Alarm status_1",
    "Alarm status_2",
    "Operating status",
    "AD sampling value",
    "DA1 sampling value",
    "DA2 sampling value",
    "DA3 sampling value",
    "PWM frequency",
    "PWM Duty Cycle",
    "FIFO frame identification",
    "FIFO space margin",
    "FIFO interpolation data configuration",
    "Slave device information",
    "Processing status",
    "Processing position",
    "Expand input status",
    "Expanded output status",
    "Profile Status",
    "Contour Index",
    "Power-on time",
    "Communication time",
    "Light emission time",
    "Dual drive feedback deviation",
    "Sampling encoder configuration",
    "Sampling encoder data length",
    "Parameter status",
    "Wifi",
    "Run Time",
    "PWM(5V) frequency",
    "PWM(5V) Duty Cycle",
];

pub const AXIS_RO_KEYS: [&str; N_AXIS_RO] = [
    "AxisRORegName_1",
    "AxisRORegName_2",
    "AxisRORegName_3",
    "AxisRORegName_4",
    "AxisRORegName_6",
    "AxisRORegName_12",
    "AxisRORegName_7",
    "AxisRORegName_8",
    "AxisRORegName_9",
    "AxisRORegName_10",
];

pub const AXIS_RO_EN: [&str; N_AXIS_RO] = [
    "Status",
    "speed",
    "Pulse position",
    "Encoder position",
    "Stop pulse",
    "Encoder value when stopped",
    "Total mileage",
    "Calculate the cumulative number of pulses",
    "Calculate the cumulative number of encoders",
    "Accumulated pulse number",
];

pub const SYS_RW_KEYS: [&str; N_SYS_RW] = [
    "SystemRWRegName_1",
    "SystemRWRegName_2",
    "SystemRWRegName_3",
    "SystemRWRegName_4",
    "SystemRWRegName_5",
    "SystemRWRegName_6",
    "SystemRWRegName_7",
    "SystemRWRegName_8",
    "SystemRWRegName_9",
    "SystemRWRegName_10",
    "SystemRWRegName_28",
    "RWRegName_4",
    "RWRegName_5",
    "SystemRWRegName_29",
    "SystemRWRegName_30",
    "SystemRWRegName_31",
    "SystemRWRegName_32",
    "SystemRWRegName_34",
    "SystemRWRegName_35",
    "A241009_2",
    "SystemRWRegName_36",
    "SystemRWRegName_37",
    "SystemRWRegName_38",
    "SystemRWRegName_39",
    "SystemRWRegName_40",
    "SystemRWRegName_41",
];

pub const SYS_RW_EN: [&str; N_SYS_RW] = [
    "IP address",
    "Subnet Mask",
    "Default Gateway",
    "Baud rate",
    "spare",
    "Bus cycle",
    "Adjust the axis to enable",
    "DA1 calibration value",
    "DA2 calibration value",
    "DA3 calibration value",
    "Communication timeout",
    "Safety deceleration",
    "Safe speed reduction",
    "Special input configuration",
    "Dual drive configuration",
    "Dual drive tolerance",
    "Dual drive warning time",
    "Coefficient of Precision",
    "Brake closing delay",
    "A241009_2",
    "Input filter time IN1 IN2",
    "Input filter time IN3 IN4",
    "Input filter time IN5 IN6",
    "Input filter time IN7 IN8",
    "Input filter time IN9 IN10",
    "Input filter time IN11 IN12",
];

pub const AXIS_RW_KEYS: [&str; N_AXIS_RW] = [
    "AxisRWRegName_1",
    "AxisRWRegName_3",
    "AxisRWRegName_2",
    "AxisRWRegName_4",
    "AxisRWRegName_5",
    "AxisRWRegName_6",
    "AxisRWRegName_7",
    "AxisRWRegName_8",
    "AxisRWRegName_9",
    "AxisRWRegName_10",
    "AxisRWRegName_11",
    "AxisRWRegName_12",
    "AxisRWRegName_13",
    "AxisRWRegName_14",
];

pub const AXIS_RW_EN: [&str; N_AXIS_RW] = [
    "Configuration parameters",
    "Negative soft limit value",
    "Positive soft limit value",
    "Acceleration",
    "Jerk",
    "Coarse return speed",
    "Fine return speed",
    "Origin offset",
    "spare",
    "Lead",
    "Equivalent command pulse number",
    "Equivalent encoder feedback pulse number",
    "Input Configuration",
    "Output Configuration",
];

/// Reinterpret a 32-bit unsigned register word as signed two's complement.
pub fn s32(v: u32) -> i32 {
    v as i32
}

/// One labeled row displayed in the controller monitor UI or exported in a report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterRow {
    pub address: u32,
    pub key: String,
    pub label: String,
    pub raw: u32,
    pub signed: i32,
    pub hex: String,
}

/// Cached refresh of the controller monitor register banks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControllerSnapshot {
    pub ro: Vec<u32>,
    pub axis_ro: Vec<Vec<u32>>,
    pub sys_rw: Vec<u32>,
    pub axis_rw: Vec<Vec<u32>>,
    pub run_info: [u32; 3],
}

impl Default for ControllerSnapshot {
    fn default() -> Self {
        Self {
            ro: vec![0; N_STATUS_RO],
            axis_ro: vec![vec![0; N_AXIS_RO]; N_AXES],
            sys_rw: Vec::new(),
            axis_rw: Vec::new(),
            run_info: [0; 3],
        }
    }
}

/// Cumulative device uptime and laser-on counters decoded from registers `1050..1052`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRunInfo {
    pub power_on_s: u32,
    pub communication_s: u32,
    pub laser_on_s: u32,
}

fn make_row(address: u32, key: &str, label: String, raw: u32) -> RegisterRow {
    RegisterRow {
        address,
        key: key.to_string(),
        label,
        raw,
        signed: s32(raw),
        hex: format!("0x{raw:08x}"),
    }
}

pub fn status_rows(snapshot: &ControllerSnapshot) -> Vec<RegisterRow> {
    let count = snapshot.ro.len().min(N_STATUS_RO);
    let mut rows = Vec::with_capacity(count);
    for i in 0..count {
        rows.push(make_row(
            REG_STATUS_RO + i as u32,
            RO_KEYS[i],
            RO_EN[i].to_string(),
            snapshot.ro[i],
        ));
    }
    rows
}

pub fn axis_rows(snapshot: &ControllerSnapshot, axis: usize) -> Vec<RegisterRow> {
    if axis >= N_AXES {
        return Vec::new();
    }
    let Some(words) = snapshot.axis_ro.get(axis) else {
        return Vec::new();
    };
    let count = words.len().min(N_AXIS_RO);
    let base = REG_AXIS_RO + 10 * axis as u32;
    let axis_name = AXIS_NAMES[axis];
    let mut rows = Vec::with_capacity(count);
    for k in 0..count {
        rows.push(make_row(
            base + k as u32,
            AXIS_RO_KEYS[k],
            format!("{axis_name}: {}", AXIS_RO_EN[k]),
            words[k],
        ));
    }
    rows
}

pub fn sys_rw_rows(snapshot: &ControllerSnapshot) -> Vec<RegisterRow> {
    let count = snapshot.sys_rw.len().min(N_SYS_RW);
    let mut rows = Vec::with_capacity(count);
    for i in 0..count {
        rows.push(make_row(
            REG_SYS_RW + 2 * i as u32,
            SYS_RW_KEYS[i],
            SYS_RW_EN[i].to_string(),
            snapshot.sys_rw[i],
        ));
    }
    rows
}

pub fn run_info_from_snapshot(snapshot: &ControllerSnapshot) -> DeviceRunInfo {
    DeviceRunInfo {
        power_on_s: snapshot.run_info[0],
        communication_s: snapshot.run_info[1],
        laser_on_s: snapshot.run_info[2],
    }
}
