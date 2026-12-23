//! Fail-closed outgoing-command classifier for `grblHAL` / G-code controllers.

use crate::protocol::{
    RT_CYCLE_START, RT_FEED_HOLD, RT_JOG_CANCEL, RT_SOFT_RESET, RT_STATUS_QUERY, exact_int,
    parse_gcode_words, sanitize_gcode_line_bytes, strip_gcode_comments,
};
use rslaser_hal::{Cmd, DriverCommandClassifier};

/// Fail-closed classifier mapping raw `grblHAL` single-byte RT commands and G-code lines to [`Cmd`].
#[derive(Debug, Default, Clone, Copy)]
pub struct GrblHalClassifier;

impl GrblHalClassifier {
    pub const fn new() -> Self {
        Self
    }

    fn classify_system_cmd(cmd: &str) -> Cmd {
        match cmd {
            "$$" | "$I" | "$G" | "$#" => Cmd::READ,
            "$H" | "$HX" | "$HY" | "$HZ" | "$HA" => Cmd::MOTION,
            "$X" => Cmd::CONFIG,
            _ if cmd.starts_with("$J=") => Self::classify_jog(&cmd[3..]),
            _ => {
                if let Some((id_s, val_s)) = cmd.strip_prefix('$').and_then(|s| s.split_once('=')) {
                    if !id_s.is_empty()
                        && id_s.bytes().all(|b| b.is_ascii_digit())
                        && id_s.parse::<u32>().is_ok()
                        && !val_s.is_empty()
                        && val_s.parse::<f64>().is_ok_and(f64::is_finite)
                    {
                        return Cmd::CONFIG;
                    }
                }
                Cmd::fail_closed()
            }
        }
    }

    fn classify_jog(body: &str) -> Cmd {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return Cmd::fail_closed();
        }
        let Ok(words) = parse_gcode_words(trimmed) else {
            return Cmd::fail_closed();
        };
        if words.is_empty() {
            return Cmd::fail_closed();
        }
        let mut saw_axis = false;
        for (letter, val) in words {
            match letter {
                'G' => {
                    let Some(g) = exact_int(val, 1e-9) else {
                        return Cmd::fail_closed();
                    };
                    if !matches!(g, 20 | 21 | 53 | 90 | 91) {
                        return Cmd::fail_closed();
                    }
                }
                'X' | 'Y' | 'Z' | 'A' | 'B' | 'C' => saw_axis = true,
                'F' => {
                    if val <= 0.0 {
                        return Cmd::fail_closed();
                    }
                }
                _ => return Cmd::fail_closed(),
            }
        }
        if saw_axis {
            Cmd::MOTION
        } else {
            Cmd::fail_closed()
        }
    }

    fn classify_gcode_line(line: &str, guarded_outputs: &[u32]) -> Cmd {
        let Ok(no_comments) = strip_gcode_comments(line) else {
            return Cmd::fail_closed();
        };
        let trimmed = no_comments.trim();
        if trimmed.is_empty() {
            return Cmd::fail_closed();
        }
        if trimmed.starts_with('$') {
            return Self::classify_system_cmd(trimmed);
        }
        let Ok(words) = parse_gcode_words(trimmed) else {
            return Cmd::fail_closed();
        };
        if words.is_empty() {
            return Cmd::fail_closed();
        }

        let mut flags = Cmd::NONE;
        let mut saw_halt_word = false;
        let mut saw_io_off = false;
        let mut saw_axis = false;
        let mut saw_motion_g = false;
        let mut saw_offset_g = false;
        let mut saw_dwell_g = false;
        let mut saw_g10 = false;
        let mut saw_f = false;
        let mut saw_p = false;
        let mut p_val: Option<f64> = None;
        let mut saw_l = false;
        let mut l_val: Option<f64> = None;
        let mut io_on_pin_check_needed = false;
        let mut io_off_pin_check_needed = false;
        let mut saw_meaningful = false;

        for (letter, val) in &words {
            match *letter {
                'N' => {
                    if *val < 0.0 || exact_int(*val, 1e-9).is_none() {
                        return Cmd::fail_closed();
                    }
                }
                'G' => {
                    saw_meaningful = true;
                    if let Some(g) = exact_int(*val, 1e-9) {
                        match g {
                            0 | 1 | 2 | 3 | 28 | 30 => {
                                saw_motion_g = true;
                                flags |= Cmd::MOTION;
                            }
                            4 => {
                                saw_dwell_g = true;
                                flags |= Cmd::MOTION;
                            }
                            10 => {
                                saw_g10 = true;
                                saw_offset_g = true;
                                flags |= Cmd::CONFIG;
                            }
                            17 | 18 | 19 | 20 | 21 | 53 | 54..=59 | 90 | 91 | 93 | 94 => {
                                flags |= Cmd::MOTION;
                            }
                            92 => {
                                saw_offset_g = true;
                                flags |= Cmd::CONFIG;
                            }
                            _ => return Cmd::fail_closed(),
                        }
                    } else if (*val - 59.1).abs() <= 1e-6
                        || (*val - 59.2).abs() <= 1e-6
                        || (*val - 59.3).abs() <= 1e-6
                    {
                        flags |= Cmd::MOTION;
                    } else {
                        return Cmd::fail_closed();
                    }
                }
                'M' => {
                    saw_meaningful = true;
                    let Some(m) = exact_int(*val, 1e-9) else {
                        return Cmd::fail_closed();
                    };
                    match m {
                        2 | 5 | 30 => {
                            saw_halt_word = true;
                        }
                        3 | 4 => {
                            flags |= Cmd::EMISSION;
                        }
                        7 => {
                            if guarded_outputs.contains(&7) {
                                flags |= Cmd::EMISSION;
                            } else {
                                flags |= Cmd::IO;
                            }
                        }
                        8 => {
                            if guarded_outputs.contains(&8) {
                                flags |= Cmd::EMISSION;
                            } else {
                                flags |= Cmd::IO;
                            }
                        }
                        9 => {
                            saw_io_off = true;
                            flags |= Cmd::IO;
                        }
                        62 | 63 | 64 => {
                            io_on_pin_check_needed = true;
                        }
                        65 => {
                            io_off_pin_check_needed = true;
                            saw_io_off = true;
                            flags |= Cmd::IO;
                        }
                        _ => return Cmd::fail_closed(),
                    }
                }
                'S' => {
                    saw_meaningful = true;
                    if *val < 0.0 {
                        return Cmd::fail_closed();
                    } else if *val > 0.0 {
                        flags |= Cmd::EMISSION;
                    } else {
                        saw_halt_word = true;
                    }
                }
                'X' | 'Y' | 'Z' | 'A' | 'B' | 'C' | 'I' | 'J' | 'K' | 'R' => {
                    saw_meaningful = true;
                    saw_axis = true;
                }
                'F' => {
                    saw_meaningful = true;
                    if *val < 0.0 {
                        return Cmd::fail_closed();
                    }
                    saw_f = true;
                }
                'P' => {
                    if saw_p {
                        return Cmd::fail_closed();
                    }
                    saw_p = true;
                    p_val = Some(*val);
                }
                'L' => {
                    if saw_l {
                        return Cmd::fail_closed();
                    }
                    saw_l = true;
                    l_val = Some(*val);
                }
                _ => return Cmd::fail_closed(),
            }
        }

        if !saw_meaningful {
            return Cmd::fail_closed();
        }

        if io_on_pin_check_needed || io_off_pin_check_needed {
            let Some(pv) = p_val else {
                return Cmd::fail_closed();
            };
            let Some(pin_i) = exact_int(pv, 1e-9) else {
                return Cmd::fail_closed();
            };
            if pin_i < 0 || pin_i > u32::MAX as i64 {
                return Cmd::fail_closed();
            }
            let pin = pin_i as u32;
            if io_on_pin_check_needed {
                if guarded_outputs.contains(&pin) {
                    flags |= Cmd::EMISSION;
                } else {
                    flags |= Cmd::IO;
                }
            }
        } else if saw_p && !saw_dwell_g && !saw_g10 {
            return Cmd::fail_closed();
        }

        if saw_g10 {
            let Some(lv) = l_val.and_then(|v| exact_int(v, 1e-9)) else {
                return Cmd::fail_closed();
            };
            if !matches!(lv, 2 | 20) {
                return Cmd::fail_closed();
            }
            if let Some(pv) = p_val {
                let Some(p_int) = exact_int(pv, 1e-9) else {
                    return Cmd::fail_closed();
                };
                if p_int < 0 {
                    return Cmd::fail_closed();
                }
            } else {
                return Cmd::fail_closed();
            }
        } else if saw_l {
            return Cmd::fail_closed();
        }

        if saw_dwell_g {
            if let Some(pv) = p_val {
                if pv < 0.0 {
                    return Cmd::fail_closed();
                }
            }
        }

        if saw_axis && (saw_motion_g || !saw_offset_g) {
            flags |= Cmd::MOTION;
        }
        if saw_f && !flags.contains(Cmd::MOTION) && !flags.contains(Cmd::EMISSION) {
            flags |= Cmd::MOTION;
        }

        if flags.contains(Cmd::EMISSION)
            || flags.contains(Cmd::MOTION)
            || flags.contains(Cmd::CONFIG)
        {
            flags
        } else if saw_halt_word && !flags.contains(Cmd::IO) {
            Cmd::HALT
        } else if saw_io_off {
            Cmd::IO | Cmd::HALT
        } else if flags.contains(Cmd::IO) {
            Cmd::IO
        } else {
            Cmd::fail_closed()
        }
    }
}

