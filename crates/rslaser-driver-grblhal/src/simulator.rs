//! Deterministic in-memory `grblHAL` machine simulator driven by [`SimStreamTransport`] and [`Clock`].

use crate::compiler::resolve_arc_center;
use crate::protocol::{
    GRBL_DEFAULT_MAX_S, GRBL_DEFAULT_PLANNER_BLOCKS, GRBL_DEFAULT_RX_BYTES, GrblState,
    GrblStatusReport, RT_CYCLE_START, RT_FEED_HOLD, RT_JOG_CANCEL, RT_SOFT_RESET, RT_STATUS_QUERY,
    arc_sweep_rad, exact_int, parse_gcode_words, strip_gcode_comments,
};
use parking_lot::Mutex;
use rslaser_hal::{
    Clock, MachineProfile, SimBackend, SimStepper, SimStreamTransport, StreamTransport,
};
use std::any::Any;
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

/// Read-only inspection snapshot of [`GrblHalSimulator`] state for deterministic tests.
#[derive(Debug, Clone, PartialEq)]
pub struct GrblSimSnapshot {
    pub state: GrblState,
    pub pos_mm: [f64; 3],
    pub spindle_s: f64,
    pub active_spindle_s: f64,
    pub emitting: bool,
    pub spindle_mode: u8, // 0=M5, 3=M3, 4=M4
    pub outputs: BTreeMap<u32, bool>,
    pub alarm_code: Option<u32>,
    pub homed: bool,
    pub laser_mode_s32: bool,
    pub rx_bytes_used: usize,
    pub rx_buffer_capacity: usize,
    pub peak_rx_bytes: usize,
    pub rx_overflow_count: u64,
    pub planner_len: usize,
    pub reset_count: u64,
    pub feed_hold_count: u64,
    pub jog_cancel_count: u64,
    pub lines_executed: u64,
    pub drop_responses: bool,
    pub door_open: bool,
}

#[derive(Debug, Clone)]
enum BlockKind {
    Line {
        start: [f64; 3],
        end: [f64; 3],
    },
    Arc {
        center: [f64; 2],
        radius: f64,
        a0: f64,
        sweep: f64,
        z_start: f64,
        z_end: f64,
    },
    Dwell,
    Home {
        start: [f64; 3],
        mask: [bool; 3],
    },
}

#[derive(Debug, Clone)]
struct PlannerBlock {
    kind: BlockKind,
    duration_s: f64,
    elapsed_s: f64,
    feed_mm_min: f64,
    s_val: f64,
    is_rapid: bool,
    is_jog: bool,
    is_home: bool,
    spindle_mode: u8,
}

struct SimInner {
    dev: Option<SimStreamTransport>,
    clock: Option<Arc<dyn Clock>>,
    state: GrblState,
    pos_mm: [f64; 3],
    wco_mm: [f64; 3],
    abs_mode: bool,
    unit_scale: f64,
    motion_mode: i64,
    feed_mm_min: f64,
    current_feed_mm_min: f64,
    spindle_mode: u8, // 0=M5, 3=M3, 4=M4
    spindle_s: f64,
    active_spindle_s: f64,
    emitting: bool,
    homed: bool,
    alarm_code: Option<u32>,
    door_open: bool,
    drop_responses: bool,
    settings: BTreeMap<u32, f64>,
    outputs: BTreeMap<u32, bool>,
    rx_buffer_capacity: usize,
    planner_capacity: usize,
    partial_line: Vec<u8>,
    overflow_discard: bool,
    rx_queue: VecDeque<(String, usize)>,
    rx_queue_bytes: usize,
    peak_rx_bytes: usize,
    rx_overflow_count: u64,
    planner: VecDeque<PlannerBlock>,
    reset_count: u64,
    feed_hold_count: u64,
    jog_cancel_count: u64,
    lines_executed: u64,
}

