//! Cutting order (modes `0..7`, `20` PCATSP precedence routing, `21` grid) and visibility-graph
//! rapid-move obstacle avoidance (`route_rapid`).

use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::single::SingleFloatOverlay;
use indexmap::IndexMap;
use rslaser_geom::{contour_bbox, point_in_polygon, polyline};
use rslaser_model::{Contour, Document, Point, Segment, py312_fsum};
use rslaser_parity_ports::cpython_math::{py_vector_norm, round_half_even};
use rslaser_parity_ports::msvc_rand::MsvcRand;
use rstar::{AABB, RTree, RTreeObject};
use std::cmp::Ordering;
use std::collections::BinaryHeap;

const SORT_APPROX_EPS: f64 = 1e-8;
const SORT_SEG_EPS: f64 = 1e-5;
const SORT_SMALL_FRAC: f64 = 0.15;
const SORT_SMALL_AVG: f64 = 0.35;
const SORT_BIG: f64 = 999_999_999.0;
const LOCAL_ACCEPT: f64 = 0.95;

#[derive(Debug, Clone)]
pub(crate) struct Node {
    pub contour: Contour,
    pub key: (usize, usize),
    pub depth: usize,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub bbox: (f64, f64, f64, f64),
    pub area: f64,
    pub entry: Point,
    pub exit: Point,
    #[allow(dead_code)]
    pub layer: i32,
}

impl Node {
    #[inline]
    pub(crate) fn size(&self) -> (f64, f64) {
        (self.bbox.2 - self.bbox.0, self.bbox.3 - self.bbox.1)
    }
}

#[derive(Clone, Copy)]
struct IndexedBBox {
    idx: usize,
    env: AABB<[f64; 2]>,
}

impl RTreeObject for IndexedBBox {
    type Envelope = AABB<[f64; 2]>;

    fn envelope(&self) -> Self::Envelope {
        self.env
    }
}

#[inline]
fn dist_py(a: Point, b: Point) -> f64 {
    py_vector_norm(b.x - a.x, b.y - a.y)
}

#[inline]
fn approx_hypot(dx: f64, dy: f64) -> f64 {
    let ax = dx.abs();
    let ay = dy.abs();
    if ax < SORT_APPROX_EPS && ay < SORT_APPROX_EPS {
        return 0.0;
    }
    let (r, m) = if ax <= ay {
        (ax / ay, ay)
    } else {
        (ay / ax, ax)
    };
    let t = r * 0.5 * r;
    m + t * m * (t * 0.5 * (t - 1.0) + 1.0)
}

fn point_seg_dist(p: Point, a: Point, b: Point) -> f64 {
    let len = py_vector_norm(b.x - a.x, b.y - a.y);
    let x = b.x - p.x;
    let y = b.y - p.y;
    if len < SORT_SEG_EPS {
        return py_vector_norm(x, y);
    }
    let proj = (y * (b.y - a.y) + x * (b.x - a.x)) / len;
    if len < proj {
        return py_vector_norm(a.x - p.x, a.y - p.y);
    }
    if proj < 0.0 {
        return py_vector_norm(x, y);
    }
    (y * (b.x - a.x) - x * (b.y - a.y)).abs() / len
}

fn probe_point(c: &Contour) -> Point {
    match c.segments.first() {
        Some(Segment::Line(l)) => {
            Point::new((l.start.x + l.end.x) / 2.0, (l.start.y + l.end.y) / 2.0)
        }
        Some(Segment::Arc(a)) => a.point_at(0.5),
        None => Point::origin(),
    }
}

/// Build the containment hierarchy (`rstar::RTree` + ray-casting point-in-polygon) matching
/// `ordering.py::build_tree` in ascending `(area, index)` order.
pub(crate) fn build_tree(items: &[(Contour, (usize, usize), i32)]) -> Vec<Node> {
    let n = items.len();
    let mut nodes = Vec::with_capacity(n);
    let mut polys: Vec<Option<Vec<Point>>> = Vec::with_capacity(n);

    for (c, key, layer) in items {
        let (bb, poly) = if !c.segments.is_empty() {
            let pts = polyline(c, 0.02);
            let mut min_x = pts[0].x;
            let mut min_y = pts[0].y;
            let mut max_x = pts[0].x;
            let mut max_y = pts[0].y;
            for p in &pts[1..] {
                min_x = min_x.min(p.x);
                min_y = min_y.min(p.y);
                max_x = max_x.max(p.x);
                max_y = max_y.max(p.y);
            }
            ((min_x, min_y, max_x, max_y), Some(pts))
        } else {
            ((0.0, 0.0, 0.0, 0.0), None)
        };
        let entry = c.segments.first().map(Segment::start).unwrap_or_default();
        let exit = c.segments.last().map(Segment::end).unwrap_or_default();
        nodes.push(Node {
            contour: c.clone(),
            key: *key,
            depth: 1,
            parent: None,
            children: Vec::new(),
            bbox: bb,
            area: (bb.2 - bb.0) * (bb.3 - bb.1),
            entry,
            exit,
            layer: *layer,
        });
        polys.push(poly);
    }

    if n > 1 {
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by(|&a, &b| {
            nodes[a]
                .area
                .total_cmp(&nodes[b].area)
                .then_with(|| a.cmp(&b))
        });
        let mut rank = vec![0usize; n];
        for (ii, &i) in order.iter().enumerate() {
            rank[i] = ii;
        }

        let tree_items: Vec<IndexedBBox> = (0..n)
            .filter(|&j| nodes[j].contour.closed)
            .map(|j| {
                let b = nodes[j].bbox;
                let max_abs = b.0.abs().max(b.1.abs()).max(b.2.abs()).max(b.3.abs());
                let g = 1e-6 + 1e-12 * max_abs;
                IndexedBBox {
                    idx: j,
                    env: AABB::from_corners([b.0 - g, b.1 - g], [b.2 + g, b.3 + g]),
                }
            })
            .collect();

        if !tree_items.is_empty() {
            let rtree = RTree::bulk_load(tree_items);
            for &i in &order {
                let b = nodes[i].bbox;
                let qenv = AABB::from_corners([b.0, b.1], [b.2, b.3]);
                let mut cands: Vec<usize> = rtree
                    .locate_in_envelope_intersecting(qenv)
                    .map(|it| it.idx)
                    .filter(|&j| rank[j] > rank[i])
                    .collect();
                cands.sort_by_key(|&j| rank[j]);
                let probe = probe_point(&nodes[i].contour);
                for j in cands {
                    if nodes[j].area <= nodes[i].area {
                        continue;
                    }
                    let mb = nodes[j].bbox;
                    if b.0 < mb.0 - 1e-9
                        || b.1 < mb.1 - 1e-9
                        || b.2 > mb.2 + 1e-9
                        || b.3 > mb.3 + 1e-9
                    {
                        continue;
                    }
                    if let Some(ref poly) = polys[j]
                        && point_in_polygon(probe, poly)
                    {
                        nodes[i].parent = Some(j);
                        nodes[j].children.push(i);
                        break;
                    }
                }
            }
        }
    }

    for i in 0..n {
        let mut d = 1usize;
        let mut cur = nodes[i].parent;
        while let Some(p) = cur {
            d += 1;
            cur = nodes[p].parent;
        }
        nodes[i].depth = d;
    }

    nodes
}

