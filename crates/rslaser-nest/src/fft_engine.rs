//! Pure-Rust `realfft` + `rustfft` 2D cross-correlation bottom-left-fill (BLF) nester
//! with an active-edge-table scanline polygon rasterizer, rotation/mirror constraints,
//! part-in-part hole masks, and exact geometric slide compaction.

use crate::model::{
    NestError, NestExecutionConfig, NestGravity, NestOptions, NestPart, NestProgress, NestResult,
    NestSheet, Placement, SheetLayout,
};
use crate::shapes::{
    IoShapes, ensure_ccw_ring, offset_io_shapes, parts_to_io_shapes, shapes_area, shapes_bbox,
    shapes_centroid, sheet_io_shapes, transform_io_shapes,
};
use geo::{Contains, Coord, Distance, Euclidean, LineString, MultiPolygon, Polygon};
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::overlay::FloatOverlay;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use rustfft::Fft;
use rustfft::FftPlanner;
use rustfft::num_complex::Complex32;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

const MAX_GRID_CELLS: usize = 512 * 512;

/// Smallest `2^a * 3^b * 5^c >= n` for fast FFT lengths.
fn good_fft_size(n: usize) -> usize {
    let n = n.max(2);
    let mut best = n.next_power_of_two();
    let mut a = 1usize;
    while a < 2 * n {
        let mut b = a;
        while b < 2 * n {
            let mut c = b;
            while c < n {
                c = c.saturating_mul(5);
                if c == 0 {
                    break;
                }
            }
            if c >= n && c < best {
                best = c;
            }
            b = match b.checked_mul(3) {
                Some(v) => v,
                None => break,
            };
        }
        a = match a.checked_mul(2) {
            Some(v) => v,
            None => break,
        };
    }
    best
}

/// Reusable 2D real-to-complex FFT planner backed by `realfft` (rows) and `rustfft` (cols).
struct Rfft2d {
    h: usize,
    w: usize,
    wc: usize,
    r2c: Arc<dyn RealToComplex<f32>>,
    c2r: Arc<dyn ComplexToReal<f32>>,
    col_fwd: Arc<dyn Fft<f32>>,
    col_inv: Arc<dyn Fft<f32>>,
    row_real_buf: Vec<f32>,
    row_spec_buf: Vec<Complex32>,
    col_buf: Vec<Complex32>,
    col_scratch: Vec<Complex32>,
    r2c_scratch: Vec<Complex32>,
    c2r_scratch: Vec<Complex32>,
}

impl Rfft2d {
    fn new(h: usize, w: usize) -> Self {
        let mut rplanner = RealFftPlanner::<f32>::new();
        let r2c = rplanner.plan_fft_forward(w);
        let c2r = rplanner.plan_fft_inverse(w);
        let r2c_scratch = r2c.make_scratch_vec();
        let c2r_scratch = c2r.make_scratch_vec();

        let mut cplanner = FftPlanner::<f32>::new();
        let col_fwd = cplanner.plan_fft_forward(h);
        let col_inv = cplanner.plan_fft_inverse(h);
        let scratch_len = col_fwd
            .get_inplace_scratch_len()
            .max(col_inv.get_inplace_scratch_len());

        Self {
            h,
            w,
            wc: w / 2 + 1,
            r2c,
            c2r,
            col_fwd,
            col_inv,
            row_real_buf: vec![0.0; w],
            row_spec_buf: vec![Complex32::new(0.0, 0.0); w / 2 + 1],
            col_buf: vec![Complex32::new(0.0, 0.0); h],
            col_scratch: vec![Complex32::new(0.0, 0.0); scratch_len],
            r2c_scratch,
            c2r_scratch,
        }
    }

    fn forward(&mut self, real: &[f32], out: &mut [Complex32]) {
        debug_assert_eq!(real.len(), self.h * self.w);
        debug_assert_eq!(out.len(), self.h * self.wc);
        for r in 0..self.h {
            self.row_real_buf
                .copy_from_slice(&real[r * self.w..(r + 1) * self.w]);
            let dst = &mut out[r * self.wc..(r + 1) * self.wc];
            self.r2c
                .process_with_scratch(&mut self.row_real_buf, dst, &mut self.r2c_scratch)
                .expect("realfft forward");
        }
        for c in 0..self.wc {
            for r in 0..self.h {
                self.col_buf[r] = out[r * self.wc + c];
            }
            self.col_fwd
                .process_with_scratch(&mut self.col_buf, &mut self.col_scratch);
            for r in 0..self.h {
                out[r * self.wc + c] = self.col_buf[r];
            }
        }
    }

