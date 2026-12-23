//! Exhaustive tests and empirical benchmarks for `rslaser-canvas`.

use rslaser_canvas::backends::CanvasBackend;
use rslaser_canvas::backends::immediate::ImmediatePainterBackend;
use rslaser_canvas::backends::tinyskia_cached::TinySkiaCachedBackend;
use rslaser_canvas::backends::wgpu_instanced::{WgpuInstancedBackend, segment_to_gpu_bulges};
use rslaser_canvas::camera::{
    Camera2D, LengthUnit, compute_ruler_ticks, format_ruler_value, ruler_step,
};
use rslaser_canvas::colors::{
    CanvasPalette, ResolvedTheme, Rgba, ThemeMode, contrast_ratio, cvd_delta_e,
    okabe_ito_layer_colors, solved_layer_colors,
};
use rslaser_canvas::scene::{
    CanvasContour, CanvasPart, CanvasScene, CanvasSegment, ChunkedTrail, LOD_CONTOURS,
    PreviewOverlay, RASTER_MAX_PIXELS, RasterLayer, RasterRun,
};
use rslaser_canvas::spatial::{DEFAULT_PICK_TOL_PX, DEFAULT_SNAP_TOL_PX, SnapKind, SpatialIndex};
use rslaser_canvas::tools::{
    CanvasTool, CanvasToolDriver, CraftPickKind, DrawToolKind, EditPickKind, ManualSortState,
    ToolButton, ToolKey, ToolMods, ToolOutput,
};
use rslaser_canvas::widget::{CadCanvasState, CadCanvasWidget, PartCycleStep};
use std::f64::consts::{PI, TAU};
use std::time::Instant;

fn make_rich_scene(n: usize, theme_mode: ThemeMode) -> CanvasScene {
    let pal = CanvasPalette::for_theme(theme_mode);
    let mut scene = CanvasScene::synthetic_grid(n, 14, &pal);
    scene.build_demo_toolpath();
    scene.live.cut_track = ChunkedTrail::with_limits(pal.track, 2.5, 40, 160);
    for part in scene.parts.iter().take(n / 2) {
        if let Some(contour) = part.contours.first() {
            let pts = contour.flatten(0.1);
            if let Some(&first) = pts.first() {
                scene.live.cut_track.add(first[0], first[1], false);
                for &p in &pts[1..] {
                    scene.live.cut_track.add(p[0], p[1], true);
                }
            }
        }
    }
    scene.live.head_mm = Some([47.0, 31.0]);
    let mut sim = ChunkedTrail::with_limits(pal.sim, 2.0, 40, 160);
    for k in 0..90 {
        let x = 30.0 + 2.0 * (k as f64);
        let y = 20.0 + 9.0 * ((k as f64) / 3.0).sin();
        sim.add(x, y, k % 17 != 0);
    }
    scene.live.sim_trails.push(sim);
    scene.live.tool_preview_polylines = vec![vec![[5.0, 5.0], [60.0, 30.0], [90.0, 5.0]]];
    scene.live.snap_markers = vec![[60.0, 30.0]];
    scene.live.preview_overlay = Some(PreviewOverlay {
        time_s: 1.5,
        total_s: 10.0,
        head_mm: [22.0, 18.0],
        laser_on: true,
        cut_segments: vec![[[10.0, 10.0], [22.0, 18.0]]],
        rapid_segments: vec![[[0.0, 0.0], [10.0, 10.0]]],
        pierces: vec![[10.0, 10.0]],
    });
    scene
}

// --------------------------------------------------------------------------- 1. Pixel Equality (test_canvas_layers.py port)

fn compare_tinyskia_views(dpr: f64, offset: [f64; 2]) {
    let theme = ResolvedTheme::new(ThemeMode::Dark, false);
    let mut scene = make_rich_scene(48, ThemeMode::Dark);
    let mut backend = TinySkiaCachedBackend::new();
    let mut cam = Camera2D::new(640.0, 480.0, dpr);
    cam.viewport_offset_logical = offset;

    let views: Vec<(&str, Box<dyn FnOnce(&mut Camera2D, &mut CanvasScene)>)> = vec![
        (
            "fit",
            Box::new(|c, s| {
                c.fit_drawing(s.drawing_bbox(), 20.0);
            }),
        ),
        (
            "zoom_in",
            Box::new(|c, s| {
                c.fit_drawing(s.drawing_bbox(), 20.0);
                c.zoom_center(2.7);
                c.center_on([40.0, 35.0]);
            }),
        ),
        (
            "zoom_out_pan",
            Box::new(|c, s| {
                c.fit_drawing(s.drawing_bbox(), 20.0);
                c.zoom_center(0.45);
                c.center_on([50.0, 40.0]);
                c.pan_screen_delta([-37.0, 23.0]);
            }),
        ),
        (
            "grid",
            Box::new(|c, s| {
                s.options.show_grid = true;
                s.mark_static_dirty();
                c.fit_drawing(s.drawing_bbox(), 20.0);
                c.zoom_center(1.3);
                c.center_on([45.0, 40.0]);
            }),
        ),
        (
            "resized",
            Box::new(|c, s| {
                s.options.show_grid = false;
                s.mark_static_dirty();
                c.viewport_logical = [603.0, 459.0];
                c.fit_drawing(s.drawing_bbox(), 20.0);
            }),
        ),
    ];

    for (name, setup) in views {
        setup(&mut cam, &mut scene);
        let cached_prime = backend.render_cached(&cam, &scene, &theme).unwrap();
        // Move live head away and back: guarantees second frame hits static + _under cache!
        scene.live.head_mm = Some([48.0, 31.0]);
        let _ = backend.render_cached(&cam, &scene, &theme).unwrap();
        scene.live.head_mm = Some([47.0, 31.0]);
        let before = backend.stats();
        let cached = backend.render_cached(&cam, &scene, &theme).unwrap();
        let after = backend.stats();
        assert_eq!(
            after.cached_composites,
            before.cached_composites + 1,
            "view {name} dpr={dpr} off={offset:?} did not hit cache"
        );
        assert_eq!(after.static_rebuilds, before.static_rebuilds);

        let reference = backend.render_uncached(&cam, &scene, &theme).unwrap();
        let diff_prime = cached_prime.diff_pixels(&reference);
        let diff = cached.diff_pixels(&reference);
        assert_eq!(
            diff_prime, 0,
            "view {name} dpr={dpr} off={offset:?}: prime cached vs uncached diff={diff_prime}"
        );
        assert_eq!(
            diff, 0,
            "view {name} dpr={dpr} off={offset:?}: cached composite vs uncached diff={diff}"
        );
    }
}

