//! Capacitive height follower ("ZF"), calibration table (`Help/calib.csv`), and physics stub.
//! Mirrors `rebuild/rslaser/devices/follower.py`.

use rslaser_supervisor::{CardHandle, ControllerError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

pub const REG_STATUS: u32 = 10000;
pub const N_STATUS: u16 = 18;
pub const REG_PROPS: u32 = 11000;
pub const N_PROPS: u16 = 41;
pub const REG_FLAG: u32 = 10004;
pub const REG_ZORIGIN: u32 = 309;
pub const REG_MAILBOX: u32 = 101;
pub const REG_COMMIT: u32 = 150;
pub const COMMIT_SAVE: u32 = 9999;
pub const COMMIT_FACTORY: u32 = 5555;
pub const CMD_CALIBRATE: u32 = 107;
pub const CMD_CANCEL: u32 = 101;
pub const REG_CURVE_COUNT: u32 = 12000;
pub const REG_CURVE: u32 = 12002;
pub const CURVE_CHUNK: u16 = 200;
pub const SUB_FOLLOW: u32 = 4;
pub const SUB_CALIBRATE: u32 = 7;

pub const STATUS_FIELDS: &[(&str, f64)] = &[
    ("info", 1.0),
    ("alarm", 1.0),
    ("run_status", 1.0),
    ("run_command", 1.0),
    ("signal_strength", 1.0),
    ("signal_height_mm", 0.001),
    ("axis_position_mm", 0.001),
    ("speed", 0.1),
    ("follow_error", 1.0),
    ("follow_time", 1.0),
    ("plate_coordinate_mm", 0.001),
    ("realtime_signal", 1.0),
    ("signal_compensation", 1.0),
    ("soft_lower_limit_mm", 0.001),
    ("edge_seek_samples", 1.0),
    ("edge_seek_max_dev_point", 1.0),
    ("last_edge_seek_pos_mm", 0.001),
    ("signal_fluctuation", 1.0),
];

pub const PROP_FIELDS: &[(usize, &str, f64)] = &[
    (0, "empty_move_speed", 1.0),
    (1, "acceleration", 1.0),
    (2, "acceleration_time", 1000.0),
    (3, "follow_tolerance", 1000.0),
    (4, "drill_tolerance", 1000.0),
    (5, "home_on_power_up", 1.0),
    (6, "home_fast_speed", 1.0),
    (7, "home_fine_speed", 1.0),
    (8, "origin_offset", 10.0),
    (9, "calibration_height", 10.0),
    (10, "calibration_coarse_speed", 1.0),
    (11, "calibration_fine_speed", 1.0),
    (12, "calibration_decel_signal_change", 1.0),
    (13, "signal_variation_coefficient", 1.0),
    (14, "max_signal_deviation", 1.0),
    (15, "soft_low_limit_1", 1000.0),
    (16, "soft_low_limit_2", 1000.0),
    (17, "max_effective_signal", 1.0),
    (18, "touch_sheet_alarm_signal", 1.0),
    (19, "empty_move_touch_saturation", 1.0),
    (20, "touch_alarm_delay", 1.0),
    (21, "empty_move_touch_delay", 1.0),
    (22, "drill_touch_delay", 1.0),
    (23, "capacitance_abnormal_threshold", 1.0),
    (24, "follow_error_alarm_height", 1000.0),
    (25, "follow_error_alarm_delay", 1.0),
    (26, "alarm_keep_time", 1.0),
    (27, "signal_filter_factor", 1.0),
    (28, "touch_auto_lift", 1.0),
    (29, "zero_signal_alarm", 1.0),
    (30, "dynamic_signal_correction", 1.0),
    (31, "signal_compensation_enable", 1.0),
    (32, "signal_filter_factor_2", 1.0),
    (33, "follow_kp", 1.0),
    (34, "follow_ki", 1.0),
    (35, "follow_lowpass", 1.0),
    (36, "follow_integral_saturation", 1.0),
    (37, "follow_decel_time", 1.0),
    (38, "follow_sensitivity", 1.0),
    (40, "fluctuation_alarm_threshold", 1.0),
];

/// Abstract register access implemented by the sealed [`CardHandle`].
pub trait CardRegAccess: Send + Sync {
    fn read_reg(&self, addr: u32) -> Result<u32, ControllerError>;
    fn read_regs(&self, addr: u32, count: u16) -> Result<Vec<u32>, ControllerError>;
    fn write_reg(&self, addr: u32, value: u32) -> Result<(), ControllerError>;
    fn write_regs(&self, addr: u32, values: &[u32]) -> Result<(), ControllerError>;
    fn command(&self, words: &[u32]) -> Result<(), ControllerError>;
    fn write_bytes_at(&self, addr: u32, data: &[u8]) -> Result<(), ControllerError>;
}

impl CardRegAccess for CardHandle {
    fn read_reg(&self, addr: u32) -> Result<u32, ControllerError> {
        CardHandle::read_reg(self, addr)
    }
    fn read_regs(&self, addr: u32, count: u16) -> Result<Vec<u32>, ControllerError> {
        CardHandle::read_regs(self, addr, count)
    }
    fn write_reg(&self, addr: u32, value: u32) -> Result<(), ControllerError> {
        CardHandle::write_reg(self, addr, value)
    }
    fn write_regs(&self, addr: u32, values: &[u32]) -> Result<(), ControllerError> {
        CardHandle::write_regs(self, addr, values)
    }
    fn command(&self, words: &[u32]) -> Result<(), ControllerError> {
        CardHandle::command(self, words)
    }
    fn write_bytes_at(&self, addr: u32, data: &[u8]) -> Result<(), ControllerError> {
        CardHandle::write_bytes_at(self, addr, data)
    }
}

fn hal_err_to_ctrl(err: rslaser_hal::HalError) -> ControllerError {
    ControllerError::new(err.to_string(), -1)
}

/// Adapter implementing [`CardRegAccess`] over any `Arc<Mutex<dyn AuxRegisterBridge>>`,
/// allowing height followers and autofocus modules to operate generically over `rslaser-hal`.
pub struct AuxBridgeRegAccess {
    bridge: std::sync::Arc<parking_lot::Mutex<dyn rslaser_hal::AuxRegisterBridge>>,
}

impl AuxBridgeRegAccess {
    pub fn new(
        bridge: std::sync::Arc<parking_lot::Mutex<dyn rslaser_hal::AuxRegisterBridge>>,
    ) -> Self {
        Self { bridge }
    }

    pub fn from_bridge<B: rslaser_hal::AuxRegisterBridge + 'static>(bridge: B) -> Self {
        Self {
            bridge: std::sync::Arc::new(parking_lot::Mutex::new(bridge)),
        }
    }

    pub fn inner(&self) -> &std::sync::Arc<parking_lot::Mutex<dyn rslaser_hal::AuxRegisterBridge>> {
        &self.bridge
    }
}

