//! Drawing import check & repair analyzer (open contours, micro-gap endpoint merging,
//! duplicates, overlaps, zero-length, tiny segments/objects, self-intersections, unconverted text).

use indexmap::IndexMap;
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
    pub merge_connected: bool,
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
            merge_connected: true,
            fix_duplicates: true,
            fix_overlaps: true,
            fix_zero_length: true,
            fix_tiny_segments: true,
            fix_tiny_objects: true,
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

fn trim_line_by_collinear_cover(lb: Line, cover: Line, tol: f64) -> Option<Vec<Line>> {
    let dax = cover.end.x - cover.start.x;
    let day = cover.end.y - cover.start.y;
    let cov_len = (dax * dax + day * day).sqrt();
    let lb_len = lb.start.dist_to(lb.end);
    if cov_len <= 1e-9 || lb_len <= 1e-9 {
        return None;
    }
    let ux = dax / cov_len;
    let uy = day / cov_len;
    let perp = |p: Point| ((p.x - cover.start.x) * uy - (p.y - cover.start.y) * ux).abs();
    if perp(lb.start) > tol || perp(lb.end) > tol {
        return None;
    }
    let proj = |p: Point| (p.x - cover.start.x) * ux + (p.y - cover.start.y) * uy;
    let s = proj(lb.start);
    let e = proj(lb.end);
    let b0 = s.min(e);
    let b1 = s.max(e);
    let ov0 = b0.max(0.0);
    let ov1 = b1.min(cov_len);
    if ov1 - ov0 <= tol {
        return None;
    }
    let pt_at = |t: f64| Point::new(cover.start.x + ux * t, cover.start.y + uy * t);
    let mut rem = Vec::new();
    if e >= s {
        if ov0 - b0 > tol {
            rem.push(Line::new(pt_at(b0), pt_at(ov0)));
        }
        if b1 - ov1 > tol {
            rem.push(Line::new(pt_at(ov1), pt_at(b1)));
        }
    } else {
        if b1 - ov1 > tol {
            rem.push(Line::new(pt_at(b1), pt_at(ov1)));
        }
        if ov0 - b0 > tol {
            rem.push(Line::new(pt_at(ov0), pt_at(b0)));
        }
    }
    Some(rem)
}

