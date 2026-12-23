//! Arc-preserving SVG importer backed by pure-Rust `roxmltree` + `kurbo` + `usvg`.
//!
//! Mirrors `rebuild/rslaser/io/svg_import.py`:
//! - CSS `<style>` rules (type, `.class`, `#id`, inline `style=`)
//! - `<use>` referencing `<symbol>`, `<svg>`, or arbitrary elements (bounded by `ImportLimits`)
//! - Nested `<svg>` viewBox / `preserveAspectRatio` viewport transforms
//! - Units (`mm`, `cm`, `in`, `pt`, `pc`, `px` at 96 DPI: `PX_MM = 25.4 / 96.0`) and Y-flip about
//!   document height
//! - `display:none` and inherited/overridable `visibility:hidden|collapse` skipping
//! - Exact circular [`Arc`] preservation on `<circle>`, circular `<ellipse>`, rounded `<rect>`,
//!   and `<path A>` commands (closing a run of co-circular arcs spanning 360° into one full Arc)
//! - Non-arc fallback through `usvg` when `preserve_arcs == false`.

use crate::limits::{EntityBudget, ImportLimits, LimitError};
use indexmap::IndexMap;
use kurbo::{BezPath, PathEl, Shape};
use roxmltree::{Document as XmlDoc, Node};
use rslaser_geom::curves::join_segments;
use rslaser_model::{Arc, Contour, Craft, Document, Line, Part, Point, Segment};
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;
use std::path::Path;
use thiserror::Error;

pub const PX_MM: f64 = 25.4 / 96.0;
const DEFAULT_JOIN_TOL: f64 = 0.05;
const MAX_USE_DEPTH: usize = 64;

/// 2D affine matrix `(a, b, c, d, e, f)` matching SVG `matrix(a b c d e f)`:
/// `x' = a*x + c*y + e`, `y' = b*x + d*y + f`.
type Affine = [f64; 6];

const IDENT: Affine = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

#[inline]
fn mul(m: Affine, n: Affine) -> Affine {
    [
        m[0] * n[0] + m[2] * n[1],
        m[1] * n[0] + m[3] * n[1],
        m[0] * n[2] + m[2] * n[3],
        m[1] * n[2] + m[3] * n[3],
        m[0] * n[4] + m[2] * n[5] + m[4],
        m[1] * n[4] + m[3] * n[5] + m[5],
    ]
}

#[inline]
fn apply(m: Affine, p: Point) -> Point {
    Point::new(
        m[0] * p.x + m[2] * p.y + m[4],
        m[1] * p.x + m[3] * p.y + m[5],
    )
}

