# Performance: measurements before and after (Wave 2, performance and libraries track)

The "before" numbers are those of docs/review/architecture.md §4 (work/review/perf/, same
machine class). "After" was measured on this branch, CPython 3.12, 64-core x86-64 Linux,
offscreen Qt. The benchmark scripts are in `tools/bench/` (path-independent copies of the
review's scripts plus a few new ones). Every change below keeps `tools/make_goldens.py --check`
bit-identical on the default profile.

## Current figures (re-measured 2026-11-11)

The tables further down record each track's before / after **as measured then**, mostly on a
host at load average 230-260 (3-5x slower than a quiet desktop). The rows the 2026-11 deep
review found stale (perf.md finding 13) were measured again on the current code (commit
`4dc0363`, the plugin and docs work of wave 2 on top of the wave-1 fixes):

**Machine:** the same shared 64-core x86-64 Linux host (an AMD engineering-sample server CPU) (125 GB RAM), CPython
3.12, offscreen Qt (PySide6 6.12), C kernel on, **load average 8-11** (other jobs running, about
a sixth of the cores busy): close to a quiet workstation, but not an idle one. Single runs vary
by about 20 %; where a row gives a range it is the spread of three runs. Commands from the
repository root with throw-away `RSLASER_CONFIG_DIR` / `RSLASER_DATA_DIR`.

| Row | Before (documented below) | Now | How |
|---|---|---|---|
| `build_toolpath`, 2,000 parts, sort 5 | 0.27 s | **287-299 ms** standalone; 547-579 ms as the first calls in `bench_large.py` (cold caches) | `tools/bench/bench_toolpath.py 2000`, 3 runs |
| `MainWindow.set_document`, 2,000 parts | 1.0 s | **736-764 ms** | `tools/bench/bench_large.py 2000`, 3 runs |
| `MainWindow._refresh` per edit, 2,000 parts | 0.65 s (1.1 s single run) | **51-53 ms** (the compile no longer follows every edit) | same |
| `select_parts(all)`, 2,000 parts | 148 ms | **127-195 ms** | same |
| rubber band, all, 2,000 parts | 162 ms | **196-310 ms** | same (`_rubber_select` of the whole drawing) |
| one-part nudge, synchronous, 2,000 parts | 115-210 ms | **median 64 ms** (29-208 ms over 7 nudges; the first is the slowest) | `w.nudge(±1, 0)` with one part selected, bare `MainWindow`, 1 s between nudges |
| `canvas.set_toolpath`, 2,000 parts | 117 ms | **median 95 ms** (65-97 ms), the overlay finished at once (`finish_overlay`) | `set_toolpath(build_toolpath(...))` on the same window, 5 runs |
| part list: refresh after an edit of 10 parts / unchanged / first fill | 22 / 21 / 248 ms | **6.0 / 4.7-5.7 / 226-228 ms** | `tools/bench/bench_partlist.py`, 3 runs |
| default compile, 1,000 parts, 5.0 M steps | 2.93 s serial, 0.96 s with 4 processes | **1.13 s** wall with the default workers (runs 1.62 / 1.15 / 1.13 s), 0.23 µs/step | `tools/bench/bench_throughput.py --parts 1000 --repeat 3` |

The nudge and `set_toolpath` driver is not in `tools/bench/` (it is twenty lines around
`bench_large.py`'s document). Not re-measured here: job-start latency and memory, the repaint
per head move, open-to-interactive; their current figures are those of the wave-1 fixes in
§8 and §9 ("after" columns) and in CHANGELOG.md.

## 1. Headline numbers

| Measurement | Before | After | How |
|---|---|---|---|
| `build_toolpath`, 2,000 parts, sort 5 (default) | 2.2 s | **0.27 s** (0.29 s inside a MainWindow session) | `tools/bench/bench_toolpath.py 2000`, best of 3 |
| `build_toolpath`, 2,000 parts, sort 0 | 1.42 s | 0.14 s | same |
| `build_toolpath`, 2,000 parts, sort 6 / 20 / 21 | 2.24 / 3.9 / 1.45 s | 1.0 / 2.6 / 0.2 s | mode 6 (ring sort) and 20 (2 s time limit) not vectorised |
| `MainWindow._refresh` per edit, 2,000 parts | 3.6 s | **0.65 s** best of 3 (1.1 s in `bench_large.py`'s single run) | rest: canvas 0.2 s, overlay 0.13 s, part list 0.16 s (`ui/panels.py`, not this track) |
| `MainWindow.set_document`, 2,000 parts | 3.76 s | 1.0 s | `tools/bench/bench_large.py 2000` |
| `build_toolpath`, 30,000-part scan | 11.3 s | 1.35 s | `tools/bench/bench_scan_canvas.py 30000` |
| **Open the 30,000-part scan** (`MainWindow.set_document`) | **351 s** | **5.4 s** | same |
| Open an 800×600 dither engraving (184,627 burn runs) | > 454 s (canvas 6.9 s + sort-0 toolpath 447 s) | **1.18 s** as one raster object | `tools/bench/bench_raster.py` |
| Wire memory per hour of job | ~1 GB (792 MB measured) | **69 MB** | `tools/bench/bench_wire_memory.py 300` |
| Emitter (sample → quantise → encode) | 2.5–3.4 µs/step | 0.15–0.17 µs/step with the optional C kernel | `tools/bench_native.py` |
| Default compile (smoothing on), 1,000 parts, 5 M steps (Review 2, §7) | 50.96 s | **2.93 s** serial, **0.96 s** with 4 planning processes | `tools/bench/bench_throughput.py --parts 1000` |
| Memory of a compile with the C kernel (Review 2, §7) | 206 B/step peak, +437 MB RSS per M steps | **26 B/step**, **+26 MB** per M steps | `bench_throughput.py --mem` |
| 800×600 dither engraving compile, 54.6 M steps (Review 2, §7) | 119 s, +8.2 GB RSS | **35 s, +1.2 GB** | `bench_throughput.py --raster 800` |
| `build_toolpath`, 8,000 parts, sort 6 (ring sort, Review 2, §7) | 14.7 s | **1.42 s** | `bench_throughput.py --parts 8000 --order 6` |

## 2. Ordering kernels (P1-4, architecture.md §4.3 item 3)

Where the time went (review profile): `local_optimal_elems` O(n²) nearest neighbour (25 M
`approx_hypot` calls at 5,000 parts), `build_tree` O(n²) containment scan, `_cheapest_pos`
O(n) per insertion, `containers_last_faithful` O(n²).

What changed, all bit-identical:

* `parity_ports/cadmodule/ordering_fast.py`: drop-ins for `local_optimal_elems`,
  `containers_last_faithful` and `import_sort`, which `ORIGINAL` now points at. numpy, a
  uniform grid and an STRtree are used only as filters that provably keep every candidate the
  reference could pick. The decision is made by the reference's own scalar functions, in its
  order, with its first-match tie-breaks. The proof for each filter is in the docstrings. The
  statement-level references stay, reachable as the `"original-reference"` profile.
* `cam/ordering.build_tree`: STRtree candidates, exact tests unchanged (`build_tree_reference`).
* `geom/curves.flatten_points` / `flatten_cached`: `Contour.points` bit for bit, with each arc's
  angle, sweep and radius computed once, plus a cache keyed on segment values.
* `cam/toolpath.prepare_cached`: an unchanged contour reuses its prepared form across builds.
  The checks are the same object, segment values, extra entries, a craft snapshot, depth,
  CamParams, the kerf default and the profile.
* `build_toolpath` pauses the cyclic GC (about 20 % of a build in a large session).

Verification: hypothesis comparisons against the references (`tests/test_ordering_fast.py`:
random elements on grids and floats, ties, duplicates, zero-size boxes; 1,500–5,000-element
cases that run the grid rings, the brute-force fallback and the gap filters); the 660 order
goldens; the parity run; `tests/test_prepare_cache.py` (cached builds equal uncached ones,
also after in-place edits).

| Kernel (random input) | Reference | Fast |
|---|---|---|
| `local_optimal_elems`, 5,000 open | 7.9 s | 0.07 s |
| `local_optimal_elems`, 3,000 open, 3 clusters | 2.7 s | 0.10 s |
| `local_optimal_elems`, 3,000 closed | 1.1 s | 0.22 s |
| `build_tree`, 4,000 contours (2,000 parts) | 0.71 s | 0.10 s (0.075 s with a warm flatten cache) |

Not done: ring sort (modes 6/7, still O(n²) in a port), band sort (1–4) and the mode-20
local search; a background, debounced toolpath (needs the UI / `PlannedJob` worker of the
Services track; the toolpath is now under 300 ms, so it is no longer urgent).

## 3. Raster engraving object (P2-3)

`cam/raster_engraving.py`: one `RasterEngraving` (numpy arrays of runs: x0, x1, row, row_y,
power) carried by a single Part whose contour is a frame. It has its own toolpath emitter,
whose MotionItems are exactly those of today's per-segment Parts under sort 0, and its own
canvas item (one image). `expand_document` gives today's Parts for `.chf` save (byte-identical).

| 800×600 dither, width 100 mm, rho 10 | Per-segment Parts | Raster object |
|---|---|---|
| `canvas.set_document` | 6.9 s, 553,884 scene items | 47 ms, 7 items |
| `build_toolpath` | 447 s | 0.91 s (1.48 M items) |
| render | 2.9 s, then 1.7 s | 3.7 ms |
| undo snapshot (`deepcopy`) | 8.9 s | 0.2 ms |
| document memory | 234 MB | 4.2 MB |
| generation | 1.5–1.9 s + `parse_gcode` | 31–36 ms |

Identity: `compile_job(...).wire`, `.frames()`, markers and cut blocks equal for the
none / halftone / dither modes (`tests/test_raster_engraving.py`; `RSLASER_SLOW=1` for
200×150 px; `bench_raster.py --compile 5000`: 1,533,462 items equal).

Canvas level of detail: above 3,000 contours no per-contour markers, labels, arrows or boxes,
and contours smaller than 3 px are drawn as a point. Unchanged contours reuse their display
path (`_contour_path` cache). The per-segment 185k-part document then opens its canvas in
2.6 s instead of 6.9 s.

**JumpAddTime settle.** It stays 200 one-period dwell steps on the wire. A single dwell item
(`OP_3002` / `OP_WAIT`) would be a different FIFO item and would also move the frame
boundaries, because each step is its own frame-size-test group. So the wire cannot be
identical. Instead, the packed wire (§4) stores those 200 identical steps as one item with a
count of 200. In a 5,000-run scan job they are 68 % of all steps.

## 4. Packed step arrays (P2-1)

`nc/packed.py`: `compile_items` collects the wire into run-length packed numpy arrays (words,
run offsets, counts, group-start flags). `Job.wire` is a `PackedWire`, an immutable sequence
of the same lists of ints. `Job.frames()` / `iter_frames()` build frames directly from the
arrays, identical to `build_fifo_frames` (hypothesis test plus the goldens, which hash
`Job.wire` and `Job.frames()`). `Job.to_shared()` / `Job.from_shared()` move the arrays through
`multiprocessing.shared_memory`.

| 300-part job (904,525 steps, 905 s of replay) | Plain lists | Packed |
|---|---|---|
| retained wire memory | 199 MB (229 B/item) | 17.3 MB (20 B/item) |
| per hour of job | 792 MB | 69 MB |
| peak during compile | 207 MB | 34 MB |
| `frames()` | 0.70 s | 0.17 s |
| hand-off to a child | pickle 150 ms, 18.8 MB | shared memory 35 ms (0.8 MB pickled metadata, 11.3 MB block) |
| compile time | 3.8–3.9 s | 4.0 s (+4 %) |

The streamer keeps the wire packed (perf review 2026-11-09, finding 1): `WireJob.of` takes the
`PackedWire` as it is, the per-item byte and time tables are numpy (`wire_timing`), the frames
are built one at a time when they are sent (`stream.PackedFrames`, boundaries from
`PackedWire.frame_bounds`), `Job.summary()` counts frames without building them, and
`preflight.job_extent_mm` works on the runs. The streaming child receives the wire through
shared memory (`WireJob.share` / `attach`), not a pickle. Host work on Start, single thread
(`stream_prep.py` of the review):

| step | 300 parts (1.49 M steps), before / after | 1,000 parts (4.98 M steps), before / after |
|---|---|---|
| `job.summary()` | 311 / 41 ms | 1,053 / 145 ms |
| `preflight.job_extent_mm` | 823 / 22 ms | 3,651 / 69 ms |
| `WireJob.of` + `JobStreamer.prepare` | 9,000 ms, +684 MB / 53 ms, +77 MB | 27,551 ms, +2.1 GB / 205 ms, +138 MB |
| hand-off to the child (parent + child) | pickle 291 + 444 ms, 33 MB, child +318 MB / shared block 31 + 8 ms | 979 + 1,348 ms, 109 MB, child +1.1 GB / 77 + 19 ms |

In the window against the simulator (one core, compile pool off; `make_doc(N)`, 2,700 parts
scaled 0.42 as in the review), Dry run: `su.dry_run()` returns after 329 → 8 ms (300 parts) and
2,140 → 47 ms (2,700 parts); the first frame reaches the card 10.5 → 1.9 s and 75.6 → 16.3 s
after the click (most of the 16 s is the dry-run compile, a cache miss of the preview plan);
the largest GUI-thread gap during it 616 → 86 ms and 4,058 → 651 ms. The Start click returns
after 2,405 → 34 ms at 2,700 parts. The pre-flight of Start / Dry run runs in a worker on the
planned job (`SafetyUI._preflight_async`).

## 5. Native kernel (P2-2): the default

`rslaser/_native/_emitter.c` (CPython C API, MIT), an optional extension of the rslaser
distribution compiled by `uv sync` / `pip install` when a C compiler is present: the whole
`emit_samples` loop with identical IEEE operations (`-O2 -ffp-contract=off -fno-fast-math`,
MSVC `/O2 /fp:precise`, no `-march`; an objdump check refuses FMA instructions) and CPython's
own `math.hypot` called back. **The default profile `"original"` uses it** after a built-in
self-check against the Python port at first use (about 25 ms); without a compiler, or if the
check fails, the Python port runs with a logged warning. `RSLASER_NATIVE=0` forces the port,
`=1` requires the kernel. `tools/native_parity.py` (port vs the default on the kernel): 326
golden jobs (26 samples + 300 random), 3,045,237 steps, 0 differences. Details in
[NATIVE_KERNEL.md](NATIVE_KERNEL.md).

**Smoothing off vs the default profile.** The default machine smooths corners before planning
(`Machine(smooth=True)`, CContoutSmooth), and that is what the application compiles. The first
figures of this section were measured with `smooth=False`, which isolates the emitter but
understates a real compile about 3x (Review 2, performance §2.1: about 70 % of a default
compile is the smoother). Both are given below; `tools/bench_native.py` measures the first,
`tools/bench_native.py --smooth` the second.

Re-measured 2026-10-19 on this branch: CPython 3.12.14, gcc 13.3, x86-64 container on a
shared 64-core host with a load average of about 250 (so absolute times are pessimistic; the
ratios held over repeated runs), `python tools/bench_native.py [--smooth] --repeat 3`, best of
3, `RSLASER_NATIVE=1`; `identical=True` for every pair (Python port and kernel give the same
wire):

| Job | machine | `compile_job`, Python port (`RSLASER_NATIVE=0`) | C kernel (default) | `compile_items` per step, Python / kernel |
|---|---|---|---|---|
| sample_v9.chf (142,155 steps) | **smoothing off** (`smooth=False`) | 0.76 s | 0.40 s (1.9x) | 5.19 / 2.71 µs/step |
| sample_v9.chf (148,619 steps) | **default profile** (smoothing on) | 1.99 s | 1.64 s (1.2x) | 13.08 / 10.74 µs/step |
| 300 parts (904,525 steps) | **smoothing off** | 3.86 s | 1.96 s (2.0x) | 4.25 / 2.01 µs/step |
| 300 parts (918,325 steps) | **default profile** | 6.92 s | 5.06 s (1.4x) | 7.44 / 5.31 µs/step |

The emitter alone (every `emit_samples` call of the job recorded and replayed): 3.0-3.9 µs/step
on the Python port, 0.16-0.20 µs/step on the kernel (16-19x), with either machine. So the
kernel's gain on a default compile is smaller (1.2-1.4x instead of about 2x): the smoother
(curve table, `crtmath`, `smooth.py`) and the duplicate planning of `estimate_time` dominate
it, not the emitter (ROADMAP Review 2, Wave B: native smoother and curve tables).

The earlier figures (2026-10-19, CPython 3.13, `smooth=False`, best of 5, load about 233) were:

| Default emitter, **smoothing off** | `compile_job` (document -> job) | first compile in a fresh process (incl. selection + self-check) |
|---|---|---|
| Python port (`RSLASER_NATIVE=0`) | 0.64 s | 0.79 s |
| C kernel (default) | 0.35 s (1.8x faster) | 0.55 s |

| Job, **smoothing off** | compile_items, Python | native | emitter alone, Python | native |
|---|---|---|---|---|
| sample_v9.chf (142,155 steps) | 0.62 s (4.34 µs/step) | 0.33 s (2.28 µs/step) | 2.37 µs/step | 0.15 µs/step |
| 300 parts (904,525 steps) | 3.26 s (3.60 µs/step) | 1.65 s (1.82 µs/step) | 2.71 µs/step | 0.18 µs/step |

What remains of `compile_items` with the kernel is planning, `geom.at` sampling and the process
items, not the emitter.

## 6. Libraries and options

| Item | Measurement |
|---|---|
| SVG import (svgelements) | 167 icon SVGs: 0.15 s (old parser 0.09 s), true Arcs instead of flattened ones |
| Kerf pyclipper fallback (opt-in) | 67 golden fallback contours: 2,834 segments (1,836 Arcs) vs 26,411 lines from shapely; jobs_random 18.9 s vs 21.3 s |
| Text (fontTools + uharfbuzz) | "Rslaser" 0.9 ms, a CJK string 3.1 ms, Arabic 1.3 ms; no QApplication (Qt: 91 ms start + 8.9 ms) |
| Modern DXF import | same or faster than faithful on the 11 samples (spline_ellipse 9 vs 16 ms, text_points 102 vs 190 ms) |
| OR-Tools mode 20 (opt-in) | 117 contours: rapid 3,067 vs 3,126 mm (−1.9 %); 698 / 2,290 contours: no gain in 2 s (seeded with the built-in order, never worse; about 2× the time) |
| spyrrow nesting (opt-in) | last sheet 10–14 % shorter; full-sheet utilisation 62 % vs 66 % (raster); uses the whole time limit (30 s) vs 0.3–0.7 s |
| Ruckig planner (opt-in, not hardware-validated) | job time −5 % over 13 samples + 300 random jobs; corner-heavy paths −15 to −35 %; limits met exactly |
| Linux PyInstaller bundle | 357 MB / 139 MB tar.gz with all extras (slim 281 / 111 MB); clean build 49 s |

## Part list (Wave 3, run track)

`ui/part_list.PartBoxes` (formerly in `ui/panels.PartListPanel`) caches each part's bounding box
by `uid`, validated by the identity of its segment objects (edits replace them).  The list is a
`QAbstractTableModel` (`ui/part_list.PartListModel`, since 2026-11): an edit compares only the
rows of the parts it changed and signals only the rows that differ (`dataChanged`; a paste
inserts rows), and sorting / filtering keep a list of part indices instead of a proxy model, so
the selection maps rows to parts directly.  Measured at 2,700 parts: an unchanged update 5 ms,
a one-part edit 3-4 ms, the selection of all rows from the canvas a few ms (the model's
`flags()` is a constant: three enum ORs per cell cost 0.5 s on a select-all).  2,000 parts (a square and a
circle each), offscreen, machine load ~230 on 64 cores:

| | before | after |
|---|---|---|
| first fill | 298 ms | 248 ms |
| refresh after an edit of 10 parts | 306 ms | **22 ms** |
| refresh, nothing changed | 298 ms | **21 ms** |

The 250 ms coalescing timer in `MainWindow._document_changed` (shell) can go: the refresh is now
cheap enough to run inside each edit.  Benchmark: `tools/bench/bench_partlist.py`.


## 7. Compile throughput, Review 2 (throughput track)

Everything here is the **default profile with smoothing on** (`Machine()`, the default for
contours; the earlier sections measured `smooth=False`), on the review's drawing
(`tools/bench/bench_throughput.py`: N parts, half a 24 mm square with a 10 mm hole, half a
24-point star with two 4 mm holes, 2 mm line lead-ins, four layers, `CamParams()`).  Times are
`compile_items` (the toolpath is built once beforehand), best of 2-3, CPU time of the compiling
process (the wall time where a pool is involved); CPython 3.12, gcc 13.3, a shared 64-core
x86-64 host at load average 230-260, so absolute times are pessimistic (3-5x a quiet desktop):
compare within a column.  "Before" is commit f7a1ea0 (the start of the track) measured in the
same session.  Every row's output is bit-identical to the others: the same fingerprint of wire,
frames, markers, cut blocks, steps, carry, laser length and estimate, printed by the bench), the
goldens `--check --strict` with `RSLASER_NATIVE=1` and `=0`, and `tools/native_parity.py`
(326 jobs, 0 differences, also with `--workers 4`).

### Compile time, one step at a time (C kernel, 200 parts, 996 249 steps)

| state | compile_items | us/step |
|---|---|---|
| before (f7a1ea0) | 10.14 s | 10.2 |
| 1. no duplicate estimate pass (P1-4) | 7.05 s | 7.1 |
| 2. packed arrays from the kernel, rapids in one call (P1-6) | 6.28 s | 6.3 |
| 3. crtmath, curve tables, path / plan sampling in C (P1-5) | 0.63 s | 0.63 |
| 4. + rapid samples in C and memoised per length | 0.58 s | 0.58 |
| 4. + a pool of 4 planning processes (P2-5), warm | 0.18 s wall | 0.18 |

### Before / after, both sizes, both implementations

| | 200 parts (1.0 M steps) | 1 000 parts (5.0 M steps) |
|---|---|---|
| C kernel, before | 10.14 s | 50.96 s |
| C kernel, after, serial | 0.58 s (17x) | 2.93 s (17x) |
| C kernel, after, 4 workers | 0.18 s wall (56x) | 0.96 s wall (53x) |
| C kernel, after, auto (8 workers from 600 chains) | 0.58 s (500 chains: serial) | 0.98 s wall |
| Python port (`RSLASER_NATIVE=0`), before | 12.54 s | 62.86 s |
| Python port, after, serial | 9.40 s | 47.56 s |
| Python port, after, 8 workers | 3.82 s wall | 18.55 s wall |

The Python port's gain is the estimate pass (P1-4) and the rapid memo only; it stays the
reference.  With the kernel, what is left of a serial compile is the smoother's Python
structure (primitives, corners, blend control points, nodes), the velocity planner, the
estimate chains that differ from the compile chains (the lead-in joint), the process items and
the item loop; in parallel mode the sequential tail (emitter, rapids, process items, packing)
is about 0.9 s CPU per 5 M steps, which bounds the speed-up (4 and 8 workers give the same).
The first parallel compile of a process also starts the workers (about +0.3 s here).

### Memory per step (one compile, 200 parts; tracemalloc and RSS growth)

| | retained | peak (traced) | RSS growth |
|---|---|---|---|
| C kernel, before | 22.4 B/step | 206 B/step | +437 MB per million steps |
| C kernel, after | 22.4 B/step | **26 B/step** | **+26 MB per million steps** |
| Python port, before | 22.4 B/step | 47 B/step | +32 MB per million steps |
| Python port, after | 22.4 B/step | 48 B/step | +40 MB per million steps |

1 000 parts with the kernel: peak 25 B/step, +26 MB per million steps.  The steps go straight
into the packed arrays (the C `Sink`, uint32 words, no Python object per step).

### The 800 x 600 dither engraving (54.6 M steps, `--raster 800`, compile_job)

| | compile_job | RSS growth | max RSS |
|---|---|---|---|
| C kernel, before | 119.1 s | +8 240 MB | 11 897 MB |
| C kernel, after | 35.0 s | +1 229 MB | 1 323 MB |
| Python port, after | 159.2 s | +1 817 MB | 2 476 MB |

The +1.2 GB retained after the compile is the Job: 381 MB of packed wire (10.2 M runs for 56.7 M
items) and the 1.48 M toolpath items it keeps.

### Ring sort (sort modes 6 / 7)

| | 1 000 parts | 2 000 | 4 000 | 8 000 |
|---|---|---|---|---|
| `build_toolpath(sort_mode=6)`, before | 0.54 s | 1.44 s | 4.34 s | 14.70 s |
| after | 0.14 s | 0.30 s | 0.66 s | 1.42 s |
| `ring_sort` alone (2 500 / 5 000 / 10 000 nodes), before -> after | 1.16 s -> 0.04 s | 4.4 s -> 0.13 s | 18 s -> 0.5 s | |

Same order (order fingerprint, the order goldens with the kernel on and off, hypothesis against
the reference).  It is still O(n^2): the reference's spiral scan is sequential (about 100
direction changes per pick at 2 500 nodes, each depending on the last), so an exact
reproduction cannot skip it; the C scan only makes each candidate cheap (NATIVE_KERNEL.md,
"Ring sort").

### Parallel compile (rslaser.nc.parallel)

`RSLASER_COMPILE_WORKERS` = `0` / `off`, `N`, or `auto` (default: `min(8, cpus - 1)` workers for
jobs of at least 600 cut chains, `RSLASER_COMPILE_MIN_CHAINS`); `compile_items(workers=)`,
`compile_job(workers=)`, `parallel.configure()`.  Crossover measured here: a warm pool wins
from about 250 chains (100 parts: 0.29 s serial, 0.10 s with 8 workers), a cold one, which
starts the workers, from about 600.  Workers are spawned (like the streamer process), kept for
the process lifetime, run at nice 10 / below-normal priority, never start inside a
multiprocessing child other than the JobService's plan process (§8), and auto mode stays serial when the main script has no `__main__`
guard.  A broken pool finishes the compile serially (with a warning).  Each worker ends itself
when its parent process is gone (a crash or a forced quit; `parallel._watch_parent`: the
multiprocessing parent sentinel, plus `os.getppid()` on Linux and macOS), so a crashed program
no longer leaves its pool behind.

## 8. Interactive responsiveness, Review 2 (responsiveness track)

Measured on the shared 64-core host at a load average of about 260 (3–5× slower than a quiet
desktop: compare ratios; the current figures of the rows that changed since are in
[Current figures](#current-figures-re-measured-2026-11-11)). "Before" is `d71c581` (the Wave A safety merge) measured in the same
session from an export of that commit, except where a row says "review" (the review 2 report's
figure). The document is the review's `make_doc(N)`: half 24 mm squares with a hole, half
24-point stars with two holes, line lead-ins, four layers, default machine (smoothing on).
Scripts: the review's `bench_stream_ui.py` (with a `--compile-only` mode added), `tools/bench_stream.py`,
and small selection / nudge drivers; median of n runs where n > 1.

### The plan compile in a separate process (P1-1)

`JobService` sends each compile to one persistent plan process (`services/planproc.py`,
multiprocessing *spawn*, `freeze_support`-safe). The request goes per part: a part's pickle is
cached while the planner snapshot keeps the same part copy, and the round-trip records go once
by token. The toolpath comes back first and is drawn while the compile runs. The packed wire
comes back through shared memory (`Job.to_shared` / `from_shared`), the bookkeeping lists in
chunks. Plans, keys, cache and the start gate are unchanged: `tests/test_plan_process.py`
compares wire, frames, markers, steps, carry (`float.hex`), laser length, estimate, manu items,
bounds and key with the in-thread compile on the demo, a `.chf` sample, a placed document, frame,
dry run and no smoothing, and checks that a plan finishing after a Stop is refused. The plan
process may own the per-chain pool (§7). If no process can run (no `__main__` guard,
`RSLASER_PLAN_PROCESS=0`, a dead child, a profile registered at run time), the compile runs in
the worker thread on a private copy, with the switch interval at 0.5 ms meanwhile.

GUI event-loop latency: a thread posts to the GUI thread every 20–50 ms (the path a Stop
takes, `QtDispatcher`) and records post → run.

### The document pipeline of a large drawing (perf review 2026-11)

Measured with the review's GUI drivers (`gui_open2.py`, `gui_large.py`, `gui_leak.py`, a
select-all nudge driver) on the review's `doc2700.chf` / `doc300.chf`, offscreen, this host:

| scenario | before | after |
|---|---|---|
| select-all nudge of 2,700 parts, quiesced, GUI thread (cyclic GC excluded) | 773–879 ms | 232–288 ms (first of a run 518 ms: the extent is measured once) |
| the same, cyclic GC included | 828–1,912 ms | 255–314 ms |
| its undo / redo | 433 / 435 ms | 189 / 187 ms |
| after opening 2,700 parts, the first event-loop pass (import review running) | 3.4–4.2 s | 1.0–1.05 s (plan ready +13.2–14.2 s before, +13.3 s after) |
| five one-part nudges 4 s apart, plan process CPU until settled | 58.0 s | 28.0 s (toolpath stage 2.3–2.5 s, the compile 5.2 s once) |
| ten / six nudges 0.5 / 1.5 s apart (faster than a toolpath stage) | 24.2 / 27.2 s | 24.7 / 29.4 s: no gain, one compile either way |
| RSS after four select-all nudges, 2,700 parts | 2,780 MB (6 cached plans) | 1,206 MB (1 cached plan) |
| RSS after ten open / close cycles of 300 parts (idle 150 MB) | 563 MB, rising | 245 MB, flat from the second cycle |

The select-all nudge keeps no part copies (`SegmentsEdit`), does not measure the selection
extent or the part list's boxes again.  The canvas moves its items instead of rebuilding them
(`DocumentService.changed.shift`: the contours' display paths translated, their points shifted
when first read, the markers moved along when every part moved, the toolpath overlay kept until
the new plan arrives; `tests/test_canvas_nudge.py` checks the geometry and the pixels against a
full rebuild): 34–42 ms instead of 95–145 ms plus the markers' rebuild (about 260–310 ms in
all at 2,700 parts without a toolpath).  What is left is the properties panel and the one
whole repaint.  An edit plans the toolpath only; the compile follows 2 s after
the last edit (or at Start).  The import review of a drawing with more than 300 contours runs in
a short-lived child process (`services/review_process.py`) and its messages are made in the GUI
process (same language and units).

| scenario | before | after | ratio |
|---|---|---|---|
| during a compile, 500 parts (before: 26 s compile in the worker thread) | p99 **12,175 ms**, max 12,425, median 45.6 | process: p99 **71.5 ms**, median 3.2 (0.85 s compile, n = 42) | 170× (p99) |
| during a compile, 4,000 parts, 8 s compile | – | process: p99 **205 ms**, max 364, median 2.9; thread fallback (0.5 ms switch interval): p99 1,837 ms, median 5.3 | |
| during a compile, 500 parts, serial child compile (`test_gui_event_loop_stays_responsive_during_a_heavy_compile`, timing group) | – | p99 **31–33 ms** (bound 50 ms), median 0.05 ms; drawing the toolpath (57–60 ms) is GUI work and is left out of the bound | |
| job streaming (process streamer), edits every 0.7 s + a nesting thread, **200 parts** | p99 **10,585 ms**, max 10,713, 96 % > 50 ms | p99 **46.2 ms**, max 52.2, median 6.6, 0.5 % > 50 ms | 229× |
| the same, **2,000 parts** (n = 2) | p99 **10,024 / 12,366 ms**, median 2.9 / 4.7 s (review: 12,396 / 29,870) | p99 **126 / 136 ms**, max 159, median 6.3 / 6.6, 12 % > 50 ms | 80–90× |
| the same, 2,000 parts, in-thread streamer | (review: p99 12,565 / 10,860 ms) | p99 131 ms, median 6.6 | |
| edit on the GUI thread during that job, 2,000 parts (median) | 7.5 / 10.5 s | 134 / 139 ms | 56–76× |
| toolpath on the canvas after open, 4,000 parts | – | 3.1 s (the compile then runs on for 5 s more) | |
| `canvas.set_toolpath`, 2,000 parts | 274 ms idle, **10.6 s** with a busy worker (review) | 117 ms (no worker in the GUI process) | 90× vs busy |

**The 50 ms Stop budget holds during a compile and during a job at 200 parts. It does not hold
at 2,000 parts while the operator edits during a job.** p99 there is 126–136 ms, because one edit
of a 2,000-part drawing still takes about 135 ms on the GUI thread (canvas, part list,
properties panel, the planner snapshot). It is no longer the compile or the GIL: the probe
thread's longest gap was 6–9 ms (before: 249–269 ms), and no full GC ran. A Stop pressed during
such an edit waits for the edit (≤ 0.2 s instead of 10–30 s). Before, that wait was a multiple
of the edit time because of the compile in the worker.

### Streamer robustness (P1-2)

`stream.quiet_gc` now also stops automatic generation-2 collections while a job streams (in the
in-thread streamer, the streaming child and its parent); the young generations keep theirs. The
parent bumps the child's heartbeat from a thread of its own while its relay loop is alive. The
GIL switch interval is 0.5 ms during a job (`rslaser._sched.responsive_gil`). The 0.3 s parent
timeout and every other bound are unchanged (docs/SAFETY.md §6).

| `tools/bench_stream.py --load 2 --seconds 15` | before | after |
|---|---|---|
| process streamer | **10 of 10 runs `parent_lost` 301 ms** (review: 3 of 3) | **0 of 20** faults, min fill 1089–1091 ms (10 before and 10 after merging main's self-halt fix) |
| in-thread streamer | 4 of 5 `unexpected_idle` (FIFO ran dry), the one ok run: min fill 66 ms (review: 84 / 232 ms, 1/3 dry) | 10 of 10 ok, min fill 980–1013 ms |
| parent heartbeat gap, 2 load threads (diagnostic) | up to 544 ms at a 5 ms switch interval | 58 ms at 0.5 ms (132 ms at 1 ms, 43 ms at 0.2 ms) |
| largest gen-2 GC pause during the 2,000-part job above | 222–232 ms | 0 (no gen-2 collection; largest collection 2 ms) |

The heartbeat thread alone was not enough: with the default 5 ms switch interval the faults
stayed at 10 of 10. The thread lost most GIL hand-overs to the two CPU-bound threads on a
4×-oversubscribed host.

### Scoped edits and copy-on-write snapshots (P1-3)

`ext_draw` passes the part scope to every edit, so the undo command copies only the touched
parts. `DocumentService.plan_snapshot` copies a part only when it changed: it checks identity,
edit scope and value equality, so a change that bypasses `edit()` is still caught. The inputs
hash and the plan-process request reuse per-part digests and encodings.

| 2,000 / 10,000 parts | before | after |
|---|---|---|
| planner snapshot after a one-part edit | 369 ms / 2,142 ms (full copy) | **27 ms / 113 ms** (first snapshot after open: 523 / 2,223 ms) |
| one-part nudge, synchronous on the GUI thread, real window | 5.2 s / 6.7 s (review, compile disabled) | **115–210 ms / ~670 ms** (plan process) |
| `inputs_hash`, unchanged parts | 123 ms / 1,210 ms | per-part digests: only changed parts are pickled |

### Linear selection (P1-8)

`PartListPanel` (`ui/part_list.py`) selects its rows in one `QItemSelectionModel.select` call. The canvas re-pens
only items whose style changed, and caches part boxes for the rubber band.

| real window, n = 3 | 2,000 before | 2,000 after | 10,000 before | 10,000 after |
|---|---|---|---|---|
| `select_parts(all)` | 2,336 ms | 148 ms | **222,035 ms** | **741 ms** |
| rubber band, all | 2,506 ms | 162 ms | **225,908 ms** | **850 ms** |
| small rubber band right after select-all | 1,014 ms | 70 ms | **77,236 ms** | **384 ms** |
| `part_list.sync_selection` | 9.1 ms | 0.2 ms | 47.7 ms | 0.9 ms |

`tests/test_partlist_cache.py::test_rubber_band_selection_at_10000_parts_is_linear` runs the
canvas and part list at 10,000 parts (bound 8 s per operation; before, it took minutes).

### Canvas

`CanvasView.rebuild` keeps the items of contours whose cached display path is unchanged. The
toolpath overlay is cached per toolpath, and arcs are drawn with `arcTo` instead of 0.5 mm
polylines. The overlay (the toolpath paths and each contour's start dot, label and arrow) is
built at most 12 ms per event-loop turn, and the rest follows in later turns
(`finish_overlay()` completes it at once). Each label also had its own `QFont("Sans")`; now one
font serves all labels. At 500 parts the GUI thread's share when a new toolpath arrives fell from
96 ms to about 35 ms. That share is what macOS CI's 3-vCPU runners spent too long on in the
latency test (12–15 of the ~90 samples were left outside the drawing window). At 2,000 parts the rebuild in a one-part nudge is 49 ms (143 ms before this track's
canvas changes).

### Import dialog

`ui/import_worker.py` lowers the switch interval to 0.5 ms while the progress dialog waits for the
worker thread. macOS CI showed 3 ticks of a 20 ms timer in 1 s. On this Linux host the test gave
35–36 ticks in 0.73 s before and 33–36 after, so Linux showed no starvation to fix. The macOS
effect still has to be seen in CI. `tests/test_import_worker_ui.py::test_gui_wait_lowers_the_switch_interval`
checks the setting.

## 9. Canvas painting, perf review 2026-11 (findings 3, 5, 14; issue #1)

Measured with the review's scripts (real `MainWindow`, offscreen raster, device pixel ratio 1,
viewport 611 × 529, `doc300` / `doc2700` = 2,700 parts, 6,750 contours, 98,466 toolpath items),
the old and the new code back to back on the same host. Median or best of 3 as the script
prints it.

| | before | after |
|---|---|---|
| one head-marker move, to painted, 300 / 2,700 parts | 32.9 / 268 ms | 0.5–1.2 / 0.5–1.1 ms (a move after a zoom or an edit: one whole paint, then the picture) |
| one track point, to painted, 300 / 2,700 parts | 31.7 / 269 ms | 0.5 / 0.5 ms |
| repaint with a 36,000-point cut track (one hour at the 100 ms poll), 300 parts | 138 ms (+106 for the track) | 1 ms (+0) |
| GUI thread during a dry run at 300 parts, canvas visible (`gui_run.py`) | 51 % of a core, 644 of 998 10 ms ticks | 23–27 %, 855–909 ticks (Run workspace, no canvas: 17–21 %) |
| rubber band, per mouse move, 300 / 2,700 parts | 7.9 / 30.7 ms | 2.0 / 1.9 ms |
| wheel zoom step, 2,700 parts | 160 / 200 ms | 159–162 / 192–194 ms (unchanged: a zoom is one whole paint) |
| `canvas.set_toolpath` (new toolpath), 2,700 parts | 136–147 ms in one go | 21–27 ms, then the overlay in 12–13 ms slices (≈ 85 ms in total), then the one repaint |
| live-resize step, Design / Process, 300 parts | 92 / 417 ms | 64 / 262 ms |
| live-resize step, Design / Process, 2,700 parts | 518 / 992 ms | 337 / 551 ms |

How (`rslaser/ui/canvas.py`, "live layer"):

* **Static picture.** The background, the drawing, the toolpath and every other item of the
  canvas scene are painted once into a pixmap, by a hidden `QGraphicsView` of the same scene
  set to the canvas's size, transform and scroll position, on a pixmap of the window's size
  with the view at its place (the paint engine starts a dashed line that leaves the view at
  the device's edge: only this geometry gives the screen's pixels). It is made just before the
  window paints (an event filter on the window's `UpdateRequest`), and only when live items
  changed since the last whole paint: a frame after a zoom, a pan, a resize or an edit is
  painted whole as before (making the picture costs 15–25 % more than a whole paint).
  The scene's `changed` signal, the view (transform, scroll position, size, device pixel
  ratio) and the background (grid, colours, units) make it stale.
* **Live items** (`CanvasView.overlay_scene()`): head marker, cut track, simulation trail,
  the drawing tools' preview, the craft tool's pick marker and the preview player's path. They
  are drawn over a copy of the picture on every paint, as the scene draws its items.
* **Cut track and simulation trail in chunks** (`_Trail`, 250 path elements, closed at a
  laser-off move; a continuous cut is closed at a vertex after 2,000): a closed chunk is drawn
  into a second copy of the picture once, so a tick strokes at most one open chunk whatever
  the length of the job.
* **Pixel equality** (`tests/test_canvas_layers.py`): what the window's backing store holds
  after a cached paint equals a whole paint with every item in the one scene (the old way), at
  four views (fitted, zoomed in, zoomed out and panned, with the grid) and after a resize, the
  canvas alone and inside a window at an odd offset, at device pixel ratio 1 and 2 (child
  process, `QT_SCALE_FACTOR=2`) and at the fractional ratios 1.25 and 1.5 (Windows at 125 /
  150 %, the viewport in a window beginning inside a device pixel): the picture is kept in the
  window's device pixels and drawn back 1:1 in device coordinates, never resampled. A track in
  chunks paints what one path painted. Exception: where the track crosses itself
  across a chunk seam the two strokes are blended one after the other instead of filled as
  one path (sub-pixel, at the crossing only).
* **Toolpath delivery** (issue #1): `set_toolpath` rebuilds only the overlay when the drawing
  is the one last built (no contour walked again: 65 ms at 2,700 parts); the seven toolpath
  paths are built in event-loop slices with the overlay's markers (75 ms in one go before),
  and the previous toolpath stays on screen until the new one is complete. The picture on
  screen is the one a full rebuild gives (`tests/test_canvas_perf.py`).
* **Resize**: the fit that follows the view size used `Document.bbox()` on every resize event
  (70 ms per event at 300 parts); the box is now kept until the next rebuild. The rest of a
  Process-page resize step is not the canvas: with a drawing open the page shows the layer's
  technology form (`TechForm` in a `ColumnsPanel`), whose responsive layout pass costs about
  200 ms per step whatever the drawing's size (`responsive.py` `_content_key` → `height_for`
  / `_hidden`, ~90,000 `_hidden` calls per step; looking its Qt attribute up once made
  `_hidden` 3× faster). That pass is what remains of finding 14.

Timing regressions: `tests/test_canvas_perf.py` (timing group): a head move costs less than
a fifth of a whole repaint at 2,000 parts; a track tick with 30,000 points costs about what it
does with 300; a new toolpath for 3,200 contours recomputes no contour path and no slice takes
more than the slice budget; ten resizes in fit mode compute the bounding box at most once.
