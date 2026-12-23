//! Complete 1,238-case 100%-C++-free Pure-Rust Golden Generator & Regression Suite.
//!
//! Groups (matching `rebuild/tools/make_goldens.py` format v1):
//! - `chf.json`:          63 cases (2 `.chf` + 11 `.dxf` + 50 seeded random docs)
//! - `motion.json`:      189 cases (63 `smooth/*` + 126 `plan/*`)
//! - `orders.json`:      660 cases (33 docs × 10 `SORT_MODES` × `small_first` in `{false, true}`)
//! - `jobs_samples.json`: 26 cases (13 sample docs × 2 machine/cam configs)
//! - `jobs_random.json`: 300 cases (`seed000..seed299` via `compile_job` + serial/rayon identity)
//!
//! Env flags:
//! - `RSLASER_COMPARE_PY_GOLDEN=1`: print detailed cross-comparison vs `test-fixtures/golden/*.json`.
//! - `RSLASER_WRITE_GOLDEN_RUST=1`: write regenerated digests into `test-fixtures/golden_rust/`.

use indexmap::IndexMap;
use rslaser_cam_nc::cam::toolpath::{CamParams, build_toolpath};
use rslaser_cam_nc::nc::{CompiledJob, Machine, ProcessConfig, compile_job, compile_job_parallel};
use rslaser_io::{DxfImportOptions, DxfMode, import_dxf, import_dxf_bytes};
use rslaser_model::{
    Arc, Contour, Craft, Document, LayerParams, LeadParams, Line, MicroJoint, Part, Point, Segment,
};
use rslaser_parity_ports::chf::{dumps_chf, loads_chf};
use rslaser_parity_ports::cpython_math::py_vector_norm;
use rslaser_parity_ports::planner::{PathPoint, PlannerParams, R_STRAIGHT, plan_velocity};
use rslaser_parity_ports::smooth::{SmoothMove, compile_smoother_moves, smooth_moves_to_planner};
use rslaser_protocol::enums::Op;
use rslaser_protocol::frames::{build_fifo_frames_grouped, decode_step};
use rslaser_toolpath::MotionItem;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::f64::consts::PI;
use std::path::{Path, PathBuf};

const FORMAT: u64 = 1;
const N_RANDOM: u64 = 300;
const SORT_MODES: [i32; 10] = [0, 1, 2, 3, 4, 5, 6, 7, 20, 21];
const FIFO_MAX_BYTES: usize = 0x4B0; // 1200 bytes (matches frames.py::build_fifo_frames)
const APPROX_TOL: f64 = 1e-9;

// ----------------------------------------------------------------------------- CPython MT19937
const MT_N: usize = 624;
const MT_M: usize = 397;
const MATRIX_A: u32 = 0x9908_b0df;
const UPPER_MASK: u32 = 0x8000_0000;
const LOWER_MASK: u32 = 0x7fff_ffff;

/// Bit-exact CPython 3.12 `random.Random(seed)` MT19937 PRNG.
#[derive(Debug, Clone)]
struct PyMt19937 {
    mt: [u32; MT_N],
    index: usize,
}

impl PyMt19937 {
    fn seed_u64(seed: u64) -> Self {
        let key: Vec<u32> = if seed == 0 {
            vec![0]
        } else if seed <= u32::MAX as u64 {
            vec![seed as u32]
        } else {
            vec![seed as u32, (seed >> 32) as u32]
        };
        Self::seed_key(&key)
    }

    fn seed_key(init_key: &[u32]) -> Self {
        let mut rng = Self {
            mt: [0u32; MT_N],
            index: MT_N,
        };
        rng.init_genrand(19_650_218);
        let key = if init_key.is_empty() {
            &[0u32][..]
        } else {
            init_key
        };
        let key_length = key.len();
        let mut i: usize = 1;
        let mut j: usize = 0;
        let k_max = MT_N.max(key_length);
        for _ in 0..k_max {
            let prev = rng.mt[i - 1];
            rng.mt[i] = (rng.mt[i] ^ ((prev ^ (prev >> 30)).wrapping_mul(1_664_525)))
                .wrapping_add(key[j])
                .wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i >= MT_N {
                rng.mt[0] = rng.mt[MT_N - 1];
                i = 1;
            }
            if j >= key_length {
                j = 0;
            }
        }
        for _ in 0..(MT_N - 1) {
            let prev = rng.mt[i - 1];
            rng.mt[i] = (rng.mt[i] ^ ((prev ^ (prev >> 30)).wrapping_mul(1_566_083_941)))
                .wrapping_sub(i as u32);
            i += 1;
            if i >= MT_N {
                rng.mt[0] = rng.mt[MT_N - 1];
                i = 1;
            }
        }
        rng.mt[0] = 0x8000_0000;
        rng
    }

    fn init_genrand(&mut self, s: u32) {
        self.mt[0] = s;
        for mti in 1..MT_N {
            let prev = self.mt[mti - 1];
            self.mt[mti] = 1_812_433_253u32
                .wrapping_mul(prev ^ (prev >> 30))
                .wrapping_add(mti as u32);
        }
        self.index = MT_N;
    }

    fn next_u32(&mut self) -> u32 {
        const MAG01: [u32; 2] = [0x0, MATRIX_A];
        if self.index >= MT_N {
            for kk in 0..(MT_N - MT_M) {
                let y = (self.mt[kk] & UPPER_MASK) | (self.mt[kk + 1] & LOWER_MASK);
                self.mt[kk] = self.mt[kk + MT_M] ^ (y >> 1) ^ MAG01[(y & 0x1) as usize];
            }
            for kk in (MT_N - MT_M)..(MT_N - 1) {
                let y = (self.mt[kk] & UPPER_MASK) | (self.mt[kk + 1] & LOWER_MASK);
                self.mt[kk] = self.mt[kk + MT_M - MT_N] ^ (y >> 1) ^ MAG01[(y & 0x1) as usize];
            }
            let y = (self.mt[MT_N - 1] & UPPER_MASK) | (self.mt[0] & LOWER_MASK);
            self.mt[MT_N - 1] = self.mt[MT_M - 1] ^ (y >> 1) ^ MAG01[(y & 0x1) as usize];
            self.index = 0;
        }
        let mut y = self.mt[self.index];
        self.index += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^= y >> 18;
        y
    }

    fn random(&mut self) -> f64 {
        let a = self.next_u32() >> 5;
        let b = self.next_u32() >> 6;
        (a as f64 * 67_108_864.0 + b as f64) * (1.0 / 9_007_199_254_740_992.0)
    }

    fn getrandbits(&mut self, k: u32) -> u64 {
        if k == 0 {
            return 0;
        }
        if k <= 32 {
            return (self.next_u32() >> (32 - k)) as u64;
        }
        let mut out = 0u64;
        let mut rem = k;
        let mut shift = 0u32;
        while rem > 0 {
            let word = self.next_u32();
            let take = rem.min(32);
            let val = if take < 32 { word >> (32 - take) } else { word };
            out |= (val as u64) << shift;
            shift += take;
            rem -= take;
        }
        out
    }

    fn randbelow(&mut self, n: u64) -> u64 {
        let k = 64 - n.leading_zeros();
        loop {
            let r = self.getrandbits(k);
            if r < n {
                return r;
            }
        }
    }

    fn randint(&mut self, a: i64, b: i64) -> i64 {
        let span = (b as i128 - a as i128 + 1) as u64;
        (a as i128 + self.randbelow(span) as i128) as i64
    }

    fn uniform(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.random()
    }

    fn choice<T: Copy>(&mut self, xs: &[T]) -> T {
        xs[self.randbelow(xs.len() as u64) as usize]
    }
}