#[inline]
fn apply_lin(m: Affine, v: Point) -> Point {
    Point::new(m[0] * v.x + m[2] * v.y, m[1] * v.x + m[3] * v.y)
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SvgImportOptions {
    pub tol: f64,
    pub preserve_arcs: bool,
    pub ignore_hidden: bool,
    pub limits: ImportLimits,
}

impl Default for SvgImportOptions {
    fn default() -> Self {
        Self {
            tol: 0.05,
            preserve_arcs: true,
            ignore_hidden: true,
            limits: ImportLimits::default(),
        }
    }
}

#[derive(Debug, Error)]
pub enum SvgError {
    #[error("io error: {0}")]
    Io(String),
    #[error("svg parse error: {0}")]
    Parse(String),
    #[error("import limit exceeded: {0}")]
    Limit(#[from] LimitError),
}

// --------------------------------------------------------------------------- CSS <style>

#[derive(Debug, Clone)]
struct CssRule {
    selector: String,
    specificity: (u32, u32, u32),
    order: usize,
    decls: IndexMap<String, String>,
}

fn parse_decls(raw: &str) -> IndexMap<String, String> {
    let mut map = IndexMap::new();
    for part in raw.split(';') {
        if let Some((k, v)) = part.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            let val = val.strip_suffix("!important").unwrap_or(val).trim();
            if !key.is_empty() && !val.is_empty() {
                map.insert(key, val.to_string());
            }
        }
    }
    map
}

fn selector_specificity(sel: &str) -> (u32, u32, u32) {
    let mut id_c = 0;
    let mut cls_c = 0;
    let mut tag_c = 0;
    let bytes = sel.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'#' => {
                id_c += 1;
                i += 1;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_')
                {
                    i += 1;
                }
            }
            b'.' => {
                cls_c += 1;
                i += 1;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_')
                {
                    i += 1;
                }
            }
            b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'+' | b'~' | b'*' => i += 1,
            c if c.is_ascii_alphabetic() => {
                tag_c += 1;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_')
                {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    (id_c, cls_c, tag_c)
}

fn parse_stylesheets(doc: &XmlDoc<'_>) -> Vec<CssRule> {
    let mut rules = Vec::new();
    let mut order = 0usize;
    for node in doc.descendants() {
        if node.is_element() && node.tag_name().name() == "style" {
            let mut css = String::new();
            for ch in node.children() {
                if let Some(t) = ch.text() {
                    css.push_str(t);
                }
            }
            // Strip /* ... */ comments
            let mut clean = String::with_capacity(css.len());
            let mut rest = css.as_str();
            while let Some(start) = rest.find("/*") {
                clean.push_str(&rest[..start]);
                if let Some(end) = rest[start + 2..].find("*/") {
                    rest = &rest[start + 2 + end + 2..];
                } else {
                    rest = "";
                    break;
                }
            }
            clean.push_str(rest);

            for block in clean.split('}') {
                if let Some((sels, body)) = block.split_once('{') {
                    let decls = parse_decls(body);
                    if decls.is_empty() {
                        continue;
                    }
                    for sel in sels.split(',') {
                        let s = sel.trim();
                        if !s.is_empty() && !s.starts_with('@') {
                            rules.push(CssRule {
                                selector: s.to_string(),
                                specificity: selector_specificity(s),
                                order,
                                decls: decls.clone(),
                            });
                            order += 1;
                        }
                    }
                }
            }
        }
    }
    rules
}

fn simple_selector_matches(node: Node<'_, '_>, sel: &str) -> bool {
    let s = sel.trim();
    if s.is_empty() {
        return false;
    }
    if s == "*" {
        return true;
    }
    let mut rest = s;
    let mut tag_want: Option<&str> = None;
    let mut id_want: Option<&str> = None;
    let mut classes_want: Vec<&str> = Vec::new();

    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('#') {
            let end = r
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
                .unwrap_or(r.len());
            id_want = Some(&r[..end]);
            rest = &r[end..];
        } else if let Some(r) = rest.strip_prefix('.') {
            let end = r
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
                .unwrap_or(r.len());
            classes_want.push(&r[..end]);
            rest = &r[end..];
        } else if rest.as_bytes()[0].is_ascii_alphabetic() {
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
                .unwrap_or(rest.len());
            tag_want = Some(&rest[..end]);
            rest = &rest[end..];
        } else {
            return false;
        }
    }

    if let Some(tw) = tag_want
        && !node.tag_name().name().eq_ignore_ascii_case(tw)
    {
        return false;
    }
    if let Some(iw) = id_want
        && node.attribute("id") != Some(iw)
    {
        return false;
    }
    if !classes_want.is_empty() {
        let node_classes: Vec<&str> = node
            .attribute("class")
            .unwrap_or("")
            .split_whitespace()
            .collect();
        for cw in classes_want {
            if !node_classes.contains(&cw) {
                return false;
            }
        }
    }
    true
}

fn selector_matches(node: Node<'_, '_>, sel: &str) -> bool {
    let parts: Vec<&str> = sel.split_whitespace().collect();
    let Some((&last, ancestors)) = parts.split_last() else {
        return false;
    };
    if !simple_selector_matches(node, last) {
        return false;
    }
    let mut cur = node.parent_element();
    for &part in ancestors.iter().rev() {
        if part == ">" {
            continue;
        }
        let mut found = false;
        while let Some(anc) = cur {
            cur = anc.parent_element();
            if simple_selector_matches(anc, part) {
                found = true;
                break;
            }
        }
        if !found {
            return false;
        }
    }
    true
}

fn computed_style(node: Node<'_, '_>, rules: &[CssRule], parent_vis: &str) -> (bool, String) {
    // Returns (display_none, effective_visibility)
    let mut matched: Vec<&CssRule> = rules
        .iter()
        .filter(|r| selector_matches(node, &r.selector))
        .collect();
    matched.sort_by_key(|r| (r.specificity, r.order));

    let mut display = node
        .attribute("display")
        .map(|s| s.trim().to_ascii_lowercase());
    let mut visibility = node
        .attribute("visibility")
        .map(|s| s.trim().to_ascii_lowercase());

    for r in matched {
        if let Some(d) = r.decls.get("display") {
            display = Some(d.to_ascii_lowercase());
        }
        if let Some(v) = r.decls.get("visibility") {
            visibility = Some(v.to_ascii_lowercase());
        }
    }
    if let Some(inline) = node.attribute("style") {
        let decls = parse_decls(inline);
        if let Some(d) = decls.get("display") {
            display = Some(d.to_ascii_lowercase());
        }
        if let Some(v) = decls.get("visibility") {
            visibility = Some(v.to_ascii_lowercase());
        }
    }

    let is_none = display.as_deref() == Some("none");
    let vis = visibility.unwrap_or_else(|| parent_vis.to_string());
    (is_none, vis)
}

// --------------------------------------------------------------------------- Units & numbers

fn unit_factor_px(unit: &str) -> f64 {
    let mm = match unit {
        "mm" => 1.0,
        "cm" => 10.0,
        "in" => 25.4,
        "pt" => 25.4 / 72.0,
        "pc" => 25.4 / 6.0,
        "px" | "" => PX_MM,
        _ => PX_MM,
    };
    mm / PX_MM
}

fn parse_len_px(s: Option<&str>, ref_len: f64, default: f64) -> f64 {
    let Some(raw) = s.map(str::trim).filter(|s| !s.is_empty()) else {
        return default;
    };
    let bytes = raw.as_bytes();
    let mut i = 0;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
        i += 1;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let saved = i;
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let d0 = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == d0 {
            i = saved;
        }
    }
    let Ok(val) = raw[..i].parse::<f64>() else {
        return default;
    };
    if !val.is_finite() {
        return default;
    }
    let unit = raw[i..].trim();
    let res = if unit == "%" {
        val / 100.0 * ref_len
    } else {
        val * unit_factor_px(unit)
    };
    if res.is_finite() { res } else { default }
}

fn parse_len_mm(s: Option<&str>) -> Option<f64> {
    let raw = s.map(str::trim).filter(|s| !s.is_empty())?;
    if raw.ends_with('%') {
        return None;
    }
    Some(parse_len_px(Some(raw), 0.0, 0.0) * PX_MM)
}

fn parse_numbers(s: &str) -> Vec<f64> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_digit() || b == b'-' || b == b'+' || b == b'.' {
            let start = i;
            if b == b'-' || b == b'+' {
                i += 1;
            }
            let mut seen_dot = false;
            while i < bytes.len() {
                let c = bytes[i];
                if c.is_ascii_digit() {
                    i += 1;
                } else if c == b'.' && !seen_dot {
                    seen_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
                let saved = i;
                i += 1;
                if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                    i += 1;
                }
                let d0 = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i == d0 {
                    i = saved;
                }
            }
            if let Ok(v) = s[start..i].parse::<f64>()
                && v.is_finite()
            {
                out.push(v);
            }
        } else {
            i += 1;
        }
    }
    out
}

fn parse_viewbox(el: Node<'_, '_>) -> Option<[f64; 4]> {
    let vb = el.attribute("viewBox")?;
    let nums = parse_numbers(vb);
    if nums.len() == 4 {
        Some([nums[0], nums[1], nums[2], nums[3]])
    } else {
        None
    }
}

fn viewport_transform(
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    vb: Option<[f64; 4]>,
    par: Option<&str>,
) -> Affine {
    let mut m = [1.0, 0.0, 0.0, 1.0, x, y];
    let Some([vx, vy, vw, vh]) = vb else {
        return m;
    };
    if vw <= 0.0 || vh <= 0.0 {
        return m;
    }
    let sx0 = w / vw;
    let sy0 = h / vh;
    let parts: Vec<&str> = par.unwrap_or("xMidYMid meet").split_whitespace().collect();
    let align = parts.first().copied().unwrap_or("xMidYMid");
    let (sx, sy, tx, ty) = if align != "none" && align.len() >= 8 && align.is_ascii() {
        let slice = parts.get(1).copied() == Some("slice");
        let s = if slice { sx0.max(sy0) } else { sx0.min(sy0) };
        let fx = match &align[..4] {
            "xMin" => 0.0,
            "xMax" => 1.0,
            _ => 0.5,
        };
        let fy = match &align[4..] {
            "YMin" => 0.0,
            "YMax" => 1.0,
            _ => 0.5,
        };
        (s, s, fx * (w - vw * s), fy * (h - vh * s))
    } else {
        (sx0, sy0, 0.0, 0.0)
    };
    m = mul(m, [1.0, 0.0, 0.0, 1.0, tx, ty]);
    m = mul(m, [sx, 0.0, 0.0, sy, 0.0, 0.0]);
    m = mul(m, [1.0, 0.0, 0.0, 1.0, -vx, -vy]);
    m
}

