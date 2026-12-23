//! Standalone CAD transfer DTOs matching `plugins/PROTOCOL.md` §3 and `wit/rslaser-plugin.wit`,
//! plus deterministic Neumaier `py312_fsum` summation helper.

use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

/// 2D point in millimetres (Y pointing up).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct PointDto {
    pub x: f64,
    pub y: f64,
}

impl PointDto {
    #[inline]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    #[inline]
    pub fn dist_to(self, other: Self) -> f64 {
        (self.x - other.x).hypot(self.y - other.y)
    }
}

/// Straight line segment in millimetres.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LineSegDto {
    pub start: PointDto,
    pub end: PointDto,
}

impl LineSegDto {
    #[inline]
    pub const fn new(start: PointDto, end: PointDto) -> Self {
        Self { start, end }
    }

    #[inline]
    pub fn length(&self) -> f64 {
        self.start.dist_to(self.end)
    }
}

/// Circular arc segment in millimetres (`cw == false` means CCW).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ArcSegDto {
    pub start: PointDto,
    pub end: PointDto,
    pub center: PointDto,
    #[serde(default)]
    pub cw: bool,
}

impl ArcSegDto {
    #[inline]
    pub const fn new(start: PointDto, end: PointDto, center: PointDto, cw: bool) -> Self {
        Self {
            start,
            end,
            center,
            cw,
        }
    }

    #[inline]
    pub fn full_circle(center: PointDto, radius: f64) -> Self {
        let p = PointDto::new(center.x + radius, center.y);
        Self {
            start: p,
            end: p,
            center,
            cw: false,
        }
    }

    #[inline]
    pub fn radius(&self) -> f64 {
        self.center.dist_to(self.start)
    }

    pub fn sweep_abs_rad(&self) -> f64 {
        let a0 = (self.start.y - self.center.y).atan2(self.start.x - self.center.x);
        let a1 = (self.end.y - self.center.y).atan2(self.end.x - self.center.x);
        let mut d = a1 - a0;
        if !self.cw {
            while d <= 1e-12 {
                d += 2.0 * PI;
            }
            d
        } else {
            while d >= -1e-12 {
                d -= 2.0 * PI;
            }
            -d
        }
    }

    #[inline]
    pub fn length(&self) -> f64 {
        self.sweep_abs_rad() * self.radius()
    }
}

/// Drawing primitive matching `PROTOCOL.md` §3 (`{"line": ...}` | `{"arc": ...}`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SegmentDto {
    Line(LineSegDto),
    Arc(ArcSegDto),
}

impl SegmentDto {
    #[inline]
    pub fn start(&self) -> PointDto {
        match self {
            Self::Line(l) => l.start,
            Self::Arc(a) => a.start,
        }
    }

    #[inline]
    pub fn end(&self) -> PointDto {
        match self {
            Self::Line(l) => l.end,
            Self::Arc(a) => a.end,
        }
    }

    #[inline]
    pub fn length(&self) -> f64 {
        match self {
            Self::Line(l) => l.length(),
            Self::Arc(a) => a.length(),
        }
    }
}

/// Closed or open contour composed of ordered segments.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContourDto {
    pub closed: bool,
    pub segments: Vec<SegmentDto>,
}

/// CAD part DTO matching `wit/rslaser-plugin.wit` (`part-dto`) and `PROTOCOL.md` §4.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PartDto {
    pub id: String,
    pub name: String,
    pub layer: u32,
    pub contours: Vec<ContourDto>,
}

impl PartDto {
    /// Axis-aligned bounding box `[min_x, min_y, max_x, max_y]` in mm.
    pub fn bbox(&self) -> [f64; 4] {
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        let mut expand = |p: PointDto| {
            x0 = x0.min(p.x);
            y0 = y0.min(p.y);
            x1 = x1.max(p.x);
            y1 = y1.max(p.y);
        };
        for c in &self.contours {
            for s in &c.segments {
                match *s {
                    SegmentDto::Line(l) => {
                        expand(l.start);
                        expand(l.end);
                    }
                    SegmentDto::Arc(a) => {
                        let r = a.radius();
                        if a.start.dist_to(a.end) < 1e-9 {
                            expand(PointDto::new(a.center.x - r, a.center.y - r));
                            expand(PointDto::new(a.center.x + r, a.center.y + r));
                        } else {
                            expand(a.start);
                            expand(a.end);
                            let a0_deg = (a.start.y - a.center.y)
                                .atan2(a.start.x - a.center.x)
                                .to_degrees();
                            let sweep_deg = a.sweep_abs_rad().to_degrees();
                            for q in [0.0_f64, 90.0, 180.0, 270.0] {
                                let delta = if !a.cw {
                                    (q - a0_deg).rem_euclid(360.0)
                                } else {
                                    (a0_deg - q).rem_euclid(360.0)
                                };
                                if delta <= sweep_deg {
                                    let rad = q.to_radians();
                                    expand(PointDto::new(
                                        a.center.x + r * rad.cos(),
                                        a.center.y + r * rad.sin(),
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
        if !x0.is_finite() {
            [0.0, 0.0, 0.0, 0.0]
        } else {
            [x0, y0, x1, y1]
        }
    }
}

/// CPython 3.12 Neumaier `TwoSum` compensated summation matching `rslaser_model::py312_fsum`.
pub fn py312_fsum<I: IntoIterator<Item = f64>>(iter: I) -> f64 {
    let mut sum = 0.0_f64;
    let mut c = 0.0_f64;
    for x in iter {
        let t = sum + x;
        if sum.abs() >= x.abs() {
            c += (sum - t) + x;
        } else {
            c += (x - t) + sum;
        }
        sum = t;
    }
    sum + c
}
