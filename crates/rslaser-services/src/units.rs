//! Metric/imperial display unit formatting, fractional/feet-inch/comma-decimal expression
//! parsing (`1/8"`, `2'6"`, `2' 6 1/2"`, `3,2 mm`), and zero-drift round-trip conversion.
//! Internal values ALWAYS stay in canonical metric units (mm, mm/s, mm/s², bar, kg, l/min).

use rslaser_model::py312_fsum;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const MM_PER_IN: f64 = 25.4;
pub const MM_PER_FT: f64 = 304.8;
pub const KG_PER_LB: f64 = 0.453_592_37;
pub const G_STANDARD: f64 = 9806.65;
pub const L_PER_FT3: f64 = 28.316_846_592;
pub const BAR_PER_PSI: f64 = KG_PER_LB * G_STANDARD / 1e3 / 645.16 * 10.0;

const LRM: char = '\u{200e}';

#[derive(Debug, Error)]
pub enum UnitsError {
    #[error("cannot parse quantity '{input}' as {kind:?}")]
    Parse { input: String, kind: QuantityKind },
    #[error("unknown unit '{0}'")]
    UnknownUnit(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitSystem {
    #[default]
    Metric,
    Imperial,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuantityKind {
    Length,
    SmallLength,
    LongLength,
    Speed,
    Accel,
    Jerk,
    Area,
    LargeArea,
    Volume,
    Flow,
    Mass,
    Density,
    Pressure,
    Time,
    Angle,
}

impl QuantityKind {
    const fn family(self) -> &'static str {
        match self {
            Self::Length | Self::SmallLength | Self::LongLength => "length",
            Self::Speed => "speed",
            Self::Accel => "accel",
            Self::Jerk => "jerk",
            Self::Area | Self::LargeArea => "area",
            Self::Volume => "volume",
            Self::Flow => "flow",
            Self::Mass => "mass",
            Self::Density => "density",
            Self::Pressure => "pressure",
            Self::Time => "time",
            Self::Angle => "angle",
        }
    }

    const fn internal_unit(self) -> &'static str {
        match self {
            Self::Length | Self::SmallLength | Self::LongLength => "mm",
            Self::Speed => "mm/s",
            Self::Accel => "mm/s²",
            Self::Jerk => "mm/s³",
            Self::Area | Self::LargeArea => "mm²",
            Self::Volume => "l",
            Self::Flow => "l/min",
            Self::Mass => "kg",
            Self::Density => "g/cm³",
            Self::Pressure => "bar",
            Self::Time => "s",
            Self::Angle => "°",
        }
    }

    const fn decimals(self, unit: &str) -> usize {
        match (self, unit.as_bytes()) {
            (Self::Length, b"mm") => 2,
            (Self::Length, b"cm") => 3,
            (Self::Length, b"m") => 4,
            (Self::Length, b"in") => 3,
            (Self::Length, b"ft") => 4,
            (Self::SmallLength, b"mm") => 3,
            (Self::SmallLength, b"in") => 4,
            (Self::LongLength, b"m") => 2,
            (Self::LongLength, b"ft") => 1,
            (Self::Speed, b"mm/s") => 1,
            (Self::Speed, b"mm/min") => 0,
            (Self::Speed, b"m/min") => 2,
            (Self::Speed, b"m/s") => 3,
            (Self::Speed, b"in/s") => 2,
            (Self::Speed, b"in/min") => 1,
            (Self::Speed, b"ft/min") => 1,
            (Self::Accel, b"mm/s\xc2\xb2") => 0,
            (Self::Accel, b"m/s\xc2\xb2") => 3,
            (Self::Accel, b"in/s\xc2\xb2") => 1,
            (Self::Accel, b"ft/s\xc2\xb2") => 2,
            (Self::Accel, b"g") => 3,
            (Self::Jerk, _) => 0,
            (Self::Area, b"mm\xc2\xb2") => 0,
            (Self::Area, b"cm\xc2\xb2") => 1,
            (Self::Area, b"m\xc2\xb2") => 4,
            (Self::Area, b"in\xc2\xb2") => 2,
            (Self::Area, b"ft\xc2\xb2") => 3,
            (Self::LargeArea, b"m\xc2\xb2") => 2,
            (Self::LargeArea, b"ft\xc2\xb2") => 1,
            (Self::Volume, b"l") => 1,
            (Self::Volume, b"m\xc2\xb3") => 3,
            (Self::Flow, b"l/min") => 1,
            (Self::Flow, b"m\xc2\xb3/h") => 2,
            (Self::Flow, b"ft\xc2\xb3/h") => 1,
            (Self::Mass, b"g") => 0,
            (Self::Mass, _) => 2,
            (Self::Density, b"g/cm\xc2\xb3") => 3,
            (Self::Density, b"lb/in\xc2\xb3") => 4,
            (Self::Density, b"kg/m\xc2\xb3") => 0,
            (Self::Density, b"lb/ft\xc2\xb3") => 1,
            (Self::Pressure, b"bar") => 2,
            (Self::Pressure, b"MPa") => 3,
            (Self::Pressure, b"kPa") => 0,
            (Self::Pressure, b"psi") => 1,
            (Self::Time, _) | (Self::Angle, _) => 2,
            _ => 2,
        }
    }
}

fn canonical_unit(unit: &str) -> &'static str {
    let trimmed = unit.trim();
    match trimmed {
        "mm" => "mm",
        "cm" => "cm",
        "m" => "m",
        "in" => "in",
        "ft" => "ft",
        "µm" => "µm",
        "mm/s" => "mm/s",
        "mm/min" => "mm/min",
        "m/min" => "m/min",
        "m/s" => "m/s",
        "in/s" => "in/s",
        "in/min" => "in/min",
        "ft/min" => "ft/min",
        "mm/s²" => "mm/s²",
        "m/s²" => "m/s²",
        "in/s²" => "in/s²",
        "ft/s²" => "ft/s²",
        "g" => "g",
        "mm/s³" => "mm/s³",
        "m/s³" => "m/s³",
        "in/s³" => "in/s³",
        "ft/s³" => "ft/s³",
        "mm²" => "mm²",
        "cm²" => "cm²",
        "m²" => "m²",
        "in²" => "in²",
        "ft²" => "ft²",
        "l" => "l",
        "m³" => "m³",
        "cm³" => "cm³",
        "ft³" => "ft³",
        "in³" => "in³",
        "l/min" => "l/min",
        "l/h" => "l/h",
        "m³/h" => "m³/h",
        "ft³/h" => "ft³/h",
        "ft³/min" => "ft³/min",
        "kg" => "kg",
        "t" => "t",
        "lb" => "lb",
        "oz" => "oz",
        "g/cm³" => "g/cm³",
        "kg/m³" => "kg/m³",
        "lb/in³" => "lb/in³",
        "lb/ft³" => "lb/ft³",
        "bar" => "bar",
        "MPa" => "MPa",
        "kPa" => "kPa",
        "psi" => "psi",
        "s" => "s",
        "ms" => "ms",
        "min" => "min",
        "h" => "h",
        "°" => "°",
        _ => match trimmed.to_lowercase().as_str() {
            "\"" | "″" | "in." | "inch" | "inches" => "in",
            "'" | "′" | "feet" | "foot" => "ft",
            "ipm" => "in/min",
            "ips" | "in/sec" => "in/s",
            "mm/sec" | "mm / s" => "mm/s",
            "fpm" | "sfm" => "ft/min",
            "mm/s2" | "mm/s^2" | "mm / s2" => "mm/s²",
            "in/s2" | "in/s^2" => "in/s²",
            "m/s2" | "m/s^2" => "m/s²",
            "mm/s3" => "mm/s³",
            "in/s3" => "in/s³",
            "mm2" | "mm^2" => "mm²",
            "m2" | "m^2" => "m²",
            "in2" | "in^2" | "sq in" | "sqin" => "in²",
            "ft2" | "ft^2" | "sq ft" | "sqft" => "ft²",
            "cm2" => "cm²",
            "liter" | "litre" | "liters" | "litres" | "l" => "l",
            "m3" => "m³",
            "ft3" | "cu ft" | "cf" => "ft³",
            "in3" => "in³",
            "cm3" | "cc" => "cm³",
            "lpm" => "l/min",
            "scfh" | "cfh" | "ft3/h" => "ft³/h",
            "scfm" | "cfm" | "ft3/min" => "ft³/min",
            "m3/h" => "m³/h",
            "lbs" | "pound" | "pounds" => "lb",
            "kgs" => "kg",
            "g/cm3" | "g/cc" => "g/cm³",
            "kg/m3" => "kg/m³",
            "lb/in3" => "lb/in³",
            "lb/ft3" => "lb/ft³",
            "mpa" => "MPa",
            "kpa" => "kPa",
            "psig" => "psi",
            "deg" => "°",
            "um" => "µm",
            "sec" => "s",
            "msec" => "ms",
            _ => "",
        },
    }
}

