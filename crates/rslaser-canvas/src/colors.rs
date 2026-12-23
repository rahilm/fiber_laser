//! Colour contrast, Machado (2009) CVD simulation, and canvas theme palettes.
//!
//! Faithful pure-Rust port of `rebuild/rslaser/ui/shell/contrast.py` and the
//! canvas token tables of `rebuild/rslaser/ui/shell/theme.py` + `layer_colors.json`.

use egui::Color32;
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

/// Compact sRGB color (0..=255 per channel, non-premultiplied).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn with_alpha(self, a: u8) -> Self {
        Self { a, ..self }
    }

    pub fn from_hex(s: &str) -> Self {
        let hex = s.trim().trim_start_matches('#');
        if hex.len() == 3 {
            let bytes = hex.as_bytes();
            let nibble = |c: u8| -> u8 {
                let d = match c {
                    b'0'..=b'9' => c - b'0',
                    b'a'..=b'f' => c - b'a' + 10,
                    b'A'..=b'F' => c - b'A' + 10,
                    _ => 0,
                };
                d * 17
            };
            return Self::rgb(nibble(bytes[0]), nibble(bytes[1]), nibble(bytes[2]));
        }
        if hex.len() >= 6 {
            let r = u8::from_str_radix(&hex[0..2], 16).unwrap_or(0);
            let g = u8::from_str_radix(&hex[2..4], 16).unwrap_or(0);
            let b = u8::from_str_radix(&hex[4..6], 16).unwrap_or(0);
            let a = if hex.len() >= 8 {
                u8::from_str_radix(&hex[6..8], 16).unwrap_or(255)
            } else {
                255
            };
            return Self::rgba(r, g, b, a);
        }
        Self::rgb(0, 0, 0)
    }

    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    pub fn to_rgb_f64(self) -> (f64, f64, f64) {
        (
            f64::from(self.r) / 255.0,
            f64::from(self.g) / 255.0,
            f64::from(self.b) / 255.0,
        )
    }

    pub fn from_rgb_f64(r: f64, g: f64, b: f64) -> Self {
        let ch = |v: f64| -> u8 {
            // Match Python round(v * 255) -> round_ties_even()
            (v * 255.0).round_ties_even().clamp(0.0, 255.0) as u8
        };
        Self::rgb(ch(r), ch(g), ch(b))
    }

    pub fn to_rgba_f32(self) -> [f32; 4] {
        [
            f32::from(self.r) / 255.0,
            f32::from(self.g) / 255.0,
            f32::from(self.b) / 255.0,
            f32::from(self.a) / 255.0,
        ]
    }

    pub fn to_linear_f32(self) -> [f32; 4] {
        [
            srgb_to_linear(f64::from(self.r) / 255.0) as f32,
            srgb_to_linear(f64::from(self.g) / 255.0) as f32,
            srgb_to_linear(f64::from(self.b) / 255.0) as f32,
            f32::from(self.a) / 255.0,
        ]
    }

    pub fn to_color32(self) -> Color32 {
        Color32::from_rgba_unmultiplied(self.r, self.g, self.b, self.a)
    }

    pub fn to_tiny_skia(self) -> tiny_skia::Color {
        tiny_skia::Color::from_rgba8(self.r, self.g, self.b, self.a)
    }

    /// Match Qt `QColor::lighter(factor)` in HSV space (e.g. `factor = 160` -> 1.6x V).
    pub fn lighter(self, factor: f64) -> Self {
        let (r, g, b) = self.to_rgb_f64();
        let (h, s, v) = rgb_to_hsv(r, g, b);
        let new_v = v * (factor / 100.0);
        let (nr, ng, nb) = if new_v > 1.0 {
            let excess = new_v - 1.0;
            hsv_to_rgb(h, (s - excess).max(0.0), 1.0)
        } else {
            hsv_to_rgb(h, s, new_v.max(0.0))
        };
        Self::from_rgb_f64(nr, ng, nb).with_alpha(self.a)
    }

    pub fn to_u32_rgb_key(self) -> u32 {
        (u32::from(self.r) << 16) | (u32::from(self.g) << 8) | u32::from(self.b)
    }
}

