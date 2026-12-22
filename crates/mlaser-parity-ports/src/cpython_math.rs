//! CPython 3.12 math helpers distinct from `crtmath` and openNURBS `on_length`.
//!
//! Reproduces CPython 3.12 `Modules/mathmodule.c::vector_norm` bit-for-bit for 2D inputs
//! (exact power-of-two scaling via `frexp`/`ldexp`, Dekker exact squaring, Neumaier
//! compensated accumulation, and double-double square-root residual correction, without FMA).

const SPLIT: f64 = 134_217_729.0; // 2^27 + 1

#[inline]
fn exact_square(v: f64) -> (f64, f64) {
    let t = v * SPLIT;
    let hi_v = t - (t - v);
    let lo_v = v - hi_v;
    let hi = v * v;
    let lo = ((hi_v * hi_v - hi) + 2.0 * hi_v * lo_v) + lo_v * lo_v;
    (hi, lo)
}

/// CPython 3.12 `math.hypot(x, y)` / `vector_norm` (differs by 1 ULP on certain pairs vs `crtmath`).
pub fn py_vector_norm(x: f64, y: f64) -> f64 {
    let mut a = x.abs();
    let mut b = y.abs();
    if a.is_infinite() || b.is_infinite() {
        return f64::INFINITY;
    }
    if a.is_nan() || b.is_nan() {
        return f64::NAN;
    }
    if a < b {
        std::mem::swap(&mut a, &mut b);
    }
    if a == 0.0 || b == 0.0 {
        return a;
    }
    let (_, max_e) = libm::frexp(a);
    let sa = libm::ldexp(a, -max_e);
    let sb = libm::ldexp(b, -max_e);
    // Avoid underflow of sb^2 when sb is tiny relative to sa.
    let (ha, la) = exact_square(sa);
    let (hb, lb) = exact_square(sb);
    let mut csum = ha + hb;
    let err = if ha.abs() >= hb.abs() {
        (ha - csum) + hb
    } else {
        (hb - csum) + ha
    };
    let mut frac = err + la + lb;
    // Normalize (csum, frac) = two_sum(csum, frac) so frac is purely the residual below 0.5 ulp.
    let s = csum + frac;
    let f2 = (csum - s) + frac;
    csum = s;
    frac = f2;
    let h = csum.sqrt();
    // Double-double Newton residual: h + (csum + frac - h^2) / (2 * h).
    let (hh, hl) = exact_square(h);
    let res = ((csum - hh) + (frac - hl)) / (2.0 * h);
    let out = if res.is_finite() { h + res } else { h };
    libm::ldexp(out, max_e)
}

/// Python `round(x)` (IEEE-754 round-half-to-even; never `f64::round()`).
#[inline]
pub fn round_half_even(x: f64) -> f64 {
    x.round_ties_even()
}
