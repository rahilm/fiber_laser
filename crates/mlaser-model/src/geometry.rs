//! Core 2D geometry primitives: `Point`, `BBox`, `Line`, `Arc`, `Segment`, and `SegmentKey`.

use crate::math::dist2d;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

fn default_true() -> bool {
    true
}

/// 2D point in millimetres (`(x, y)`).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    #[inline]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    #[inline]
    pub const fn origin() -> Self {
        Self { x: 0.0, y: 0.0 }
    }

    #[inline]
    pub fn dist_to(self, other: Point) -> f64 {
        dist2d(self.x, self.y, other.x, other.y)
    }

    #[inline]
    pub fn dist(a: Point, b: Point) -> f64 {
        a.dist_to(b)
    }

    #[inline]
    pub const fn to_tuple(self) -> (f64, f64) {
        (self.x, self.y)
    }

    #[inline]
    pub const fn from_tuple(t: (f64, f64)) -> Self {
        Self { x: t.0, y: t.1 }
    }

    #[inline]
    pub fn translate(self, dx: f64, dy: f64) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
        }
    }

    #[inline]
    pub fn dot(self, other: Point) -> f64 {
        self.x * other.x + self.y * other.y
    }

    #[inline]
    pub fn cross(self, other: Point) -> f64 {
        self.x * other.y - self.y * other.x
    }

    #[inline]
    pub fn norm(self) -> f64 {
        self.x.hypot(self.y)
    }
}

impl From<(f64, f64)> for Point {
    #[inline]
    fn from(t: (f64, f64)) -> Self {
        Self::new(t.0, t.1)
    }
}

impl From<Point> for (f64, f64) {
    #[inline]
    fn from(p: Point) -> Self {
        (p.x, p.y)
    }
}

impl From<[f64; 2]> for Point {
    #[inline]
    fn from(a: [f64; 2]) -> Self {
        Self::new(a[0], a[1])
    }
}

impl From<Point> for [f64; 2] {
    #[inline]
    fn from(p: Point) -> Self {
        [p.x, p.y]
    }
}

/// Axis-aligned 2D bounding box in millimetres.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct BBox {
    pub min: Point,
    pub max: Point,
}

impl BBox {
    #[inline]
    pub const fn new(min: Point, max: Point) -> Self {
        Self { min, max }
    }

    #[inline]
    pub const fn from_coords(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> Self {
        Self {
            min: Point::new(min_x, min_y),
            max: Point::new(max_x, max_y),
        }
    }

    #[inline]
    pub const fn empty() -> Self {
        Self::from_coords(0.0, 0.0, 0.0, 0.0)
    }

    #[inline]
    pub const fn min_x(self) -> f64 {
        self.min.x
    }

    #[inline]
    pub const fn min_y(self) -> f64 {
        self.min.y
    }

    #[inline]
    pub const fn max_x(self) -> f64 {
        self.max.x
    }

    #[inline]
    pub const fn max_y(self) -> f64 {
        self.max.y
    }

    #[inline]
    pub fn width(self) -> f64 {
        self.max.x - self.min.x
    }

    #[inline]
    pub fn height(self) -> f64 {
        self.max.y - self.min.y
    }

    #[inline]
    pub fn center(self) -> Point {
        Point::new(
            0.5 * (self.min.x + self.max.x),
            0.5 * (self.min.y + self.max.y),
        )
    }

    #[inline]
    pub fn is_empty(self) -> bool {
        self.max.x <= self.min.x && self.max.y <= self.min.y
    }

    #[inline]
    pub const fn to_tuple(self) -> (f64, f64, f64, f64) {
        (self.min.x, self.min.y, self.max.x, self.max.y)
    }

    pub fn try_from_points(pts: impl IntoIterator<Item = Point>) -> Option<Self> {
        let mut iter = pts.into_iter();
        let first = iter.next()?;
        let mut min_x = first.x;
        let mut min_y = first.y;
        let mut max_x = first.x;
        let mut max_y = first.y;
        for p in iter {
            if p.x < min_x {
                min_x = p.x;
            }
            if p.y < min_y {
                min_y = p.y;
            }
            if p.x > max_x {
                max_x = p.x;
            }
            if p.y > max_y {
                max_y = p.y;
            }
        }
        Some(Self::from_coords(min_x, min_y, max_x, max_y))
    }

    pub fn from_points(pts: impl IntoIterator<Item = Point>) -> Self {
        Self::try_from_points(pts).unwrap_or_else(Self::empty)
    }

    pub fn union(self, other: BBox) -> BBox {
        BBox::from_coords(
            self.min.x.min(other.min.x),
            self.min.y.min(other.min.y),
            self.max.x.max(other.max.x),
            self.max.y.max(other.max.y),
        )
    }

    pub fn union_point(self, p: Point) -> BBox {
        BBox::from_coords(
            self.min.x.min(p.x),
            self.min.y.min(p.y),
            self.max.x.max(p.x),
            self.max.y.max(p.y),
        )
    }

    pub fn expand(self, margin: f64) -> BBox {
        BBox::from_coords(
            self.min.x - margin,
            self.min.y - margin,
            self.max.x + margin,
            self.max.y + margin,
        )
    }

    pub fn contains_point(self, p: Point) -> bool {
        p.x >= self.min.x && p.x <= self.max.x && p.y >= self.min.y && p.y <= self.max.y
    }

    pub fn contains_bbox(self, other: BBox) -> bool {
        other.min.x >= self.min.x
            && other.max.x <= self.max.x
            && other.min.y >= self.min.y
            && other.max.y <= self.max.y
    }

    pub fn intersects(self, other: BBox) -> bool {
        !(other.max.x < self.min.x
            || other.min.x > self.max.x
            || other.max.y < self.min.y
            || other.min.y > self.max.y)
    }
}

/// Straight line segment.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Line {
    pub start: Point,
    pub end: Point,
}