impl From<Color32> for Rgba {
    fn from(c: Color32) -> Self {
        let [r, g, b, a] = c.to_srgba_unmultiplied();
        Self::rgba(r, g, b, a)
    }
}

impl From<Rgba> for Color32 {
    fn from(c: Rgba) -> Self {
        c.to_color32()
    }
}

#[inline]
pub fn srgb_to_linear(v: f64) -> f64 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

pub fn relative_luminance(c: Rgba) -> f64 {
    let (r, g, b) = c.to_rgb_f64();
    (0.2126 * srgb_to_linear(r) + 0.7152 * srgb_to_linear(g)) + 0.0722 * srgb_to_linear(b)
}

pub fn contrast_ratio(a: Rgba, b: Rgba) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let hi = la.max(lb);
    let lo = la.min(lb);
    (hi + 0.05) / (lo + 0.05)
}

/// Python `colorsys.rgb_to_hls` port (returns h, l, s in `[0.0, 1.0]`).
pub fn rgb_to_hls(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let maxc = r.max(g).max(b);
    let minc = r.min(g).min(b);
    let sumc = maxc + minc;
    let rangec = maxc - minc;
    let l = sumc / 2.0;
    if minc == maxc {
        return (0.0, l, 0.0);
    }
    let s = if l <= 0.5 {
        rangec / sumc
    } else {
        rangec / (2.0 - sumc)
    };
    let rc = (maxc - r) / rangec;
    let gc = (maxc - g) / rangec;
    let bc = (maxc - b) / rangec;
    let h = if r == maxc {
        bc - gc
    } else if g == maxc {
        2.0 + rc - bc
    } else {
        4.0 + gc - rc
    };
    let h = (h / 6.0).rem_euclid(1.0);
    (h, l, s)
}

fn hls_v(m1: f64, m2: f64, hue: f64) -> f64 {
    let hue = hue.rem_euclid(1.0);
    if hue < 1.0 / 6.0 {
        m1 + (m2 - m1) * hue * 6.0
    } else if hue < 0.5 {
        m2
    } else if hue < 2.0 / 3.0 {
        m1 + (m2 - m1) * (2.0 / 3.0 - hue) * 6.0
    } else {
        m1
    }
}

/// Python `colorsys.hls_to_rgb` port.
pub fn hls_to_rgb(h: f64, l: f64, s: f64) -> (f64, f64, f64) {
    if s == 0.0 {
        return (l, l, l);
    }
    let m2 = if l <= 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let m1 = 2.0 * l - m2;
    (
        hls_v(m1, m2, h + 1.0 / 3.0),
        hls_v(m1, m2, h),
        hls_v(m1, m2, h - 1.0 / 3.0),
    )
}

fn rgb_to_hsv(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let maxc = r.max(g).max(b);
    let minc = r.min(g).min(b);
    let v = maxc;
    if minc == maxc {
        return (0.0, 0.0, v);
    }
    let rangec = maxc - minc;
    let s = rangec / maxc;
    let rc = (maxc - r) / rangec;
    let gc = (maxc - g) / rangec;
    let bc = (maxc - b) / rangec;
    let h = if r == maxc {
        bc - gc
    } else if g == maxc {
        2.0 + rc - bc
    } else {
        4.0 + gc - rc
    };
    ((h / 6.0).rem_euclid(1.0), s, v)
}

fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (f64, f64, f64) {
    if s == 0.0 {
        return (v, v, v);
    }
    let i = (h * 6.0).floor() as i64;
    let f = h * 6.0 - (i as f64);
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    match i.rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    }
}