#[test]
fn tinyskia_cached_pixel_identical_all_dprs_and_offsets() {
    for dpr in [1.0, 1.25, 1.5, 2.0] {
        compare_tinyskia_views(dpr, [0.0, 0.0]);
        compare_tinyskia_views(dpr, [7.0, 6.0]);
    }
}

#[test]
fn tinyskia_head_move_uses_cache_and_trail_chunks_match_single_path() {
    let theme = ResolvedTheme::new(ThemeMode::Dark, false);
    let mut scene = make_rich_scene(8, ThemeMode::Dark);
    scene.live.sim_trails.clear();
    scene.live.preview_overlay = None;
    scene.live.tool_preview_polylines.clear();
    scene.live.snap_markers.clear();
    scene.live.cut_track = ChunkedTrail::with_limits(theme.palette.track, 2.5, 25, 1_000_000);

    let mut pts = Vec::new();
    for k in 0..400 {
        let a = (k as f64) * 0.21;
        let r = 3.0 + 0.35 * a;
        let p = [60.0 + r * a.cos(), 40.0 + r * a.sin()];
        let draw = k % 30 != 0;
        pts.push((p, draw));
        scene.live.cut_track.add(p[0], p[1], draw);
    }
    assert!(scene.live.cut_track.chunks.len() > 5);

    let mut cam = Camera2D::new(640.0, 480.0, 1.0);
    cam.fit_drawing(scene.drawing_bbox(), 16.0);
    let mut backend = TinySkiaCachedBackend::new();
    let chunked_img = backend.render_cached(&cam, &scene, &theme).unwrap();
    let static_after = backend.stats().static_rebuilds;

    // 5 live head moves + track points must never rebuild static layer!
    for k in 0..5 {
        scene.live.head_mm = Some([10.0 + k as f64, 12.0]);
        scene.live.cut_track.add(10.0 + k as f64, 12.0, true);
        let _ = backend.render_cached(&cam, &scene, &theme).unwrap();
    }
    assert_eq!(backend.stats().static_rebuilds, static_after);

    // Compare chunked track against a single unchunked track.
    let mut scene_chunked = make_rich_scene(8, ThemeMode::Dark);
    scene_chunked.live.sim_trails.clear();
    scene_chunked.live.preview_overlay = None;
    scene_chunked.live.tool_preview_polylines.clear();
    scene_chunked.live.snap_markers.clear();
    scene_chunked.live.cut_track =
        ChunkedTrail::with_limits(theme.palette.track, 2.5, 25, 1_000_000);
    for &(p, draw) in &pts {
        scene_chunked.live.cut_track.add(p[0], p[1], draw);
    }

    let mut scene_single = scene_chunked.clone();
    scene_single.live.cut_track =
        ChunkedTrail::with_limits(theme.palette.track, 2.5, 1_000_000, 1_000_000);
    for &(p, draw) in &pts {
        scene_single.live.cut_track.add(p[0], p[1], draw);
    }
    assert_eq!(scene_single.live.cut_track.chunks.len(), 1);
    let img_c = backend.render_cached(&cam, &scene_chunked, &theme).unwrap();
    let img_s = backend
        .render_uncached(&cam, &scene_single, &theme)
        .unwrap();
    assert_eq!(chunked_img.width, img_c.width);
    assert_eq!(
        img_c.diff_pixels(&img_s),
        0,
        "chunked trail differed from single path"
    );
}

// --------------------------------------------------------------------------- 2. WGPU GPU Verification

#[test]
fn wgpu_instanced_renders_and_matches_cache() {
    let Ok(mut gpu) = WgpuInstancedBackend::new_headless() else {
        eprintln!("Skipping Wgpu test: no GPU adapter available");
        return;
    };
    eprintln!("WGPU adapter: {} ({})", gpu.adapter_name, gpu.backend_name);

    let theme = ResolvedTheme::new(ThemeMode::Dark, false);
    let mut scene = make_rich_scene(48, ThemeMode::Dark);
    let mut cam = Camera2D::new(640.0, 480.0, 1.5);
    cam.fit_drawing(scene.drawing_bbox(), 20.0);

    let cached1 = gpu.render_frame(&cam, &scene, &theme).unwrap();
    scene.live.head_mm = Some([52.0, 34.0]);
    let cached2 = gpu.render_frame(&cam, &scene, &theme).unwrap();
    let uncached2 = gpu.render_uncached(&cam, &scene, &theme).unwrap();

    // Ensure non-empty drawing rendered on GPU.
    let non_bg = cached1
        .pixels
        .chunks_exact(4)
        .filter(|px| px[0] != 0 || px[1] != 0 || px[2] != 0)
        .count();
    assert!(non_bg > 500, "expected >500 lit GPU pixels, got {non_bg}");
    assert_eq!(
        cached2.diff_pixels(&uncached2),
        0,
        "GPU cached composite must match GPU uncached render pixel-for-pixel"
    );

    // Verify full circle splits into 2 semicircles for bulge encoding.
    let circle = CanvasSegment::arc([10.0, 0.0], [10.0, 0.0], [0.0, 0.0], true);
    let bulges = segment_to_gpu_bulges(circle);
    assert_eq!(bulges.len(), 2);
    assert!((bulges[0].2.abs() - 1.0).abs() < 1e-6);
}

// --------------------------------------------------------------------------- 3. CVD & WCAG Contrast