fn trim_contour_overlaps(c: &Contour, kept: &[Contour], tol: f64) -> Option<(Vec<Contour>, usize)> {
    if c.closed {
        return None;
    }
    let mut any_trimmed = false;
    let mut trimmed_events = 0usize;
    let mut out_contours = Vec::new();
    let mut current_chain: Vec<Segment> = Vec::new();

    for seg in &c.segments {
        match *seg {
            Segment::Line(lb) => {
                let mut pieces = vec![lb];
                let mut seg_trimmed = false;
                for k in kept {
                    if k.closed {
                        continue;
                    }
                    for ks in &k.segments {
                        if let Segment::Line(la) = *ks {
                            let mut next_pieces = Vec::with_capacity(pieces.len());
                            for p in pieces {
                                if let Some(rem) = trim_line_by_collinear_cover(p, la, tol) {
                                    seg_trimmed = true;
                                    trimmed_events += 1;
                                    next_pieces.extend(rem);
                                } else {
                                    next_pieces.push(p);
                                }
                            }
                            pieces = next_pieces;
                            if pieces.is_empty() {
                                break;
                            }
                        }
                    }
                    if pieces.is_empty() {
                        break;
                    }
                }
                if !seg_trimmed {
                    current_chain.push(Segment::Line(lb));
                } else {
                    any_trimmed = true;
                    if !current_chain.is_empty() {
                        let mut nc = Contour::new(std::mem::take(&mut current_chain), false);
                        nc.craft = c.craft.clone();
                        nc.layer = c.layer;
                        nc.extra = c.extra.clone();
                        out_contours.push(nc);
                    }
                    for p in pieces {
                        let mut nc = Contour::new(vec![Segment::Line(p)], false);
                        nc.craft = c.craft.clone();
                        nc.layer = c.layer;
                        nc.extra = c.extra.clone();
                        out_contours.push(nc);
                    }
                }
            }
            other => {
                current_chain.push(other);
            }
        }
    }

    if !any_trimmed {
        return None;
    }
    if !current_chain.is_empty() {
        let mut nc = Contour::new(current_chain, false);
        nc.craft = c.craft.clone();
        nc.layer = c.layer;
        nc.extra = c.extra.clone();
        out_contours.push(nc);
    }
    Some((out_contours, trimmed_events.max(1)))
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

fn snap_line_join(chain: &mut [Segment], incoming: &mut [Segment]) {
    let Some(last) = chain.last_mut() else {
        return;
    };
    let Some(first_in) = incoming.first_mut() else {
        return;
    };
    let gap = last.end().dist_to(first_in.start());
    if gap <= 1e-9 {
        return;
    }
    match (last, first_in) {
        (Segment::Line(l_prev), Segment::Line(l_next)) => {
            // Snap corner at midpoint for clean symmetric line-line joins without adding segments.
            let mid = Point::new(
                (l_prev.end.x + l_next.start.x) * 0.5,
                (l_prev.end.y + l_next.start.y) * 0.5,
            );
            l_prev.end = mid;
            l_next.start = mid;
        }
        (Segment::Line(l_prev), arc_next) => {
            l_prev.end = arc_next.start();
        }
        (arc_prev, Segment::Line(l_next)) => {
            l_next.start = arc_prev.end();
        }
        _ => {}
    }
}

fn snap_close_chain(chain: &mut Vec<Segment>) {
    if chain.is_empty() {
        return;
    }
    let start = chain[0].start();
    let end = chain[chain.len() - 1].end();
    if start.dist_to(end) <= 1e-9 {
        return;
    }
    let last_idx = chain.len() - 1;
    if last_idx == 0 {
        if let Segment::Arc(_) = chain[0] {
            return;
        }
    }
    if matches!(chain[0], Segment::Line(_)) && matches!(chain[last_idx], Segment::Line(_)) {
        let mid = Point::new((start.x + end.x) * 0.5, (start.y + end.y) * 0.5);
        if let Segment::Line(l0) = &mut chain[0] {
            l0.start = mid;
        }
        if let Segment::Line(ln) = &mut chain[last_idx] {
            ln.end = mid;
        }
    } else if let Segment::Line(ln) = &mut chain[last_idx] {
        ln.end = start;
    } else if let Segment::Line(l0) = &mut chain[0] {
        l0.start = end;
    } else {
        chain.push(Segment::Line(Line::new(end, start)));
    }
}

/// Join open contours whose endpoints lie within `tol` mm (reversing segments when needed),
/// closing loops whose ends meet within `tol` without adding extra micro-gap segments for lines.
/// Returns `(merged_contours, merge_or_close_count)`.
pub fn merge_connected(contours: Vec<Contour>, tol: f64) -> (Vec<Contour>, usize) {
    let mut closed_out = Vec::new();
    let mut open_pool: Vec<Contour> = Vec::new();
    for c in contours {
        if c.segments.is_empty() {
            continue;
        }
        if c.closed {
            closed_out.push(c);
        } else {
            open_pool.push(c);
        }
    }

    let mut used = vec![false; open_pool.len()];
    let mut actions = 0usize;
    let mut out = closed_out;

    for i in 0..open_pool.len() {
        if used[i] {
            continue;
        }
        used[i] = true;
        let base_craft = open_pool[i].craft.clone();
        let base_extra = open_pool[i].extra.clone();
        let mut chain = open_pool[i].segments.clone();
        let mut joined_any = false;

        // Extend forward from chain end.
        loop {
            let tail = chain[chain.len() - 1].end();
            let mut best: Option<(usize, bool, f64)> = None;
            for j in 0..open_pool.len() {
                if used[j] {
                    continue;
                }
                let segs = &open_pool[j].segments;
                let d_start = tail.dist_to(segs[0].start());
                if d_start <= tol && best.is_none_or(|(_, _, bd)| d_start < bd) {
                    best = Some((j, false, d_start));
                }
                let d_end = tail.dist_to(segs[segs.len() - 1].end());
                if d_end <= tol && best.is_none_or(|(_, _, bd)| d_end < bd) {
                    best = Some((j, true, d_end));
                }
            }
            let Some((j, rev, _)) = best else {
                break;
            };
            used[j] = true;
            let mut next_segs: Vec<Segment> = if rev {
                open_pool[j]
                    .segments
                    .iter()
                    .rev()
                    .map(Segment::reversed)
                    .collect()
            } else {
                open_pool[j].segments.clone()
            };
            snap_line_join(&mut chain, &mut next_segs);
            chain.extend(next_segs);
            joined_any = true;
            actions += 1;
        }

        // Extend backward from chain start.
        loop {
            let head = chain[0].start();
            let mut best: Option<(usize, bool, f64)> = None;
            for j in 0..open_pool.len() {
                if used[j] {
                    continue;
                }
                let segs = &open_pool[j].segments;
                let d_end = head.dist_to(segs[segs.len() - 1].end());
                if d_end <= tol && best.is_none_or(|(_, _, bd)| d_end < bd) {
                    best = Some((j, false, d_end));
                }
                let d_start = head.dist_to(segs[0].start());
                if d_start <= tol && best.is_none_or(|(_, _, bd)| d_start < bd) {
                    best = Some((j, true, d_start));
                }
            }
            let Some((j, rev, _)) = best else {
                break;
            };
            used[j] = true;
            let mut prev_segs: Vec<Segment> = if rev {
                open_pool[j]
                    .segments
                    .iter()
                    .rev()
                    .map(Segment::reversed)
                    .collect()
            } else {
                open_pool[j].segments.clone()
            };
            snap_line_join(&mut prev_segs, &mut chain);
            prev_segs.extend(chain);
            chain = prev_segs;
            joined_any = true;
            actions += 1;
        }

        let end_gap = chain[0].start().dist_to(chain[chain.len() - 1].end());
        let is_closed =
            if end_gap <= tol && (chain.len() >= 2 || matches!(chain[0], Segment::Arc(_))) {
                snap_close_chain(&mut chain);
                if joined_any || end_gap <= tol {
                    actions += 1;
                }
                true
            } else {
                false
            };

        let mut merged = Contour::new(chain, is_closed);
        merged.craft = base_craft;
        merged.extra = base_extra;
        out.push(merged);
    }

    (out, actions)
}

pub fn analyze(doc: &Document, options: &RepairOptions) -> RepairReport {
    let mut findings = Vec::new();
    let mut items: Vec<(usize, usize, &Contour)> = Vec::new();
    let mut open_ends: Vec<(usize, usize, Point)> = Vec::new();

    for (pi, part) in doc.parts.iter().enumerate() {
        for (ci, c) in part.contours.iter().enumerate() {
            if !c.closed && !c.segments.is_empty() {
                open_ends.push((pi, ci, c.segments[0].start()));
                open_ends.push((pi, ci, c.segments[c.segments.len() - 1].end()));
            }
        }
    }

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
                let near_other = open_ends
                    .iter()
                    .filter(|(opi, oci, _)| !(*opi == pi && *oci == ci))
                    .map(|(_, _, pt)| start.dist_to(*pt).min(end.dist_to(*pt)))
                    .reduce(f64::min)
                    .unwrap_or(f64::INFINITY);
                let auto_fixable = near_other <= options.join_tol_mm || gap <= options.close_gap_mm;
                findings.push(Finding {
                    kind: FindingKind::OpenContour,
                    part_index: pi,
                    contour_index: ci,
                    gap_mm: Some(if near_other < gap { near_other } else { gap }),
                    message: if near_other.is_finite() {
                        format!(
                            "open contour (gap {gap:.3} mm, nearest other end {near_other:.3} mm)"
                        )
                    } else {
                        format!("open contour with gap {gap:.3} mm")
                    },
                    auto_fixable,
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
                let removed = before.saturating_sub(c.segments.len());
                fixed_count += removed;
                if removed > 0 && c.closed {
                    let broken = if c.segments.is_empty() {
                        true
                    } else {
                        let n = c.segments.len();
                        (0..n).any(|i| {
                            c.segments[i].end().dist_to(c.segments[(i + 1) % n].start()) > 1e-6
                        })
                    };
                    if broken {
                        c.closed = false;
                    }
                }
            }
        }
        if options.fix_zero_length {
            let before = part.contours.len();
            part.contours.retain(|c| !c.segments.is_empty());
            fixed_count += before.saturating_sub(part.contours.len());
        }
    }

    // 2. Merge connected open contours per layer BEFORE tiny-object pruning so exploded
    //    DXF segments that assemble into valid parts are not discarded.
    if options.fix_open && options.merge_connected {
        let mut by_layer: IndexMap<i32, Vec<(usize, Contour)>> = IndexMap::new();
        for (pi, part) in doc.parts.iter_mut().enumerate() {
            let layer = part.layer.unwrap_or(part.craft.layer);
            let mut kept_closed = Vec::new();
            for c in part.contours.drain(..) {
                if c.closed {
                    kept_closed.push(c);
                } else if !c.segments.is_empty() {
                    by_layer.entry(layer).or_default().push((pi, c));
                }
            }
            part.contours = kept_closed;
        }

        for (_layer, entries) in by_layer {
            if entries.is_empty() {
                continue;
            }
            let owner_pi = entries[0].0;
            let raw_open: Vec<Contour> = entries.into_iter().map(|(_, c)| c).collect();
            let (merged, actions) = merge_connected(raw_open, options.join_tol_mm);
            fixed_count += actions;
            doc.parts[owner_pi].contours.extend(merged);
        }

        doc.parts
            .retain(|p| !p.contours.is_empty() || p.raster.is_some());
    }

    // 3. Remove tiny objects after merging connected segments.
    if options.fix_tiny_objects {
        for part in &mut doc.parts {
            let before = part.contours.len();
            part.contours.retain(|c| {
                if c.segments.is_empty() {
                    return false;
                }
                let bb = contour_bbox(c);
                (bb.max_x() - bb.min_x()).max(bb.max_y() - bb.min_y()) >= options.tiny_object_mm
            });
            fixed_count += before.saturating_sub(part.contours.len());
        }
        doc.parts
            .retain(|p| !p.contours.is_empty() || p.raster.is_some());
    }

    // 4. Remove duplicates and trim collinear overlaps (deleting only fully covered contours).
    if options.fix_duplicates || options.fix_overlaps {
        let mut kept: Vec<Contour> = Vec::new();
        for part in &mut doc.parts {
            let mut next_contours = Vec::with_capacity(part.contours.len());
            for c in part.contours.drain(..) {
                let is_dup = options.fix_duplicates
                    && kept
                        .iter()
                        .any(|k| contour_matches_approx(k, &c, options.dup_gate_mm));
                if is_dup {
                    fixed_count += 1;
                    continue;
                }
                if options.fix_overlaps
                    && let Some((trimmed, count)) =
                        trim_contour_overlaps(&c, &kept, options.dup_gate_mm)
                {
                    fixed_count += count;
                    for tc in trimmed {
                        kept.push(tc.clone());
                        next_contours.push(tc);
                    }
                    continue;
                }
                kept.push(c.clone());
                next_contours.push(c);
            }
            part.contours = next_contours;
        }
        doc.parts
            .retain(|p| !p.contours.is_empty() || p.raster.is_some());
    }

    // 5. Close remaining open contours whose own end-to-end gap is within close_gap_mm.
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

#[cfg(test)]
mod tests {
    use super::*;
    use rslaser_model::{Craft, Part};

    #[test]
    fn defaults_enable_fix_tiny_objects_and_merge_connected() {
        let opts = RepairOptions::default();
        assert!(opts.fix_tiny_objects);
        assert!(opts.merge_connected);
        assert!((opts.join_tol_mm - 0.1).abs() < 1e-9);
    }

    #[test]
    fn merge_connected_joins_four_dxf_lines_with_micro_gaps_into_one_closed_four_seg_contour() {
        // 100x60 box with 0.03 mm corner gaps spread across 4 separate Parts.
        let segs = [
            Line::new(Point::new(0.0, 0.0), Point::new(99.97, 0.0)),
            Line::new(Point::new(100.0, 0.0), Point::new(100.0, 59.97)),
            Line::new(Point::new(100.0, 60.0), Point::new(0.03, 60.0)),
            Line::new(Point::new(0.0, 60.0), Point::new(0.0, 0.03)),
        ];
        let mut doc = Document::new(
            segs.iter()
                .enumerate()
                .map(|(i, l)| {
                    Part::new(
                        format!("line_{i}"),
                        vec![Contour::new(vec![Segment::Line(*l)], false)],
                        Craft::default(),
                    )
                })
                .collect(),
            IndexMap::new(),
        );
        let rep = repair(&mut doc, &RepairOptions::default());
        assert!(rep.findings.len() >= 4);
        assert!(rep.fixed_count >= 4);
        assert_eq!(doc.parts.len(), 1);
        assert_eq!(doc.parts[0].contours.len(), 1);
        assert!(doc.parts[0].contours[0].closed);
        assert_eq!(doc.parts[0].contours[0].segments.len(), 4);
    }
}