    fn inverse(&mut self, spec: &[Complex32], work: &mut [Complex32], out: &mut [f32]) {
        debug_assert_eq!(spec.len(), self.h * self.wc);
        debug_assert_eq!(work.len(), self.h * self.wc);
        debug_assert_eq!(out.len(), self.h * self.w);
        work.copy_from_slice(spec);
        for c in 0..self.wc {
            for r in 0..self.h {
                self.col_buf[r] = work[r * self.wc + c];
            }
            self.col_inv
                .process_with_scratch(&mut self.col_buf, &mut self.col_scratch);
            for r in 0..self.h {
                work[r * self.wc + c] = self.col_buf[r];
            }
        }
        let scale = 1.0 / ((self.h * self.w) as f32);
        let even_w = (self.w & 1) == 0;
        let last_c = self.wc - 1;
        for r in 0..self.h {
            self.row_spec_buf
                .copy_from_slice(&work[r * self.wc..(r + 1) * self.wc]);
            // `realfft` requires DC and (for even N) Nyquist bins to have zero imaginary part.
            self.row_spec_buf[0].im = 0.0;
            if even_w {
                self.row_spec_buf[last_c].im = 0.0;
            }
            let dst = &mut out[r * self.w..(r + 1) * self.w];
            self.c2r
                .process_with_scratch(&mut self.row_spec_buf, dst, &mut self.c2r_scratch)
                .expect("realfft inverse");
            for v in dst.iter_mut() {
                *v *= scale;
            }
        }
    }

    /// Cross-correlation `corr[i, j] = sum A[i+di, j+dj] * B[di, dj]` given `FFT(A)` and `conj(FFT(B))`.
    fn cross_correlate(
        &mut self,
        a_fft: &[Complex32],
        b_conj_fft: &[Complex32],
        prod_buf: &mut [Complex32],
        work_buf: &mut [Complex32],
        out: &mut [f32],
    ) {
        for (p, (&a, &bc)) in prod_buf.iter_mut().zip(a_fft.iter().zip(b_conj_fft.iter())) {
            *p = a * bc;
        }
        self.inverse(prod_buf, work_buf, out);
    }
}

/// Active-edge-table scanline polygon rasterizer (even-odd fill over all rings of `shapes`).
/// Writes `1` into `dst` (row-major `h × w`) for every cell whose center `(x0 + (j+0.5)*res, y0 + (i+0.5)*res)`
/// lies inside `shapes`. If `invert` is true, writes `1` outside and `0` inside.
fn rasterize_shapes_scanline(
    shapes: &IoShapes,
    x0: f64,
    y0: f64,
    res: f64,
    w: usize,
    h: usize,
    dst: &mut [f32],
    invert: bool,
) {
    debug_assert_eq!(dst.len(), w * h);
    if invert {
        dst.fill(1.0);
    } else {
        dst.fill(0.0);
    }
    if shapes.is_empty() {
        return;
    }

    #[derive(Clone, Copy)]
    struct Edge {
        y_min: f64,
        y_max: f64,
        x_at_min: f64,
        inv_slope: f64,
    }

    let mut edges: Vec<Edge> = Vec::new();
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for shape in shapes {
        for ring in shape {
            let n = ring.len();
            if n < 3 {
                continue;
            }
            for i in 0..n {
                let a = ring[i];
                let b = ring[(i + 1) % n];
                if (a[1] - b[1]).abs() <= 1e-12 {
                    continue;
                }
                let (lo, hi) = if a[1] < b[1] { (a, b) } else { (b, a) };
                min_y = min_y.min(lo[1]);
                max_y = max_y.max(hi[1]);
                edges.push(Edge {
                    y_min: lo[1],
                    y_max: hi[1],
                    x_at_min: lo[0],
                    inv_slope: (hi[0] - lo[0]) / (hi[1] - lo[1]),
                });
            }
        }
    }
    if edges.is_empty() {
        return;
    }
    edges.sort_by(|a, b| a.y_min.total_cmp(&b.y_min));

    let r_start = (((min_y - y0) / res - 0.5).floor().max(0.0)) as usize;
    let r_end = (((max_y - y0) / res - 0.5).ceil().max(0.0) as usize).min(h.saturating_sub(1));
    let mut xs: Vec<f64> = Vec::with_capacity(16);
    let fill_val = if invert { 0.0 } else { 1.0 };

    for row in r_start..=r_end {
        let cy = y0 + (row as f64 + 0.5) * res;
        xs.clear();
        for e in &edges {
            if e.y_min > cy {
                break;
            }
            if cy < e.y_max {
                xs.push(e.x_at_min + (cy - e.y_min) * e.inv_slope);
            }
        }
        if xs.len() < 2 {
            continue;
        }
        xs.sort_by(f64::total_cmp);
        let row_off = row * w;
        let mut k = 0usize;
        while k + 1 < xs.len() {
            let x_l = xs[k];
            let x_r = xs[k + 1];
            let c0 = ((x_l - x0) / res - 0.5).ceil().max(0.0) as usize;
            let c1_f = ((x_r - x0) / res - 0.5).floor();
            if c1_f >= 0.0 {
                let c1 = (c1_f as usize).min(w - 1);
                if c0 <= c1 && c0 < w {
                    for col in c0..=c1 {
                        let cx = x0 + (col as f64 + 0.5) * res;
                        if cx >= x_l && cx <= x_r {
                            dst[row_off + col] = fill_val;
                        }
                    }
                }
            }
            k += 2;
        }
    }
}