impl SimInner {
    fn new(profile: &MachineProfile) -> Self {
        let mut settings = BTreeMap::new();
        let laser_mode = profile
            .driver_params
            .get("laser_mode_s32")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let max_s = profile
            .driver_params
            .get("max_s_value")
            .and_then(|v| match v {
                toml::Value::Float(f) => Some(*f),
                toml::Value::Integer(i) => Some(*i as f64),
                _ => None,
            })
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(GRBL_DEFAULT_MAX_S);
        let rx_cap = profile
            .driver_params
            .get("rx_buffer_bytes")
            .and_then(|v| v.as_integer())
            .filter(|v| *v > 0)
            .map(|v| v as usize)
            .unwrap_or(GRBL_DEFAULT_RX_BYTES);

        settings.insert(30, max_s);
        settings.insert(31, 0.0);
        settings.insert(32, if laser_mode { 1.0 } else { 0.0 });
        settings.insert(100, 80.0);
        settings.insert(101, 80.0);
        settings.insert(102, 400.0);
        settings.insert(110, 6000.0);
        settings.insert(111, 6000.0);
        settings.insert(112, 1000.0);
        settings.insert(130, profile.work_area_mm[0].max(1.0));
        settings.insert(131, profile.work_area_mm[1].max(1.0));
        settings.insert(132, profile.work_area_mm[2].max(1.0));

        Self {
            dev: None,
            clock: None,
            state: GrblState::Idle,
            pos_mm: [0.0; 3],
            wco_mm: [0.0; 3],
            abs_mode: true,
            unit_scale: 1.0,
            motion_mode: 0,
            feed_mm_min: 1000.0,
            current_feed_mm_min: 0.0,
            spindle_mode: 0,
            spindle_s: 0.0,
            active_spindle_s: 0.0,
            emitting: false,
            homed: false,
            alarm_code: None,
            door_open: false,
            drop_responses: false,
            settings,
            outputs: BTreeMap::new(),
            rx_buffer_capacity: rx_cap,
            planner_capacity: GRBL_DEFAULT_PLANNER_BLOCKS,
            partial_line: Vec::new(),
            overflow_discard: false,
            rx_queue: VecDeque::new(),
            rx_queue_bytes: 0,
            peak_rx_bytes: 0,
            rx_overflow_count: 0,
            planner: VecDeque::new(),
            reset_count: 0,
            feed_hold_count: 0,
            jog_cancel_count: 0,
            lines_executed: 0,
        }
    }

    fn rx_bytes_used(&self) -> usize {
        self.rx_queue_bytes + self.partial_line.len()
    }

    fn emit_raw(&mut self, text: &str) {
        if self.drop_responses {
            return;
        }
        if let Some(dev) = self.dev.as_mut() {
            let _ = dev.write_priority_halt(text.as_bytes());
        }
    }

    fn format_status(&self) -> String {
        let blocks_avail = self.planner_capacity.saturating_sub(self.planner.len());
        let rx_avail = self.rx_buffer_capacity.saturating_sub(self.rx_bytes_used());
        let mut pins = String::new();
        if self.door_open {
            pins.push('D');
        }
        if self.alarm_code == Some(1) {
            pins.push('X');
        }
        let report = GrblStatusReport {
            state: self.state.clone(),
            mpos: Some(self.pos_mm),
            wpos: None,
            wco: Some(self.wco_mm),
            feed_mm_min: Some(self.current_feed_mm_min),
            spindle_s: Some(if self.emitting {
                self.active_spindle_s
            } else {
                0.0
            }),
            planner_blocks_avail: Some(blocks_avail),
            rx_bytes_avail: Some(rx_avail),
            pins,
            overrides: Some([100.0, 100.0, 100.0]),
        };
        format!("{}\r\n", report.format_wire())
    }

    fn handle_rt_byte(&mut self, b: u8) {
        match b {
            RT_STATUS_QUERY => {
                let s = self.format_status();
                self.emit_raw(&s);
            }
            RT_FEED_HOLD => {
                self.feed_hold_count += 1;
                if matches!(self.state, GrblState::Run | GrblState::Jog) {
                    self.state = GrblState::Hold(0);
                }
                self.emitting = false;
                self.active_spindle_s = 0.0;
                self.current_feed_mm_min = 0.0;
            }
            RT_CYCLE_START => {
                if matches!(self.state, GrblState::Hold(_)) && !self.door_open {
                    if let Some(front) = self.planner.front() {
                        self.state = if front.is_jog {
                            GrblState::Jog
                        } else if front.is_home {
                            GrblState::Home
                        } else {
                            GrblState::Run
                        };
                    } else {
                        self.state = GrblState::Idle;
                    }
                }
            }
            RT_JOG_CANCEL => {
                self.jog_cancel_count += 1;
                if matches!(self.state, GrblState::Jog) {
                    self.planner.retain(|b| !b.is_jog);
                    if self.planner.is_empty() {
                        self.state = GrblState::Idle;
                    }
                    self.emitting = false;
                    self.active_spindle_s = 0.0;
                    self.current_feed_mm_min = 0.0;
                }
            }
            RT_SOFT_RESET => {
                self.reset_count += 1;
                self.planner.clear();
                self.rx_queue.clear();
                self.rx_queue_bytes = 0;
                self.partial_line.clear();
                self.overflow_discard = false;
                self.spindle_mode = 0;
                self.spindle_s = 0.0;
                self.active_spindle_s = 0.0;
                self.emitting = false;
                self.current_feed_mm_min = 0.0;
                self.alarm_code = None;
                self.state = if self.door_open {
                    GrblState::Door(0)
                } else {
                    GrblState::Idle
                };
                self.emit_raw("[MSG:Reset to continue]\r\nGrblHAL 1.1f ['$' for help]\r\n");
            }
            _ => {}
        }
    }