fn unit_info(canonical: &str) -> Option<(&'static str, f64)> {
    let info = match canonical {
        // length (base: mm)
        "mm" => ("length", 1.0),
        "cm" => ("length", 10.0),
        "m" => ("length", 1000.0),
        "in" => ("length", MM_PER_IN),
        "ft" => ("length", MM_PER_FT),
        "µm" => ("length", 1e-3),
        // speed (base: mm/s)
        "mm/s" => ("speed", 1.0),
        "mm/min" => ("speed", 1.0 / 60.0),
        "m/min" => ("speed", 1000.0 / 60.0),
        "m/s" => ("speed", 1000.0),
        "in/s" => ("speed", MM_PER_IN),
        "in/min" => ("speed", MM_PER_IN / 60.0),
        "ft/min" => ("speed", MM_PER_FT / 60.0),
        // accel (base: mm/s²)
        "mm/s²" => ("accel", 1.0),
        "m/s²" => ("accel", 1000.0),
        "in/s²" => ("accel", MM_PER_IN),
        "ft/s²" => ("accel", MM_PER_FT),
        "g" => ("accel", G_STANDARD),
        // jerk (base: mm/s³)
        "mm/s³" => ("jerk", 1.0),
        "m/s³" => ("jerk", 1000.0),
        "in/s³" => ("jerk", MM_PER_IN),
        "ft/s³" => ("jerk", MM_PER_FT),
        // area (base: mm²)
        "mm²" => ("area", 1.0),
        "cm²" => ("area", 100.0),
        "m²" => ("area", 1e6),
        "in²" => ("area", 645.16),
        "ft²" => ("area", 92_903.04),
        // volume (base: l)
        "l" => ("volume", 1.0),
        "m³" => ("volume", 1000.0),
        "cm³" => ("volume", 1e-3),
        "ft³" => ("volume", L_PER_FT3),
        "in³" => ("volume", 0.016_387_064),
        // flow (base: l/min)
        "l/min" => ("flow", 1.0),
        "l/h" => ("flow", 1.0 / 60.0),
        "m³/h" => ("flow", 1000.0 / 60.0),
        "ft³/h" => ("flow", L_PER_FT3 / 60.0),
        "ft³/min" => ("flow", L_PER_FT3),
        // mass (base: kg)
        "kg" => ("mass", 1.0),
        "t" => ("mass", 1000.0),
        "lb" => ("mass", KG_PER_LB),
        "oz" => ("mass", KG_PER_LB / 16.0),
        // density (base: g/cm³)
        "g/cm³" => ("density", 1.0),
        "kg/m³" => ("density", 1e-3),
        "lb/in³" => (
            "density",
            KG_PER_LB * 1e3 / ((MM_PER_IN * MM_PER_IN * MM_PER_IN) / 1e3),
        ),
        "lb/ft³" => (
            "density",
            KG_PER_LB * 1e3 / ((MM_PER_FT * MM_PER_FT * MM_PER_FT) / 1e3),
        ),
        // pressure (base: bar)
        "bar" => ("pressure", 1.0),
        "MPa" => ("pressure", 10.0),
        "kPa" => ("pressure", 0.01),
        "psi" => ("pressure", BAR_PER_PSI),
        // time (base: s)
        "s" => ("time", 1.0),
        "ms" => ("time", 1e-3),
        "min" => ("time", 60.0),
        "h" => ("time", 3600.0),
        // angle (base: °)
        "°" => ("angle", 1.0),
        _ => return None,
    };
    Some(info)
}

