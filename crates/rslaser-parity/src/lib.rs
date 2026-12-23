//! Pure-Rust Wine DLL & app-level parity verification suite for `rslaser`.
//!
//! Invokes the original i686 parity harnesses (`parity/build/*.exe`) under `/usr/bin/wine`
//! using a temporary writable `WINEPREFIX` overlay so `../parity/` is never modified, and
//! compares live DLL outputs and captured `MainApp.exe` artifacts against the pure-Rust crates.

pub mod cmp_app_frames;
pub mod cmp_cad_motion;
pub mod cmp_chf;
pub mod cmp_circlefit;
pub mod cmp_dxf;
pub mod cmp_job_dlls;
pub mod cmp_lead;
pub mod cmp_machine;
pub mod cmp_motion;
pub mod cmp_nc;
pub mod known_diffs;

use anyhow::{Context, Result, bail};
use indexmap::IndexMap;
use rslaser_model::{Arc as ModelArc, Line as ModelLine, Point, Segment};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

/// Comparison outcome for a single parity case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Match,
    KnownDiff,
    Differ,
    Error,
    Skip,
}

impl Status {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Match => "match",
            Self::KnownDiff => "known_diff",
            Self::Differ => "differ",
            Self::Error => "error",
            Self::Skip => "skip",
        }
    }
}

/// One parity check result record (JSON-serializable, matching Python `Result`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParityResult {
    pub area: String,
    pub case: String,
    pub status: Status,
    pub tol: String,
    pub metric: Value,
    pub note: String,
    pub responsible: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_diff_id: Option<String>,
}

impl ParityResult {
    pub fn new(
        area: impl Into<String>,
        case: impl Into<String>,
        status: Status,
        tol: impl Into<String>,
        metric: Value,
    ) -> Self {
        Self {
            area: area.into(),
            case: case.into(),
            status,
            tol: tol.into(),
            metric,
            note: String::new(),
            responsible: String::new(),
            known_diff_id: None,
        }
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = note.into();
        self
    }

    pub fn with_responsible(mut self, responsible: impl Into<String>) -> Self {
        self.responsible = responsible.into();
        self
    }

    pub fn skip(area: impl Into<String>, case: impl Into<String>, note: impl Into<String>) -> Self {
        Self::new(area, case, Status::Skip, "", serde_json::json!({})).with_note(note)
    }

    pub fn error(
        area: impl Into<String>,
        case: impl Into<String>,
        note: impl Into<String>,
    ) -> Self {
        Self::new(area, case, Status::Error, "", serde_json::json!({})).with_note(note)
    }
}

/// Aggregate counts across a parity run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ParityCounts {
    pub r#match: usize,
    pub known_diff: usize,
    pub differ: usize,
    pub error: usize,
    pub skip: usize,
}

impl ParityCounts {
    pub fn add(&mut self, status: Status) {
        match status {
            Status::Match => self.r#match += 1,
            Status::KnownDiff => self.known_diff += 1,
            Status::Differ => self.differ += 1,
            Status::Error => self.error += 1,
            Status::Skip => self.skip += 1,
        }
    }

    pub fn total(&self) -> usize {
        self.r#match + self.known_diff + self.differ + self.error + self.skip
    }
}

/// Context passed to every comparison module.
pub struct ParityContext {
    pub parity_dir: PathBuf,
    pub orig_dir: PathBuf,
    pub build_dir: PathBuf,
    pub samples_dir: PathBuf,
    pub out_dir: PathBuf,
    pub wineprefix_src: PathBuf,
    pub skip_wine: bool,
    wine: Option<WineSandbox>,
}

impl ParityContext {
    pub fn new(parity_dir: impl Into<PathBuf>, skip_wine: bool) -> Self {
        let parity_dir = parity_dir.into();
        Self {
            orig_dir: parity_dir.join("orig"),
            build_dir: parity_dir.join("build"),
            samples_dir: parity_dir.join("samples"),
            out_dir: parity_dir.join("out"),
            wineprefix_src: parity_dir.join("wineprefix"),
            parity_dir,
            skip_wine,
            wine: None,
        }
    }

