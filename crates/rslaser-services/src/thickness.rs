//! Sheet thickness matching tolerance (`material.thickness_tolerance_pct`).
//!
//! Port of Python `services/thickness.py`: two sheet thicknesses match when they differ by
//! no more than `tol_pct` percent of the thicker one (default [`DEFAULT_PCT`] = 3.0 %,
//! bounded by [`MAX_PCT`] = 10.0 %), and never less than [`MIN_MM`] (0.01 mm).

use crate::config::ConfigService;
use parking_lot::RwLock;

/// Config key storing the process-wide thickness tolerance (percent of thickness).
pub const SETTING: &str = "material.thickness_tolerance_pct";
/// Default thickness tolerance in percent.
pub const DEFAULT_PCT: f64 = 3.0;
/// Maximum allowed tolerance in percent (above this neighbouring gauges collide).
pub const MAX_PCT: f64 = 10.0;
/// Minimum absolute tolerance in millimetres for rounding differences.
pub const MIN_MM: f64 = 0.01;

static TOLERANCE_PCT: RwLock<f64> = RwLock::new(DEFAULT_PCT);

/// Return the process-wide thickness tolerance in percent.
pub fn tolerance_pct() -> f64 {
    *TOLERANCE_PCT.read()
}

/// Set the process-wide thickness tolerance (`None` resets to [`DEFAULT_PCT`]).
/// Returns the previous tolerance, or an error if outside `0.0..=MAX_PCT` (or NaN).
pub fn set_tolerance_pct(value: Option<f64>) -> Result<f64, String> {
    let pct = value.unwrap_or(DEFAULT_PCT);
    if !pct.is_finite() || !(0.0..=MAX_PCT).contains(&pct) {
        return Err(format!(
            "thickness tolerance {pct} % is outside 0 .. {MAX_PCT} %"
        ));
    }
    let mut guard = TOLERANCE_PCT.write();
    let old = *guard;
    *guard = pct;
    Ok(old)
}

/// Apply [`SETTING`] from `cfg` as the active thickness tolerance; invalid values reset to default.
pub fn apply_config(cfg: &ConfigService) -> f64 {
    let parsed = cfg.get(SETTING).and_then(|v| v.as_f64());
    if set_tolerance_pct(parsed).is_err() {
        let _ = set_tolerance_pct(None);
    }
    tolerance_pct()
}

/// Maximum allowed difference (mm) between thicknesses `a` and `b`.
pub fn tolerance_mm(a: f64, b: Option<f64>, pct: Option<f64>) -> f64 {
    let p = pct.unwrap_or_else(tolerance_pct);
    let aa = if a.is_finite() { a.abs() } else { 0.0 };
    let bb = match b {
        Some(v) if v.is_finite() => v.abs(),
        Some(_) => 0.0,
        None => aa,
    };
    let top = aa.max(bb);
    MIN_MM.max(top * p / 100.0)
}

/// Return `true` when thicknesses `a` and `b` (mm) represent the same stock within `tol_pct`.
pub fn same_thickness(a: f64, b: f64, tol_pct: Option<f64>) -> bool {
    if !a.is_finite() || !b.is_finite() {
        return false;
    }
    let tol = tolerance_mm(a, Some(b), tol_pct);
    (a - b).abs() <= tol + 1e-12
}

/// Alias matching Python `thickness.same(a, b, pct)`.
#[inline]
pub fn same(a: f64, b: f64, pct: Option<f64>) -> bool {
    same_thickness(a, b, pct)
}

/// Keep candidates whose thickness (from `key`) matches `target` within `tol_pct`,
/// retaining only those tied for the smallest distance (`<= best + 1e-9`).
pub fn nearest_thickness<'a, T>(
    target: f64,
    candidates: &'a [T],
    key: impl Fn(&T) -> f64,
    tol_pct: Option<f64>,
) -> Vec<&'a T> {
    if !target.is_finite() {
        return Vec::new();
    }
    let close: Vec<(f64, &'a T)> = candidates
        .iter()
        .filter_map(|item| {
            let v = key(item);
            if same_thickness(v, target, tol_pct) {
                Some(((v - target).abs(), item))
            } else {
                None
            }
        })
        .collect();
    let Some(best) = close.iter().map(|(d, _)| *d).reduce(f64::min) else {
        return Vec::new();
    };
    close
        .into_iter()
        .filter_map(|(d, item)| (d <= best + 1e-9).then_some(item))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_pairs_match_or_separate_at_default_3pct() {
        // Same stock (<= 3%)
        assert!(same_thickness(3.04, 3.0, Some(DEFAULT_PCT))); // 11ga vs 3mm (1.3%)
        assert!(same_thickness(1.52, 1.5, Some(DEFAULT_PCT))); // 16ga vs 1.5mm (1.3%)
        assert!(same_thickness(
            0.1875 * 25.4,
            0.190 * 25.4,
            Some(DEFAULT_PCT)
        ));
        assert!(same_thickness(2.03, 2.0, Some(DEFAULT_PCT)));
        assert!(same_thickness(3.0, 3.009, Some(0.0))); // MIN_MM floor

        // Different stock (> 3%)
        assert!(!same_thickness(3.175, 3.0, Some(DEFAULT_PCT))); // 1/8" vs 3mm (5.5%)
        assert!(!same_thickness(6.35, 6.0, Some(DEFAULT_PCT))); // 1/4" vs 6mm (5.5%)
        assert!(!same_thickness(2.0, 2.11, Some(DEFAULT_PCT)));
    }

    #[test]
    fn nearest_picks_closest_and_keeps_ties() {
        let items = vec![("a", 4.76), ("b", 4.83), ("c", 4.83), ("far", 6.0)];
        let got: Vec<&str> = nearest_thickness(4.83, &items, |x| x.1, Some(DEFAULT_PCT))
            .into_iter()
            .map(|x| x.0)
            .collect();
        assert_eq!(got, vec!["b", "c"]);
    }

    #[test]
    fn set_tolerance_validates_bounds() {
        assert!(set_tolerance_pct(Some(-0.1)).is_err());
        assert!(set_tolerance_pct(Some(MAX_PCT + 0.1)).is_err());
        assert!(set_tolerance_pct(Some(f64::NAN)).is_err());
        let old = set_tolerance_pct(Some(4.5)).unwrap();
        assert!((tolerance_pct() - 4.5).abs() < 1e-12);
        let _ = set_tolerance_pct(Some(old));
    }
}