impl Clone for AuxBridgeRegAccess {
    fn clone(&self) -> Self {
        Self {
            bridge: std::sync::Arc::clone(&self.bridge),
        }
    }
}

impl CardRegAccess for AuxBridgeRegAccess {
    fn read_reg(&self, addr: u32) -> Result<u32, ControllerError> {
        let vals = self
            .bridge
            .lock()
            .read_regs(addr, 1)
            .map_err(hal_err_to_ctrl)?;
        vals.first()
            .copied()
            .ok_or_else(|| ControllerError::new("short register read", -1))
    }

    fn read_regs(&self, addr: u32, count: u16) -> Result<Vec<u32>, ControllerError> {
        self.bridge
            .lock()
            .read_regs(addr, count)
            .map_err(hal_err_to_ctrl)
    }

    fn write_reg(&self, addr: u32, value: u32) -> Result<(), ControllerError> {
        self.bridge
            .lock()
            .write_regs(addr, &[value])
            .map_err(hal_err_to_ctrl)
    }

    fn write_regs(&self, addr: u32, values: &[u32]) -> Result<(), ControllerError> {
        self.bridge
            .lock()
            .write_regs(addr, values)
            .map_err(hal_err_to_ctrl)
    }

    fn command(&self, words: &[u32]) -> Result<(), ControllerError> {
        let Some(&op) = words.first() else {
            return Ok(());
        };
        self.bridge
            .lock()
            .send_aux_op(op, &words[1..])
            .map(|_| ())
            .map_err(hal_err_to_ctrl)
    }

    fn write_bytes_at(&self, addr: u32, data: &[u8]) -> Result<(), ControllerError> {
        let mut params = Vec::with_capacity(1 + data.len());
        params.push(addr);
        params.extend(data.iter().map(|&b| b as u32));
        self.bridge
            .lock()
            .send_aux_op(0x26, &params)
            .map(|_| ())
            .map_err(hal_err_to_ctrl)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowerStatus {
    pub raw: Vec<u32>,
}

impl Default for FollowerStatus {
    fn default() -> Self {
        Self {
            raw: vec![0; N_STATUS as usize],
        }
    }
}

impl FollowerStatus {
    pub fn value(&self, name: &str) -> Option<f64> {
        STATUS_FIELDS
            .iter()
            .position(|(n, _)| *n == name)
            .and_then(|i| Some(self.raw.get(i).copied()? as i32 as f64 * STATUS_FIELDS[i].1))
    }

    pub fn homed(&self) -> bool {
        (self.raw.get(2).copied().unwrap_or(0) & 0x8000_0000) != 0
    }

    pub fn calibration_grade(&self) -> &'static str {
        match self.raw.get(2).copied().unwrap_or(0) & 0xFF {
            0x10 => "excellent",
            0x11 => "good",
            0x12 => "bad",
            _ => "not done",
        }
    }

    pub fn calibrating(&self) -> bool {
        self.raw.get(3).copied().unwrap_or(0) == CMD_CALIBRATE
    }

    /// FUN_100394b0 as it really behaves: bit 15 of register 10004.
    pub fn flag(&self) -> bool {
        (self
            .raw
            .get((REG_FLAG - REG_STATUS) as usize)
            .copied()
            .unwrap_or(0)
            & 0x8000)
            != 0
    }
}

pub struct OnBoardFollower<C: CardRegAccess> {
    pub card: C,
}

impl<C: CardRegAccess> OnBoardFollower<C> {
    pub fn new(card: C) -> Self {
        Self { card }
    }

