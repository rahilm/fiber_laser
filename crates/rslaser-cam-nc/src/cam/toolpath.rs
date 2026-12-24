//! Top-level CAM toolpath builder converting a [`Document`] into [`MotionItem`]s.

use crate::cam::kerf::compensate;
use crate::cam::leads::{contour_leads, side_flag};
use crate::cam::microjoint::{joint_intervals, split_by_intervals_range};
use crate::cam::ordering::{build_tree, order_nodes, toolpath_sort_with_flips};
use indexmap::IndexMap;
use rslaser_geom::{is_ccw, reverse_contour, rotate_start, seg_tangent};
use rslaser_model::{Contour, CoolPoint, Craft, Document, LayerParams, Point, Segment, py312_fsum};
use rslaser_toolpath::{
    CutArc, CutMove, Delay, Follow, LaserOn, LayerChange, LeadRole, Marker, MotionItem, Pierce,
    Rapid,
};
use serde::{Deserialize, Serialize};

/// One [`MotionItem`] paired with lead-role, source indices, kerf, and lead-error metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnnotatedMove {
    pub item: MotionItem,
    pub lead: LeadRole,
    pub part_index: Option<usize>,
    pub contour_index: Option<usize>,
    pub kerf_mm: f64,
    pub lead_error: bool,
}

/// Per-contour pierce, body-entry, lead-in vector, kerf, and cut-order annotation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnnotatedContourMark {
    pub part_index: usize,
    pub contour_index: usize,
    pub cut_order: usize,
    pub pierce: Point,
    pub body_start: Point,
    pub body_dir: [f64; 2],
    pub lead_in_length_mm: f64,
    pub lead_in_dir: Option<[f64; 2]>,
    pub kerf_mm: f64,
    pub lead_error: bool,
}

/// Annotated CAM toolpath containing tagged motion items and per-contour entry metadata.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct AnnotatedToolpath {
    pub moves: Vec<AnnotatedMove>,
    pub contour_marks: Vec<AnnotatedContourMark>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CamParams {
    pub sort_mode: i32,
    pub small_first: bool,
    pub start_mode: i32,
    pub start_percent: f64,
    pub return_to_origin: bool,
    pub leads_on_open: bool,
    pub enable_kerf: bool,
    pub enable_microjoints: bool,
}

impl Default for CamParams {
    fn default() -> Self {
        Self {
            sort_mode: 0,
            small_first: false,
            start_mode: 0,
            start_percent: 0.0,
            return_to_origin: false,
            leads_on_open: false,
            enable_kerf: true,
            enable_microjoints: true,
        }
    }
}

fn choose_start_dist(c: &Contour, mode: i32, lead_len: f64, percent: f64) -> f64 {
    if !c.closed || c.segments.is_empty() || mode == 3 {
        return 0.0;
    }
    let total = c.length();
    if total <= 0.0 {
        return 0.0;
    }
    if mode == 2 {
        return (percent * 0.01).rem_euclid(1.0) * total;
    }
    if mode == 1 {
        let mut acc = 0.0;
        let n = c.segments.len();
        for i in 0..n {
            let s0 = &c.segments[(i + n - 1) % n];
            let s1 = &c.segments[i];
            let t0 = seg_tangent(s0, 1.0);
            let t1 = seg_tangent(s1, 0.0);
            if (t0.x * t1.y - t0.y * t1.x).abs() > 0.01745 || (t0.x * t1.x + t0.y * t1.y) < 0.0 {
                return acc;
            }
            acc += s1.length();
        }
        return 0.0;
    }
    // mode 0: long side first
    if lead_len < 0.1 {
        return 0.0;
    }
    let mut acc = 0.0;
    let mut best_dist = 0.0;
    let mut best_len = -1.0_f64;
    for s in &c.segments {
        let len = s.length();
        if s.is_line() && len > 2.0 * lead_len {
            return acc + 0.5 * len;
        }
        if len > best_len {
            best_len = len;
            best_dist = acc + 0.5 * len;
        }
        acc += len;
    }
    best_dist
}

