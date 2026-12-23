# `rslaser-canvas` Exploration, Benchmarks & Hybrid Architecture Report

Pure-Rust 2D CAD/CAM viewport exploration inside `crates/rslaser-canvas` (`egui 0.38.1`, `egui-wgpu 0.38.1` / `wgpu 30.0.2`, `tiny-skia 0.12.0`, `rstar 0.14.0`, `egui_kittest 0.38.1`). Zero C++ dependencies.

---

## 1. Implemented Architecture Overview

| Module | Purpose |
|---|---|
| [`src/camera.rs`](src/camera.rs) | Y-up mm `Camera2D` (`[-1e6, 1e6]` mm), `world_to_screen` / `screen_to_world` / `world_to_window_device`, cursor-anchored wheel zoom (`1.25x` / `0.8x`), pan, `fit_drawing` / `fit_table`, fractional-DPR `cache_device_rect()`, adaptive metric (`1-2-5 × 10^e mm`) & fractional/decimal imperial (`1/64"..12000"`) rulers. |
| [`src/colors.rs`](src/colors.rs) | Exact port of `contrast.py` & `theme.py`: WCAG 2.x luminance/contrast (`>=3:1` Light/Dark, `>=4.5:1` HighContrast), `adjust_for_background` / `adjust_palette`, CIE76 Lab ΔE, Machado (2009) deuteranopia/protanopia simulation, `separate_for_cvd`, 11-layer default palette + Okabe-Ito `COLORBLIND_LAYERS`, and all 29 canvas role tokens. |
| [`src/scene.rs`](src/scene.rs) | `CanvasSegment` (`Line` & true circular `Arc` with DXF bulge encoding + full-circle semicircle split), `CanvasContour`, `CanvasPart`, `ToolpathOverlay` (7 roles matching `TOOLPATH_STYLE`, zoom-invariant `PierceRing`/`StartDot`/`LeadGlyph`/`DirectionArrow`/cut-order index), `RasterLayer` (RLE mask capped at `16,000,000` px via integer stride `k`, smooth-vs-nearest LOD at `px_mm * scale < 1.0`), `ChunkedTrail` (`CHUNK=250`, `CHUNK_MAX=2000`), `PreviewOverlay`, `LiveOverlay`, `LOD_CONTOURS = 3000`, `LOD_TINY_PX = 3.0`. |
| [`src/spatial.rs`](src/spatial.rs) | `rstar::RTree` spatial index: `5px` screen-tolerance `pick()` (exact point-to-line & point-to-arc distance), `O(log N + K)` marquee Window (`contains`) vs Crossing (`intersects`), and `8px` object snap (`End`, `Mid`, `Center`, `Quadrant`, bypassed when `Shift` held). |
| [`src/tools.rs`](src/tools.rs) | All 13 CAD drawing tools (`Point`, `Line`, `Polyline` with `A`/`L` bulge toggle, `C` enclose & `Backspace`, `Rect`, `RoundRect`, `Circle`, `Circle3Pt`, `Arc3Pt`, `ScanArc`, `Ellipse`, `Polygon`, `Star`, `SplineCurve`), `PlaceTool`, `MeasureTool`, `Trim`/`Extend`/`Split`, all 7 craft pick tools (`start_point`, `lead_manual`, `bridge`, `mj_manual`, `cool_point`, `segment`, `home_ref`), `ManualSortState`, and `CanvasToolDriver`. |
| [`src/backends/immediate.rs`](src/backends/immediate.rs) | **Backend A (`ImmediatePainterBackend`)**: pure `egui::Painter` immediate-mode shapes (`PathShape`, `line_segment`, dashed polylines, markers, raster `TextureHandle` cache). |
| [`src/backends/wgpu_instanced.rs`](src/backends/wgpu_instanced.rs) | **Backend B (`WgpuInstancedBackend`)**: custom WGSL GPU-instanced CAD pipeline (48-byte `SegmentInstance`, analytical arc SDF evaluation, zoom-invariant `1.0 * dpr` hairlines, screen-space dash/dot/dash-dot, world-space flat-cap `2 * kerf_mm` band, GPU-side `LOD_TINY_PX` culling/degradation, `f64` origin subtraction for sub-µm accuracy across `[-1e6, 1e6]` mm, two-layer offscreen `wgpu::Texture` cache, plus `egui_wgpu::CallbackTrait`). |
| [`src/backends/tinyskia_cached.rs`](src/backends/tinyskia_cached.rs) | **Backend C (`TinySkiaCachedBackend`)**: pure-Rust SIMD `tiny-skia` two-layer cached software rasterizer (`static_pixmap` + incremental `_under` sealed-trail `Pixmap` + fast live composite). |
| [`src/widget.rs`](src/widget.rs) | `CadCanvasState` / `CadCanvasWidget`: embeds in `egui::Ui` with adaptive rulers, dotted grid, `CanvasHud` + auto-folding `CanvasLegend` (`LEGEND_AUTO_H=700`, `AREA_SHARE=0.12`), `SelectionBand` (left-to-right solid blue Window vs right-to-left dashed green Crossing), `PgDn`/`PgUp`/`Home`/`End` accessible part cycling & summary, and part+layer hover tooltip. |