fn doc_nodes(doc: &Document) -> Vec<Node> {
    let mut items = Vec::new();
    for (pi, part) in doc.parts.iter().enumerate() {
        for (ci, c) in part.contours.iter().enumerate() {
            if !c.segments.is_empty() {
                let layer = c.craft.as_ref().map_or(part.craft.layer, |cr| cr.layer);
                items.push((c.clone(), (pi, ci), layer));
            }
        }
    }
    build_tree(&items)
}

#[inline]
fn norm_coord(p: Point, mode: i32) -> Point {
    let (mut x, mut y) = (p.x, p.y);
    if mode > 2 {
        std::mem::swap(&mut x, &mut y);
    }
    if (mode as i64) & 1 == 0 {
        x = -x;
    }
    Point::new(x, y)
}

fn small_split(nodes: &[Node], ids: &[usize]) -> (Vec<usize>, Vec<usize>) {
    if ids.len() < 2 {
        return (Vec::new(), ids.to_vec());
    }
    let mut gx0 = f64::INFINITY;
    let mut gy0 = f64::INFINITY;
    let mut gx1 = f64::NEG_INFINITY;
    let mut gy1 = f64::NEG_INFINITY;
    for &id in ids {
        let b = nodes[id].bbox;
        gx0 = gx0.min(b.0);
        gy0 = gy0.min(b.1);
        gx1 = gx1.max(b.2);
        gy1 = gy1.max(b.3);
    }
    let nf = ids.len() as f64;
    let aw = py312_fsum(ids.iter().map(|&id| nodes[id].size().0)) / nf;
    let ah = py312_fsum(ids.iter().map(|&id| nodes[id].size().1)) / nf;
    let tw = (SORT_SMALL_FRAC * (gx1 - gx0)).max(SORT_SMALL_AVG * aw);
    let th = (SORT_SMALL_FRAC * (gy1 - gy0)).max(SORT_SMALL_AVG * ah);
    let mut small = Vec::new();
    let mut large = Vec::new();
    for &id in ids {
        let (w, h) = nodes[id].size();
        if w < tw && h < th {
            small.push(id);
        } else {
            large.push(id);
        }
    }
    (small, large)
}

fn band_sort(nodes: &[Node], ids: &[usize], mode: i32, pos: Point) -> Vec<usize> {
    if ids.is_empty() {
        return Vec::new();
    }
    let mut cen: IndexMap<usize, Point> = IndexMap::with_capacity(ids.len());
    let mut sizes = Vec::with_capacity(ids.len());
    let mut min_u = f64::INFINITY;
    let mut max_u = f64::NEG_INFINITY;
    for &id in ids {
        let b = nodes[id].bbox;
        let c = norm_coord(Point::new((b.0 + b.2) / 2.0, (b.1 + b.3) / 2.0), mode);
        min_u = min_u.min(c.x);
        max_u = max_u.max(c.x);
        cen.insert(id, c);
        let (w, h) = nodes[id].size();
        sizes.push(norm_coord(Point::new(w, h), mode).x.abs());
    }
    let extent = max_u - min_u;
    let avg_size = py312_fsum(sizes.iter().copied()) / (ids.len() as f64);
    let bw = avg_size.max((0.01_f64).max(extent / 2.0 / (ids.len() as f64)));

    let mut bands: IndexMap<i64, Vec<usize>> = IndexMap::new();
    for &id in ids {
        let bi = ((cen[&id].x - min_u) / bw) as i64;
        bands.entry(bi).or_default().push(id);
    }
    let mut band_keys: Vec<i64> = bands.keys().copied().collect();
    band_keys.sort();

    let mut out = Vec::with_capacity(ids.len());
    let mut cur = pos;
    for bk in band_keys {
        let mut band = bands.swap_remove(&bk).unwrap();
        band.sort_by(|&a, &b| {
            let ca = cen[&a];
            let cb = cen[&b];
            let ra = round_half_even(ca.y / (0.1 * bw)) as i64;
            let rb = round_half_even(cb.y / (0.1 * bw)) as i64;
            ra.cmp(&rb).then_with(|| ca.x.total_cmp(&cb.x))
        });
        if dist_py(cur, nodes[*band.last().unwrap()].entry) < dist_py(cur, nodes[band[0]].entry) {
            band.reverse();
        }
        cur = nodes[*band.last().unwrap()].exit;
        out.extend(band);
    }
    out
}