pub fn adjust_for_background(color: Rgba, background: Rgba, min_ratio: f64) -> Rgba {
    if contrast_ratio(color, background) >= min_ratio {
        return color;
    }
    let (r, g, b) = color.to_rgb_f64();
    let (h, l, s) = rgb_to_hls(r, g, b);
    let darker = relative_luminance(background) > 0.18;
    let (mut lo, mut hi) = if darker { (0.0, l) } else { (l, 1.0) };
    let (br, bg, bb) = hls_to_rgb(h, if darker { lo } else { hi }, s);
    let mut best = Rgba::from_rgb_f64(br, bg, bb);
    for _ in 0..30 {
        let mid = (lo + hi) / 2.0;
        let (cr, cg, cb) = hls_to_rgb(h, mid, s);
        let cand = Rgba::from_rgb_f64(cr, cg, cb);
        if contrast_ratio(cand, background) >= min_ratio {
            best = cand;
            if darker {
                lo = mid;
            } else {
                hi = mid;
            }
        } else if darker {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    best
}

fn lab_from_linear(rgb: (f64, f64, f64)) -> (f64, f64, f64) {
    let (r, g, b) = rgb;
    let x = ((0.4124 * r + 0.3576 * g) + 0.1805 * b) / 0.95047;
    let y = (0.2126 * r + 0.7152 * g) + 0.0722 * b;
    let z = ((0.0193 * r + 0.1192 * g) + 0.9505 * b) / 1.08883;
    let f = |t: f64| -> f64 {
        if t > 0.008856 {
            t.powf(1.0 / 3.0)
        } else {
            7.787 * t + 16.0 / 116.0
        }
    };
    let fx = f(x);
    let fy = f(y);
    let fz = f(z);
    (116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz))
}

#[inline]
fn lab_dist(a: (f64, f64, f64), b: (f64, f64, f64)) -> f64 {
    let d0 = a.0 - b.0;
    let d1 = a.1 - b.1;
    let d2 = a.2 - b.2;
    ((d0 * d0 + d1 * d1) + d2 * d2).sqrt()
}

pub fn lab(c: Rgba) -> (f64, f64, f64) {
    let (r, g, b) = c.to_rgb_f64();
    lab_from_linear((srgb_to_linear(r), srgb_to_linear(g), srgb_to_linear(b)))
}

pub fn delta_e(a: Rgba, b: Rgba) -> f64 {
    lab_dist(lab(a), lab(b))
}

pub fn distinct_delta_e(colors: &[Rgba]) -> f64 {
    let mut best = f64::INFINITY;
    for i in 0..colors.len() {
        for j in (i + 1)..colors.len() {
            best = best.min(delta_e(colors[i], colors[j]));
        }
    }
    best
}

pub fn adjust_palette(
    colors: &[Rgba],
    background: Rgba,
    min_ratio: f64,
    min_delta_e: f64,
) -> Vec<Rgba> {
    let mut out: Vec<Rgba> = Vec::with_capacity(colors.len());
    for &c in colors {
        let mut ratio = min_ratio;
        let mut a = adjust_for_background(c, background, ratio);
        while !out.is_empty() && ratio < 15.0 {
            let min_d = out
                .iter()
                .map(|&o| delta_e(a, o))
                .fold(f64::INFINITY, f64::min);
            if min_d >= min_delta_e {
                break;
            }
            ratio += 1.0;
            a = adjust_for_background(c, background, ratio);
        }
        out.push(a);
    }
    out
}

/// Colour vision mode for Machado, Oliveira & Fernandes (2009), severity 1.0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VisionKind {
    Normal,
    Deutan,
    Protan,
}

pub const ALL_VISIONS: [VisionKind; 3] =
    [VisionKind::Normal, VisionKind::Deutan, VisionKind::Protan];

const DEUTAN_MATRIX: [[f64; 3]; 3] = [
    [0.367322, 0.860646, -0.227968],
    [0.280085, 0.672501, 0.047413],
    [-0.011820, 0.042940, 0.968881],
];

const PROTAN_MATRIX: [[f64; 3]; 3] = [
    [0.152286, 1.052583, -0.204868],
    [0.114503, 0.786281, 0.099216],
    [-0.003882, -0.048116, 1.051998],
];

pub fn seen_lab(c: Rgba, vision: VisionKind) -> (f64, f64, f64) {
    let (r, g, b) = c.to_rgb_f64();
    let lin = [srgb_to_linear(r), srgb_to_linear(g), srgb_to_linear(b)];
    let mapped = match vision {
        VisionKind::Normal => (lin[0], lin[1], lin[2]),
        VisionKind::Deutan | VisionKind::Protan => {
            let m = if vision == VisionKind::Deutan {
                &DEUTAN_MATRIX
            } else {
                &PROTAN_MATRIX
            };
            let ch = |row: &[f64; 3]| -> f64 {
                ((row[0] * lin[0] + row[1] * lin[1]) + row[2] * lin[2]).clamp(0.0, 1.0)
            };
            (ch(&m[0]), ch(&m[1]), ch(&m[2]))
        }
    };
    lab_from_linear(mapped)
}

