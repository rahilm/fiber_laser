//! `CADModule` cutting order dispatcher (`0x1003f010`), ring sort, and start-point selection.
//!
//! Ported operation-for-operation from `rebuild/rslaser/parity_ports/cadmodule/ordering.py`
//! and `rebuild/rslaser/_native/_ring.c`.

use crate::cpython_math::py_vector_norm;
pub use crate::msvc_rand::MsvcRand;
use rslaser_geom::contour::{seg_tangent, stored_length};
use rslaser_geom::curves::{glyph_segments, segments_bbox};
use rslaser_model::{BBox, Contour, GlyphKind, Point, Segment, py312_fsum};

pub const LOCAL_ACCEPT: f64 = 0.95;
pub const SORT_APPROX_EPS: f64 = 1e-8;
pub const SORT_SEG_EPS: f64 = 1e-5;
pub const SORT_SMALL_FRAC: f64 = 0.15;
pub const SORT_SMALL_AVG: f64 = 0.35;
pub const SORT_BIG: f64 = 999_999_999.0;
pub const LENGTH_TIE_EPS: f64 = 1e-9;

/// Element record of the `0x1003d300` sorter (`SortElem`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SortElem {
    pub index: usize,
    pub bbox: [f64; 4],
    pub closed: bool,
    pub start: Point,
    pub end: Point,
    pub reversed: bool,
}

impl SortElem {
    #[inline]
    pub fn exit(&self) -> Point {
        if self.closed { self.start } else { self.end }
    }
}