fn nearest_dist(c: &Contour, p: Point) -> f64 {
    let mut best = 0.0;
    let mut bd = f64::INFINITY;
    let mut acc = 0.0;
    for s in &c.segments {
        let len = s.length();
        match s {
            Segment::Line(l) => {
                let dx = l.end.x - l.start.x;
                let dy = l.end.y - l.start.y;
                if len > 0.0 {
                    let t = (((p.x - l.start.x) * dx + (p.y - l.start.y) * dy) / (len * len))
                        .clamp(0.0, 1.0);
                    let q = Point::new(l.start.x + dx * t, l.start.y + dy * t);
                    let d = p.dist_to(q);
                    if d < bd {
                        bd = d;
                        best = acc + t * len;
                    }
                }
            }
            Segment::Arc(a) => {
                let n = ((len / 0.05).ceil() as usize).clamp(4, 360);
                for k in 0..=n {
                    let u = (k as f64) / (n as f64);
                    let d = p.dist_to(a.point_at(u));
                    if d < bd {
                        bd = d;
                        best = acc + u * len;
                    }
                }
            }
        }
        acc += len;
    }
    best
}

fn move_item(seg: &Segment, laser: bool, feed: f64, layer: i32) -> MotionItem {
    match seg {
        Segment::Line(l) => MotionItem::CutMove(CutMove::new(l.start, l.end, feed, layer, laser)),
        Segment::Arc(a) => MotionItem::CutArc(CutArc {
            start: a.start,
            end: a.end,
            center: a.center,
            ccw: a.ccw,
            feed,
            layer,
            laser,
        }),
    }
}