/// Smallest CIE76 delta-E over normal, deuteranope, and protanope vision.
pub fn cvd_delta_e(a: Rgba, b: Rgba) -> f64 {
    ALL_VISIONS
        .iter()
        .map(|&v| lab_dist(seen_lab(a, v), seen_lab(b, v)))
        .fold(f64::INFINITY, f64::min)
}

/// Move lightness (keeping hue and saturation) until every pair is >= `min_delta_e`
/// apart across normal, deuteranope, and protanope vision.
pub fn separate_for_cvd(
    colors: &[Rgba],
    background: Rgba,
    min_ratio: f64,
    min_delta_e: f64,
    keep_normal: f64,
    rounds: usize,
) -> Vec<Rgba> {
    let mut cols = colors.to_vec();
    let n = cols.len();
    let base_l: Vec<f64> = cols
        .iter()
        .map(|&c| {
            let (r, g, b) = c.to_rgb_f64();
            rgb_to_hls(r, g, b).1
        })
        .collect();

    let steps_base: Vec<i32> = (8..95).step_by(2).collect();

    for _ in 0..rounds {
        let mut worst: Option<(f64, usize, usize)> = None;
        for i in 0..n {
            for j in (i + 1)..n {
                let d = cvd_delta_e(cols[i], cols[j]);
                if worst.is_none_or(|(wd, _, _)| d < wd) {
                    worst = Some((d, i, j));
                }
            }
        }
        let Some((d0, i, j)) = worst else {
            break;
        };
        if d0 >= min_delta_e {
            break;
        }
        let mut best: Option<(f64, usize, Rgba)> = None;
        for (k, other) in [(i, j), (j, i)] {
            let (r, g, b) = cols[k].to_rgb_f64();
            let (h, _l, s) = rgb_to_hls(r, g, b);
            let mut order = steps_base.clone();
            order.sort_by(|a, b| {
                let da = (*a as f64 / 100.0 - base_l[k]).abs();
                let db = (*b as f64 / 100.0 - base_l[k]).abs();
                da.total_cmp(&db)
            });
            for step in order {
                let lf = step as f64 / 100.0;
                let (cr, cg, cb) = hls_to_rgb(h, lf, s);
                let c = Rgba::from_rgb_f64(cr, cg, cb);
                if contrast_ratio(c, background) < min_ratio
                    || cvd_delta_e(c, cols[other]) < min_delta_e
                {
                    continue;
                }
                let mut ok = true;
                for m in 0..n {
                    if m == k || m == other {
                        continue;
                    }
                    if delta_e(c, cols[m]) < keep_normal
                        || cvd_delta_e(c, cols[m]) < d0.min(min_delta_e)
                    {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    continue;
                }
                let cost = (lf - base_l[k]).abs();
                if best.is_none_or(|(bc, _, _)| cost < bc) {
                    best = Some((cost, k, c));
                }
                break;
            }
        }
        let Some((_, k, c)) = best else {
            break;
        };
        cols[k] = c;
    }
    cols
}

/// Active theme appearance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ThemeMode {
    Light,
    #[default]
    Dark,
    HighContrast,
}

impl ThemeMode {
    pub const fn min_layer_contrast(self) -> f64 {
        match self {
            ThemeMode::Light | ThemeMode::Dark => 3.0,
            ThemeMode::HighContrast => 4.5,
        }
    }
}

/// The original 11 document layer colors (`layer_colors.json`).
pub const DEFAULT_LAYER_HEX: [&str; 11] = [
    "#00fc00", "#00fcfc", "#fc80fc", "#fcfc00", "#00a0e8", "#6e91be", "#96dce6", "#b47855",
    "#ed1c24", "#999999", "#e6e6e6",
];

pub const COLORBLIND_LIGHT_HEX: [&str; 11] = [
    "#009966", "#3399cc", "#bb6699", "#889900", "#0066aa", "#882255", "#1188ee", "#995500",
    "#aa4433", "#443322", "#224477",
];

pub const COLORBLIND_DARK_HEX: [&str; 11] = [
    "#009966", "#55bbee", "#cc77aa", "#eedd33", "#0077bb", "#993377", "#99ddee", "#dd9922",
    "#bb5500", "#bbbbaa", "#ffffee",
];

