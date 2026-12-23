//! MCC100 card start-up parameter download, fast-status map, and servo-info constants.
//! Mirrors `rebuild/rslaser/controller/startup.py`.

use rslaser_protocol::frames as F;

pub const FAST_MAP_REG: u32 = 60000;
pub const FAST_LEN_MAX: usize = 144;
pub const FIFO_CAPACITY_REG: u32 = 1032;
pub const FIFO_CAPACITY_DEFAULT: u32 = 65000;
pub const SERVO_INFO_COUNT: u16 = 0x80;

/// The 120 register numbers FUN_1003ee50 lists.
pub fn default_fast_map() -> Vec<u16> {
    let mut regs = Vec::with_capacity(120);
    for top in (2020u16..2120).step_by(20) {
        for r in ((top - 20)..top).step_by(2) {
            regs.push(r);
        }
    }
    for top in (50228u16..50428).step_by(40) {
        for r in ((top - 28)..top).step_by(2) {
            regs.push(r);
        }
    }
    regs
}

pub fn pack_fast_map(regs: &[u16]) -> Vec<u32> {
    let mut out = Vec::with_capacity(regs.len().div_ceil(2));
    for chunk in regs.chunks(2) {
        let mut w = chunk[0] as u32;
        if chunk.len() > 1 {
            w |= (chunk[1] as u32) << 16;
        }
        out.push(w);
    }
    out
}

pub fn unpack_fast_map(words: &[u32]) -> Vec<u16> {
    let mut regs = Vec::with_capacity(words.len() * 2);
    for &w in words {
        regs.push((w & 0xFFFF) as u16);
        regs.push(((w >> 16) & 0xFFFF) as u16);
    }
    while regs.last() == Some(&0) {
        regs.pop();
    }
    regs
}

#[derive(Debug, Clone)]
pub struct AxisDownload {
    pub negative_type: u32,
    pub forward_type: u32,
    pub zero_type: u32,
    pub word_bc64: u32,
    pub sample_type: u32,
    pub go_origin_dir: u32,
    pub second_home: bool,
    pub z_phase: bool,
    pub reverse: bool,
    pub encoder_reverse: bool,
    pub rotating: bool,
    pub flag_bc75: bool,
    pub flag_bc76: bool,
    pub flag_bc77: bool,
    pub soft_max_len: f64,
    pub acceleration: f64,
    pub word4: f64,
    pub fast_speed: f64,
    pub second_speed: f64,
    pub return_length: f64,
    pub lead: f64,
    pub ppr: i32,
    pub negative_input: u32,
    pub forward_input: u32,
    pub origin_input: u32,
    pub brake_output: u32,
}

impl Default for AxisDownload {
    fn default() -> Self {
        Self {
            negative_type: 0,
            forward_type: 0,
            zero_type: 0,
            word_bc64: 0,
            sample_type: 1,
            go_origin_dir: 0,
            second_home: false,
            z_phase: false,
            reverse: false,
            encoder_reverse: false,
            rotating: false,
            flag_bc75: false,
            flag_bc76: true,
            flag_bc77: false,
            soft_max_len: 1000.0,
            acceleration: 20000.0,
            word4: 200000.0,
            fast_speed: 30.0,
            second_speed: 20.0,
            return_length: 10.0,
            lead: 100.0,
            ppr: 10000,
            negative_input: 0,
            forward_input: 0,
            origin_input: 0,
            brake_output: 0,
        }
    }
}

impl AxisDownload {
    pub fn limits_word(&self) -> u32 {
        let mut v = ((((self.go_origin_dir * 2 | self.sample_type) * 2 | self.word_bc64) * 2
            | self.zero_type)
            * 2
            | self.forward_type)
            * 2;
        v |= 0x400 * u32::from(self.rotating)
            | 0x200 * u32::from(self.encoder_reverse)
            | 0x100 * u32::from(self.reverse)
            | 0x80 * u32::from(self.z_phase)
            | 0x40 * u32::from(self.second_home)
            | 0x40000 * u32::from(self.flag_bc77)
            | 0x20000 * u32::from(self.flag_bc76)
            | 0x10000 * u32::from(self.flag_bc75);
        v | self.negative_type
    }

    pub fn block(&self, ppm: i32) -> Vec<u32> {
        let f = F::ftol;
        let ppm_f = ppm as f64;
        let (s1, s2) = if self.go_origin_dir == 0 {
            (f(ppm_f * -0.5), f(self.soft_max_len * ppm_f))
        } else {
            (f(-(self.soft_max_len * ppm_f)), f(ppm_f * 0.5))
        };
        let ports = ((self.origin_input << 8) | self.forward_input) << 8 | self.negative_input;
        vec![
            self.limits_word(),
            s1 as u32,
            s2 as u32,
            f(self.acceleration) as u32,
            f(self.word4) as u32,
            f(ppm_f * self.fast_speed) as u32,
            f(ppm_f * self.second_speed) as u32,
            f(ppm_f * self.return_length) as u32,
            0,
            f(ppm_f * self.lead) as u32,
            self.ppr as u32,
            self.ppr as u32,
            ports,
            self.brake_output,
        ]
    }
}

#[derive(Debug, Clone)]
pub struct CardParameters {
    pub dual_drive: bool,
    pub dual_slave_axis: u32,
    pub y_axis: u32,
    pub dual_tolerance: u32,
    pub dual_alarm_time: u32,
    pub brake_time: u32,
    pub axes: Vec<AxisDownload>,
    pub ppm: i32,
    pub max_acc: f64,
    pub zf_type: u32,
}

impl Default for CardParameters {
    fn default() -> Self {
        Self {
            dual_drive: false,
            dual_slave_axis: 2,
            y_axis: 1,
            dual_tolerance: 2000,
            dual_alarm_time: 1000,
            brake_time: 500,
            axes: vec![AxisDownload::default(); F::N_AXES],
            ppm: 1000,
            max_acc: 20000.0,
            zf_type: 0,
        }
    }
}

/// Build `(reg, words)` download sequence (excluding the original's 59500 licensing challenge).
pub fn download_requests(params: &CardParameters) -> Vec<(u32, Vec<u32>)> {
    let mut out = Vec::new();
    let dual = if params.dual_drive {
        (params.dual_slave_axis << 8) | params.y_axis
    } else {
        0
    };
    out.push((
        F::REG_SYS_RW + 2 * 14,
        vec![dual, params.dual_tolerance, params.dual_alarm_time],
    ));
    out.push((
        F::REG_SYS_RW + 2 * 17,
        vec![params.ppm as u32, params.brake_time],
    ));
    for (a, ax) in params.axes.iter().take(F::N_AXES).enumerate() {
        out.push((F::REG_AXIS_RW + 40 * a as u32, ax.block(params.ppm)));
    }
    out.push((F::REG_CONTROL, vec![F::CONTROL_APPLY]));
    out
}
