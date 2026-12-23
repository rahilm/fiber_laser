//! Pure-Rust G-code / `grblHAL` real-time protocol constants, parser, formatter, and SHA-256 helper.

use rslaser_hal::{AlarmEntry, MachineMode};
use std::f64::consts::PI;

/// Real-time status report request (`'?'`, `0x3F`).
pub const RT_STATUS_QUERY: u8 = b'?';
/// Real-time feed hold / pause (`'!'`, `0x21`).
pub const RT_FEED_HOLD: u8 = b'!';
/// Real-time cycle start / resume (`'~'`, `0x7E`).
pub const RT_CYCLE_START: u8 = b'~';
/// Real-time soft reset (`Ctrl-X`, `0x18`): immediate motion & laser/spindle halt.
pub const RT_SOFT_RESET: u8 = 0x18;
/// Real-time jog cancel (`0x85`): immediate jog deceleration halt without losing position.
pub const RT_JOG_CANCEL: u8 = 0x85;

/// Standard GRBL / `grblHAL` serial RX character-counting buffer size in bytes.
pub const GRBL_DEFAULT_RX_BYTES: usize = 128;
/// Maximum preemptible TX chunk size for half-duplex single-port transports.
pub const GRBL_PREEMPT_CHUNK_BYTES: usize = 16;
/// Standard GRBL / `grblHAL` default maximum spindle/laser `S` value.
pub const GRBL_DEFAULT_MAX_S: f64 = 1000.0;
/// Standard GRBL / `grblHAL` default planner queue depth in blocks.
pub const GRBL_DEFAULT_PLANNER_BLOCKS: usize = 16;

/// Parsed machine state from a `<State|...>` real-time status report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrblState {
    Idle,
    Run,
    Hold(u8),
    Jog,
    Alarm,
    Door(u8),
    Check,
    Home,
    Sleep,
    Unknown(String),
}

impl GrblState {
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if let Some((head, code_s)) = trimmed.split_once(':') {
            let code = code_s.parse::<u8>().unwrap_or(0);
            match head {
                "Hold" => Self::Hold(code),
                "Door" => Self::Door(code),
                _ => Self::Unknown(trimmed.to_string()),
            }
        } else {
            match trimmed {
                "Idle" => Self::Idle,
                "Run" => Self::Run,
                "Hold" => Self::Hold(0),
                "Jog" => Self::Jog,
                "Alarm" => Self::Alarm,
                "Door" => Self::Door(0),
                "Check" => Self::Check,
                "Home" => Self::Home,
                "Sleep" => Self::Sleep,
                other => Self::Unknown(other.to_string()),
            }
        }
    }

    pub fn format_grbl(&self) -> String {
        match self {
            Self::Idle => "Idle".to_string(),
            Self::Run => "Run".to_string(),
            Self::Hold(code) => format!("Hold:{code}"),
            Self::Jog => "Jog".to_string(),
            Self::Alarm => "Alarm".to_string(),
            Self::Door(code) => format!("Door:{code}"),
            Self::Check => "Check".to_string(),
            Self::Home => "Home".to_string(),
            Self::Sleep => "Sleep".to_string(),
            Self::Unknown(s) => s.clone(),
        }
    }

    pub fn to_machine_mode(&self) -> MachineMode {
        match self {
            Self::Idle | Self::Check => MachineMode::Idle,
            Self::Run => MachineMode::Running,
            Self::Hold(_) => MachineMode::Paused,
            Self::Jog => MachineMode::Jogging,
            Self::Home => MachineMode::Homing,
            Self::Alarm | Self::Door(_) => MachineMode::Alarm,
            Self::Sleep => MachineMode::Offline,
            Self::Unknown(_) => MachineMode::Offline,
        }
    }
}

/// Parsed fields from a `grblHAL` real-time status report (`<State|MPos:...|FS:...|Bf:...|Pn:...|Ov:...>`).
#[derive(Debug, Clone, PartialEq)]
pub struct GrblStatusReport {
    pub state: GrblState,
    pub mpos: Option<[f64; 3]>,
    pub wpos: Option<[f64; 3]>,
    pub wco: Option<[f64; 3]>,
    pub feed_mm_min: Option<f64>,
    pub spindle_s: Option<f64>,
    pub planner_blocks_avail: Option<usize>,
    pub rx_bytes_avail: Option<usize>,
    pub pins: String,
    pub overrides: Option<[f64; 3]>,
}