    pub fn default_parity_dir() -> PathBuf {
        let candidate = PathBuf::from("/home/dev/scratch/rslaser/parity");
        if candidate.is_dir() {
            candidate
        } else {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../..")
                .join("parity")
        }
    }

    pub fn default_out_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../parity-out")
    }

    /// Check whether live Wine execution is available without modifying `parity_dir`.
    pub fn wine_available(&self) -> std::result::Result<(), String> {
        if self.skip_wine {
            return Err("--skip-wine requested".to_string());
        }
        if !Path::new("/usr/bin/wine").exists() {
            return Err("/usr/bin/wine not installed".to_string());
        }
        if !self.wineprefix_src.join("system.reg").exists() {
            return Err(format!(
                "wine prefix {} not initialized",
                self.wineprefix_src.display()
            ));
        }
        if !self.orig_dir.join("MotionCtrl.dll").exists() {
            return Err(format!("{} missing", self.orig_dir.display()));
        }
        if !self.build_dir.is_dir() {
            return Err(format!("{} missing", self.build_dir.display()));
        }
        Ok(())
    }

    /// Lazily create a temporary writable Wine overlay prefix and run `build/<exe>`.
    pub fn run_harness(
        &mut self,
        exe: &str,
        args: &[String],
        stdin_data: &str,
    ) -> Result<Vec<Value>> {
        if let Err(why) = self.wine_available() {
            bail!("Wine unavailable: {why}");
        }
        if self.wine.is_none() {
            self.wine = Some(WineSandbox::create(&self.wineprefix_src, &self.orig_dir)?);
        }
        let sandbox = self.wine.as_ref().expect("just created");
        sandbox.run_harness(&self.build_dir.join(exe), args, stdin_data)
    }

    /// Expose the sandbox temp work dir (as `(unix_path, wine_z_path)`) for temporary input files.
    pub fn ensure_work_dir(&mut self) -> Result<PathBuf> {
        if let Err(why) = self.wine_available() {
            bail!("Wine unavailable: {why}");
        }
        if self.wine.is_none() {
            self.wine = Some(WineSandbox::create(&self.wineprefix_src, &self.orig_dir)?);
        }
        Ok(self.wine.as_ref().expect("just created").work_dir.clone())
    }
}

/// Minimal RAII temporary directory (avoids needing `tempfile` outside `dev-dependencies`).
struct OwnedTempDir(PathBuf);

impl OwnedTempDir {
    fn create() -> Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let pid = std::process::id();
        let base = std::env::temp_dir();
        for _ in 0..64 {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = base.join(format!("rslaser-parity-wine-{pid}-{ts}-{n}"));
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e).context("creating temp Wine sandbox dir"),
            }
        }
        bail!("failed to allocate unique temp Wine sandbox directory")
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for OwnedTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Temporary writable `WINEPREFIX` overlay so `parity/wineprefix` stays strictly read-only.
pub struct WineSandbox {
    _temp: OwnedTempDir,
    prefix: PathBuf,
    work_dir: PathBuf,
    dll_dir_win: String,
}

impl WineSandbox {
    pub fn create(src_prefix: &Path, orig_dir: &Path) -> Result<Self> {
        let temp = OwnedTempDir::create().context("failed to create temp Wine sandbox")?;
        let prefix = temp.path().join("pfx");
        let work_dir = temp.path().join("work");
        let dosdevices = prefix.join("dosdevices");
        std::fs::create_dir_all(&dosdevices)?;
        std::fs::create_dir_all(&work_dir)?;

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(src_prefix.join("drive_c"), prefix.join("drive_c"))
                .context("symlink drive_c")?;
            std::os::unix::fs::symlink("../drive_c", dosdevices.join("c:"))
                .context("symlink dosdevices/c:")?;
            std::os::unix::fs::symlink("/", dosdevices.join("z:"))
                .context("symlink dosdevices/z:")?;
        }

        for file in ["system.reg", "user.reg", "userdef.reg", ".update-timestamp"] {
            let src = src_prefix.join(file);
            if src.exists() {
                std::fs::copy(&src, prefix.join(file))
                    .with_context(|| format!("copying {file} into temp WINEPREFIX"))?;
            }
        }

