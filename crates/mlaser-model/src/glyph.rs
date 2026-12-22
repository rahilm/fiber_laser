//! Source glyphs (`####Gly` records in `.chf`) and exact wire/chf integer discriminants.

use crate::geometry::Point;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Source glyph kinds (`IEditableGlyph type +8`, CADModule factory `FUN_10062860`).
/// Discriminants are the exact `.chf` `####Gly` type numbers.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum GlyphKind {
    Point = 1,
    Line = 2,
    Arc = 3,
    Circle = 4,
    Ellipse = 5,
    LwPoly = 6,
    Spline = 7,
}

pub const GLYPH_POINT: GlyphKind = GlyphKind::Point;
pub const GLYPH_LINE: GlyphKind = GlyphKind::Line;
pub const GLYPH_ARC: GlyphKind = GlyphKind::Arc;
pub const GLYPH_CIRCLE: GlyphKind = GlyphKind::Circle;
pub const GLYPH_ELLIPSE: GlyphKind = GlyphKind::Ellipse;
pub const GLYPH_LWPOLY: GlyphKind = GlyphKind::LwPoly;
pub const GLYPH_SPLINE: GlyphKind = GlyphKind::Spline;

impl GlyphKind {
    #[inline]
    pub const fn code(self) -> i32 {
        self as i32
    }

    pub const fn from_i32(value: i32) -> Option<Self> {
        match value {
            1 => Some(Self::Point),
            2 => Some(Self::Line),
            3 => Some(Self::Arc),
            4 => Some(Self::Circle),
            5 => Some(Self::Ellipse),
            6 => Some(Self::LwPoly),
            7 => Some(Self::Spline),
            _ => None,
        }
    }
}

impl TryFrom<i32> for GlyphKind {
    type Error = i32;

    fn try_from(value: i32) -> Result<Self, Self::Error> {
        Self::from_i32(value).ok_or(value)
    }
}

impl From<GlyphKind> for i32 {
    #[inline]
    fn from(kind: GlyphKind) -> Self {
        kind as i32
    }
}

/// Typed payload of a `.chf` `####Gly` source primitive.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum GlyphData {
    Point {
        p: Point,
    },
    Line {
        start: Point,
        end: Point,
    },
    Arc {
        center: Point,
        radius: f64,
        a0: f64,
        a1: f64,
    },
    Circle {
        center: Point,
        radius: f64,
    },
    Ellipse {
        center: Point,
        axis: Point,
        ratio: f64,
        t0: f64,
        t1: f64,
    },
    LwPoly {
        flag: i32,
        verts: Vec<(Point, f64)>,
    },
    Spline {
        ctrl: Vec<Point>,
        knots: Vec<f64>,
        #[serde(default)]
        u0: i64,
        #[serde(default)]
        u1: i64,
    },
}

impl GlyphData {
    #[inline]
    pub const fn kind(&self) -> GlyphKind {
        match self {
            GlyphData::Point { .. } => GlyphKind::Point,
            GlyphData::Line { .. } => GlyphKind::Line,
            GlyphData::Arc { .. } => GlyphKind::Arc,
            GlyphData::Circle { .. } => GlyphKind::Circle,
            GlyphData::Ellipse { .. } => GlyphKind::Ellipse,
            GlyphData::LwPoly { .. } => GlyphKind::LwPoly,
            GlyphData::Spline { .. } => GlyphKind::Spline,
        }
    }
}

fn default_dir() -> i32 {
    1
}

/// One source primitive as stored by the original CAD kernel (`####Gly` record in `.chf`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Glyph {
    pub kind: GlyphKind,
    pub data: GlyphData,
    /// Traversal direction: `1` forward, `-1` backwards.
    #[serde(default = "default_dir")]
    pub dir: i32,
    /// Optional opaque round-trip keys not captured by [`GlyphData`].
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub extra: IndexMap<String, Value>,
}

impl Glyph {
    pub fn new(data: GlyphData, dir: i32) -> Self {
        let kind = data.kind();
        Self {
            kind,
            data,
            dir,
            extra: IndexMap::new(),
        }
    }

    pub fn translate(&self, dx: f64, dy: f64) -> Self {
        let t = |p: &Point| p.translate(dx, dy);
        let data = match &self.data {
            GlyphData::Point { p } => GlyphData::Point { p: t(p) },
            GlyphData::Line { start, end } => GlyphData::Line {
                start: t(start),
                end: t(end),
            },
            GlyphData::Arc {
                center,
                radius,
                a0,
                a1,
            } => GlyphData::Arc {
                center: t(center),
                radius: *radius,
                a0: *a0,
                a1: *a1,
            },
            GlyphData::Circle { center, radius } => GlyphData::Circle {
                center: t(center),
                radius: *radius,
            },
            GlyphData::Ellipse {
                center,
                axis,
                ratio,
                t0,
                t1,
            } => GlyphData::Ellipse {
                center: t(center),
                axis: *axis,
                ratio: *ratio,
                t0: *t0,
                t1: *t1,
            },
            GlyphData::LwPoly { flag, verts } => GlyphData::LwPoly {
                flag: *flag,
                verts: verts.iter().map(|(p, b)| (t(p), *b)).collect(),
            },
            GlyphData::Spline {
                ctrl,
                knots,
                u0,
                u1,
            } => GlyphData::Spline {
                ctrl: ctrl.iter().map(t).collect(),
                knots: knots.clone(),
                u0: *u0,
                u1: *u1,
            },
        };
        Self {
            kind: self.kind,
            data,
            dir: self.dir,
            extra: self.extra.clone(),
        }
    }
}