    fn ingest_bytes(&mut self, incoming: &[u8]) {
        for &b in incoming {
            if matches!(
                b,
                RT_STATUS_QUERY | RT_FEED_HOLD | RT_CYCLE_START | RT_JOG_CANCEL | RT_SOFT_RESET
            ) {
                self.handle_rt_byte(b);
                continue;
            }
            if b == b'\r' {
                continue;
            }
            if self.overflow_discard {
                if b == b'\n' {
                    self.overflow_discard = false;
                }
                continue;
            }
            if self.rx_bytes_used() + 1 > self.rx_buffer_capacity {
                self.rx_overflow_count += 1;
                self.partial_line.clear();
                if b != b'\n' {
                    self.overflow_discard = true;
                }
                self.emit_raw("error:11\r\n");
                continue;
            }
            self.partial_line.push(b);
            let used = self.rx_bytes_used();
            if used > self.peak_rx_bytes {
                self.peak_rx_bytes = used;
            }
            if b == b'\n' {
                let raw_bytes = std::mem::take(&mut self.partial_line);
                let wire_len = raw_bytes.len();
                let line = String::from_utf8_lossy(&raw_bytes)
                    .trim_end_matches('\n')
                    .trim()
                    .to_string();
                self.rx_queue_bytes += wire_len;
                self.rx_queue.push_back((line, wire_len));
            }
        }
    }

    fn planner_end_pos(&self) -> [f64; 3] {
        for blk in self.planner.iter().rev() {
            match &blk.kind {
                BlockKind::Line { end, .. } => return *end,
                BlockKind::Arc {
                    center,
                    radius,
                    a0,
                    sweep,
                    z_end,
                    ..
                } => {
                    let a1 = a0 + sweep;
                    return [
                        center[0] + radius * a1.cos(),
                        center[1] + radius * a1.sin(),
                        *z_end,
                    ];
                }
                BlockKind::Home { .. } => return [0.0, 0.0, 0.0],
                BlockKind::Dwell => continue,
            }
        }
        self.pos_mm
    }

