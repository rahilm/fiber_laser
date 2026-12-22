//! Y-up millimeter `Camera2D` and adaptive metric/imperial ruler math.

use serde::{Deserialize, Serialize};

pub const WORLD_MIN_MM: f64 = -1_000_000.0;
pub const WORLD_MAX_MM: f64 = 1_000_000.0;
pub const WHEEL_ZOOM_IN: f64 = 1.25;
pub const WHEEL_ZOOM_OUT: f64 = 0.8;
pub const MIN_SCALE_PX_PER_MM: f64 = 1e-6;
pub const MAX_SCALE_PX_PER_MM: f64 = 1e6;

/// Half-away-from-zero rounding matching Qt's `qRound`.
#[inline]
pub fn qround(x: f64) -> i32 {
    if x >= 0.0 {
        (x + 0.5).floor() as i32
    } else {
        -((-x + 0.5).floor() as i32)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FitMode {
    Drawing,
    Table,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum LengthUnit {
    #[default]
    Millimeter,
    Centimeter,
    Meter,
    Inch,
    Foot,
}

impl LengthUnit {
    pub const fn mm_per_unit(self) -> f64 {
        match self {
            LengthUnit::Millimeter => 1.0,
            LengthUnit::Centimeter => 10.0,
            LengthUnit::Meter => 1000.0,
            LengthUnit::Inch => 25.4,
            LengthUnit::Foot => 304.8,
        }
    }

    pub const fn suffix(self) -> &'static str {
        match self {
            LengthUnit::Millimeter => "mm",
            LengthUnit::Centimeter => "cm",
            LengthUnit::Meter => "m",
            LengthUnit::Inch => "in",
            LengthUnit::Foot => "ft",
        }
    }
}

/// Adaptive ruler/grid major & minor step in millimeters, matching `canvas.py::ruler_step`.
pub fn ruler_step(px_per_mm: f64, unit: LengthUnit, min_px: f64) -> (f64, f64) {
    let mm_per_unit = unit.mm_per_unit();
    let px_per_mm = px_per_mm.max(1e-12);
    match unit {
        LengthUnit::Inch | LengthUnit::Foot => {
            const INCH_STEPS: [(f64, f64); 21] = [
                (1.0 / 64.0, 1.0),
                (1.0 / 32.0, 2.0),
                (1.0 / 16.0, 2.0),
                (1.0 / 8.0, 2.0),
                (1.0 / 4.0, 4.0),
                (1.0 / 2.0, 4.0),
                (1.0, 4.0),
                (2.0, 4.0),
                (3.0, 3.0),
                (6.0, 6.0),
                (12.0, 4.0),
                (24.0, 4.0),
                (36.0, 3.0),
                (60.0, 5.0),
                (120.0, 10.0),
                (240.0, 4.0),
                (600.0, 5.0),
                (1200.0, 10.0),
                (2400.0, 4.0),
                (6000.0, 5.0),
                (12000.0, 10.0),
            ];
            let factor = if unit == LengthUnit::Foot {
                1.0 / 12.0
            } else {
                1.0
            };
            for (st, n) in INCH_STEPS {
                let st_u = st * factor;
                if st_u * mm_per_unit * px_per_mm >= min_px {
                    let major = st_u * mm_per_unit;
                    return (major, major / n);
                }
            }
            let (st, n) = INCH_STEPS[INCH_STEPS.len() - 1];
            let major = st * factor * mm_per_unit;
            (major, major / n)
        }
        LengthUnit::Millimeter | LengthUnit::Centimeter | LengthUnit::Meter => {
            for e in -2..6 {
                let pow = 10.0_f64.powi(e);
                for (m, n) in [(1.0_f64, 5.0_f64), (2.0, 4.0), (5.0, 5.0)] {
                    let st = m * pow;
                    if st * mm_per_unit * px_per_mm >= min_px {
                        let major = st * mm_per_unit;
                        return (major, major / n);
                    }
                }
            }
            let major = 5.0 * 10.0_f64.powi(5) * mm_per_unit;
            (major, major / 5.0)
        }
    }
}

/// Format a world coordinate (mm) for a ruler tick label in `unit`.
pub fn format_ruler_value(mm: f64, major_mm: f64, unit: LengthUnit) -> String {
    let val = mm / unit.mm_per_unit();
    let major_u = major_mm / unit.mm_per_unit();
    if matches!(unit, LengthUnit::Inch) && major_u < 1.0 {
        return format_fractional_inch(val);
    }
    let dec = (-(major_u.log10() + 1e-9).floor() as i32 + 2).max(0) as usize;
    let s = format!("{val:.dec$}");
    trim_trailing_zeros(s)
}

fn trim_trailing_zeros(mut s: String) -> String {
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

fn format_fractional_inch(val: f64) -> String {
    let sign = if val < 0.0 { "-" } else { "" };
    let abs = val.abs();
    let whole = abs.floor() as i64;
    let frac = abs - (whole as f64);
    let num = (frac * 64.0).round_ties_even() as i64;
    if num == 0 {
        return format!("{sign}{whole}");
    }
    if num == 64 {
        return format!("{sign}{}", whole + 1);
    }
    let mut n = num;
    let mut d = 64_i64;
    while (n & 1) == 0 && (d & 1) == 0 {
        n >>= 1;
        d >>= 1;
    }
    if whole == 0 {
        format!("{sign}{n}/{d}")
    } else {
        format!("{sign}{whole} {n}/{d}")
    }
}

/// 2D CAD camera mapping Y-up millimeter world space to Y-down logical/device pixels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Camera2D {
    pub center_mm: [f64; 2],
    /// Logical pixels per millimeter (`> 0`).
    pub scale: f64,
    /// Viewport size in logical pixels (`[width, height]`).
    pub viewport_logical: [f64; 2],
    /// Top-left offset of viewport inside the parent window (logical pixels).
    pub viewport_offset_logical: [f64; 2],
    /// Device pixel ratio (`1.0`, `1.25`, `1.5`, `2.0`, ...).
    pub dpr: f64,
    /// Machine table extent `[width_mm, height_mm]` (origin at `(0, 0)`).
    pub table_size_mm: [f64; 2],
    pub fit_mode: Option<FitMode>,
}

impl Default for Camera2D {
    fn default() -> Self {
        Self {
            center_mm: [1500.0, 750.0],
            scale: 0.4,
            viewport_logical: [800.0, 600.0],
            viewport_offset_logical: [0.0, 0.0],
            dpr: 1.0,
            table_size_mm: [3000.0, 1500.0],
            fit_mode: Some(FitMode::Table),
        }
    }
}

impl Camera2D {
    pub fn new(viewport_w: f64, viewport_h: f64, dpr: f64) -> Self {
        Self {
            viewport_logical: [viewport_w.max(1.0), viewport_h.max(1.0)],
            dpr: dpr.max(0.25),
            ..Self::default()
        }
    }

    /// World millimeter coordinate -> viewport logical coordinate (Y-down).
    #[inline]
    pub fn world_to_screen(&self, p: [f64; 2]) -> [f64; 2] {
        [
            (p[0] - self.center_mm[0]) * self.scale + self.viewport_logical[0] * 0.5,
            (self.center_mm[1] - p[1]) * self.scale + self.viewport_logical[1] * 0.5,
        ]
    }

    /// Viewport logical coordinate (Y-down) -> world millimeter coordinate (Y-up).
    #[inline]
    pub fn screen_to_world(&self, p: [f64; 2]) -> [f64; 2] {
        let inv = 1.0 / self.scale.max(1e-12);
        [
            (p[0] - self.viewport_logical[0] * 0.5) * inv + self.center_mm[0],
            self.center_mm[1] - (p[1] - self.viewport_logical[1] * 0.5) * inv,
        ]
    }

    /// World coordinate -> window device pixel coordinate (used for exact fractional-DPR cache parity).
    #[inline]
    pub fn world_to_window_device(&self, p: [f64; 2]) -> [f64; 2] {
        let s = self.world_to_screen(p);
        [
            (s[0] + self.viewport_offset_logical[0]) * self.dpr,
            (s[1] + self.viewport_offset_logical[1]) * self.dpr,
        ]
    }

    /// Integer device pixel bounding rectangle `[x0, y0, width, height]` covering the viewport
    /// inside a backing store of size `(win_w * dpr, win_h * dpr)`.
    pub fn cache_device_rect(&self) -> ([i32; 2], [u32; 2]) {
        let x0 = (self.viewport_offset_logical[0] * self.dpr).floor() as i32;
        let y0 = (self.viewport_offset_logical[1] * self.dpr).floor() as i32;
        let x1 =
            ((self.viewport_offset_logical[0] + self.viewport_logical[0]) * self.dpr).ceil() as i32;
        let y1 =
            ((self.viewport_offset_logical[1] + self.viewport_logical[1]) * self.dpr).ceil() as i32;
        ([x0, y0], [(x1 - x0).max(1) as u32, (y1 - y0).max(1) as u32])
    }

    /// Visible world bounding box `[min_x, min_y, max_x, max_y]`.
    pub fn visible_world_rect(&self) -> [f64; 4] {
        let tl = self.screen_to_world([0.0, 0.0]);
        let br = self.screen_to_world(self.viewport_logical);
        [
            tl[0].min(br[0]),
            tl[1].min(br[1]),
            tl[0].max(br[0]),
            tl[1].max(br[1]),
        ]
    }

    #[inline]
    pub fn mm_per_px(&self) -> f64 {
        1.0 / self.scale.max(1e-12)
    }

    pub fn clamp_center(&mut self) {
        self.center_mm[0] = self.center_mm[0].clamp(WORLD_MIN_MM, WORLD_MAX_MM);
        self.center_mm[1] = self.center_mm[1].clamp(WORLD_MIN_MM, WORLD_MAX_MM);
    }

    /// Cursor-anchored zoom: the world point under `screen_pos` remains stationary.
    pub fn zoom_at(&mut self, screen_pos: [f64; 2], factor: f64) {
        if factor <= 0.0 || !factor.is_finite() {
            return;
        }
        let anchor_world = self.screen_to_world(screen_pos);
        self.scale = (self.scale * factor).clamp(MIN_SCALE_PX_PER_MM, MAX_SCALE_PX_PER_MM);
        let inv = 1.0 / self.scale;
        self.center_mm[0] =
            anchor_world[0] - (screen_pos[0] - self.viewport_logical[0] * 0.5) * inv;
        self.center_mm[1] =
            anchor_world[1] + (screen_pos[1] - self.viewport_logical[1] * 0.5) * inv;
        self.clamp_center();
        self.fit_mode = None;
    }

    pub fn wheel_zoom(&mut self, screen_pos: [f64; 2], delta_y: f32) {
        if delta_y == 0.0 {
            return;
        }
        let factor = if delta_y > 0.0 {
            WHEEL_ZOOM_IN
        } else {
            WHEEL_ZOOM_OUT
        };
        self.zoom_at(screen_pos, factor);
    }

    pub fn zoom_center(&mut self, factor: f64) {
        let mid = [
            self.viewport_logical[0] * 0.5,
            self.viewport_logical[1] * 0.5,
        ];
        self.zoom_at(mid, factor);
    }

    /// Pan camera by logical screen delta `[dx_px, dy_px]` (grab-and-drag semantics).
    pub fn pan_screen_delta(&mut self, delta_px: [f64; 2]) {
        if delta_px[0] == 0.0 && delta_px[1] == 0.0 {
            return;
        }
        let inv = 1.0 / self.scale.max(1e-12);
        self.center_mm[0] -= delta_px[0] * inv;
        self.center_mm[1] += delta_px[1] * inv;
        self.clamp_center();
        self.fit_mode = None;
    }

    pub fn center_on(&mut self, world_pt: [f64; 2]) {
        self.center_mm = world_pt;
        self.clamp_center();
    }

    fn fit_bbox(&mut self, bbox: [f64; 4], top_inset_px: f64, mode: FitMode) {
        let w = (bbox[2] - bbox[0]).max(1.0);
        let h = (bbox[3] - bbox[1]).max(1.0);
        let m = 0.08 * w.max(h);
        let rw = w + 2.0 * m;
        let rh = h + 2.0 * m;
        let vp_w = self.viewport_logical[0];
        let vp_h = self.viewport_logical[1];
        let top = top_inset_px.clamp(0.0, vp_h / 3.0);
        let sx = (vp_w - 2.0).max(1.0) / rw;
        let sy = (vp_h - top - 2.0).max(1.0) / rh;
        self.scale = sx.min(sy).clamp(MIN_SCALE_PX_PER_MM, MAX_SCALE_PX_PER_MM);
        let cx = 0.5 * (bbox[0] + bbox[2]);
        let cy = 0.5 * (bbox[1] + bbox[3]) + top / (2.0 * self.scale);
        self.center_mm = [cx, cy];
        self.clamp_center();
        self.fit_mode = Some(mode);
    }

    pub fn fit_drawing(&mut self, drawing_bbox: Option<[f64; 4]>, top_inset_px: f64) {
        if let Some(bb) = drawing_bbox {
            self.fit_bbox(bb, top_inset_px, FitMode::Drawing);
        } else {
            self.fit_table(top_inset_px);
        }
    }

    pub fn fit_table(&mut self, top_inset_px: f64) {
        let [w, h] = self.table_size_mm;
        self.fit_bbox([0.0, 0.0, w, h], top_inset_px, FitMode::Table);
    }

    /// Cache key for static layer invalidation (exact bit patterns of transform, viewport, DPR).
    pub fn view_cache_key(&self) -> [u64; 7] {
        [
            self.center_mm[0].to_bits(),
            self.center_mm[1].to_bits(),
            self.scale.to_bits(),
            self.viewport_logical[0].to_bits(),
            self.viewport_logical[1].to_bits(),
            self.viewport_offset_logical[0].to_bits()
                ^ self.viewport_offset_logical[1].to_bits().rotate_left(32),
            self.dpr.to_bits(),
        ]
    }
}

/// Ruler ticks computed for one frame.
#[derive(Debug, Clone)]
pub struct RulerTicks {
    pub major_mm: f64,
    pub minor_mm: f64,
    pub subdivisions: usize,
    pub unit_suffix: &'static str,
    pub x_ticks: Vec<(f64, String)>,
    pub y_ticks: Vec<(f64, String)>,
}

pub fn compute_ruler_ticks(cam: &Camera2D, unit: LengthUnit, min_px: f64) -> RulerTicks {
    let (major_mm, minor_mm) = ruler_step(cam.scale, unit, min_px);
    let subdivisions = ((major_mm / minor_mm).round_ties_even() as i64).max(1) as usize;
    let vis = cam.visible_world_rect();
    let mut x_ticks = Vec::new();
    let mut y_ticks = Vec::new();

    let mut kx = (vis[0] / major_mm).floor() as i64;
    while (kx as f64) * major_mm <= vis[2] && x_ticks.len() < 400 {
        let v = (kx as f64) * major_mm;
        let sx = cam.world_to_screen([v, 0.0])[0];
        x_ticks.push((sx, format_ruler_value(v, major_mm, unit)));
        kx += 1;
    }

    let mut ky = (vis[1] / major_mm).floor() as i64;
    while (ky as f64) * major_mm <= vis[3] && y_ticks.len() < 400 {
        let v = (ky as f64) * major_mm;
        let sy = cam.world_to_screen([0.0, v])[1];
        y_ticks.push((sy, format_ruler_value(v, major_mm, unit)));
        ky += 1;
    }

    RulerTicks {
        major_mm,
        minor_mm,
        subdivisions,
        unit_suffix: unit.suffix(),
        x_ticks,
        y_ticks,
    }
}
