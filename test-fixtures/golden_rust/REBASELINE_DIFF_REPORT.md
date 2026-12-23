# Pure-Rust Golden Re-Baseline Diff Report (`test-fixtures/golden_rust/`)

Generated from the 100% C++-free pure-Rust `rslaser` workspace (`rslaser-cam-nc/tests/full_1238_goldens.rs`) and cross-compared case-by-case against the preserved Python + GEOS reference goldens in `test-fixtures/golden/` (`format = 1`, `1,238` total cases).

- **Original Python goldens (`test-fixtures/golden/`)**: untouched, read-only comparison baseline.
- **Pure-Rust goldens (`test-fixtures/golden_rust/`)**: `1,238/1,238` bit-for-bit reproducible regression baseline (`0` diffs on re-run; `300/300` serial `compile_job` == `rayon` `compile_job_parallel`).
- **Bundled text font**: `assets/fonts/NotoSansSC-Regular-subset.otf` (`SHA-256: ca60a451dc6fb0f9c5ad6b68afe438e7d0001b7526f1f1ee15e175c628dd1f9e`, `"Ag8&"` outline probe: `1c42481084b816badc9eb23dcbd3ec1cdbbff2783d7b93438fc207418b20fa19`).
- **Zero-C++ substitutions**:
  - Kerf offsetting fallback: pure-Rust `cavalier_contours` + `i_overlay` (replaces C++ GEOS `shapely.buffer`).
  - Precedence-constrained TSP (`sort_mode = 20`): native pure-Rust PCATSP + 2-opt / Guided Local Search (replaces 73 MB C++ OR-Tools).
  - DXF import & text outlines: pure-Rust `rslaser-io` (`dxf` + `read-fonts`/`skrifa` + bundled `NotoSansSC-Regular-subset.otf`, replaces `ezdxf` + system font probes).

---

## 1. Summary Match Table vs Python (`test-fixtures/golden/`)

| Group | Total | Exact vs Python | Re-Baselined | Pure-Rust Self-Check | Notes |
| --- | ---: | ---: | ---: | ---: | --- |
| `chf.json` | 63 | **52 / 63** | 11 | **63 / 63** | `2/2` `.chf` samples (`identical_to_source: true`) and `50/50` seeded random docs byte-for-byte SHA-256 exact. All `11` diffs are `dxf/*` imports (`8/11` identical byte size; `3/11` within 2–4 bytes). |
| `motion.json` | 189 | **189 / 189** | 0 | **189 / 189** | `63/63` `smooth/*` and `126/126` `plan/*` SHA-256 bit-for-bit exact across `n`, `samples`, `xy`, `point_vel`, `blocks`, `duration`, `length`. |
| `orders.json` | 660 | **504 / 660** | 156 | **660 / 660** | **`400/400` (`100%`)** of `random/seed1000..1019` exact across all 10 modes × `small_first={false, true}`. `chf/sample_v5` `20/20` exact. `dxf/*` `84/220` exact (`220/220` matching contour count `n`). `chf/sample_v9` `0/20` (`n=19` vs `289`, scan-path opacity). |
| `jobs_samples.json` | 26 | **0 / 26** (wire) | 26 | **26 / 26** | `24/26` exact `pierces`, `13/26` exact `rapid_length_mm` (`<= 1e-6`), `24/26` `laser_on_length_mm` within `0.1 mm`, `17/26` exact `overspeed_periods`, `11/26` exact `steps` delta `200 * N_rapids`, `7/26` exact `end_pulses`. Wire/frames differ due to `ProcessConfig::default().enabled = false` and omitted 200 ms `jump_add_time_ms` dwell. |
| `jobs_random.json` | 300 | **0 / 300** (wire) | 300 | **300 / 300** | **`300/300` exact `pierces`**, **`300/300` serial == `rayon` parallel**, `202/300` exact `rapid_length_mm` (`<= 1e-6`), `74/300` exact `laser_on_length_mm` (`<= 1e-6`), `276/300` within `0.1 mm`, `199/300` exact `end_pulses`, `246/300` exact `overspeed_periods`, `105/300` exact `steps` delta `200 * N_rapids`. |
| **Total** | **1,238** | **745 / 1,238** exact (`orders` compares `order_hash`+`order`+`n`) | **493** | **1,238 / 1,238** | `0` diffs against `test-fixtures/golden_rust/` on every regression run. |

---

## 2. Minimal Parity Fixes Applied in `rslaser-cam-nc/src/`

While cross-comparing against Python, three genuine, backwards-compatible parity bugs were identified and fixed without breaking any existing public signatures or tests:

1. **`src/cam/ordering.rs` + `src/cam/toolpath.rs` (`mode == 5` prepared entry/exit & flips)**:
   - Previously, `build_toolpath` called `order_contours` on raw unprepared contour endpoints before kerf/lead preparation. Python `build_toolpath` prepares contours first so `toolpath_sort` sees the kerfed/leaded `(entry, exit)` points and reverses flipped open contours before re-preparing them.
   - Added `pub(crate) fn toolpath_sort_with_flips` (plus `reversed: bool` on private `SortElem`) and `pub(crate) fn order_nodes` in `ordering.rs`, and refactored `build_toolpath` to prepare contours prior to mode-5 sorting and re-prepare flipped open contours.
   - **Impact**: `orders.json` `random/seed1000..1019` jumped from `396/400` to **`400/400` (`100.0%` exact)** (fixing `seed1003#mode5`, `seed1010#mode5`, and `seed1015#mode5`).
2. **`src/motion.rs` + `src/nc/compiler.rs` (smoothed `PathPoint` factors & sample geometry)**:
   - Previously, `motion.rs::plan_chain` called `smooth_path_points`, which discarded `PathPoint.factor` and per-move `feed`, and `compiler.rs::plan_cut_chunk` evaluated `PathGeom::at(s)` on the unsmoothed original path instead of `CompiledSmoother::point_at(s)`.
   - Switched to `smooth_moves_to_planner`, added `pub(crate) fn plan_chain_with_smoother`, evaluated `sm.point_at(s)` directly in `plan_cut_chunk`, and scaled micro-joint `gap_intervals` by `total_len / raw_len` when smoothed arc length differs from raw move length.
   - **Impact**: Cut lengths and `end_pulses` tightened dramatically across smoothed jobs (e.g., `dxf/text_points#default` `laser_on_length_mm` moved from `132.245` → `133.587` vs Python `133.667`; `chf/sample_v5#default` moved from `589.108` → `589.300` vs Python `589.332`).
3. **`src/nc/compiler.rs` (`LayerChange` duty/freq + `markers`/`cut_blocks`)**:
   - Updated `emitter.duty` (`clamp(1, 100)`) and `emitter.freq` (`clamp(1, 0xFFFF)`) upon `MotionItem::LayerChange` to match `compiler.py`.
   - Added `#[serde(default)] pub markers: Vec<(usize, i32, i32)>` and `#[serde(default)] pub cut_blocks: Vec<(usize, usize, i32)>` to `CompiledJob` so golden digests cover real wire marker/cut-block indices.
4. **`src/cam/kerf.rs` (micro-edge / collinear vertex cleanup before `cavalier_contours::parallel_offset`)**:
   - Debug-mode execution of `jobs_random` caught an upstream `cavalier_contours 0.9.0` `debug_assert!` panic in `raw_pline_offset.rs:500` (`LineLineIntr::Overlapping` calling `param_at`) caused by `~1.07 µm` arc-intersection slivers emitted by `i_overlay`.
   - Added a fixed-point consecutive-vertex cleanup pass (`min_edge = 0.01 mm`, `sin_ang < 1e-3`) prior to `pl.parallel_offset_opt(offset, &PlineOffsetOptions { handle_self_intersects: false, .. })`, eliminating all debug panics with identical debug and release digests.

All pre-existing `rslaser-cam-nc` tests (`unit_tests`, `cam_tests.rs`, `nc_tests.rs`) remained 100% green, with `full_1238_goldens` passing in `3.48s` (release) and `28.49s` (debug) with `0` warnings and `0` failures.

---

## 3. Root-Cause Breakdown of Re-Baselined Categories

### A. `chf.json` (11 / 63 diffs — all `dxf/*`)
- `chf/sample_v5` (`2,182` B) and `chf/sample_v9` (`262,036` B): **byte-for-byte identical** to both original `.chf` source files and Python goldens.
- `random/seed000..seed294` (50 docs, step 6): **50/50 byte-for-byte exact** to Python.
- `dxf/*` (11 docs): `rslaser-io::import_dxf` (pure-Rust parser + `read-fonts`/`skrifa` + bundled `NotoSansSC-Regular-subset.otf`) produces slightly different segment ordering/entity serialization than Python `ezdxf`. Notably, **8 of 11** DXF `.chf` outputs have the **exact same byte length** as Python:
  - Identical size: `basic_r2000` (3512), `extrusion` (2188), `gear` (3712), `inserts` (4059), `r12_polyline` (1770), `spline_rational_acad` (743), `text_points` (6972), `visibility` (1136).
  - Size delta 2–4 bytes: `inserts2` (6655 → 6651), `mix` (6348 → 6344), `spline_ellipse` (3325 → 3323).
  - `dxf/text_points` flips `host_dependent` from `true` to `false` because Rust embeds `NotoSansSC-Regular-subset.otf` directly via `include_bytes!` and does not record `doc.extra["texts"]` / `contour.extra["text"]`.

### B. `motion.json` (0 / 189 diffs)
- **189/189 SHA-256 exact** vs Python (`63/63` `smooth/*` + `126/126` `plan/*`). No re-baseline deviation.