pub const COLORBLIND_HIGH_CONTRAST_HEX: [&str; 11] = [
    "#009966", "#55bbee", "#cc77aa", "#eedd33", "#4477bb", "#ff7788", "#99ddee", "#dd9900",
    "#cc5500", "#bbccbb", "#ffffff",
];

pub const LAYER_CVD_DELTA_E: f64 = 10.0;
pub const COLORBLIND_DELTA_E: f64 = 15.0;

/// Selection band colors matching `ICON_TINTS["info"]` and `ICON_TINTS["success"]`.
pub const SELECTION_WINDOW_COLOR: Rgba = Rgba::rgb(0x1c, 0x7e, 0xd6);
pub const SELECTION_CROSSING_COLOR: Rgba = Rgba::rgb(0x2f, 0x9e, 0x44);

/// All semantic canvas color roles (`c_*` from `theme.py`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanvasPalette {
    pub background: Rgba,
    pub table: Rgba,
    pub axis_x: Rgba,
    pub axis_y: Rgba,
    pub cut: Rgba,
    pub gap: Rgba,
    pub rapid: Rgba,
    pub track: Rgba,
    pub unclosed: Rgba,
    pub selected: Rgba,
    pub start: Rgba,
    pub index: Rgba,
    pub bbox: Rgba,
    pub arrow: Rgba,
    pub head: Rgba,
    pub marker: Rgba,
    pub sim: Rgba,
    pub ruler: Rgba,
    pub done: Rgba,
    pub preview_cut: Rgba,
    pub preview_rapid: Rgba,
    pub preview_head: Rgba,
    pub preview_head_off: Rgba,
    pub preview: Rgba,
    pub preview_alert: Rgba,
    pub lead_in: Rgba,
    pub lead_out: Rgba,
    pub kerf: Rgba,
    pub pierce: Rgba,
}

impl CanvasPalette {
    pub fn for_theme(theme: ThemeMode) -> Self {
        let h = Rgba::from_hex;
        match theme {
            ThemeMode::Light => Self {
                background: h("#fbfbfa"),
                table: h("#8b9099"),
                axis_x: h("#c62828"),
                axis_y: h("#2e7d32"),
                cut: h("#3a3f46"),
                gap: h("#555544"),
                rapid: h("#3355dd"),
                track: h("#1b5fc1"),
                unclosed: h("#d00000"),
                selected: h("#101418"),
                start: h("#101418"),
                index: h("#5c3a00"),
                bbox: h("#7b818b"),
                arrow: h("#101418"),
                head: h("#101418"),
                marker: h("#004466"),
                sim: h("#101418"),
                ruler: h("#59616d"),
                done: h("#777777"),
                preview_cut: h("#d47200"),
                preview_rapid: h("#1f6fd1"),
                preview_head: h("#d62828"),
                preview_head_off: h("#7b818b"),
                preview: h("#8a6d00"),
                preview_alert: h("#c62828"),
                lead_in: h("#dd44aa"),
                lead_out: h("#4c1d95"),
                kerf: h("#666600"),
                pierce: h("#1199bb"),
            },
            ThemeMode::Dark => Self {
                background: h("#000000"),
                table: h("#606060"),
                axis_x: h("#c04040"),
                axis_y: h("#40c040"),
                cut: h("#d0d0d0"),
                gap: h("#997766"),
                rapid: h("#5577ff"),
                track: h("#4d8ff0"),
                unclosed: h("#ff0000"),
                selected: h("#ffffff"),
                start: h("#ffffff"),
                index: h("#ffd700"),
                bbox: h("#707070"),
                arrow: h("#ffffff"),
                head: h("#ffffff"),
                marker: h("#aaffcc"),
                sim: h("#ffffff"),
                ruler: h("#a3aab4"),
                done: h("#606060"),
                preview_cut: h("#ff8a00"),
                preview_rapid: h("#4da3ff"),
                preview_head: h("#ff3030"),
                preview_head_off: h("#c0c0c0"),
                preview: h("#e6e600"),
                preview_alert: h("#e53935"),
                lead_in: h("#ff4fa0"),
                lead_out: h("#c4a6ff"),
                kerf: h("#cccc55"),
                pierce: h("#33ccdd"),
            },
            ThemeMode::HighContrast => Self {
                background: h("#000000"),
                table: h("#bdbdbd"),
                axis_x: h("#ff5252"),
                axis_y: h("#69f0ae"),
                cut: h("#ffffff"),
                gap: h("#999977"),
                rapid: h("#82b1ff"),
                track: h("#44cc33"),
                unclosed: h("#ff1744"),
                selected: h("#ffffff"),
                start: h("#ffffff"),
                index: h("#ffff00"),
                bbox: h("#bdbdbd"),
                arrow: h("#ffffff"),
                head: h("#00e5ff"),
                marker: h("#69f0ae"),
                sim: h("#ffffff"),
                ruler: h("#ffffff"),
                done: h("#777777"),
                preview_cut: h("#ff6d00"),
                preview_rapid: h("#82b1ff"),
                preview_head: h("#ff1744"),
                preview_head_off: h("#ffffff"),
                preview: h("#ffff00"),
                preview_alert: h("#ff5252"),
                lead_in: h("#ff80ab"),
                lead_out: h("#9e6bff"),
                kerf: h("#eeee66"),
                pierce: h("#cc55cc"),
            },
        }
    }
}