fn parse_transform(attr: Option<&str>) -> Affine {
    let Some(s) = attr else {
        return IDENT;
    };
    let mut m = IDENT;
    let mut rest = s;
    while let Some(open) = rest.find('(') {
        let name = rest[..open].trim().trim_start_matches(',').trim();
        let after = &rest[open + 1..];
        let Some(close) = after.find(')') else {
            break;
        };
        let args = parse_numbers(&after[..close]);
        rest = &after[close + 1..];
        let t = match name {
            "matrix" if args.len() >= 6 => [args[0], args[1], args[2], args[3], args[4], args[5]],
            "translate" if !args.is_empty() => {
                let tx = args[0];
                let ty = args.get(1).copied().unwrap_or(0.0);
                [1.0, 0.0, 0.0, 1.0, tx, ty]
            }
            "scale" if !args.is_empty() => {
                let sx = args[0];
                let sy = args.get(1).copied().unwrap_or(sx);
                [sx, 0.0, 0.0, sy, 0.0, 0.0]
            }
            "rotate" if !args.is_empty() => {
                let a = args[0].to_radians();
                let (sa, ca) = a.sin_cos();
                let r = [ca, sa, -sa, ca, 0.0, 0.0];
                if args.len() >= 3 {
                    let cx = args[1];
                    let cy = args[2];
                    mul(
                        mul([1.0, 0.0, 0.0, 1.0, cx, cy], r),
                        [1.0, 0.0, 0.0, 1.0, -cx, -cy],
                    )
                } else {
                    r
                }
            }
            "skewX" if !args.is_empty() => [1.0, 0.0, args[0].to_radians().tan(), 1.0, 0.0, 0.0],
            "skewY" if !args.is_empty() => [1.0, args[0].to_radians().tan(), 0.0, 1.0, 0.0, 0.0],
            _ => IDENT,
        };
        m = mul(m, t);
    }
    m
}

// --------------------------------------------------------------------------- Segment builder

struct SubpathBuilder {
    world: Affine,
    tol_px: f64,
    preserve_arcs: bool,
    segs: Vec<Segment>,
}

impl SubpathBuilder {
    fn new(world: Affine, tol_px: f64, preserve_arcs: bool) -> Self {
        Self {
            world,
            tol_px,
            preserve_arcs,
            segs: Vec::new(),
        }
    }

    #[inline]
    fn mm(&self, p: Point) -> Point {
        apply(self.world, p)
    }

    fn line(&mut self, p0: Point, p1: Point) {
        let a = self.mm(p0);
        let b = self.mm(p1);
        if a.dist_to(b) > 1e-9 {
            self.segs.push(Segment::Line(Line::new(a, b)));
        }
    }

    fn polyline(&mut self, pts: &[Point]) {
        for w in pts.windows(2) {
            self.line(w[0], w[1]);
        }
    }

    fn bezier(&mut self, ctrl: &[Point]) {
        const MAX_BEZIER_PTS: usize = 16_384;
        let mut out = vec![ctrl[0]];
        bezier_flat(ctrl, self.tol_px, &mut out, 0, MAX_BEZIER_PTS);
        if let Some(last) = out.last_mut() {
            *last = *ctrl.last().unwrap();
        }
        self.polyline(&out);
    }

    #[allow(clippy::too_many_arguments)]
    fn arc_ellipse(
        &mut self,
        p0: Point,
        p1: Point,
        c: Point,
        u: Point,
        v: Point,
        t0: f64,
        sweep: f64,
    ) {
        let nu = u.x.hypot(u.y);
        let nv = v.x.hypot(v.y);
        if nu < 1e-12 || nv < 1e-12 || sweep.abs() < 1e-15 {
            self.line(p0, p1);
            return;
        }
        let dot = u.x * v.x + u.y * v.y;
        let cross = u.x * v.y - u.y * v.x;
        if self.preserve_arcs
            && (nu - nv).abs() <= 1e-9 * nu.max(nv)
            && dot.abs() <= 1e-9 * nu * nv
            && sweep.abs() < 2.0 * PI - 1e-9
        {
            let a = self.mm(p0);
            let b = self.mm(p1);
            if a.dist_to(b) > 1e-9 {
                let ccw_px = (sweep * cross) > 0.0;
                let wdet = self.world[0] * self.world[3] - self.world[1] * self.world[2];
                self.segs.push(Segment::Arc(Arc::new(
                    a,
                    b,
                    self.mm(c),
                    ccw_px == (wdet > 0.0),
                )));
            }
            return;
        }
        let s1 = nu * nu + nv * nv;
        let smax = (0.5 * (s1 + (s1 * s1 - 4.0 * cross * cross).max(0.0).sqrt())).sqrt();
        let h = if smax > 0.0 {
            (8.0 * self.tol_px / smax).sqrt()
        } else {
            PI / 8.0
        };
        let n = ((sweep.abs() / h).ceil() as usize).clamp(2, 100_000);
        let mut pts = Vec::with_capacity(n + 1);
        pts.push(p0);
        for i in 1..n {
            let t = t0 + sweep * (i as f64) / (n as f64);
            let (st, ct) = t.sin_cos();
            pts.push(Point::new(
                c.x + u.x * ct + v.x * st,
                c.y + u.y * ct + v.y * st,
            ));
        }
        pts.push(p1);
        self.polyline(&pts);
    }
}

fn bezier_flat(ctrl: &[Point], tol: f64, out: &mut Vec<Point>, depth: usize, max_pts: usize) {
    let a = ctrl[0];
    let b = *ctrl.last().unwrap();
    if out.len() >= max_pts {
        out.push(b);
        return;
    }
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len = dx.hypot(dy);
    let mut dev = 0.0_f64;
    for q in &ctrl[1..ctrl.len() - 1] {
        let d = if len > 1e-15 {
            ((q.x - a.x) * dy - (q.y - a.y) * dx).abs() / len
        } else {
            q.dist_to(a)
        };
        if d > dev {
            dev = d;
        }
    }
    if dev <= tol || depth >= 24 {
        out.push(b);
        return;
    }
    let mut left = vec![ctrl[0]];
    let mut right = vec![*ctrl.last().unwrap()];
    let mut pts = ctrl.to_vec();
    while pts.len() > 1 {
        let mut next = Vec::with_capacity(pts.len() - 1);
        for w in pts.windows(2) {
            next.push(Point::new(0.5 * (w[0].x + w[1].x), 0.5 * (w[0].y + w[1].y)));
        }
        left.push(next[0]);
        right.push(*next.last().unwrap());
        pts = next;
    }
    right.reverse();
    bezier_flat(&left, tol, out, depth + 1, max_pts);
    bezier_flat(&right, tol, out, depth + 1, max_pts);
}