        Ok(Self {
            _temp: temp,
            prefix,
            work_dir,
            dll_dir_win: winpath(orig_dir),
        })
    }

    pub fn run_harness(&self, exe: &Path, args: &[String], stdin_data: &str) -> Result<Vec<Value>> {
        if !exe.exists() {
            bail!("harness executable not found: {}", exe.display());
        }
        let mut child = Command::new("/usr/bin/wine")
            .arg(exe)
            .args(args)
            .current_dir(&self.work_dir)
            .env("WINEPREFIX", &self.prefix)
            .env("WINEDEBUG", "-all")
            .env("WINEDLLOVERRIDES", "mscoree,mshtml=")
            .env("http_proxy", "http://127.0.0.1:9")
            .env("https_proxy", "http://127.0.0.1:9")
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("no_proxy", "")
            .env(
                "DISPLAY",
                std::env::var("PARITY_DISPLAY").unwrap_or_default(),
            )
            .env("PARITY_DLLDIR", &self.dll_dir_win)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("spawning wine {}", exe.display()))?;

        // Write stdin on a background thread so large JSONL streams cannot deadlock
        // when the Wine harness fills the 64 KiB stdout pipe buffer while reading stdin.
        let writer = child.stdin.take().map(|mut stdin| {
            let payload = stdin_data.as_bytes().to_vec();
            std::thread::spawn(move || {
                let _ = stdin.write_all(&payload);
                let _ = stdin.flush();
            })
        });
        let output = child
            .wait_with_output()
            .with_context(|| format!("waiting on wine {}", exe.display()))?;
        if let Some(w) = writer {
            let _ = w.join();
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut rows = Vec::new();
        for raw_line in stdout.lines() {
            let line = raw_line.trim();
            if !line.starts_with('{') {
                continue;
            }
            let clean = sanitize_json_nonfinite(line);
            match serde_json::from_str::<Value>(&clean) {
                Ok(v) => rows.push(v),
                Err(_) => rows.push(serde_json::json!({
                    "error": "bad json",
                    "raw": line.chars().take(400).collect::<String>(),
                })),
            }
        }
        if !output.status.success() && rows.is_empty() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let tail: String = stderr
                .chars()
                .rev()
                .take(1500)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            bail!(
                "{} exited {:?}: {tail}",
                exe.display(),
                output.status.code()
            );
        }
        Ok(rows)
    }
}

impl Drop for WineSandbox {
    fn drop(&mut self) {
        let _ = Command::new("/usr/bin/wineserver")
            .arg("-k")
            .env("WINEPREFIX", &self.prefix)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Replace bare non-standard JSON tokens (`NaN`, `Infinity`, `-Infinity`) emitted by C harnesses
/// outside string literals with quoted strings so `serde_json` parses them losslessly.
fn sanitize_json_nonfinite(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len() + 8);
    let mut in_str = false;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            out.push(b as char);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
            continue;
        }
        let rest = &input[i..];
        let mut matched = None;
        for (tok, repl) in [
            ("-Infinity", "\"-Infinity\""),
            ("Infinity", "\"Infinity\""),
            ("NaN", "\"NaN\""),
        ] {
            if rest.starts_with(tok) {
                let prev_ok =
                    i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_';
                let after = i + tok.len();
                let next_ok = after == bytes.len()
                    || !bytes[after].is_ascii_alphanumeric() && bytes[after] != b'_';
                if prev_ok && next_ok {
                    matched = Some((tok.len(), repl));
                    break;
                }
            }
        }
        if let Some((len, repl)) = matched {
            out.push_str(repl);
            i += len;
        } else {
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Convert a Unix path into a Wine `Z:\...` path.
pub fn winpath(p: &Path) -> String {
    let abs = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    format!("Z:{}", abs.to_string_lossy().replace('/', "\\"))
}

/// Decode a contiguous hex string (ignoring ASCII whitespace).
pub fn hex_decode(s: &str) -> Result<Vec<u8>> {
    let clean: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(2) {
        bail!("odd hex length {}", clean.len());
    }
    let mut out = Vec::with_capacity(clean.len() / 2);
    for chunk in clean.chunks_exact(2) {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => bail!("invalid hex byte 0x{b:02x}"),
    }
}

/// Encode bytes as lowercase contiguous hex.
pub fn hex_encode(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(LUT[(b >> 4) as usize] as char);
        s.push(LUT[(b & 0x0F) as usize] as char);
    }
    s
}

/// Convert Python-style signed 32-bit view of a `u32`.
#[inline]
pub const fn s32(v: u32) -> i32 {
    v as i32
}

/// Deterministic xorshift64* PRNG for seeded parity fuzz cases.
#[derive(Debug, Clone)]
pub struct SeededRng(u64);

impl SeededRng {
    pub fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn next_f64(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) / ((1u64 << 53) as f64)
    }