fn is_bidi_char(c: char) -> bool {
    matches!(
        c,
        '\u{200e}'
            | '\u{200f}'
            | '\u{2066}'
            | '\u{2067}'
            | '\u{2068}'
            | '\u{2069}'
            | '\u{202a}'
            | '\u{202b}'
            | '\u{202c}'
    )
}

fn parse_number_token(s: &str, start: usize) -> Option<(f64, usize)> {
    let bytes = s.as_bytes();
    let n = bytes.len();
    let mut i = start;
    while i < n && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= n {
        return None;
    }

    let mut sign = 1.0_f64;
    if bytes[i] == b'-' {
        sign = -1.0;
        i += 1;
    } else if bytes[i] == b'+' {
        i += 1;
    }
    while i < n && bytes[i].is_ascii_whitespace() {
        i += 1;
    }

    let scan_digits = |mut p: usize| -> (usize, usize) {
        let s0 = p;
        while p < n && bytes[p].is_ascii_digit() {
            p += 1;
        }
        (s0, p)
    };

    // Case 1: whole + (' ' | '-') + numerator + '/' + denominator  (e.g. "1 1/2", "1-1/2")
    let (w0, w1) = scan_digits(i);
    if w1 > w0 {
        let mut p = w1;
        let has_sep = if p < n && (bytes[p] == b'-' || bytes[p].is_ascii_whitespace()) {
            let sep_start = p;
            while p < n && (bytes[p].is_ascii_whitespace() || bytes[p] == b'-') {
                p += 1;
            }
            p > sep_start
        } else {
            false
        };
        if has_sep {
            let (fn0, fn1) = scan_digits(p);
            if fn1 > fn0 {
                let mut q = fn1;
                while q < n && bytes[q].is_ascii_whitespace() {
                    q += 1;
                }
                if q < n && bytes[q] == b'/' {
                    q += 1;
                    while q < n && bytes[q].is_ascii_whitespace() {
                        q += 1;
                    }
                    let (fd0, fd1) = scan_digits(q);
                    if fd1 > fd0 {
                        let whole: f64 = s[w0..w1].parse().ok()?;
                        let num: f64 = s[fn0..fn1].parse().ok()?;
                        let den: f64 = s[fd0..fd1].parse().ok()?;
                        if den == 0.0 {
                            return None;
                        }
                        return Some((sign * (whole + num / den), fd1));
                    }
                }
            }
        }

        // Case 2: simple fraction "1/8"
        let mut p = w1;
        while p < n && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        if p < n && bytes[p] == b'/' {
            p += 1;
            while p < n && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            let (d0, d1) = scan_digits(p);
            if d1 > d0 {
                let num: f64 = s[w0..w1].parse().ok()?;
                let den: f64 = s[d0..d1].parse().ok()?;
                if den == 0.0 {
                    return None;
                }
                return Some((sign * (num / den), d1));
            }
        }
    }

    // Case 3: decimal number (e.g. "3.2", "3,2", ".5", "1e3")
    let num_start = i;
    let mut saw_digit = false;
    while i < n && bytes[i].is_ascii_digit() {
        saw_digit = true;
        i += 1;
    }
    if i < n && (bytes[i] == b'.' || bytes[i] == b',') {
        i += 1;
        while i < n && bytes[i].is_ascii_digit() {
            saw_digit = true;
            i += 1;
        }
    }
    if !saw_digit {
        return None;
    }
    if i < n && (bytes[i] == b'e' || bytes[i] == b'E') {
        let e_pos = i;
        i += 1;
        if i < n && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < n && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            i = e_pos;
        }
    }
    let normalized = s[num_start..i].replace(',', ".");
    let val: f64 = normalized.parse().ok()?;
    if !val.is_finite() {
        return None;
    }
    Some((sign * val, i))
}