impl DriverCommandClassifier for GrblHalClassifier {
    fn driver_kind(&self) -> &str {
        "grblhal"
    }

    fn classify_raw(&self, raw_cmd: &[u8], guarded_outputs: &[u32]) -> Cmd {
        if raw_cmd.len() == 1 {
            return match raw_cmd[0] {
                RT_SOFT_RESET | RT_FEED_HOLD | RT_JOG_CANCEL => Cmd::HALT,
                RT_STATUS_QUERY => Cmd::READ,
                RT_CYCLE_START => Cmd::MOTION,
                _ => Cmd::fail_closed(),
            };
        }
        let Some(line) = sanitize_gcode_line_bytes(raw_cmd) else {
            return Cmd::fail_closed();
        };
        Self::classify_gcode_line(line, guarded_outputs)
    }

    fn describe_raw(&self, raw_cmd: &[u8]) -> String {
        if raw_cmd.len() == 1 {
            return match raw_cmd[0] {
                RT_SOFT_RESET => "RT_SOFT_RESET (0x18)".to_string(),
                RT_FEED_HOLD => "RT_FEED_HOLD ('!')".to_string(),
                RT_JOG_CANCEL => "RT_JOG_CANCEL (0x85)".to_string(),
                RT_STATUS_QUERY => "RT_STATUS_QUERY ('?')".to_string(),
                RT_CYCLE_START => "RT_CYCLE_START ('~')".to_string(),
                b => format!("RT_UNKNOWN (0x{b:02X})"),
            };
        }
        match sanitize_gcode_line_bytes(raw_cmd) {
            Some(s) => format!("gcode({s})"),
            None => format!("invalid_raw({} bytes)", raw_cmd.len()),
        }
    }
}