// ----------------------------------------------------------------------------- Hashing (_H)
fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Format an `f64` identically to CPython 3.12 `repr(float)`.
fn py_float_repr(v: f64) -> String {
    if v.is_nan() {
        return "nan".to_string();
    }
    if v.is_infinite() {
        return if v.is_sign_positive() {
            "inf".to_string()
        } else {
            "-inf".to_string()
        };
    }
    if v == 0.0 {
        return if v.is_sign_negative() {
            "-0.0".to_string()
        } else {
            "0.0".to_string()
        };
    }
    let neg = v.is_sign_negative();
    let av = v.abs();
    let raw = format!("{av}");
    let exp_form = !(1e-4..1e16).contains(&av);
    if !exp_form {
        let mut s = if neg { format!("-{raw}") } else { raw };
        if !s.contains('.') {
            s.push_str(".0");
        }
        s
    } else {
        let (mant, exp): (String, i32) = if let Some((m, e)) = raw.split_once('e') {
            (m.to_string(), e.parse().unwrap())
        } else {
            let digits: String = raw.chars().filter(|&c| c != '.').collect();
            let first_nz = digits.find(|c: char| c != '0').unwrap();
            let dot_pos = raw.find('.').unwrap_or(raw.len());
            let e = if first_nz < dot_pos {
                (dot_pos - first_nz - 1) as i32
            } else {
                -((first_nz - dot_pos + 1) as i32)
            };
            let trimmed = digits[first_nz..].trim_end_matches('0');
            if trimmed.len() == 1 {
                (trimmed.to_string(), e)
            } else {
                (format!("{}.{}", &trimmed[..1], &trimmed[1..]), e)
            }
        };
        let sign = if neg { "-" } else { "" };
        if exp < 0 {
            format!("{sign}{mant}e-{:02}", -exp)
        } else {
            format!("{sign}{mant}e+{exp:02}")
        }
    }
}

struct CanonicalHasher(Sha256);

impl CanonicalHasher {
    fn new() -> Self {
        Self(Sha256::new())
    }

    fn ints(&mut self, seq: &[i64]) -> &mut Self {
        let mut buf = String::with_capacity(seq.len() * 12 + 1);
        for (i, v) in seq.iter().enumerate() {
            if i > 0 {
                buf.push(',');
            }
            buf.push_str(&v.to_string());
        }
        buf.push(';');
        self.0.update(buf.as_bytes());
        self
    }

    fn u32s(&mut self, seq: &[u32]) -> &mut Self {
        let mut buf = String::with_capacity(seq.len() * 12 + 1);
        for (i, v) in seq.iter().enumerate() {
            if i > 0 {
                buf.push(',');
            }
            buf.push_str(&v.to_string());
        }
        buf.push(';');
        self.0.update(buf.as_bytes());
        self
    }

    fn floats(&mut self, seq: &[f64]) -> &mut Self {
        let mut buf = String::with_capacity(seq.len() * 20 + 1);
        for (i, &v) in seq.iter().enumerate() {
            if i > 0 {
                buf.push(',');
            }
            buf.push_str(&py_float_repr(v));
        }
        buf.push(';');
        self.0.update(buf.as_bytes());
        self
    }

    fn text(&mut self, s: &str) -> &mut Self {
        self.0.update(s.as_bytes());
        self.0.update(b"\n");
        self
    }

    fn hex(self) -> String {
        let digest = self.0.finalize();
        let mut out = String::with_capacity(64);
        for b in digest {
            out.push_str(&format!("{b:02x}"));
        }
        out
    }
}

fn h_rows_u32(rows: &[Vec<u32>]) -> String {
    let mut h = CanonicalHasher::new();
    for r in rows {
        h.u32s(r);
    }
    h.hex()
}

fn h_rows_i64(rows: &[[i64; 2]]) -> String {
    let mut h = CanonicalHasher::new();
    for r in rows {
        h.ints(r);
    }
    h.hex()
}

fn h_rows_i64_3(rows: &[[i64; 3]]) -> String {
    let mut h = CanonicalHasher::new();
    for r in rows {
        h.ints(r);
    }
    h.hex()
}

fn h_floats(xs: &[f64]) -> String {
    let mut h = CanonicalHasher::new();
    h.floats(xs);
    h.hex()
}

fn h_bytes(b: &[u8]) -> String {
    sha256_hex(b)
}

/// Python `round(v, 6) + 0.0` (banker's rounding, normalizes `-0.0` to `0.0`).
fn r6(v: f64) -> f64 {
    let scaled = (v * 1_000_000.0).round_ties_even() / 1_000_000.0;
    scaled + 0.0
}

fn py_bool(b: bool) -> &'static str {
    if b { "True" } else { "False" }
}

fn py_pt(p: Point) -> String {
    format!("({}, {})", py_float_repr(r6(p.x)), py_float_repr(r6(p.y)))
}

/// Hash of the full `MotionItem` stream (Python-style canonical text, floats rounded to 1e-6).
fn items_hash(items: &[MotionItem]) -> String {
    let mut h = CanonicalHasher::new();
    for it in items {
        let s = match it {
            MotionItem::Rapid(r) => format!(
                "Rapid({}, {}, {})",
                py_pt(r.start),
                py_pt(r.end),
                py_bool(r.lift)
            ),
            MotionItem::CutMove(m) => format!(
                "CutLine({}, {}, {}, {}, {})",
                py_pt(m.start),
                py_pt(m.end),
                py_float_repr(r6(m.feed)),
                m.layer,
                py_bool(m.laser)
            ),
            MotionItem::CutArc(a) => format!(
                "CutArc({}, {}, {}, {}, {}, {}, {})",
                py_pt(a.start),
                py_pt(a.end),
                py_pt(a.center),
                py_bool(a.ccw),
                py_float_repr(r6(a.feed)),
                a.layer,
                py_bool(a.laser)
            ),
            MotionItem::CutSpline(sp) => {
                let ctrl: Vec<String> = sp.ctrl.iter().map(|&p| py_pt(p)).collect();
                let knots: Vec<String> = sp.knots.iter().map(|&k| py_float_repr(r6(k))).collect();
                let samp: Vec<String> = sp.sampled.iter().map(|&p| py_pt(p)).collect();
                format!(
                    "CutSpline([{}], [{}], [{}], {}, {}, {})",
                    ctrl.join(", "),
                    knots.join(", "),
                    samp.join(", "),
                    py_float_repr(r6(sp.feed)),
                    sp.layer,
                    py_bool(sp.laser)
                )
            }
            MotionItem::Pierce(p) => format!(
                "Pierce({}, {}, {}, [])",
                py_pt(p.point),
                p.layer,
                py_float_repr(r6(p.time_s))
            ),
            MotionItem::LaserOn(lo) => format!("LaserOn({},)", lo.layer),
            MotionItem::LaserOff => "LaserOff()".to_string(),
            MotionItem::LayerChange(lc) => format!("LayerChange({},)", lc.layer),
            MotionItem::Delay(d) => format!("Delay({},)", py_float_repr(r6(d.seconds))),
            MotionItem::Io(io) => format!("IO({}, {})", io.port, py_bool(io.value)),
            MotionItem::Follow(f) => format!("Follow({},)", py_bool(f.enable)),
            MotionItem::Marker(m) => {
                let info = match &m.info {
                    None => "None".to_string(),
                    Some(map) => format!("{map:?}"),
                };
                format!("Marker('{}', {}, {}, {})", m.kind, m.part, m.contour, info)
            }
        };
        h.text(&s);
    }
    h.hex()
}

fn toolpath_order(items: &[MotionItem]) -> Vec<[i64; 2]> {
    let mut out = Vec::new();
    for it in items {
        if let MotionItem::Marker(m) = it
            && matches!(m.kind.as_str(), "contour_start" | "start" | "contour")
        {
            out.push([m.part as i64, m.contour as i64]);
        }
    }
    if out.is_empty() {
        for it in items {
            if let MotionItem::Marker(m) = it
                && m.contour >= 0
            {
                let k = [m.part as i64, m.contour as i64];
                if out.last() != Some(&k) {
                    out.push(k);
                }
            }
        }
    }
    out
}

// ----------------------------------------------------------------------------- Paths & Inputs
fn rust_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fixtures_dir() -> PathBuf {
    rust_root().join("test-fixtures")
}

fn golden_py_dir() -> PathBuf {
    fixtures_dir().join("golden")
}