fn split_at_dists(
    pieces: &[(Segment, bool, LeadRole)],
    dists: &[f64],
) -> Vec<Vec<(Segment, bool, LeadRole)>> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    let mut acc = 0.0;
    let mut di = 0usize;
    for &(s, on, role) in pieces {
        let len = s.length();
        let mut u0 = 0.0;
        while di < dists.len() && dists[di] < acc + len - 1e-9 {
            let u = if len > 0.0 {
                (dists[di] - acc) / len
            } else {
                0.0
            };
            if u > u0 + 1e-9 {
                cur.push((rslaser_geom::sub_seg(&s, u0, u), on, role));
                u0 = u;
            }
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            di += 1;
        }
        if u0 == 0.0 {
            cur.push((s, on, role));
        } else {
            cur.push((rslaser_geom::sub_seg(&s, u0, 1.0), on, role));
        }
        acc += len;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn unit_dir(v: Point) -> Option<[f64; 2]> {
    let len = v.x.hypot(v.y);
    if len > 1e-12 && len.is_finite() {
        Some([v.x / len, v.y / len])
    } else {
        None
    }
}

struct PreparedContour {
    pieces: Vec<(Segment, bool, LeadRole)>,
    cool_at: Vec<f64>,
    entry: Point,
    exit: Point,
    body_start: Point,
    body_dir: [f64; 2],
    lead_in_length_mm: f64,
    lead_in_dir: Option<[f64; 2]>,
    kerf_mm: f64,
    lead_error: bool,
    feed: f64,
    layer: i32,
    pierce_time: f64,
}

fn prepare_contour_item(
    c: &Contour,
    depth: usize,
    craft: &Craft,
    doc: &Document,
    params: &CamParams,
) -> Option<PreparedContour> {
    let l0 = c.length();
    if c.segments.is_empty() || l0 < 1e-6 {
        return None;
    }
    let lp = doc
        .layers
        .get(&craft.layer)
        .cloned()
        .unwrap_or_else(|| LayerParams::new(craft.layer));
    let feed = if lp.speed > 0.0 { lp.speed } else { 100.0 };

    let t = if !c.closed {
        0.0
    } else if let Some(sp) = craft.start_param {
        sp
    } else {
        let d = choose_start_dist(
            c,
            params.start_mode,
            craft.lead_in.length,
            params.start_percent,
        );
        d.rem_euclid(l0) / l0
    };
    let start_dist = if c.closed {
        t.rem_euclid(1.0) * l0
    } else {
        0.0
    };

    let (base, kerf_mm) = if params.enable_kerf && craft.kerf_comp >= 0 && craft.kerf_width != 0.0 {
        match compensate(c, craft.kerf_comp, craft.kerf_width, depth) {
            Some(comp) => (comp, craft.kerf_width),
            None => (c.clone(), 0.0),
        }
    } else {
        (c.clone(), 0.0)
    };
    let base_len = base.length();
    let walk = if base.closed { t * base_len } else { 0.0 };
    let body = if base.closed {
        rotate_start(&base, walk)
    } else {
        base.clone()
    };
    let body_len = body.length();
    let scale = if l0 > 0.0 { body_len / l0 } else { 1.0 };

    let leads_on = body.closed || params.leads_on_open;
    let (lin, lout) = if leads_on {
        let flag = side_flag(
            depth,
            if body.closed {
                is_ccw(&body, 0.02)
            } else {
                true
            },
            false,
        );
        contour_leads(
            &base,
            &craft.lead_in,
            &craft.lead_out,
            flag,
            Some(if base.closed { t } else { 0.0 }),
            Some(base_len),
            body.start_point(),
        )
    } else {
        (Vec::new(), Vec::new())
    };

    let has_lead_out = leads_on && craft.lead_out.kind != 0;
    let mut oc = craft.overcut.unwrap_or(0.0);
    if !body.closed && oc > 0.0 {
        oc = 0.0;
    }
    oc = oc.clamp(-0.5 * body_len, 0.5 * body_len);
    if oc.abs() <= 0.05 || has_lead_out {
        oc = 0.0;
    }
    let d1 = body_len + oc;

    let body_pieces = if params.enable_microjoints && !craft.micro_joints.is_empty() {
        let rebased: Vec<(f64, f64)> = craft
            .micro_joints
            .iter()
            .map(|j| {
                let pos_re = if c.closed {
                    (j.position - start_dist).rem_euclid(l0) * scale
                } else {
                    j.position * scale
                };
                (pos_re, j.width)
            })
            .collect();
        let iv = joint_intervals(body_len, &rebased, body.closed);
        split_by_intervals_range(&body, &iv, 0.0, d1)
    } else {
        rslaser_geom::sub_path(&body, 0.0, d1)
            .into_iter()
            .map(|s| (s, true))
            .collect()
    };

    let mut pieces: Vec<(Segment, bool, LeadRole)> =
        Vec::with_capacity(lin.len() + body_pieces.len() + lout.len());
    for s in &lin {
        pieces.push((*s, true, LeadRole::In));
    }
    for (s, on) in body_pieces {
        pieces.push((s, on, LeadRole::None));
    }
    for s in &lout {
        pieces.push((*s, true, LeadRole::Out));
    }
    if pieces.is_empty() {
        return None;
    }

    let lead_len = py312_fsum(lin.iter().map(Segment::length));
    let lead_in_dir = if lead_len > 1e-9 {
        lin.first().and_then(|s| unit_dir(seg_tangent(s, 0.0)))
    } else {
        None
    };
    let mut cool_at: Vec<f64> = craft
        .cool_points
        .iter()
        .filter_map(|cp| {
            let raw = match cp {
                CoolPoint::ArcLength(s) => *s,
                CoolPoint::Point(p) => nearest_dist(c, *p),
            };
            let d = if c.closed {
                (raw - start_dist).rem_euclid(l0) * scale
            } else {
                raw * scale
            };
            if d > 0.2 && d < body_len - 0.2 {
                Some(lead_len + d)
            } else {
                None
            }
        })
        .collect();
    cool_at.sort_by(|a, b| a.total_cmp(b));

    let entry = pieces[0].0.start();
    let exit = pieces.last().unwrap().0.end();
    let body_start = body.start_point().unwrap_or(entry);
    let body_dir = body
        .segments
        .first()
        .and_then(|s| unit_dir(seg_tangent(s, 0.0)))
        .unwrap_or([1.0, 0.0]);
    let pierce_time = lp
        .pierce
        .get("time_s")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);

    Some(PreparedContour {
        pieces,
        cool_at,
        entry,
        exit,
        body_start,
        body_dir,
        lead_in_length_mm: lead_len,
        lead_in_dir,
        kerf_mm,
        lead_error: craft.lead_error,
        feed,
        layer: craft.layer,
        pierce_time,
    })
}