impl Line {
    #[inline]
    pub const fn new(start: Point, end: Point) -> Self {
        Self { start, end }
    }

    #[inline]
    pub fn length(&self) -> f64 {
        self.start.dist_to(self.end)
    }

    #[inline]
    pub const fn reversed(&self) -> Self {
        Self {
            start: self.end,
            end: self.start,
        }
    }

    #[inline]
    pub fn point_at(&self, t: f64) -> Point {
        if t == 0.0 {
            return self.start;
        }
        if t == 1.0 {
            return self.end;
        }
        Point::new(
            self.start.x + (self.end.x - self.start.x) * t,
            self.start.y + (self.end.y - self.start.y) * t,
        )
    }
}

/// Circular arc stored as `start`, `end`, `center`, and direction `ccw` for exact `.chf`/G-code
/// round-tripping. Helper accessors expose `radius`, `start_angle`, `sweep_angle`, and `bulge`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Arc {
    pub start: Point,
    pub end: Point,
    pub center: Point,
    #[serde(default = "default_true")]
    pub ccw: bool,
}

impl Arc {
    #[inline]
    pub const fn new(start: Point, end: Point, center: Point, ccw: bool) -> Self {
        Self {
            start,
            end,
            center,
            ccw,
        }
    }

    /// Build an arc from `(center, radius, start_angle, sweep_angle)` in radians.
    pub fn from_center_radius_angles(
        center: Point,
        radius: f64,
        start_angle: f64,
        sweep_angle: f64,
    ) -> Self {
        let start = Point::new(
            center.x + radius * start_angle.cos(),
            center.y + radius * start_angle.sin(),
        );
        let full = sweep_angle.abs() >= 2.0 * PI - 1e-12;
        let end = if full {
            start
        } else {
            let a1 = start_angle + sweep_angle;
            Point::new(center.x + radius * a1.cos(), center.y + radius * a1.sin())
        };
        Self {
            start,
            end,
            center,
            ccw: sweep_angle >= 0.0,
        }
    }

    /// Convert DXF polyline bulge (`tan(sweep / 4)`, positive = CCW) to an `Arc`.
    /// Returns `None` when the bulge or chord is degenerate (`< 1e-12`).
    pub fn from_bulge(start: Point, end: Point, bulge: f64) -> Option<Self> {
        let chord = start.dist_to(end);
        if bulge.abs() < 1e-12 || chord < 1e-12 {
            return None;
        }
        let mx = (start.x + end.x) / 2.0;
        let my = (start.y + end.y) / 2.0;
        let nx = -(end.y - start.y) / chord;
        let ny = (end.x - start.x) / chord;
        let d = (chord / 2.0) * (1.0 - bulge * bulge) / (2.0 * bulge);
        let center = Point::new(mx + nx * d, my + ny * d);
        Some(Self {
            start,
            end,
            center,
            ccw: bulge > 0.0,
        })
    }