/// Convert `IoShapes` into a `geo::MultiPolygon<f64>` for exact containment & distance compaction.
fn to_geo_mp(shapes: &IoShapes) -> MultiPolygon<f64> {
    let polys = shapes
        .iter()
        .filter(|s| !s.is_empty() && s[0].len() >= 3)
        .map(|s| {
            let ext = LineString::from(
                s[0].iter()
                    .map(|p| Coord { x: p[0], y: p[1] })
                    .collect::<Vec<_>>(),
            );
            let ints = s[1..]
                .iter()
                .filter(|h| h.len() >= 3)
                .map(|h| {
                    LineString::from(
                        h.iter()
                            .map(|p| Coord { x: p[0], y: p[1] })
                            .collect::<Vec<_>>(),
                    )
                })
                .collect();
            Polygon::new(ext, ints)
        })
        .collect();
    MultiPolygon::new(polys)
}

/// Fill interior holes of `IoShapes` so only outer boundaries block placement.
fn fill_holes(shapes: &IoShapes) -> IoShapes {
    shapes
        .iter()
        .filter(|s| !s.is_empty() && s[0].len() >= 3)
        .map(|s| vec![ensure_ccw_ring(s[0].clone())])
        .collect()
}

struct OrientData {
    angle_deg: f64,
    mirrored: bool,
    geom: IoShapes,
    ox: f64,
    oy: f64,
    mw: usize,
    mh: usize,
    bx0: usize,
    by0: usize,
    body_w: usize,
    body_h: usize,
    fit_conj_fft: Vec<Complex32>,
    body_conj_fft: Vec<Complex32>,
}

struct PreparedPart {
    id: usize,
    priority: i32,
    area: f64,
    quantity: usize,
    max_quantity: usize,
    allow_in_hole: bool,
    origin: (f64, f64),
    base_shapes: IoShapes,
    orients: Vec<(f64, bool)>,
}

struct SheetState {
    full_area: f64,
    usable_geo: MultiPolygon<f64>,
    res: f64,
    x0: f64,
    y0: f64,
    w: usize,
    h: usize,
    occ_holes: Vec<f32>,
    occ_filled: Vec<f32>,
    placed_exact: Vec<(MultiPolygon<f64>, IoShapes, [f64; 4])>,
    used_area: f64,
    dead: BTreeSet<usize>,
    layout: SheetLayout,
}

fn prepare_orient(
    base_shapes: &IoShapes,
    angle_deg: f64,
    mirrored: bool,
    spacing: f64,
    res: f64,
    sheet_h: usize,
    sheet_w: usize,
    fft: &mut Rfft2d,
) -> Option<OrientData> {
    let g = transform_io_shapes(base_shapes, angle_deg, mirrored, 0.0, 0.0);
    let bb = shapes_bbox(&g)?;
    let h_pad = res * std::f64::consts::FRAC_1_SQRT_2 * 1.001;
    let reach = spacing.max(0.0) + h_pad;
    let pad = (reach / res).ceil() as usize + 1;
    let ox = (bb[0] / res).floor() * res - (pad as f64) * res;
    let oy = (bb[1] / res).floor() * res - (pad as f64) * res;
    let mw = ((bb[2] - ox) / res).ceil() as usize + pad + 1;
    let mh = ((bb[3] - oy) / res).ceil() as usize + pad + 1;
    if mw == 0 || mh == 0 || mw > sheet_w || mh > sheet_h {
        return None;
    }

    let fit_shapes = offset_io_shapes(&g, reach, true);
    let body_shapes = offset_io_shapes(&g, h_pad, true);

    let mut fit_mask = vec![0.0f32; mh * mw];
    let mut body_mask = vec![0.0f32; mh * mw];
    rasterize_shapes_scanline(&fit_shapes, ox, oy, res, mw, mh, &mut fit_mask, false);
    rasterize_shapes_scanline(&body_shapes, ox, oy, res, mw, mh, &mut body_mask, false);

    let mut bx0 = mw;
    let mut bx1 = 0usize;
    let mut by0 = mh;
    let mut by1 = 0usize;
    let mut any_body = false;
    for r in 0..mh {
        for c in 0..mw {
            if body_mask[r * mw + c] > 0.5 {
                any_body = true;
                bx0 = bx0.min(c);
                bx1 = bx1.max(c);
                by0 = by0.min(r);
                by1 = by1.max(r);
            }
        }
    }
    if !any_body {
        return None;
    }

    let mut padded = vec![0.0f32; sheet_h * sheet_w];
    for r in 0..mh {
        padded[r * sheet_w..r * sheet_w + mw].copy_from_slice(&fit_mask[r * mw..(r + 1) * mw]);
    }
    let mut fit_conj_fft = vec![Complex32::new(0.0, 0.0); sheet_h * fft.wc];
    fft.forward(&padded, &mut fit_conj_fft);
    for v in &mut fit_conj_fft {
        *v = v.conj();
    }

    padded.fill(0.0);
    for r in 0..mh {
        padded[r * sheet_w..r * sheet_w + mw].copy_from_slice(&body_mask[r * mw..(r + 1) * mw]);
    }
    let mut body_conj_fft = vec![Complex32::new(0.0, 0.0); sheet_h * fft.wc];
    fft.forward(&padded, &mut body_conj_fft);
    for v in &mut body_conj_fft {
        *v = v.conj();
    }

    Some(OrientData {
        angle_deg,
        mirrored,
        geom: g,
        ox,
        oy,
        mw,
        mh,
        bx0,
        by0,
        body_w: bx1 - bx0 + 1,
        body_h: by1 - by0 + 1,
        fit_conj_fft,
        body_conj_fft,
    })
}