fn nearest_order(nodes: &[Node], ids: &[usize], pos: Point) -> Vec<usize> {
    let mut rest = ids.to_vec();
    let mut out = Vec::with_capacity(ids.len());
    let mut cur = pos;
    while !rest.is_empty() {
        let mut best_k = 0;
        let mut best_d = f64::INFINITY;
        for (k, &id) in rest.iter().enumerate() {
            let d = dist_py(cur, nodes[id].entry);
            if d < best_d {
                best_d = d;
                best_k = k;
            }
        }
        let id = rest.remove(best_k);
        out.push(id);
        cur = nodes[id].exit;
    }
    out
}

fn grid_sort_ids(nodes: &[Node], ids: &[usize], pos: Point) -> Vec<usize> {
    if ids.len() < 2 {
        return ids.to_vec();
    }
    let nf = ids.len() as f64;
    let aw = py312_fsum(ids.iter().map(|&id| nodes[id].size().0.max(1e-3))) / nf;
    let ah = py312_fsum(ids.iter().map(|&id| nodes[id].size().1.max(1e-3))) / nf;
    let cw = 2.0 * aw;
    let ch = 2.0 * ah;
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    for &id in ids {
        x0 = x0.min(nodes[id].bbox.0);
        y0 = y0.min(nodes[id].bbox.1);
    }
    let mut cells: IndexMap<(i64, i64), Vec<usize>> = IndexMap::new();
    for &id in ids {
        let b = nodes[id].bbox;
        let cx = (b.0 + b.2) / 2.0;
        let cy = (b.1 + b.3) / 2.0;
        let r = ((cy - y0) / ch) as i64;
        let c = ((cx - x0) / cw) as i64;
        cells.entry((r, c)).or_default().push(id);
    }
    let mut rows: Vec<i64> = cells.keys().map(|&(r, _)| r).collect();
    rows.sort();
    rows.dedup();
    let mut out = Vec::with_capacity(ids.len());
    let mut cur = pos;
    for (k, r) in rows.into_iter().enumerate() {
        let mut cols: Vec<i64> = cells
            .keys()
            .filter_map(|&(rr, c)| if rr == r { Some(c) } else { None })
            .collect();
        cols.sort();
        if (k & 1) != 0 {
            cols.reverse();
        }
        for c in cols {
            if let Some(cell) = cells.get(&(r, c)) {
                let s = nearest_order(nodes, cell, cur);
                if let Some(&last) = s.last() {
                    cur = nodes[last].exit;
                }
                out.extend(s);
            }
        }
    }
    out
}

/// Port of `CRingSort 0x1003f690` (`RING_TOL_FAITHFUL = false`).
fn ring_sort_ids(nodes: &[Node], ids: &[usize], inside_out: bool) -> Vec<usize> {
    if ids.len() < 2 {
        return ids.to_vec();
    }
    let n = ids.len();
    let mut p = Vec::with_capacity(n);
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for &id in ids {
        let b = nodes[id].bbox;
        p.push(Point::new((b.0 + b.2) / 2.0, (b.1 + b.3) / 2.0));
        x0 = x0.min(b.0);
        y0 = y0.min(b.1);
        x1 = x1.max(b.2);
        y1 = y1.max(b.3);
    }
    let tol = 0.1 * (((x1 - x0) * (y1 - y0)).max(1e-12) / (n as f64)).sqrt();
    let mut r = Point::new(x0 - 1.0, y0);
    let mut idx: Vec<usize> = (0..n).collect();
    let mut out = Vec::with_capacity(n);
    while !idx.is_empty() {
        let last = *idx.last().unwrap();
        let mut v = Point::new(p[last].x - r.x, p[last].y - r.y);
        let mut pick = last;
        if !(v.x.abs() < tol && v.y.abs() < tol) {
            for ii in (0..idx.len() - 1).rev() {
                let i = idx[ii];
                let w = Point::new(p[i].x - r.x, p[i].y - r.y);
                if w.x.abs() < tol && w.y.abs() < tol {
                    pick = i;
                    break;
                }
                let nw = py_vector_norm(w.x, w.y);
                let nv = py_vector_norm(v.x, v.y);
                if nw < 1e-12 || nv < 1e-12 {
                    continue;
                }
                let sn = (v.x * w.y - v.y * w.x) / (nw * nv);
                let upd = sn <= -0.1 || (sn.abs() < 0.1 && nw < (1.0 - 4.0 * sn.abs()) * nv);
                if upd {
                    v = w;
                    pick = i;
                    if v.x.abs() < tol && v.y.abs() < tol {
                        break;
                    }
                }
            }
        }
        out.push(ids[pick]);
        if let Some(pos) = idx.iter().position(|&x| x == pick) {
            idx.remove(pos);
        }
        r = p[pick];
    }
    if inside_out {
        out.reverse();
    }
    out
}

#[derive(Clone, Copy)]
struct SortElem {
    index: usize,
    bbox: (f64, f64, f64, f64),
    closed: bool,
    start: Point,
    end: Point,
    reversed: bool,
}

impl SortElem {
    #[inline]
    fn exit(&self) -> Point {
        if self.closed { self.start } else { self.end }
    }
}