    pub fn read_status(&self) -> Result<Vec<u32>, ControllerError> {
        self.card.read_regs(REG_STATUS, N_STATUS)
    }

    pub fn status(&self) -> Result<FollowerStatus, ControllerError> {
        Ok(FollowerStatus {
            raw: self.read_status()?,
        })
    }

    pub fn read_props(&self) -> Result<Vec<u32>, ControllerError> {
        self.card.read_regs(REG_PROPS, N_PROPS)
    }

    /// Reproduces `syncReadZFReg` quirk: `(r[0] << 16) + 2`.
    pub fn read_reg32(&self, addr: u32) -> Result<u32, ControllerError> {
        let r = self.card.read_regs(addr, 2)?;
        let r0 = r.first().copied().unwrap_or(0);
        Ok((r0.wrapping_shl(16)).wrapping_add(2))
    }

    pub fn flag_10004(&self) -> Result<bool, ControllerError> {
        Ok((self.read_reg32(REG_FLAG)? & 0x8000_0000) != 0)
    }

    pub fn follow(&self, enable: bool, height: i32) -> Result<(), ControllerError> {
        self.card.command(&[
            rslaser_protocol::Op::Follow as u32,
            SUB_FOLLOW,
            u32::from(enable),
            height as u32,
        ])
    }

    pub fn signal_correction(&self) -> Result<(), ControllerError> {
        self.card
            .command(&[rslaser_protocol::Op::Follow as u32, SUB_CALIBRATE])
    }

    pub fn calibrate(&self) -> Result<(), ControllerError> {
        self.card.write_reg(REG_MAILBOX, CMD_CALIBRATE)
    }

    pub fn cancel_calibration(&self) -> Result<(), ControllerError> {
        self.card.write_reg(REG_MAILBOX, CMD_CANCEL)
    }

    pub fn servo_calibrate(&self, value: i32) -> Result<(), ControllerError> {
        self.card
            .write_regs(REG_MAILBOX, &[CMD_CALIBRATE, (value * 10) as u32])
    }

    pub fn props(&self) -> Result<BTreeMap<String, f64>, ControllerError> {
        let raw = self.read_props()?;
        let mut out = BTreeMap::new();
        for &(i, name, scale) in PROP_FIELDS {
            if let Some(&v) = raw.get(i) {
                out.insert(name.to_string(), (v as i32) as f64 / scale);
            }
        }
        Ok(out)
    }

    pub fn write_prop(
        &self,
        idx: u32,
        raw_value: i32,
        commit: bool,
    ) -> Result<(), ControllerError> {
        self.card.write_reg(REG_PROPS + 2 * idx, raw_value as u32)?;
        if commit {
            self.card.write_reg(REG_COMMIT, COMMIT_SAVE)?;
        }
        Ok(())
    }

    pub fn factory_reset(&self) -> Result<(), ControllerError> {
        self.card.write_reg(REG_COMMIT, COMMIT_FACTORY)
    }

    pub fn read_calibration_curve(&self) -> Result<CalibrationTable, ControllerError> {
        let n = self.card.read_reg(REG_CURVE_COUNT)? as usize;
        let total = 2 * n + 2;
        let mut words: Vec<u32> = Vec::with_capacity(total);
        while words.len() < total {
            let k = (CURVE_CHUNK as usize).min(total - words.len()) as u16;
            let part = self.card.read_regs(REG_CURVE + words.len() as u32, k)?;
            if part.is_empty() {
                break;
            }
            words.extend_from_slice(&part);
        }
        if words.len() < 2 {
            return Ok(CalibrationTable::default());
        }
        let mut pairs = Vec::with_capacity(words.len() / 2);
        let mut i = 0;
        while i + 1 < words.len() {
            pairs.push(((words[i] as i32) as i64, (words[i + 1] as i32) as i64));
            i += 2;
        }
        Ok(CalibrationTable {
            reference: pairs[0].0,
            reference_b: pairs[0].1,
            points: pairs[1..].to_vec(),
        })
    }