    pub fn uniform(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }

    pub fn range_usize(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }

    pub fn range_i32(&mut self, lo: i32, hi_incl: i32) -> i32 {
        let span = (hi_incl as i64 - lo as i64 + 1) as u64;
        (lo as i64 + (self.next_u64() % span) as i64) as i32
    }

    pub fn choose<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.range_usize(items.len())]
    }
}

/// Extract a JSON float array allowing stringified `"NaN"` / `"Infinity"` / `"-Infinity"`.
pub fn json_f64(v: &Value) -> f64 {
    if let Some(x) = v.as_f64() {
        return x;
    }
    match v.as_str() {
        Some("NaN") | Some("nan") => f64::NAN,
        Some("Infinity") | Some("inf") => f64::INFINITY,
        Some("-Infinity") | Some("-inf") => f64::NEG_INFINITY,
        _ => f64::NAN,
    }
}

pub fn json_f64_vec(v: Option<&Value>) -> Vec<f64> {
    v.and_then(Value::as_array)
        .map(|arr| arr.iter().map(json_f64).collect())
        .unwrap_or_default()
}

/// `max |a_i - b_i|` padding shorter slice with its last element (`parity_lib.max_abs_diff`).
pub fn max_abs_diff(a: &[f64], b: &[f64], nan_eq: bool) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 0.0;
    }
    if a.is_empty() || b.is_empty() {
        return f64::INFINITY;
    }
    let n = a.len().max(b.len());
    let la = *a.last().unwrap();
    let lb = *b.last().unwrap();
    let mut worst = 0.0_f64;
    for i in 0..n {
        let x = if i < a.len() { a[i] } else { la };
        let y = if i < b.len() { b[i] } else { lb };
        if x.is_nan() || y.is_nan() {
            if nan_eq && x.is_nan() && y.is_nan() {
                continue;
            }
            return f64::INFINITY;
        }
        let d = (x - y).abs();
        if d > worst {
            worst = d;
        }
    }
    worst
}

/// Format float strictly preserving round-trip precision for Wine stdin.
pub fn fmt_f64(x: f64) -> String {
    if x == 0.0 {
        "0".to_string()
    } else {
        format!("{x:.17}")
    }
}

// --------------------------------------------------------------------------- Geometry & Hausdorff

pub fn sample_line(p: [f64; 2], q: [f64; 2], step: f64) -> Vec<[f64; 2]> {
    let dist = (q[0] - p[0]).hypot(q[1] - p[1]);
    let n = ((dist / step) as usize + 2).max(2);
    let denom = (n - 1) as f64;
    (0..n)
        .map(|i| {
            let t = i as f64 / denom;
            [p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t]
        })
        .collect()
}

pub fn sample_arc(cx: f64, cy: f64, r: f64, a0: f64, sweep: f64, step: f64) -> Vec<[f64; 2]> {
    let n = (((sweep.abs() * r) / step) as usize + 2).max(2);
    let denom = (n - 1) as f64;
    (0..n)
        .map(|i| {
            let a = a0 + sweep * (i as f64 / denom);
            [cx + r * a.cos(), cy + r * a.sin()]
        })
        .collect()
}

pub fn sample_segments(segs: &[Segment], step: f64) -> Vec<[f64; 2]> {
    let mut pts = Vec::new();
    for s in segs {
        match s {
            Segment::Line(ModelLine { start, end }) => {
                pts.extend(sample_line([start.x, start.y], [end.x, end.y], step));
            }
            Segment::Arc(arc @ ModelArc { center, .. }) => {
                let a0 = (arc.start.y - center.y).atan2(arc.start.x - center.x);
                pts.extend(sample_arc(
                    center.x,
                    center.y,
                    arc.radius(),
                    a0,
                    arc.sweep(),
                    step,
                ));
            }
        }
    }
    pts
}