#[test]
fn wcag_contrast_and_cvd_delta_e_across_all_themes() {
    for mode in [ThemeMode::Light, ThemeMode::Dark, ThemeMode::HighContrast] {
        let pal = CanvasPalette::for_theme(mode);
        let min_ratio = mode.min_layer_contrast();
        let solved = solved_layer_colors(mode, None);
        assert_eq!(solved.len(), 11);

        let mut min_cr = f64::INFINITY;
        for (i, &c) in solved.iter().enumerate() {
            let cr = contrast_ratio(c, pal.background);
            min_cr = min_cr.min(cr);
            assert!(
                cr >= min_ratio,
                "{mode:?} solved layer {i} ({}) contrast {cr:.2} < {min_ratio}",
                c.to_hex()
            );
        }
        let mut min_cvd = f64::INFINITY;
        for i in 0..solved.len() {
            for j in (i + 1)..solved.len() {
                min_cvd = min_cvd.min(cvd_delta_e(solved[i], solved[j]));
            }
        }
        eprintln!(
            "{mode:?} solved: min contrast = {min_cr:.2}:1 (req >= {min_ratio}:1), min CVD dE = {min_cvd:.2}"
        );
        // Check Okabe-Ito palette too.
        let oi = okabe_ito_layer_colors(mode);
        let mut oi_min_cr = f64::INFINITY;
        let mut oi_min_cvd = f64::INFINITY;
        for (i, &c) in oi.iter().enumerate() {
            let cr = contrast_ratio(c, pal.background);
            oi_min_cr = oi_min_cr.min(cr);
            assert!(
                cr >= min_ratio,
                "{mode:?} Okabe-Ito layer {i} ({}) contrast {cr:.2} < {min_ratio}",
                c.to_hex()
            );
        }
        for i in 0..oi.len() {
            for j in (i + 1)..oi.len() {
                oi_min_cvd = oi_min_cvd.min(cvd_delta_e(oi[i], oi[j]));
            }
        }
        eprintln!(
            "{mode:?} Okabe-Ito: min contrast = {oi_min_cr:.2}:1, min CVD dE = {oi_min_cvd:.2}"
        );
        assert!(
            oi_min_cvd >= 10.0,
            "{mode:?} Okabe-Ito CVD dE {oi_min_cvd:.2} < 10"
        );

        // Verify key UI & toolpath roles meet >= 3:1 contrast against canvas background.
        for (name, c) in [
            ("cut", pal.cut),
            ("rapid", pal.rapid),
            ("lead_in", pal.lead_in),
            ("lead_out", pal.lead_out),
            ("kerf", pal.kerf),
            ("gap", pal.gap),
            ("pierce", pal.pierce),
            ("head", pal.head),
            ("ruler", pal.ruler),
            ("selected", pal.selected),
            ("unclosed", pal.unclosed),
            ("start", pal.start),
            ("index", pal.index),
        ] {
            let cr = contrast_ratio(c, pal.background);
            assert!(
                cr >= 3.0,
                "{mode:?} role {name} ({}) contrast {cr:.2} < 3.0",
                c.to_hex()
            );
        }
        let _ = Rgba::rgb(0, 0, 0);
    }
}

// --------------------------------------------------------------------------- 4. Camera, Rulers, Raster & LOD

#[test]
fn camera_roundtrip_zoom_anchor_and_rulers() {
    let mut cam = Camera2D::new(800.0, 600.0, 1.5);
    cam.center_mm = [250_000.0, -400_000.0];
    cam.scale = 2.5;
    let wp = [250_042.5, -399_980.25];
    let sp = cam.world_to_screen(wp);
    let back = cam.screen_to_world(sp);
    assert!((back[0] - wp[0]).abs() < 1e-6 && (back[1] - wp[1]).abs() < 1e-6);

    // Cursor-anchored wheel zoom keeps world point under cursor stationary.
    let cursor = [175.0, 220.0];
    let before = cam.screen_to_world(cursor);
    cam.wheel_zoom(cursor, 120.0);
    let after = cam.screen_to_world(cursor);
    assert!((before[0] - after[0]).abs() < 1e-6 && (before[1] - after[1]).abs() < 1e-6);

    // Adaptive metric 1-2-5 steps and imperial fractional/decimal steps.
    let (m_maj, _m_min) = ruler_step(1.0, LengthUnit::Millimeter, 56.0);
    assert!((m_maj - 100.0).abs() < 1e-9);
    let (i_maj, _) = ruler_step(10.0, LengthUnit::Inch, 56.0);
    assert!((i_maj - 25.4 * 0.25).abs() < 1e-6);
    assert_eq!(
        format_ruler_value(25.4 * 0.375, i_maj, LengthUnit::Inch),
        "3/8"
    );
    let ticks = compute_ruler_ticks(&cam, LengthUnit::Millimeter, 56.0);
    assert!(!ticks.x_ticks.is_empty() && !ticks.y_ticks.is_empty());

    // RasterLayer capped at 16M pixels via integer stride k.
    let huge = RasterLayer::from_runs(
        &[
            RasterRun {
                y: 0.0,
                x0: 0.0,
                x1: 100.0,
            },
            RasterRun {
                y: 5000.0,
                x0: 0.0,
                x1: 50.0,
            },
        ],
        [0.0, 0.0, 5000.0, 5000.0],
        1.0, // 5001 x 5001 = 25M > 16M -> stride_k >= 2!
    );
    assert!(huge.stride_k >= 2);
    assert!(huge.width * huge.height <= RASTER_MAX_PIXELS);
    assert!(huge.should_smooth(0.1));
    assert!(!huge.should_smooth(10.0));

    // LOD_CONTOURS = 3000 activation check.
    let pal = CanvasPalette::for_theme(ThemeMode::Dark);
    let s_small = CanvasScene::synthetic_grid(LOD_CONTOURS, 4, &pal);
    let s_large = CanvasScene::synthetic_grid(LOD_CONTOURS + 1, 4, &pal);
    assert!(!s_small.is_lod_active());
    assert!(s_large.is_lod_active());
}

// --------------------------------------------------------------------------- 5. SpatialIndex & All Tools

