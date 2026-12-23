//! CPython 3.12 parity floating-point helpers (strict IEEE-754, no FMA contraction).

/// Neumaier `TwoSum` compensated summation matching CPython 3.12's built-in `sum()` on floats.
///
/// Unlike naive `.iter().sum::<f64>()`, this tracks rounding loss at every step so sums like
/// `[0.1; 10]` produce `1.0` instead of `0.9999999999999999`, and `[1.0, 1e-16, 1e-16, 1e-16]`
/// produces `1.0000000000000002` instead of `1.0`, matching CPython 3.12.3 bit-for-bit.
///
/// Never uses `f64::mul_add` (no FMA contraction).
#[inline]
pub fn py312_fsum(iter: impl IntoIterator<Item = f64>) -> f64 {
    let mut result = 0.0_f64;
    let mut c = 0.0_f64;
    for x in iter {
        let t = result + x;
        if result.abs() >= x.abs() {
            c += (result - t) + x;
        } else {
            c += (x - t) + result;
        }
        result = t;
    }
    if result.is_finite() && c.is_finite() {
        result + c
    } else {
        result
    }
}

/// Convenience slice wrapper around [`py312_fsum`].
#[inline]
pub fn py312_fsum_slice(values: &[f64]) -> f64 {
    py312_fsum(values.iter().copied())
}

/// Euclidean distance between two coordinate pairs (`math.dist` / `hypot`).
#[inline]
pub fn dist2d(ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
    (ax - bx).hypot(ay - by)
}