pub fn sample_point_list(pts: &[Point], step: f64) -> Vec<[f64; 2]> {
    let mut out = Vec::new();
    for w in pts.windows(2) {
        out.extend(sample_line([w[0].x, w[0].y], [w[1].x, w[1].y], step));
    }
    out
}

/// Pure-Rust 2D k-d tree for exact symmetric Hausdorff distance between point clouds.
struct KdNode {
    pt: [f64; 2],
    axis: usize,
    left: usize,
    right: usize,
}

const NO_NODE: usize = usize::MAX;

struct KdTree {
    nodes: Vec<KdNode>,
    root: usize,
}

impl KdTree {
    fn build(pts: &[[f64; 2]]) -> Self {
        let mut owned = pts.to_vec();
        let mut nodes = Vec::with_capacity(owned.len());
        let root = Self::build_rec(&mut owned, 0, &mut nodes);
        Self { nodes, root }
    }

    fn build_rec(slice: &mut [[f64; 2]], depth: usize, nodes: &mut Vec<KdNode>) -> usize {
        if slice.is_empty() {
            return NO_NODE;
        }
        let axis = depth & 1;
        let mid = slice.len() / 2;
        slice.sort_by(|a, b| a[axis].total_cmp(&b[axis]));
        let pt = slice[mid];
        let idx = nodes.len();
        nodes.push(KdNode {
            pt,
            axis,
            left: NO_NODE,
            right: NO_NODE,
        });
        let left = Self::build_rec(&mut slice[..mid], depth + 1, nodes);
        let right = Self::build_rec(&mut slice[mid + 1..], depth + 1, nodes);
        nodes[idx].left = left;
        nodes[idx].right = right;
        idx
    }

    fn nearest_sq(&self, query: [f64; 2]) -> f64 {
        let mut best = f64::INFINITY;
        if self.root != NO_NODE {
            self.search(self.root, query, &mut best);
        }
        best
    }

    fn search(&self, idx: usize, q: [f64; 2], best: &mut f64) {
        let n = &self.nodes[idx];
        let dx = q[0] - n.pt[0];
        let dy = q[1] - n.pt[1];
        let d2 = dx * dx + dy * dy;
        if d2 < *best {
            *best = d2;
        }
        let diff = q[n.axis] - n.pt[n.axis];
        let (first, second) = if diff <= 0.0 {
            (n.left, n.right)
        } else {
            (n.right, n.left)
        };
        if first != NO_NODE {
            self.search(first, q, best);
        }
        if second != NO_NODE && diff * diff < *best {
            self.search(second, q, best);
        }
    }
}

/// Directed Hausdorff distances `(max a->b, max b->a)`.
pub fn hausdorff(a: &[[f64; 2]], b: &[[f64; 2]]) -> (f64, f64) {
    if a.is_empty() && b.is_empty() {
        return (0.0, 0.0);
    }
    if a.is_empty() || b.is_empty() {
        return (f64::INFINITY, f64::INFINITY);
    }
    let directed = |x: &[[f64; 2]], y: &[[f64; 2]]| -> f64 {
        let tree = KdTree::build(y);
        let mut worst_sq = 0.0_f64;
        for &p in x {
            let d2 = tree.nearest_sq(p);
            if d2 > worst_sq {
                worst_sq = d2;
            }
        }
        worst_sq.sqrt()
    };
    (directed(a, b), directed(b, a))
}

// --------------------------------------------------------------------------- CHF line diff helpers