/// Check exact containment in `usable_geo` and pairwise separation `>= spacing`.
fn exact_feasible(
    s: &SheetState,
    shapes: &IoShapes,
    g: &MultiPolygon<f64>,
    gb: [f64; 4],
    spacing: f64,
) -> bool {
    if !s.usable_geo.contains(g) {
        return false;
    }
    let tol = 1e-3;
    for (other, other_shapes, ob) in &s.placed_exact {
        if ob[0] > gb[2] + spacing
            || ob[2] < gb[0] - spacing
            || ob[1] > gb[3] + spacing
            || ob[3] < gb[1] - spacing
        {
            continue;
        }
        let d = Euclidean.distance(other, g);
        if spacing > 1e-6 {
            if d < spacing - tol {
                return false;
            }
        } else if d <= 1e-9 {
            let inter = FloatOverlay::<[f64; 2], i64>::from_subj_and_clip(other_shapes, shapes)
                .overlay(OverlayRule::Intersect, FillRule::EvenOdd);
            if shapes_area(&inter) > 1e-6 {
                return false;
            }
        }
    }
    true
}

/// Exact halving compaction slide along the gravity axes.
fn compact_exact(
    s: &SheetState,
    shapes: &IoShapes,
    mut tx: f64,
    mut ty: f64,
    spacing: f64,
    gravity: NestGravity,
) -> (IoShapes, f64, f64) {
    let mut cur = transform_io_shapes(shapes, 0.0, false, tx, ty);
    let min_step = if spacing <= 1e-6 {
        1e-2
    } else {
        (s.res / 32.0).max(1e-2)
    };
    let axes = match gravity {
        NestGravity::Left | NestGravity::Auto => [(0.0, -1.0), (-1.0, 0.0)],
        NestGravity::Bottom => [(-1.0, 0.0), (0.0, -1.0)],
        NestGravity::Right => [(0.0, -1.0), (1.0, 0.0)],
        NestGravity::Top => [(-1.0, 0.0), (0.0, 1.0)],
    };
    for _ in 0..2 {
        let mut moved = false;
        for (dx, dy) in axes {
            let mut step = 1.5 * s.res;
            while step > min_step {
                let ntx = tx + dx * step;
                let nty = ty + dy * step;
                let cand = transform_io_shapes(shapes, 0.0, false, ntx, nty);
                let Some(cb) = shapes_bbox(&cand) else {
                    break;
                };
                let cg = to_geo_mp(&cand);
                if exact_feasible(s, &cand, &cg, cb, spacing) {
                    cur = cand;
                    tx = ntx;
                    ty = nty;
                    moved = true;
                } else {
                    step *= 0.5;
                }
            }
        }
        if !moved {
            break;
        }
    }
    (cur, tx, ty)
}

fn commit_to_sheet(
    s: &mut SheetState,
    placed_shapes: &IoShapes,
    spacing: f64,
    allow_part_in_part: bool,
) {
    let Some(bb) = shapes_bbox(placed_shapes) else {
        return;
    };
    let h_pad = s.res * std::f64::consts::FRAC_1_SQRT_2 * 1.001;
    let body_holes = if allow_part_in_part {
        offset_io_shapes(placed_shapes, h_pad, true)
    } else {
        offset_io_shapes(&fill_holes(placed_shapes), h_pad, true)
    };
    let body_filled = offset_io_shapes(&fill_holes(placed_shapes), h_pad, true);

    let j0 = (((bb[0] - h_pad - s.x0) / s.res).floor().max(0.0)) as usize;
    let i0 = (((bb[1] - h_pad - s.y0) / s.res).floor().max(0.0)) as usize;
    let j1 = ((((bb[2] + h_pad - s.x0) / s.res).ceil().max(0.0)) as usize + 1).min(s.w);
    let i1 = ((((bb[3] + h_pad - s.y0) / s.res).ceil().max(0.0)) as usize + 1).min(s.h);
    if j0 < j1 && i0 < i1 {
        let lw = j1 - j0;
        let lh = i1 - i0;
        let lx0 = s.x0 + (j0 as f64) * s.res;
        let ly0 = s.y0 + (i0 as f64) * s.res;
        let mut local = vec![0.0f32; lh * lw];
        rasterize_shapes_scanline(&body_holes, lx0, ly0, s.res, lw, lh, &mut local, false);
        for r in 0..lh {
            for c in 0..lw {
                let idx = (i0 + r) * s.w + (j0 + c);
                if local[r * lw + c] > s.occ_holes[idx] {
                    s.occ_holes[idx] = local[r * lw + c];
                }
            }
        }
        rasterize_shapes_scanline(&body_filled, lx0, ly0, s.res, lw, lh, &mut local, false);
        for r in 0..lh {
            for c in 0..lw {
                let idx = (i0 + r) * s.w + (j0 + c);
                if local[r * lw + c] > s.occ_filled[idx] {
                    s.occ_filled[idx] = local[r * lw + c];
                }
            }
        }
    }

    let _ = spacing;
    let area = shapes_area(placed_shapes);
    s.placed_exact
        .push((to_geo_mp(placed_shapes), placed_shapes.clone(), bb));
    s.used_area += area;
}

