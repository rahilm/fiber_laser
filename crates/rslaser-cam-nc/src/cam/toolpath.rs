//! Top-level CAM toolpath builder converting a [`Document`] into [`MotionItem`]s.

use crate::cam::kerf::compensate;
use crate::cam::leads::{contour_leads, side_flag};
use crate::cam::microjoint::{joint_intervals, split_by_intervals_range};
use crate::cam::ordering::{build_tree, order_nodes, toolpath_sort_with_flips};
use indexmap::IndexMap;
use rslaser_geom::{is_ccw, reverse_contour, rotate_start, seg_tangent};
use rslaser_model::{Contour, CoolPoint, Craft, Document, LayerParams, Point, Segment, py312_fsum};
use rslaser_toolpath::{
    CutArc, CutMove, Delay, Follow, LaserOn, LayerChange, Marker, MotionItem, Pierce, Rapid,
};
use serde::{Deserialize, Serialize};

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

fn split_at_dists(pieces: &[(Segment, bool)], dists: &[f64]) -> Vec<Vec<(Segment, bool)>> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    let mut acc = 0.0;
    let mut di = 0usize;
    for &(s, on) in pieces {
        let len = s.length();
        let mut u0 = 0.0;
        while di < dists.len() && dists[di] < acc + len - 1e-9 {
            let u = if len > 0.0 {
                (dists[di] - acc) / len
            } else {
                0.0
            };
            if u > u0 + 1e-9 {
                cur.push((rslaser_geom::sub_seg(&s, u0, u), on));
                u0 = u;
            }
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            di += 1;
        }
        if u0 == 0.0 {
            cur.push((s, on));
        } else {
            cur.push((rslaser_geom::sub_seg(&s, u0, 1.0), on));
        }
        acc += len;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

struct PreparedContour {
    pieces: Vec<(Segment, bool)>,
    cool_at: Vec<f64>,
    entry: Point,
    exit: Point,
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

    let base = if params.enable_kerf && craft.kerf_comp >= 0 && craft.kerf_width != 0.0 {
        compensate(c, craft.kerf_comp, craft.kerf_width, depth).unwrap_or_else(|| c.clone())
    } else {
        c.clone()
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

    let mut pieces: Vec<(Segment, bool)> =
        Vec::with_capacity(lin.len() + body_pieces.len() + lout.len());
    for s in &lin {
        pieces.push((*s, true));
    }
    pieces.extend(body_pieces);
    for s in &lout {
        pieces.push((*s, true));
    }
    if pieces.is_empty() {
        return None;
    }

    let lead_len = py312_fsum(lin.iter().map(Segment::length));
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
        feed,
        layer: craft.layer,
        pierce_time,
    })
}

pub fn build_toolpath(doc: &Document, params: &CamParams) -> Vec<MotionItem> {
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
        return Vec::new();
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

    let mut out = Vec::new();
    let mut pos = Point::origin();
    let mut cur_layer: Option<i32> = None;

    for idx in ordered_indices {
        let Some(ref pc) = prepared[idx] else {
            continue;
        };
        let (pi, ci) = nodes[idx].key;

        out.push(MotionItem::Marker(Marker {
            kind: "contour".to_string(),
            part: pi as i32,
            contour: ci as i32,
            info: None,
        }));
        if pos.dist_to(pc.entry) > 1e-9 {
            out.push(MotionItem::Rapid(Rapid::new(pos, pc.entry, true)));
        }
        if cur_layer != Some(pc.layer) {
            out.push(MotionItem::LayerChange(LayerChange { layer: pc.layer }));
            cur_layer = Some(pc.layer);
        }

        let chunks = split_at_dists(&pc.pieces, &pc.cool_at);
        for (k, chunk) in chunks.iter().enumerate() {
            if chunk.is_empty() {
                continue;
            }
            out.push(MotionItem::Follow(Follow { enable: true }));
            out.push(MotionItem::Pierce(Pierce {
                point: chunk[0].0.start(),
                layer: pc.layer,
                time_s: if k == 0 { pc.pierce_time } else { 0.0 },
                stages: Vec::new(),
            }));
            out.push(MotionItem::LaserOn(LaserOn { layer: pc.layer }));
            for &(seg, on) in chunk {
                out.push(move_item(&seg, on, pc.feed, pc.layer));
            }
            out.push(MotionItem::LaserOff);
            if k + 1 < chunks.len() {
                out.push(MotionItem::Delay(Delay { seconds: 0.5 }));
            }
            out.push(MotionItem::Follow(Follow { enable: false }));
        }
        pos = pc.exit;
    }

    if params.return_to_origin && pos.dist_to(Point::origin()) > 1e-9 {
        out.push(MotionItem::Rapid(Rapid::new(pos, Point::origin(), true)));
    }
    out
}