/// Line indices holding uninitialised memory in original MainApp `.chf` files (`parity_lib.py`).
pub fn chf_uninitialised_lines(lines: &[&str]) -> std::collections::BTreeSet<usize> {
    let mut out = std::collections::BTreeSet::new();
    for (i, &s) in lines.iter().enumerate() {
        if s == "<Vision Feature>" && i >= 2 {
            out.insert(i - 2);
        }
    }
    for i in 2..lines.len().saturating_sub(3) {
        if lines[i] == "7" && lines[i - 2].starts_with("####Gly") {
            out.insert(i + 1);
            let Ok(n) = lines[i + 3].parse::<usize>() else {
                continue;
            };
            let Some(m_line) = lines.get(i + 4 + n) else {
                continue;
            };
            let Ok(m) = m_line.parse::<usize>() else {
                continue;
            };
            if n == 4 && m == 8 {
                let Some(kslice) = lines.get(i + 5 + n..i + 5 + n + m) else {
                    continue;
                };
                let parsed: Option<Vec<f64>> =
                    kslice.iter().map(|s| s.parse::<f64>().ok()).collect();
                if let Some(knots) = parsed
                    && knots[..4].iter().all(|&x| x == 0.0)
                    && knots[4..].iter().all(|&x| x == knots[4])
                {
                    out.insert(i + 2);
                }
            }
        }
    }
    out
}

/// Diff two `.chf` byte slices skipping uninitialised-memory ints.
pub fn chf_line_diff(orig: &[u8], mine: &[u8]) -> Vec<(isize, String, String)> {
    let (oa, _, _) = encoding_rs::GBK.decode(orig);
    let (mb, _, _) = encoding_rs::GBK.decode(mine);
    let a: Vec<&str> = oa.split("\r\n").collect();
    let b: Vec<&str> = mb.split("\r\n").collect();
    if a.len() != b.len() {
        return vec![(
            -1,
            format!("{} lines", a.len()),
            format!("{} lines", b.len()),
        )];
    }
    let skip = chf_uninitialised_lines(&a);
    let mut diffs = Vec::new();
    for (i, (&x, &y)) in a.iter().zip(b.iter()).enumerate() {
        if x != y && !skip.contains(&i) {
            diffs.push((i as isize, x.to_string(), y.to_string()));
        }
    }
    diffs
}

// --------------------------------------------------------------------------- Suite runner & report

pub const ALL_AREAS: &[&str] = &[
    "motion",
    "cadmotion",
    "circlefit",
    "dxf",
    "nc",
    "jobcad",
    "jobmainapp",
    "jobnc",
    "appframes",
    "machine",
    "chf",
    "lead",
];

/// Run the requested parity areas, classify known diffs, and return results + per-area timings.
pub fn run_suite(
    ctx: &mut ParityContext,
    areas: &[String],
) -> (Vec<ParityResult>, IndexMap<String, f64>) {
    let want: Vec<String> = if areas.is_empty() {
        ALL_AREAS.iter().map(|s| (*s).to_string()).collect()
    } else {
        areas.to_vec()
    };
    let mut results = Vec::new();
    let mut timing = IndexMap::new();

    for area in want {
        let t0 = Instant::now();
        let res = match area.as_str() {
            "motion" => wrap_wine(ctx, "MotionCtrl", cmp_motion::run),
            "cadmotion" => wrap_wine(ctx, "CADModule", cmp_cad_motion::run),
            "circlefit" => wrap_wine(ctx, "CircleFitDLL", cmp_circlefit::run),
            "dxf" => wrap_wine(ctx, "DxfParse", cmp_dxf::run),
            "nc" => wrap_wine(ctx, "NCModule.CExtModbus", cmp_nc::run_modbus),
            "jobnc" => wrap_wine(ctx, "NCModule.FUN_10043c20", cmp_nc::run_fifo_packer),
            "jobcad" => wrap_wine(ctx, "CADModule.job", cmp_job_dlls::run_cad_job),
            "jobmainapp" => wrap_wine(ctx, "MainApp.job_builder", cmp_job_dlls::run_mainapp_job),
            "appframes" => cmp_app_frames::run(ctx),
            "machine" => cmp_machine::run(ctx),
            "chf" => cmp_chf::run(ctx),
            "lead" => cmp_lead::run(ctx),
            other => vec![ParityResult::error(
                "runner",
                other,
                format!("unknown area '{other}'"),
            )],
        };
        let elapsed = (t0.elapsed().as_secs_f64() * 100.0).round_ties_even() / 100.0;
        timing.insert(area, elapsed);
        results.extend(res);
    }

    for r in &mut results {
        known_diffs::classify(r);
    }

    (results, timing)
}