---

## 2. Empirical Performance Benchmarks

Measured via `cargo test -p rslaser-canvas --release bench_three_backends_300_2700_30000 -- --exact --nocapture` (isolated single test thread, zero GPU contention):

- **Host GPU**: `NVIDIA GeForce RTX 5080 (Vulkan 1.4.312)`
- **WGPU Init**: `167.2 ms` (one-time per app) | **Pipeline Warmup**: `1.6 ms`
- **Viewport**: `1280 × 800` @ DPR `1.0`
- **Track load**: `36,000`-point chunked cut track (`CHUNK=250`, `CHUNK_MAX=2000`)

| Parts | Segments | Backend | Cold Full-Scene (ms) | Wheel-Zoom (ms) | Live Head + 36k Track (ms) |
|---:|---:|---|---:|---:|---:|
| 300 | 4,800 | A: `ImmediatePainter` | 7.93 | 2.37 | 8.23 |
| 300 | 4,800 | B: `WgpuInstanced` (GPU) | **0.79** | **0.11** | **0.15** |
| 300 | 4,800 | C: `TinySkiaCached` | 21.73 | 15.75 | 0.50 |
| 2,700 | 43,200 | A: `ImmediatePainter` | 50.38 | 22.64 | 58.02 |
| 2,700 | 43,200 | B: `WgpuInstanced` (GPU) | **2.91** | **0.15** | **0.09** |
| 2,700 | 43,200 | C: `TinySkiaCached` | 127.07 | 97.65 | 1.03 |
| 30,000 (fitted, LOD dots) | 480,000 | A: `ImmediatePainter` | 11.41 | 81.48\* | 28.41 |
| 30,000 (fitted, LOD dots) | 480,000 | B: `WgpuInstanced` (GPU) | **9.83** | **0.40** | **0.15** |
| 30,000 (fitted, LOD dots) | 480,000 | C: `TinySkiaCached` | 13.47 | 79.45\* | 0.70 |
| 30,000 (`zoom=1.0`, full geom) | 480,000 | A: `ImmediatePainter` | 18.69 | — | — |
| 30,000 (`zoom=1.0`, full geom) | 480,000 | B: `WgpuInstanced` (GPU) | **0.41** | — | — |
| 30,000 (`zoom=1.0`, full geom) | 480,000 | C: `TinySkiaCached` | 26.58 | — | — |

\* *Note on 30,000-part Cold vs Wheel-Zoom*: On the fitted `30,000`-part sheet (`scale ≈ 0.31 px/mm`), `8 mm × 0.31 = 2.48 px < 3.0 px` (`LOD_TINY_PX`), so all 30,000 contours collapse to single 1px dots on cold render (`11.4 ms` / `13.5 ms`). As wheel-zoom steps in (`1.25x`), contours cross the `3.0 px` threshold and expand into full geometry (`480,000` segments), jumping CPU backends to `~80 ms` (~12 FPS) while **`WgpuInstanced` stays at `0.40 ms` (~2,500 FPS — 204× faster)**. At `zoom=1.0 px/mm`, CPU viewport culling eliminates most offscreen parts, lowering A to `18.69 ms` and C to `26.58 ms`, while B remains at `0.41 ms` with zero CPU culling.

### Comparison vs Python/Qt Reference (`canvas.py` line 940)

| Workload | Python Qt Uncached | Rust `TinySkiaCached` Live | Rust `WgpuInstanced` Live |
|---|---:|---:|---:|
| 300 parts head/track tick | 32 ms | **0.50 ms** (64×) | **0.15 ms** (213×) |
| 2,700 parts head/track tick | 261 ms | **1.03 ms** (253×) | **0.09 ms** (2,900×) |

---

