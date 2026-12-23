#![allow(dead_code)]
pub mod py_mt19937;
pub mod sha256;

use serde_json::Value;
use std::path::PathBuf;

/// Root of `/home/dev/scratch/rslaser/rust/test-fixtures`.
pub fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("test-fixtures")
}

/// Load a JSON file relative to `test-fixtures/`.
pub fn load_json(rel: &str) -> Value {
    let path = fixtures_dir().join(rel);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read fixture {}: {e}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("invalid JSON fixture {}: {e}", path.display()))
}

/// Decode a `{"v": ..., "hex": ..., "bits": "<u64 decimal>"}` fixture float record to `f64`.
pub fn f64_from_rec(rec: &Value) -> f64 {
    f64::from_bits(bits_from_rec(rec))
}

/// Decode the exact IEEE-754 `u64` bit pattern from a fixture float record.
pub fn bits_from_rec(rec: &Value) -> u64 {
    rec["bits"]
        .as_str()
        .expect("float record missing string 'bits'")
        .parse::<u64>()
        .expect("float record 'bits' must parse as u64")
}

/// Assert exact IEEE-754 bit equality (handles NaN canonical check by matching fixture bits or both NaN).
pub fn assert_bits_eq(got: f64, expected_rec: &Value, ctx: &str) {
    let exp_bits = bits_from_rec(expected_rec);
    let exp = f64::from_bits(exp_bits);
    if exp.is_nan() {
        assert!(
            got.is_nan(),
            "{ctx}: expected NaN (bits={exp_bits:#018x}), got {got} (bits={:#018x})",
            got.to_bits()
        );
    } else {
        assert_eq!(
            got.to_bits(),
            exp_bits,
            "{ctx}: bit mismatch: got {got:?} ({:#018x}), expected {exp:?} ({exp_bits:#018x}, hex={})",
            got.to_bits(),
            expected_rec["hex"].as_str().unwrap_or("?"),
        );
    }
}