impl GrblStatusReport {
    /// Best available machine coordinate position (`MPos`, or `WPos + WCO`, or `WPos`).
    pub fn machine_pos(&self) -> [f64; 3] {
        if let Some(mpos) = self.mpos {
            return mpos;
        }
        if let (Some(wpos), Some(wco)) = (self.wpos, self.wco) {
            return [wpos[0] + wco[0], wpos[1] + wco[1], wpos[2] + wco[2]];
        }
        self.wpos.unwrap_or([0.0; 3])
    }

    /// Format as a wire-level GRBL status report line (without trailing `\r\n`).
    pub fn format_wire(&self) -> String {
        let mut parts = vec![self.state.format_grbl()];
        if let Some(m) = self.mpos {
            parts.push(format!("MPos:{:.3},{:.3},{:.3}", m[0], m[1], m[2]));
        } else if let Some(w) = self.wpos {
            parts.push(format!("WPos:{:.3},{:.3},{:.3}", w[0], w[1], w[2]));
        }
        if let (Some(blocks), Some(rx)) = (self.planner_blocks_avail, self.rx_bytes_avail) {
            parts.push(format!("Bf:{blocks},{rx}"));
        }
        let feed = self.feed_mm_min.unwrap_or(0.0);
        let spindle = self.spindle_s.unwrap_or(0.0);
        parts.push(format!("FS:{feed:.0},{spindle:.0}"));
        if !self.pins.is_empty() {
            parts.push(format!("Pn:{}", self.pins));
        }
        if let Some(ov) = self.overrides {
            parts.push(format!("Ov:{:.0},{:.0},{:.0}", ov[0], ov[1], ov[2]));
        }
        format!("<{}>", parts.join("|"))
    }
}

/// Parsed response line received from a `grblHAL` / FluidNC controller.
#[derive(Debug, Clone, PartialEq)]
pub enum GrblResponse {
    Ok,
    Error(u32),
    Alarm(u32),
    Status(GrblStatusReport),
    Message(String),
    Setting { id: u32, value: f64, raw: String },
    ParserState(String),
    Version(String),
    Options(String),
    CoordOffset(String),
    Banner(String),
    Unknown(String),
}

/// Parse a `<State|...>` status report line.
pub fn parse_status_report(line: &str) -> Option<GrblStatusReport> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('<')?.strip_suffix('>')?;
    let mut fields = inner.split('|');
    let state_raw = fields.next()?;
    if state_raw.is_empty() {
        return None;
    }
    let mut report = GrblStatusReport {
        state: GrblState::parse(state_raw),
        mpos: None,
        wpos: None,
        wco: None,
        feed_mm_min: None,
        spindle_s: None,
        planner_blocks_avail: None,
        rx_bytes_avail: None,
        pins: String::new(),
        overrides: None,
    };

    for field in fields {
        let Some((key, val)) = field.split_once(':') else {
            continue;
        };
        match key {
            "MPos" => report.mpos = parse_xyz_csv(val),
            "WPos" => report.wpos = parse_xyz_csv(val),
            "WCO" => report.wco = parse_xyz_csv(val),
            "FS" => {
                let mut it = val.split(',');
                report.feed_mm_min = it.next().and_then(|s| s.parse::<f64>().ok());
                report.spindle_s = it.next().and_then(|s| s.parse::<f64>().ok());
            }
            "F" => {
                report.feed_mm_min = val.parse::<f64>().ok();
            }
            "Bf" => {
                let mut it = val.split(',');
                report.planner_blocks_avail = it.next().and_then(|s| s.parse::<usize>().ok());
                report.rx_bytes_avail = it.next().and_then(|s| s.parse::<usize>().ok());
            }
            "Pn" => report.pins = val.to_string(),
            "Ov" => {
                let mut it = val.split(',');
                if let (Some(f), Some(r), Some(s)) = (
                    it.next().and_then(|v| v.parse::<f64>().ok()),
                    it.next().and_then(|v| v.parse::<f64>().ok()),
                    it.next().and_then(|v| v.parse::<f64>().ok()),
                ) {
                    report.overrides = Some([f, r, s]);
                }
            }
            _ => {}
        }
    }
    Some(report)
}