    #[inline]
    pub fn radius(&self) -> f64 {
        self.center.dist_to(self.start)
    }

    #[inline]
    pub fn start_angle(&self) -> f64 {
        (self.start.y - self.center.y).atan2(self.start.x - self.center.x)
    }

    #[inline]
    pub fn end_angle(&self) -> f64 {
        (self.end.y - self.center.y).atan2(self.end.x - self.center.x)
    }

    /// Signed sweep angle in radians (positive = CCW). Full circle when `start == end`.
    pub fn sweep(&self) -> f64 {
        let a0 = self.start_angle();
        let a1 = self.end_angle();
        let mut d = a1 - a0;
        if self.ccw {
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

    /// Alias for [`Arc::sweep`].
    #[inline]
    pub fn sweep_angle(&self) -> f64 {
        self.sweep()
    }

    /// DXF polyline bulge (`tan(sweep / 4)`).
    #[inline]
    pub fn bulge(&self) -> f64 {
        (self.sweep() / 4.0).tan()
    }

    #[inline]
    pub fn length(&self) -> f64 {
        self.sweep().abs() * self.radius()
    }

    #[inline]
    pub const fn reversed(&self) -> Self {
        Self {
            start: self.end,
            end: self.start,
            center: self.center,
            ccw: !self.ccw,
        }
    }

    #[inline]
    pub fn point_at(&self, t: f64) -> Point {
        let a0 = self.start_angle();
        let a = a0 + self.sweep() * t;
        let r = self.radius();
        Point::new(self.center.x + r * a.cos(), self.center.y + r * a.sin())
    }
}

/// One contour segment: either a [`Line`] or an [`Arc`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Segment {
    Line(Line),
    Arc(Arc),
}

impl Segment {
    #[inline]
    pub const fn start(&self) -> Point {
        match self {
            Segment::Line(l) => l.start,
            Segment::Arc(a) => a.start,
        }
    }

    #[inline]
    pub const fn end(&self) -> Point {
        match self {
            Segment::Line(l) => l.end,
            Segment::Arc(a) => a.end,
        }
    }

    #[inline]
    pub fn length(&self) -> f64 {
        match self {
            Segment::Line(l) => l.length(),
            Segment::Arc(a) => a.length(),
        }
    }

    #[inline]
    pub const fn reversed(&self) -> Self {
        match self {
            Segment::Line(l) => Segment::Line(l.reversed()),
            Segment::Arc(a) => Segment::Arc(a.reversed()),
        }
    }

    #[inline]
    pub fn point_at(&self, t: f64) -> Point {
        match self {
            Segment::Line(l) => l.point_at(t),
            Segment::Arc(a) => a.point_at(t),
        }
    }

    #[inline]
    pub const fn as_line(&self) -> Option<&Line> {
        match self {
            Segment::Line(l) => Some(l),
            Segment::Arc(_) => None,
        }
    }

    #[inline]
    pub const fn as_arc(&self) -> Option<&Arc> {
        match self {
            Segment::Line(_) => None,
            Segment::Arc(a) => Some(a),
        }
    }

    #[inline]
    pub const fn is_line(&self) -> bool {
        matches!(self, Segment::Line(_))
    }

    #[inline]
    pub const fn is_arc(&self) -> bool {
        matches!(self, Segment::Arc(_))
    }
}

/// Value fingerprint of one segment for [`Contour::source_glyphs`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum SegmentFingerprint {
    Line {
        start: Point,
        end: Point,
    },
    Arc {
        start: Point,
        end: Point,
        center: Point,
        ccw: bool,
    },
}

/// Value fingerprint of a segment slice (matches Python `model.segment_key`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SegmentKey(pub Vec<SegmentFingerprint>);

/// Compute the value fingerprint of `segs` for source-glyph freshness checking.
pub fn segment_key(segs: &[Segment]) -> SegmentKey {
    let items = segs
        .iter()
        .map(|s| match s {
            Segment::Line(l) => SegmentFingerprint::Line {
                start: l.start,
                end: l.end,
            },
            Segment::Arc(a) => SegmentFingerprint::Arc {
                start: a.start,
                end: a.end,
                center: a.center,
                ccw: a.ccw,
            },
        })
        .collect();
    SegmentKey(items)
}