fn golden_rust_dir() -> PathBuf {
    fixtures_dir().join("golden_rust")
}

fn dxf_fixtures_dir() -> PathBuf {
    fixtures_dir().join("files/dxf")
}

fn load_json(path: &Path) -> Value {
    let txt = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    serde_json::from_str(&txt).unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()))
}

fn dump_json_sorted(path: &Path, val: &Value) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let sorted = sort_json_keys(val);
    let mut out = serde_json::to_string_pretty(&sorted).unwrap();
    out.push('\n');
    std::fs::write(path, out).unwrap();
}

fn sort_json_keys(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for k in keys {
                out.insert(k.clone(), sort_json_keys(&map[k]));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(sort_json_keys).collect()),
        other => other.clone(),
    }
}

fn text_font_fingerprint() -> Value {
    let font_path = rust_root().join("assets/fonts/NotoSansSC-Regular-subset.otf");
    let font_bytes = std::fs::read(&font_path).unwrap();
    let font_sha256 = h_bytes(&font_bytes);

    // Probe `"Ag8&"` at height 10.0 through the exact DXF TEXT import path.
    let probe_dxf = "0\nSECTION\n2\nENTITIES\n0\nTEXT\n8\n0\n10\n0.0\n20\n0.0\n40\n10.0\n1\nAg8&\n0\nENDSEC\n0\nEOF\n";
    let opts = DxfImportOptions {
        mode: DxfMode::Faithful,
        units: Some("mm".to_string()),
        ..DxfImportOptions::default()
    };
    let doc = import_dxf_bytes(probe_dxf.as_bytes(), &opts).unwrap();
    let mut h = CanonicalHasher::new();
    for p in &doc.parts {
        for c in &p.contours {
            for s in &c.segments {
                let a = s.start();
                let b = s.end();
                h.floats(&[a.x, a.y, b.x, b.y]);
            }
        }
    }
    json!({
        "family": "Noto Sans SC",
        "asset": "assets/fonts/NotoSansSC-Regular-subset.otf",
        "font_sha256": font_sha256,
        "probe": h.hex(),
    })
}

fn sample_docs() -> Vec<(String, Document, bool)> {
    let mut out = Vec::new();
    for (stem, file_name) in [
        ("sample_v5", "files/sample_v5.chf"),
        ("sample_v9", "files/sample_v9.chf"),
    ] {
        let raw = std::fs::read(fixtures_dir().join(file_name)).unwrap();
        let doc = loads_chf(&raw).unwrap();
        out.push((format!("chf/{stem}"), doc, false));
    }

    let dxf_dir = dxf_fixtures_dir();
    let mut dxf_paths: Vec<PathBuf> = std::fs::read_dir(&dxf_dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dxf_dir.display()))
        .filter_map(|ent| ent.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("dxf"))
        .collect();
    dxf_paths.sort();

    let opts = DxfImportOptions {
        mode: DxfMode::Faithful,
        units: Some("mm".to_string()),
        ..DxfImportOptions::default()
    };
    for p in dxf_paths {
        let stem = p.file_stem().unwrap().to_str().unwrap().to_string();
        let doc = import_dxf(&p, &opts)
            .unwrap_or_else(|e| panic!("import_dxf failed on {}: {e}", p.display()));
        let host = doc
            .extra
            .get("texts")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty())
            || doc
                .parts
                .iter()
                .any(|part| part.contours.iter().any(|c| c.extra.contains_key("text")));
        out.push((format!("dxf/{stem}"), doc, host));
    }
    out
}

fn mk_rect(x: f64, y: f64, w: f64, h: f64) -> Contour {
    let pts = [
        Point::new(x, y),
        Point::new(x + w, y),
        Point::new(x + w, y + h),
        Point::new(x, y + h),
    ];
    Contour::new(
        (0..4)
            .map(|i| Segment::Line(Line::new(pts[i], pts[(i + 1) % 4])))
            .collect(),
        true,
    )
}

fn mk_circle(cx: f64, cy: f64, r: f64, ccw: bool) -> Contour {
    let s = Point::new(cx + r, cy);
    Contour::new(
        vec![Segment::Arc(Arc::new(s, s, Point::new(cx, cy), ccw))],
        true,
    )
}

fn mk_polyline(rnd: &mut PyMt19937, cx: f64, cy: f64, r: f64, closed: bool) -> Contour {
    let n = rnd.randint(3, 9) as usize;
    let mut angs: Vec<f64> = (0..n).map(|_| rnd.uniform(0.0, 2.0 * PI)).collect();
    angs.sort_by(|a, b| a.total_cmp(b));
    let pts: Vec<Point> = angs
        .into_iter()
        .map(|a| {
            let rx = r * rnd.uniform(0.45, 1.0);
            let ry = r * rnd.uniform(0.45, 1.0);
            Point::new(cx + rx * a.cos(), cy + ry * a.sin())
        })
        .collect();
    let m = if closed { n } else { n - 1 };
    let mut segs = Vec::with_capacity(m);
    for i in 0..m {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        let l = py_vector_norm(a.x - b.x, a.y - b.y);
        if l > 1.0 && rnd.random() < 0.25 {
            let mx = (a.x + b.x) / 2.0;
            let my = (a.y + b.y) / 2.0;
            let nx = -(b.y - a.y) / l;
            let ny = (b.x - a.x) / l;
            let u_d = rnd.uniform(0.3, 1.5);
            let sign = if rnd.randbelow(2) == 0 { -1.0 } else { 1.0 };
            let d = u_d * l / 2.0 * sign;
            let ccw = rnd.random() < 0.5;
            segs.push(Segment::Arc(Arc::new(
                a,
                b,
                Point::new(mx + nx * d, my + ny * d),
                ccw,
            )));
        } else {
            segs.push(Segment::Line(Line::new(a, b)));
        }
    }
    Contour::new(segs, closed)
}

fn mk_craft(rnd: &mut PyMt19937, layer: i32, length: f64) -> Craft {
    let mut cr = Craft {
        layer,
        ..Default::default()
    };
    cr.lead_in = LeadParams {
        kind: rnd.choice(&[0, 1, 1, 2, 3]),
        angle_deg: rnd.uniform(30.0, 150.0),
        length: rnd.uniform(0.5, 5.0),
        radius: rnd.uniform(0.5, 3.0),
        at_corner: rnd.random() < 0.2,
    };
    cr.lead_out = LeadParams {
        kind: rnd.choice(&[0, 0, 0, 1, 2]),
        angle_deg: rnd.uniform(30.0, 150.0),
        length: rnd.uniform(0.3, 3.0),
        radius: rnd.uniform(0.3, 2.0),
        at_corner: false,
    };
    cr.kerf_comp = rnd.choice(&[-1, -1, 0, 1]);
    cr.kerf_width = if cr.kerf_comp >= 0 {
        rnd.uniform(0.05, 0.4)
    } else {
        0.0
    };
    if rnd.random() < 0.4 && length > 5.0 {
        let count = rnd.randint(1, 3) as usize;
        let mut pos: Vec<f64> = (0..count).map(|_| rnd.uniform(0.0, length)).collect();
        pos.sort_by(|a, b| a.total_cmp(b));
        let jw = rnd.uniform(0.3, 1.5);
        cr.joint_width = Some(jw);
        cr.micro_joints = pos.into_iter().map(|p| MicroJoint::new(p, jw)).collect();
    }
    let oc = rnd.random();
    if oc < 0.2 {
        cr.overcut = Some(rnd.uniform(0.3, 2.0));
    } else if oc < 0.35 {
        cr.overcut = Some(-rnd.uniform(0.3, 1.5));
    }
    cr
}