fn parse_xyz_csv(val: &str) -> Option<[f64; 3]> {
    let mut it = val.split(',');
    let x = it.next()?.parse::<f64>().ok()?;
    let y = it.next()?.parse::<f64>().ok()?;
    let z = it
        .next()
        .map(|s| s.parse::<f64>().ok())
        .unwrap_or(Some(0.0))?;
    if x.is_finite() && y.is_finite() && z.is_finite() {
        Some([x, y, z])
    } else {
        None
    }
}

/// Parse any single response line from `grblHAL` / FluidNC.
pub fn parse_response_line(raw: &str) -> GrblResponse {
    let line = raw.trim();
    if line == "ok" {
        return GrblResponse::Ok;
    }
    if let Some(code_s) = line.strip_prefix("error:") {
        if let Ok(code) = code_s.trim().parse::<u32>() {
            return GrblResponse::Error(code);
        }
    }
    if let Some(code_s) = line.strip_prefix("ALARM:") {
        if let Ok(code) = code_s.trim().parse::<u32>() {
            return GrblResponse::Alarm(code);
        }
    }
    if line.starts_with('<') && line.ends_with('>') {
        if let Some(status) = parse_status_report(line) {
            return GrblResponse::Status(status);
        }
    }
    if let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        if let Some(msg) = inner.strip_prefix("MSG:") {
            return GrblResponse::Message(msg.to_string());
        }
        if let Some(gc) = inner.strip_prefix("GC:") {
            return GrblResponse::ParserState(gc.to_string());
        }
        if let Some(ver) = inner.strip_prefix("VER:") {
            return GrblResponse::Version(ver.to_string());
        }
        if let Some(opt) = inner.strip_prefix("OPT:") {
            return GrblResponse::Options(opt.to_string());
        }
        if inner.starts_with('G')
            || inner.starts_with("TLO:")
            || inner.starts_with("PRB:")
            || inner.starts_with("HLP:")
        {
            return GrblResponse::CoordOffset(inner.to_string());
        }
    }
    if let Some(rest) = line.strip_prefix('$') {
        if let Some((id_s, val_s)) = rest.split_once('=') {
            if !id_s.is_empty() && id_s.bytes().all(|b| b.is_ascii_digit()) {
                if let (Ok(id), Ok(value)) = (id_s.parse::<u32>(), val_s.trim().parse::<f64>()) {
                    if value.is_finite() {
                        return GrblResponse::Setting {
                            id,
                            value,
                            raw: val_s.trim().to_string(),
                        };
                    }
                }
            }
        }
    }
    if line.starts_with("Grbl") || line.starts_with("grblHAL") || line.starts_with("FluidNC") {
        return GrblResponse::Banner(line.to_string());
    }
    GrblResponse::Unknown(line.to_string())
}

/// Map a standard GRBL / `grblHAL` alarm code (`1..=11`+) to an [`AlarmEntry`].
pub fn alarm_entry_from_code(code: u32, timestamp_s: f64) -> AlarmEntry {
    let (key, text, kind) = match code {
        1 => (
            "hard_limit",
            "Hard limit triggered: machine position is likely lost due to sudden halt",
            "limit",
        ),
        2 => (
            "soft_limit",
            "Soft limit alarm: G-code motion target exceeds machine travel",
            "limit",
        ),
        3 => (
            "abort_cycle",
            "Abort during cycle: reset while in motion, position may be lost",
            "abort",
        ),
        4 => (
            "probe_fail_initial",
            "Probe fail: probe is not in the expected initial state",
            "probe",
        ),
        5 => (
            "probe_fail_contact",
            "Probe fail: probe did not contact workpiece within programmed travel",
            "probe",
        ),
        6 => (
            "homing_fail_reset",
            "Homing fail: reset during active homing cycle",
            "homing",
        ),
        7 => (
            "homing_fail_door",
            "Homing fail: safety door was opened during active homing cycle",
            "door",
        ),
        8 => (
            "homing_fail_pulloff",
            "Homing fail: cycle failed to clear limit switch during pull-off",
            "homing",
        ),
        9 => (
            "homing_fail_approach",
            "Homing fail: could not find limit switch within search distance",
            "homing",
        ),
        10 => (
            "homing_fail_squaring",
            "Homing fail: could not find second limit switch for auto-squaring",
            "homing",
        ),
        11 => (
            "homing_required",
            "Homing fail / homing required before motion",
            "homing",
        ),
        _ => ("grbl_alarm", "Controller alarm asserted", "alarm"),
    };

    let formatted_text = if code > 11 {
        format!("{text} (ALARM:{code})")
    } else {
        text.to_string()
    };

    AlarmEntry {
        code,
        key: if code > 11 {
            format!("{key}_{code}")
        } else {
            key.to_string()
        },
        text: formatted_text,
        axis: None,
        kind: kind.to_string(),
        timestamp_s,
    }
}