    pub fn download(&self, addr: u32, data: &[u8], chunk: usize) -> Result<(), ControllerError> {
        let step = chunk.max(1);
        for (idx, part) in data.chunks(step).enumerate() {
            self.card.write_bytes_at(addr + (idx * step) as u32, part)?;
        }
        Ok(())
    }
}

/// `Help/calib.csv` table: header `(reference, reference_b)` followed by `(height_um, raw)`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CalibrationTable {
    pub reference: i64,
    pub points: Vec<(i64, i64)>,
    pub reference_b: i64,
}

impl CalibrationTable {
    pub fn parse(text: &str) -> Self {
        let mut rows = Vec::new();
        for line in text.lines() {
            let parts: Vec<&str> = line.split(',').map(str::trim).collect();
            if parts.len() >= 2
                && let (Ok(a), Ok(b)) = (parts[0].parse::<i64>(), parts[1].parse::<i64>())
            {
                rows.push((a, b));
            }
        }
        if rows.is_empty() {
            return Self::default();
        }
        Self {
            reference: rows[0].0,
            reference_b: rows[0].1,
            points: rows[1..].to_vec(),
        }
    }

    pub fn load(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Ok(Self::parse(&text))
    }

    pub fn dumps(&self) -> String {
        let mut out = format!("{}, {}\r\n", self.reference, self.reference_b);
        for &(h, r) in &self.points {
            out.push_str(&format!("{h}, {r}\r\n"));
        }
        out
    }

    pub fn save(&self, path: impl AsRef<Path>) -> std::io::Result<()> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("csv.tmp");
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(self.dumps().as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, path)
    }

    pub fn height_for(&self, raw: i64) -> Option<f64> {
        let mut map = BTreeMap::<i64, i64>::new();
        for &(h, r) in &self.points {
            map.insert(r, h);
        }
        let pts: Vec<(i64, i64)> = map.into_iter().collect();
        if pts.len() < 2 {
            return None;
        }
        let ((r0, h0), (r1, h1)) = if raw <= pts[0].0 {
            (pts[0], pts[1])
        } else if raw >= pts[pts.len() - 1].0 {
            (pts[pts.len() - 2], pts[pts.len() - 1])
        } else {
            let mut chosen = (pts[0], pts[1]);
            for w in pts.windows(2) {
                if w[0].0 <= raw && raw <= w[1].0 {
                    chosen = (w[0], w[1]);
                    break;
                }
            }
            chosen
        };
        if r1 == r0 {
            Some(h0 as f64)
        } else {
            Some(h0 as f64 + (h1 - h0) as f64 * (raw - r0) as f64 / (r1 - r0) as f64)
        }
    }
}

/// Stand-alone network follower (`ZFIP:ZFPort`, `CStdModbus`, unused in this build).
pub struct NetworkFollower {
    pub host: String,
    pub port: u16,
    pub timeout_ms: u32,
}

impl NetworkFollower {
    pub fn new(host: impl Into<String>, port: u16, timeout_ms: u32) -> Self {
        Self {
            host: host.into(),
            port,
            timeout_ms,
        }
    }
}

/// Physics stub mapping height (µm) to simulated raw capacitance.
#[derive(Debug, Clone)]
pub struct FollowerModel {
    pub table: CalibrationTable,
    pub height_um: i64,
    pub following: bool,
    pub target: i64,
    pub calibrating: bool,
    pub calibrated: bool,
}

impl Default for FollowerModel {
    fn default() -> Self {
        let pts = (0..4400)
            .step_by(200)
            .map(|h| {
                (
                    h as i64,
                    406507 + (5800.0 * (1.0 - 1.0 / (1.0 + h as f64 / 300.0))) as i64,
                )
            })
            .collect();
        Self {
            table: CalibrationTable {
                reference: 413023,
                points: pts,
                reference_b: 0,
            },
            height_um: 1000,
            following: false,
            target: 0,
            calibrating: false,
            calibrated: false,
        }
    }
}

impl FollowerModel {
    pub fn raw(&self) -> i64 {
        let mut pts = self.table.points.clone();
        pts.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        if pts.is_empty() {
            return 0;
        }
        let h = self.height_um;
        for w in pts.windows(2) {
            let (h0, r0) = w[0];
            let (h1, r1) = w[1];
            if h0 <= h && h <= h1 {
                let denom = (h1 - h0).max(1) as f64;
                return (r0 as f64 + (r1 - r0) as f64 * (h - h0) as f64 / denom) as i64;
            }
        }
        if h > pts[pts.len() - 1].0 {
            pts[pts.len() - 1].1
        } else {
            pts[0].1
        }
    }
}
