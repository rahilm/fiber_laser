# `rslaser` Rust Ground-Truth Test Fixtures & Assets

Generated deterministically from the read-only Python reference (`/home/dev/scratch/rslaser/rebuild`, CPython 3.12.3) and parity DXF samples (`/home/dev/scratch/rslaser/parity/samples/`) so `cargo test` never needs to invoke Python.

## Regeneration

```bash
QT_QPA_PLATFORM=offscreen /home/dev/scratch/rslaser/rebuild/.venv/bin/python \
    /home/dev/scratch/rslaser/rust/test-fixtures/generate_from_python.py
```

The script isolates `RSLASER_DATA_DIR`, `RSLASER_CONFIG_DIR`, and `RSLASER_APP_DIR` to temporary directories (cleaned up on exit) and writes strictly inside `/home/dev/scratch/rslaser/rust/assets/` and `/home/dev/scratch/rslaser/rust/test-fixtures/`.

---

## 1. Open MIT/OFL Assets (`/home/dev/scratch/rslaser/rust/assets/`)

Total: **183 files** (integrity hashes recorded in [assets_manifest.json](file:///home/dev/scratch/rslaser/rust/test-fixtures/assets_manifest.json)):

- `i18n/en.json` — English catalogue (5,343 strings + legacy key map) from `rebuild/rslaser/i18n/en.json`
- `params/rslaser_params.json` — 1,129 parameter definitions from `rebuild/rslaser/formats/data/`
- `fonts/` (4 files) — `NotoSansSC-Regular-subset.otf`, `NotoSansArabic-Regular-subset.ttf`, `OFL-NotoSansArabic.txt`, `OFL-NotoSansCJK.txt`
- `ui/layer_colors.json` — layer palette from `rebuild/rslaser/ui/resources/layer_colors.json`
- `ui/icons/tabler/` (175 files) — 174 Tabler SVG icons + `LICENSE`
- `ui/icons/app/` (1 file) — `rslaser.svg`

---

## 2. Golden Digests & PRNG Ground Truth (`golden/`)

- Copied verbatim from `rebuild/tests/golden/` (7 files):
  - `chf.json`, `exemplars.json`, `jobs_random.json`, `jobs_samples.json`, `manifest.json`, `motion.json`, `orders.json`
- Generated:
  - `golden/py_mt19937_vectors.json` (185,869 bytes):
    - Seeds `[0, 1, 2, 7, 42, 100, 257, 299]`: first 32 `random()` values (`v`, `hex`, IEEE-754 `u64` `bits` decimal string), `randint(a, b)` (16 calls per pair across 7 pairs from fresh `Random(seed)`), and `uniform(a, b)` (16 calls per pair across 5 pairs from fresh `Random(seed)`).
    - Full bit-exact JSON snapshots of `tools/make_goldens.py::random_doc(seed)` + expected `random_case(seed)` digests for seeds `[0, 1, 2, 257, 299]`.

---

## 3. Bit-Exact Parity Math & Motion/NC Vectors (`parity_math_vectors.json`)

Every float is stored as `{"v": number|"nan"|"inf"|"-inf", "hex": "<float.hex()>", "bits": "<u64 decimal>"}`:

- `crtmath`: musl/fdlibm double-eval reference (`rslaser.parity_ports.crtmath`) compared against CPython `math`:
  - `acos`: 147 inputs (8 ULP diffs vs `math.acos`)
  - `atan`: 132 inputs (2 ULP diffs vs `math.atan`)
  - `atan2`: 138 pairs (14 ULP diffs vs `math.atan2`)
  - `hypot`: 134 pairs (16 ULP diffs vs `math.hypot`)
  - `corner_90_deg`: exact `pi/4`, `cos(pi/4)`, `1/sqrt(2)`, `dot`, `crtmath.acos` vs `math.acos`, and rounded step count (`23` at 2°/step)
- `cpython_hypot`: 243 step pairs across `(-255..255)`, 10 extreme-magnitude pairs, and 24 explicit fractional/scaled pairs where CPython 3.12 `math.hypot` differs from `crtmath.hypot`.
- `py312_fsum`: 9 cancelling/accumulating sequences comparing CPython 3.12 `sum(xs)` (Neumaier `TwoSum`) vs naive left-fold `acc += x`, plus `seed257_contours` and 10 random contours (`first_random_contour_ulp_diffs`) exhibiting 1-ULP diffs on `sum(seg_lens)` vs left-fold. (Note: `seed257`'s own contour `seg_lens` sums all have `ulp_diff = 0`; the 3.11-vs-3.12 divergence noted in `make_goldens.py` originates downstream of direct contour segment-length summation.)
- `msvc_rand`: first 64 `MsvcRand(seed).rand()` outputs for seeds `[0, 1, 2, 42, 12345, 0xFFFFFFFF]`.
- `curvetable`: 3 cubic `CurveTable` instances (`cubic_uturn_spline`: 101 recs, `cubic_clamped_wave`: 1245 recs, `cubic_quarter_arc_approx`: 307 recs) with `records_head` (up to 40 `_Rec` slots), `nurbs_eval(..., der_count=2)`, and 6 `on_length` vectors. Note `curvetable._Nurbs` is strictly cubic (`order = 4`).
- `contour_smoother`: `smooth_nodes(..., tol=0.05)` on `square_90deg` (15 nodes), `triangle_sharp` (9 nodes), `zigzag_short_lines` (47 nodes), `arc_tangent_line` (11 nodes).
- `scurve_profile`: 6 `scurve_profile` cases (`full_7phase`, `short_no_cruise`, `asymmetric_vs_ve`, `decel_only`, `zero_length`, `tiny_cruise_low_j`) with 11-point `(t, position, velocity, state)` samples.
- `plan_velocity`: 2 `PathPoint` plans (`square_50_corner`: 2535 samples / 4 blocks, `curved_slowends`: 666 samples / 5 blocks).
- `emitter`: 6 `Emitter.to` calls (7 emitted steps, `overspeed_end = 1`) covering `pulse_carry` accumulation, negative/`0`/`>65535` dual `freq` clamping (`Emitter._step` clamps to `0..65535`, then `encode_step` remaps `0 -> 5000`), `duty` clamping, laser-off zeroing, and `|dx| > 127` overspeed splitting.
- `manu_encoder`: 17 `ManuItem` encodings covering `CLS_PIERCE_START`, `CLS_PIERCE_END`, `CLS_FIX_HEIGHT`, `CLS_FOLLOW`, `CLS_LIFT`, `CLS_FINAL_LIFT`, `CLS_PRE_JUMP`, `CLS_DWELL_3002`, `CLS_MARKER`, `CLS_SYS` (laser/DO/DA/delay), `CLS_ADV_FIX_HEIGHT`, `CLS_AFTER_GRADUAL`, `CLS_PEAK`, `CLS_WAIT_ZF`.

---

## 4. Protocol & Device Wire Vectors (`protocol_vectors.json`)

- `crc16_modbus`: known payloads + corrupted frame check.
- `cext_modbus`: 6 TX `Request` packets (`crc_byteorder="big"` BE16 CRC, alongside LE16 comparison showing byte swap) and 3 RX `Response` packets (`crc_byteorder="little"` LE16 CRC, including exception reply).
- `fifo_items`: 21 encoded FIFO items (`op 3000`, `3001`, `3002`, `2001`, `2004`, `103..109`, `3`, `9999`), full `parse_fifo_items` round-trip (21/21), and `build_fifo_frames` sample.
- `io_ports`: all 26 ports (`1..10 -> sub 2`, `11..26 -> sub 13`), `sub_masks_of_ports`, and `ports_of_sub_mask` (including fail-closed mapping of `sub 2` bits `10..15` onto outputs `11..16`).
- `status_alarm_decode`: 6 `alarms.decode(word1, word2, axis_status)` cases + `blocks_arming` codes.
- `pendant_xhc`: UTC day-of-month checksum cases, special input decoding (Fn chord, `0xFF` release normalization, `aux` bounds, bad checksum, wrong report ID, short report, alt checksum branch), `day_sync_report`, `fid_report`, `raw_reports`, 10 `output_report` vectors contrasting `model=0` vs PID `0x026C` LED bit remap (8 differing outputs), `led_mask` for both DevID ranges (`0x9268..0x9361` vs outside), and `PendantStatus.parse`.

---

## 5. Domain Vectors (`domain_vectors.json`) & Sample Files (`files/`)

### Sample Files (`files/`, 14 files)

- `sample_v5.chf` (2,182 B), `sample_v9.chf` (262,036 B) — copied from `rebuild/tests/data/chf/`
- `sample_opaque_roundtrip.chf` (2,115 B) — round-trips byte-identically; `parts[0].extra["chf"]` is `ChfGroup`, `parts[1].extra["chf"]` is `ChfContour`
- `sample_opaque_edited.chf` (2,116 B) — single contour grafted edit on `parts[0].contours[1]`, `parts[1]` unchanged
- `v0_sample.rsz` (858 B) — copied from `rebuild/tests/data/project/`
- `sample_current.rsz` (1,226 B) — current `rslaser-project` v1 zip container
- `sample.nestproj` (2,835 B) — `scFlie` nest project with parts, sheets, and placement results
- `HardPara.xml` (10,179 B), `ManuPara.xml` (8,747 B), `LayerPara.xml` (43,794 B) — default parameter XMLs (`A0.EnableType=1` in HardPara)
- `sample.aut` (46,039 B) — tag-concatenated task container (`TASK_GRAPH`, `TASK_LAYER`, `TASK_MANU`, `TASK_PARAM_ONE`, `TASK_PARAM_TWO`, `TASK_IS_BREAK`)
- `sample.enc` (196,233 B) — plain tag-concatenated offline container (`NEXCUT_OLPI_END`, `NEXCUT_OLPF_END`, `NEXCUT_JPG_END`, `NEXCUT_LAYER_XML_END`, `NEXCUT_CHF_END`). **Note**: `rebuild/rslaser/nc/offline.py` does **not** implement `0xA5` XOR or zlib wrapping (its docstring records `"Whether .enc/.encex are additionally encrypted is U (the rebuild writes the plain container)"`).
- `sample.svg` (532 B) — SVG with rect, circle, cubic Bézier path, translated group, hidden group
- `sample.gcode` (428 B) — exported G-code with re-import verification

### Vector Groups in `domain_vectors.json`

- `dxf_imports`: all 12 `../parity/samples/*.dxf` files imported in **both** `mode="faithful"` and `mode="modern"` (0 errors) with counts, bboxes, lengths, and per-part/per-contour summaries.
- `svg_import`, `gcode_io`, `chf_roundtrip`, `rsz_project`, `nestproj`, `param_xml`, `aut_task`, `enc_offline`.
- `cam_kerf`: `offset_contour` (square out/in, L-shape out, circle in) + `kerf_corner_join` (90° and skew).
- `cam_leads`: `lead_in` (`kind` `0..3` × `flag` `0/1`) and `lead_out` (`kind` `0..2` × `flag` `0/1`).
- `circle_fit`: `fit_arcs` on closed 36-point circle and open line+arc+line.
- `ordering`: modes `[0, 1, 2, 3, 4, 5, 6, 7, 20, 21]` × `small_first` `{0, 1}`.
- `flycut`: `circle_fly`, `line_fly`, and `_snap_switches`.
- `microjoint`: `auto_joints` (count=4, spacing=35 with `joint_at_head=True`) and `split_by_joints`.
- `engrave`: 12×16 `image_ops` outputs (`to_gray`, `brightness_contrast`, `binarize`, `invert`, `gaussian_blur`, `flip_h`, `flip_v`, `crop`, `resize_nearest`, `floyd_steinberg`, `halftone`) + `raster` (`format_f3`, `pixel_power`, `generate_gcode` for `none`/`dither`/`halftone`).
- `labels`: `polylabel` (`marking.place_text` on L-shape and square-with-hole), `qr_matrix` (`RSLASER-001`, `PART:A1|QTY:4`), and `PdfDocument` (`%PDF-1.4`, 917 B, `text_width`, `fit_text`, `winansi`, base64 PDF bytes).
- `onshape_geometry`: 2 synthetic B-rep cases (`plate_with_holes`, `plate_with_slot`) from `plugins/rslaser-onshape/tests/models.py` with full response JSON, chosen face, plane thickness (`3.0 mm`), and flattened 2D loops.

---

## 6. Services & UI Catalog (`ui_services_catalog.json`)

- `config_schema`: all **1,219** `ConfigService.schema` entries from `MainWindow` with `EXTENSIONS` (`registry`: 1,040; `app`: 112; plugins: 67), sorted by `key`, plus `settings_catalog` counts (13 pages, 122 entries).
- `commands`: all **350** registered command IDs (`engineer`: 250, `operator`: 72, `service`: 28), with effective `min_mode`, `raw_min_mode`, `owner`, `workspace`, `checkable`, `takes_arg`, `label`, `shortcut`/`shortcuts` (36 commands), `menu_locations` (346 commands via `File` menu + `menu_spec.layout`), and `ribbon_tabs` (255 commands mapped across 12 live tabs).
- `ribbon_layout`: all 12 live Classic Ribbon tabs + 7 base `ribbon_spec.TABS` + `FILE_MENU`.
- `units`: `SYSTEM_UNITS`, `UNIT_TABLE` keys, `ALIASES`, 12 `fmt` cases (metric/imperial, comma decimal, RTL `U+200E` LRM), 11 `parse` cases (`mm`, `in`, `1/8"`, `2'6"`, `2' 6 1/2"`, `mm/s`, `ipm`, `bar`, `psi`, `mm/min`, `m/s²`), and 32 round-trip checks (max drift `1.421e-14`).
- `i18n`: 11 shipped language metadata rows, CLDR `plural_category` matrix (12 languages × 16 `n` values), 12 English `.one`/`.other` plural examples, and 4 RTL LTR-isolate (`U+200E`) vectors.