/// Human-readable description for standard GRBL / `grblHAL` `error:<code>` replies.
pub fn error_description(code: u32) -> &'static str {
    match code {
        1 => "Expected command letter",
        2 => "Bad number format",
        3 => "Invalid '$' system command or value",
        4 => "Negative value for expected positive parameter",
        5 => "Homing cycle failure or disabled",
        6 => "Minimum step pulse time must be greater than 3 usec",
        7 => "EEPROM read failed; defaults restored",
        8 => "Command requires Idle state",
        9 => "G-code locked out during alarm or jog state",
        10 => "Soft limits cannot be enabled without homing",
        11 => "RX buffer overflow / max characters per line exceeded",
        12 => "Step rate exceeds maximum supported frequency",
        13 => "Safety door detected open and door state initiated",
        14 => "Build info or startup line exceeded EEPROM line length",
        15 => "Jog target exceeds machine travel; command ignored",
        16 => "Jog command with no '=' or contains prohibited G-code",
        17 => "Laser mode requires PWM output",
        20 => "Unsupported or invalid G-code command",
        21 => "Multiple G-code commands from same modal group",
        22 => "Feed rate has not yet been set or is undefined",
        23 => "G-code command requires an integer value",
        24 => "Multiple G-code commands require axis words",
        25 => "Repeated G-code word in block",
        26 => "No axis words in command block",
        27 => "Line number value is invalid",
        28 => "Missing P or L value word",
        33 => "Motion command target is invalid",
        34 => "Arc radius value is invalid",
        _ => "Controller rejected command",
    }
}

/// Strip one optional trailing `\n` and one optional trailing `\r` from raw bytes.
/// Returns `None` if any disallowed control byte or non-ASCII byte remains.
pub fn sanitize_gcode_line_bytes(raw: &[u8]) -> Option<&str> {
    let mut s = raw;
    if let Some(rest) = s.strip_suffix(b"\n") {
        s = rest;
    }
    if let Some(rest) = s.strip_suffix(b"\r") {
        s = rest;
    }
    for &b in s {
        if !(b == b'\t' || (0x20..=0x7E).contains(&b)) {
            return None;
        }
    }
    std::str::from_utf8(s).ok()
}

/// Strip `;...` and `(...)` comments from a validated ASCII G-code line.
/// Returns `Err` if parentheses are unbalanced or nested.
pub fn strip_gcode_comments(line: &str) -> Result<String, String> {
    let mut out = String::with_capacity(line.len());
    let mut in_paren = false;
    for ch in line.chars() {
        match ch {
            ';' if !in_paren => break,
            '(' => {
                if in_paren {
                    return Err("nested parenthesis comment".to_string());
                }
                in_paren = true;
            }
            ')' => {
                if !in_paren {
                    return Err("unmatched ')' in comment".to_string());
                }
                in_paren = false;
            }
            _ if !in_paren => out.push(ch),
            _ => {}
        }
    }
    if in_paren {
        return Err("unclosed '(' comment".to_string());
    }
    Ok(out)
}