fn split_small_elems(elems: &[SortElem]) -> (Vec<SortElem>, Vec<SortElem>) {
    let n = elems.len();
    if n < 1 {
        return (Vec::new(), elems.to_vec());
    }
    let nf = n as f64;
    let aw = py312_fsum(elems.iter().map(|e| e.bbox.2 - e.bbox.0)) / nf;
    let ah = py312_fsum(elems.iter().map(|e| e.bbox.3 - e.bbox.1)) / nf;
    let mut gx0 = f64::INFINITY;
    let mut gy0 = f64::INFINITY;
    let mut gx1 = f64::NEG_INFINITY;
    let mut gy1 = f64::NEG_INFINITY;
    for e in elems {
        gx0 = gx0.min(e.bbox.0);
        gy0 = gy0.min(e.bbox.1);
        gx1 = gx1.max(e.bbox.2);
        gy1 = gy1.max(e.bbox.3);
    }
    let tw = ((gx1 - gx0) * SORT_SMALL_FRAC).max(aw * SORT_SMALL_AVG);
    let th = ((gy1 - gy0) * SORT_SMALL_FRAC).max(ah * SORT_SMALL_AVG);
    let mut small = Vec::new();
    let mut large = Vec::new();
    for &e in elems {
        if tw <= e.bbox.2 - e.bbox.0 || th <= e.bbox.3 - e.bbox.1 {
            large.push(e);
        } else {
            small.push(e);
        }
    }
    if small.is_empty() {
        (Vec::new(), elems.to_vec())
    } else {
        (small, large)
    }
}

fn cheapest_pos(route: &[SortElem], p: Point, mut best: f64, floor: usize) -> usize {
    let mut pos = route.len();
    if route.len() >= 2 {
        for k in (1..route.len()).rev() {
            let a = route[k - 1].exit();
            let b = route[k].start;
            let mx = (b.x + a.x) * 0.5;
            let my = (b.y + a.y) * 0.5;
            if (p.x - mx).abs() - (b.x - mx).abs() < best
                && (p.y - my).abs() - (b.y - my).abs() < best
            {
                let d = point_seg_dist(p, a, b);
                if d < best {
                    best = d;
                    pos = k;
                }
            }
        }
    }
    pos.max(floor)
}

fn local_optimal_elems(elems: &[SortElem], small_first: bool, seed: u32) -> Vec<SortElem> {
    let n = elems.len();
    if n < 4 {
        return elems.to_vec();
    }
    let (small, work) = if small_first {
        split_small_elems(elems)
    } else {
        (Vec::new(), elems.to_vec())
    };
    let mut route = Vec::with_capacity(n);
    if let Some(&first_small) = small.first() {
        route.push(first_small);
    }
    for &se in small.iter().skip(1) {
        let p = se.start;
        let best = point_seg_dist(p, route[0].exit(), route.last().unwrap().start);
        let pos = cheapest_pos(&route, p, best, 0);
        route.insert(pos, se);
    }
    let floor = small.len();

    let mut rng = MsvcRand::new(seed);
    let mut picks = Vec::new();
    let mut opens = Vec::new();
    for e in work {
        if !e.closed {
            opens.push(e);
        } else {
            let idx = (rng.rand() as usize) % (picks.len() + 1);
            picks.insert(idx, e);
        }
    }

    let mut used = vec![false; opens.len()];
    let mut start_i = 0;
    if route.is_empty() && !opens.is_empty() {
        route.push(opens[0]);
        used[0] = true;
        start_i = 1;
    }
    for _ in start_i..opens.len() {
        let cur = route.last().unwrap().exit();
        let mut best = SORT_BIG;
        let mut pick: Option<(usize, bool)> = None;
        for (j, e) in opens.iter().enumerate() {
            if used[j] {
                continue;
            }
            let mut d1 = approx_hypot(e.start.x - cur.x, e.start.y - cur.y);
            let d2 = approx_hypot(e.exit().x - cur.x, e.exit().y - cur.y);
            let rev = d2 < d1;
            if rev {
                d1 = d2;
            }
            if d1 < best {
                best = d1;
                pick = Some((j, rev));
            }
        }
        if let Some((j, rev)) = pick {
            let mut e = opens[j];
            if rev && !e.closed {
                std::mem::swap(&mut e.start, &mut e.end);
                e.reversed = !e.reversed;
            }
            route.push(e);
            used[j] = true;
        }
    }

    let mut k0 = 0;
    if route.is_empty() && !picks.is_empty() {
        route.push(picks[0]);
        k0 = 1;
    }
    for &e in &picks[k0..] {
        let p = e.start;
        let best = point_seg_dist(p, route.last().unwrap().exit(), route[0].start);
        let pos = cheapest_pos(&route, p, best, floor);
        route.insert(pos, e);
    }

    let d_start = |a: &SortElem, b: &SortElem| dist_py(a.start, b.start);
    let mut longest = d_start(route.last().unwrap(), &route[0]);
    let mut total = longest;
    let mut old = 0.0;
    let mut kmax: Option<usize> = None;
    for i in (1..n).rev() {
        let e = d_start(&route[i - 1], &route[i]);
        if longest < e {
            kmax = Some(i);
            longest = e;
        }
        total += e;
        old += d_start(&elems[i - 1], &elems[i]);
    }
    if let Some(k) = kmax
        && small.is_empty()
    {
        route.rotate_left(k);
    }
    if total - longest < old * LOCAL_ACCEPT {
        route
    } else {
        elems.to_vec()
    }
}