fn wrap_wine<F>(ctx: &mut ParityContext, label: &str, f: F) -> Vec<ParityResult>
where
    F: FnOnce(&mut ParityContext) -> Result<Vec<ParityResult>>,
{
    if let Err(why) = ctx.wine_available() {
        return vec![ParityResult::skip(label, "wine", why)];
    }
    match f(ctx) {
        Ok(rows) => rows,
        Err(e) => vec![ParityResult::error(label, "harness", format!("{e:#}"))],
    }
}

/// Summarize results globally and per area.
pub fn summarize(results: &[ParityResult]) -> (ParityCounts, IndexMap<String, ParityCounts>) {
    let mut total = ParityCounts::default();
    let mut by_area: IndexMap<String, ParityCounts> = IndexMap::new();
    for r in results {
        total.add(r.status);
        by_area.entry(r.area.clone()).or_default().add(r.status);
    }
    (total, by_area)
}

fn metric_summary(v: &Value, limit: usize) -> String {
    let s = match v {
        Value::Object(map) => map
            .iter()
            .map(|(k, val)| format!("{k}={}", val))
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    };
    let clean = s.replace('|', "/").replace('\n', " ");
    if clean.chars().count() <= limit {
        clean
    } else {
        format!("{}…", clean.chars().take(limit).collect::<String>())
    }
}

/// Write `results.json` and `RUST_WINE_PARITY_REPORT.md` to `out_dir`.
pub fn write_report(
    out_dir: &Path,
    results: &[ParityResult],
    timing: &IndexMap<String, f64>,
) -> Result<(PathBuf, PathBuf)> {
    std::fs::create_dir_all(out_dir)?;
    let json_path = out_dir.join("results.json");
    let md_path = out_dir.join("RUST_WINE_PARITY_REPORT.md");

    let (total, by_area) = summarize(results);
    let payload = serde_json::json!({
        "summary": total,
        "timing_s": timing,
        "results": results,
    });
    std::fs::write(&json_path, serde_json::to_string_pretty(&payload)?)?;

    let mut md = String::new();
    md.push_str("# Rust Wine DLL & App-Level Parity Report\n\n");
    md.push_str("Generated by `rslaser-parity` (100% pure-Rust suite invoking `/usr/bin/wine` in a temporary read-only overlay prefix).\n\n");
    md.push_str(&format!(
        "**Totals**: {} match, {} known_diff, {} differ, {} error, {} skip ({} total checks)\n\n",
        total.r#match,
        total.known_diff,
        total.differ,
        total.error,
        total.skip,
        total.total()
    ));
    md.push_str("| Area | match | known_diff | differ | error | skip |\n");
    md.push_str("|---|---|---|---|---|---|\n");
    for (area, c) in &by_area {
        md.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} |\n",
            area.replace('|', "/"),
            c.r#match,
            c.known_diff,
            c.differ,
            c.error,
            c.skip
        ));
    }
    md.push_str("\nTiming (s): ");
    let tstr = timing
        .iter()
        .map(|(k, v)| format!("{k}={v:.2}"))
        .collect::<Vec<_>>()
        .join(", ");
    md.push_str(&tstr);
    md.push_str("\n\n");

    let mut grouped: IndexMap<String, Vec<&ParityResult>> = IndexMap::new();
    for r in results {
        grouped.entry(r.area.clone()).or_default().push(r);
    }
    for (area, rows) in grouped {
        md.push_str(&format!("## {area}\n\n"));
        md.push_str("| case | status | tolerance | numbers | note / responsible |\n");
        md.push_str("|---|---|---|---|---|\n");
        for r in rows {
            let mut note = r.note.replace('\n', " ").replace('|', "/");
            if let Some(ref id) = r.known_diff_id {
                note = format!("[{id}] {note}");
            }
            if !r.responsible.is_empty() {
                note.push_str(&format!(" → `{}`", r.responsible.replace('|', "/")));
            }
            md.push_str(&format!(
                "| {} | **{}** | {} | {} | {} |\n",
                r.case.replace('|', "/"),
                r.status.as_str(),
                r.tol.replace('|', "/"),
                metric_summary(&r.metric, 240),
                note
            ));
        }
        md.push('\n');
    }

    std::fs::write(&md_path, md)?;
    Ok((json_path, md_path))
}