/// Strictly parse G-code `(UPPER_LETTER, finite_f64)` words from a comment-free line.
pub fn parse_gcode_words(line: &str) -> Result<Vec<(char, f64)>, String> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut words = Vec::new();
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let letter_b = bytes[i];
        if !letter_b.is_ascii_alphabetic() {
            return Err(format!("unexpected character '{}'", letter_b as char));
        }
        let letter = (letter_b as char).to_ascii_uppercase();
        i += 1;
        while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
            i += 1;
        }
        let start = i;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let mut digits = 0usize;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
        if i < bytes.len() && bytes[i] == b'.' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
                digits += 1;
            }
        }
        if digits == 0 {
            return Err(format!("missing numeric value for word '{letter}'"));
        }
        let num_str = &line[start..i];
        let val = num_str
            .parse::<f64>()
            .map_err(|_| format!("invalid number '{num_str}' for word '{letter}'"))?;
        if !val.is_finite() {
            return Err(format!("non-finite value for word '{letter}'"));
        }
        words.push((letter, val));
    }
    Ok(words)
}

/// True if `v` is within `eps` of an integer value, returning that integer.
pub fn exact_int(v: f64, eps: f64) -> Option<i64> {
    let r = v.round_ties_even();
    if (v - r).abs() <= eps && r >= i64::MIN as f64 && r <= i64::MAX as f64 {
        Some(r as i64)
    } else {
        None
    }
}

/// Format a coordinate value cleanly in millimetres, eliminating `-0`.
pub fn fmt_mm(v: f64) -> String {
    let clean = if v.abs() < 5e-5 { 0.0 } else { v };
    trim_zeros(format!("{clean:.4}"))
}

/// Format a feedrate in mm/min cleanly.
pub fn fmt_feed(v: f64) -> String {
    let clean = v.max(0.0);
    trim_zeros(format!("{clean:.1}"))
}

/// Format a spindle/laser `S` power value cleanly.
pub fn fmt_s(v: f64) -> String {
    let clean = if v.abs() < 1e-6 { 0.0 } else { v.max(0.0) };
    trim_zeros(format!("{clean:.1}"))
}

fn trim_zeros(mut s: String) -> String {
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" { "0".to_string() } else { s }
}

/// Signed sweep angle in radians for a 2D circular arc (`ccw == true` => positive).
/// Full circles (`start ≈ end`) return `±2π`.
pub fn arc_sweep_rad(start: [f64; 2], end: [f64; 2], center: [f64; 2], ccw: bool) -> f64 {
    let a0 = (start[1] - center[1]).atan2(start[0] - center[0]);
    let a1 = (end[1] - center[1]).atan2(end[0] - center[0]);
    let mut d = a1 - a0;
    if ccw {
        while d <= 1e-12 {
            d += 2.0 * PI;
        }
    } else {
        while d >= -1e-12 {
            d -= 2.0 * PI;
        }
    }
    d
}

/// Exact 2D axis-aligned bounding box of a circular arc including quadrant extrema.
pub fn arc_extent_2d(start: [f64; 2], end: [f64; 2], center: [f64; 2], ccw: bool) -> [f64; 4] {
    let r = (start[0] - center[0]).hypot(start[1] - center[1]);
    let mut min_x = start[0].min(end[0]);
    let mut min_y = start[1].min(end[1]);
    let mut max_x = start[0].max(end[0]);
    let mut max_y = start[1].max(end[1]);

    let a0 = (start[1] - center[1]).atan2(start[0] - center[0]);
    let sweep = arc_sweep_rad(start, end, center, ccw);
    let abs_sweep = sweep.abs();

    for &cardinal in &[0.0_f64, 0.5 * PI, PI, 1.5 * PI] {
        let delta = if ccw {
            (cardinal - a0).rem_euclid(2.0 * PI)
        } else {
            (a0 - cardinal).rem_euclid(2.0 * PI)
        };
        if delta <= abs_sweep + 1e-12 {
            let px = center[0] + r * cardinal.cos();
            let py = center[1] + r * cardinal.sin();
            min_x = min_x.min(px);
            min_y = min_y.min(py);
            max_x = max_x.max(px);
            max_y = max_y.max(py);
        }
    }
    [min_x, min_y, max_x, max_y]
}

/// Pure-Rust FIPS 180-4 SHA-256 returning a 64-character lowercase hex digest.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in padded.chunks_exact(64) {
        for (i, slot) in w.iter_mut().take(16).enumerate() {
            let off = i * 4;
            *slot =
                u32::from_be_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut hex = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(hex, "{word:08x}");
    }
    hex
}