#[inline]
fn strictly_contains(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> bool {
    a.0 < b.0 && a.1 < b.1 && a.2 > b.2 && a.3 > b.3
}

fn containers_last_faithful(nodes: &[Node], mut seq: Vec<usize>) -> Vec<usize> {
    if seq.len() < 2 {
        return seq;
    }
    for c in (1..seq.len()).rev() {
        let mut cand = c;
        for j in (0..c).rev() {
            if strictly_contains(nodes[seq[j]].bbox, nodes[seq[cand]].bbox) {
                cand = j;
            }
        }
        if cand != c {
            let item = seq.remove(cand);
            seq.insert(c, item);
        }
    }
    seq
}

pub(crate) fn toolpath_sort_with_flips(
    nodes: &[Node],
    small_first: bool,
    seed: u32,
) -> (Vec<usize>, Vec<bool>) {
    let mut children: Vec<Vec<usize>> = nodes.iter().map(|n| n.children.clone()).collect();
    let roots: Vec<usize> = (0..nodes.len())
        .filter(|&i| nodes[i].parent.is_none())
        .collect();
    let mut flipped = vec![false; nodes.len()];

    fn sort_rec(
        nodes: &[Node],
        children: &mut [Vec<usize>],
        flipped: &mut [bool],
        mut level: Vec<usize>,
        small_first: bool,
        seed: u32,
    ) -> Vec<usize> {
        level.sort(); // document order
        for &id in &level {
            let ch = std::mem::take(&mut children[id]);
            children[id] = sort_rec(nodes, children, flipped, ch, small_first, seed);
        }
        if level.is_empty() {
            return level;
        }
        let es: Vec<SortElem> = level
            .iter()
            .enumerate()
            .map(|(i, &id)| {
                let n = &nodes[id];
                SortElem {
                    index: i,
                    bbox: n.bbox,
                    closed: n.contour.closed,
                    start: n.entry,
                    end: if n.contour.closed {
                        Point::origin()
                    } else {
                        n.exit
                    },
                    reversed: false,
                }
            })
            .collect();
        let res = local_optimal_elems(&es, small_first, seed);
        let mut out = Vec::with_capacity(res.len());
        for e in res {
            let id = level[e.index];
            if e.reversed && !nodes[id].contour.closed {
                flipped[id] = !flipped[id];
            }
            out.push(id);
        }
        out
    }

    fn last_rec(nodes: &[Node], children: &mut [Vec<usize>], level: Vec<usize>) -> Vec<usize> {
        for &id in &level {
            let ch = std::mem::take(&mut children[id]);
            children[id] = last_rec(nodes, children, ch);
        }
        containers_last_faithful(nodes, level)
    }

    fn flat(children: &[Vec<usize>], level: &[usize], out: &mut Vec<usize>) {
        for &id in level {
            flat(children, &children[id], out);
            out.push(id);
        }
    }

    let roots = sort_rec(nodes, &mut children, &mut flipped, roots, small_first, seed);
    let roots = last_rec(nodes, &mut children, roots);
    let mut out = Vec::with_capacity(nodes.len());
    flat(&children, &roots, &mut out);
    (out, flipped)
}

fn toolpath_sort(nodes: &[Node], small_first: bool, seed: u32) -> Vec<usize> {
    toolpath_sort_with_flips(nodes, small_first, seed).0
}

fn sort_level(
    nodes: &[Node],
    ids: &[usize],
    mode: i32,
    mut pos: Point,
    small_first: bool,
) -> Vec<usize> {
    let groups: [Vec<usize>; 2] = if small_first {
        let (s, l) = small_split(nodes, ids);
        [s, l]
    } else {
        [Vec::new(), ids.to_vec()]
    };
    let mut out = Vec::with_capacity(ids.len());
    for g in &groups {
        if g.is_empty() {
            continue;
        }
        let s = match mode {
            0 => g.clone(),
            1..=4 => band_sort(nodes, g, mode, pos),
            6 => ring_sort_ids(nodes, g, true),
            7 => ring_sort_ids(nodes, g, false),
            21 => grid_sort_ids(nodes, g, pos),
            _ => nearest_order(nodes, g, pos),
        };
        if let Some(&last) = s.last() {
            pos = nodes[last].exit;
        }
        out.extend(s);
    }
    out
}

pub(crate) fn order_nodes(
    nodes: &[Node],
    mode: i32,
    small_first: bool,
    start: Point,
) -> Vec<usize> {
    if nodes.is_empty() {
        return Vec::new();
    }
    if mode == 20 {
        return shortest_path_ids(nodes, start, small_first);
    }
    if mode == 5 {
        return toolpath_sort(nodes, small_first, 0);
    }
    let roots: Vec<usize> = (0..nodes.len())
        .filter(|&i| nodes[i].parent.is_none())
        .collect();
    let mut out = Vec::with_capacity(nodes.len());
    let mut pos = start;

    fn visit(
        nodes: &[Node],
        mut level: Vec<usize>,
        mode: i32,
        small_first: bool,
        pos: &mut Point,
        out: &mut Vec<usize>,
    ) {
        if !(1..=4).contains(&mode) {
            level.sort();
        }
        let sorted = sort_level(nodes, &level, mode, *pos, small_first);
        for id in sorted {
            if !nodes[id].children.is_empty() {
                visit(
                    nodes,
                    nodes[id].children.clone(),
                    mode,
                    small_first,
                    pos,
                    out,
                );
            }
            out.push(id);
            *pos = nodes[id].exit;
        }
    }

    visit(nodes, roots, mode, small_first, &mut pos, &mut out);
    out
}

/// Native pure-Rust Precedence-Constrained ATSP solver (mode `20`):
/// greedy warm-start + precedence-window Or-opt (chains of length 1..=3) + asymmetric 2-opt
/// + Guided Local Search edge penalties when `n >= 8` and `!small_first`.
fn shortest_path_ids(nodes: &[Node], start: Point, small_first: bool) -> Vec<usize> {
    let n = nodes.len();
    if n == 0 {
        return Vec::new();
    }
    let mut remaining: Vec<usize> = nodes.iter().map(|nd| nd.children.len()).collect();
    let mut avail: Vec<usize> = (0..n).filter(|&i| nodes[i].children.is_empty()).collect();

    let small_set: Option<Vec<bool>> = if small_first {
        let roots: Vec<usize> = (0..n).filter(|&i| nodes[i].parent.is_none()).collect();
        let (sm, _) = small_split(nodes, &roots);
        if sm.is_empty() {
            None
        } else {
            let mut flags = vec![false; n];
            let mut stack = sm;
            while let Some(y) = stack.pop() {
                if !flags[y] {
                    flags[y] = true;
                    stack.extend(nodes[y].children.iter().copied());
                }
            }
            Some(flags)
        }
    } else {
        None
    };

    let mut out = Vec::with_capacity(n);
    let mut pos = start;
    while !avail.is_empty() {
        let use_small = small_set
            .as_ref()
            .is_some_and(|flags| avail.iter().any(|&id| flags[id]));
        let mut best_pos = 0usize;
        let mut best_d = f64::INFINITY;
        for (i, &id) in avail.iter().enumerate() {
            if use_small && !small_set.as_ref().unwrap()[id] {
                continue;
            }
            let d = dist_py(pos, nodes[id].entry);
            if d < best_d {
                best_d = d;
                best_pos = i;
            }
        }
        let x = avail.remove(best_pos);
        out.push(x);
        pos = nodes[x].exit;
        if let Some(p) = nodes[x].parent {
            remaining[p] -= 1;
            if remaining[p] == 0 {
                avail.push(p);
            }
        }
    }

    if small_set.is_some() || n < 3 {
        return out;
    }

    let route_cost = |seq: &[usize]| -> f64 {
        let mut iter = seq.iter();
        let Some(&first) = iter.next() else {
            return 0.0;
        };
        let mut total = dist_py(start, nodes[first].entry);
        let mut prev = first;
        for &cur in iter {
            total += dist_py(nodes[prev].exit, nodes[cur].entry);
            prev = cur;
        }
        total
    };

    let mut best_seq = out.clone();
    let mut best_len = route_cost(&best_seq);

    // Local search: precedence-constrained asymmetric 2-opt + Or-opt (1..=3 chains)
    let local_search = |seq: &mut Vec<usize>, penalties: Option<&[u32]>, lambda: f64| {
        let cost_edge = |a: Option<usize>, b: usize| -> f64 {
            let from_p = a.map_or(start, |i| nodes[i].exit);
            let d = dist_py(from_p, nodes[b].entry);
            if let (Some(pen), Some(ai)) = (penalties, a) {
                d + lambda * (pen[ai * n + b] as f64)
            } else {
                d
            }
        };

        let mut where_pos = vec![0usize; n];
        for _iter in 0..64 {
            let mut improved = false;

            // Asymmetric 2-opt (reversal [i..=j] valid iff j < min parent position in [i..n])
            for (k, &id) in seq.iter().enumerate() {
                where_pos[id] = k;
            }
            let mut min_parent = vec![n; n];
            let mut cur_min = n;
            for k in (0..n).rev() {
                let ppos = nodes[seq[k]].parent.map_or(n, |p| where_pos[p]);
                if ppos < cur_min {
                    cur_min = ppos;
                }
                min_parent[k] = cur_min;
            }
            let mut best_delta = -1e-9_f64;
            let mut best_swap: Option<(usize, usize)> = None;
            for i in 0..n - 1 {
                let jmax = (n - 1).min(min_parent[i].saturating_sub(1));
                if jmax <= i {
                    continue;
                }
                let prev = if i == 0 { None } else { Some(seq[i - 1]) };
                let mut fwd = 0.0_f64;
                let mut bwd = 0.0_f64;
                for j in i + 1..=jmax {
                    fwd += cost_edge(Some(seq[j - 1]), seq[j]);
                    bwd += cost_edge(Some(seq[j]), seq[j - 1]);
                    let e_prev_i = cost_edge(prev, seq[i]);
                    let e_prev_j = cost_edge(prev, seq[j]);
                    let (e_j_next, e_i_next) = if j + 1 < n {
                        (
                            cost_edge(Some(seq[j]), seq[j + 1]),
                            cost_edge(Some(seq[i]), seq[j + 1]),
                        )
                    } else {
                        (0.0, 0.0)
                    };
                    let delta = (e_prev_j + e_i_next - e_prev_i - e_j_next) + (bwd - fwd);
                    if delta < best_delta {
                        best_delta = delta;
                        best_swap = Some((i, j));
                    }
                }
            }
            if let Some((i, j)) = best_swap {
                seq[i..=j].reverse();
                improved = true;
            }

            // Precedence-window Or-opt: relocate single node or chain of length 2..=3
            if !improved {
                'or_loop: for chain_len in [1usize, 2, 3] {
                    if chain_len >= n {
                        continue;
                    }
                    for k in 0..=n - chain_len {
                        let chain = &seq[k..k + chain_len];
                        let prev = if k == 0 { None } else { Some(seq[k - 1]) };
                        let nxt = if k + chain_len < n {
                            Some(seq[k + chain_len])
                        } else {
                            None
                        };
                        let gain = cost_edge(prev, chain[0])
                            + nxt.map_or(0.0, |nx| {
                                cost_edge(Some(chain[chain_len - 1]), nx) - cost_edge(prev, nx)
                            });

                        // Build position map for remaining items without cloning the whole Vec every time
                        let mut lo = 0usize;
                        let mut hi = n - chain_len;
                        for (pos_r, &id) in seq.iter().enumerate() {
                            if pos_r < k {
                                where_pos[id] = pos_r;
                            } else if pos_r >= k + chain_len {
                                where_pos[id] = pos_r - chain_len;
                            }
                        }
                        for &cid in chain {
                            for &ch in &nodes[cid].children {
                                if !chain.contains(&ch) {
                                    lo = lo.max(where_pos[ch] + 1);
                                }
                            }
                            if let Some(p) = nodes[cid].parent
                                && !chain.contains(&p)
                            {
                                hi = hi.min(where_pos[p]);
                            }
                        }
                        if lo > hi {
                            continue;
                        }
                        let mut best_cost = gain - 1e-9;
                        let mut best_t: Option<usize> = None;
                        let rest_len = n - chain_len;
                        let rest_at = |idx: usize| -> usize {
                            if idx < k {
                                seq[idx]
                            } else {
                                seq[idx + chain_len]
                            }
                        };
                        for t in lo..=hi {
                            if t == k {
                                continue;
                            }
                            let a = if t == 0 { None } else { Some(rest_at(t - 1)) };
                            let b = if t < rest_len { Some(rest_at(t)) } else { None };
                            let cost = cost_edge(a, chain[0])
                                + b.map_or(0.0, |bi| {
                                    cost_edge(Some(chain[chain_len - 1]), bi) - cost_edge(a, bi)
                                });
                            if cost < best_cost {
                                best_cost = cost;
                                best_t = Some(t);
                            }
                        }
                        if let Some(t) = best_t {
                            let moved: Vec<usize> = seq.drain(k..k + chain_len).collect();
                            for (off, id) in moved.into_iter().enumerate() {
                                seq.insert(t + off, id);
                            }
                            improved = true;
                            break 'or_loop;
                        }
                    }
                }
            }
            if !improved {
                break;
            }
        }
    };

    local_search(&mut out, None, 0.0);
    let len0 = route_cost(&out);
    if len0 < best_len {
        best_len = len0;
        best_seq = out.clone();
    }

    // Guided Local Search diversification for larger instances (replaces OR-Tools GLS).
    if n >= 8 && n <= 256 {
        let mut penalties = vec![0u32; n * n];
        let lambda = 0.1 * (best_len / (n as f64));
        for _step in 0..16 {
            let mut max_util = -1.0_f64;
            let mut target_edge: Option<(usize, usize)> = None;
            for w in out.windows(2) {
                let a = w[0];
                let b = w[1];
                let d = dist_py(nodes[a].exit, nodes[b].entry);
                let util = d / (1.0 + penalties[a * n + b] as f64);
                if util > max_util {
                    max_util = util;
                    target_edge = Some((a, b));
                }
            }
            if let Some((a, b)) = target_edge {
                penalties[a * n + b] += 1;
            } else {
                break;
            }
            local_search(&mut out, Some(&penalties), lambda);
            let cur_len = route_cost(&out);
            if cur_len < best_len - 1e-9 {
                best_len = cur_len;
                best_seq = out.clone();
            }
        }
    }

    best_seq
}