/// Build an annotated CAM toolpath preserving per-move lead roles, source indices, kerf, and
/// contour entry markers (pierce point, body start, tangents, and cut order).
pub fn build_toolpath_annotated(doc: &Document, params: &CamParams) -> AnnotatedToolpath {
    let mut items_meta = Vec::new();
    let mut key_to_idx: IndexMap<(usize, usize), usize> = IndexMap::new();
    for (pi, part) in doc.parts.iter().enumerate() {
        for (ci, c) in part.contours.iter().enumerate() {
            if !c.segments.is_empty() {
                let layer = c.craft.as_ref().map_or(part.craft.layer, |cr| cr.layer);
                key_to_idx.insert((pi, ci), items_meta.len());
                items_meta.push((c.clone(), (pi, ci), layer));
            }
        }
    }
    if items_meta.is_empty() {
        return AnnotatedToolpath::default();
    }

    let mut nodes = build_tree(&items_meta);
    let mut prepared: Vec<Option<PreparedContour>> = Vec::with_capacity(nodes.len());
    for node in &mut nodes {
        let (pi, _) = node.key;
        let craft: &Craft = node.contour.craft.as_ref().unwrap_or(&doc.parts[pi].craft);
        let pc = prepare_contour_item(&node.contour, node.depth, craft, doc, params);
        if let Some(ref p) = pc {
            node.entry = p.entry;
            node.exit = p.exit;
        }
        prepared.push(pc);
    }

    let ordered_indices: Vec<usize> = if let Some(val) = doc.extra.get("order")
        && let Some(arr) = val.as_array()
        && !arr.is_empty()
        && params.sort_mode == 0
    {
        let mut idxs = Vec::with_capacity(nodes.len());
        let mut seen = vec![false; nodes.len()];
        for entry in arr {
            if let Some(pair) = entry.as_array()
                && pair.len() == 2
                && let (Some(pi), Some(ci)) = (pair[0].as_u64(), pair[1].as_u64())
                && let Some(&idx) = key_to_idx.get(&(pi as usize, ci as usize))
                && !seen[idx]
            {
                seen[idx] = true;
                idxs.push(idx);
            }
        }
        for (idx, s) in seen.iter().enumerate() {
            if !*s {
                idxs.push(idx);
            }
        }
        idxs
    } else if params.sort_mode == 5 {
        let (ord, flipped) = toolpath_sort_with_flips(&nodes, params.small_first, 0);
        for &idx in &ord {
            if flipped[idx] && !nodes[idx].contour.closed {
                let (pi, _) = nodes[idx].key;
                let rev_c = reverse_contour(&nodes[idx].contour);
                let craft: &Craft = rev_c.craft.as_ref().unwrap_or(&doc.parts[pi].craft);
                let pc = prepare_contour_item(&rev_c, nodes[idx].depth, craft, doc, params);
                nodes[idx].contour = rev_c;
                if let Some(ref p) = pc {
                    nodes[idx].entry = p.entry;
                    nodes[idx].exit = p.exit;
                }
                prepared[idx] = pc;
            }
        }
        ord
    } else {
        order_nodes(
            &nodes,
            params.sort_mode,
            params.small_first,
            Point::origin(),
        )
    };

    let mut moves = Vec::new();
    let mut contour_marks = Vec::new();
    let mut pos = Point::origin();
    let mut cur_layer: Option<i32> = None;

    for idx in ordered_indices {
        let Some(ref pc) = prepared[idx] else {
            continue;
        };
        let (pi, ci) = nodes[idx].key;
        let cut_order = contour_marks.len();
        contour_marks.push(AnnotatedContourMark {
            part_index: pi,
            contour_index: ci,
            cut_order,
            pierce: pc.entry,
            body_start: pc.body_start,
            body_dir: pc.body_dir,
            lead_in_length_mm: pc.lead_in_length_mm,
            lead_in_dir: pc.lead_in_dir,
            kerf_mm: pc.kerf_mm,
            lead_error: pc.lead_error,
        });

        let push = |moves: &mut Vec<AnnotatedMove>, item: MotionItem, lead: LeadRole| {
            moves.push(AnnotatedMove {
                item,
                lead,
                part_index: Some(pi),
                contour_index: Some(ci),
                kerf_mm: pc.kerf_mm,
                lead_error: pc.lead_error,
            });
        };

        push(
            &mut moves,
            MotionItem::Marker(Marker {
                kind: "contour".to_string(),
                part: pi as i32,
                contour: ci as i32,
                info: None,
            }),
            LeadRole::None,
        );
        if pos.dist_to(pc.entry) > 1e-9 {
            push(
                &mut moves,
                MotionItem::Rapid(Rapid::new(pos, pc.entry, true)),
                LeadRole::None,
            );
        }
        if cur_layer != Some(pc.layer) {
            push(
                &mut moves,
                MotionItem::LayerChange(LayerChange { layer: pc.layer }),
                LeadRole::None,
            );
            cur_layer = Some(pc.layer);
        }

        let chunks = split_at_dists(&pc.pieces, &pc.cool_at);
        for (k, chunk) in chunks.iter().enumerate() {
            if chunk.is_empty() {
                continue;
            }
            push(
                &mut moves,
                MotionItem::Follow(Follow { enable: true }),
                LeadRole::None,
            );
            push(
                &mut moves,
                MotionItem::Pierce(Pierce {
                    point: chunk[0].0.start(),
                    layer: pc.layer,
                    time_s: if k == 0 { pc.pierce_time } else { 0.0 },
                    stages: Vec::new(),
                }),
                LeadRole::None,
            );
            push(
                &mut moves,
                MotionItem::LaserOn(LaserOn { layer: pc.layer }),
                LeadRole::None,
            );
            for &(seg, on, role) in chunk {
                push(&mut moves, move_item(&seg, on, pc.feed, pc.layer), role);
            }
            push(&mut moves, MotionItem::LaserOff, LeadRole::None);
            if k + 1 < chunks.len() {
                push(
                    &mut moves,
                    MotionItem::Delay(Delay { seconds: 0.5 }),
                    LeadRole::None,
                );
            }
            push(
                &mut moves,
                MotionItem::Follow(Follow { enable: false }),
                LeadRole::None,
            );
        }
        pos = pc.exit;
    }

    if params.return_to_origin && pos.dist_to(Point::origin()) > 1e-9 {
        moves.push(AnnotatedMove {
            item: MotionItem::Rapid(Rapid::new(pos, Point::origin(), true)),
            lead: LeadRole::None,
            part_index: None,
            contour_index: None,
            kerf_mm: 0.0,
            lead_error: false,
        });
    }
    AnnotatedToolpath {
        moves,
        contour_marks,
    }
}