fn random_doc(seed: u64) -> (Document, CamParams, Machine, bool) {
    let mut rnd = PyMt19937::seed_u64(seed);
    let mut layers = IndexMap::new();
    let n_layers = rnd.randint(1, 3) as i32;
    for li in 1..=n_layers {
        let mut lp = LayerParams::new(li);
        lp.speed = rnd.uniform(20.0, 250.0);
        lp.power_pct = rnd.uniform(10.0, 100.0);
        lp.frequency_hz = rnd.choice(&[1000.0, 5000.0, 20000.0]);
        lp.duty_pct = rnd.uniform(20.0, 100.0);
        layers.insert(li, lp);
    }
    let mut parts = Vec::new();
    let n_parts = rnd.randint(1, 5) as usize;
    for _ in 0..n_parts {
        let layer = rnd.randint(1, n_layers as i64) as i32;
        let x = rnd.uniform(0.0, 250.0);
        let y = rnd.uniform(0.0, 160.0);
        let kind = rnd.random();
        let mut contours = Vec::new();
        if kind < 0.35 {
            let w = rnd.uniform(4.0, 60.0);
            let h = rnd.uniform(4.0, 40.0);
            contours.push(mk_rect(x, y, w, h));
            if rnd.random() < 0.4 && w.min(h) > 8.0 {
                let r = rnd.uniform(1.0, w.min(h) / 4.0);
                let ccw = rnd.random() < 0.5;
                contours.push(mk_circle(x + w / 2.0, y + h / 2.0, r, ccw));
            }
        } else if kind < 0.65 {
            let r = rnd.uniform(0.6, 25.0);
            let ccw = rnd.random() < 0.7;
            contours.push(mk_circle(x, y, r, ccw));
        } else {
            let r = rnd.uniform(3.0, 30.0);
            let closed = rnd.random() < 0.85;
            contours.push(mk_polyline(&mut rnd, x, y, r, closed));
        }
        let len0 = contours[0].length();
        let craft = mk_craft(&mut rnd, layer, len0);
        parts.push(Part::new(String::new(), contours, craft));
    }
    let doc = Document::new(parts, layers);
    let cam = CamParams {
        sort_mode: rnd.choice(&SORT_MODES),
        small_first: rnd.random() < 0.3,
        start_mode: rnd.choice(&[0, 1, 2, 3]),
        start_percent: rnd.uniform(0.0, 1.0),
        return_to_origin: rnd.random() < 0.3,
        leads_on_open: rnd.random() < 0.2,
        enable_kerf: true,
        enable_microjoints: true,
    };
    let ppm = rnd.choice(&[100.0, 100.0, 1000.0]);
    let machine = Machine {
        pulses_per_mm_x: ppm,
        pulses_per_mm_y: ppm,
        smooth: rnd.random() < 0.7,
        ..Machine::default()
    };
    let dry = rnd.random() < 0.1;
    (doc, cam, machine, dry)
}

fn order_docs(samples: &[(String, Document, bool)]) -> Vec<(String, Document, bool)> {
    let mut out = samples.to_vec();
    for seed in 1000..1020u64 {
        let (doc, _, _, _) = random_doc(seed);
        out.push((format!("random/seed{seed}"), doc, false));
    }
    out
}

fn motion_paths() -> Vec<(String, Vec<Segment>)> {
    let poly = |pts: &[(f64, f64)], closed: bool| -> Vec<Segment> {
        let n = pts.len();
        let m = if closed { n } else { n - 1 };
        (0..m)
            .map(|i| {
                let a = pts[i];
                let b = pts[(i + 1) % n];
                Segment::Line(Line::new(Point::new(a.0, a.1), Point::new(b.0, b.1)))
            })
            .collect()
    };
    let mut out = Vec::new();
    for l in [0.05, 0.4, 3.0, 25.0, 400.0] {
        out.push((format!("line_{l:?}"), poly(&[(0.0, 0.0), (l, 0.0)], false)));
    }
    out.push((
        "square_50".to_string(),
        poly(&[(0.0, 0.0), (50.0, 0.0), (50.0, 50.0), (0.0, 50.0)], true),
    ));
    out.push((
        "triangle_sharp".to_string(),
        poly(&[(0.0, 0.0), (40.0, 0.0), (0.0, 3.0)], true),
    ));
    let zz: Vec<(f64, f64)> = (0..24)
        .map(|i| {
            (
                i as f64 * 1.7,
                ((i % 2) as f64) * (0.5 + 0.3 * ((i % 5) as f64)),
            )
        })
        .collect();
    out.push(("zigzag".to_string(), poly(&zz, false)));
    out.push((
        "obtuse_chain".to_string(),
        poly(
            &[
                (0.0, 0.0),
                (10.0, 0.0),
                (20.0, 2.0),
                (30.0, 6.0),
                (38.0, 14.0),
                (42.0, 25.0),
            ],
            false,
        ),
    ));
    for r in [0.5, 2.0, 10.0, 60.0] {
        out.push((
            format!("circle_{r:?}"),
            vec![
                Segment::Arc(Arc::new(
                    Point::new(r, 0.0),
                    Point::new(-r, 0.0),
                    Point::origin(),
                    true,
                )),
                Segment::Arc(Arc::new(
                    Point::new(-r, 0.0),
                    Point::new(r, 0.0),
                    Point::origin(),
                    true,
                )),
            ],
        ));
    }
    out.push((
        "slot".to_string(),
        vec![
            Segment::Line(Line::new(Point::new(0.0, 0.0), Point::new(30.0, 0.0))),
            Segment::Arc(Arc::new(
                Point::new(30.0, 0.0),
                Point::new(30.0, 10.0),
                Point::new(30.0, 5.0),
                true,
            )),
            Segment::Line(Line::new(Point::new(30.0, 10.0), Point::new(0.0, 10.0))),
            Segment::Arc(Arc::new(
                Point::new(0.0, 10.0),
                Point::new(0.0, 0.0),
                Point::new(0.0, 5.0),
                true,
            )),
        ],
    ));
    out.push((
        "arc_tangent_line".to_string(),
        vec![
            Segment::Arc(Arc::new(
                Point::new(0.0, 0.0),
                Point::new(10.0, 10.0),
                Point::new(0.0, 10.0),
                true,
            )),
            Segment::Line(Line::new(Point::new(10.0, 10.0), Point::new(10.0, 40.0))),
            Segment::Arc(Arc::new(
                Point::new(10.0, 40.0),
                Point::new(14.0, 44.0),
                Point::new(14.0, 40.0),
                false,
            )),
        ],
    ));
    for seed in 0..6u64 {
        let mut rnd = PyMt19937::seed_u64(500 + seed);
        let mut pts = vec![(0.0, 0.0)];
        let count = rnd.randint(4, 14) as usize;
        for _ in 0..count {
            let a = rnd.uniform(0.0, 2.0 * PI);
            let d = rnd.uniform(0.2, 20.0);
            let last = *pts.last().unwrap();
            pts.push((last.0 + d * a.cos(), last.1 + d * a.sin()));
        }
        out.push((format!("random_poly_{seed}"), poly(&pts, false)));
    }
    out
}

