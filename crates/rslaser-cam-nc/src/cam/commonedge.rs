//! Common-edge (co-edge) merging to eliminate double cuts on shared boundaries.

use indexmap::IndexMap;
use rslaser_geom::{contour_bbox, sub_path};
use rslaser_model::{Arc, BBox, Contour, Craft, Document, Line, Part, Point, Segment};
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

const PARALLEL: f64 = 0.1;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CommonEdgeParams {
    pub tol: f64,
    pub min_shared_len: f64,
}

impl Default for CommonEdgeParams {
    fn default() -> Self {
        Self {
            tol: 0.05,
            min_shared_len: 1.0,
        }
    }
}

struct SharedEdge {
    i: usize,
    j: usize,
    on_i: (f64, f64),
    on_j: (f64, f64),
}

fn bbox_overlap(a: BBox, b: BBox, tol: f64) -> bool {
    a.min.x <= b.max.x + tol
        && a.min.y <= b.max.y + tol
        && b.min.x - tol <= a.max.x
        && b.min.y - tol <= a.max.y
}

fn proj(p: Point, a: Point, d: Point) -> (f64, f64) {
    let vx = p.x - a.x;
    let vy = p.y - a.y;
    (vx * d.x + vy * d.y, (vx * d.y - vy * d.x).abs())
}

fn line_overlap(s: &Line, t: &Line, tol: f64, min_len: f64) -> Option<((f64, f64), (f64, f64))> {
    let l1 = s.length();
    let l2 = t.length();
    if l1 < 1e-9 || l2 < 1e-9 {
        return None;
    }
    let d1 = Point::new((s.end.x - s.start.x) / l1, (s.end.y - s.start.y) / l1);
    let d2 = Point::new((t.end.x - t.start.x) / l2, (t.end.y - t.start.y) / l2);
    if (d1.x * d2.y - d1.y * d2.x).abs() * l2 > PARALLEL {
        return None;
    }
    let (u_a, e_a) = proj(t.start, s.start, d1);
    let (u_b, e_b) = proj(t.end, s.start, d1);
    if e_a > tol || e_b > tol {
        return None;
    }
    let lo = 0.0_f64.max(u_a.min(u_b));
    let hi = l1.min(u_a.max(u_b));
    if hi - lo < min_len {
        return None;
    }
    let p_lo = Point::new(s.start.x + d1.x * lo, s.start.y + d1.y * lo);
    let p_hi = Point::new(s.start.x + d1.x * hi, s.start.y + d1.y * hi);
    let (v_lo, _) = proj(p_lo, t.start, d2);
    let (v_hi, _) = proj(p_hi, t.start, d2);
    let v0 = 0.0_f64.max(v_lo.min(v_hi));
    let v1 = l2.min(v_lo.max(v_hi));
    if v1 - v0 < min_len {
        return None;
    }
    Some(((lo, hi), (v0, v1)))
}

fn arc_overlap(s: &Arc, t: &Arc, tol: f64, min_len: f64) -> Option<((f64, f64), (f64, f64))> {
    if s.center.dist_to(t.center) > tol || (s.radius() - t.radius()).abs() > tol {
        return None;
    }
    let r = s.radius();
    let a0 = s.start_angle();
    let sw = s.sweep();
    let b0 = t.start_angle();
    let tw = t.sweep();
    let sg = if sw > 0.0 { 1.0 } else { -1.0 };
    let tb0 = ((b0 - a0) * sg).rem_euclid(2.0 * PI);
    let (mut lo, mut hi) = if tw.abs() < 2.0 * PI - 1e-9 {
        let end = tb0 + tw * sg;
        if tb0 <= end { (tb0, end) } else { (end, tb0) }
    } else {
        (0.0, 2.0 * PI)
    };
    if lo < 0.0 {
        lo += 2.0 * PI;
        hi += 2.0 * PI;
    }
    let olo = lo.max(0.0);
    let ohi = hi.min(sw.abs());
    if (ohi - olo) * r < min_len {
        return None;
    }
    let pl = s.point_at(olo / sw.abs());
    let ph = s.point_at(ohi / sw.abs());
    let l2 = t.length();
    let sg_t = if tw > 0.0 { 1.0 } else { -1.0 };
    let on_t = |p: Point| -> f64 {
        let ang = (p.y - t.center.y).atan2(p.x - t.center.x);
        (((ang - b0) * sg_t).rem_euclid(2.0 * PI) * r).min(l2)
    };
    let va = on_t(pl);
    let vb = on_t(ph);
    let (v0, v1) = if va <= vb { (va, vb) } else { (vb, va) };
    Some(((olo * r, ohi * r), (v0, v1)))
}