fn full_circle_if_closed(segs: &[Segment]) -> Option<Arc> {
    if segs.is_empty() {
        return None;
    }
    let mut first = None;
    let mut total_sweep = 0.0_f64;
    for s in segs {
        let Segment::Arc(a) = s else {
            return None;
        };
        if let Some(a0) = first {
            let r0 = Arc::radius(&a0);
            let scale = r0.max(1.0);
            if a.center.dist_to(a0.center) > 1e-9 * scale
                || (a.radius() - r0).abs() > 1e-9 * scale
                || a.ccw != a0.ccw
            {
                return None;
            }
        } else {
            first = Some(*a);
        }
        total_sweep += a.sweep().abs();
    }
    let a0 = first?;
    if (total_sweep - 2.0 * PI).abs() > 1e-6 {
        return None;
    }
    Some(Arc::new(a0.start, a0.start, a0.center, a0.ccw))
}

/// Convert SVG endpoint-parameterized arc to center parameterization (SVG 1.1 F.6.5 / F.6.6).
#[allow(clippy::too_many_arguments)]
fn svg_arc_to_center(
    p0: Point,
    p1: Point,
    mut rx: f64,
    mut ry: f64,
    x_rot_deg: f64,
    large_arc: bool,
    sweep_flag: bool,
) -> Option<(Point, Point, Point, f64, f64)> {
    if p0.dist_to(p1) < 1e-12 {
        return None;
    }
    rx = rx.abs();
    ry = ry.abs();
    if rx < 1e-12 || ry < 1e-12 {
        return None;
    }
    let phi = x_rot_deg.to_radians();
    let (sp, cp) = phi.sin_cos();
    let dx2 = 0.5 * (p0.x - p1.x);
    let dy2 = 0.5 * (p0.y - p1.y);
    let x1p = cp * dx2 + sp * dy2;
    let y1p = -sp * dx2 + cp * dy2;

    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }

    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let x1p2 = x1p * x1p;
    let y1p2 = y1p * y1p;
    let num = (rx2 * ry2 - rx2 * y1p2 - ry2 * x1p2).max(0.0);
    let den = (rx2 * y1p2 + ry2 * x1p2).max(1e-30);
    let sign = if large_arc == sweep_flag { -1.0 } else { 1.0 };
    let coef = sign * (num / den).sqrt();
    let cxp = coef * (rx * y1p / ry);
    let cyp = coef * (-ry * x1p / rx);
    let cx = cp * cxp - sp * cyp + 0.5 * (p0.x + p1.x);
    let cy = sp * cxp + cp * cyp + 0.5 * (p0.y + p1.y);

    let vec_angle = |ux: f64, uy: f64, vx: f64, vy: f64| -> f64 {
        (ux * vy - uy * vx).atan2(ux * vx + uy * vy)
    };
    let vx1 = (x1p - cxp) / rx;
    let vy1 = (y1p - cyp) / ry;
    let vx2 = (-x1p - cxp) / rx;
    let vy2 = (-y1p - cyp) / ry;
    let t0 = vec_angle(1.0, 0.0, vx1, vy1);
    let mut dt = vec_angle(vx1, vy1, vx2, vy2);
    if !sweep_flag && dt > 0.0 {
        dt -= 2.0 * PI;
    } else if sweep_flag && dt < 0.0 {
        dt += 2.0 * PI;
    }
    let u = Point::new(rx * cp, rx * sp);
    let v = Point::new(-ry * sp, ry * cp);
    Some((Point::new(cx, cy), u, v, t0, dt))
}

// --------------------------------------------------------------------------- SVG path data parser

struct PathTokenizer<'a> {
    bytes: &'a [u8],
    src: &'a str,
    pos: usize,
}