    fn line_needs_planner(line: &str) -> bool {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return false;
        }
        if trimmed.starts_with("$J=") || matches!(trimmed, "$H" | "$HX" | "$HY" | "$HZ" | "$HA") {
            return true;
        }
        if trimmed.starts_with('$') {
            return false;
        }
        let Ok(clean) = strip_gcode_comments(trimmed) else {
            return false;
        };
        let Ok(words) = parse_gcode_words(&clean) else {
            return false;
        };
        let mut is_offset = false;
        let mut has_move = false;
        for (letter, val) in words {
            match letter {
                'G' => {
                    if let Some(g) = exact_int(val, 1e-9) {
                        match g {
                            0 | 1 | 2 | 3 | 4 | 28 | 30 => has_move = true,
                            10 | 92 => is_offset = true,
                            _ => {}
                        }
                    }
                }
                'X' | 'Y' | 'Z' | 'I' | 'J' => has_move = true,
                _ => {}
            }
        }
        has_move && !is_offset
    }

    fn process_rx_queue(&mut self) {
        while let Some((front_line, _)) = self.rx_queue.front() {
            if Self::line_needs_planner(front_line)
                && self.planner.len() >= self.planner_capacity
                && !matches!(self.state, GrblState::Alarm | GrblState::Door(_))
            {
                break;
            }
            let (line, wire_len) = self.rx_queue.pop_front().expect("front checked");
            self.rx_queue_bytes = self.rx_queue_bytes.saturating_sub(wire_len);
            self.execute_line(&line);
        }
    }

    fn execute_line(&mut self, raw: &str) {
        let line = raw.trim();
        if line.is_empty() {
            self.emit_raw("ok\r\n");
            return;
        }
        self.lines_executed += 1;

        if line.starts_with('$') {
            self.execute_system_cmd(line);
            return;
        }

        if matches!(self.state, GrblState::Alarm | GrblState::Door(_)) {
            self.emit_raw("error:9\r\n");
            return;
        }

        let Ok(clean) = strip_gcode_comments(line) else {
            self.emit_raw("error:2\r\n");
            return;
        };
        let Ok(words) = parse_gcode_words(&clean) else {
            self.emit_raw("error:1\r\n");
            return;
        };
        if words.is_empty() {
            self.emit_raw("ok\r\n");
            return;
        }

        let mut x: Option<f64> = None;
        let mut y: Option<f64> = None;
        let mut z: Option<f64> = None;
        let mut i_off: Option<f64> = None;
        let mut j_off: Option<f64> = None;
        let mut r_word: Option<f64> = None;
        let mut p_word: Option<f64> = None;
        let mut is_g10 = false;
        let mut is_dwell = false;
        let mut io_on = false;
        let mut io_off = false;
        let mut explicit_motion: Option<i64> = None;

        for (letter, val) in &words {
            match *letter {
                'G' => {
                    let Some(g) = exact_int(*val, 1e-9) else {
                        self.emit_raw("error:20\r\n");
                        return;
                    };
                    match g {
                        0 | 1 | 2 | 3 => {
                            self.motion_mode = g;
                            explicit_motion = Some(g);
                        }
                        4 => is_dwell = true,
                        10 => is_g10 = true,
                        17 | 18 | 19 | 53 | 54..=59 | 93 | 94 => {}
                        20 => self.unit_scale = 25.4,
                        21 => self.unit_scale = 1.0,
                        90 => self.abs_mode = true,
                        91 => self.abs_mode = false,
                        92 => is_g10 = true,
                        28 | 30 => {
                            self.motion_mode = 0;
                            explicit_motion = Some(0);
                            x = Some(0.0);
                            y = Some(0.0);
                        }
                        _ => {
                            self.emit_raw("error:20\r\n");
                            return;
                        }
                    }
                }
                'M' => {
                    let Some(m) = exact_int(*val, 1e-9) else {
                        self.emit_raw("error:20\r\n");
                        return;
                    };
                    match m {
                        2 | 5 | 30 => {
                            self.spindle_mode = 0;
                            self.spindle_s = 0.0;
                            self.emitting = false;
                            self.active_spindle_s = 0.0;
                        }
                        3 => self.spindle_mode = 3,
                        4 => self.spindle_mode = 4,
                        7 => {
                            self.outputs.insert(7, true);
                        }
                        8 => {
                            self.outputs.insert(8, true);
                        }
                        9 => {
                            self.outputs.insert(7, false);
                            self.outputs.insert(8, false);
                        }
                        62..=64 => io_on = true,
                        65 => io_off = true,
                        _ => {
                            self.emit_raw("error:20\r\n");
                            return;
                        }
                    }
                }
                'S' => {
                    if *val < 0.0 {
                        self.emit_raw("error:4\r\n");
                        return;
                    }
                    self.spindle_s = *val;
                }
                'F' => {
                    if *val <= 0.0 {
                        self.emit_raw("error:22\r\n");
                        return;
                    }
                    self.feed_mm_min = *val;
                }
                'X' => x = Some(*val * self.unit_scale),
                'Y' => y = Some(*val * self.unit_scale),
                'Z' => z = Some(*val * self.unit_scale),
                'I' => i_off = Some(*val * self.unit_scale),
                'J' => j_off = Some(*val * self.unit_scale),
                'R' => r_word = Some(*val * self.unit_scale),
                'P' => p_word = Some(*val),
                'L' | 'N' => {}
                _ => {
                    self.emit_raw("error:20\r\n");
                    return;
                }
            }
        }

        if io_on || io_off {
            let Some(pin_i) = p_word.and_then(|v| exact_int(v, 1e-9)).filter(|&v| v >= 0) else {
                self.emit_raw("error:28\r\n");
                return;
            };
            self.outputs.insert(pin_i as u32, io_on);
        }

        if is_g10 {
            let cur = self.planner_end_pos();
            if let Some(xv) = x {
                self.wco_mm[0] = cur[0] - xv;
            }
            if let Some(yv) = y {
                self.wco_mm[1] = cur[1] - yv;
            }
            if let Some(zv) = z {
                self.wco_mm[2] = cur[2] - zv;
            }
            self.emit_raw("ok\r\n");
            return;
        }

        if is_dwell {
            let dur = p_word.unwrap_or(0.0).max(0.0);
            if dur > 0.0 {
                self.planner.push_back(PlannerBlock {
                    kind: BlockKind::Dwell,
                    duration_s: dur,
                    elapsed_s: 0.0,
                    feed_mm_min: 0.0,
                    s_val: self.spindle_s,
                    is_rapid: false,
                    is_jog: false,
                    is_home: false,
                    spindle_mode: self.spindle_mode,
                });
                if matches!(self.state, GrblState::Idle) {
                    self.state = GrblState::Run;
                }
            }
            self.emit_raw("ok\r\n");
            return;
        }

        let has_axis =
            x.is_some() || y.is_some() || z.is_some() || i_off.is_some() || j_off.is_some();
        if has_axis || explicit_motion.is_some() {
            let start = self.planner_end_pos();
            let end = [
                match x {
                    Some(v) if self.abs_mode => v + self.wco_mm[0],
                    Some(v) => start[0] + v,
                    None => start[0],
                },
                match y {
                    Some(v) if self.abs_mode => v + self.wco_mm[1],
                    Some(v) => start[1] + v,
                    None => start[1],
                },
                match z {
                    Some(v) if self.abs_mode => v + self.wco_mm[2],
                    Some(v) => start[2] + v,
                    None => start[2],
                },
            ];

            let is_rapid = self.motion_mode == 0;
            let feed = if is_rapid {
                self.settings.get(&110).copied().unwrap_or(6000.0).max(1.0)
            } else {
                self.feed_mm_min.max(1.0)
            };
            let mm_s = feed / 60.0;

            let (kind, dist) = if matches!(self.motion_mode, 2 | 3)
                && (i_off.is_some() || j_off.is_some() || r_word.is_some())
            {
                let ccw = self.motion_mode == 3;
                let Some(center) = resolve_arc_center(
                    [start[0], start[1]],
                    [end[0], end[1]],
                    i_off,
                    j_off,
                    r_word,
                    ccw,
                ) else {
                    self.emit_raw("error:33\r\n");
                    return;
                };
                let radius = (start[0] - center[0]).hypot(start[1] - center[1]);
                let a0 = (start[1] - center[1]).atan2(start[0] - center[0]);
                let sweep = arc_sweep_rad([start[0], start[1]], [end[0], end[1]], center, ccw);
                let len = (sweep.abs() * radius).hypot(end[2] - start[2]);
                (
                    BlockKind::Arc {
                        center,
                        radius,
                        a0,
                        sweep,
                        z_start: start[2],
                        z_end: end[2],
                    },
                    len,
                )
            } else {
                let dx = end[0] - start[0];
                let dy = end[1] - start[1];
                let dz = end[2] - start[2];
                let len = (dx * dx + dy * dy + dz * dz).sqrt();
                (BlockKind::Line { start, end }, len)
            };

            let duration_s = (dist / mm_s).max(0.001);
            self.planner.push_back(PlannerBlock {
                kind,
                duration_s,
                elapsed_s: 0.0,
                feed_mm_min: feed,
                s_val: if is_rapid { 0.0 } else { self.spindle_s },
                is_rapid,
                is_jog: false,
                is_home: false,
                spindle_mode: self.spindle_mode,
            });
            if matches!(self.state, GrblState::Idle) {
                self.state = GrblState::Run;
            }
        } else if self.spindle_mode == 3 && self.spindle_s > 0.0 {
            // Constant-power M3 fires immediately even while stationary.
            self.emitting = true;
            self.active_spindle_s = self.spindle_s;
        } else if self.spindle_mode == 0 || self.spindle_s == 0.0 {
            self.emitting = false;
            self.active_spindle_s = 0.0;
        }

        self.emit_raw("ok\r\n");
    }

    fn execute_system_cmd(&mut self, cmd: &str) {
        match cmd {
            "$$" => {
                let mut out = String::new();
                for (&id, &val) in &self.settings {
                    if id == 32 {
                        out.push_str(&format!("${id}={}\r\n", if val >= 0.5 { 1 } else { 0 }));
                    } else {
                        out.push_str(&format!("${id}={val:.3}\r\n"));
                    }
                }
                out.push_str("ok\r\n");
                self.emit_raw(&out);
            }
            "$I" => {
                self.emit_raw("[VER:1.1f.grblHAL-sim:]\r\n[OPT:V,15,128]\r\nok\r\n");
            }
            "$G" => {
                let mode = match self.spindle_mode {
                    3 => "M3",
                    4 => "M4",
                    _ => "M5",
                };
                let dist = if self.abs_mode { "G90" } else { "G91" };
                let s = format!(
                    "[GC:G{} G54 G17 G21 {dist} G94 {mode} M9 F{:.0} S{:.0}]\r\nok\r\n",
                    self.motion_mode, self.feed_mm_min, self.spindle_s
                );
                self.emit_raw(&s);
            }
            "$#" => {
                let s = format!(
                    "[G54:{:.3},{:.3},{:.3}]\r\nok\r\n",
                    self.wco_mm[0], self.wco_mm[1], self.wco_mm[2]
                );
                self.emit_raw(&s);
            }
            "$X" => {
                self.alarm_code = None;
                self.state = if self.door_open {
                    GrblState::Door(0)
                } else {
                    GrblState::Idle
                };
                self.emit_raw("[MSG:Caution: Unlocked]\r\nok\r\n");
            }
            "$H" | "$HX" | "$HY" | "$HZ" | "$HA" => {
                if self.door_open {
                    self.emit_raw("ALARM:7\r\n");
                    self.alarm_code = Some(7);
                    self.state = GrblState::Alarm;
                    return;
                }
                let mask = match cmd {
                    "$HX" => [true, false, false],
                    "$HY" => [false, true, false],
                    "$HZ" => [false, false, true],
                    _ => [true, true, true],
                };
                self.planner.clear();
                self.planner.push_back(PlannerBlock {
                    kind: BlockKind::Home {
                        start: self.pos_mm,
                        mask,
                    },
                    duration_s: 0.05,
                    elapsed_s: 0.0,
                    feed_mm_min: 1500.0,
                    s_val: 0.0,
                    is_rapid: true,
                    is_jog: false,
                    is_home: true,
                    spindle_mode: 0,
                });
                self.alarm_code = None;
                self.emitting = false;
                self.active_spindle_s = 0.0;
                self.state = GrblState::Home;
                self.emit_raw("ok\r\n");
            }
            _ if cmd.starts_with("$J=") => self.execute_jog(&cmd[3..]),
            _ => {
                if let Some((id_s, val_s)) = cmd.strip_prefix('$').and_then(|s| s.split_once('=')) {
                    if let (Ok(id), Ok(val)) = (id_s.parse::<u32>(), val_s.parse::<f64>()) {
                        if !val.is_finite() || val < 0.0 {
                            self.emit_raw("error:3\r\n");
                            return;
                        }
                        self.settings.insert(id, val);
                        self.emit_raw("ok\r\n");
                        return;
                    }
                }
                self.emit_raw("error:3\r\n");
            }
        }
    }

    fn execute_jog(&mut self, body: &str) {
        if matches!(self.state, GrblState::Alarm | GrblState::Door(_)) {
            self.emit_raw("error:9\r\n");
            return;
        }
        let Ok(words) = parse_gcode_words(body.trim()) else {
            self.emit_raw("error:16\r\n");
            return;
        };
        let mut inc = !self.abs_mode;
        let mut scale = self.unit_scale;
        let mut feed = 1000.0_f64;
        let mut x: Option<f64> = None;
        let mut y: Option<f64> = None;
        let mut z: Option<f64> = None;

        for (letter, val) in words {
            match letter {
                'G' => match exact_int(val, 1e-9) {
                    Some(20) => scale = 25.4,
                    Some(21) => scale = 1.0,
                    Some(90) => inc = false,
                    Some(91) => inc = true,
                    Some(53) => {}
                    _ => {
                        self.emit_raw("error:16\r\n");
                        return;
                    }
                },
                'X' => x = Some(val * scale),
                'Y' => y = Some(val * scale),
                'Z' => z = Some(val * scale),
                'F' if val > 0.0 => feed = val,
                _ => {
                    self.emit_raw("error:16\r\n");
                    return;
                }
            }
        }

        let start = self.planner_end_pos();
        let end = [
            match x {
                Some(v) if inc => start[0] + v,
                Some(v) => v,
                None => start[0],
            },
            match y {
                Some(v) if inc => start[1] + v,
                Some(v) => v,
                None => start[1],
            },
            match z {
                Some(v) if inc => start[2] + v,
                Some(v) => v,
                None => start[2],
            },
        ];
        let dx = end[0] - start[0];
        let dy = end[1] - start[1];
        let dz = end[2] - start[2];
        let dist = (dx * dx + dy * dy + dz * dz).sqrt();
        let duration_s = (dist / (feed / 60.0)).max(0.001);

        self.planner.push_back(PlannerBlock {
            kind: BlockKind::Line { start, end },
            duration_s,
            elapsed_s: 0.0,
            feed_mm_min: feed,
            s_val: 0.0,
            is_rapid: true,
            is_jog: true,
            is_home: false,
            spindle_mode: 0,
        });
        self.state = GrblState::Jog;
        self.emitting = false;
        self.active_spindle_s = 0.0;
        self.emit_raw("ok\r\n");
    }

    fn advance_motion(&mut self, mut dt_s: f64) {
        if dt_s <= 0.0
            || matches!(
                self.state,
                GrblState::Hold(_) | GrblState::Alarm | GrblState::Door(_)
            )
        {
            return;
        }

        while dt_s > 1e-12 {
            let Some(blk) = self.planner.front_mut() else {
                self.current_feed_mm_min = 0.0;
                if matches!(
                    self.state,
                    GrblState::Run | GrblState::Jog | GrblState::Home
                ) {
                    self.state = GrblState::Idle;
                }
                if self.spindle_mode != 3 || self.spindle_s <= 0.0 {
                    self.emitting = false;
                    self.active_spindle_s = 0.0;
                }
                break;
            };

            if blk.is_jog {
                self.state = GrblState::Jog;
            } else if blk.is_home {
                self.state = GrblState::Home;
            } else {
                self.state = GrblState::Run;
            }
            self.current_feed_mm_min = blk.feed_mm_min;

            let laser_fires = !blk.is_rapid
                && !blk.is_jog
                && !blk.is_home
                && matches!(blk.spindle_mode, 3 | 4)
                && blk.s_val > 0.0;
            self.emitting = laser_fires;
            self.active_spindle_s = if laser_fires { blk.s_val } else { 0.0 };

            let rem = (blk.duration_s - blk.elapsed_s).max(0.0);
            let step = dt_s.min(rem);
            blk.elapsed_s += step;
            dt_s -= step;

            let frac = if blk.duration_s > 1e-12 {
                (blk.elapsed_s / blk.duration_s).clamp(0.0, 1.0)
            } else {
                1.0
            };

            match &blk.kind {
                BlockKind::Line { start, end } => {
                    for k in 0..3 {
                        self.pos_mm[k] = start[k] + (end[k] - start[k]) * frac;
                    }
                }
                BlockKind::Arc {
                    center,
                    radius,
                    a0,
                    sweep,
                    z_start,
                    z_end,
                } => {
                    let ang = a0 + sweep * frac;
                    self.pos_mm[0] = center[0] + radius * ang.cos();
                    self.pos_mm[1] = center[1] + radius * ang.sin();
                    self.pos_mm[2] = z_start + (z_end - z_start) * frac;
                }
                BlockKind::Home { start, mask } => {
                    for k in 0..3 {
                        if mask[k] {
                            self.pos_mm[k] = start[k] * (1.0 - frac);
                        }
                    }
                }
                BlockKind::Dwell => {}
            }

            if blk.elapsed_s + 1e-12 >= blk.duration_s {
                let done = self.planner.pop_front().expect("front existed");
                if done.is_home {
                    self.homed = true;
                }
                if self.planner.is_empty() {
                    self.current_feed_mm_min = 0.0;
                    self.state = GrblState::Idle;
                    if self.spindle_mode != 3 || self.spindle_s <= 0.0 {
                        self.emitting = false;
                        self.active_spindle_s = 0.0;
                    }
                }
            }
        }
    }

    fn snapshot(&self) -> GrblSimSnapshot {
        GrblSimSnapshot {
            state: self.state.clone(),
            pos_mm: self.pos_mm,
            spindle_s: self.spindle_s,
            active_spindle_s: self.active_spindle_s,
            emitting: self.emitting,
            spindle_mode: self.spindle_mode,
            outputs: self.outputs.clone(),
            alarm_code: self.alarm_code,
            homed: self.homed,
            laser_mode_s32: self.settings.get(&32).copied().unwrap_or(0.0) >= 0.5,
            rx_bytes_used: self.rx_bytes_used(),
            rx_buffer_capacity: self.rx_buffer_capacity,
            peak_rx_bytes: self.peak_rx_bytes,
            rx_overflow_count: self.rx_overflow_count,
            planner_len: self.planner.len(),
            reset_count: self.reset_count,
            feed_hold_count: self.feed_hold_count,
            jog_cancel_count: self.jog_cancel_count,
            lines_executed: self.lines_executed,
            drop_responses: self.drop_responses,
            door_open: self.door_open,
        }
    }
}