fn eligible(c: &Contour) -> bool {
    !c.segments
        .iter()
        .any(|s| matches!(s, Segment::Arc(a) if a.start.dist_to(a.end) < 1e-9))
}

fn merge_tagged(mut iv: Vec<(f64, f64, u8)>) -> Vec<(f64, f64, u8)> {
    iv.sort_by(|a, b| {
        a.0.total_cmp(&b.0)
            .then_with(|| a.1.total_cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    let mut out: Vec<(f64, f64, u8)> = Vec::new();
    for (a, b, tag) in iv {
        if let Some(last) = out.last_mut()
            && a <= last.1 + 1e-6
            && last.2 == tag
        {
            last.1 = last.1.max(b);
        } else {
            out.push((a, b, tag));
        }
    }
    out
}

fn union_iv(mut iv: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    iv.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let mut out: Vec<(f64, f64)> = Vec::new();
    for (a, b) in iv {
        if let Some(last) = out.last_mut()
            && a <= last.1 + 1e-6
        {
            last.1 = last.1.max(b);
        } else {
            out.push((a, b));
        }
    }
    out
}

fn unshared_pieces(c: &Contour, cut: &[(f64, f64)], min_len: f64) -> Vec<Contour> {
    let len = c.length();
    if cut.is_empty() {
        return vec![c.clone()];
    }
    let mut gaps = Vec::new();
    if c.closed {
        for (k, &(_, b)) in cut.iter().enumerate() {
            let mut na = cut[(k + 1) % cut.len()].0;
            if k + 1 == cut.len() {
                na += len;
            }
            gaps.push((b, na));
        }
    } else {
        let mut prev = 0.0;
        for &(a, b) in cut {
            gaps.push((prev, a));
            prev = b;
        }
        gaps.push((prev, len));
    }
    let mut out = Vec::new();
    for (a, b) in gaps {
        if b - a >= min_len {
            let end = if b <= len + 1e-9 || c.closed { b } else { len };
            let segs = sub_path(c, a, end);
            if !segs.is_empty() {
                let mut nc = Contour::new(segs, false);
                nc.layer = c.layer;
                nc.craft = c.craft.clone();
                nc.extra = c.extra.clone();
                out.push(nc);
            }
        }
    }
    out
}

pub fn merge_common_edges(doc: &mut Document, params: &CommonEdgeParams) -> usize {
    let mut flat: Vec<(usize, Contour)> = Vec::new();
    for (pi, p) in doc.parts.iter().enumerate() {
        for c in &p.contours {
            flat.push((pi, c.clone()));
        }
    }
    let boxes: Vec<BBox> = flat
        .iter()
        .map(|(_, c)| {
            if c.segments.is_empty() {
                BBox::empty()
            } else {
                contour_bbox(c)
            }
        })
        .collect();
    let starts: Vec<Vec<f64>> = flat
        .iter()
        .map(|(_, c)| {
            let mut acc = 0.0;
            let mut st = Vec::with_capacity(c.segments.len());
            for s in &c.segments {
                st.push(acc);
                acc += s.length();
            }
            st
        })
        .collect();

    let mut edges = Vec::new();
    for i in 0..flat.len() {
        let ci = &flat[i].1;
        if ci.segments.is_empty() || !eligible(ci) {
            continue;
        }
        for j in (i + 1)..flat.len() {
            let cj = &flat[j].1;
            if cj.segments.is_empty()
                || !eligible(cj)
                || !bbox_overlap(boxes[i], boxes[j], params.tol)
            {
                continue;
            }
            for (a, sa) in ci.segments.iter().enumerate() {
                for (b, sb) in cj.segments.iter().enumerate() {
                    let hit = match (sa, sb) {
                        (Segment::Line(la), Segment::Line(lb)) => {
                            line_overlap(la, lb, params.tol, params.min_shared_len)
                        }
                        (Segment::Arc(aa), Segment::Arc(ab)) => {
                            arc_overlap(aa, ab, params.tol, params.min_shared_len)
                        }
                        _ => None,
                    };
                    if let Some(((u0, u1), (v0, v1))) = hit {
                        edges.push(SharedEdge {
                            i,
                            j,
                            on_i: (starts[i][a] + u0, starts[i][a] + u1),
                            on_j: (starts[j][b] + v0, starts[j][b] + v1),
                        });
                    }
                }
            }
        }
    }

    if edges.is_empty() {
        return 0;
    }
    let merged_count = edges.len();

    let mut iv: IndexMap<usize, Vec<(f64, f64, u8)>> = IndexMap::new();
    for e in edges {
        iv.entry(e.i).or_default().push((e.on_i.0, e.on_i.1, 1));
        iv.entry(e.j).or_default().push((e.on_j.0, e.on_j.1, 2));
    }

    let mut touched = vec![false; doc.parts.len()];
    for &k in iv.keys() {
        touched[flat[k].0] = true;
    }

    let mut out_parts: Vec<Part> = doc
        .parts
        .iter()
        .enumerate()
        .filter(|&(pi, _)| !touched[pi])
        .map(|(_, p)| p.clone())
        .collect();
    let mut new_parts: Vec<Part> = Vec::new();
    let mut per_part: IndexMap<usize, Vec<Contour>> = IndexMap::new();

    for (k, (pi, c)) in flat.iter().enumerate() {
        if !touched[*pi] {
            continue;
        }
        let ints = merge_tagged(iv.get(&k).cloned().unwrap_or_default());
        let cut = union_iv(ints.iter().map(|&(a, b, _)| (a, b)).collect());
        let pcs = if cut.is_empty() {
            vec![c.clone()]
        } else {
            unshared_pieces(c, &cut, params.min_shared_len)
        };
        per_part.entry(*pi).or_default().extend(pcs);
        for (a, b, tag) in ints {
            if tag == 2 && b - a >= params.min_shared_len {
                let segs = sub_path(c, a, b);
                if !segs.is_empty() {
                    let src = &doc.parts[*pi];
                    let craft = Craft {
                        kerf_comp: -1,
                        ..src.craft.clone()
                    };
                    let mut np =
                        Part::new(src.name.clone(), vec![Contour::new(segs, false)], craft);
                    np.layer = src.layer;
                    np.extra = src.extra.clone();
                    new_parts.push(np);
                }
            }
        }
    }

    for (pi, cs) in per_part {
        let src = &doc.parts[pi];
        let craft = Craft {
            kerf_comp: -1,
            ..src.craft.clone()
        };
        for (idx, c) in cs.into_iter().enumerate() {
            let mut np = Part::new(src.name.clone(), vec![c], craft.clone());
            np.layer = src.layer;
            np.extra = src.extra.clone();
            if idx == 0 {
                np.raster = src.raster.clone();
            }
            new_parts.push(np);
        }
    }

    new_parts.sort_by(|a, b| {
        let ba = a.bbox().center();
        let bb = b.bbox().center();
        ba.y.total_cmp(&bb.y).then_with(|| ba.x.total_cmp(&bb.x))
    });
    out_parts.extend(new_parts);
    doc.parts = out_parts;
    doc.extra.shift_remove("order");
    merged_count
}