fn plain_path_points(moves: &[SmoothMove], corner_tol: f64) -> Vec<PathPoint> {
    let mut pts = vec![PathPoint::new(0.0, R_STRAIGHT, moves[0].feed)];
    let mut s = 0.0;
    let mv_len = |m: &SmoothMove| match m.segment {
        Segment::Line(l) => py_vector_norm(l.end.x - l.start.x, l.end.y - l.start.y),
        Segment::Arc(a) => a.length(),
    };
    let mv_tan = |m: &SmoothMove, at_end: bool| -> [f64; 2] {
        let t = match m.segment {
            Segment::Line(l) => [l.end.x - l.start.x, l.end.y - l.start.y],
            Segment::Arc(a) => {
                let p = if at_end { a.end } else { a.start };
                let rx = p.x - a.center.x;
                let ry = p.y - a.center.y;
                if a.ccw { [-ry, rx] } else { [ry, -rx] }
            }
        };
        let n = py_vector_norm(t[0], t[1]);
        let d = if n == 0.0 { 1.0 } else { n };
        [t[0] / d, t[1] / d]
    };
    for (i, m) in moves.iter().enumerate() {
        let l = mv_len(m);
        let feed = m.feed;
        let r = match m.segment {
            Segment::Arc(a) => a.radius(),
            Segment::Line(_) => R_STRAIGHT,
        };
        if l > 1e-6 {
            pts.push(PathPoint::new(s + l * 1.0 / 3.0, r, feed));
            pts.push(PathPoint::new(s + l * 2.0 / 3.0, r, feed));
        }
        s += l;
        if i + 1 < moves.len() {
            let t0 = mv_tan(m, true);
            let t1 = mv_tan(&moves[i + 1], false);
            let dot = (t0[0] * t1[0] + t0[1] * t1[1]).clamp(-1.0, 1.0);
            let defl = dot.acos();
            let mut rc = if defl < 1e-6 {
                R_STRAIGHT
            } else {
                let c = (defl.min(PI - 1e-6) / 2.0).cos();
                (corner_tol * c / (1.0 - c)).max(1e-4)
            };
            if let Segment::Arc(na) = moves[i + 1].segment {
                rc = rc.min(na.radius());
            }
            if matches!(m.segment, Segment::Arc(_)) {
                rc = rc.min(r);
            }
            pts.push(PathPoint::new(s, rc, feed.min(moves[i + 1].feed)));
        } else {
            pts.push(PathPoint::new(s, r, feed));
        }
    }
    let mut out = vec![pts[0]];
    for p in pts.into_iter().skip(1) {
        let last = out.last_mut().unwrap();
        if p.s - last.s > 1e-9 {
            out.push(p);
        } else {
            last.radius = last.radius.min(p.radius);
            last.feed = last.feed.min(p.feed);
        }
    }
    out
}

fn plain_at(moves: &[SmoothMove], cum: &[f64], s: f64) -> [f64; 2] {
    let pos = cum.partition_point(|&v| v <= s);
    let i = pos.saturating_sub(1).min(moves.len() - 1);
    let l = cum[i + 1] - cum[i];
    let u = if l <= 0.0 {
        0.0
    } else {
        ((s - cum[i]) / l).clamp(0.0, 1.0)
    };
    let p = moves[i].segment.point_at(u);
    [p.x, p.y]
}

fn limit_small_circle(pts: &mut [PathPoint], moves: &[SmoothMove], ratio: f64) {
    let mut prims: Vec<SmoothMove> = Vec::new();
    for &m in moves {
        if let (Some(prev), Segment::Arc(a)) = (prims.last_mut(), m.segment)
            && let Segment::Arc(pa) = prev.segment
            && py_vector_norm(pa.center.x - a.center.x, pa.center.y - a.center.y) <= 1e-6
            && pa.ccw == a.ccw
            && py_vector_norm(pa.end.x - a.start.x, pa.end.y - a.start.y) <= 1e-6
        {
            prev.segment = Segment::Arc(Arc::new(pa.start, a.end, pa.center, pa.ccw));
            continue;
        }
        prims.push(m);
    }
    let last_arc = match moves.last().map(|m| m.segment) {
        Some(Segment::Arc(a)) if prims.len() < 4 => a,
        _ => return,
    };
    let r = py_vector_norm(
        last_arc.start.x - last_arc.center.x,
        last_arc.start.y - last_arc.center.y,
    );
    let mut sweep = 0.0;
    for m in moves.iter().rev() {
        if let Segment::Arc(a) = m.segment
            && py_vector_norm(
                a.center.x - last_arc.center.x,
                a.center.y - last_arc.center.y,
            ) <= 1e-6
        {
            sweep += if r > 0.0 { a.length() / r } else { 0.0 };
            continue;
        }
        break;
    }
    if !(r <= 6.0 && sweep > 4.71238898038469) {
        return;
    }
    let lim = (r * 0.05).min(0.5);
    for p in pts.iter_mut() {
        if (p.radius - r).abs() <= lim {
            p.radius *= ratio;
        }
    }
}

// ----------------------------------------------------------------------------- Record builders
fn job_frames(job: &CompiledJob, first_seq: u32) -> Vec<Vec<u32>> {
    if job.wire.is_empty() {
        return Vec::new();
    }
    let mut groups: Vec<Vec<Vec<u32>>> = Vec::with_capacity(job.starts.len().max(1));
    if job.starts.is_empty() {
        for w in &job.wire {
            groups.push(vec![w.clone()]);
        }
    } else {
        for i in 0..job.starts.len() {
            let a = job.starts[i];
            let b = job
                .starts
                .get(i + 1)
                .copied()
                .unwrap_or(job.wire.len())
                .min(job.wire.len());
            if b > a {
                groups.push(job.wire[a..b].to_vec());
            }
        }
    }
    build_fifo_frames_grouped(&groups, first_seq, FIFO_MAX_BYTES)
}

fn job_record(doc: &Document, cam: &CamParams, job: &CompiledJob, machine: &Machine) -> Value {
    let frames = job_frames(job, 1);
    let op_step = Op::Step as u32;
    let mut steps = 0u64;
    let mut process_items = 0u64;
    let mut end_px = 0i64;
    let mut end_py = 0i64;
    for w in &job.wire {
        if let Some(&hdr) = w.first() {
            if (hdr & 0xFFFF) == op_step {
                steps += 1;
                if w.len() >= 3 {
                    let (dx, dy, _, _, _) = decode_step(&w[1..3]).unwrap();
                    end_px += dx as i64;
                    end_py += dy as i64;
                }
            } else {
                process_items += 1;
            }
        }
    }
    let items = build_toolpath(doc, cam);
    let pierces = items
        .iter()
        .filter(|it| matches!(it, MotionItem::Pierce(_)))
        .count() as u64;
    let duration_s = (steps as f64) * machine.period_ms * 1e-3;
    let markers: Vec<[i64; 3]> = job
        .markers
        .iter()
        .map(|&(idx, part, contour)| [idx as i64, part as i64, contour as i64])
        .collect();
    let cut_blocks: Vec<[i64; 3]> = job
        .cut_blocks
        .iter()
        .map(|&(a, b, ly)| [a as i64, b as i64, ly as i64])
        .collect();

    json!({
        "wire": h_rows_u32(&job.wire),
        "items": job.wire.len(),
        "steps": steps,
        "duration_s": duration_s,
        "frames": h_rows_u32(&frames),
        "n_frames": frames.len(),
        "start_pulses": [0, 0],
        "end_pulses": [end_px, end_py],
        "markers": h_rows_i64_3(&markers),
        "cut_blocks": h_rows_i64_3(&cut_blocks),
        "overspeed_periods": job.overspeed_steps,
        "pierces": pierces,
        "process_items": process_items,
        "approx": {
            "pulse_carry": [job.pulse_carry[0], job.pulse_carry[1]],
            "laser_on_length_mm": job.laser_on_length_mm,
            "rapid_length_mm": job.rapid_length_mm,
            "process_time_s": job.process_time_s,
            "estimate_total_s": job.estimate_total_s,
        },
    })
}

fn job_exemplar(job: &CompiledJob, n: usize) -> Value {
    let fr = job_frames(job, 1);
    let head_len = n.min(job.wire.len());
    let tail_start = job.wire.len().saturating_sub(8);
    let markers_head: Vec<[i64; 3]> = job
        .markers
        .iter()
        .take(8)
        .map(|&(idx, part, contour)| [idx as i64, part as i64, contour as i64])
        .collect();
    json!({
        "wire_head": &job.wire[..head_len],
        "wire_tail": &job.wire[tail_start..],
        "frames_head": fr.iter().take(2).collect::<Vec<_>>(),
        "markers_head": markers_head,
    })
}