/// Order contours in `doc`, returning `(part_index, contour_index)` pairs.
pub fn order_contours(doc: &Document, mode: i32, small_first: bool) -> Vec<(usize, usize)> {
    let nodes = doc_nodes(doc);
    order_nodes(&nodes, mode, small_first, Point::origin())
        .into_iter()
        .map(|i| nodes[i].key)
        .collect()
}

/// Precedence-constrained asymmetric TSP ordering (mode `20`, child-before-parent invariant).
pub fn order_pcatsp(doc: &Document, small_first: bool) -> Vec<(usize, usize)> {
    order_contours(doc, 20, small_first)
}

/// Grid/strip sweep ordering (mode `21`).
pub fn order_grid(doc: &Document, small_first: bool) -> Vec<(usize, usize)> {
    order_contours(doc, 21, small_first)
}

fn seg_properly_intersects(a1: Point, a2: Point, b1: Point, b2: Point) -> bool {
    let o = |p: Point, q: Point, r: Point| -> f64 {
        (q.x - p.x) * (r.y - p.y) - (q.y - p.y) * (r.x - p.x)
    };
    let o1 = o(a1, a2, b1);
    let o2 = o(a1, a2, b2);
    let o3 = o(b1, b2, a1);
    let o4 = o(b1, b2, a2);
    ((o1 > 1e-9 && o2 < -1e-9) || (o1 < -1e-9 && o2 > 1e-9))
        && ((o3 > 1e-9 && o4 < -1e-9) || (o3 < -1e-9 && o4 > 1e-9))
}