fn parse_unit_text(s: &str, start: usize) -> (String, usize) {
    let mut i = start;
    while i < s.len() && s.as_bytes()[i].is_ascii_whitespace() {
        i += 1;
    }
    let u_start = i;
    // Stop when the next number term starts (digit, or sign followed by digit/decimal).
    let chars: Vec<(usize, char)> = s[u_start..].char_indices().collect();
    let mut end = s.len();
    for (ci, &(off, ch)) in chars.iter().enumerate() {
        if ch.is_ascii_digit() {
            end = u_start + off;
            break;
        }
        if (ch == '+' || ch == '-' || ch == '.' || ch == ',')
            && let Some(&(_, next_ch)) = chars.get(ci + 1)
            && next_ch.is_ascii_digit()
        {
            end = u_start + off;
            break;
        }
    }
    let unit = s[u_start..end].trim().to_string();
    (unit, end)
}

/// Active unit formatting & parsing configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Units {
    pub system: UnitSystem,
    pub decimal_point: char,
    pub rtl: bool,
}

impl Default for Units {
    fn default() -> Self {
        Self::metric()
    }
}

impl Units {
    pub const fn metric() -> Self {
        Self {
            system: UnitSystem::Metric,
            decimal_point: '.',
            rtl: false,
        }
    }