// ----------------------------------------------------------------------------- Group generators
fn gen_chf(samples: &[(String, Document, bool)]) -> Map<String, Value> {
    let mut out = Map::new();
    for (name, doc, host) in samples {
        let rec = if name.starts_with("chf/") {
            let b = dumps_chf(doc, doc.version).unwrap();
            let src =
                std::fs::read(fixtures_dir().join(format!("files/{}.chf", &name[4..]))).unwrap();
            json!({
                "bytes": h_bytes(&b),
                "size": b.len(),
                "identical_to_source": b == src,
                "host_dependent": host,
            })
        } else {
            let b = dumps_chf(doc, 9).unwrap();
            json!({
                "bytes": h_bytes(&b),
                "size": b.len(),
                "host_dependent": host,
            })
        };
        out.insert(name.clone(), rec);
    }
    for seed in (0..N_RANDOM).step_by(6) {
        let (doc, _, _, _) = random_doc(seed);
        let b = dumps_chf(&doc, 9).unwrap();
        out.insert(
            format!("random/seed{seed:03}"),
            json!({
                "bytes": h_bytes(&b),
                "size": b.len(),
            }),
        );
    }
    out
}

fn gen_motion(ex: &mut Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    let paths = motion_paths();
    let base = PlannerParams::default();
    let slow = PlannerParams {
        start_slow_len: 2.0,
        start_slow_vel: 20.0,
        end_slow_len: 1.5,
        end_slow_vel: 15.0,
        ..base
    };
    let configs: [(&str, bool, PlannerParams, f64, bool, f64); 6] = [
        ("smooth_f100", true, base, 100.0, false, 0.6),
        ("plain_f100", false, base, 100.0, false, 0.6),
        ("smooth_f30", true, base, 30.0, false, 0.6),
        ("smooth_f400", true, base, 400.0, false, 0.6),
        ("slowends_f150", true, slow, 150.0, false, 0.6),
        ("smallcircle_f200", true, base, 200.0, true, 0.6),
    ];

    for (cname, smooth_on, cut_prm, feed, small_circle, small_ratio) in configs {
        for (pname, segs) in &paths {
            let key = format!("plan/{pname}#{cname}");
            let moves: Vec<SmoothMove> = segs
                .iter()
                .map(|&s| SmoothMove::new(s, true, feed))
                .collect();
            let mut prm = cut_prm;
            prm.max_vel = prm.max_vel.max(feed);
            let (mut pts, sm_opt) = if smooth_on {
                let (p, sm) = smooth_moves_to_planner(&moves, 0.05, true, 1.0, 1.0, None, None);
                (p, Some(sm))
            } else {
                (plain_path_points(&moves, 0.05), None)
            };
            if small_circle {
                limit_small_circle(&mut pts, &moves, small_ratio);
            }
            let plan = plan_velocity(&pts, &prm);
            let s = plan.sample();
            let mut xy = Vec::with_capacity(s.len() * 2);
            if let Some(ref sm) = sm_opt {
                for &v in &s {
                    let p = sm.point_at(v);
                    xy.push(p[0]);
                    xy.push(p[1]);
                }
            } else {
                let mut cum = vec![0.0];
                for m in &moves {
                    let l = match m.segment {
                        Segment::Line(l) => {
                            py_vector_norm(l.end.x - l.start.x, l.end.y - l.start.y)
                        }
                        Segment::Arc(a) => a.length(),
                    };
                    cum.push(*cum.last().unwrap() + l);
                }
                for &v in &s {
                    let p = plain_at(&moves, &cum, v);
                    xy.push(p[0]);
                    xy.push(p[1]);
                }
            }
            if cname == "smooth_f100"
                && matches!(pname.as_str(), "square_50" | "circle_2.0" | "slot")
            {
                let tail_start = s.len().saturating_sub(8);
                ex.insert(
                    format!("motion/{key}"),
                    json!({
                        "samples_head": &s[..s.len().min(32)],
                        "samples_tail": &s[tail_start..],
                    }),
                );
            }
            out.insert(
                key,
                json!({
                    "n": s.len(),
                    "samples": h_floats(&s),
                    "xy": h_floats(&xy),
                    "point_vel": h_floats(&plan.point_vel),
                    "blocks": plan.blocks.len(),
                    "approx": {
                        "duration": plan.duration,
                        "length": plan.length,
                    },
                }),
            );
        }
    }

    for (pname, segs) in &paths {
        let moves: Vec<SmoothMove> = segs
            .iter()
            .map(|&s| SmoothMove::new(s, true, 0.0))
            .collect();
        for tol in [0.01, 0.05, 0.3] {
            let key = format!("smooth/{pname}#tol{tol}");
            let sm = compile_smoother_moves(&moves, tol, true, 1.0, 1.0, None, None);
            let nodes = sm.nodes();
            let mut flat = Vec::with_capacity(nodes.len() * 3);
            for nd in &nodes {
                flat.push(nd.s);
                flat.push(nd.radius);
                flat.push(nd.factor);
            }
            if matches!(pname.as_str(), "square_50" | "zigzag") && tol == 0.05 {
                let head: Vec<[f64; 3]> = nodes
                    .iter()
                    .take(24)
                    .map(|nd| [nd.s, nd.radius, nd.factor])
                    .collect();
                ex.insert(format!("motion/{key}"), json!({ "nodes_head": head }));
            }
            out.insert(
                key,
                json!({
                    "n": nodes.len(),
                    "nodes": h_floats(&flat),
                }),
            );
        }
    }
    out
}

fn gen_orders(samples: &[(String, Document, bool)]) -> Map<String, Value> {
    let mut out = Map::new();
    for (name, doc, host) in order_docs(samples) {
        for mode in SORT_MODES {
            for sf in [false, true] {
                let key = format!("{name}#mode{mode}{}", if sf { "_small" } else { "" });
                let cam = CamParams {
                    sort_mode: mode,
                    small_first: sf,
                    start_mode: 3, // Python CamParams default
                    ..CamParams::default()
                };
                let items = build_toolpath(&doc, &cam);
                let order = toolpath_order(&items);
                let mut rec = json!({
                    "n": order.len(),
                    "order_hash": h_rows_i64(&order),
                    "items_hash": items_hash(&items),
                    "host_dependent": host,
                });
                if order.len() <= 64 {
                    rec["order"] = json!(order);
                } else {
                    rec["order_head"] = json!(&order[..32]);
                }
                out.insert(key, rec);
            }
        }
    }
    out
}

fn sample_configs() -> Vec<(&'static str, CamParams, Machine)> {
    vec![
        (
            "default",
            CamParams {
                sort_mode: 5,
                start_mode: 3,
                ..CamParams::default()
            },
            Machine::default(),
        ),
        (
            "bands_nosmooth_ppm1000",
            CamParams {
                sort_mode: 1,
                start_mode: 0,
                return_to_origin: true,
                ..CamParams::default()
            },
            Machine {
                smooth: false,
                pulses_per_mm_x: 1000.0,
                pulses_per_mm_y: 1000.0,
                ..Machine::default()
            },
        ),
    ]
}

fn gen_jobs_samples(
    samples: &[(String, Document, bool)],
    ex: &mut Map<String, Value>,
) -> Map<String, Value> {
    let mut out = Map::new();
    let proc_cfg = ProcessConfig::default();
    for (name, doc, host) in samples {
        for (cname, cam, machine) in sample_configs() {
            let key = format!("{name}#{cname}");
            let job = compile_job(doc, &cam, &machine, &proc_cfg, false).unwrap();
            let mut rec = job_record(doc, &cam, &job, &machine);
            rec["host_dependent"] = json!(host);
            if matches!(name.as_str(), "chf/sample_v5" | "dxf/basic_r2000") && cname == "default" {
                ex.insert(format!("jobs_samples/{key}"), job_exemplar(&job, 48));
            }
            out.insert(key, rec);
        }
    }
    out
}