impl<'a> PathTokenizer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            src,
            pos: 0,
        }
    }

    fn skip_ws_comma(&mut self) {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace() || b == b',' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek_cmd(&mut self) -> Option<char> {
        self.skip_ws_comma();
        if self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_alphabetic() {
            Some(self.bytes[self.pos] as char)
        } else {
            None
        }
    }

    fn next_cmd(&mut self) -> Option<char> {
        let c = self.peek_cmd()?;
        self.pos += 1;
        Some(c)
    }

    fn next_num(&mut self) -> Option<f64> {
        self.skip_ws_comma();
        let start = self.pos;
        if self.pos < self.bytes.len()
            && (self.bytes[self.pos] == b'+' || self.bytes[self.pos] == b'-')
        {
            self.pos += 1;
        }
        let mut seen_dot = false;
        let mut has_digit = false;
        while self.pos < self.bytes.len() {
            let c = self.bytes[self.pos];
            if c.is_ascii_digit() {
                has_digit = true;
                self.pos += 1;
            } else if c == b'.' && !seen_dot {
                seen_dot = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        if !has_digit {
            self.pos = start;
            return None;
        }
        if self.pos < self.bytes.len()
            && (self.bytes[self.pos] == b'e' || self.bytes[self.pos] == b'E')
        {
            let saved = self.pos;
            self.pos += 1;
            if self.pos < self.bytes.len()
                && (self.bytes[self.pos] == b'+' || self.bytes[self.pos] == b'-')
            {
                self.pos += 1;
            }
            let d0 = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            if self.pos == d0 {
                self.pos = saved;
            }
        }
        self.src[start..self.pos]
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
    }

    fn next_flag(&mut self) -> Option<bool> {
        self.skip_ws_comma();
        if self.pos >= self.bytes.len() {
            return None;
        }
        match self.bytes[self.pos] {
            b'0' => {
                self.pos += 1;
                Some(false)
            }
            b'1' => {
                self.pos += 1;
                Some(true)
            }
            _ => None,
        }
    }
}

fn parse_svg_path_subpaths(
    d: &str,
    m: Affine,
    world: Affine,
    tol_px: f64,
    preserve_arcs: bool,
) -> Vec<(Vec<Segment>, bool)> {
    let mut tok = PathTokenizer::new(d);
    let mut out = Vec::new();
    let mut b: Option<SubpathBuilder> = None;
    let mut cur = Point::origin();
    let mut start = Point::origin();
    let mut prev_ctrl: Option<Point> = None;
    let mut prev_cmd = ' ';
    let mut cmd = ' ';

    loop {
        if let Some(c) = tok.next_cmd() {
            cmd = c;
        } else if cmd == ' ' || cmd == 'Z' || cmd == 'z' {
            break;
        } else if tok.peek_cmd().is_none() {
            // implicit repeat; M->L, m->l
            if cmd == 'M' {
                cmd = 'L';
            } else if cmd == 'm' {
                cmd = 'l';
            }
        }

        let tr = |p: Point| apply(m, p);
        match cmd {
            'M' | 'm' => {
                let (Some(x), Some(y)) = (tok.next_num(), tok.next_num()) else {
                    break;
                };
                if let Some(prev) = b.take()
                    && !prev.segs.is_empty()
                {
                    out.push((prev.segs, false));
                }
                let p = if cmd == 'm' {
                    Point::new(cur.x + x, cur.y + y)
                } else {
                    Point::new(x, y)
                };
                cur = p;
                start = p;
                b = Some(SubpathBuilder::new(world, tol_px, preserve_arcs));
                prev_ctrl = None;
                prev_cmd = cmd;
                // subsequent coordinate pairs are treated as L / l
                cmd = if cmd == 'm' { 'l' } else { 'L' };
            }
            'L' | 'l' => {
                let (Some(x), Some(y)) = (tok.next_num(), tok.next_num()) else {
                    break;
                };
                let p = if cmd == 'l' {
                    Point::new(cur.x + x, cur.y + y)
                } else {
                    Point::new(x, y)
                };
                b.get_or_insert_with(|| SubpathBuilder::new(world, tol_px, preserve_arcs))
                    .line(tr(cur), tr(p));
                cur = p;
                prev_ctrl = None;
                prev_cmd = cmd;
            }
            'H' | 'h' => {
                let Some(x) = tok.next_num() else {
                    break;
                };
                let p = Point::new(if cmd == 'h' { cur.x + x } else { x }, cur.y);
                b.get_or_insert_with(|| SubpathBuilder::new(world, tol_px, preserve_arcs))
                    .line(tr(cur), tr(p));
                cur = p;
                prev_ctrl = None;
                prev_cmd = cmd;
            }
            'V' | 'v' => {
                let Some(y) = tok.next_num() else {
                    break;
                };
                let p = Point::new(cur.x, if cmd == 'v' { cur.y + y } else { y });
                b.get_or_insert_with(|| SubpathBuilder::new(world, tol_px, preserve_arcs))
                    .line(tr(cur), tr(p));
                cur = p;
                prev_ctrl = None;
                prev_cmd = cmd;
            }
            'C' | 'c' => {
                let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x), Some(y)) = (
                    tok.next_num(),
                    tok.next_num(),
                    tok.next_num(),
                    tok.next_num(),
                    tok.next_num(),
                    tok.next_num(),
                ) else {
                    break;
                };
                let (c1, c2, p) = if cmd == 'c' {
                    (
                        Point::new(cur.x + x1, cur.y + y1),
                        Point::new(cur.x + x2, cur.y + y2),
                        Point::new(cur.x + x, cur.y + y),
                    )
                } else {
                    (Point::new(x1, y1), Point::new(x2, y2), Point::new(x, y))
                };
                b.get_or_insert_with(|| SubpathBuilder::new(world, tol_px, preserve_arcs))
                    .bezier(&[tr(cur), tr(c1), tr(c2), tr(p)]);
                cur = p;
                prev_ctrl = Some(c2);
                prev_cmd = cmd;
            }
            'S' | 's' => {
                let (Some(x2), Some(y2), Some(x), Some(y)) = (
                    tok.next_num(),
                    tok.next_num(),
                    tok.next_num(),
                    tok.next_num(),
                ) else {
                    break;
                };
                let c1 = if matches!(prev_cmd, 'C' | 'c' | 'S' | 's')
                    && let Some(pc) = prev_ctrl
                {
                    Point::new(2.0 * cur.x - pc.x, 2.0 * cur.y - pc.y)
                } else {
                    cur
                };
                let (c2, p) = if cmd == 's' {
                    (
                        Point::new(cur.x + x2, cur.y + y2),
                        Point::new(cur.x + x, cur.y + y),
                    )
                } else {
                    (Point::new(x2, y2), Point::new(x, y))
                };
                b.get_or_insert_with(|| SubpathBuilder::new(world, tol_px, preserve_arcs))
                    .bezier(&[tr(cur), tr(c1), tr(c2), tr(p)]);
                cur = p;
                prev_ctrl = Some(c2);
                prev_cmd = cmd;
            }
            'Q' | 'q' => {
                let (Some(x1), Some(y1), Some(x), Some(y)) = (
                    tok.next_num(),
                    tok.next_num(),
                    tok.next_num(),
                    tok.next_num(),
                ) else {
                    break;
                };
                let (c1, p) = if cmd == 'q' {
                    (
                        Point::new(cur.x + x1, cur.y + y1),
                        Point::new(cur.x + x, cur.y + y),
                    )
                } else {
                    (Point::new(x1, y1), Point::new(x, y))
                };
                b.get_or_insert_with(|| SubpathBuilder::new(world, tol_px, preserve_arcs))
                    .bezier(&[tr(cur), tr(c1), tr(p)]);
                cur = p;
                prev_ctrl = Some(c1);
                prev_cmd = cmd;
            }
            'T' | 't' => {
                let (Some(x), Some(y)) = (tok.next_num(), tok.next_num()) else {
                    break;
                };
                let c1 = if matches!(prev_cmd, 'Q' | 'q' | 'T' | 't')
                    && let Some(pc) = prev_ctrl
                {
                    Point::new(2.0 * cur.x - pc.x, 2.0 * cur.y - pc.y)
                } else {
                    cur
                };
                let p = if cmd == 't' {
                    Point::new(cur.x + x, cur.y + y)
                } else {
                    Point::new(x, y)
                };
                b.get_or_insert_with(|| SubpathBuilder::new(world, tol_px, preserve_arcs))
                    .bezier(&[tr(cur), tr(c1), tr(p)]);
                cur = p;
                prev_ctrl = Some(c1);
                prev_cmd = cmd;
            }
            'A' | 'a' => {
                let (
                    Some(rx),
                    Some(ry),
                    Some(x_rot),
                    Some(large_arc),
                    Some(sweep_flag),
                    Some(x),
                    Some(y),
                ) = (
                    tok.next_num(),
                    tok.next_num(),
                    tok.next_num(),
                    tok.next_flag(),
                    tok.next_flag(),
                    tok.next_num(),
                    tok.next_num(),
                )
                else {
                    break;
                };
                let p = if cmd == 'a' {
                    Point::new(cur.x + x, cur.y + y)
                } else {
                    Point::new(x, y)
                };
                let sb = b.get_or_insert_with(|| SubpathBuilder::new(world, tol_px, preserve_arcs));
                if let Some((c, u, v, t0, sweep)) =
                    svg_arc_to_center(cur, p, rx, ry, x_rot, large_arc, sweep_flag)
                {
                    sb.arc_ellipse(
                        tr(cur),
                        tr(p),
                        tr(c),
                        apply_lin(m, u),
                        apply_lin(m, v),
                        t0,
                        sweep,
                    );
                } else {
                    sb.line(tr(cur), tr(p));
                }
                cur = p;
                prev_ctrl = None;
                prev_cmd = cmd;
            }
            'Z' | 'z' => {
                if let Some(mut sb) = b.take() {
                    sb.line(tr(cur), tr(start));
                    if !sb.segs.is_empty() {
                        out.push((sb.segs, true));
                    }
                }
                cur = start;
                prev_ctrl = None;
                prev_cmd = cmd;
                cmd = ' ';
            }
            _ => break,
        }
    }
    if let Some(sb) = b
        && !sb.segs.is_empty()
    {
        out.push((sb.segs, false));
    }
    out
}