fn ring_area_signed(ring: &[Point]) -> f64 {
    let n = ring.len();
    if n < 3 {
        return 0.0;
    }
    0.5 * py312_fsum((0..n).map(|i| {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        a.x * b.y - b.x * a.y
    }))
}

fn offset_ring_outward(ring: &[Point], clearance: f64) -> Vec<Point> {
    if clearance <= 0.0 || ring.len() < 3 {
        return ring.to_vec();
    }
    let mut ccw_ring = ring.to_vec();
    if ring_area_signed(&ccw_ring) < 0.0 {
        ccw_ring.reverse();
    }
    let n = ccw_ring.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let prev = ccw_ring[(i + n - 1) % n];
        let cur = ccw_ring[i];
        let next = ccw_ring[(i + 1) % n];
        let e1 = Point::new(cur.x - prev.x, cur.y - prev.y);
        let e2 = Point::new(next.x - cur.x, next.y - cur.y);
        let l1 = py_vector_norm(e1.x, e1.y).max(1e-12);
        let l2 = py_vector_norm(e2.x, e2.y).max(1e-12);
        let n1 = Point::new(e1.y / l1, -e1.x / l1);
        let n2 = Point::new(e2.y / l2, -e2.x / l2);
        let bx = n1.x + n2.x;
        let by = n1.y + n2.y;
        let bl = py_vector_norm(bx, by);
        if bl < 1e-6 {
            out.push(Point::new(
                cur.x + n1.x * clearance,
                cur.y + n1.y * clearance,
            ));
        } else {
            let ux = bx / bl;
            let uy = by / bl;
            let denom = (ux * n1.x + uy * n1.y).max(0.25);
            let miter = (clearance / denom).min(clearance * 2.5);
            out.push(Point::new(cur.x + ux * miter, cur.y + uy * miter));
        }
    }
    out
}