fn gen_jobs_random(ex: &mut Map<String, Value>) -> (Map<String, Value>, usize) {
    let mut out = Map::new();
    let proc_cfg = ProcessConfig::default();
    let mut parallel_checked = 0usize;
    for seed in 0..N_RANDOM {
        let (doc, cam, machine, dry) = random_doc(seed);
        let serial = compile_job(&doc, &cam, &machine, &proc_cfg, dry).unwrap();
        let parallel = compile_job_parallel(&doc, &cam, &machine, &proc_cfg, dry).unwrap();
        let s_frames = job_frames(&serial, 1);
        let p_frames = job_frames(&parallel, 1);
        assert_eq!(
            h_rows_u32(&s_frames),
            h_rows_u32(&p_frames),
            "seed{seed:03}: serial vs rayon parallel frames mismatch"
        );
        assert_eq!(
            h_rows_u32(&serial.wire),
            h_rows_u32(&parallel.wire),
            "seed{seed:03}: serial vs rayon parallel wire mismatch"
        );
        assert_eq!(
            serial.pulse_carry[0].to_bits(),
            parallel.pulse_carry[0].to_bits(),
            "seed{seed:03}: pulse_carry[0] mismatch"
        );
        assert_eq!(
            serial.pulse_carry[1].to_bits(),
            parallel.pulse_carry[1].to_bits(),
            "seed{seed:03}: pulse_carry[1] mismatch"
        );
        assert_eq!(
            serial.estimate_total_s.to_bits(),
            parallel.estimate_total_s.to_bits(),
            "seed{seed:03}: estimate_total_s mismatch"
        );
        assert_eq!(
            serial.markers, parallel.markers,
            "seed{seed:03}: markers mismatch"
        );
        assert_eq!(
            serial.cut_blocks, parallel.cut_blocks,
            "seed{seed:03}: cut_blocks mismatch"
        );
        parallel_checked += 1;

        let rec = job_record(&doc, &cam, &serial, &machine);
        if seed < 3 {
            ex.insert(
                format!("jobs_random/seed{seed:03}"),
                job_exemplar(&serial, 24),
            );
        }
        out.insert(format!("seed{seed:03}"), rec);
    }
    (out, parallel_checked)
}

// ----------------------------------------------------------------------------- Comparison helpers
fn close_val(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let xf = x.as_f64().unwrap();
            let yf = y.as_f64().unwrap();
            (xf - yf).abs() <= APPROX_TOL * xf.abs().max(yf.abs()).max(1.0)
        }
        (Value::Array(xa), Value::Array(ya)) => {
            xa.len() == ya.len() && xa.iter().zip(ya.iter()).all(|(x, y)| close_val(x, y))
        }
        (Value::Object(xm), Value::Object(ym)) => {
            xm.len() == ym.len()
                && xm
                    .iter()
                    .all(|(k, x)| ym.get(k).is_some_and(|y| close_val(x, y)))
        }
        _ => a == b,
    }
}

fn diff_fields(want: &Value, got: &Value, ignore: &[&str]) -> Vec<String> {
    let wm = want.as_object().unwrap();
    let gm = got.as_object().unwrap();
    let mut keys: BTreeSet<&String> = wm.keys().chain(gm.keys()).collect();
    for ign in ignore {
        keys.remove(&ign.to_string());
    }
    let mut out = Vec::new();
    for k in keys {
        match (wm.get(k), gm.get(k)) {
            (Some(a), Some(b)) if k == "approx" => {
                if !close_val(a, b) {
                    out.push(k.clone());
                }
            }
            (Some(a), Some(b)) => {
                if a != b {
                    out.push(k.clone());
                }
            }
            _ => out.push(k.clone()),
        }
    }
    out
}

fn compare_vs_python(
    group: &str,
    got_cases: &Map<String, Value>,
    ignore_fields: &[&str],
) -> (usize, usize, Vec<(String, Vec<String>)>) {
    let py = load_json(&golden_py_dir().join(format!("{group}.json")));
    let py_cases = py["cases"].as_object().unwrap();
    let mut exact = 0usize;
    let mut diffs = Vec::new();
    for (k, py_rec) in py_cases {
        let Some(rs_rec) = got_cases.get(k) else {
            diffs.push((k.clone(), vec!["MISSING".to_string()]));
            continue;
        };
        let f = diff_fields(py_rec, rs_rec, ignore_fields);
        if f.is_empty() {
            exact += 1;
        } else {
            diffs.push((k.clone(), f));
        }
    }
    (exact, py_cases.len(), diffs)
}