/// Deterministic in-memory `grblHAL` simulator supporting real-time out-of-band commands,
/// 128-byte character-counting RX buffer enforcement, `$32` laser mode, and fault injection.
pub struct GrblHalSimulator {
    inner: Mutex<SimInner>,
    stop_flag: Arc<AtomicBool>,
    ticker: Mutex<Option<JoinHandle<()>>>,
}

impl GrblHalSimulator {
    /// Construct a detached simulator (attached later when `GrblHalDriver::open` binds a [`SimStreamPair`]).
    pub fn new_detached(profile: &MachineProfile) -> Self {
        Self {
            inner: Mutex::new(SimInner::new(profile)),
            stop_flag: Arc::new(AtomicBool::new(false)),
            ticker: Mutex::new(None),
        }
    }

    /// Construct a simulator already bound to the device end of a [`rslaser_hal::SimStreamPair`].
    pub fn new(
        dev: SimStreamTransport,
        clock: Arc<dyn Clock>,
        profile: &MachineProfile,
    ) -> Arc<Self> {
        let sim = Arc::new(Self::new_detached(profile));
        sim.attach_transport(dev, clock);
        sim
    }

    /// Bind (or rebind) this simulator to the device end of a [`rslaser_hal::SimStreamPair`].
    pub fn attach_transport(&self, dev: SimStreamTransport, clock: Arc<dyn Clock>) {
        self.stop_flag.store(false, Ordering::Release);
        let mut inner = self.inner.lock();
        inner.dev = Some(dev);
        inner.clock = Some(clock);
    }