fn segment_blocked_by_poly(a: Point, b: Point, poly: &[Point]) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    for i in 0..n {
        if seg_properly_intersects(a, b, poly[i], poly[(i + 1) % n]) {
            return true;
        }
    }
    // Check midpoint and two quarter points to detect segments running cleanly inside polygon.
    for t in [0.25_f64, 0.5, 0.75] {
        let m = Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t);
        if point_in_polygon(m, poly) {
            // Confirm not just sitting on an edge
            let on_edge = (0..n).any(|i| point_seg_dist(m, poly[i], poly[(i + 1) % n]) < 1e-5);
            if !on_edge {
                return true;
            }
        }
    }
    false
}

#[derive(Clone, Copy)]
struct HeapEntry {
    cost: f64,
    node: usize,
}

impl PartialEq for HeapEntry {
    fn eq(&self, other: &Self) -> bool {
        self.cost == other.cost && self.node == other.node
    }
}

impl Eq for HeapEntry {}

impl Ord for HeapEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .cost
            .total_cmp(&self.cost)
            .then_with(|| self.node.cmp(&other.node))
    }
}

impl PartialOrd for HeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Visibility-graph obstacle-avoiding rapid move between `start` and `end`.
pub fn route_rapid(start: Point, end: Point, obstacles: &[Contour], clearance: f64) -> Vec<Point> {
    if obstacles.is_empty() || dist_py(start, end) < 1e-9 {
        return vec![start, end];
    }

    let mut raw_polys: Vec<Vec<[f64; 2]>> = Vec::new();
    for obs in obstacles {
        if obs.segments.is_empty() {
            continue;
        }
        let ring = polyline(obs, 0.2);
        if ring.len() < 3 {
            continue;
        }
        let mut grown = if clearance > 0.0 {
            offset_ring_outward(&ring, clearance)
        } else {
            ring.clone()
        };
        if point_in_polygon(start, &grown) || point_in_polygon(end, &grown) {
            // Fall back to un-grown polygon if endpoints lie inside clearance halo.
            grown = ring;
            if point_in_polygon(start, &grown) || point_in_polygon(end, &grown) {
                continue;
            }
        }
        raw_polys.push(grown.into_iter().map(|p| [p.x, p.y]).collect());
    }

    if raw_polys.is_empty() {
        return vec![start, end];
    }

    let unioned = raw_polys.overlay(
        &Vec::<[f64; 2]>::new(),
        OverlayRule::Subject,
        FillRule::NonZero,
    );
    let mut polys: Vec<Vec<Point>> = Vec::new();
    for shape in &unioned {
        for ring in shape {
            let pts: Vec<Point> = ring.iter().map(|p| Point::new(p[0], p[1])).collect();
            if pts.len() >= 3 {
                polys.push(pts);
            }
        }
    }

    if !polys
        .iter()
        .any(|poly| segment_blocked_by_poly(start, end, poly))
    {
        return vec![start, end];
    }

    let mut verts = vec![start, end];
    let pad = dist_py(start, end);
    for poly in &polys {
        let bb = rslaser_model::BBox::from_points(poly.iter().copied());
        let line_bb = rslaser_model::BBox::from_points([start, end]);
        if bb.expand(pad).intersects(line_bb) {
            verts.extend(poly.iter().copied());
        }
    }

    let n = verts.len();
    let mut dist = vec![f64::INFINITY; n];
    let mut prev = vec![usize::MAX; n];
    let mut seen = vec![false; n];
    let mut heap = BinaryHeap::new();
    dist[0] = 0.0;
    heap.push(HeapEntry { cost: 0.0, node: 0 });

    let is_visible = |a: Point, b: Point| -> bool {
        !polys.iter().any(|poly| segment_blocked_by_poly(a, b, poly))
    };

    while let Some(HeapEntry { cost: d, node: u }) = heap.pop() {
        if seen[u] {
            continue;
        }
        seen[u] = true;
        if u == 1 {
            break;
        }
        for v in 0..n {
            if seen[v] || v == u {
                continue;
            }
            let nd = d + dist_py(verts[u], verts[v]);
            if nd < dist[v] && is_visible(verts[u], verts[v]) {
                dist[v] = nd;
                prev[v] = u;
                heap.push(HeapEntry { cost: nd, node: v });
            }
        }
    }

    if prev[1] == usize::MAX {
        return vec![start, end];
    }
    let mut path_idx = vec![1usize];
    while *path_idx.last().unwrap() != 0 {
        path_idx.push(prev[*path_idx.last().unwrap()]);
    }
    path_idx.reverse();
    path_idx.into_iter().map(|i| verts[i]).collect()
}

/// Expose contour bbox helper for siblings.
#[allow(dead_code)]
pub(crate) fn _keep_import(_c: &Contour) -> rslaser_model::BBox {
    contour_bbox(_c)
}