#[test]
fn full_1238_goldens_and_parallel_identity() {
    let samples = sample_docs();
    assert_eq!(samples.len(), 13, "expected 2 .chf + 11 .dxf sample docs");

    let mut ex = Map::new();
    let chf_cases = gen_chf(&samples);
    assert_eq!(chf_cases.len(), 63);
    let motion_cases = gen_motion(&mut ex);
    assert_eq!(motion_cases.len(), 189);
    let orders_cases = gen_orders(&samples);
    assert_eq!(orders_cases.len(), 660);
    let jobs_samples_cases = gen_jobs_samples(&samples, &mut ex);
    assert_eq!(jobs_samples_cases.len(), 26);
    let (jobs_random_cases, parallel_checked) = gen_jobs_random(&mut ex);
    assert_eq!(jobs_random_cases.len(), 300);
    assert_eq!(parallel_checked, 300);

    let total = chf_cases.len()
        + motion_cases.len()
        + orders_cases.len()
        + jobs_samples_cases.len()
        + jobs_random_cases.len();
    assert_eq!(total, 1238);

    // Optional cross-comparison report against original Python+GEOS goldens.
    if std::env::var_os("RSLASER_COMPARE_PY_GOLDEN").is_some() {
        let (ce, ct, cd) = compare_vs_python("chf", &chf_cases, &[]);
        println!(
            "=== PY COMPARE: chf {ce}/{ct} exact ({} diffs) ===",
            cd.len()
        );
        for (k, f) in &cd {
            println!("  chf/{k}: {f:?}");
        }

        let (me, mt, md) = compare_vs_python("motion", &motion_cases, &[]);
        println!(
            "=== PY COMPARE: motion {me}/{mt} exact ({} diffs) ===",
            md.len()
        );
        for (k, f) in md.iter().take(20) {
            println!("  motion/{k}: {f:?}");
        }

        let (oe, ot, od) = compare_vs_python("orders", &orders_cases, &["items_hash"]);
        let mut by_mode = std::collections::BTreeMap::<String, (usize, usize)>::new();
        for (k, _) in &orders_cases {
            let mode = k.split("#mode").nth(1).unwrap().to_string();
            let e = by_mode.entry(mode).or_insert((0, 0));
            e.1 += 1;
        }
        for (k, _) in &od {
            let mode = k.split("#mode").nth(1).unwrap().to_string();
            by_mode.entry(mode).or_insert((0, 0)).0 += 1;
        }
        println!(
            "=== PY COMPARE: orders (order_hash+order+n) {oe}/{ot} exact ({} diffs) ===",
            od.len()
        );
        for (m, (bad, tot)) in &by_mode {
            println!("  mode{m}: {}/{} exact", tot - bad, tot);
        }
        let mut by_doc = std::collections::BTreeMap::<String, Vec<String>>::new();
        for (k, _f) in &od {
            let (doc, m) = k.split_once("#mode").unwrap();
            by_doc
                .entry(doc.to_string())
                .or_default()
                .push(m.to_string());
        }
        let py_ord = load_json(&golden_py_dir().join("orders.json"));
        for (doc, modes) in &by_doc {
            println!("  doc {doc}: {} modes differ -> {:?}", modes.len(), modes);
            if doc.starts_with("random/") || doc == "dxf/basic_r2000" {
                for m in modes.iter().take(2) {
                    let k = format!("{doc}#mode{m}");
                    let pr = &py_ord["cases"][&k];
                    let rr = &orders_cases[&k];
                    println!("    {k}: py={:?} rs={:?}", pr["order"], rr["order"]);
                }
            }
        }

        let (se, st, sd) = compare_vs_python("jobs_samples", &jobs_samples_cases, &["duration_s"]);
        println!(
            "=== PY COMPARE: jobs_samples {se}/{st} exact ({} diffs) ===",
            sd.len()
        );
        for (k, f) in &sd {
            let py = load_json(&golden_py_dir().join("jobs_samples.json"));
            let pr = &py["cases"][k];
            let rr = &jobs_samples_cases[k];
            println!(
                "  jobs_samples/{k}: {f:?} | py(steps={},items={},proc={},pierces={},on={:.3},rap={:.3}) rs(steps={},items={},proc={},pierces={},on={:.3},rap={:.3})",
                pr["steps"],
                pr["items"],
                pr["process_items"],
                pr["pierces"],
                pr["approx"]["laser_on_length_mm"].as_f64().unwrap_or(-1.0),
                pr["approx"]["rapid_length_mm"].as_f64().unwrap_or(-1.0),
                rr["steps"],
                rr["items"],
                rr["process_items"],
                rr["pierces"],
                rr["approx"]["laser_on_length_mm"].as_f64().unwrap_or(-1.0),
                rr["approx"]["rapid_length_mm"].as_f64().unwrap_or(-1.0),
            );
        }

        let (re, rt, rd) = compare_vs_python("jobs_random", &jobs_random_cases, &["duration_s"]);
        println!(
            "=== PY COMPARE: jobs_random {re}/{rt} exact ({} diffs) ===",
            rd.len()
        );
        for (k, f) in rd.iter().take(10) {
            let py = load_json(&golden_py_dir().join("jobs_random.json"));
            let pr = &py["cases"][k];
            let rr = &jobs_random_cases[k];
            println!(
                "  jobs_random/{k}: {f:?} | py(steps={},items={},proc={},on={:.3},rap={:.3}) rs(steps={},items={},proc={},on={:.3},rap={:.3})",
                pr["steps"],
                pr["items"],
                pr["process_items"],
                pr["approx"]["laser_on_length_mm"].as_f64().unwrap_or(-1.0),
                pr["approx"]["rapid_length_mm"].as_f64().unwrap_or(-1.0),
                rr["steps"],
                rr["items"],
                rr["process_items"],
                rr["approx"]["laser_on_length_mm"].as_f64().unwrap_or(-1.0),
                rr["approx"]["rapid_length_mm"].as_f64().unwrap_or(-1.0),
            );
        }
    }

    // Optional baseline writer.
    if std::env::var_os("RSLASER_WRITE_GOLDEN_RUST").is_some() {
        let out_dir = golden_rust_dir();
        std::fs::create_dir_all(&out_dir).unwrap();
        for (group, cases) in [
            ("chf", &chf_cases),
            ("motion", &motion_cases),
            ("orders", &orders_cases),
            ("jobs_samples", &jobs_samples_cases),
            ("jobs_random", &jobs_random_cases),
        ] {
            dump_json_sorted(
                &out_dir.join(format!("{group}.json")),
                &json!({
                    "format": FORMAT,
                    "group": group,
                    "cases": Value::Object(cases.clone()),
                }),
            );
        }
        dump_json_sorted(&out_dir.join("exemplars.json"), &Value::Object(ex.clone()));
        dump_json_sorted(
            &out_dir.join("manifest.json"),
            &json!({
                "format": FORMAT,
                "generated_with": {
                    "runtime": "pure-rust (100% C++ free)",
                    "edition": "2024",
                    "kerf_engine": "cavalier_contours + i_overlay (replaces C++ GEOS shapely.buffer)",
                    "pcatsp_engine": "native pure-Rust PCATSP + 2-opt/GLS (replaces C++ OR-Tools)",
                    "dxf_engine": "rslaser-io faithful DXF parser + read-fonts/skrifa",
                    "parallel_verify": "rayon compile_job_parallel == serial compile_job (300/300)",
                },
                "text_font": text_font_fingerprint(),
                "groups": {
                    "chf": chf_cases.len(),
                    "jobs_random": jobs_random_cases.len(),
                    "jobs_samples": jobs_samples_cases.len(),
                    "motion": motion_cases.len(),
                    "orders": orders_cases.len(),
                },
            }),
        );
    }

    // Strict bit-for-bit SHA-256 check against Linux x86_64 glibc goldens (on x86_64-linux)
    // and cross-OS physical/structural invariant checks on non-x86_64-linux targets where
    // system `libm` (`sin`/`cos`/`atan2`/`acos`) may differ by 1-2 ULP.
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        let (me, mt, md) = compare_vs_python("motion", &motion_cases, &[]);
        assert_eq!(
            me, mt,
            "motion must stay 189/189 SHA-256 exact vs Python: {md:?}"
        );

        let py_chf = load_json(&golden_py_dir().join("chf.json"));
        for (k, py_rec) in py_chf["cases"].as_object().unwrap() {
            if !k.starts_with("dxf/") {
                assert_eq!(
                    &chf_cases[k], py_rec,
                    "chf/{k} must stay byte-exact vs Python"
                );
            }
        }

        if std::env::var_os("RSLASER_WRITE_GOLDEN_RUST").is_none()
            && golden_rust_dir().join("manifest.json").exists()
        {
            for (group, got) in [
                ("chf", &chf_cases),
                ("motion", &motion_cases),
                ("orders", &orders_cases),
                ("jobs_samples", &jobs_samples_cases),
                ("jobs_random", &jobs_random_cases),
            ] {
                let path = golden_rust_dir().join(format!("{group}.json"));
                let want_text = std::fs::read_to_string(&path).unwrap();
                let got_obj = sort_json_keys(&json!({
                    "format": FORMAT,
                    "group": group,
                    "cases": Value::Object(got.clone()),
                }));
                let mut got_text = serde_json::to_string_pretty(&got_obj).unwrap();
                got_text.push('\n');
                if want_text != got_text {
                    let first_diff = want_text
                        .lines()
                        .zip(got_text.lines())
                        .enumerate()
                        .find(|(_, (a, b))| a != b)
                        .map(|(ln, (a, b))| format!("line {}: want={a:?} got={b:?}", ln + 1));
                    let want: Value = serde_json::from_str(&want_text).unwrap();
                    let want_cases = want["cases"].as_object().unwrap();
                    let mut diffs = Vec::new();
                    for (k, w) in want_cases {
                        let g = &got[k];
                        let f = diff_fields(w, g, &[]);
                        if !f.is_empty() {
                            diffs.push(format!("{group}/{k}: {f:?}"));
                        }
                    }
                    panic!(
                        "{group}: JSON text differs from golden_rust (first={first_diff:?}, case diffs={}): {:#?}",
                        diffs.len(),
                        &diffs[..diffs.len().min(10)]
                    );
                }
            }
        }
    } else if golden_rust_dir().join("manifest.json").exists() {
        let py_chf = load_json(&golden_py_dir().join("chf.json"));
        for k in ["chf/sample_v5", "chf/sample_v9"] {
            assert_eq!(
                &chf_cases[k], &py_chf["cases"][k],
                "{k} opaque roundtrip must stay byte-exact on every OS"
            );
        }
        let close_cross_os =
            |a: f64, b: f64| -> bool { (a - b).abs() <= 1e-5 * a.abs().max(b.abs()).max(1.0) };
        for (group, got) in [
            ("motion", &motion_cases),
            ("orders", &orders_cases),
            ("jobs_samples", &jobs_samples_cases),
            ("jobs_random", &jobs_random_cases),
        ] {
            let want = load_json(&golden_rust_dir().join(format!("{group}.json")));
            let want_cases = want["cases"].as_object().unwrap();
            assert_eq!(got.len(), want_cases.len(), "{group} case count");
            for (k, w) in want_cases {
                let g = &got[k];
                if let (Some(wn), Some(gn)) = (w.get("n"), g.get("n")) {
                    assert_eq!(wn, gn, "{group}/{k} n");
                }
                if let (Some(wp), Some(gp)) = (w.get("pierces"), g.get("pierces")) {
                    assert_eq!(wp, gp, "{group}/{k} pierces");
                }
                if let (Some(wa), Some(ga)) = (
                    w.get("approx").and_then(Value::as_object),
                    g.get("approx").and_then(Value::as_object),
                ) {
                    for (ak, av) in wa {
                        if let (Some(wf), Some(gf)) =
                            (av.as_f64(), ga.get(ak).and_then(Value::as_f64))
                        {
                            assert!(
                                close_cross_os(wf, gf),
                                "{group}/{k} approx.{ak}: want {wf} got {gf}"
                            );
                        }
                    }
                }
            }
        }
    }
}
