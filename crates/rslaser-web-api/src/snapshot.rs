//! SVG thumbnail renderer and per-part cache for the LAN monitor.
//!
//! Mirrors `rebuild/rslaser/web/snapshot.py` (`sheet_svg`, `SheetSvgCache`, `esc`)
//! using lightweight DTOs so `rslaser-web-api` remains a zero-controller leaf crate.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub const MAX_POINTS: usize = 20_000;
const STYLE: &str = ".sheet{fill:#eceff1;stroke:#90a4ae}.done{stroke:#9e9e9e}\
.todo{stroke:#1565c0}.cur{stroke:#e65100}.head{fill:#d50000;stroke:none}";

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SvgPoint {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SvgSegment {
    Line {
        start: SvgPoint,
        end: SvgPoint,
    },
    Arc {
        start: SvgPoint,
        end: SvgPoint,
        center: SvgPoint,
        cw: bool,
    },
}

impl SvgSegment {
    fn bbox(&self) -> (f64, f64, f64, f64) {
        match *self {
            Self::Line { start, end } => (
                start.x.min(end.x),
                start.y.min(end.y),
                start.x.max(end.x),
                start.y.max(end.y),
            ),
            Self::Arc {
                start,
                end,
                center,
                cw,
            } => {
                let r = (start.x - center.x).hypot(start.y - center.y);
                let is_full = (start.x - end.x).abs() <= 1e-9 && (start.y - end.y).abs() <= 1e-9;
                if is_full {
                    (center.x - r, center.y - r, center.x + r, center.y + r)
                } else {
                    let pts = flatten_arc(start, end, center, cw, (r * 0.01).max(0.25));
                    pts_bbox(&pts).unwrap_or((start.x, start.y, end.x, end.y))
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SvgContour {
    pub closed: bool,
    pub segments: Vec<SvgSegment>,
}

impl SvgContour {
    pub fn new(closed: bool, segments: Vec<SvgSegment>) -> Self {
        Self { closed, segments }
    }

    pub fn points(&self, tol: f64) -> Vec<(f64, f64)> {
        let mut out = Vec::new();
        for seg in &self.segments {
            match *seg {
                SvgSegment::Line { start, end } => {
                    if out.is_empty() {
                        out.push((start.x, start.y));
                    }
                    out.push((end.x, end.y));
                }
                SvgSegment::Arc {
                    start,
                    end,
                    center,
                    cw,
                } => {
                    let arc_pts = flatten_arc(start, end, center, cw, tol);
                    for (idx, p) in arc_pts.into_iter().enumerate() {
                        if idx == 0 && !out.is_empty() {
                            continue;
                        }
                        out.push(p);
                    }
                }
            }
        }
        out
    }

    fn bbox(&self) -> Option<(f64, f64, f64, f64)> {
        let mut iter = self.segments.iter();
        let first = iter.next()?;
        let (mut x0, mut y0, mut x1, mut y1) = first.bbox();
        for seg in iter {
            let (sx0, sy0, sx1, sy1) = seg.bbox();
            x0 = x0.min(sx0);
            y0 = y0.min(sy0);
            x1 = x1.max(sx1);
            y1 = y1.max(sy1);
        }
        Some((x0, y0, x1, y1))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SvgPart {
    pub contours: Vec<SvgContour>,
}

impl SvgPart {
    pub fn new(contours: Vec<SvgContour>) -> Self {
        Self { contours }
    }

    pub fn bbox(&self) -> Option<(f64, f64, f64, f64)> {
        let mut bb: Option<(f64, f64, f64, f64)> = None;
        for c in &self.contours {
            if let Some(cb) = c.bbox() {
                bb = Some(match bb {
                    None => cb,
                    Some((x0, y0, x1, y1)) => {
                        (x0.min(cb.0), y0.min(cb.1), x1.max(cb.2), y1.max(cb.3))
                    }
                });
            }
        }
        bb
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SvgDocument {
    pub parts: Vec<SvgPart>,
}

impl SvgDocument {
    pub fn new(parts: Vec<SvgPart>) -> Self {
        Self { parts }
    }

    pub fn bbox(&self) -> (f64, f64, f64, f64) {
        let mut bb: Option<(f64, f64, f64, f64)> = None;
        for p in &self.parts {
            if let Some(pb) = p.bbox() {
                bb = Some(match bb {
                    None => pb,
                    Some((x0, y0, x1, y1)) => {
                        (x0.min(pb.0), y0.min(pb.1), x1.max(pb.2), y1.max(pb.3))
                    }
                });
            }
        }
        bb.unwrap_or((0.0, 0.0, 0.0, 0.0))
    }
}

fn flatten_arc(
    start: SvgPoint,
    end: SvgPoint,
    center: SvgPoint,
    cw: bool,
    tol: f64,
) -> Vec<(f64, f64)> {
    let dx0 = start.x - center.x;
    let dy0 = start.y - center.y;
    let r = dx0.hypot(dy0);
    if !r.is_finite() || r <= 1e-9 {
        return vec![(start.x, start.y), (end.x, end.y)];
    }
    let a0 = dy0.atan2(dx0);
    let a1 = (end.y - center.y).atan2(end.x - center.x);
    let is_full = (start.x - end.x).abs() <= 1e-9 && (start.y - end.y).abs() <= 1e-9;
    let tau = std::f64::consts::TAU;
    let sweep = if is_full {
        if cw { -tau } else { tau }
    } else if cw {
        let mut d = a1 - a0;
        while d >= 0.0 {
            d -= tau;
        }
        d
    } else {
        let mut d = a1 - a0;
        while d <= 0.0 {
            d += tau;
        }
        d
    };
    let clamped_tol = tol.max(0.01);
    let max_step = if clamped_tol < r {
        2.0 * (1.0 - clamped_tol / r).clamp(-1.0, 1.0).acos()
    } else {
        std::f64::consts::FRAC_PI_2
    };
    let steps = (sweep.abs() / max_step.max(0.05)).ceil().clamp(4.0, 256.0) as usize;
    let mut pts = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = i as f64 / steps as f64;
        let a = a0 + sweep * t;
        pts.push((center.x + r * a.cos(), center.y + r * a.sin()));
    }
    pts
}

fn pts_bbox(pts: &[(f64, f64)]) -> Option<(f64, f64, f64, f64)> {
    let &(mut x0, mut y0) = pts.first()?;
    let (mut x1, mut y1) = (x0, y0);
    for &(x, y) in &pts[1..] {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    Some((x0, y0, x1, y1))
}

fn part_pieces(p: &SvgPart, tol: f64) -> Vec<(&'static str, String, usize)> {
    let mut out = Vec::new();
    for c in &p.contours {
        let pts = c.points(tol);
        if pts.len() < 2 {
            continue;
        }
        let d = pts
            .iter()
            .map(|(x, y)| format!("{x:.2},{y:.2}"))
            .collect::<Vec<_>>()
            .join(" ");
        let tag = if c.closed { "polygon" } else { "polyline" };
        out.push((tag, d, pts.len()));
    }
    out
}

fn finish_svg(body: &str, head: Option<(f64, f64)>, stroke: f64) -> String {
    let mut out = String::with_capacity(body.len() + 96);
    out.push_str(body);
    if let Some((hx, hy)) = head
        && hx.is_finite()
        && hy.is_finite()
    {
        out.push_str(&format!(
            "<circle class=\"head\" cx=\"{hx:.2}\" cy=\"{hy:.2}\" r=\"{:.2}\"/>",
            stroke * 4.0
        ));
    }
    out.push_str("</g></svg>");
    out
}

/// Render `document` as a self-contained SVG thumbnail (Y pointing up).
pub fn sheet_svg(
    document: &SvgDocument,
    done: &[usize],
    current: Option<usize>,
    head: Option<(f64, f64)>,
    width: u32,
    sheet: Option<(f64, f64, f64, f64)>,
) -> String {
    let (body, stroke) = render_body(document, done, current, width, sheet, None, None);
    finish_svg(&body, head, stroke)
}

#[allow(clippy::too_many_arguments)]
fn render_body(
    document: &SvgDocument,
    done: &[usize],
    current: Option<usize>,
    width: u32,
    sheet: Option<(f64, f64, f64, f64)>,
    geo: Option<((f64, f64, f64, f64), usize)>,
    cached_pieces: Option<&[CachedPart]>,
) -> (String, f64) {
    let parts = &document.parts;
    let (mut bb, total) = geo.unwrap_or_else(|| {
        let b = document.bbox();
        let t = parts
            .iter()
            .flat_map(|p| &p.contours)
            .map(|c| c.segments.len())
            .sum();
        (b, t)
    });
    if let Some(sh) = sheet {
        bb = (
            bb.0.min(sh.0),
            bb.1.min(sh.1),
            bb.2.max(sh.2),
            bb.3.max(sh.3),
        );
    }
    let (x0, y0, x1, y1) = bb;
    let w = (x1 - x0).max(1.0);
    let h = (y1 - y0).max(1.0);
    let pad = 0.03 * w.max(h);
    let (vx0, vy0, vw, vh) = (x0 - pad, y0 - pad, w + 2.0 * pad, h + 2.0 * pad);
    let height = ((width as f64 * vh / vw).round_ties_even() as i64).max(60) as u32;
    let tol = if total < 2000 {
        0.5
    } else {
        (w.max(h) / 500.0).max(0.5)
    };
    let done_set: BTreeSet<usize> = done.iter().copied().collect();

    let mut out = String::new();
    out.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {vw:.2} {vh:.2}\" \
width=\"{width}\" height=\"{height}\" role=\"img\" aria-label=\"sheet\"><style>{STYLE}</style>\
<g transform=\"matrix(1 0 0 -1 {:.3} {:.3})\" fill=\"none\" stroke-linejoin=\"round\">",
        -vx0,
        vy0 + vh
    ));
    if let Some((sx0, sy0, sx1, sy1)) = sheet {
        out.push_str(&format!(
            "<rect x=\"{sx0:.2}\" y=\"{sy0:.2}\" width=\"{:.2}\" height=\"{:.2}\" class=\"sheet\"/>",
            sx1 - sx0,
            sy1 - sy0
        ));
    }
    let mut n = 0usize;
    let stroke = w.max(h) / 400.0;
    for (i, p) in parts.iter().enumerate() {
        let cls = if done_set.contains(&i) {
            "done"
        } else if Some(i) == current {
            "cur"
        } else {
            "todo"
        };
        if n > MAX_POINTS {
            break;
        }
        let owned;
        let pieces = if let Some(cache) = cached_pieces
            && let Some(entry) = cache.get(i)
            && let Some((ctol, ref cpieces)) = entry.pieces
            && (ctol - tol).abs() <= f64::EPSILON
        {
            cpieces.as_slice()
        } else {
            owned = part_pieces(p, tol);
            owned.as_slice()
        };
        let sw = stroke * if cls == "cur" { 2.5 } else { 1.0 };
        for (tag, d, npts) in pieces {
            if n > MAX_POINTS {
                continue;
            }
            n += *npts;
            out.push_str(&format!(
                "<{tag} class=\"{cls}\" points=\"{d}\" stroke-width=\"{sw:.3}\"/>"
            ));
        }
    }
    (out, stroke)
}

#[derive(Clone)]
struct CachedPart {
    part: SvgPart,
    bbox: (f64, f64, f64, f64),
    pieces: Option<(f64, Vec<(&'static str, String, usize)>)>,
}

#[derive(Clone, PartialEq)]
struct RenderKey {
    part_count: usize,
    done: Vec<usize>,
    current: Option<usize>,
    width: u32,
    sheet: Option<(u64, u64, u64, u64)>,
}

/// Cached variant of [`sheet_svg`] preserving per-part bboxes and flattened pieces.
pub struct SheetSvgCache {
    verify_interval: Duration,
    verified_at: Option<Instant>,
    parts: Vec<CachedPart>,
    key: Option<RenderKey>,
    geo: Option<((f64, f64, f64, f64), usize)>,
    body: Option<(String, f64)>,
    svg: String,
    svg_head: Option<Option<(u64, u64)>>,
    pub builds: u64,
    pub misses: u64,
}

impl SheetSvgCache {
    pub fn new(verify_s: f64) -> Self {
        Self {
            verify_interval: Duration::from_secs_f64(verify_s.max(0.0)),
            verified_at: None,
            parts: Vec::new(),
            key: None,
            geo: None,
            body: None,
            svg: String::new(),
            svg_head: None,
            builds: 0,
            misses: 0,
        }
    }

    pub fn render(
        &mut self,
        document: &SvgDocument,
        done: &[usize],
        current: Option<usize>,
        head: Option<(f64, f64)>,
        width: u32,
        sheet: Option<(f64, f64, f64, f64)>,
    ) -> String {
        let mut done_key: Vec<usize> = done
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        done_key.shrink_to_fit();
        let key = RenderKey {
            part_count: document.parts.len(),
            done: done_key.clone(),
            current,
            width,
            sheet: sheet.map(|(a, b, c, d)| (a.to_bits(), b.to_bits(), c.to_bits(), d.to_bits())),
        };
        let now = Instant::now();
        let needs_verify = self.key.as_ref() != Some(&key)
            || self.body.is_none()
            || self
                .verified_at
                .is_none_or(|t| now.saturating_duration_since(t) >= self.verify_interval);

        let misses_before = self.misses;
        if needs_verify {
            self.verified_at = Some(now);
            let old_len = self.parts.len();
            if document.parts.len() < old_len {
                self.parts.truncate(document.parts.len());
            }
            for (i, p) in document.parts.iter().enumerate() {
                if let Some(existing) = self.parts.get(i) {
                    if &existing.part == p {
                        continue;
                    }
                    self.misses += 1;
                    self.parts[i] = CachedPart {
                        part: p.clone(),
                        bbox: p.bbox().unwrap_or((0.0, 0.0, 0.0, 0.0)),
                        pieces: None,
                    };
                } else {
                    self.misses += 1;
                    self.parts.push(CachedPart {
                        part: p.clone(),
                        bbox: p.bbox().unwrap_or((0.0, 0.0, 0.0, 0.0)),
                        pieces: None,
                    });
                }
            }
        }

        let geometry_changed = self.misses != misses_before
            || self.body.is_none()
            || self.key.as_ref().map(|k| k.part_count) != Some(key.part_count);

        if geometry_changed {
            let bb = self
                .parts
                .iter()
                .filter(|cp| cp.part.contours.iter().any(|c| !c.segments.is_empty()))
                .map(|cp| cp.bbox)
                .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))
                .unwrap_or((0.0, 0.0, 0.0, 0.0));
            let total: usize = self
                .parts
                .iter()
                .flat_map(|cp| &cp.part.contours)
                .map(|c| c.segments.len())
                .sum();
            let w = (bb.2 - bb.0).max(1.0);
            let h = (bb.3 - bb.1).max(1.0);
            let tol = if total < 2000 {
                0.5
            } else {
                (w.max(h) / 500.0).max(0.5)
            };
            for cp in &mut self.parts {
                let stale = cp
                    .pieces
                    .as_ref()
                    .is_none_or(|(ctol, _)| (*ctol - tol).abs() > f64::EPSILON);
                if stale {
                    cp.pieces = Some((tol, part_pieces(&cp.part, tol)));
                }
            }
            self.geo = Some((bb, total));
        }

        if geometry_changed || self.key.as_ref() != Some(&key) || self.body.is_none() {
            let body = render_body(
                document,
                &done_key,
                current,
                width,
                sheet,
                self.geo,
                Some(&self.parts),
            );
            self.body = Some(body);
            self.key = Some(key);
            self.builds += 1;
            self.svg_head = None;
        }

        let hk = head.map(|(x, y)| (x.to_bits(), y.to_bits()));
        if self.svg_head != Some(hk) {
            let (body, stroke) = self.body.as_ref().unwrap();
            self.svg = finish_svg(body, head, *stroke);
            self.svg_head = Some(hk);
        }
        self.svg.clone()
    }
}

/// HTML attribute/text escaping (`&`, `<`, `>`, `"`, `'`).
pub fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            c => out.push(c),
        }
    }
    out
}