// --------------------------------------------------------------------------- Tree traversal

struct SvgWalker<'a> {
    ids: IndexMap<&'a str, Node<'a, 'a>>,
    rules: Vec<CssRule>,
    world: Affine,
    tol_px: f64,
    opts: &'a SvgImportOptions,
    budget: EntityBudget,
    contours: Vec<Contour>,
    loose: Vec<Segment>,
}

impl<'a> SvgWalker<'a> {
    fn local_tol_px(&self, cur_m: Affine) -> f64 {
        let sx = cur_m[0].hypot(cur_m[1]);
        let sy = cur_m[2].hypot(cur_m[3]);
        let cur_m_scale = sx.max(sy);
        if cur_m_scale > 1.0 && cur_m_scale.is_finite() {
            self.tol_px / cur_m_scale.max(1e-9)
        } else {
            self.tol_px
        }
    }

    fn emit_subpaths(&mut self, subpaths: Vec<(Vec<Segment>, bool)>) -> Result<(), SvgError> {
        let mut total_segs = self.loose.len();
        for c in &self.contours {
            total_segs = total_segs.saturating_add(c.segments.len());
        }
        for (segs, closed) in subpaths {
            total_segs = total_segs.saturating_add(segs.len());
            self.opts.limits.check_segments(total_segs)?;
            if closed {
                if let Some(full) = full_circle_if_closed(&segs) {
                    self.contours
                        .push(Contour::new(vec![Segment::Arc(full)], true));
                } else {
                    self.contours.push(Contour::new(segs, true));
                }
            } else {
                self.loose.extend(segs);
            }
        }
        Ok(())
    }