pub fn default_layer_colors() -> [Rgba; 11] {
    DEFAULT_LAYER_HEX.map(Rgba::from_hex)
}

pub fn okabe_ito_layer_colors(theme: ThemeMode) -> [Rgba; 11] {
    match theme {
        ThemeMode::Light => COLORBLIND_LIGHT_HEX.map(Rgba::from_hex),
        ThemeMode::Dark => COLORBLIND_DARK_HEX.map(Rgba::from_hex),
        ThemeMode::HighContrast => COLORBLIND_HIGH_CONTRAST_HEX.map(Rgba::from_hex),
    }
}

type LayerCacheKey = (Vec<u32>, u32, u64);
static LAYER_CACHE: LazyLock<Mutex<IndexMap<LayerCacheKey, Vec<Rgba>>>> =
    LazyLock::new(|| Mutex::new(IndexMap::new()));

/// Solve display layer colors for `theme`: WCAG contrast-adjusted against the canvas background
/// (`3:1` Light/Dark, `4.5:1` HighContrast), distinct for normal vision (`>= 12 ΔE`), and
/// separated for deuteranope/protanope vision (`>= 10 ΔE`).
pub fn solved_layer_colors(theme: ThemeMode, base: Option<&[Rgba]>) -> Vec<Rgba> {
    let default_base = default_layer_colors();
    let cols: &[Rgba] = base.unwrap_or(&default_base);
    let bg = CanvasPalette::for_theme(theme).background;
    let ratio = theme.min_layer_contrast();
    let key: LayerCacheKey = (
        cols.iter().map(|c| c.to_u32_rgb_key()).collect(),
        bg.to_u32_rgb_key(),
        ratio.to_bits(),
    );
    {
        let cache = LAYER_CACHE.lock();
        if let Some(hit) = cache.get(&key) {
            return hit.clone();
        }
    }
    let adjusted = adjust_palette(cols, bg, ratio, 12.0);
    let solved = separate_for_cvd(&adjusted, bg, ratio, LAYER_CVD_DELTA_E, 12.0, 40);
    let mut cache = LAYER_CACHE.lock();
    cache.insert(key, solved.clone());
    solved
}

/// Resolved theme bundle used by all rendering backends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTheme {
    pub mode: ThemeMode,
    pub colorblind_palette: bool,
    pub palette: CanvasPalette,
    pub layers: Vec<Rgba>,
}

impl ResolvedTheme {
    pub fn new(mode: ThemeMode, colorblind_palette: bool) -> Self {
        let palette = CanvasPalette::for_theme(mode);
        let layers = if colorblind_palette {
            okabe_ito_layer_colors(mode).to_vec()
        } else {
            solved_layer_colors(mode, None)
        };
        Self {
            mode,
            colorblind_palette,
            palette,
            layers,
        }
    }

    pub fn layer_color(&self, layer: u8) -> Rgba {
        self.layers[(layer as usize) % self.layers.len()]
    }
}