    /// Start a background stepping thread for live non-virtual (`SystemClock`) operation.
    /// Does nothing if already running or if the attached clock is virtual.
    pub fn start_realtime_thread(self: &Arc<Self>, tick: Duration) {
        let is_virtual = self
            .inner
            .lock()
            .clock
            .as_ref()
            .is_some_and(|c| c.is_virtual());
        if is_virtual {
            return;
        }
        let mut guard = self.ticker.lock();
        if guard.is_some() {
            return;
        }
        self.stop_flag.store(false, Ordering::Release);
        let sim = Arc::clone(self);
        let stop = Arc::clone(&self.stop_flag);
        let dt_s = tick.as_secs_f64().max(0.001);
        *guard = Some(std::thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                SimBackend::step(sim.as_ref(), dt_s);
                std::thread::sleep(tick);
            }
        }));
    }

    /// Inject a GRBL alarm (`ALARM:<code>`), aborting motion and disabling laser output immediately.
    pub fn inject_alarm(&self, code: u32) {
        let mut inner = self.inner.lock();
        inner.alarm_code = Some(code);
        inner.state = GrblState::Alarm;
        inner.planner.clear();
        inner.spindle_mode = 0;
        inner.spindle_s = 0.0;
        inner.active_spindle_s = 0.0;
        inner.emitting = false;
        inner.current_feed_mm_min = 0.0;
        inner.emit_raw(&format!("ALARM:{code}\r\n"));
    }

    /// Toggle the `$32` laser mode setting (`true` => `$32=1`, `false` => `$32=0`).
    pub fn set_laser_mode_setting(&self, enabled: bool) {
        self.inner
            .lock()
            .settings
            .insert(32, if enabled { 1.0 } else { 0.0 });
    }

    /// Enable or disable response suppression (link drop / silent peer fault injection).
    pub fn set_drop_responses(&self, drop: bool) {
        self.inner.lock().drop_responses = drop;
    }

    /// Toggle the simulated enclosure safety door input (`Pn:D` / `Door:0`).
    pub fn set_door_open(&self, open: bool) {
        let mut inner = self.inner.lock();
        inner.door_open = open;
        if open {
            inner.state = GrblState::Door(0);
            inner.emitting = false;
            inner.active_spindle_s = 0.0;
        } else if matches!(inner.state, GrblState::Door(_)) {
            inner.state = GrblState::Idle;
        }
    }

    /// Override the simulated RX character-counting buffer capacity in bytes (default `128`).
    pub fn set_rx_buffer_capacity(&self, capacity: usize) {
        self.inner.lock().rx_buffer_capacity = capacity.max(1);
    }

    /// Override the simulated planner block queue depth (default `16`).
    pub fn set_planner_capacity(&self, capacity: usize) {
        self.inner.lock().planner_capacity = capacity.max(1);
    }

    /// Return a point-in-time state snapshot for test assertions.
    pub fn snapshot(&self) -> GrblSimSnapshot {
        self.inner.lock().snapshot()
    }
}

impl SimBackend for GrblHalSimulator {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn step(&self, dt_s: f64) {
        let mut inner = self.inner.lock();
        // 1. Drain any incoming host bytes and handle real-time commands immediately.
        let mut buf = [0u8; 512];
        loop {
            let read_n = match inner.dev.as_mut() {
                Some(dev) => dev.read_some(&mut buf, Duration::ZERO).unwrap_or(0),
                None => 0,
            };
            if read_n == 0 {
                break;
            }
            inner.ingest_bytes(&buf[..read_n]);
        }

        // 2. Move queued lines into the planner if slots are available.
        inner.process_rx_queue();

        // 3. Advance active planner motion blocks.
        inner.advance_motion(dt_s);

        // 4. Re-check RX queue in case finished blocks opened planner slots.
        inner.process_rx_queue();
    }

    fn stop(&self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(handle) = self.ticker.lock().take() {
            let _ = handle.join();
        }
    }
}

impl SimStepper for GrblHalSimulator {
    fn step(&self, dt: f64) {
        SimBackend::step(self, dt);
    }
}

impl Drop for GrblHalSimulator {
    fn drop(&mut self) {
        self.stop();
    }
}