/// Fold centroid shift into `Placement`: `p' = R M (p - origin) + t = R M p + (t - R M origin)`.
fn placement_from_origin(
    part_id: usize,
    angle_deg: f64,
    mirrored: bool,
    origin: (f64, f64),
    t: (f64, f64),
) -> Placement {
    let probe = Placement {
        part_id,
        x: 0.0,
        y: 0.0,
        angle_deg,
        mirrored,
    }
    .apply(rslaser_model::Point::new(origin.0, origin.1));
    Placement {
        part_id,
        x: t.0 - probe.x,
        y: t.1 - probe.y,
        angle_deg,
        mirrored,
    }
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Relaxed))
}

fn scan_best_grid_pos(
    s: &SheetState,
    od: &OrientData,
    stat_ok: &[bool],
    has_placed: bool,
    corr_buf: &[f32],
    gravity: NestGravity,
    best_primary: Option<isize>,
) -> Option<((isize, isize), usize, usize)> {
    let r_lim = s.h.saturating_sub(od.mh).saturating_add(1).min(s.h);
    let c_lim = s.w.saturating_sub(od.mw).saturating_add(1).min(s.w);
    match gravity {
        NestGravity::Left | NestGravity::Auto => {
            for c in 0..c_lim {
                let primary = (c + od.bx0 + od.body_w) as isize;
                if best_primary.is_some_and(|bp| primary > bp) {
                    break;
                }
                for r in 0..r_lim {
                    let idx = r * s.w + c;
                    if stat_ok[idx] && (!has_placed || corr_buf[idx] < 0.5) {
                        return Some(((primary, (r + od.by0) as isize), r, c));
                    }
                }
            }
        }
        NestGravity::Bottom => {
            for r in 0..r_lim {
                let primary = (r + od.by0 + od.body_h) as isize;
                if best_primary.is_some_and(|bp| primary > bp) {
                    break;
                }
                for c in 0..c_lim {
                    let idx = r * s.w + c;
                    if stat_ok[idx] && (!has_placed || corr_buf[idx] < 0.5) {
                        return Some(((primary, (c + od.bx0) as isize), r, c));
                    }
                }
            }
        }
        NestGravity::Right => {
            for c in (0..c_lim).rev() {
                let primary = -((c + od.bx0) as isize);
                if best_primary.is_some_and(|bp| primary > bp) {
                    break;
                }
                for r in 0..r_lim {
                    let idx = r * s.w + c;
                    if stat_ok[idx] && (!has_placed || corr_buf[idx] < 0.5) {
                        return Some(((primary, (r + od.by0) as isize), r, c));
                    }
                }
            }
        }
        NestGravity::Top => {
            for r in (0..r_lim).rev() {
                let primary = -((r + od.by0) as isize);
                if best_primary.is_some_and(|bp| primary > bp) {
                    break;
                }
                for c in 0..c_lim {
                    let idx = r * s.w + c;
                    if stat_ok[idx] && (!has_placed || corr_buf[idx] < 0.5) {
                        return Some(((primary, (c + od.bx0) as isize), r, c));
                    }
                }
            }
        }
    }
    None
}