### C. `orders.json` (156 / 660 diffs)
- **`random/seed1000..1019`**: **400/400 (`100.0%`) exact** across all 10 modes (`0, 1, 2, 3, 4, 5, 6, 7, 20, 21`) × `small_first={false, true}`.
- **`chf/sample_v5`**: **20/20 (`100.0%`) exact**.
- **`chf/sample_v9` (20 diffs)**: Python filters out `part 0` (`270` contours covered by `part.extra["scan_paths"]`), leaving `n = 19`. Rust's `rslaser-parity-ports::chf` preserves `part 0`'s fly-cut scan-path bytes inside its opaque `_chf_snapshot` round-trip table (guaranteeing byte-exact `262,036`-byte save) without expanding `scan_paths` onto `Part.extra`, so `build_toolpath` emits all `n = 289` contours.
- **`dxf/*` (136 diffs, 84 exact)**: All `220/220` DXF order cases have the **exact same contour count `n`** as Python. `dxf/inserts`, `dxf/r12_polyline`, `dxf/spline_rational_acad`, and `dxf/visibility` are **20/20 exact** each (plus 4 matching `mode0`/`mode0_small` cases across `extrusion`, `inserts2`, and `spline_ellipse`). The remaining 136 diffs reflect entity ordering/geometry differences from pure-Rust `rslaser-io::import_dxf` vs Python `ezdxf` + `shapely`.
- Note: `items_hash` uses Rust's canonical `MotionItem` formatter (with Python `round(v, 6) + 0.0` float normalization) and is frozen in `golden_rust/orders.json`.

### D. `jobs_samples.json` (26 / 26 wire re-baselined) & `jobs_random.json` (300 / 300 wire re-baselined)
1. **Default process/dwell profile difference (affects all 326 wire/frames digests)**:
   - Python `Machine()` defaults to `ProcessConfig.bench()` (emitting follower, gas, PWM, and sync `ManuItem` expansions: `16..277` `process_items`) plus `jump_add_time_ms = 200 ms` post-rapid settle dwell (`200 * N_rapids` extra op-3000 zero-delta steps).
   - Pure-Rust `rslaser-cam-nc` defaults to `ProcessConfig::default()` (`enabled: false`, emitting `process_items = 2`: end-of-program `CLS_MARKER` / `encode_end`) and omits the 200 ms post-rapid settle dwell.
   - Accounting for this fixed `200 * N_rapids` step offset, **105/300** random jobs and **11/26** sample jobs have exact `steps` delta `200 * N_rapids`; **48/300** random jobs are simultaneously exact on `rapid_length_mm` (`<= 1e-6`), `laser_on_length_mm` (`<= 1e-6`), and `steps_delta == 200 * N_rapids`.
2. **Domain-level non-exact breakdown across the 252 remaining `jobs_random` seeds**:
   - `158` seeds: `kerf_comp >= 0` on star-shaped arc/line polylines (synthetic self-intersecting kerf domain where pure-Rust `cavalier_contours` + `i_overlay` replaces C++ GEOS `shapely.buffer`).
   - `53` seeds: `kerf_comp >= 0` on rect/circle contours (analytic/kerf/lead/micro-joint rounding interactions).
   - `23` seeds: star-shaped arc/line polylines with `kerf_comp = -1`.
   - `4` seeds: `sort_mode == 20` without kerf or polylines (native pure-Rust PCATSP + 2-opt/GLS replacing 73 MB C++ OR-Tools). Across all 300 random jobs, `32` seeds use `sort_mode == 20`, of which `13/32` differ in `rapid_length_mm`.
   - `14` seeds: rect/circle jobs with `kerf_comp = -1` and `sort_mode != 20` (minor smooth/lead/overcut differences such as `seed005`, `seed015`, `seed044`, `seed078`, `seed088`, `seed095`, `seed103`, `seed104`, `seed179`, `seed207`).
   - Overall, **`241/300`** random seeds enable kerf compensation (`kerf_comp >= 0`).
3. **Determinism & Parallel Identity**:
   - All **`300/300`** random jobs are verified bit-for-bit identical between serial `compile_job` and `rayon` parallel `compile_job_parallel` across `wire` SHA-256, `frames(first_seq=1)` SHA-256, `markers`, `cut_blocks`, `pulse_carry` (exact `f64::to_bits`), and `estimate_total_s` (exact `f64::to_bits`).

---

## 4. Regression Gate Usage

```bash
export PATH="$HOME/.cargo/bin:$PATH"
cd /home/dev/scratch/rslaser/rust

# Strict 1,238/1,238 regression gate + 300/300 serial-vs-rayon check + Python motion/chf invariants
cargo test -p rslaser-cam-nc --release --test full_1238_goldens

# Optional cross-comparison printout against original Python goldens
RSLASER_COMPARE_PY_GOLDEN=1 cargo test -p rslaser-cam-nc --release --test full_1238_goldens -- --nocapture

# Explicit re-baseline (only after reviewing changes)
RSLASER_WRITE_GOLDEN_RUST=1 cargo test -p rslaser-cam-nc --release --test full_1238_goldens
```