## 3. Correctness, Pixel Equality & Accessibility Results

All **9/9** tests in `tests/canvas_tests.rs` pass in `2.55s` (release):

- **Pixel-for-pixel equality (`diff == 0`) — `TinySkiaCached`**:
  - Tested across `fit`, `zoom_in`, `zoom_out_pan`, `grid`, and `resized` views.
  - Tested at DPR **`1.0`, `1.25`, `1.5`, and `2.0`**.
  - Tested both standalone (`offset = [0.0, 0.0]`) and inside a window at odd fractional-pixel offset (`offset = [7.0, 6.0]`).
  - Sealed chunked trail vs single unchunked path: **`diff == 0`**.
  - Head moves, track appends, and tool preview changes never trigger `static_rebuilds`.
- **Pixel-for-pixel equality (`diff == 0`) — `WgpuInstanced` (Vulkan RTX 5080)**:
  - GPU two-layer cached composite (`static_tex -> under_tex -> frame_tex`) matches GPU uncached full render with **`diff == 0`**.
  - Full-circle `CanvasSegment::Arc` splits into two semicircles with `|bulge| == 1.0`.
- **WCAG Contrast & Machado (2009) CVD ΔE (11 layers)**:
  - `Light` solved: min contrast **`3.01:1`** (req `>=3:1`), min CVD ΔE **`10.45`**
  - `Light` Okabe-Ito: min contrast **`3.07:1`**, min CVD ΔE **`16.16`**
  - `Dark` solved: min contrast **`4.79:1`** (req `>=3:1`), min CVD ΔE **`10.54`**
  - `Dark` Okabe-Ito: min contrast **`3.09:1`**, min CVD ΔE **`20.03`**
  - `HighContrast` solved: min contrast **`4.79:1`** (req `>=4.5:1`), min CVD ΔE **`10.54`**
  - `HighContrast` Okabe-Ito: min contrast **`4.60:1`**, min CVD ΔE **`18.09`**
  - All 13 semantic canvas/toolpath roles pass `>=3:1` in every theme.
- **Headless `egui_kittest::Harness`**:
  - Verified `CadCanvasWidget` auto-folding legend threshold (`480px` folded, `800px` open), `PgDn`/`PgUp`/`Home`/`End` accessible cycling + summary text, cursor-anchored wheel zoom, left-to-right blue solid **Window** drag selection, right-to-left green dashed **Crossing** drag selection, and rulers.

---

## 4. Final Hybrid Recommendation for `rslaser-ui`

1. **Primary backend (`eframe` with `wgpu`) → Backend B (`WgpuInstancedBackend`)**:
   - Sub-millisecond wheel-zoom (`0.11–0.41 ms`) and live head + 36k track updates (`0.09–0.15 ms`) even at **30,000 parts / 480,000 segments** (~23 MB VRAM).
   - Eliminates tessellation stalls completely and evaluates circular arcs analytically at arbitrary zoom.
   - Use `egui::Painter` overlay directly on top for crisp screen-space rulers, cut-order text labels (reusing `egui`'s font atlas), `CanvasHud`, `CanvasLegend`, hover tooltips, and `SelectionBand`.
2. **Automatic fallback (GPU-less factory PCs / VMs / `glow` / headless CI) → Backend C (`TinySkiaCachedBackend`)**:
   - Achieves **`0.50–1.03 ms`** live head + 36k-track ticks with **zero GPU driver requirements** and **proven bit-exact (`diff == 0`)** caching across DPR `1.0`, `1.25`, `1.5`, and `2.0`.
   - Far superior to `ImmediatePainterBackend` for continuous live job streaming (up to **56× faster** at 2,700 parts).
3. **Lightweight small-scene / overlay option → Backend A (`ImmediatePainterBackend`)**:
   - Zero extra texture memory; ideal for tiny preview thumbnails, modal dialogs, or drawing rulers/HUD/legend/selection bands over Backends B and C.

### Follow-Up Items When Wiring Into `rslaser-ui`
- Add textured quad rendering in `WgpuInstancedBackend` for `RasterLayer` engraving bitmaps (currently rendered by Backends A and C).
- Wire `live_instances` (open trail chunk, head crosshair, tool preview, snap markers) + offscreen `static_tex` caching into `WgpuCanvasCallback` when `eframe` runs with its `wgpu` backend enabled.
- Draw cut-order numeric labels via `egui`'s font atlas on top of `WgpuCanvasCallback` (zero extra glyph-atlas shader complexity).