    fn walk(
        &mut self,
        node: Node<'a, 'a>,
        m: Affine,
        vw: f64,
        vh: f64,
        parent_vis: &str,
        depth: usize,
        is_root: bool,
    ) -> Result<(), SvgError> {
        if !node.is_element() {
            return Ok(());
        }
        if depth > MAX_USE_DEPTH {
            return Err(SvgError::Limit(LimitError::MaxDepth {
                got: depth,
                max: MAX_USE_DEPTH,
            }));
        }
        self.budget.add(1)?;

        let tag = node.tag_name().name();
        if !is_root
            && matches!(
                tag,
                "defs"
                    | "symbol"
                    | "mask"
                    | "marker"
                    | "pattern"
                    | "clipPath"
                    | "style"
                    | "title"
                    | "desc"
                    | "metadata"
                    | "text"
                    | "image"
            )
        {
            return Ok(());
        }

        let (display_none, vis) = computed_style(node, &self.rules, parent_vis);
        if self.opts.ignore_hidden && display_none {
            return Ok(());
        }
        let own_m = parse_transform(node.attribute("transform"));
        let cur_m = mul(m, own_m);
        let hidden = self.opts.ignore_hidden && matches!(vis.as_str(), "hidden" | "collapse");

        match tag {
            "svg" => {
                let (next_m, nw, nh) = if is_root {
                    let vb = parse_viewbox(node);
                    let w = parse_len_px(node.attribute("width"), vw, vw);
                    let h = parse_len_px(node.attribute("height"), vh, vh);
                    let vt = viewport_transform(
                        0.0,
                        0.0,
                        w,
                        h,
                        vb,
                        node.attribute("preserveAspectRatio"),
                    );
                    (
                        mul(cur_m, vt),
                        vb.map_or(w, |v| v[2]),
                        vb.map_or(h, |v| v[3]),
                    )
                } else {
                    let x = parse_len_px(node.attribute("x"), vw, 0.0);
                    let y = parse_len_px(node.attribute("y"), vh, 0.0);
                    let w = parse_len_px(node.attribute("width"), vw, vw);
                    let h = parse_len_px(node.attribute("height"), vh, vh);
                    let vb = parse_viewbox(node);
                    let vt =
                        viewport_transform(x, y, w, h, vb, node.attribute("preserveAspectRatio"));
                    (
                        mul(cur_m, vt),
                        vb.map_or(w, |v| v[2]),
                        vb.map_or(h, |v| v[3]),
                    )
                };
                for child in node.children() {
                    self.walk(child, next_m, nw, nh, &vis, depth + 1, false)?;
                }
            }
            "g" | "a" | "switch" => {
                for child in node.children() {
                    self.walk(child, cur_m, vw, vh, &vis, depth + 1, false)?;
                }
            }
            "use" => {
                let href = node
                    .attribute("href")
                    .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
                    .unwrap_or("");
                if let Some(id) = href.strip_prefix('#')
                    && let Some(&target) = self.ids.get(id)
                {
                    let x = parse_len_px(node.attribute("x"), vw, 0.0);
                    let y = parse_len_px(node.attribute("y"), vh, 0.0);
                    let ttag = target.tag_name().name();
                    if ttag == "symbol" || ttag == "svg" {
                        let tx = if ttag == "svg" {
                            x + parse_len_px(target.attribute("x"), vw, 0.0)
                        } else {
                            x
                        };
                        let ty = if ttag == "svg" {
                            y + parse_len_px(target.attribute("y"), vh, 0.0)
                        } else {
                            y
                        };
                        let w = parse_len_px(
                            node.attribute("width")
                                .or_else(|| target.attribute("width")),
                            vw,
                            vw,
                        );
                        let h = parse_len_px(
                            node.attribute("height")
                                .or_else(|| target.attribute("height")),
                            vh,
                            vh,
                        );
                        let vb = parse_viewbox(target);
                        let vt = viewport_transform(
                            tx,
                            ty,
                            w,
                            h,
                            vb,
                            target.attribute("preserveAspectRatio"),
                        );
                        let next_m = mul(cur_m, vt);
                        let nw = vb.map_or(w, |v| v[2]);
                        let nh = vb.map_or(h, |v| v[3]);
                        for child in target.children() {
                            self.walk(child, next_m, nw, nh, &vis, depth + 1, false)?;
                        }
                    } else {
                        let next_m = mul(cur_m, [1.0, 0.0, 0.0, 1.0, x, y]);
                        self.walk(target, next_m, vw, vh, &vis, depth + 1, false)?;
                    }
                }
            }
            "rect" if !hidden => {
                let x = parse_len_px(node.attribute("x"), vw, 0.0);
                let y = parse_len_px(node.attribute("y"), vh, 0.0);
                let w = parse_len_px(node.attribute("width"), vw, 0.0);
                let h = parse_len_px(node.attribute("height"), vh, 0.0);
                if w > 0.0 && h > 0.0 {
                    let rx_attr = node.attribute("rx");
                    let ry_attr = node.attribute("ry");
                    let mut rx = parse_len_px(rx_attr, vw, 0.0).max(0.0);
                    let mut ry = parse_len_px(ry_attr, vh, 0.0).max(0.0);
                    if rx_attr.is_some() && ry_attr.is_none() {
                        ry = rx;
                    } else if ry_attr.is_some() && rx_attr.is_none() {
                        rx = ry;
                    }
                    rx = rx.min(w * 0.5);
                    ry = ry.min(h * 0.5);
                    let d = if rx > 1e-9 && ry > 1e-9 {
                        format!(
                            "M {x0} {y} H {x1} A {rx} {ry} 0 0 1 {xr} {y0} V {y1} A {rx} {ry} 0 0 1 {x1} {yb} H {x0} A {rx} {ry} 0 0 1 {x} {y1} V {y0} A {rx} {ry} 0 0 1 {x0} {y} Z",
                            x0 = x + rx,
                            x1 = x + w - rx,
                            xr = x + w,
                            y0 = y + ry,
                            y1 = y + h - ry,
                            yb = y + h
                        )
                    } else {
                        format!("M {x} {y} H {x1} V {y1} H {x} Z", x1 = x + w, y1 = y + h)
                    };
                    let subs = parse_svg_path_subpaths(
                        &d,
                        cur_m,
                        self.world,
                        self.local_tol_px(cur_m),
                        self.opts.preserve_arcs,
                    );
                    self.emit_subpaths(subs)?;
                }
            }
            "circle" if !hidden => {
                let cx = parse_len_px(node.attribute("cx"), vw, 0.0);
                let cy = parse_len_px(node.attribute("cy"), vh, 0.0);
                let r = parse_len_px(
                    node.attribute("r"),
                    (vw * vw + vh * vh).sqrt() / std::f64::consts::SQRT_2,
                    0.0,
                );
                if r > 0.0 {
                    let mut sb = SubpathBuilder::new(
                        self.world,
                        self.local_tol_px(cur_m),
                        self.opts.preserve_arcs,
                    );
                    let c = apply(cur_m, Point::new(cx, cy));
                    let u = apply_lin(cur_m, Point::new(r, 0.0));
                    let v = apply_lin(cur_m, Point::new(0.0, r));
                    let p0 = Point::new(c.x + u.x, c.y + u.y);
                    let pm = Point::new(c.x - u.x, c.y - u.y);
                    sb.arc_ellipse(p0, pm, c, u, v, 0.0, PI);
                    sb.arc_ellipse(pm, p0, c, u, v, PI, PI);
                    self.emit_subpaths(vec![(sb.segs, true)])?;
                }
            }
            "ellipse" if !hidden => {
                let cx = parse_len_px(node.attribute("cx"), vw, 0.0);
                let cy = parse_len_px(node.attribute("cy"), vh, 0.0);
                let rx = parse_len_px(node.attribute("rx"), vw, 0.0);
                let ry = parse_len_px(node.attribute("ry"), vh, 0.0);
                if rx > 0.0 && ry > 0.0 {
                    let mut sb = SubpathBuilder::new(
                        self.world,
                        self.local_tol_px(cur_m),
                        self.opts.preserve_arcs,
                    );
                    let c = apply(cur_m, Point::new(cx, cy));
                    let u = apply_lin(cur_m, Point::new(rx, 0.0));
                    let v = apply_lin(cur_m, Point::new(0.0, ry));
                    let p0 = Point::new(c.x + u.x, c.y + u.y);
                    let pm = Point::new(c.x - u.x, c.y - u.y);
                    sb.arc_ellipse(p0, pm, c, u, v, 0.0, PI);
                    sb.arc_ellipse(pm, p0, c, u, v, PI, PI);
                    self.emit_subpaths(vec![(sb.segs, true)])?;
                }
            }
            "line" if !hidden => {
                let x1 = parse_len_px(node.attribute("x1"), vw, 0.0);
                let y1 = parse_len_px(node.attribute("y1"), vh, 0.0);
                let x2 = parse_len_px(node.attribute("x2"), vw, 0.0);
                let y2 = parse_len_px(node.attribute("y2"), vh, 0.0);
                let mut sb = SubpathBuilder::new(self.world, self.tol_px, self.opts.preserve_arcs);
                sb.line(
                    apply(cur_m, Point::new(x1, y1)),
                    apply(cur_m, Point::new(x2, y2)),
                );
                if !sb.segs.is_empty() {
                    self.emit_subpaths(vec![(sb.segs, false)])?;
                }
            }
            "polyline" | "polygon" if !hidden => {
                let nums = parse_numbers(node.attribute("points").unwrap_or(""));
                if nums.len() >= 4 {
                    let mut sb =
                        SubpathBuilder::new(self.world, self.tol_px, self.opts.preserve_arcs);
                    let pts: Vec<Point> = nums
                        .chunks_exact(2)
                        .map(|c| apply(cur_m, Point::new(c[0], c[1])))
                        .collect();
                    sb.polyline(&pts);
                    let closed = tag == "polygon";
                    if closed && pts.len() >= 2 {
                        sb.line(*pts.last().unwrap(), pts[0]);
                    }
                    if !sb.segs.is_empty() {
                        self.emit_subpaths(vec![(sb.segs, closed)])?;
                    }
                }
            }
            "path" if !hidden => {
                if let Some(d) = node.attribute("d") {
                    let subs = parse_svg_path_subpaths(
                        d,
                        cur_m,
                        self.world,
                        self.local_tol_px(cur_m),
                        self.opts.preserve_arcs,
                    );
                    self.emit_subpaths(subs)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Fallback import through pure-Rust `usvg` + `kurbo` when `preserve_arcs == false`.
fn import_via_usvg(bytes: &[u8], opts: &SvgImportOptions) -> Result<Document, SvgError> {
    let tree = usvg::Tree::from_data(
        bytes,
        &usvg::Options::default(),
        &usvg::Resolvers::default(),
    )
    .map_err(|e| SvgError::Parse(e.to_string()))?;
    let h_mm = tree.size().height() as f64 * PX_MM;
    let mut contours = Vec::new();
    let mut loose = Vec::new();
    let mut budget = EntityBudget::new(opts.limits.max_entities);

    fn visit_group(
        group: &usvg::Group,
        h_mm: f64,
        tol: f64,
        budget: &mut EntityBudget,
        opts: &SvgImportOptions,
        contours: &mut Vec<Contour>,
        loose: &mut Vec<Segment>,
    ) -> Result<(), SvgError> {
        for node in group.children() {
            budget.add(1)?;
            match node {
                usvg::Node::Group(g) => visit_group(g, h_mm, tol, budget, opts, contours, loose)?,
                usvg::Node::Path(p) => {
                    if opts.ignore_hidden && !p.is_visible() {
                        continue;
                    }
                    let ts = p.abs_transform();
                    let mut bp = BezPath::new();
                    for seg in p.data().segments() {
                        let map = |pt: usvg::tiny_skia_path::Point| {
                            let mut q = pt;
                            ts.map_point(&mut q);
                            kurbo::Point::new(q.x as f64 * PX_MM, h_mm - q.y as f64 * PX_MM)
                        };
                        match seg {
                            usvg::tiny_skia_path::PathSegment::MoveTo(a) => bp.move_to(map(a)),
                            usvg::tiny_skia_path::PathSegment::LineTo(a) => bp.line_to(map(a)),
                            usvg::tiny_skia_path::PathSegment::QuadTo(a, b) => {
                                bp.quad_to(map(a), map(b))
                            }
                            usvg::tiny_skia_path::PathSegment::CubicTo(a, b, c) => {
                                bp.curve_to(map(a), map(b), map(c))
                            }
                            usvg::tiny_skia_path::PathSegment::Close => bp.close_path(),
                        }
                    }
                    let mut cur: Vec<Segment> = Vec::new();
                    let mut start = Point::origin();
                    let mut prev = Point::origin();
                    let t = tol.max(1e-4);
                    kurbo::flatten(bp.path_elements(t), t, |el| match el {
                        PathEl::MoveTo(pt) => {
                            if !cur.is_empty() {
                                loose.extend(std::mem::take(&mut cur));
                            }
                            start = Point::new(pt.x, pt.y);
                            prev = start;
                        }
                        PathEl::LineTo(pt) => {
                            let q = Point::new(pt.x, pt.y);
                            if prev.dist_to(q) > 1e-9 {
                                cur.push(Segment::Line(Line::new(prev, q)));
                            }
                            prev = q;
                        }
                        PathEl::ClosePath => {
                            if prev.dist_to(start) > 1e-9 {
                                cur.push(Segment::Line(Line::new(prev, start)));
                            }
                            if !cur.is_empty() {
                                contours.push(Contour::new(std::mem::take(&mut cur), true));
                            }
                            prev = start;
                        }
                        _ => {}
                    });
                    if !cur.is_empty() {
                        loose.extend(cur);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    visit_group(
        tree.root(),
        h_mm,
        opts.tol,
        &mut budget,
        opts,
        &mut contours,
        &mut loose,
    )?;
    contours.extend(join_segments(&loose, DEFAULT_JOIN_TOL));
    let mut doc = Document::default();
    for (i, c) in contours.into_iter().enumerate() {
        doc.parts
            .push(Part::new(format!("svg#{i}"), vec![c], Craft::default()));
    }
    Ok(doc)
}

/// Import SVG bytes into a [`Document`], preserving `<circle>` and `<path A>` circular arcs.
pub fn import_svg_bytes(bytes: &[u8], opts: &SvgImportOptions) -> Result<Document, SvgError> {
    opts.limits.check_bytes(bytes.len())?;
    if !opts.preserve_arcs {
        return import_via_usvg(bytes, opts);
    }

    let text = std::str::from_utf8(bytes).map_err(|e| SvgError::Parse(e.to_string()))?;
    let xml = XmlDoc::parse(text).map_err(|e| SvgError::Parse(e.to_string()))?;
    let root = xml.root_element();
    if root.tag_name().name() != "svg" {
        return Err(SvgError::Parse("root element is not <svg>".to_string()));
    }

    let vb = parse_viewbox(root);
    let root_w_px = parse_len_px(root.attribute("width"), 1000.0, vb.map_or(1000.0, |v| v[2]));
    let root_h_px = parse_len_px(
        root.attribute("height"),
        1000.0,
        vb.map_or(1000.0, |v| v[3]),
    );
    let h_mm = if root.attribute("height").is_none() && vb.is_none() {
        0.0
    } else if let Some(hm) = parse_len_mm(root.attribute("height")) {
        hm
    } else {
        root_h_px * PX_MM
    };
    let world: Affine = [PX_MM, 0.0, 0.0, -PX_MM, 0.0, h_mm];

    let mut ids = IndexMap::new();
    for node in xml.descendants() {
        if node.is_element()
            && let Some(id) = node.attribute("id")
        {
            ids.insert(id, node);
        }
    }
    let rules = parse_stylesheets(&xml);
    let mut walker = SvgWalker {
        ids,
        rules,
        world,
        tol_px: opts.tol.max(1e-6) / PX_MM,
        opts,
        budget: EntityBudget::new(opts.limits.max_entities),
        contours: Vec::new(),
        loose: Vec::new(),
    };
    walker.walk(root, IDENT, root_w_px, root_h_px, "visible", 0, true)?;
    walker
        .contours
        .extend(join_segments(&walker.loose, DEFAULT_JOIN_TOL));

    let mut doc = Document::default();
    for (i, c) in walker.contours.into_iter().enumerate() {
        doc.parts
            .push(Part::new(format!("svg#{i}"), vec![c], Craft::default()));
    }
    Ok(doc)
}

/// Import an SVG file from disk.
pub fn import_svg(path: &Path, opts: &SvgImportOptions) -> Result<Document, SvgError> {
    let bytes = std::fs::read(path).map_err(|e| SvgError::Io(e.to_string()))?;
    opts.limits.check_bytes(bytes.len())?;
    import_svg_bytes(&bytes, opts)
}
