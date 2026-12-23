//! Drawing import check & repair analyzer (open contours, duplicates, overlaps,
//! zero-length, tiny segments/objects, self-intersections, unconverted text).

use rslaser_geom::contour_bbox;
use rslaser_model::{Contour, Document, Line, Point, Segment};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    OpenContour,
    Duplicate,
    Overlap,
    ZeroLength,
    TinySegment,
    TinyObject,
    SelfIntersection,
    Text,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RepairOptions {
    pub join_tol_mm: f64,
    pub close_gap_mm: f64,
    pub dup_gate_mm: f64,
    pub tiny_segment_mm: f64,
    pub tiny_object_mm: f64,
    pub fix_open: bool,
    pub fix_duplicates: bool,
    pub fix_overlaps: bool,
    pub fix_zero_length: bool,
    pub fix_tiny_segments: bool,
    pub fix_tiny_objects: bool,
}

impl Default for RepairOptions {
    fn default() -> Self {
        Self {
            join_tol_mm: 0.1,
            close_gap_mm: 0.5,
            dup_gate_mm: 0.1,
            tiny_segment_mm: 0.01,
            tiny_object_mm: 0.1,
            fix_open: true,
            fix_duplicates: true,
            fix_overlaps: true,
            fix_zero_length: true,
            fix_tiny_segments: true,
            fix_tiny_objects: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub kind: FindingKind,
    pub part_index: usize,
    pub contour_index: usize,
    pub gap_mm: Option<f64>,
    pub message: String,
    pub auto_fixable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RepairReport {
    pub findings: Vec<Finding>,
    pub fixed_count: usize,
    pub closing_lines: Vec<Line>,
}

fn contour_matches_approx(a: &Contour, b: &Contour, tol: f64) -> bool {
    if a.closed != b.closed || a.segments.len() != b.segments.len() {
        return false;
    }
    let ba = contour_bbox(a);
    let bb = contour_bbox(b);
    if (ba.min_x() - bb.min_x()).abs() > tol
        || (ba.min_y() - bb.min_y()).abs() > tol
        || (ba.max_x() - bb.max_x()).abs() > tol
        || (ba.max_y() - bb.max_y()).abs() > tol
    {
        return false;
    }
    if (a.length() - b.length()).abs() > tol * 2.0 {
        return false;
    }
    let pts_a = a.points(0.25);
    let pts_b = b.points(0.25);
    if pts_a.is_empty() || pts_b.is_empty() {
        return false;
    }
    // Check forward & reverse point proximity.
    let fwd = pts_a
        .iter()
        .all(|pa| pts_b.iter().any(|pb| pa.dist_to(*pb) <= tol));
    if !fwd {
        return false;
    }
    pts_b
        .iter()
        .all(|pb| pts_a.iter().any(|pa| pa.dist_to(*pb) <= tol))
}

fn segs_overlap_collinear(a: &Line, b: &Line, tol: f64) -> bool {
    let dax = a.end.x - a.start.x;
    let day = a.end.y - a.start.y;
    let la = (dax * dax + day * day).sqrt();
    let lb = b.start.dist_to(b.end);
    if la <= 1e-9 || lb <= 1e-9 {
        return false;
    }
    let ux = dax / la;
    let uy = day / la;
    let perp = |p: Point| ((p.x - a.start.x) * uy - (p.y - a.start.y) * ux).abs();
    if perp(b.start) > tol || perp(b.end) > tol {
        return false;
    }
    let proj = |p: Point| (p.x - a.start.x) * ux + (p.y - a.start.y) * uy;
    let b0 = proj(b.start).min(proj(b.end));
    let b1 = proj(b.start).max(proj(b.end));
    let ov = b1.min(la) - b0.max(0.0);
    ov > tol
}

fn contours_overlap(a: &Contour, b: &Contour, tol: f64) -> bool {
    if a.closed || b.closed {
        return false;
    }
    for sa in &a.segments {
        if let Segment::Line(la) = sa {
            for sb in &b.segments {
                if let Segment::Line(lb) = sb
                    && segs_overlap_collinear(la, lb, tol)
                {
                    return true;
                }
            }
        }
    }
    false
}

fn proper_seg_intersect(a: Line, b: Line) -> bool {
    let cross =
        |o: Point, p: Point, q: Point| (p.x - o.x) * (q.y - o.y) - (p.y - o.y) * (q.x - o.x);
    let d1 = cross(a.start, a.end, b.start);
    let d2 = cross(a.start, a.end, b.end);
    let d3 = cross(b.start, b.end, a.start);
    let d4 = cross(b.start, b.end, a.end);
    ((d1 > 1e-9 && d2 < -1e-9) || (d1 < -1e-9 && d2 > 1e-9))
        && ((d3 > 1e-9 && d4 < -1e-9) || (d3 < -1e-9 && d4 > 1e-9))
}

fn has_self_intersection(c: &Contour) -> bool {
    if !c.closed || c.segments.len() < 4 {
        return false;
    }
    let pts = c.points(0.25);
    if pts.len() < 4 {
        return false;
    }
    let mut segs = Vec::with_capacity(pts.len() - 1);
    for w in pts.windows(2) {
        if w[0].dist_to(w[1]) > 1e-9 {
            segs.push(Line::new(w[0], w[1]));
        }
    }
    let n = segs.len();
    for i in 0..n {
        for j in (i + 2)..n {
            if i == 0 && j == n - 1 {
                continue;
            }
            if proper_seg_intersect(segs[i], segs[j]) {
                return true;
            }
        }
    }
    false
}

pub fn analyze(doc: &Document, options: &RepairOptions) -> RepairReport {
    let mut findings = Vec::new();
    let mut items: Vec<(usize, usize, &Contour)> = Vec::new();

    for (pi, part) in doc.parts.iter().enumerate() {
        for (ci, c) in part.contours.iter().enumerate() {
            if c.segments.is_empty() {
                findings.push(Finding {
                    kind: FindingKind::ZeroLength,
                    part_index: pi,
                    contour_index: ci,
                    gap_mm: None,
                    message: "empty contour".to_string(),
                    auto_fixable: true,
                });
                continue;
            }
            let total_len = c.length();
            if total_len <= 1e-9 {
                findings.push(Finding {
                    kind: FindingKind::ZeroLength,
                    part_index: pi,
                    contour_index: ci,
                    gap_mm: Some(0.0),
                    message: "zero-length contour".to_string(),
                    auto_fixable: true,
                });
                continue;
            }

            let mut reported_zero = false;
            let mut reported_tiny = false;
            for seg in &c.segments {
                let len = seg.length();
                if len <= 1e-9 && !reported_zero {
                    reported_zero = true;
                    findings.push(Finding {
                        kind: FindingKind::ZeroLength,
                        part_index: pi,
                        contour_index: ci,
                        gap_mm: Some(len),
                        message: "zero-length segment".to_string(),
                        auto_fixable: true,
                    });
                } else if len > 1e-9 && len < options.tiny_segment_mm && !reported_tiny {
                    reported_tiny = true;
                    findings.push(Finding {
                        kind: FindingKind::TinySegment,
                        part_index: pi,
                        contour_index: ci,
                        gap_mm: Some(len),
                        message: format!("tiny segment ({len:.4} mm)"),
                        auto_fixable: true,
                    });
                }
            }

            let bb = contour_bbox(c);
            let max_dim = (bb.max_x() - bb.min_x()).max(bb.max_y() - bb.min_y());
            if max_dim < options.tiny_object_mm {
                findings.push(Finding {
                    kind: FindingKind::TinyObject,
                    part_index: pi,
                    contour_index: ci,
                    gap_mm: Some(max_dim),
                    message: format!("tiny contour ({max_dim:.4} mm)"),
                    auto_fixable: true,
                });
            }

            if !c.closed {
                let start = c.segments[0].start();
                let end = c.segments[c.segments.len() - 1].end();
                let gap = start.dist_to(end);
                findings.push(Finding {
                    kind: FindingKind::OpenContour,
                    part_index: pi,
                    contour_index: ci,
                    gap_mm: Some(gap),
                    message: format!("open contour with gap {gap:.3} mm"),
                    auto_fixable: gap <= options.close_gap_mm,
                });
            } else if has_self_intersection(c) {
                findings.push(Finding {
                    kind: FindingKind::SelfIntersection,
                    part_index: pi,
                    contour_index: ci,
                    gap_mm: None,
                    message: "closed contour intersects itself".to_string(),
                    auto_fixable: false,
                });
            }

            items.push((pi, ci, c));
        }
    }

    let mut dup_seen: BTreeSet<usize> = BTreeSet::new();
    for i in 0..items.len() {
        if dup_seen.contains(&i) {
            continue;
        }
        let (_, _, ci_ref) = items[i];
        for j in (i + 1)..items.len() {
            if dup_seen.contains(&j) {
                continue;
            }
            let (pj, cj, cj_ref) = items[j];
            if contour_matches_approx(ci_ref, cj_ref, options.dup_gate_mm) {
                dup_seen.insert(j);
                findings.push(Finding {
                    kind: FindingKind::Duplicate,
                    part_index: pj,
                    contour_index: cj,
                    gap_mm: None,
                    message: "duplicate contour".to_string(),
                    auto_fixable: true,
                });
            } else if contours_overlap(ci_ref, cj_ref, options.dup_gate_mm) {
                findings.push(Finding {
                    kind: FindingKind::Overlap,
                    part_index: pj,
                    contour_index: cj,
                    gap_mm: None,
                    message: "overlapping open contour".to_string(),
                    auto_fixable: true,
                });
            }
        }
    }

    if let Some(texts) = doc.extra.get("texts").and_then(|v| v.as_array()) {
        for (idx, t) in texts.iter().enumerate() {
            if let Some(s) = t.get("text").and_then(|v| v.as_str())
                && !s.trim().is_empty()
            {
                findings.push(Finding {
                    kind: FindingKind::Text,
                    part_index: usize::MAX,
                    contour_index: idx,
                    gap_mm: None,
                    message: format!("unconverted text: '{s}'"),
                    auto_fixable: false,
                });
            }
        }
    }

    RepairReport {
        findings,
        fixed_count: 0,
        closing_lines: Vec::new(),
    }
}

pub fn preview(doc: &Document, options: &RepairOptions) -> RepairReport {
    let mut copy = doc.clone();
    repair(&mut copy, options)
}

pub fn repair(doc: &mut Document, options: &RepairOptions) -> RepairReport {
    let mut report = analyze(doc, options);
    let mut fixed_count = 0usize;
    let mut closing_lines = Vec::new();

    // 1. Remove zero-length and tiny segments in place.
    for part in &mut doc.parts {
        for c in &mut part.contours {
            if options.fix_zero_length {
                let before = c.segments.len();
                c.segments.retain(|s| s.length() > 1e-9);
                fixed_count += before.saturating_sub(c.segments.len());
            }
            if options.fix_tiny_segments && c.segments.len() > 1 {
                let before = c.segments.len();
                c.segments.retain(|s| s.length() >= options.tiny_segment_mm);
                fixed_count += before.saturating_sub(c.segments.len());
            }
        }
        if options.fix_zero_length {
            let before = part.contours.len();
            part.contours.retain(|c| !c.segments.is_empty());
            fixed_count += before.saturating_sub(part.contours.len());
        }
        if options.fix_tiny_objects {
            let before = part.contours.len();
            part.contours.retain(|c| {
                let bb = contour_bbox(c);
                (bb.max_x() - bb.min_x()).max(bb.max_y() - bb.min_y()) >= options.tiny_object_mm
            });
            fixed_count += before.saturating_sub(part.contours.len());
        }
    }

    // 2. Remove duplicates (and overlapping open duplicates when fix_overlaps is enabled).
    if options.fix_duplicates || options.fix_overlaps {
        let mut kept: Vec<Contour> = Vec::new();
        for part in &mut doc.parts {
            let mut next_contours = Vec::with_capacity(part.contours.len());
            for c in part.contours.drain(..) {
                let is_dup = options.fix_duplicates
                    && kept
                        .iter()
                        .any(|k| contour_matches_approx(k, &c, options.dup_gate_mm));
                let is_ov = !is_dup
                    && options.fix_overlaps
                    && kept
                        .iter()
                        .any(|k| contours_overlap(k, &c, options.dup_gate_mm));
                if is_dup || is_ov {
                    fixed_count += 1;
                } else {
                    kept.push(c.clone());
                    next_contours.push(c);
                }
            }
            part.contours = next_contours;
        }
    }

    // 3. Close open contours whose gap is within close_gap_mm.
    if options.fix_open {
        for part in &mut doc.parts {
            for c in &mut part.contours {
                if !c.closed && !c.segments.is_empty() {
                    let start = c.segments[0].start();
                    let end = c.segments[c.segments.len() - 1].end();
                    let gap = start.dist_to(end);
                    if gap <= options.close_gap_mm {
                        if gap > 1e-9 {
                            let closing = Line::new(end, start);
                            closing_lines.push(closing);
                            c.segments.push(Segment::Line(closing));
                        }
                        c.closed = true;
                        fixed_count += 1;
                    }
                }
            }
        }
    }

    report.fixed_count = fixed_count;
    report.closing_lines = closing_lines;
    report
}