    pub const fn imperial() -> Self {
        Self {
            system: UnitSystem::Imperial,
            decimal_point: '.',
            rtl: false,
        }
    }

    pub fn with_decimal_point(mut self, decimal_point: char) -> Self {
        self.decimal_point = if decimal_point == ',' { ',' } else { '.' };
        self
    }

    pub fn with_rtl(mut self, rtl: bool) -> Self {
        self.rtl = rtl;
        self
    }

    pub fn suffix(&self, kind: QuantityKind) -> &'static str {
        match (self.system, kind) {
            (UnitSystem::Metric, QuantityKind::Length | QuantityKind::SmallLength) => "mm",
            (UnitSystem::Metric, QuantityKind::LongLength) => "m",
            (UnitSystem::Metric, QuantityKind::Speed) => "mm/s",
            (UnitSystem::Metric, QuantityKind::Accel) => "mm/s²",
            (UnitSystem::Metric, QuantityKind::Jerk) => "mm/s³",
            (UnitSystem::Metric, QuantityKind::Area) => "mm²",
            (UnitSystem::Metric, QuantityKind::LargeArea) => "m²",
            (UnitSystem::Metric, QuantityKind::Volume) => "l",
            (UnitSystem::Metric, QuantityKind::Flow) => "l/min",
            (UnitSystem::Metric, QuantityKind::Mass) => "kg",
            (UnitSystem::Metric, QuantityKind::Density) => "g/cm³",
            (UnitSystem::Metric, QuantityKind::Pressure) => "bar",
            (UnitSystem::Imperial, QuantityKind::Length | QuantityKind::SmallLength) => "in",
            (UnitSystem::Imperial, QuantityKind::LongLength) => "ft",
            (UnitSystem::Imperial, QuantityKind::Speed) => "in/min",
            (UnitSystem::Imperial, QuantityKind::Accel) => "in/s²",
            (UnitSystem::Imperial, QuantityKind::Jerk) => "in/s³",
            (UnitSystem::Imperial, QuantityKind::Area) => "in²",
            (UnitSystem::Imperial, QuantityKind::LargeArea) => "ft²",
            (UnitSystem::Imperial, QuantityKind::Volume) => "ft³",
            (UnitSystem::Imperial, QuantityKind::Flow) => "ft³/h",
            (UnitSystem::Imperial, QuantityKind::Mass) => "lb",
            (UnitSystem::Imperial, QuantityKind::Density) => "lb/in³",
            (UnitSystem::Imperial, QuantityKind::Pressure) => "psi",
            (_, QuantityKind::Time) => "s",
            (_, QuantityKind::Angle) => "°",
        }
    }

    pub fn convert(value: f64, from_unit: &str, to_unit: &str) -> Result<f64, UnitsError> {
        let src = canonical_unit(from_unit);
        let dst = canonical_unit(to_unit);
        if src.is_empty() {
            return Err(UnitsError::UnknownUnit(from_unit.to_string()));
        }
        if dst.is_empty() {
            return Err(UnitsError::UnknownUnit(to_unit.to_string()));
        }
        if src == dst {
            return Ok(value);
        }
        let (fs, src_factor) =
            unit_info(src).ok_or_else(|| UnitsError::UnknownUnit(from_unit.to_string()))?;
        let (fd, dst_factor) =
            unit_info(dst).ok_or_else(|| UnitsError::UnknownUnit(to_unit.to_string()))?;
        if fs != fd {
            return Err(UnitsError::UnknownUnit(format!(
                "incompatible units '{from_unit}' -> '{to_unit}'"
            )));
        }
        Ok(value * src_factor / dst_factor)
    }

    pub fn to_display(&self, canonical_value: f64, kind: QuantityKind) -> f64 {
        let src = kind.internal_unit();
        let dst = self.suffix(kind);
        Self::convert(canonical_value, src, dst).unwrap_or(canonical_value)
    }

    pub fn from_display(&self, display_value: f64, kind: QuantityKind) -> f64 {
        let src = self.suffix(kind);
        let dst = kind.internal_unit();
        Self::convert(display_value, src, dst).unwrap_or(display_value)
    }

    pub fn fmt(&self, canonical_value: f64, kind: QuantityKind) -> String {
        let unit = self.suffix(kind);
        let val = self.to_display(canonical_value, kind);
        let dec = kind.decimals(unit);
        let mut num = format!("{val:.dec$}");
        if self.decimal_point == ',' {
            num = num.replace('.', ",");
        }
        if self.rtl {
            format!("{LRM}{num} {unit}")
        } else {
            format!("{num} {unit}")
        }
    }

    /// Parse numbers, unit suffixes, fractions (`1/8"`), compound feet/inches
    /// (`2'6"`, `2' 6 1/2"`), aliases (`ipm`, `psi`), and decimal commas (`3,2`).
    pub fn parse(&self, text: &str, kind: QuantityKind) -> Result<f64, UnitsError> {
        let cleaned: String = text.chars().filter(|&c| !is_bidi_char(c)).collect();
        let s = cleaned.trim();
        let err = || UnitsError::Parse {
            input: text.to_string(),
            kind,
        };
        if s.is_empty() {
            return Err(err());
        }

        let family = kind.family();
        let internal = kind.internal_unit();
        let default_unit = self.suffix(kind);

        let mut pos = 0usize;
        let mut terms = Vec::new();
        while pos < s.len() {
            while pos < s.len() && s.as_bytes()[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos >= s.len() {
                break;
            }
            let (val, next_pos) = parse_number_token(s, pos).ok_or_else(err)?;
            let (unit_raw, after_unit) = parse_unit_text(s, next_pos);
            let unit = if unit_raw.is_empty() {
                default_unit
            } else {
                let c = canonical_unit(&unit_raw);
                if c.is_empty() {
                    return Err(err());
                }
                c
            };
            let (ufam, _) = unit_info(unit).ok_or_else(err)?;
            if ufam != family {
                return Err(err());
            }
            terms.push(Self::convert(val, unit, internal).map_err(|_| err())?);
            pos = after_unit;
        }

        if terms.is_empty() {
            return Err(err());
        }
        Ok(py312_fsum(terms.into_iter()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn units_match_all_fixture_format_and_parse_cases() {
        let raw = std::fs::read("../../test-fixtures/ui_services_catalog.json").unwrap();
        let parsed: Value = serde_json::from_slice(&raw).unwrap();

        let parse_kind = |k: &str| match k {
            "length" => QuantityKind::Length,
            "small_length" => QuantityKind::SmallLength,
            "long_length" => QuantityKind::LongLength,
            "speed" => QuantityKind::Speed,
            "accel" => QuantityKind::Accel,
            "pressure" => QuantityKind::Pressure,
            other => panic!("unexpected kind {other}"),
        };

        for fc in parsed["units"]["format_cases"].as_array().unwrap() {
            let sys = if fc["system"].as_str().unwrap() == "imperial" {
                UnitSystem::Imperial
            } else {
                UnitSystem::Metric
            };
            let dp = fc["decimal_point"]
                .as_str()
                .unwrap()
                .chars()
                .next()
                .unwrap();
            let rtl = fc["rtl"].as_bool().unwrap();
            let kind = parse_kind(fc["kind"].as_str().unwrap());
            let mm_v = fc["mm_value"]["v"].as_f64().unwrap();
            let expected = fc["formatted"].as_str().unwrap();
            let u = Units {
                system: sys,
                decimal_point: dp,
                rtl,
            };
            assert_eq!(u.fmt(mm_v, kind), expected, "format mismatch for {fc}");
            let disp = u.to_display(mm_v, kind);
            let back = u.from_display(disp, kind);
            assert!((back - mm_v).abs() <= 1e-11, "roundtrip drift for {fc}");
        }

        for pc in parsed["units"]["parse_cases"].as_array().unwrap() {
            let kind = parse_kind(pc["kind"].as_str().unwrap());
            let text = pc["text"].as_str().unwrap();
            let expected = pc["canonical"]["v"].as_f64().unwrap();
            let got = Units::metric().parse(text, kind).unwrap();
            assert!(
                (got - expected).abs() <= 1e-6,
                "parse mismatch for {text}: {got} vs {expected}"
            );
        }
    }
}