#[test]
fn spatial_pick_marquee_snap_and_shift_bypass() {
    let pal = CanvasPalette::for_theme(ThemeMode::Dark);
    let mut scene = CanvasScene::new(&pal);
    let rect_c = CanvasContour::new(
        vec![
            CanvasSegment::line([0.0, 0.0], [20.0, 0.0]),
            CanvasSegment::line([20.0, 0.0], [20.0, 10.0]),
            CanvasSegment::line([20.0, 10.0], [0.0, 10.0]),
            CanvasSegment::line([0.0, 10.0], [0.0, 0.0]),
        ],
        true,
    );
    let circle_c = CanvasContour::new(
        vec![CanvasSegment::arc(
            [60.0, 5.0],
            [60.0, 5.0],
            [50.0, 5.0],
            true,
        )],
        true,
    );
    scene
        .parts
        .push(CanvasPart::new(1, "Rect", 1, vec![rect_c]));
    scene
        .parts
        .push(CanvasPart::new(2, "Circle", 2, vec![circle_c]));
    scene.mark_static_dirty();

    let mut idx = SpatialIndex::new();
    idx.ensure_built(&scene);

    // Line pick within 5px at 1mm/px.
    let hit = idx
        .pick(&scene.parts, [10.0, 3.0], 1.0, DEFAULT_PICK_TOL_PX)
        .unwrap();
    assert_eq!(hit.part_index, 0);
    // Arc pick exact distance (circle centered (50,5) r=10 -> point (50,18) is 3mm from arc).
    let ahit = idx
        .pick(&scene.parts, [50.0, 18.0], 1.0, DEFAULT_PICK_TOL_PX)
        .unwrap();
    assert_eq!(ahit.part_index, 1);
    assert!((ahit.distance_mm - 3.0).abs() < 1e-6);

    // Window (crossing=false) vs Crossing (crossing=true)
    let box_partial = [-5.0, -5.0, 15.0, 15.0];
    assert!(
        idx.marquee_select(&scene.parts, box_partial, false)
            .is_empty()
    );
    assert_eq!(idx.marquee_select(&scene.parts, box_partial, true), vec![0]);
    let box_full = [-5.0, -5.0, 25.0, 15.0];
    assert_eq!(idx.marquee_select(&scene.parts, box_full, false), vec![0]);

    // Snap End, Mid, Center, Quadrant + Shift bypass.
    assert_eq!(
        idx.snap(
            &scene.parts,
            [0.5, 0.5],
            1.0,
            DEFAULT_SNAP_TOL_PX,
            false,
            &[]
        )
        .unwrap()
        .kind,
        SnapKind::End
    );
    assert_eq!(
        idx.snap(
            &scene.parts,
            [10.2, 0.3],
            1.0,
            DEFAULT_SNAP_TOL_PX,
            false,
            &[]
        )
        .unwrap()
        .kind,
        SnapKind::Mid
    );
    assert_eq!(
        idx.snap(
            &scene.parts,
            [50.3, 5.2],
            1.0,
            DEFAULT_SNAP_TOL_PX,
            false,
            &[]
        )
        .unwrap()
        .kind,
        SnapKind::Center
    );
    assert_eq!(
        idx.snap(
            &scene.parts,
            [60.2, 5.1],
            1.0,
            DEFAULT_SNAP_TOL_PX,
            false,
            &[]
        )
        .unwrap()
        .kind,
        SnapKind::Quadrant
    );
    assert!(
        idx.snap(
            &scene.parts,
            [0.5, 0.5],
            1.0,
            DEFAULT_SNAP_TOL_PX,
            true,
            &[]
        )
        .is_none()
    );
}

#[test]
fn all_13_draw_tools_place_measure_edit_craft_and_manual_sort() {
    // Smoke-test all 13 draw tools producing non-empty contours.
    for kind in DrawToolKind::ALL {
        let mut tool = CanvasTool::draw(kind);
        match kind {
            DrawToolKind::Point => {
                let out = tool.click([1.0, 2.0], None).unwrap();
                assert!(matches!(out, ToolOutput::Contours(cs) if cs.len() == 1));
            }
            DrawToolKind::Line
            | DrawToolKind::Rect
            | DrawToolKind::Circle
            | DrawToolKind::Polygon => {
                assert!(tool.click([0.0, 0.0], None).is_none());
                let out = tool.click([20.0, 10.0], None).unwrap();
                assert!(matches!(out, ToolOutput::Contours(cs) if !cs[0].segments.is_empty()));
            }
            DrawToolKind::RoundRect => {
                tool.click([0.0, 0.0], None);
                tool.click([40.0, 20.0], None);
                let out = tool.click([35.0, 20.0], None).unwrap();
                assert!(matches!(out, ToolOutput::Contours(cs) if cs[0].segments.len() == 8));
            }
            DrawToolKind::Circle3Pt | DrawToolKind::Arc3Pt => {
                tool.click([0.0, 0.0], None);
                tool.click([10.0, 10.0], None);
                let out = tool.click([20.0, 0.0], None).unwrap();
                assert!(matches!(out, ToolOutput::Contours(cs) if cs[0].segments.len() == 1));
            }
            DrawToolKind::ScanArc => {
                tool.click([0.0, 0.0], None);
                tool.click([10.0, 0.0], None);
                let out = tool.click([0.0, 10.0], None).unwrap();
                assert!(matches!(out, ToolOutput::Contours(cs) if cs[0].segments.len() == 1));
            }
            DrawToolKind::Ellipse | DrawToolKind::Star => {
                tool.click([0.0, 0.0], None);
                tool.click([20.0, 0.0], None);
                let out = tool.click([0.0, 8.0], None).unwrap();
                assert!(matches!(out, ToolOutput::Contours(cs) if !cs[0].segments.is_empty()));
            }
            DrawToolKind::Polyline => {
                tool.click([0.0, 0.0], None);
                tool.click([10.0, 0.0], None);
                assert!(tool.key(ToolKey::Char('a')).0);
                tool.click([20.0, 10.0], None);
                assert!(tool.key(ToolKey::Char('l')).0);
                tool.click([99.0, 99.0], None);
                assert!(tool.key(ToolKey::Backspace).0);
                let (used, out) = tool.key(ToolKey::Char('c'));
                assert!(used);
                let Some(ToolOutput::Contours(cs)) = out else {
                    panic!("expected closed polyline");
                };
                assert!(cs[0].closed);
                assert!(
                    cs[0]
                        .segments
                        .iter()
                        .any(|s| matches!(s, CanvasSegment::Arc { .. }))
                );
            }
            DrawToolKind::SplineCurve => {
                tool.click([0.0, 0.0], None);
                tool.click([10.0, 15.0], None);
                tool.click([25.0, 5.0], None);
                let (used, out) = tool.key(ToolKey::Return);
                assert!(used);
                assert!(
                    matches!(out, Some(ToolOutput::Contours(cs)) if cs[0].segments.len() >= 12)
                );
            }
        }
    }

    // PlaceTool & MeasureTool
    let tpl = vec![CanvasContour::new(
        vec![CanvasSegment::line([0.0, 0.0], [5.0, 0.0])],
        false,
    )];
    let mut place = CanvasTool::place("text", tpl);
    let Some(ToolOutput::Contours(placed)) = place.click([10.0, 20.0], None) else {
        panic!("place failed");
    };
    assert_eq!(placed[0].start_point().unwrap(), [10.0, 20.0]);

    let mut measure = CanvasTool::measure();
    assert!(measure.click([0.0, 0.0], None).is_none());
    let Some(ToolOutput::Measure(m)) = measure.click([3.0, 4.0], None) else {
        panic!("measure failed");
    };
    assert!((m.length - 5.0).abs() < 1e-9);

    // Trim/Extend/Split & all 7 CraftPickKind tools
    for ek in [
        EditPickKind::Trim,
        EditPickKind::Extend,
        EditPickKind::Split,
    ] {
        let mut t = CanvasTool::edit_pick(ek);
        assert!(
            matches!(t.click([1.0, 2.0], None), Some(ToolOutput::EditPick { kind, .. }) if kind == ek)
        );
    }
    for ck in CraftPickKind::ALL {
        let mut t = CanvasTool::craft_pick(ck);
        assert!(
            matches!(t.click([1.0, 2.0], None), Some(ToolOutput::CraftPick { kind, .. }) if kind == ck)
        );
    }

    // ManualSortState
    let mut ms = ManualSortState::default();
    assert_eq!(ms.pick(2, 0), 1);
    assert_eq!(ms.pick(0, 1), 2);
    assert_eq!(ms.pick(2, 0), 1);
    assert_eq!(ms.number_of(0, 1), Some(2));
    assert_eq!(ms.undo(), Some((0, 1)));
    assert_eq!(ms.number_of(0, 1), None);

    // CanvasToolDriver integration
    let pal = CanvasPalette::for_theme(ThemeMode::Dark);
    let scene = CanvasScene::synthetic_grid(4, 4, &pal);
    let mut idx = SpatialIndex::new();
    idx.ensure_built(&scene);
    let mut drv = CanvasToolDriver::new();
    drv.install(CanvasTool::draw(DrawToolKind::Line));
    drv.handle_move(&scene, &idx, [1.0, 1.0], 1.0, ToolMods::default());
    drv.handle_press(
        &scene,
        &idx,
        [0.0, 0.0],
        1.0,
        ToolButton::Left,
        ToolMods::default(),
    );
    let out = drv.handle_press(
        &scene,
        &idx,
        [10.0, 0.0],
        1.0,
        ToolButton::Left,
        ToolMods::default(),
    );
    assert!(matches!(out, Some(ToolOutput::Contours(_))));
}