pub fn build_toolpath(doc: &Document, params: &CamParams) -> Vec<MotionItem> {
    build_toolpath_annotated(doc, params)
        .moves
        .into_iter()
        .map(|m| m.item)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rslaser_model::{LeadParams, Line, MicroJoint, Part};

    fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Contour {
        Contour::new(
            vec![
                Segment::Line(Line::new(Point::new(x0, y0), Point::new(x1, y0))),
                Segment::Line(Line::new(Point::new(x1, y0), Point::new(x1, y1))),
                Segment::Line(Line::new(Point::new(x1, y1), Point::new(x0, y1))),
                Segment::Line(Line::new(Point::new(x0, y1), Point::new(x0, y0))),
            ],
            true,
        )
    }

    #[test]
    fn annotated_toolpath_tags_line_arc_linearc_leads_and_matches_build_toolpath() {
        for kind in [1, 2, 3] {
            let mut cr = Craft::default();
            cr.lead_in = LeadParams {
                kind,
                angle_deg: 90.0,
                length: 3.0,
                radius: 1.0,
                at_corner: false,
            };
            cr.lead_out = LeadParams {
                kind,
                angle_deg: 90.0,
                length: 2.5,
                radius: 0.8,
                at_corner: false,
            };
            cr.micro_joints = vec![MicroJoint::new(10.0, 1.0)];
            cr.kerf_comp = 1;
            cr.kerf_width = 0.2;
            cr.lead_error = kind == 2;
            let mut doc = Document::new(
                vec![Part::new("p", vec![rect(0.0, 0.0, 40.0, 40.0)], cr)],
                IndexMap::new(),
            );
            doc.layers.insert(1, LayerParams::new(1));
            let params = CamParams::default();
            let ann = build_toolpath_annotated(&doc, &params);
            let flat = build_toolpath(&doc, &params);
            assert_eq!(
                ann.moves.iter().map(|m| &m.item).collect::<Vec<_>>(),
                flat.iter().collect::<Vec<_>>()
            );
            assert_eq!(ann.contour_marks.len(), 1);
            let mark = &ann.contour_marks[0];
            assert_eq!(mark.cut_order, 0);
            assert_eq!(mark.part_index, 0);
            assert_eq!(mark.contour_index, 0);
            assert!(mark.lead_in_length_mm > 0.5);
            assert!(mark.lead_in_dir.is_some());
            assert!((mark.kerf_mm - 0.2).abs() < 1e-9);
            assert_eq!(mark.lead_error, kind == 2);

            let in_moves: Vec<_> = ann
                .moves
                .iter()
                .filter(|m| m.lead == LeadRole::In)
                .collect();
            let out_moves: Vec<_> = ann
                .moves
                .iter()
                .filter(|m| m.lead == LeadRole::Out)
                .collect();
            assert!(!in_moves.is_empty(), "kind={kind} must tag lead-in moves");
            assert!(!out_moves.is_empty(), "kind={kind} must tag lead-out moves");
            if kind == 2 {
                assert!(
                    in_moves
                        .iter()
                        .any(|m| matches!(m.item, MotionItem::CutArc(_)))
                );
                assert!(
                    out_moves
                        .iter()
                        .any(|m| matches!(m.item, MotionItem::CutArc(_)))
                );
            } else if kind == 3 {
                assert!(
                    in_moves
                        .iter()
                        .any(|m| matches!(m.item, MotionItem::CutMove(_)))
                );
                assert!(
                    in_moves
                        .iter()
                        .any(|m| matches!(m.item, MotionItem::CutArc(_)))
                );
                assert!(
                    out_moves
                        .iter()
                        .any(|m| matches!(m.item, MotionItem::CutArc(_)))
                );
                assert!(
                    out_moves
                        .iter()
                        .any(|m| matches!(m.item, MotionItem::CutMove(_)))
                );
            }
            assert!(ann.moves.iter().any(|m| {
                m.lead == LeadRole::None && matches!(m.item, MotionItem::CutMove(c) if !c.laser)
            }));
            let pierce = ann
                .moves
                .iter()
                .find_map(|m| match &m.item {
                    MotionItem::Pierce(p) => Some(p.point),
                    _ => None,
                })
                .unwrap();
            assert!(pierce.dist_to(mark.pierce) < 1e-9);
            assert!(mark.pierce.dist_to(mark.body_start) > 0.5);
        }
    }
}
