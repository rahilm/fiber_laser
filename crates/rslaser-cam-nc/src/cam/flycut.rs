//! High-speed fly-cutting (`circle_fly`, `line_fly`) and servo-tick `_snap_switches`.

use rslaser_model::{Arc, Contour, Line, Point, Segment, py312_fsum};
use serde::{Deserialize, Serialize};
use std::f64::consts::{FRAC_PI_2, PI};

const DEG: f64 = PI / 180.0;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CircleFlyParams {
    pub max_gap: f64,
    pub sort_axis: i32,
}

impl Default for CircleFlyParams {
    fn default() -> Self {
        Self {
            max_gap: 100.0,
            sort_axis: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LineFlyParams {
    pub angle_tol_deg: f64,
    pub gap_tol: f64,
}

impl Default for LineFlyParams {
    fn default() -> Self {
        Self {
            angle_tol_deg: 0.5,
            gap_tol: 50.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanPath {
    pub contour: Contour,
    /// Laser on/off switch fractions `[0.0, 1.0]` along the path.
    pub switches: Vec<f64>,
}

#[inline]
fn add_scaled(p: Point, v: Point, k: f64) -> Point {
    Point::new(p.x + v.x * k, p.y + v.y * k)
}

#[inline]
fn unit(v: Point) -> Point {
    let n = v.x.hypot(v.y);
    if n > 1e-12 {
        Point::new(v.x / n, v.y / n)
    } else {
        Point::new(1.0, 0.0)
    }
}

fn bspline(ctrl: &[Point], knots: &[f64], deg: usize, n: usize) -> Vec<Point> {
    let m = ctrl.len();
    let sample_at = |t: f64| -> Point {
        let mut k = deg;
        while k < m - 1 && knots[k + 1] <= t {
            k += 1;
        }
        let mut d: Vec<Point> = (0..=deg).map(|j| ctrl[j + k - deg]).collect();
        for r in 1..=deg {
            for j in (r..=deg).rev() {
                let i = j + k - deg;
                let den = knots[i + deg - r + 1] - knots[i];
                let a = if den == 0.0 {
                    0.0
                } else {
                    (t - knots[i]) / den
                };
                d[j] = Point::new(
                    (1.0 - a) * d[j - 1].x + a * d[j].x,
                    (1.0 - a) * d[j - 1].y + a * d[j].y,
                );
            }
        }
        d[deg]
    };
    let t0 = knots[deg];
    let t1 = knots[m];
    let mut pts = Vec::with_capacity(n + 1);
    for i in 0..n {
        pts.push(sample_at(t0 + (t1 - t0) * (i as f64) / (n as f64)));
    }
    pts.push(ctrl[m - 1]);
    pts
}

fn spline_lines(ctrl: &[Point], knots: &[f64]) -> Vec<Segment> {
    let est = py312_fsum(ctrl.windows(2).map(|w| w[0].dist_to(w[1])));
    let n = ((est / 0.5).ceil() as usize).clamp(8, 64);
    let mut pts = bspline(ctrl, knots, 3, n);
    pts[0] = ctrl[0];
    pts.windows(2)
        .filter(|w| w[0].dist_to(w[1]) > 1e-12)
        .map(|w| Segment::Line(Line::new(w[0], w[1])))
        .collect()
}

#[derive(Clone, Copy)]
struct CircleItem {
    cx: f64,
    cy: f64,
    r: f64,
    index: usize,
    theta: f64,
    dir: f64,
}

impl CircleItem {
    fn center(&self) -> Point {
        Point::new(self.cx, self.cy)
    }

    fn at(&self, a: f64) -> Point {
        Point::new(self.cx + self.r * a.cos(), self.cy + self.r * a.sin())
    }

    fn tangent(&self, a: f64) -> Point {
        Point::new(-a.sin() * self.dir, a.cos() * self.dir)
    }
}

pub(crate) fn detect_circle(c: &Contour) -> Option<(f64, f64, f64)> {
    if c.segments.is_empty() || !c.segments.iter().all(Segment::is_arc) {
        return None;
    }
    let a0 = c.segments[0].as_arc()?;
    let c0 = a0.center;
    let r0 = a0.radius();
    let mut tot = 0.0;
    for s in &c.segments {
        let a = s.as_arc()?;
        if a.center.dist_to(c0) > 1e-3 || (a.radius() - r0).abs() > 1e-3 {
            return None;
        }
        tot += a.sweep().abs();
    }
    if (tot - 2.0 * PI).abs() > 0.1 || r0 <= 0.0 {
        return None;
    }
    Some((c0.x, c0.y, r0))
}

fn circle_group_path(group: &mut [CircleItem]) -> ScanPath {
    let n = group.len();
    let mut u = vec![Point::new(1.0, 0.0); n];
    for i in 1..n {
        u[i] = unit(Point::new(
            group[i].cx - group[i - 1].cx,
            group[i].cy - group[i - 1].cy,
        ));
    }
    let collinear_tol = 0.01;
    let mut in_run = vec![false; n];
    for i in 1..n {
        if i >= 2 {
            let cross = (u[i - 1].x * u[i].y - u[i - 1].y * u[i].x).abs()
                * group[i].center().dist_to(group[i - 1].center());
            let dp = u[i - 1].x * u[i].x + u[i - 1].y * u[i].y;
            if cross <= collinear_tol
                && dp > 0.0
                && (group[i].r - group[i - 1].r).abs() <= collinear_tol
            {
                in_run[i] = true;
            }
        } else if (group[1].r - group[0].r).abs() <= collinear_tol {
            in_run[1] = true;
        }
    }

    group[0].dir = 1.0;
    group[0].theta = u[1].y.atan2(u[1].x) - FRAC_PI_2;
    for i in 1..n {
        group[i].dir = group[i - 1].dir;
        if in_run[i] {
            group[i].theta = group[i - 1].theta;
        } else {
            group[i].theta = u[i].y.atan2(u[i].x) - group[i].dir * FRAC_PI_2;
        }
    }

    let mut segs = Vec::new();
    let mut arc_ranges = Vec::with_capacity(n);
    let mut acc = 0.0_f64;
    let cos30 = (30.0 * DEG).cos();
    let knots = [0.0, 0.0, 0.0, 0.0, 0.5, 1.0, 1.0, 1.0, 1.0];

    for i in 0..n {
        let k = group[i];
        if i > 0 {
            let p = group[i - 1];
            let p4 = k.at(k.theta);
            let mut phi = 0.0;
            for step in 0..72 {
                let ph = (step as f64) * 5.0 * DEG;
                let q = p.at(p.theta + p.dir * ph);
                if q.dist_to(p4) < 1e-9 {
                    break;
                }
                let w = unit(Point::new(p4.x - q.x, p4.y - q.y));
                let t = p.tangent(p.theta + p.dir * ph);
                if t.x * w.x + t.y * w.y >= cos30 {
                    phi = ph;
                    break;
                }
            }
            let ex = p.theta + p.dir * phi;
            if phi > 1e-9 {
                let over = Arc::new(p.at(p.theta), p.at(ex), p.center(), p.dir > 0.0);
                acc += over.length();
                segs.push(Segment::Arc(over));
            }
            let p0 = p.at(ex);
            let d = p0.dist_to(p4);
            let t0 = p.tangent(ex);
            let t1 = k.tangent(k.theta);
            let kk = d / 3.0;
            let pull = (0.25 * k.r).min(2.0);
            let mid = Point::new((p0.x + p4.x) / 2.0, (p0.y + p4.y) / 2.0);
            let radial = Point::new(k.theta.cos(), k.theta.sin());
            let ctrl = [
                p0,
                add_scaled(p0, t0, kk),
                add_scaled(mid, radial, -pull),
                add_scaled(p4, t1, -kk),
                p4,
            ];
            let link = spline_lines(&ctrl, &knots);
            acc += py312_fsum(link.iter().map(Segment::length));
            segs.extend(link);
        }
        let start = k.at(k.theta);
        segs.push(Segment::Arc(Arc::new(
            start,
            start,
            k.center(),
            k.dir > 0.0,
        )));
        arc_ranges.push((acc, acc + 2.0 * PI * k.r));
        acc += 2.0 * PI * k.r;
    }

    let contour = Contour::new(segs, false);
    let total = contour.length().max(1e-12);
    let mut switches = Vec::new();
    for (i, (k, (s0, s1))) in group.iter().zip(arc_ranges.iter()).enumerate() {
        let a = (6.0 * DEG * k.r).min(1.2);
        let b = (10.0 * DEG * k.r).min(3.0);
        if i > 0 {
            switches.push(((s0 - a + b) / total).clamp(0.0, 1.0));
        }
        if i < n - 1 {
            switches.push(((s1 + a + b) / total).clamp(0.0, 1.0));
        }
    }
    switches.sort_by(|x, y| x.total_cmp(y));
    ScanPath { contour, switches }
}

pub fn circle_fly(contours: &[Contour], params: &CircleFlyParams) -> (Vec<ScanPath>, Vec<usize>) {
    let mut acc: Vec<CircleItem> = Vec::new();
    for (i, c) in contours.iter().enumerate() {
        let Some((cx, cy, r)) = detect_circle(c) else {
            continue;
        };
        if acc.iter().any(|o| (cx - o.cx).hypot(cy - o.cy) < o.r + r) {
            continue;
        }
        acc.push(CircleItem {
            cx,
            cy,
            r,
            index: i,
            theta: 0.0,
            dir: 1.0,
        });
    }
    if acc.len() < 2 {
        return (Vec::new(), Vec::new());
    }
    if params.sort_axis > 0 {
        acc.sort_by(|a, b| match params.sort_axis {
            1 => a.cx.total_cmp(&b.cx).then_with(|| a.cy.total_cmp(&b.cy)),
            2 => b.cx.total_cmp(&a.cx).then_with(|| a.cy.total_cmp(&b.cy)),
            3 => a.cy.total_cmp(&b.cy).then_with(|| a.cx.total_cmp(&b.cx)),
            4 => b.cy.total_cmp(&a.cy).then_with(|| a.cx.total_cmp(&b.cx)),
            _ => std::cmp::Ordering::Equal,
        });
    }

    let mut groups: Vec<Vec<CircleItem>> = Vec::new();
    let mut cur = vec![acc[0]];
    for k in acc.into_iter().skip(1) {
        if k.center().dist_to(cur.last().unwrap().center()) > params.max_gap {
            groups.push(cur);
            cur = vec![k];
        } else {
            cur.push(k);
        }
    }
    groups.push(cur);

    let mut paths = Vec::new();
    let mut used = Vec::new();
    for mut g in groups {
        if g.len() >= 2 {
            used.extend(g.iter().map(|k| k.index));
            paths.push(circle_group_path(&mut g));
        }
    }
    used.sort();
    (paths, used)
}

#[derive(Clone, Copy)]
struct Edge {
    a: Point,
    b: Point,
    src: usize,
}

#[derive(Clone)]
struct LineGroup {
    d: Point,
    o: Point,
    edges: Vec<(f64, f64, usize)>,
}

impl LineGroup {
    fn pt(&self, t: f64) -> Point {
        Point::new(self.o.x + self.d.x * t, self.o.y + self.d.y * t)
    }

    fn ends(&self, rev: bool) -> (Point, Point) {
        let a = self.pt(self.edges[0].0);
        let b = self.pt(self.edges.last().unwrap().1);
        if rev { (b, a) } else { (a, b) }
    }

    fn pieces(&self, rev: bool) -> Vec<(Point, Point)> {
        let mut pcs: Vec<(Point, Point)> = self
            .edges
            .iter()
            .map(|&(t0, t1, _)| (self.pt(t0), self.pt(t1)))
            .collect();
        if rev {
            pcs.reverse();
            for p in &mut pcs {
                std::mem::swap(&mut p.0, &mut p.1);
            }
        }
        pcs
    }
}

fn canon_dir(d: Point) -> Point {
    let a = d.y.atan2(d.x);
    if a <= -PI / 4.0 - 1e-9 || a > 3.0 * PI / 4.0 + 1e-9 {
        Point::new(-d.x, -d.y)
    } else {
        d
    }
}

fn merge_lines(edges: &[Edge], tol: f64) -> Vec<LineGroup> {
    let mut lines: Vec<LineGroup> = Vec::new();
    for &e in edges {
        let vx = e.b.x - e.a.x;
        let vy = e.b.y - e.a.y;
        let len = vx.hypot(vy);
        if len < 1e-12 {
            continue;
        }
        let dv = Point::new(vx / len, vy / len);
        let mut placed: Option<usize> = None;
        for (idx, g) in lines.iter().enumerate().rev() {
            let ang_tol = tol.min(0.08 * len);
            if (g.d.x * vy - g.d.y * vx).abs() > ang_tol {
                continue;
            }
            if ((e.a.y - g.o.y) * g.d.x - (e.a.x - g.o.x) * g.d.y).abs() > tol {
                continue;
            }
            placed = Some(idx);
            break;
        }
        let g = if let Some(idx) = placed {
            &mut lines[idx]
        } else {
            lines.push(LineGroup {
                d: canon_dir(dv),
                o: e.a,
                edges: Vec::new(),
            });
            lines.last_mut().unwrap()
        };
        let t0 = (e.a.x - g.o.x) * g.d.x + (e.a.y - g.o.y) * g.d.y;
        let t1 = (e.b.x - g.o.x) * g.d.x + (e.b.y - g.o.y) * g.d.y;
        g.edges.push((t0.min(t1), t0.max(t1), e.src));
    }
    for g in &mut lines {
        g.edges
            .sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
        let mut merged: Vec<(f64, f64, usize)> = Vec::new();
        for (t0, t1, s) in g.edges.drain(..) {
            if let Some(last) = merged.last_mut()
                && t0 <= last.1 + 1e-9
            {
                last.1 = last.1.max(t1);
            } else {
                merged.push((t0, t1, s));
            }
        }
        g.edges = merged;
    }
    lines
}

fn split_gaps(lines: Vec<LineGroup>, max_gap: f64) -> Vec<LineGroup> {
    let mut out = Vec::new();
    for g in lines {
        if g.edges.is_empty() {
            continue;
        }
        let mut cur = LineGroup {
            d: g.d,
            o: g.o,
            edges: vec![g.edges[0]],
        };
        for e in g.edges.into_iter().skip(1) {
            if e.0 - cur.edges.last().unwrap().1 > max_gap {
                out.push(cur);
                cur = LineGroup {
                    d: g.d,
                    o: g.o,
                    edges: vec![e],
                };
            } else {
                cur.edges.push(e);
            }
        }
        out.push(cur);
    }
    out
}

fn linker(p0: Point, t0: Point, p3: Point, t1: Point) -> Vec<Segment> {
    let d = p0.dist_to(p3);
    if d < 1e-9 {
        return Vec::new();
    }
    let dd = if d < 0.5 { 2.0 } else { d };
    let lat = ((p3.y - p0.y) * t1.x - (p3.x - p0.x) * t1.y).abs();
    if (t0.x - t1.x).abs() <= 0.005 && (t0.y - t1.y).abs() <= 0.005 && lat < dd * 0.035 {
        return vec![Segment::Line(Line::new(p0, p3))];
    }
    let dot = t0.x * t1.x + t0.y * t1.y;
    let cr = (t1.x * t0.y - t1.y * t0.x).abs();
    if dot >= 0.0 || cr >= 0.14 {
        let k = if dd > 30.0 { 4.0 } else { (0.5 * dd).min(2.0) };
        let ctrl = [p0, add_scaled(p0, t0, k), add_scaled(p3, t1, -k), p3];
        return spline_lines(&ctrl, &[0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0]);
    }
    let h = dd.min(2.0);
    let mut b = (0.4 * h).min(2.0);
    let mut a = 0.5 * b;
    let dv = Point::new(p3.x - p0.x, p3.y - p0.y);
    let e = (t1.x * dv.x + t1.y * dv.y).abs() - (t1.x * dv.y - t1.y * dv.x).abs();
    if e > 0.0 && dv.x * t0.x + dv.y * t0.y <= 0.0 {
        a += e;
        b += e;
    }
    let ctrl = [
        p0,
        add_scaled(p0, t0, a),
        add_scaled(p0, t0, a + h),
        add_scaled(p3, t1, -(b + h)),
        add_scaled(p3, t1, -b),
        p3,
    ];
    spline_lines(&ctrl, &[0.0, 0.0, 0.0, 0.0, 0.05, 0.95, 1.0, 1.0, 1.0, 1.0])
}

fn switches_from_spans(spans: &[(Segment, bool)]) -> Vec<f64> {
    if spans.is_empty() {
        return Vec::new();
    }
    let total = py312_fsum(spans.iter().map(|(s, _)| s.length()));
    let denom = if total > 0.0 { total } else { 1.0 };
    let mut cur = spans[0].1;
    let mut acc = 0.0;
    let mut sw = Vec::new();
    for (s, on) in spans {
        if *on != cur {
            sw.push(acc / denom);
            cur = *on;
        }
        acc += s.length();
    }
    sw
}

pub fn line_fly(contours: &[Contour], params: &LineFlyParams) -> (Vec<ScanPath>, Vec<usize>) {
    let min_edge_len = 0.5;
    let mut edges = Vec::new();
    let mut used = Vec::new();
    for (i, c) in contours.iter().enumerate() {
        if c.segments.is_empty() || !c.segments.iter().all(Segment::is_line) {
            continue;
        }
        let mut added = false;
        for s in &c.segments {
            if s.length() >= min_edge_len {
                edges.push(Edge {
                    a: s.start(),
                    b: s.end(),
                    src: i,
                });
                added = true;
            }
        }
        if added {
            used.push(i);
        }
    }
    if used.is_empty() || edges.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let collinear_tol = (params.angle_tol_deg.to_radians().sin() * 100.0).max(0.05);
    let max_link_len = params.gap_tol;
    let lines = split_gaps(merge_lines(&edges, collinear_tol), 1.1 * max_link_len);
    if lines.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    for e in &edges {
        min_x = min_x.min(e.a.x).min(e.b.x);
        min_y = min_y.min(e.a.y).min(e.b.y);
    }

    let mut cur = Point::new(min_x, min_y);
    let mut pool = lines;
    let mut chains: Vec<Vec<(LineGroup, bool)>> = Vec::new();
    while !pool.is_empty() {
        let mut best: Option<(f64, usize, bool)> = None;
        for (i, g) in pool.iter().enumerate() {
            for rev in [false, true] {
                let d = cur.dist_to(g.ends(rev).0);
                if best.is_none_or(|b| d < b.0 - 1e-9) {
                    best = Some((d, i, rev));
                }
            }
        }
        let (_, i, rev) = best.unwrap();
        let g = pool.remove(i);
        let gd = g.d;
        cur = g.ends(rev).1;
        let mut chain = vec![(g, rev)];
        loop {
            let mut cand: Option<(f64, usize, bool)> = None;
            for (j, h) in pool.iter().enumerate() {
                if (h.d.x - gd.x).abs() > 0.01 || (h.d.y - gd.y).abs() > 0.01 {
                    continue;
                }
                for rv in [false, true] {
                    let d = cur.dist_to(h.ends(rv).0);
                    if d <= max_link_len && cand.is_none_or(|c| d < c.0 - 1e-9) {
                        cand = Some((d, j, rv));
                    }
                }
            }
            let Some((_, j, rv)) = cand else {
                break;
            };
            let h = pool.remove(j);
            cur = h.ends(rv).1;
            chain.push((h, rv));
        }
        chains.push(chain);
    }

    let mut merged: Vec<Vec<(LineGroup, bool)>> = vec![chains.remove(0)];
    for ch in chains {
        let a = merged
            .last()
            .unwrap()
            .last()
            .unwrap()
            .0
            .ends(merged.last().unwrap().last().unwrap().1)
            .1;
        let b = ch[0].0.ends(ch[0].1).0;
        if a.dist_to(b) <= max_link_len {
            merged.last_mut().unwrap().extend(ch);
        } else {
            merged.push(ch);
        }
    }

    let mut paths = Vec::with_capacity(merged.len());
    for ch in merged {
        let mut pieces = Vec::new();
        for (g, rev) in &ch {
            pieces.extend(g.pieces(*rev));
        }
        let mut spans: Vec<(Segment, bool)> = Vec::new();
        for (i, &(a, b)) in pieces.iter().enumerate() {
            if i > 0 {
                let (pa, pb) = pieces[i - 1];
                let t0 = unit(Point::new(pb.x - pa.x, pb.y - pa.y));
                let t1 = unit(Point::new(b.x - a.x, b.y - a.y));
                for seg in linker(pb, t0, a, t1) {
                    spans.push((seg, false));
                }
            }
            spans.push((Segment::Line(Line::new(a, b)), true));
        }
        let switches = switches_from_spans(&spans);
        let segs: Vec<Segment> = spans.into_iter().map(|(s, _)| s).collect();
        paths.push(ScanPath {
            contour: Contour::new(segs, false),
            switches,
        });
    }

    (paths, used)
}

/// Align fly-cut switch fractions to segment boundaries (`flycut._snap_switches`).
pub fn snap_switches(sw: &[f64], stored_len: f64, bounds: &[f64]) -> Vec<f64> {
    let Some(&total) = bounds.last() else {
        return Vec::new();
    };
    if total == 0.0 {
        return sw.iter().map(|&s| s.clamp(0.0, 1.0)).collect();
    }
    let mut off = 0.0_f64;
    let mut j = 0usize;
    let mut out = Vec::with_capacity(sw.len());
    for &s in sw {
        let mut x = s * stored_len + off;
        while j + 1 < bounds.len() && bounds[j + 1] <= x {
            j += 1;
        }
        let k = if j + 1 >= bounds.len() || x - bounds[j] <= bounds[j + 1] - x {
            j
        } else {
            j + 1
        };
        if (bounds[k] - x).abs() <= 1e-3 {
            off = bounds[k] - s * stored_len;
            x = bounds[k];
        }
        out.push((x / total).clamp(0.0, 1.0));
    }
    out
}