/// Extended `realfft` 2D cross-correlation BLF nester supporting gravity, grain lock,
/// common-line kerf spacing, priority, `max_quantity`, cancellation, and progress callbacks.
pub fn nest_fft_blf_with_config(
    parts: &[NestPart],
    sheets: &[NestSheet],
    config: &NestExecutionConfig,
    cancel: Option<&AtomicBool>,
    mut progress_cb: Option<&mut (dyn FnMut(NestProgress) + '_)>,
) -> Result<(NestResult, bool, NestGravity, Vec<String>), NestError> {
    if config.gravity == NestGravity::Auto {
        let half_limit = (config.effective_options().time_limit_s.max(0.05) * 0.5).max(0.05);
        let mut cfg_left = config.clone();
        cfg_left.gravity = NestGravity::Left;
        cfg_left.options.time_limit_s = half_limit;
        let mut cfg_bottom = config.clone();
        cfg_bottom.gravity = NestGravity::Bottom;
        cfg_bottom.options.time_limit_s = half_limit;
        let (r_l, c_l, _, mut n_l) = {
            let mut left_cb = progress_cb.as_deref_mut().map(|cb| {
                move |mut p: NestProgress| {
                    p.fraction = (p.fraction.clamp(0.0, 1.0)) * 0.5;
                    cb(p);
                }
            });
            nest_fft_blf_with_config(
                parts,
                sheets,
                &cfg_left,
                cancel,
                left_cb
                    .as_mut()
                    .map(|f| f as &mut (dyn FnMut(NestProgress) + '_)),
            )?
        };
        if c_l || is_cancelled(cancel) {
            return Ok((r_l, true, NestGravity::Left, n_l));
        }
        let (r_b, c_b, _, n_b) = {
            let mut bottom_cb = progress_cb.map(|cb| {
                move |mut p: NestProgress| {
                    p.fraction = 0.5 + (p.fraction.clamp(0.0, 1.0)) * 0.5;
                    cb(p);
                }
            });
            nest_fft_blf_with_config(
                parts,
                sheets,
                &cfg_bottom,
                cancel,
                bottom_cb
                    .as_mut()
                    .map(|f| f as &mut (dyn FnMut(NestProgress) + '_)),
            )?
        };
        let req_l: usize = parts
            .iter()
            .map(|p| r_l.placed.get(&p.id).copied().unwrap_or(0).min(p.quantity))
            .sum();
        let req_b: usize = parts
            .iter()
            .map(|p| r_b.placed.get(&p.id).copied().unwrap_or(0).min(p.quantity))
            .sum();
        let tot_l: usize = r_l.placed.values().sum();
        let tot_b: usize = r_b.placed.values().sum();
        let pick_bottom = req_b > req_l
            || (req_b == req_l && r_b.layouts.len() < r_l.layouts.len())
            || (req_b == req_l && r_b.layouts.len() == r_l.layouts.len() && tot_b > tot_l);
        if pick_bottom {
            let mut notes = n_b;
            if c_b {
                notes.push("cancelled".to_string());
            }
            return Ok((r_b, c_b, NestGravity::Bottom, notes));
        }
        if c_b {
            n_l.push("cancelled".to_string());
        }
        return Ok((r_l, c_b, NestGravity::Left, n_l));
    }

    let start = Instant::now();
    let opts = config.effective_options();
    let gravity = config.gravity;
    let time_limit = opts.time_limit_s.max(0.05);
    let deadline = start + std::time::Duration::from_secs_f64(time_limit);
    let spacing = opts.spacing_mm.max(0.0);
    let margin = opts.margin_mm.max(0.0);

    let mut result = NestResult::default();
    let mut notes = Vec::new();
    if parts.is_empty() || sheets.is_empty() {
        return Ok((result, false, gravity, notes));
    }

    let mut max_sheet_area = 1.0_f64;
    for sh in sheets {
        let (full, _) = sheet_io_shapes(sh, 0.0, 0.1);
        max_sheet_area = max_sheet_area.max(shapes_area(&full));
    }
    let cell_mm = config.cell_mm;
    let base_res = if cell_mm.is_finite() && cell_mm > 0.0 {
        cell_mm
    } else {
        (max_sheet_area / 160_000.0).sqrt().max(0.25)
    };

    let tol = 0.05;
    let mut prepared: Vec<PreparedPart> = Vec::new();
    for np in parts {
        let req_qty = np.quantity;
        let max_qty = config
            .max_quantity
            .get(&np.id)
            .copied()
            .unwrap_or(req_qty)
            .max(req_qty);
        if max_qty == 0 || np.parts.is_empty() {
            continue;
        }
        let g = parts_to_io_shapes(&np.parts, tol);
        let area = shapes_area(&g);
        if g.is_empty() || area <= 1e-9 {
            continue;
        }
        let (cx, cy) = shapes_centroid(&g);
        let centered = transform_io_shapes(&g, 0.0, false, -cx, -cy);
        let orients = config.allowed_orientations_for(np);
        let priority = config.priority.get(&np.id).copied().unwrap_or(0);
        prepared.push(PreparedPart {
            id: np.id,
            priority,
            area,
            quantity: req_qty,
            max_quantity: max_qty,
            allow_in_hole: np.allow_in_hole,
            origin: (cx, cy),
            base_shapes: centered,
            orients,
        });
    }
    if prepared.is_empty() {
        return Ok((result, false, gravity, notes));
    }
    prepared.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| b.area.total_cmp(&a.area))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut req_need: BTreeMap<usize, usize> = BTreeMap::new();
    let mut max_need: BTreeMap<usize, usize> = BTreeMap::new();
    let target_count: usize = prepared.iter().map(|p| p.quantity).sum();
    let sheets_total: usize = sheets.iter().map(|s| s.quantity).sum();
    for p in &prepared {
        req_need.insert(p.id, p.quantity);
        max_need.insert(p.id, p.max_quantity);
        result.placed.insert(p.id, 0);
    }

    let mut exhausted: BTreeSet<usize> = BTreeSet::new();
    let mut cancelled = false;
    let mut placed_total_all = 0usize;
    let mut sheet_cursor = 0usize;

    if let Some(cb) = progress_cb.as_deref_mut() {
        cb(NestProgress {
            phase: "preparing".to_string(),
            sheet_index: 0,
            sheets_total,
            placed_count: 0,
            target_count,
            fraction: 0.0,
            elapsed_s: start.elapsed().as_secs_f64(),
        });
    }

    'sheets: for sh in sheets {
        if sh.quantity == 0 || req_need.values().all(|&n| n == 0) {
            continue;
        }
        if is_cancelled(cancel) {
            cancelled = true;
            break;
        }
        let (full, usable) = sheet_io_shapes(sh, margin, tol);
        let Some(full_bb) = shapes_bbox(&full) else {
            continue;
        };
        if !full_bb.iter().all(|v| v.is_finite())
            || full_bb[2] <= full_bb[0]
            || full_bb[3] <= full_bb[1]
        {
            continue;
        }
        let full_area = shapes_area(&full);
        if usable.is_empty() || !full_area.is_finite() || full_area <= 1e-9 {
            continue;
        }

        let mut res = base_res;
        let (mut w, mut h, mut pad);
        loop {
            let gw = (full_bb[2] - full_bb[0]) / res;
            let gh = (full_bb[3] - full_bb[1]) / res;
            if !gw.is_finite() || !gh.is_finite() || gw <= 0.0 || gh <= 0.0 {
                res *= 1.5;
                if res >= 50.0 {
                    w = 0;
                    h = 0;
                    pad = 0;
                    break;
                }
                continue;
            }
            pad = ((spacing + res) / res).ceil() as usize + 2;
            h = good_fft_size((gh.ceil() as usize).saturating_add(2usize.saturating_mul(pad)));
            w = good_fft_size((gw.ceil() as usize).saturating_add(2usize.saturating_mul(pad)));
            if w.saturating_mul(h) <= MAX_GRID_CELLS || res >= 50.0 {
                break;
            }
            res *= 1.5;
        }
        if w == 0 || h == 0 || w.saturating_mul(h) > MAX_GRID_CELLS {
            continue;
        }
        let gx0 = full_bb[0] - (pad as f64) * res;
        let gy0 = full_bb[1] - (pad as f64) * res;

        let mut fft = Rfft2d::new(h, w);
        let wc = fft.wc;
        let h_pad = res * std::f64::consts::FRAC_1_SQRT_2 * 1.001;
        let inner = offset_io_shapes(&usable, -h_pad, false);
        let mut blocked = vec![1.0f32; h * w];
        if !inner.is_empty() {
            rasterize_shapes_scanline(&inner, gx0, gy0, res, w, h, &mut blocked, true);
        }
        let mut blocked_fft = vec![Complex32::new(0.0, 0.0); h * wc];
        fft.forward(&blocked, &mut blocked_fft);

        let mut orient_cache: BTreeMap<usize, Vec<OrientData>> = BTreeMap::new();
        let mut static_ok_cache: BTreeMap<(usize, usize), Option<Vec<bool>>> = BTreeMap::new();
        let mut prod_buf = vec![Complex32::new(0.0, 0.0); h * wc];
        let mut work_buf = vec![Complex32::new(0.0, 0.0); h * wc];
        let mut corr_buf = vec![0.0f32; h * w];
        let mut occ_holes_fft = vec![Complex32::new(0.0, 0.0); h * wc];
        let mut occ_filled_fft = vec![Complex32::new(0.0, 0.0); h * wc];

        for p in &prepared {
            let mut list = Vec::new();
            for &(ang, mir) in &p.orients {
                if let Some(od) =
                    prepare_orient(&p.base_shapes, ang, mir, spacing, res, h, w, &mut fft)
                {
                    let oi = list.len();
                    fft.cross_correlate(
                        &blocked_fft,
                        &od.body_conj_fft,
                        &mut prod_buf,
                        &mut work_buf,
                        &mut corr_buf,
                    );
                    let mut ok = vec![false; h * w];
                    let mut any = false;
                    let r_lim = h.saturating_sub(od.mh).saturating_add(1);
                    let c_lim = w.saturating_sub(od.mw).saturating_add(1);
                    for r in 0..r_lim.min(h) {
                        let off = r * w;
                        for c in 0..c_lim.min(w) {
                            if corr_buf[off + c] < 0.5 {
                                ok[off + c] = true;
                                any = true;
                            }
                        }
                    }
                    static_ok_cache.insert((p.id, oi), any.then_some(ok));
                    list.push(od);
                }
            }
            orient_cache.insert(p.id, list);
        }

        for copy in 0..sh.quantity {
            if is_cancelled(cancel) {
                cancelled = true;
                break 'sheets;
            }
            if req_need.values().all(|&n| n == 0) || Instant::now() >= deadline {
                break;
            }
            if copy > 0 && exhausted.contains(&sh.id) {
                break;
            }
            let mut s = SheetState {
                full_area,
                usable_geo: to_geo_mp(&usable),
                res,
                x0: gx0,
                y0: gy0,
                w,
                h,
                occ_holes: vec![0.0f32; h * w],
                occ_filled: vec![0.0f32; h * w],
                placed_exact: Vec::new(),
                used_area: 0.0,
                dead: BTreeSet::new(),
                layout: SheetLayout {
                    sheet_id: sh.id,
                    placements: Vec::new(),
                    utilization: 0.0,
                },
            };

            for is_filler in [false, true] {
                for p in &prepared {
                    while Instant::now() < deadline && !is_cancelled(cancel) {
                        let avail = if is_filler {
                            max_need.get(&p.id).copied().unwrap_or(0)
                        } else {
                            req_need.get(&p.id).copied().unwrap_or(0)
                        };
                        if avail == 0 || s.dead.contains(&p.id) {
                            break;
                        }
                        let Some(orients) = orient_cache.get(&p.id) else {
                            s.dead.insert(p.id);
                            break;
                        };
                        if orients.is_empty() {
                            s.dead.insert(p.id);
                            break;
                        }
                        let has_placed = !s.placed_exact.is_empty();
                        let use_holes = opts.allow_part_in_part && p.allow_in_hole;
                        if has_placed {
                            if use_holes {
                                fft.forward(&s.occ_holes, &mut occ_holes_fft);
                            } else {
                                fft.forward(&s.occ_filled, &mut occ_filled_fft);
                            }
                        }

                        let mut best: Option<((isize, isize), usize, usize, usize)> = None;
                        for (oi, od) in orients.iter().enumerate() {
                            let Some(Some(stat_ok)) = static_ok_cache.get(&(p.id, oi)) else {
                                continue;
                            };
                            if has_placed {
                                let occ_fft = if use_holes {
                                    &occ_holes_fft
                                } else {
                                    &occ_filled_fft
                                };
                                fft.cross_correlate(
                                    occ_fft,
                                    &od.fit_conj_fft,
                                    &mut prod_buf,
                                    &mut work_buf,
                                    &mut corr_buf,
                                );
                            }
                            if let Some((sc, r, c)) = scan_best_grid_pos(
                                &s,
                                od,
                                stat_ok,
                                has_placed,
                                &corr_buf,
                                gravity,
                                best.map(|b| b.0.0),
                            ) && best.is_none_or(|b| sc < b.0)
                            {
                                best = Some((sc, oi, r, c));
                            }
                        }

                        let Some((_, oi, r, c)) = best else {
                            s.dead.insert(p.id);
                            break;
                        };
                        let od = &orients[oi];
                        let tx0 = s.x0 + (c as f64) * s.res - od.ox;
                        let ty0 = s.y0 + (r as f64) * s.res - od.oy;
                        let (placed_shapes, tx, ty) =
                            compact_exact(&s, &od.geom, tx0, ty0, spacing, gravity);

                        let exact_ok = shapes_bbox(&placed_shapes)
                            .map(|bb| {
                                exact_feasible(
                                    &s,
                                    &placed_shapes,
                                    &to_geo_mp(&placed_shapes),
                                    bb,
                                    spacing,
                                )
                            })
                            .unwrap_or(false);
                        let (final_shapes, ftx, fty) = if exact_ok {
                            (placed_shapes, tx, ty)
                        } else {
                            let raw = transform_io_shapes(&od.geom, 0.0, false, tx0, ty0);
                            let raw_ok = shapes_bbox(&raw)
                                .map(|bb| exact_feasible(&s, &raw, &to_geo_mp(&raw), bb, spacing))
                                .unwrap_or(false);
                            if !raw_ok {
                                break;
                            }
                            (raw, tx0, ty0)
                        };

                        commit_to_sheet(&mut s, &final_shapes, spacing, opts.allow_part_in_part);
                        let pl = placement_from_origin(
                            p.id,
                            od.angle_deg,
                            od.mirrored,
                            p.origin,
                            (ftx, fty),
                        );
                        s.layout.placements.push(pl);
                        if !is_filler && let Some(n) = req_need.get_mut(&p.id) {
                            *n = n.saturating_sub(1);
                        }
                        if let Some(n) = max_need.get_mut(&p.id) {
                            *n = n.saturating_sub(1);
                        }
                        *result.placed.entry(p.id).or_insert(0) += 1;
                        placed_total_all += 1;
                    }
                    if is_cancelled(cancel) {
                        cancelled = true;
                        break;
                    }
                }
            }

            if s.layout.placements.is_empty() {
                exhausted.insert(sh.id);
                break;
            }
            s.layout.utilization = if s.full_area > 0.0 {
                s.used_area / s.full_area
            } else {
                0.0
            };
            result.layouts.push(s.layout);
            sheet_cursor += 1;

            if let Some(cb) = progress_cb.as_deref_mut() {
                let frac = if target_count > 0 {
                    (placed_total_all.min(target_count) as f64) / (target_count as f64)
                } else {
                    1.0
                };
                cb(NestProgress {
                    phase: "nesting".to_string(),
                    sheet_index: sheet_cursor,
                    sheets_total,
                    placed_count: placed_total_all,
                    target_count,
                    fraction: frac,
                    elapsed_s: start.elapsed().as_secs_f64(),
                });
            }
        }
    }

    if cancelled {
        notes.push("cancelled".to_string());
    }
    Ok((result, cancelled, gravity, notes))
}

/// Nest `parts` onto `sheets` via `realfft`-accelerated 2D cross-correlation bottom-left fill.
pub fn nest_fft_blf(
    parts: &[NestPart],
    sheets: &[NestSheet],
    opts: &NestOptions,
    cell_mm: f64,
) -> Result<NestResult, NestError> {
    let cfg = NestExecutionConfig {
        options: *opts,
        cell_mm,
        ..NestExecutionConfig::default()
    };
    let (res, _, _, _) = nest_fft_blf_with_config(parts, sheets, &cfg, None, None)?;
    Ok(res)
}