// --------------------------------------------------------------------------- 6. Headless egui_kittest::Harness

#[test]
fn egui_kittest_canvas_widget_selection_zoom_pan_and_a11y() {
    use egui::{Event, Key, Modifiers, PointerButton, pos2, vec2};
    use egui_kittest::Harness;

    let pal = CanvasPalette::for_theme(ThemeMode::Dark);
    let mut scene = CanvasScene::new(&pal);
    // Two non-overlapping squares: Part 0 at [10..30, 10..30], Part 1 at [50..70, 10..30]
    let mk_sq = |id: u64, x0: f64, name: &str| {
        CanvasPart::new(
            id,
            name,
            1,
            vec![CanvasContour::new(
                vec![
                    CanvasSegment::line([x0, 10.0], [x0 + 20.0, 10.0]),
                    CanvasSegment::line([x0 + 20.0, 10.0], [x0 + 20.0, 30.0]),
                    CanvasSegment::line([x0 + 20.0, 30.0], [x0, 30.0]),
                    CanvasSegment::line([x0, 30.0], [x0, 10.0]),
                ],
                true,
            )],
        )
    };
    scene.parts.push(mk_sq(0, 10.0, "LeftPlate"));
    scene.parts.push(mk_sq(1, 50.0, "RightPlate"));
    scene.options.show_rulers = true;
    scene.options.show_grid = true;
    scene.mark_static_dirty();

    let mut state = CadCanvasState::new(ThemeMode::Dark);
    state.set_scene(scene);
    state.camera.viewport_logical = [640.0, 480.0];
    state.fit_drawing(24.0);

    // Standalone `-p rslaser-canvas` lacks `egui/default_fonts` unification; install a system TTF font before frame 1.
    let mut harness = Harness::builder()
        .with_size(vec2(640.0, 480.0))
        .with_context_setup(|ctx| {
            let mut fonts = egui::FontDefinitions::default();
            if fonts.font_data.is_empty() {
                let candidates = [
                    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                    "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
                    "/System/Library/Fonts/Supplemental/Arial.ttf",
                    "C:\\Windows\\Fonts\\arial.ttf",
                ];
                if let Some(bytes) = candidates.iter().find_map(|p| std::fs::read(p).ok()) {
                    fonts.font_data.insert(
                        "test_sans".to_string(),
                        std::sync::Arc::new(egui::FontData::from_owned(bytes)),
                    );
                    fonts
                        .families
                        .entry(egui::FontFamily::Proportional)
                        .or_default()
                        .insert(0, "test_sans".to_string());
                    fonts
                        .families
                        .entry(egui::FontFamily::Monospace)
                        .or_default()
                        .insert(0, "test_sans".to_string());
                    ctx.set_fonts(fonts);
                }
            }
        })
        .build_ui_state(
            |ui, st: &mut CadCanvasState| {
                ui.add(CadCanvasWidget::new(st));
            },
            state,
        );
    harness.run();
    assert!(!harness.state().legend_wanted(480.0));
    assert!(harness.state().legend_wanted(800.0));

    // Accessible PgDn / PgUp / Home / End part cycling.
    harness.input_mut().events.push(Event::Key {
        key: Key::PageDown,
        physical_key: Some(Key::PageDown),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    });
    harness.run();
    assert_eq!(harness.state().selected_indices(), vec![0]);
    assert!(harness.state().a11y_summary().contains("LeftPlate"));
    assert_eq!(
        harness.state_mut().cycle_part(PartCycleStep::Delta(1)),
        Some(1)
    );
    assert_eq!(
        harness.state_mut().cycle_part(PartCycleStep::First),
        Some(0)
    );
    assert_eq!(harness.state_mut().cycle_part(PartCycleStep::Last), Some(1));

    // Wheel zoom test.
    let s0 = harness.state().camera.scale;
    harness
        .input_mut()
        .events
        .push(Event::PointerMoved(pos2(320.0, 240.0)));
    harness.input_mut().events.push(Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: vec2(0.0, 120.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
        modifiers: Modifiers::NONE,
    });
    harness.run();
    assert!(
        harness.state().camera.scale > s0,
        "wheel zoom did not zoom in"
    );

    // Reset fit (zoom out slightly so drag margin around Part 0 stays well inside 640x480)
    // and test left-to-right Window drag vs right-to-left Crossing drag.
    harness.state_mut().fit_drawing(24.0);
    harness.state_mut().camera.zoom_center(0.85);
    harness.state_mut().select_parts(&[], false);
    harness.run();
    let p0_s = harness.state().camera.world_to_screen([5.0, 35.0]);
    let p1_s = harness.state().camera.world_to_screen([35.0, 5.0]);
    let start = pos2(p0_s[0] as f32, p0_s[1] as f32);
    let end = pos2(p1_s[0] as f32, p1_s[1] as f32);
    assert!(start.x > 20.0 && start.y > 20.0 && end.x < 620.0 && end.y < 460.0);
    harness.input_mut().events.push(Event::PointerMoved(start));
    harness.input_mut().events.push(Event::PointerButton {
        pos: start,
        button: PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    harness.run();
    harness.input_mut().events.push(Event::PointerMoved(end));
    harness.run();
    assert!(
        harness
            .state()
            .selection_band
            .as_ref()
            .is_some_and(|b| !b.crossing)
    );
    harness.input_mut().events.push(Event::PointerButton {
        pos: end,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    harness.run();
    assert_eq!(harness.state().selected_indices(), vec![0]);

    // Right-to-left Crossing drag partially crossing Part 1 selects Part 1.
    harness.state_mut().select_parts(&[], false);
    let c0_s = harness.state().camera.world_to_screen([60.0, 35.0]);
    let c1_s = harness.state().camera.world_to_screen([45.0, 15.0]);
    let cs = pos2(c0_s[0] as f32, c0_s[1] as f32);
    let ce = pos2(c1_s[0] as f32, c1_s[1] as f32);
    harness.input_mut().events.push(Event::PointerMoved(cs));
    harness.input_mut().events.push(Event::PointerButton {
        pos: cs,
        button: PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    harness.run();
    harness.input_mut().events.push(Event::PointerMoved(ce));
    harness.run();
    assert!(
        harness
            .state()
            .selection_band
            .as_ref()
            .is_some_and(|b| b.crossing)
    );
    harness.input_mut().events.push(Event::PointerButton {
        pos: ce,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    harness.run();
    assert_eq!(harness.state().selected_indices(), vec![1]);
}

// --------------------------------------------------------------------------- 7. Empirical 3-Backend Performance Benchmark

#[test]
fn bench_three_backends_300_2700_30000() {
    let theme = ResolvedTheme::new(ThemeMode::Dark, false);
    let t_gpu_init = Instant::now();
    let mut gpu = WgpuInstancedBackend::new_headless().ok();
    let gpu_init_ms = t_gpu_init.elapsed().as_secs_f64() * 1000.0;
    if let Some(g) = gpu.as_mut() {
        let warm = CanvasScene::synthetic_grid(1, 4, &theme.palette);
        let warm_cam = Camera2D::new(1280.0, 800.0, 1.0);
        let t_w = Instant::now();
        let _ = g.render_gpu_only(&warm_cam, &warm, &theme);
        let warm_ms = t_w.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "\n=== BENCHMARK ADAPTER: {} ({}) | Init: {gpu_init_ms:.1} ms | Pipeline Warmup: {warm_ms:.1} ms | Viewport: 1280x800 @ DPR 1.0 ===",
            g.adapter_name, g.backend_name
        );
    } else {
        eprintln!("\n=== BENCHMARK ADAPTER: NO GPU AVAILABLE (CPU ONLY) ===");
    }
    eprintln!(
        "| Parts | Segs | Backend | Cold (ms) | Wheel-Zoom (ms) | Live Head+36k Track (ms) |"
    );
    eprintln!("|---:|---:|---|---:|---:|---:|");

    let ctx = egui::Context::default();
    ctx.run_ui(egui::RawInput::default(), |_| {})
        .textures_delta
        .clear();

    for parts_n in [300_usize, 2_700, 30_000] {
        let mut scene = CanvasScene::synthetic_grid(parts_n, 16, &theme.palette);
        if parts_n <= 2_700 {
            scene.build_demo_toolpath();
        }
        let seg_count = scene.segment_count();
        let mut cam = Camera2D::new(1280.0, 800.0, 1.0);
        cam.fit_drawing(scene.drawing_bbox(), 24.0);

        // Build 36,000-point cut track with chunking enabled (CHUNK=250..2000).
        let mut scene_live = scene.clone();
        scene_live.live.cut_track = ChunkedTrail::new(theme.palette.track, 2.5);
        for k in 0..36_000 {
            let a = (k as f64) * 0.05;
            let r = 20.0 + (k as f64) * 0.01;
            scene_live
                .live
                .cut_track
                .add(500.0 + r * a.cos(), 500.0 + r * a.sin(), k % 200 != 0);
        }
        scene_live.live.head_mm = Some([500.0, 500.0]);

        // --- Backend A: ImmediatePainterBackend (with full egui tessellation)
        let mut imm = ImmediatePainterBackend::new();
        let imm_cold = {
            let t0 = Instant::now();
            imm.render_headless_tessellate(&ctx, &cam, &scene, &theme);
            t0.elapsed().as_secs_f64() * 1000.0
        };
        let imm_zoom = {
            let mut c = cam.clone();
            let t0 = Instant::now();
            let reps = if parts_n >= 30_000 { 2 } else { 5 };
            for _ in 0..reps {
                c.zoom_center(1.25);
                imm.render_headless_tessellate(&ctx, &c, &scene, &theme);
            }
            (t0.elapsed().as_secs_f64() * 1000.0) / (reps as f64)
        };
        let imm_live = {
            let mut s = scene_live.clone();
            let t0 = Instant::now();
            let reps = if parts_n >= 30_000 { 2 } else { 5 };
            for i in 0..reps {
                s.live.head_mm = Some([500.0 + i as f64, 500.0]);
                s.live.cut_track.add(500.0 + i as f64, 500.0, true);
                imm.render_headless_tessellate(&ctx, &cam, &s, &theme);
            }
            (t0.elapsed().as_secs_f64() * 1000.0) / (reps as f64)
        };
        eprintln!(
            "| {parts_n} | {seg_count} | A: ImmediatePainter | {imm_cold:.2} | {imm_zoom:.2} | {imm_live:.2} |"
        );

        // --- Backend B: WgpuInstancedBackend (GPU-only, zero readback)
        if let Some(g) = gpu.as_mut() {
            g.invalidate_static();
            g.reset_stats();
            let gpu_cold = g.render_gpu_only(&cam, &scene, &theme).unwrap();
            let gpu_zoom = {
                let mut c = cam.clone();
                let reps = 10;
                let t0 = Instant::now();
                for _ in 0..reps {
                    c.zoom_center(1.25);
                    g.render_gpu_only(&c, &scene, &theme).unwrap();
                }
                (t0.elapsed().as_secs_f64() * 1000.0) / (reps as f64)
            };
            // Prime static + 36k sealed trail chunks, then measure live head+point tick!
            let mut s = scene_live.clone();
            g.render_gpu_only(&cam, &s, &theme).unwrap();
            let gpu_live = {
                let reps = 10;
                let t0 = Instant::now();
                for i in 0..reps {
                    s.live.head_mm = Some([500.0 + i as f64, 500.0]);
                    s.live.cut_track.add(500.0 + i as f64, 500.0, true);
                    g.render_gpu_only(&cam, &s, &theme).unwrap();
                }
                (t0.elapsed().as_secs_f64() * 1000.0) / (reps as f64)
            };
            eprintln!(
                "| {parts_n} | {seg_count} | B: WgpuInstanced (GPU) | {gpu_cold:.2} | {gpu_zoom:.2} | {gpu_live:.2} |"
            );
        }

        // --- Backend C: TinySkiaCachedBackend
        let mut ts = TinySkiaCachedBackend::new();
        let ts_cold = {
            let t0 = Instant::now();
            let _ = ts.render_cached(&cam, &scene, &theme).unwrap();
            t0.elapsed().as_secs_f64() * 1000.0
        };
        let ts_zoom = {
            let mut c = cam.clone();
            let reps = if parts_n >= 30_000 { 2 } else { 5 };
            let t0 = Instant::now();
            for _ in 0..reps {
                c.zoom_center(1.25);
                let _ = ts.render_cached(&c, &scene, &theme).unwrap();
            }
            (t0.elapsed().as_secs_f64() * 1000.0) / (reps as f64)
        };
        // Prime static + 36k sealed trail chunks, then measure live head+point tick!
        let mut s = scene_live.clone();
        let _ = ts.render_cached(&cam, &s, &theme).unwrap();
        let ts_live = {
            let reps = 10;
            let t0 = Instant::now();
            for i in 0..reps {
                s.live.head_mm = Some([500.0 + i as f64, 500.0]);
                s.live.cut_track.add(500.0 + i as f64, 500.0, true);
                let _ = ts.render_cached(&cam, &s, &theme).unwrap();
            }
            (t0.elapsed().as_secs_f64() * 1000.0) / (reps as f64)
        };
        eprintln!(
            "| {parts_n} | {seg_count} | C: TinySkiaCached | {ts_cold:.2} | {ts_zoom:.2} | {ts_live:.2} |"
        );

        // Extra zoomed-in measurement for 30,000 parts so all segments exceed LOD_TINY_PX (no dot collapse).
        if parts_n == 30_000 {
            let mut zcam = cam.clone();
            zcam.scale = 1.0; // 8mm part = 8px >= 3px -> full geometry on all visible parts
            let imm_z = {
                let t0 = Instant::now();
                imm.render_headless_tessellate(&ctx, &zcam, &scene, &theme);
                t0.elapsed().as_secs_f64() * 1000.0
            };
            let ts_z = {
                let t0 = Instant::now();
                let _ = ts.render_cached(&zcam, &scene, &theme).unwrap();
                t0.elapsed().as_secs_f64() * 1000.0
            };
            let gpu_z = if let Some(g) = gpu.as_mut() {
                let mut c = zcam.clone();
                let t0 = Instant::now();
                for _ in 0..10 {
                    c.zoom_center(1.05);
                    g.render_gpu_only(&c, &scene, &theme).unwrap();
                }
                (t0.elapsed().as_secs_f64() * 1000.0) / 10.0
            } else {
                0.0
            };
            eprintln!(
                "| 30000 (zoom 1.0 px/mm, full geom) | {seg_count} | A/B/C | imm={imm_z:.2} | gpu={gpu_z:.2} | ts={ts_z:.2} |"
            );
        }
        let _ = (PI, TAU);
    }
}

#[test]
fn canvas_extended_parity_snaps_view_sync_overlays_and_shortcuts() {
    use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, Shape, pos2, vec2};
    use rslaser_canvas::backends::immediate::push_snap_marker;
    use rslaser_canvas::backends::wgpu_instanced::build_live_instances;
    use rslaser_canvas::spatial::segment_intersections;

    // 1. Line-arc and arc-arc analytic intersections.
    let arc_a = CanvasSegment::arc([10.0, 0.0], [-10.0, 0.0], [0.0, 0.0], true);
    let line = CanvasSegment::line([0.0, -5.0], [0.0, 15.0]);
    let la = segment_intersections(&line, &arc_a);
    assert_eq!(la.len(), 1);
    assert!((la[0][0]).abs() < 1e-6 && (la[0][1] - 10.0).abs() < 1e-6);

    let arc_b = CanvasSegment::arc([20.0, 0.0], [0.0, 0.0], [10.0, 0.0], true);
    let aa = segment_intersections(&arc_a, &arc_b);
    assert_eq!(aa.len(), 1);
    assert!((aa[0][0] - 5.0).abs() < 1e-6 && (aa[0][1] - 75.0_f64.sqrt()).abs() < 1e-6);

    // 2. All 6 SnapKind marker shapes are pairwise distinct.
    let mut sigs = Vec::new();
    let st = egui::Stroke::new(1.5, egui::Color32::WHITE);
    for kind in [
        SnapKind::End,
        SnapKind::Mid,
        SnapKind::Center,
        SnapKind::Quadrant,
        SnapKind::Intersection,
        SnapKind::Grid,
    ] {
        let mut shapes = Vec::new();
        push_snap_marker(
            &mut shapes,
            pos2(100.0, 100.0),
            kind,
            st,
            egui::Color32::WHITE,
        );
        let sig: Vec<String> = shapes
            .iter()
            .map(|s| match s {
                Shape::Rect(_) => "rect".into(),
                Shape::Circle(_) => "circle".into(),
                Shape::LineSegment { .. } => "line".into(),
                Shape::Path(p) => format!("path:{}", p.points.len()),
                _ => "other".into(),
            })
            .collect();
        assert!(
            !sigs.contains(&sig),
            "duplicate snap marker signature for {kind:?}: {sig:?}"
        );
        sigs.push(sig);
    }

    // 3. `sync_parts_preserving_view` keeps selected, raster, options, toolpath, and camera.
    let mut state = CadCanvasState::new(ThemeMode::Dark);
    let pal = state.theme.palette;
    let mut scene = CanvasScene::new(&pal);
    let raster = RasterLayer::from_runs(
        &[RasterRun {
            y: 1.0,
            x0: 0.0,
            x1: 10.0,
        }],
        [0.0, 0.0, 10.0, 10.0],
        1.0,
    );
    let mut p1 = CanvasPart::new(
        42,
        "Plate",
        1,
        vec![CanvasContour::new(
            vec![CanvasSegment::line([0.0, 0.0], [50.0, 0.0])],
            false,
        )],
    )
    .with_raster(raster.clone());
    p1.selected = true;
    scene.parts.push(p1);
    scene.build_demo_toolpath();
    scene.options.show_bbox = true;
    scene.options.show_kerf = false;
    state.set_scene(scene);
    state.camera.scale = 3.25;
    state.camera.center_mm = [77.0, 88.0];
    let saved_tp_len = state.scene.toolpath.segments.len();

    let updated = CanvasPart::new(
        42,
        "PlateRenamed",
        2,
        vec![CanvasContour::new(
            vec![CanvasSegment::line([0.0, 0.0], [80.0, 0.0])],
            false,
        )],
    );
    state.sync_parts_preserving_view(vec![updated]);
    assert!(state.scene.parts[0].selected);
    assert_eq!(state.scene.parts[0].name, "PlateRenamed");
    assert_eq!(state.scene.parts[0].raster.as_ref(), Some(&raster));
    assert!(state.scene.options.show_bbox);
    assert!(!state.scene.options.show_kerf);
    assert_eq!(state.scene.toolpath.segments.len(), saved_tp_len);
    assert!((state.camera.scale - 3.25).abs() < 1e-12);
    assert_eq!(state.camera.center_mm, [77.0, 88.0]);

    // 4. `take_tool_output`, `build_live_instances`, rotated Y-ruler, H/?/Ctrl+V, Polygon/Star clamp.
    let mut poly = CanvasTool::draw(DrawToolKind::Polygon);
    for _ in 0..100 {
        poly.key(ToolKey::Char('+'));
    }
    poly.click([0.0, 0.0], None);
    let Some(ToolOutput::Contours(cs)) = poly.click([50.0, 0.0], None) else {
        panic!("expected polygon contour");
    };
    assert_eq!(cs[0].segments.len(), 64);

    let mut live_scene = state.scene.clone();
    live_scene.live.tool_preview_polylines = vec![vec![[0.0, 0.0], [20.0, 20.0]]];
    live_scene.live.snap_markers = vec![[20.0, 20.0]];
    live_scene.live.snap_marker_kinds = vec![SnapKind::Grid];
    let live_inst = build_live_instances(&live_scene, &state.theme, [0.0, 0.0], &state.camera);
    assert!(
        live_inst.len() >= 4,
        "expected tool preview + grid snap GPU instances"
    );

    let ctx = egui::Context::default();
    let mut fonts = egui::FontDefinitions::default();
    if fonts.font_data.is_empty() {
        let bytes = std::fs::read("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf").unwrap();
        fonts.font_data.insert(
            "test_sans".into(),
            std::sync::Arc::new(egui::FontData::from_owned(bytes)),
        );
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .insert(0, "test_sans".into());
        fonts
            .families
            .entry(egui::FontFamily::Monospace)
            .or_default()
            .insert(0, "test_sans".into());
        ctx.set_fonts(fonts);
    }

    let mut wstate = CadCanvasState::new(ThemeMode::Dark);
    wstate.preferred_backend = rslaser_canvas::BackendKind::TinySkiaCached;
    wstate.scene = state.scene.clone();
    wstate.scene.options.show_rulers = true;
    wstate.camera.viewport_logical = [640.0, 480.0];
    wstate.camera.scale = 1.0;
    wstate.camera.center_mm = [200.0, 150.0];
    wstate.camera.fit_mode = None;
    let run = |st: &mut CadCanvasState, events: Vec<Event>| {
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(640.0, 480.0))),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            ui.add(CadCanvasWidget::new(st).desired_size(vec2(640.0, 480.0)));
        });
        out.textures_delta.clear();
        out.shapes
    };

    let shapes = run(&mut wstate, vec![]);
    let has_rotated_y_tick = shapes.iter().any(|c| match &c.shape {
        Shape::Text(ts) => (ts.angle + std::f32::consts::FRAC_PI_2).abs() < 1e-4,
        _ => false,
    });
    assert!(
        has_rotated_y_tick,
        "expected -90 deg rotated Y-axis ruler tick label"
    );

    // Ctrl+V must NOT toggle show_move_path.
    let before_rapid = wstate.scene.options.show_move_path;
    run(
        &mut wstate,
        vec![Event::Key {
            key: Key::V,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::CTRL,
        }],
    );
    assert_eq!(wstate.scene.options.show_move_path, before_rapid);

    // '?' toggles shortcut help overlay; 'H' fits drawing.
    run(&mut wstate, vec![Event::Text("?".into())]);
    assert!(wstate.show_shortcut_help);
    run(&mut wstate, vec![Event::Text("h".into())]);
    assert_eq!(
        wstate.camera.fit_mode,
        Some(rslaser_canvas::FitMode::Drawing)
    );

    // CraftPick records hovered_contour + picked_contour and take_tool_output consumes once.
    wstate
        .tools
        .install(CanvasTool::craft_pick(CraftPickKind::StartPoint));
    let on_line = wstate.camera.world_to_screen([40.0, 0.0]);
    let lp = pos2(on_line[0] as f32, on_line[1] as f32);
    run(&mut wstate, vec![Event::PointerMoved(lp)]);
    assert_eq!(wstate.hovered_contour, Some((42, 0)));
    run(
        &mut wstate,
        vec![Event::PointerButton {
            pos: lp,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        }],
    );
    run(
        &mut wstate,
        vec![Event::PointerButton {
            pos: lp,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        }],
    );
    assert!(matches!(wstate.picked_contour, Some((42, 0, _))));
    assert!(matches!(
        wstate.take_tool_output(),
        Some(ToolOutput::CraftPick { .. })
    ));
    assert!(wstate.take_tool_output().is_none());

    // MeasureTool press-drag-release stores Measurement with angle_deg()!
    wstate.tools.install(CanvasTool::measure());
    let mp0 = wstate.camera.world_to_screen([0.0, 0.0]);
    let mp1 = wstate.camera.world_to_screen([30.0, 40.0]);
    let sp0 = pos2(mp0[0] as f32, mp0[1] as f32);
    let sp1 = pos2(mp1[0] as f32, mp1[1] as f32);
    run(
        &mut wstate,
        vec![
            Event::PointerMoved(sp0),
            Event::PointerButton {
                pos: sp0,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    run(&mut wstate, vec![Event::PointerMoved(sp1)]);
    run(
        &mut wstate,
        vec![Event::PointerButton {
            pos: sp1,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        }],
    );
    let m = wstate
        .active_measurement
        .expect("expected active measurement");
    assert!((m.length - 50.0).abs() < 1.0);
    assert!(m.angle_deg() > 40.0 && m.angle_deg() < 65.0);
}