/// `0x1003b470`: approximate Euclidean distance used by open-contour NN search.
#[inline]
pub fn approx_hypot(dx: f64, dy: f64) -> f64 {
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

/// `0x1003b800`: point-to-segment distance.
#[inline]
pub fn point_seg_dist(p: Point, a: Point, b: Point) -> f64 {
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

#[inline]
fn strictly_contains(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[0] && a[1] < b[1] && a[2] > b[2] && a[3] > b[3]
}

fn contour_bbox_arr(c: &Contour) -> [f64; 4] {
    let bb: BBox = segments_bbox(&c.segments);
    [bb.min.x, bb.min.y, bb.max.x, bb.max.y]
}

fn elem_from_contour(index: usize, c: &Contour) -> SortElem {
    let bbox = contour_bbox_arr(c);
    let start = c.segments.first().map_or(Point::origin(), Segment::start);
    let end = if c.closed {
        Point::origin()
    } else {
        c.segments.last().map_or(start, Segment::end)
    };
    SortElem {
        index,
        bbox,
        closed: c.closed,
        start,
        end,
        reversed: false,
    }
}

fn split_small(elems: &[SortElem]) -> (Vec<SortElem>, Vec<SortElem>) {
    let n = elems.len();
    if n < 1 {
        return (Vec::new(), elems.to_vec());
    }
    let nf = n as f64;
    let aw = py312_fsum(elems.iter().map(|e| e.bbox[2] - e.bbox[0])) / nf;
    let ah = py312_fsum(elems.iter().map(|e| e.bbox[3] - e.bbox[1])) / nf;
    let gx0 = elems
        .iter()
        .map(|e| e.bbox[0])
        .fold(f64::INFINITY, f64::min);
    let gy0 = elems
        .iter()
        .map(|e| e.bbox[1])
        .fold(f64::INFINITY, f64::min);
    let gx1 = elems
        .iter()
        .map(|e| e.bbox[2])
        .fold(f64::NEG_INFINITY, f64::max);
    let gy1 = elems
        .iter()
        .map(|e| e.bbox[3])
        .fold(f64::NEG_INFINITY, f64::max);
    let tw = ((gx1 - gx0) * SORT_SMALL_FRAC).max(aw * SORT_SMALL_AVG);
    let th = ((gy1 - gy0) * SORT_SMALL_FRAC).max(ah * SORT_SMALL_AVG);
    let mut small = Vec::new();
    let mut large = Vec::new();
    for &e in elems {
        if tw <= e.bbox[2] - e.bbox[0] || th <= e.bbox[3] - e.bbox[1] {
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
    for k in (1..route.len()).rev() {
        let a = route[k - 1].exit();
        let b = route[k].start;
        let mx = (b.x + a.x) * 0.5;
        let my = (b.y + a.y) * 0.5;
        if (p.x - mx).abs() - (b.x - mx).abs() < best && (p.y - my).abs() - (b.y - my).abs() < best
        {
            let d = point_seg_dist(p, a, b);
            if d < best {
                best = d;
                pos = k;
            }
        }
    }
    pos.max(floor)
}

/// Statement-level port of `0x1003d300` over [`SortElem`] slices.
pub fn local_optimal_sort_elems(
    elems: &[SortElem],
    small_first: bool,
    fix_first: bool,
    seed: u32,
) -> Vec<SortElem> {
    let n = elems.len();
    if n < 4 {
        return elems.to_vec();
    }
    let mut work: Vec<SortElem> = if fix_first {
        elems[1..].to_vec()
    } else {
        elems.to_vec()
    };
    let mut small: Vec<SortElem> = Vec::new();
    if small_first {
        let (s, l) = split_small(&work);
        small = s;
        work = l;
    }
    let mut route: Vec<SortElem> = Vec::with_capacity(n);
    let mut floor = 0usize;
    if fix_first {
        route.push(elems[0]);
        floor = 1;
    }
    if !small.is_empty() {
        route.push(small[0]);
    }
    for &sk in small.iter().skip(1) {
        let p = sk.start;
        let best = point_seg_dist(p, route[0].exit(), route.last().unwrap().start);
        let pos = cheapest_pos(&route, p, best, floor);
        route.insert(pos, sk);
    }
    floor += small.len();
    let mut rng = MsvcRand::new(seed);
    let mut picks: Vec<SortElem> = Vec::new();
    let mut opens: Vec<SortElem> = Vec::new();
    for e in work {
        if !e.closed {
            opens.push(e);
        } else {
            let idx = (rng.rand() as usize) % (picks.len() + 1);
            picks.insert(idx, e);
        }
    }
    let mut used = vec![false; opens.len()];
    let mut start_i = 0usize;
    if route.is_empty() && !opens.is_empty() {
        route.push(opens[0]);
        used[0] = true;
        start_i = 1;
    }
    for _ in start_i..opens.len() {
        let cur = route.last().unwrap().exit();
        let mut best = SORT_BIG;
        let mut pick: isize = -1;
        let mut rev = false;
        for (j, e) in opens.iter().enumerate() {
            if used[j] {
                continue;
            }
            let mut d1 = approx_hypot(e.start.x - cur.x, e.start.y - cur.y);
            let d2 = approx_hypot(e.exit().x - cur.x, e.exit().y - cur.y);
            let r = d2 < d1;
            if r {
                d1 = d2;
            }
            if d1 < best {
                best = d1;
                pick = j as isize;
                rev = r;
            }
        }
        if pick >= 0 {
            let pj = pick as usize;
            let mut e = opens[pj];
            if rev && !e.closed {
                std::mem::swap(&mut e.start, &mut e.end);
                e.reversed = !e.reversed;
            }
            route.push(e);
            used[pj] = true;
        }
    }
    let mut k0 = 0usize;
    if route.is_empty() && !picks.is_empty() {
        route.push(picks[0]);
        k0 = 1;
    }
    for &e in picks.iter().skip(k0) {
        let p = e.start;
        let best = point_seg_dist(p, route.last().unwrap().exit(), route[0].start);
        let pos = cheapest_pos(&route, p, best, floor);
        route.insert(pos, e);
    }
    let dist =
        |a: &SortElem, b: &SortElem| py_vector_norm(b.start.x - a.start.x, b.start.y - a.start.y);
    let mut longest = dist(route.last().unwrap(), &route[0]);
    let mut total = longest;
    let mut old = 0.0;
    let mut kmax: isize = -1;
    for i in (1..n).rev() {
        let e = dist(&route[i - 1], &route[i]);
        if longest < e {
            kmax = i as isize;
            longest = e;
        }
        total += e;
        old += dist(&elems[i - 1], &elems[i]);
    }
    if kmax >= 0 && !fix_first && small.is_empty() {
        route.rotate_left(kmax as usize);
    }
    if total - longest < old * LOCAL_ACCEPT {
        route
    } else {
        elems.to_vec()
    }
}

/// Faithful container-last inner-before-outer topological reordering on `(index, bbox)` pairs.
pub fn containers_last_bboxes(items: &[([f64; 4], usize)]) -> Vec<usize> {
    let mut seq: Vec<([f64; 4], usize)> = items.to_vec();
    for c in (1..seq.len()).rev() {
        let mut cand = c;
        for j in (0..c).rev() {
            if strictly_contains(seq[j].0, seq[cand].0) {
                cand = j;
            }
        }
        if cand != c {
            let item = seq.remove(cand);
            seq.insert(c, item);
        }
    }
    seq.into_iter().map(|(_, idx)| idx).collect()
}

/// Build containment tree over contours (strict bbox containment, smallest parent wins).
fn build_tree(bboxes: &[[f64; 4]]) -> Vec<Option<usize>> {
    let n = bboxes.len();
    let areas: Vec<f64> = bboxes
        .iter()
        .map(|b| (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0))
        .collect();
    let mut parents = vec![None; n];
    for i in 0..n {
        let mut best: Option<usize> = None;
        for j in 0..n {
            if i == j {
                continue;
            }
            if strictly_contains(bboxes[j], bboxes[i]) {
                if best.is_none_or(|b| areas[j] < areas[b]) {
                    best = Some(j);
                }
            }
        }
        parents[i] = best;
    }
    parents
}

/// Import-time contour sorting (`import_sort`) supporting modes 0..=7.
pub fn import_sort(contours: &[Contour], mode: i32, small_first: bool) -> Vec<usize> {
    let n = contours.len();
    if n <= 1 {
        return (0..n).collect();
    }
    let bboxes: Vec<[f64; 4]> = contours.iter().map(contour_bbox_arr).collect();
    match mode {
        6 => return ring_sort_bboxes(&bboxes, true),
        7 => return ring_sort_bboxes(&bboxes, false),
        _ => {}
    }
    let parents = build_tree(&bboxes);
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut roots: Vec<usize> = Vec::new();
    for (i, &p) in parents.iter().enumerate() {
        match p {
            Some(pi) => children[pi].push(i),
            None => roots.push(i),
        }
    }

    fn sort_level(
        mut kids: Vec<usize>,
        children: &mut [Vec<usize>],
        contours: &[Contour],
        bboxes: &[[f64; 4]],
        mode: i32,
        small_first: bool,
    ) -> Vec<usize> {
        kids.sort_unstable();
        for &ch in &kids {
            let sub = std::mem::take(&mut children[ch]);
            children[ch] = sort_level(sub, children, contours, bboxes, mode, small_first);
        }
        if kids.is_empty() {
            return kids;
        }
        let sorted = match mode {
            1 => {
                kids.sort_by(|&a, &b| bboxes[a][0].total_cmp(&bboxes[b][0]));
                kids
            }
            2 => {
                kids.sort_by(|&a, &b| bboxes[b][0].total_cmp(&bboxes[a][0]));
                kids
            }
            3 => {
                kids.sort_by(|&a, &b| bboxes[a][1].total_cmp(&bboxes[b][1]));
                kids
            }
            4 => {
                kids.sort_by(|&a, &b| bboxes[b][1].total_cmp(&bboxes[a][1]));
                kids
            }
            5 => {
                let elems: Vec<SortElem> = kids
                    .iter()
                    .enumerate()
                    .map(|(local_i, &gi)| elem_from_contour(local_i, &contours[gi]))
                    .collect();
                let res = local_optimal_sort_elems(&elems, small_first, false, 0);
                res.into_iter().map(|e| kids[e.index]).collect()
            }
            _ => kids,
        };
        let pairs: Vec<([f64; 4], usize)> = sorted.iter().map(|&i| (bboxes[i], i)).collect();
        containers_last_bboxes(&pairs)
    }

    let ordered_roots = sort_level(roots, &mut children, contours, &bboxes, mode, small_first);
    let mut out = Vec::with_capacity(n);
    fn flatten(kids: &[usize], children: &[Vec<usize>], out: &mut Vec<usize>) {
        for &ch in kids {
            flatten(&children[ch], children, out);
            out.push(ch);
        }
    }
    flatten(&ordered_roots, &children, &mut out);
    out
}

/// Local optimal element ordering (`FUN_10071f80` / `local_optimal_elems`).
pub fn local_optimal_elems(contours: &[Contour], start: Point) -> Vec<usize> {
    let n = contours.len();
    if n < 4 {
        return (0..n).collect();
    }
    let mut elems: Vec<SortElem> = contours
        .iter()
        .enumerate()
        .map(|(i, c)| elem_from_contour(i, c))
        .collect();
    // Pick nearest contour to `start` as anchor if requested by shifting it first.
    let anchor = elems
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            let da = py_vector_norm(a.start.x - start.x, a.start.y - start.y);
            let db = py_vector_norm(b.start.x - start.x, b.start.y - start.y);
            da.total_cmp(&db)
        })
        .map(|(i, _)| i)
        .unwrap_or(0);
    if anchor != 0 {
        elems.swap(0, anchor);
    }
    local_optimal_sort_elems(&elems, false, true, 0)
        .into_iter()
        .map(|e| e.index)
        .collect()
}

/// Faithful container-last inner-before-outer topological reordering.
pub fn containers_last_faithful(contours: &[Contour], order: &[usize]) -> Vec<usize> {
    let pairs: Vec<([f64; 4], usize)> = order
        .iter()
        .map(|&idx| (contour_bbox_arr(&contours[idx]), idx))
        .collect();
    containers_last_bboxes(&pairs)
}

/// `CRingSort` (`0x1003f690` / `_ring.c`) over raw bboxes `[x0, y0, x1, y1]`.
pub fn ring_sort_bboxes(bboxes: &[[f64; 4]], inside_out: bool) -> Vec<usize> {
    let n = bboxes.len();
    if n < 2 {
        return (0..n).collect();
    }
    let centers: Vec<[f64; 2]> = bboxes
        .iter()
        .map(|b| [(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0])
        .collect();
    let x0 = bboxes.iter().map(|b| b[0]).fold(f64::INFINITY, f64::min);
    let y0 = bboxes.iter().map(|b| b[1]).fold(f64::INFINITY, f64::min);
    let x1 = bboxes
        .iter()
        .map(|b| b[2])
        .fold(f64::NEG_INFINITY, f64::max);
    let y1 = bboxes
        .iter()
        .map(|b| b[3])
        .fold(f64::NEG_INFINITY, f64::max);
    let tol = 0.1 * (((x1 - x0) * (y1 - y0)).max(1e-12) / (n as f64)).sqrt();
    let mut rx = x0 - 1.0;
    let mut ry = y0;
    let mut idx: Vec<usize> = (0..n).collect();
    let mut out = Vec::with_capacity(n);
    while !idx.is_empty() {
        let last = idx[idx.len() - 1];
        let mut vx = centers[last][0] - rx;
        let mut vy = centers[last][1] - ry;
        let mut pick = last;
        if !(vx.abs() < tol && vy.abs() < tol) {
            for ii in (0..idx.len() - 1).rev() {
                let i = idx[ii];
                let wx = centers[i][0] - rx;
                let wy = centers[i][1] - ry;
                if wx.abs() < tol && wy.abs() < tol {
                    pick = i;
                    break;
                }
                let nw = py_vector_norm(wx, wy);
                let nv = py_vector_norm(vx, vy);
                if nw < 1e-12 || nv < 1e-12 {
                    continue;
                }
                let sn = (vx * wy - vy * wx) / (nw * nv);
                let upd = if sn <= -0.1 {
                    true
                } else if sn.abs() < 0.1 && nw < (1.0 - 4.0 * sn.abs()) * nv {
                    true
                } else {
                    false
                };
                if upd {
                    vx = wx;
                    vy = wy;
                    pick = i;
                    if vx.abs() < tol && vy.abs() < tol {
                        break;
                    }
                }
            }
        }
        out.push(pick);
        if let Some(pos) = idx.iter().position(|&x| x == pick) {
            idx.remove(pos);
        }
        rx = centers[pick][0];
        ry = centers[pick][1];
    }
    if inside_out {
        out.reverse();
    }
    out
}

/// Concentric / bounding-ring ordering (`ring_sort`).
pub fn ring_sort(contours: &[Contour], seed: u32) -> Vec<usize> {
    let bboxes: Vec<[f64; 4]> = contours.iter().map(contour_bbox_arr).collect();
    ring_sort_bboxes(&bboxes, seed == 6 || seed == 1)
}

fn contour_glyph_groups(c: &Contour) -> Vec<(GlyphKind, Vec<Segment>)> {
    if let Some(src) = c.source_glyphs() {
        let lone_point = src.len() == 1 && src[0].kind == GlyphKind::Point;
        let mut groups = Vec::with_capacity(src.len());
        let mut i = 0usize;
        let mut ok = true;
        for g in src {
            let mut segs = glyph_segments(g);
            if !lone_point {
                segs.retain(|s| s.length() > 1e-12 || matches!(s, Segment::Arc(_)));
            }
            let n = segs.len();
            if n == 0 || i + n > c.segments.len() {
                ok = false;
                break;
            }
            groups.push((g.kind, c.segments[i..i + n].to_vec()));
            i += n;
        }
        if ok && i == c.segments.len() {
            return groups;
        }
    }
    c.segments
        .iter()
        .map(|&s| match s {
            Segment::Line(_) => (GlyphKind::Line, vec![s]),
            Segment::Arc(a) => {
                if py_vector_norm(a.start.x - a.end.x, a.start.y - a.end.y) < 1e-9 {
                    (GlyphKind::Circle, vec![s])
                } else {
                    (GlyphKind::Arc, vec![s])
                }
            }
        })
        .collect()
}

fn long_side_start(c: &Contour, lead_len: f64) -> f64 {
    let glys = contour_glyph_groups(c);
    if glys.is_empty() {
        return 0.0;
    }
    let lens: Vec<f64> = glys
        .iter()
        .map(|(_, segs)| py312_fsum(segs.iter().map(Segment::length)))
        .collect();
    let mut pick: Option<usize> = None;
    let mut best = 0usize;
    for (i, (kind, _)) in glys.iter().enumerate() {
        if 2.0 * lead_len < lens[i] && *kind == GlyphKind::Line {
            pick = Some(i);
            break;
        }
        if lens[best] < lens[i] - LENGTH_TIE_EPS {
            best = i;
        }
    }
    let pick = pick.unwrap_or(best);
    let before = py312_fsum(lens[..pick].iter().copied());
    let (kind, ref segs) = glys[pick];
    let inside = match kind {
        GlyphKind::Circle => 0.0,
        GlyphKind::LwPoly => {
            let sl: Vec<f64> = segs.iter().map(Segment::length).collect();
            let mut k = 0usize;
            for j in 1..sl.len() {
                if sl[k] < sl[j] - LENGTH_TIE_EPS {
                    k = j;
                }
            }
            py312_fsum(sl[..k].iter().copied()) + sl[k] / 2.0
        }
        _ => lens[pick] / 2.0,
    };
    before + inside
}

fn walk_to_dist(c: &Contour, walk: f64) -> f64 {
    let ls = stored_length(c);
    let l = c.length();
    if ls > 0.0 { walk / ls * l } else { walk }
}

/// Choose contour start parameter in arc-length mm (`0x10071f80`).
pub fn choose_start(contour: &Contour, mode: i32, percent: f64, _prev: Option<Point>) -> f64 {
    choose_start_with_lead(contour, mode, 2.0, percent)
}

/// Full `choose_start(contour, mode, lead_len, percent)` matching `ordering.py`.
pub fn choose_start_with_lead(contour: &Contour, mode: i32, lead_len: f64, percent: f64) -> f64 {
    if !contour.closed || contour.segments.is_empty() || mode == 3 {
        return 0.0;
    }
    if mode == 2 {
        return (percent * 0.01).rem_euclid(1.0) * contour.length();
    }
    if mode == 1 {
        let mut acc = 0.0;
        let n = contour.segments.len();
        for i in 0..n {
            let prev = if i == 0 { n - 1 } else { i - 1 };
            let t0 = seg_tangent(&contour.segments[prev], 1.0);
            let t1 = seg_tangent(&contour.segments[i], 0.0);
            if (t0.x * t1.y - t0.y * t1.x).abs() > 0.01745 || (t0.x * t1.x + t0.y * t1.y) < 0.0 {
                return walk_to_dist(contour, acc);
            }
            acc += contour.segments[i].length();
        }
        return 0.0;
    }
    if lead_len < 0.1 {
        return 0.0;
    }
    walk_to_dist(contour, long_side_start(contour, lead_len))
}
