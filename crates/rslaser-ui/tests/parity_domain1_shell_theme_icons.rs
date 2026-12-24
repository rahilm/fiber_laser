//! Domain 1 Test-First Parity Suite (Red Phase):
//! Shell, Theme, 174 Tabler SVG Icons, Menus, Toolbars, Classic Ribbon, Status Bar,
//! Safety Chrome (`StateBanner` / `RunBar` / `Esc` vs `F12`), Fuzzy Palette, and 350 Commands.
//!
//! Written strictly against existing public APIs + `egui_kittest::Harness` + `FullOutput`
//! painted shapes & AccessKit nodes so it compiles with zero warnings right now and genuinely
//! fails Red against stubbed/buggy UI chrome.

use egui::epaint::{ClippedShape, Shape};
use egui::{Color32, Event, Key, Modifiers, Pos2, Rect, TextureId, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use indexmap::IndexSet;
use rslaser_canvas::colors::{COLORBLIND_DARK_HEX, Rgba, contrast_ratio, relative_luminance};
use rslaser_canvas::{CanvasTool, DrawToolKind, ThemeMode};
use rslaser_machine::SafetyState;
use rslaser_services::usermodes::UserMode;
use rslaser_ui::commands_catalog;
use rslaser_ui::{
    ActiveModal, AppConfig, AppTheme, EXPECTED_COMMAND_COUNT, EXPECTED_RIBBON_TABS, MENU_NAMES,
    RUN_BAR_HEIGHT_PX, RslaserApp, WorkspaceId, okabe_ito_palette, ribbon_tabs,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use tempfile::tempdir;

// =========================================================================
// Reference icon tables copied verbatim from Python `rslaser/ui/icons.py`
// =========================================================================

const PYTHON_COMMAND_ICONS: &[(&str, &str)] = &[
    ("file.new", "file-plus"),
    ("file.open", "folder-open"),
    ("file.import", "file-import"),
    ("file.save", "device-floppy"),
    ("file.save_as", "file-pencil"),
    ("file.bitmap", "photo"),
    ("file.import_scan_gcode", "file-code"),
    ("file.task_import", "clipboard-list"),
    ("file.task_save", "clipboard-check"),
    ("param.backup_file", "file-export"),
    ("param.restore_file", "file-import"),
    ("app.options", "settings"),
    ("app.about", "info-circle"),
    ("app.exit", "logout"),
    ("app.help", "help-circle"),
    ("app.recovery", "restore"),
    ("app.import_language", "language"),
    ("machine.home", "home"),
    ("machine.home_xyz", "home-2"),
    ("machine.home_x", "letter-x"),
    ("machine.home_y", "letter-y"),
    ("machine.home_af", "focus-2"),
    ("machine.edge_seek", "radar-2"),
    ("machine.edge_disc", "circle-dashed"),
    ("machine.edge_capacitive", "wave-sine"),
    ("machine.edge_two_point", "line"),
    ("machine.edge_clear", "eraser"),
    ("machine.laser_type", "flare"),
    ("coord.select", "crosshair"),
    ("coord.set_origin", "map-pin-plus"),
    ("coord.return_origin", "current-location"),
    ("param.backup", "database-export"),
    ("param.restore", "database-import"),
    ("param.backup_hw", "cpu"),
    ("param.restore_hw", "cpu"),
    ("view.select_mode", "pointer"),
    ("view.node_edit", "vector"),
    ("view.pan_mode", "arrows-move"),
    ("view.zoom_in", "zoom-in"),
    ("view.zoom_out", "zoom-out"),
    ("view.zoom_fit", "zoom-reset"),
    ("view.fit_table", "border-outer"),
    ("show.toolpath", "vector-spline"),
    ("edit.undo", "arrow-back-up"),
    ("edit.redo", "arrow-forward-up"),
    ("select.all", "select-all"),
    ("select.invert", "arrows-exchange"),
    ("select.unclosed", "line-dashed"),
    ("select.similar", "copy"),
    ("select.inner", "border-inner"),
    ("select.outer", "border-outer"),
    ("partlist.show", "list-numbers"),
    ("show.bbox", "frame"),
    ("show.unclosed_red", "highlight"),
    ("show.index", "list-numbers"),
    ("show.start", "flag"),
    ("show.direction", "arrow-narrow-right"),
    ("show.move_path", "route"),
    ("xform.size", "dimensions"),
    ("xform.scale_dialog", "resize"),
    ("xform.align", "layout-align-center"),
    ("xform.align_left", "layout-align-left"),
    ("xform.align_right", "layout-align-right"),
    ("xform.align_hcenter", "layout-align-center"),
    ("xform.align_top", "layout-align-top"),
    ("xform.align_bottom", "layout-align-bottom"),
    ("xform.align_vcenter", "layout-align-middle"),
    ("xform.align_center", "focus-centered"),
    ("xform.mirror_h", "flip-vertical"),
    ("xform.mirror_v", "flip-horizontal"),
    ("xform.rotate", "rotate-clockwise"),
    ("xform.rot_cw90", "rotate-clockwise"),
    ("xform.rot_ccw90", "rotate"),
    ("xform.rot_any", "rotate-dot"),
    ("craft.lead", "arrow-ramp-right"),
    ("craft.lead_manual", "pencil"),
    ("craft.lead_check", "checks"),
    ("craft.lead_clear_mark", "eraser"),
    ("craft.lead_clear", "trash"),
    ("craft.start_point", "map-pin"),
    ("craft.home_ref", "home-dot"),
    ("craft.kerf", "brackets-contain"),
    ("craft.kerf_cancel", "trash"),
    ("craft.inside", "arrows-minimize"),
    ("craft.outside", "arrows-maximize"),
    ("craft.circle_cut", "circle"),
    ("craft.microjoint", "link"),
    ("craft.mj_manual", "pencil"),
    ("craft.mj_auto", "wand"),
    ("craft.mj_params", "adjustments"),
    ("craft.mj_explode", "unlink"),
    ("craft.mj_clear", "trash"),
    ("craft.reverse", "arrows-left-right"),
    ("craft.seal", "circle-dot"),
    ("craft.overcut", "circle-plus"),
    ("craft.gap", "circle-dashed"),
    ("craft.cool_point", "snowflake"),
    ("craft.cool_auto", "wand"),
    ("craft.cool_clear", "trash"),
    ("craft.chamfer", "border-radius"),
    ("craft.chamfer_auto", "wand"),
    ("craft.unload", "truck-loading"),
    ("geom.merge", "arrow-merge"),
    ("geom.explode", "arrows-split"),
    ("geom.split", "slice"),
    ("geom.smooth", "wave-sine"),
    ("sort.run", "arrows-sort"),
    ("sort.left_right", "arrow-right"),
    ("sort.right_left", "arrow-left"),
    ("sort.bottom_top", "arrow-up"),
    ("sort.top_bottom", "arrow-down"),
    ("sort.nearest", "route"),
    ("sort.in_out", "arrows-maximize"),
    ("sort.out_in", "arrows-minimize"),
    ("sort.manual", "hand-click"),
    ("sort.shortest", "route"),
    ("sort.grid", "layout-grid"),
    ("tool.array", "layout-grid"),
    ("tool.group", "stack-2"),
    ("tool.scan_cut", "scan"),
    ("tool.scan_circle", "circle"),
    ("tool.scan_line", "line"),
    ("tool.engrave", "brush"),
    ("tool.share_edge", "layout-columns"),
    ("tool.bridge", "building-bridge"),
    ("tool.measure", "ruler-measure"),
    ("tool.optimize", "sparkles"),
    ("opt.smooth", "wave-sine"),
    ("opt.dedup", "copy"),
    ("opt.replace_circle", "circle"),
    ("tool.onekey", "wand"),
    ("draw.line", "line"),
    ("draw.pline", "timeline"),
    ("draw.rect", "square"),
    ("draw.round_rect", "square-rounded"),
    ("draw.polygon", "hexagon"),
    ("draw.star", "star"),
    ("draw.circle", "circle"),
    ("draw.circle3", "circle-dotted"),
    ("draw.arc3", "chart-arcs"),
    ("draw.scan_arc", "chart-arcs-3"),
    ("draw.ellipse", "oval"),
    ("draw.text", "typography"),
    ("draw.curve", "vector-spline"),
    ("draw.point", "point"),
    ("draw.trim", "cut"),
    ("draw.extend", "arrow-bar-right"),
    ("draw.advert_text", "letter-case"),
    ("draw.adv_text", "text-resize"),
    ("draw.qr", "qrcode"),
    ("draw.linear_fill", "texture"),
    ("draw.fine_tune", "adjustments-horizontal"),
    ("mon.controller", "cpu"),
    ("mon.ftc", "arrows-vertical"),
    ("mon.af", "focus"),
    ("mon.ext", "cpu-2"),
    ("diag.log", "file-text"),
    ("diag.log_dir", "folder"),
    ("diag.device_report", "report"),
    ("diag.measure", "chart-line"),
    ("diag.work_report", "report-analytics"),
    ("sim.speed", "gauge"),
    ("job.offline", "plug-connected-x"),
    ("sim.stop", "player-stop"),
    ("hw.options", "settings-cog"),
    ("hw.reconnect", "plug-connected"),
    ("hw.connect_sim", "device-desktop"),
    ("hw.restart", "refresh"),
    ("hw.upgrade", "upload"),
    ("hw.set_ip", "network"),
    ("hw.net_test", "activity"),
    ("hw.remoter_match", "device-remote"),
    ("aux.interferometer", "wave-square"),
    ("aux.ball_arm", "circle-dashed"),
    ("aux.burn_in", "flame"),
    ("aux.light_test", "bulb"),
    ("aux.batch_cut", "copy"),
    ("aux.maintain", "tool"),
    ("aux.custom_io", "toggle-left"),
    ("aux.dedust", "wind"),
    ("nest.new", "file-plus"),
    ("nest.open", "folder-open"),
    ("nest.save", "device-floppy"),
    ("nest.save_as", "file-pencil"),
    ("nest.import_part", "file-import"),
    ("nest.import_sheet", "square-plus"),
    ("nest.add_sheet", "square-plus"),
    ("nest.run", "layout-board-split"),
    ("nest.add_part", "plus"),
    ("nest.to_main", "transfer-in"),
    ("nest.params", "adjustments"),
    ("nest.simple", "layout-grid"),
    ("nest.export", "file-export"),
    ("nest.show", "layout-dashboard"),
    ("camx.fill_circle", "circles"),
    ("camx.array_circular", "rotate-dot"),
    ("camx.array_sheet", "grid-pattern"),
    ("camx.cleanup", "sparkles"),
    ("camx.alpha", "angle"),
    ("camx.alpha_clear", "eraser"),
    ("camx.rect_share", "layout-columns"),
    ("dev.follower", "arrow-autofit-height"),
    ("dev.laser", "bolt"),
    ("dev.pendant", "steering-wheel"),
    ("card.alarms", "alert-triangle"),
    ("card.clear_alarms", "bell-off"),
    ("card.break_resume", "player-skip-forward"),
    ("card.params", "settings"),
    ("jog_Y+", "arrow-up"),
    ("jog_Y-", "arrow-down"),
    ("jog_X-", "arrow-left"),
    ("jog_X+", "arrow-right"),
    ("jog_Z+", "arrow-bar-to-up"),
    ("jog_Z-", "arrow-bar-to-down"),
    ("jog_zero", "focus-centered"),
    ("jog_home_z", "home"),
    ("preview_prev_contour", "player-skip-back"),
    ("preview_next_contour", "player-skip-forward"),
    ("run.start", "player-play"),
    ("run.pause", "player-pause"),
    ("run.stop", "player-stop"),
];

const PYTHON_STATE_ICONS: &[(&str, &str)] = &[
    ("offline", "plug-connected-x"),
    ("not_homed", "home-question"),
    ("ready", "circle-dot"),
    ("running", "player-play"),
    ("hold", "player-pause"),
    ("alarm", "alert-triangle"),
    ("estop", "hexagon"),
    ("fault", "circle-x"),
    ("armed", "triangle"),
    ("disarmed", "bolt-off"),
    ("dry_run", "route"),
    ("simulator", "device-desktop"),
    ("interlock", "alert-triangle"),
    ("homing", "home-dot"),
    ("moving", "arrows-move"),
    ("link_lost", "unlink"),
];

const PYTHON_STATUS_ICONS: &[(&str, &str, &str)] = &[
    ("pass", "circle-check", "success"),
    ("done", "circle-check", "success"),
    ("warn", "alert-triangle", "warning"),
    ("fail", "circle-x", "danger"),
    ("skipped", "circle-minus", "muted"),
    ("todo", "circle-dashed", "muted"),
    ("current", "arrow-right", "accent"),
    ("fixable", "circle-check", "success"),
];

const RAIL_ICONS: &[&str] = &[
    "pencil",
    "adjustments",
    "layout-board-split",
    "player-play",
    "report-analytics",
    "tool",
];

const RUNBAR_ICONS: &[&str] = &[
    "player-play",
    "player-pause",
    "player-stop",
    "frame",
    "route",
    "bolt-off",
];

// =========================================================================
// Helpers: Harness builder, painted-shape inspection, SVG rasterizer
// =========================================================================

fn tabler_dir() -> PathBuf {
    PathBuf::from("../../assets/ui/icons/tabler")
}

fn catalog_json() -> Value {
    let raw = std::fs::read("../../test-fixtures/ui_services_catalog.json")
        .expect("ui_services_catalog.json fixture must exist");
    serde_json::from_slice(&raw).expect("ui_services_catalog.json must be valid JSON")
}

fn build_harness(config: AppConfig, width: f32, height: f32) -> Harness<'static, RslaserApp> {
    let mut harness = Harness::builder()
        .with_size(vec2(width, height))
        .build_eframe(|cc| RslaserApp::from_creation_context(cc, config));
    harness.run_steps(3);
    harness
}

fn collect_shapes(shapes: &[ClippedShape], out: &mut Vec<Shape>) {
    fn walk(shape: &Shape, out: &mut Vec<Shape>) {
        match shape {
            Shape::Vec(children) => {
                for ch in children {
                    walk(ch, out);
                }
            }
            other => out.push(other.clone()),
        }
    }
    for cs in shapes {
        walk(&cs.shape, out);
    }
}

fn all_rendered_texts(harness: &Harness<'_, RslaserApp>) -> Vec<(String, Rect, Color32)> {
    let mut shapes = Vec::new();
    collect_shapes(&harness.output().shapes, &mut shapes);
    let mut out = Vec::new();
    for s in shapes {
        if let Shape::Text(ref ts) = s {
            let color = ts.override_text_color.unwrap_or(ts.fallback_color);
            out.push((
                ts.galley.text().to_string(),
                s.visual_bounding_rect(),
                color,
            ));
        }
    }
    out
}

fn count_icon_textures_in_region(harness: &Harness<'_, RslaserApp>, region: Rect) -> usize {
    let mut shapes = Vec::new();
    collect_shapes(&harness.output().shapes, &mut shapes);
    let font_tex = TextureId::default();
    let mut count = 0usize;
    for s in shapes {
        let tex_id = s.texture_id();
        if tex_id == font_tex {
            continue;
        }
        let bounds = s.visual_bounding_rect();
        if bounds.is_finite()
            && bounds.width() > 0.0
            && bounds.height() > 0.0
            && bounds.width() <= 64.0
            && bounds.height() <= 64.0
            && bounds.intersects(region)
        {
            count += 1;
        }
    }
    count
}

fn background_fill_behind_rect(harness: &Harness<'_, RslaserApp>, target: Rect) -> Option<Color32> {
    let mut shapes = Vec::new();
    collect_shapes(&harness.output().shapes, &mut shapes);
    let center = target.center();
    let mut best: Option<(f32, Color32)> = None;
    for s in shapes {
        if let Shape::Rect(rs) = s
            && rs.fill.a() > 0
            && rs.rect.contains(center)
            && rs.rect.height() >= 18.0
            && rs.rect.height() <= 140.0
            && rs.rect.width() >= 200.0
        {
            let area = rs.rect.width() * rs.rect.height();
            if best.is_none_or(|(best_area, _)| area <= best_area) {
                best = Some((area, rs.fill));
            }
        }
    }
    best.map(|(_, c)| c)
}

fn to_rgba(c: Color32) -> Rgba {
    let [r, g, b, a] = c.to_srgba_unmultiplied();
    Rgba::rgba(r, g, b, a)
}

fn query_label_ci<'a>(
    harness: &'a Harness<'_, RslaserApp>,
    needle: &str,
) -> Option<egui_kittest::Node<'a>> {
    let lower = needle.to_ascii_lowercase();
    harness.query_all_by_role(egui::Role::Button).find(|n| {
        n.accesskit_node()
            .label()
            .is_some_and(|l| l.to_ascii_lowercase() == lower)
    })
}

fn rasterize_svg_alpha_sum(svg_bytes: &[u8], px: u32) -> Result<u64, String> {
    let tree = usvg::Tree::from_data(
        svg_bytes,
        &usvg::Options::default(),
        &usvg::Resolvers::default(),
    )
    .map_err(|e| format!("usvg parse error: {e}"))?;
    let mut pixmap = tiny_skia::Pixmap::new(px, px).ok_or("failed to allocate pixmap")?;
    let sx = (px as f32) / tree.size().width().max(1.0);
    let sy = (px as f32) / tree.size().height().max(1.0);

    fn paint_group(group: &usvg::Group, sx: f32, sy: f32, pixmap: &mut tiny_skia::Pixmap) {
        for node in group.children() {
            match node {
                usvg::Node::Group(g) => paint_group(g, sx, sy, pixmap),
                usvg::Node::Path(p) => {
                    let mut pb = tiny_skia::PathBuilder::new();
                    let tf = p.abs_transform();
                    let map = |pt: usvg::tiny_skia_path::Point| {
                        let x = (tf.sx * pt.x + tf.kx * pt.y) + tf.tx;
                        let y = (tf.ky * pt.x + tf.sy * pt.y) + tf.ty;
                        (x * sx, y * sy)
                    };
                    for seg in p.data().segments() {
                        match seg {
                            usvg::tiny_skia_path::PathSegment::MoveTo(a) => {
                                let (x, y) = map(a);
                                pb.move_to(x, y);
                            }
                            usvg::tiny_skia_path::PathSegment::LineTo(a) => {
                                let (x, y) = map(a);
                                pb.line_to(x, y);
                            }
                            usvg::tiny_skia_path::PathSegment::QuadTo(a, b) => {
                                let (x1, y1) = map(a);
                                let (x2, y2) = map(b);
                                pb.quad_to(x1, y1, x2, y2);
                            }
                            usvg::tiny_skia_path::PathSegment::CubicTo(a, b, c) => {
                                let (x1, y1) = map(a);
                                let (x2, y2) = map(b);
                                let (x3, y3) = map(c);
                                pb.cubic_to(x1, y1, x2, y2, x3, y3);
                            }
                            usvg::tiny_skia_path::PathSegment::Close => pb.close(),
                        }
                    }
                    let Some(path) = pb.finish() else {
                        continue;
                    };
                    let mut paint = tiny_skia::Paint::default();
                    paint.set_color_rgba8(255, 255, 255, 255);
                    paint.anti_alias = true;
                    if p.fill().is_some() {
                        pixmap.fill_path(
                            &path,
                            &paint,
                            tiny_skia::FillRule::Winding,
                            tiny_skia::Transform::identity(),
                            None,
                        );
                    }
                    if let Some(st) = p.stroke() {
                        let stroke = tiny_skia::Stroke {
                            width: (st.width().get() * sx.min(sy)).max(0.5),
                            line_cap: tiny_skia::LineCap::Round,
                            line_join: tiny_skia::LineJoin::Round,
                            ..Default::default()
                        };
                        pixmap.stroke_path(
                            &path,
                            &paint,
                            &stroke,
                            tiny_skia::Transform::identity(),
                            None,
                        );
                    }
                }
                _ => {}
            }
        }
    }

    paint_group(tree.root(), sx, sy, &mut pixmap);
    Ok(pixmap
        .data()
        .iter()
        .skip(3)
        .step_by(4)
        .map(|&a| u64::from(a))
        .sum())
}

fn find_ribbon_tab<'a>(
    harness: &'a Harness<'_, RslaserApp>,
    title: &str,
) -> Option<egui_kittest::Node<'a>> {
    harness
        .query_all_by_role(egui::Role::Button)
        .filter(|n| n.accesskit_node().label().as_deref() == Some(title))
        .min_by(|a, b| a.rect().min.y.total_cmp(&b.rect().min.y))
}

fn find_state_banner_label_rect(harness: &Harness<'_, RslaserApp>) -> Option<Rect> {
    let matches_banner = |l: &str| {
        l.starts_with("Machine state:")
            || l.starts_with("Hazard warning:")
            || l.starts_with("Critical fault alarm:")
            || l.contains("SAFE: DISARMED")
            || l.contains("HAZARD: ARMED")
            || l.contains("CRITICAL:")
            || l.contains("OFFLINE:")
            || l.contains("ALARM / FAULT")
            || l.contains("DISARMED")
            || l.contains("OFFLINE")
    };
    if let Some(rect) = harness
        .query_all_by_role(egui::Role::Label)
        .filter(|n| n.rect().min.y < 200.0)
        .find(|n| {
            let an = n.accesskit_node();
            an.label().as_deref().is_some_and(matches_banner)
                || an.value().as_deref().is_some_and(matches_banner)
        })
        .map(|n| n.rect())
    {
        return Some(rect);
    }
    all_rendered_texts(harness)
        .into_iter()
        .filter(|(_, r, _)| r.min.y < 200.0)
        .find(|(t, _, _)| matches_banner(t))
        .map(|(_, r, _)| r)
}

fn config_file_in_dir(dir: &std::path::Path) -> Option<PathBuf> {
    let toml_path = dir.join("config.toml");
    if toml_path.is_file() {
        return Some(toml_path);
    }
    let json_path = dir.join("config.json");
    if json_path.is_file() {
        return Some(json_path);
    }
    None
}

fn send_typed_text(harness: &mut Harness<'_, RslaserApp>, text: &str) {
    harness.event(Event::Text(text.to_string()));
    harness.run_steps(2);
}

// =========================================================================
// 1. All 174 Tabler SVG Icons & Rendered Icon Textures
// =========================================================================

#[test]
fn all_174_bundled_tabler_svgs_exist_and_parse_with_usvg() {
    let dir = tabler_dir();
    let mut svgs: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("assets/ui/icons/tabler must exist")
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("svg"))
        .collect();
    svgs.sort();
    assert_eq!(
        svgs.len(),
        174,
        "expected exactly 174 bundled Tabler SVGs in {}",
        dir.display()
    );

    for path in &svgs {
        let data = std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let tree = usvg::Tree::from_data(
            &data,
            &usvg::Options::default(),
            &usvg::Resolvers::default(),
        )
        .unwrap_or_else(|e| panic!("usvg failed to parse {}: {e}", path.display()));
        assert!(
            tree.size().width() > 0.0 && tree.size().height() > 0.0,
            "zero-sized SVG: {}",
            path.display()
        );
        assert!(
            !tree.root().children().is_empty(),
            "empty SVG root: {}",
            path.display()
        );
    }
}

#[test]
fn all_174_bundled_tabler_svgs_rasterize_non_empty_with_tiny_skia() {
    let dir = tabler_dir();
    let mut svgs: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("assets/ui/icons/tabler must exist")
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("svg"))
        .collect();
    svgs.sort();
    assert_eq!(svgs.len(), 174);

    for path in &svgs {
        let raw = std::fs::read_to_string(path).unwrap();
        let tinted_24 = raw.replace("currentColor", "#e6e8eb");
        let alpha_24 = rasterize_svg_alpha_sum(tinted_24.as_bytes(), 24)
            .unwrap_or_else(|e| panic!("rasterize 24px {}: {e}", path.display()));
        assert!(
            alpha_24 > 0,
            "SVG {} rasterized completely blank at 24px",
            path.display()
        );

        let tinted_32 = tinted_24.replace("stroke-width=\"2\"", "stroke-width=\"1.6\"");
        let alpha_32 = rasterize_svg_alpha_sum(tinted_32.as_bytes(), 32)
            .unwrap_or_else(|e| panic!("rasterize 32px {}: {e}", path.display()));
        assert!(
            alpha_32 > 0,
            "SVG {} rasterized completely blank at 32px",
            path.display()
        );
    }
}

#[test]
fn python_command_state_status_rail_and_runbar_icon_names_exist_in_tabler_dir() {
    assert_eq!(PYTHON_COMMAND_ICONS.len(), 221);
    assert_eq!(PYTHON_STATE_ICONS.len(), 16);
    assert_eq!(PYTHON_STATUS_ICONS.len(), 8);

    let dir = tabler_dir();
    let available: BTreeSet<String> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("svg") {
                p.file_stem()
                    .and_then(|s| s.to_str())
                    .map(ToOwned::to_owned)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(available.len(), 174);

    let mut missing = Vec::new();
    for (cmd, name) in PYTHON_COMMAND_ICONS {
        if !available.contains(*name) {
            missing.push(format!("COMMAND_ICONS[{cmd}] -> {name}"));
        }
    }
    for (state, name) in PYTHON_STATE_ICONS {
        if !available.contains(*name) {
            missing.push(format!("STATE_ICONS[{state}] -> {name}"));
        }
    }
    for (status, name, _role) in PYTHON_STATUS_ICONS {
        if !available.contains(*name) {
            missing.push(format!("STATUS_ICONS[{status}] -> {name}"));
        }
    }
    for name in RAIL_ICONS {
        if !available.contains(*name) {
            missing.push(format!("RAIL_ICONS -> {name}"));
        }
    }
    for name in RUNBAR_ICONS {
        if !available.contains(*name) {
            missing.push(format!("RUNBAR_ICONS -> {name}"));
        }
    }
    assert!(missing.is_empty(), "missing Tabler SVG files: {missing:?}");
}

#[test]
fn rail_renders_svg_icon_textures_and_no_ascii_placeholders() {
    let harness = build_harness(
        AppConfig {
            theme: AppTheme::Dark,
            user_mode: UserMode::Engineer,
            use_classic_ribbon: false,
            ..AppConfig::default()
        },
        1400.0,
        900.0,
    );

    let texts = all_rendered_texts(&harness);
    let forbidden = ["DES", "PRC", "NST", "RUN", "RPT", "MCH", "LOCK"];
    let found_ascii: Vec<String> = texts
        .iter()
        .filter(|(t, rect, _)| rect.min.x < 90.0 && forbidden.iter().any(|tok| t.contains(tok)))
        .map(|(t, _, _)| t.clone())
        .collect();
    assert!(
        found_ascii.is_empty(),
        "WorkspaceRail must render Tabler SVG icons, never ASCII placeholders: {found_ascii:?}"
    );

    let rail_region = Rect::from_min_max(Pos2::new(0.0, 90.0), Pos2::new(76.0, 820.0));
    let tex_count = count_icon_textures_in_region(&harness, rail_region);
    assert!(
        tex_count >= 6,
        "expected >= 6 rasterized SVG icon textures in WorkspaceRail, found {tex_count}"
    );
}

#[test]
fn topbar_and_state_banner_render_svg_icon_textures_and_no_ascii_badges() {
    let mut harness = build_harness(
        AppConfig {
            theme: AppTheme::Dark,
            simulator_mode: true,
            use_classic_ribbon: false,
            ..AppConfig::default()
        },
        1400.0,
        900.0,
    );

    let states = [
        SafetyState::Disarmed,
        SafetyState::Offline {
            latched_fault: None,
        },
        SafetyState::Armed {
            keep_after_next_job: false,
        },
        SafetyState::Running { armed: false },
        SafetyState::Paused {
            armed: false,
            has_breakpoint: false,
        },
    ];
    let forbidden = ["[OFF]", "[OK]", "[!]", "[>]", "[||]", "[X]"];

    for st in states {
        harness.state_mut().safety.safety_state = st;
        harness.run_steps(2);
        let texts = all_rendered_texts(&harness);
        let bad: Vec<String> = texts
            .iter()
            .filter(|(t, _, _)| forbidden.iter().any(|tok| t.contains(tok)))
            .map(|(t, _, _)| t.clone())
            .collect();
        assert!(
            bad.is_empty(),
            "ASCII badge placeholder rendered instead of Tabler SVG icon: {bad:?}"
        );
    }

    harness.state_mut().safety.safety_state = SafetyState::Disarmed;
    harness.run_steps(2);

    let banner_rect = find_state_banner_label_rect(&harness)
        .expect("StateBanner label must be exposed via AccessKit");
    let banner_band = Rect::from_min_max(
        Pos2::new(0.0, banner_rect.min.y - 12.0),
        Pos2::new(1400.0, banner_rect.max.y + 12.0),
    );
    let banner_tex = count_icon_textures_in_region(&harness, banner_band);
    assert!(
        banner_tex >= 1,
        "expected >= 1 rasterized SVG icon texture in StateBanner, found {banner_tex}"
    );

    let palette_rect = harness.get_by_label("Open command palette").rect();
    let topbar_band = Rect::from_min_max(
        Pos2::new(0.0, palette_rect.min.y - 8.0),
        Pos2::new(1400.0, palette_rect.max.y + 8.0),
    );
    let topbar_tex = count_icon_textures_in_region(&harness, topbar_band);
    assert!(
        topbar_tex >= 1,
        "expected >= 1 rasterized SVG icon texture in TopBar, found {topbar_tex}"
    );
}

#[test]
fn run_bar_renders_svg_icon_textures_on_action_buttons() {
    let harness = build_harness(
        AppConfig {
            theme: AppTheme::Dark,
            simulator_mode: true,
            ..AppConfig::default()
        },
        1400.0,
        900.0,
    );

    let stop_rect = harness.get_by_label("Stop").rect();
    let runbar_band = Rect::from_min_max(
        Pos2::new(0.0, stop_rect.min.y - 10.0),
        Pos2::new(1400.0, stop_rect.max.y + 10.0),
    );
    let tex_count = count_icon_textures_in_region(&harness, runbar_band);
    assert!(
        tex_count >= 5,
        "expected >= 5 rasterized SVG icon textures in RunBar buttons, found {tex_count}"
    );
}

#[test]
fn classic_ribbon_renders_svg_icon_textures_in_active_tab() {
    let harness = build_harness(
        AppConfig {
            theme: AppTheme::Dark,
            use_classic_ribbon: true,
            ..AppConfig::default()
        },
        1400.0,
        900.0,
    );

    let start_tab_rect = find_ribbon_tab(&harness, "Start")
        .expect("ClassicRibbon 'Start' tab missing")
        .rect();
    let ribbon_band = Rect::from_min_max(
        Pos2::new(0.0, start_tab_rect.min.y),
        Pos2::new(1400.0, start_tab_rect.max.y + 130.0),
    );
    let tex_count = count_icon_textures_in_region(&harness, ribbon_band);
    assert!(
        tex_count >= 10,
        "expected >= 10 rasterized SVG icon textures in ClassicRibbon active tab, found {tex_count}"
    );
}

// =========================================================================
// 2. Theme, Semantic Palette, WCAG Contrast & Okabe-Ito Bug Regressions
// =========================================================================

#[test]
fn set_theme_does_not_force_colorblind_palette_true() {
    let mut app = RslaserApp::new(AppConfig {
        theme: AppTheme::Dark,
        ..AppConfig::default()
    });
    app.canvas_mut().set_theme(ThemeMode::Dark, false);
    assert!(!app.canvas().theme.colorblind_palette);

    for theme in [
        AppTheme::Light,
        AppTheme::Dark,
        AppTheme::HighContrast,
        AppTheme::System,
    ] {
        app.set_theme(theme);
        assert!(
            !app.canvas().theme.colorblind_palette,
            "app.set_theme({theme:?}) must NOT force canvas.theme.colorblind_palette to true"
        );
    }

    // Conversely, if colorblind mode WAS explicitly turned on, switching theme keeps it on.
    app.canvas_mut().set_theme(ThemeMode::Dark, true);
    app.set_theme(AppTheme::Light);
    assert!(
        app.canvas().theme.colorblind_palette,
        "app.set_theme should preserve an explicitly enabled colorblind palette"
    );
}

#[test]
fn okabe_ito_palette_has_wcag_contrast_on_dark_and_matches_canvas_colorblind_hex() {
    let dark_bg_1 = Rgba::from_hex("#16181b");
    let dark_bg_2 = Rgba::from_hex("#0f1216");
    let allowed_dark_hex: BTreeSet<String> = COLORBLIND_DARK_HEX
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let pal = okabe_ito_palette();
    assert!(!pal.is_empty());
    for (idx, c) in pal.iter().enumerate() {
        let rgba = to_rgba(*c);
        let hex = rgba.to_hex().to_ascii_lowercase();
        let r1 = contrast_ratio(rgba, dark_bg_1);
        let r2 = contrast_ratio(rgba, dark_bg_2);
        assert!(
            r1 >= 3.5 && r2 >= 3.5,
            "okabe_ito_palette[{idx}] = {hex} lacks >= 3.5:1 contrast on dark backgrounds (#16181b: {r1:.2}, #0f1216: {r2:.2})"
        );
        assert!(
            allowed_dark_hex.contains(&hex),
            "okabe_ito_palette[{idx}] = {hex} does not match rslaser_canvas::colors::COLORBLIND_DARK_HEX ({COLORBLIND_DARK_HEX:?})"
        );
    }
}

#[test]
fn dark_theme_extreme_bg_color_is_16181b() {
    let harness = build_harness(
        AppConfig {
            theme: AppTheme::Dark,
            ..AppConfig::default()
        },
        1280.0,
        800.0,
    );
    let visuals = &harness.ctx.global_style().visuals;
    assert_eq!(
        visuals.extreme_bg_color,
        Color32::from_rgb(0x16, 0x18, 0x1b),
        "Dark theme extreme_bg_color must be #16181b"
    );
}

#[test]
fn theme_wcag_contrast_meets_aa_in_light_dark_and_aaa_in_high_contrast() {
    for (theme, min_ratio) in [
        (AppTheme::Light, 4.5),
        (AppTheme::Dark, 4.5),
        (AppTheme::HighContrast, 7.0),
    ] {
        let harness = build_harness(
            AppConfig {
                theme,
                ..AppConfig::default()
            },
            1280.0,
            800.0,
        );
        let visuals = &harness.ctx.global_style().visuals;
        let fg = to_rgba(visuals.text_color());
        for (name, bg_c) in [
            ("panel_fill", visuals.panel_fill),
            ("window_fill", visuals.window_fill),
            ("extreme_bg_color", visuals.extreme_bg_color),
        ] {
            let ratio = contrast_ratio(fg, to_rgba(bg_c));
            assert!(
                ratio >= min_ratio,
                "{theme:?} text ({}) vs {name} ({}) contrast {ratio:.2}:1 < {min_ratio:.1}:1",
                fg.to_hex(),
                to_rgba(bg_c).to_hex()
            );
        }
        match theme {
            AppTheme::Light => assert!(relative_luminance(to_rgba(visuals.window_fill)) > 0.7),
            AppTheme::Dark => assert!(relative_luminance(to_rgba(visuals.window_fill)) < 0.08),
            AppTheme::HighContrast => {
                assert_eq!(visuals.window_fill, Color32::BLACK);
                assert_eq!(visuals.panel_fill, Color32::BLACK);
                let border = to_rgba(visuals.widgets.inactive.bg_stroke.color);
                assert!(contrast_ratio(border, to_rgba(Color32::BLACK)) >= 3.0);
            }
            AppTheme::System => {}
        }
    }
}

#[test]
fn theme_commands_switch_theme_for_operator_and_apply_visuals() {
    let mut harness = build_harness(
        AppConfig {
            theme: AppTheme::Dark,
            user_mode: UserMode::Operator,
            ..AppConfig::default()
        },
        1280.0,
        800.0,
    );

    let mut fills = BTreeMap::new();
    for (cmd, expected) in [
        ("shell.theme_light", AppTheme::Light),
        ("shell.theme_dark", AppTheme::Dark),
        ("shell.theme_high_contrast", AppTheme::HighContrast),
        ("shell.theme_system", AppTheme::System),
    ] {
        let before_len = harness.state().log_lines().len();
        assert!(
            harness.state_mut().dispatch_command(cmd),
            "{cmd} must be allowed in Operator mode"
        );
        harness.run_steps(2);
        assert_eq!(
            harness.state().shell.theme,
            expected,
            "{cmd} must set theme"
        );
        let new_logs = &harness.state().log_lines()[before_len..];
        assert!(
            !new_logs.iter().any(|l| l.contains("Executed command:")),
            "{cmd} fell through to generic no-op stub: {new_logs:?}"
        );
        fills.insert(cmd, harness.ctx.global_style().visuals.window_fill);
    }

    assert_ne!(fills["shell.theme_light"], fills["shell.theme_dark"]);
    assert_ne!(
        fills["shell.theme_dark"],
        fills["shell.theme_high_contrast"]
    );
}

#[test]
fn theme_command_persists_to_data_dir_across_app_restart() {
    let dir = tempdir().unwrap();

    // Persist Light theme
    {
        let mut app = RslaserApp::new(AppConfig {
            theme: AppTheme::Dark,
            user_mode: UserMode::Operator,
            data_dir: Some(dir.path().to_path_buf()),
            ..AppConfig::default()
        });
        assert!(app.dispatch_command("shell.theme_light"));
        let cfg_path = config_file_in_dir(dir.path()).expect(
            "theme command must persist config.toml or config.json into AppConfig.data_dir",
        );
        let raw = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(
            raw.to_ascii_lowercase().contains("light"),
            "persisted {} does not record light theme: {raw}",
            cfg_path.display()
        );
    }

    // Restart with default Dark config; persisted Light theme must win
    let restarted = RslaserApp::new(AppConfig {
        theme: AppTheme::Dark,
        data_dir: Some(dir.path().to_path_buf()),
        ..AppConfig::default()
    });
    assert_eq!(
        restarted.shell.theme,
        AppTheme::Light,
        "restarted RslaserApp must restore persisted theme from data_dir"
    );
}

#[test]
fn state_banner_colors_adapt_to_light_dark_and_high_contrast_themes() {
    let mut disarmed_bgs = Vec::new();
    for theme in [AppTheme::Light, AppTheme::Dark, AppTheme::HighContrast] {
        let mut harness = build_harness(
            AppConfig {
                theme,
                simulator_mode: true,
                ..AppConfig::default()
            },
            1400.0,
            900.0,
        );
        for st in [
            SafetyState::Disarmed,
            SafetyState::Armed {
                keep_after_next_job: false,
            },
            SafetyState::Fault(rslaser_machine::FaultRecord::new("E-Stop loop open")),
        ] {
            harness.state_mut().safety.safety_state = st.clone();
            harness.run_steps(2);
            let rect = find_state_banner_label_rect(&harness)
                .expect("StateBanner AccessKit label must exist");
            let bg = background_fill_behind_rect(&harness, rect)
                .expect("StateBanner background Frame fill must be painted");
            let texts = all_rendered_texts(&harness);
            let (_, _, fg) = texts
                .iter()
                .find(|(_, r, _)| r.intersects(rect))
                .expect("StateBanner headline text shape must exist");
            let ratio = contrast_ratio(to_rgba(*fg), to_rgba(bg));
            assert!(
                ratio >= 4.5,
                "StateBanner contrast in {theme:?}/{st:?} too low: {ratio:.2}:1 (fg={} bg={})",
                to_rgba(*fg).to_hex(),
                to_rgba(bg).to_hex()
            );
            if matches!(st, SafetyState::Disarmed) {
                disarmed_bgs.push(bg);
            }
        }
    }

    assert_ne!(
        disarmed_bgs[0], disarmed_bgs[1],
        "Disarmed StateBanner fill must differ between Light and Dark themes"
    );
    assert_ne!(
        disarmed_bgs[1], disarmed_bgs[2],
        "Disarmed StateBanner fill must differ between Dark and HighContrast themes"
    );
}

// =========================================================================
// 3. Theme-Aware StateBanner, RunBar Sizing, P0 Safety & Dead IDs
// =========================================================================

#[test]
fn p0_safety_dry_run_on_armed_runbar_never_fires_laser() {
    let mut harness = build_harness(
        AppConfig {
            theme: AppTheme::Dark,
            demo_mode: true,
            simulator_mode: true,
            ..AppConfig::default()
        },
        1400.0,
        900.0,
    );
    harness.state_mut().set_workspace(WorkspaceId::Design);
    harness.state_mut().safety.safety_state = SafetyState::Armed {
        keep_after_next_job: false,
    };
    harness.state_mut().safety.hold_to_fire.armed = true;
    harness.run_steps(2);

    query_label_ci(&harness, "Dry run")
        .expect("RunBar must expose 'Dry run' button on Design workspace")
        .click();
    harness.run_steps(2);

    assert_eq!(
        harness.state().safety.safety_state,
        SafetyState::Running { armed: false },
        "P0 SAFETY VIOLATION: clicking 'Dry run' while Armed must enter Dry Run (armed=false), not an armed cut!"
    );
    assert!(
        !harness.state().run_canvas().laser_firing,
        "P0 SAFETY VIOLATION: laser_firing must be false after clicking 'Dry run' while Armed!"
    );
}

#[test]
fn p0_safety_dry_run_in_run_workspace_never_fires_laser_and_uses_run_id() {
    let mut harness = build_harness(
        AppConfig {
            theme: AppTheme::Dark,
            demo_mode: true,
            simulator_mode: true,
            ..AppConfig::default()
        },
        1400.0,
        900.0,
    );
    harness.state_mut().set_workspace(WorkspaceId::Run);
    harness.state_mut().safety.safety_state = SafetyState::Armed {
        keep_after_next_job: false,
    };
    harness.state_mut().safety.hold_to_fire.armed = true;
    harness.run_steps(2);

    query_label_ci(&harness, "Dry run")
        .expect("Run workspace must expose Dry run button")
        .click();
    harness.run_steps(2);

    assert_eq!(
        harness.state().safety.safety_state,
        SafetyState::Running { armed: false },
        "Run workspace 'Dry run' must never fire an armed cut"
    );
    assert!(!harness.state().run_canvas().laser_firing);
    assert_eq!(
        harness.state().last_command_id.as_deref(),
        Some("run.dry_run"),
        "Dry run button must dispatch catalog ID 'run.dry_run', not dead 'machine.dry_run'"
    );
    assert!(
        !harness
            .state()
            .log_lines()
            .iter()
            .any(|l| l.contains("Unknown command:")),
        "unexpected Unknown command log: {:?}",
        harness.state().log_lines()
    );
}

#[test]
fn runbar_and_state_banner_buttons_emit_catalog_run_ids_zero_unknown_commands() {
    let mut harness = build_harness(
        AppConfig {
            theme: AppTheme::Dark,
            simulator_mode: true,
            ..AppConfig::default()
        },
        1400.0,
        900.0,
    );
    harness.state_mut().set_workspace(WorkspaceId::Design);
    harness.state_mut().safety.safety_state = SafetyState::Disarmed;
    harness.run_steps(2);

    let clicks: &[(&str, &str)] = &[
        ("Frame", "run.frame"),
        ("Arm", "run.arm"),
        ("Disarm", "run.arm"),
        ("Dry run", "run.dry_run"),
        ("Hold", "run.hold"),
        ("Start", "run.start"),
        ("Stop", "run.stop"),
    ];
    for (label, expected_id) in clicks {
        if *label == "Dry run" || *label == "Frame" || *label == "Start" {
            harness.state_mut().safety.safety_state = SafetyState::Disarmed;
            harness.run_steps(2);
        }
        if *label == "Hold" {
            harness.state_mut().safety.safety_state = SafetyState::Running { armed: false };
            harness.run_steps(2);
        }
        query_label_ci(&harness, label)
            .unwrap_or_else(|| panic!("RunBar button '{label}' missing"))
            .click();
        harness.run_steps(2);

        let actual = harness.state().last_command_id.as_deref();
        assert_eq!(
            actual,
            Some(*expected_id),
            "RunBar '{label}' must dispatch '{expected_id}', got {actual:?}"
        );
    }

    // Also verify StateBanner Arm laser button uses run.arm (not dead machine.arm)
    harness.state_mut().safety.safety_state = SafetyState::Disarmed;
    harness.run_steps(2);
    if let Some(arm_btn) = query_label_ci(&harness, "Arm laser") {
        arm_btn.click();
        harness.run_steps(2);
        assert_eq!(harness.state().last_command_id.as_deref(), Some("run.arm"));
    }

    let unknown: Vec<&String> = harness
        .state()
        .log_lines()
        .iter()
        .filter(|l| l.contains("Unknown command:"))
        .collect();
    assert!(
        unknown.is_empty(),
        "RunBar / StateBanner emitted unknown command IDs: {unknown:?}"
    );
}

#[test]
fn runbar_button_heights_and_stop_width_meet_touch_spec() {
    let harness = build_harness(
        AppConfig {
            theme: AppTheme::Dark,
            simulator_mode: true,
            ..AppConfig::default()
        },
        1400.0,
        900.0,
    );

    let stop = harness.get_by_label("Stop").rect();
    assert!(
        stop.width() >= 80.0,
        "STOP button width must be >= 80px, got {:.1}",
        stop.width()
    );
    for label in ["Start", "Hold", "Stop", "Frame", "Dry run", "Arm"] {
        let r = query_label_ci(&harness, label)
            .unwrap_or_else(|| panic!("RunBar button '{label}' missing"))
            .rect();
        assert!(
            r.height() >= RUN_BAR_HEIGHT_PX,
            "RunBar button '{label}' height {:.1}px < RUN_BAR_HEIGHT_PX ({RUN_BAR_HEIGHT_PX}px)",
            r.height()
        );
    }
    let frame_w = query_label_ci(&harness, "Frame").unwrap().rect().width();
    assert!(
        stop.width() > frame_w,
        "STOP button ({:.1}px) must be wider than Frame ({:.1}px)",
        stop.width(),
        frame_w
    );
}

#[test]
fn state_banner_and_runbar_in_fault_and_offline_expose_accessible_actions() {
    let mut harness = build_harness(
        AppConfig {
            theme: AppTheme::Dark,
            simulator_mode: false,
            ..AppConfig::default()
        },
        1400.0,
        900.0,
    );
    harness.state_mut().safety.safety_state = SafetyState::Offline {
        latched_fault: None,
    };
    harness.run_steps(2);
    assert!(find_state_banner_label_rect(&harness).is_some());
    assert!(
        harness.query_all_by_role(egui::Role::Button).any(|n| n
            .accesskit_node()
            .label()
            .is_some_and(|l| l.contains("Connect"))),
        "Offline StateBanner must expose a Connect button"
    );

    harness.state_mut().safety.safety_state =
        SafetyState::Fault(rslaser_machine::FaultRecord::new("Chiller flow fault"));
    harness.run_steps(2);
    assert!(find_state_banner_label_rect(&harness).is_some());
    assert!(query_label_ci(&harness, "Reset alarm").is_some());
    assert!(query_label_ci(&harness, "Details").is_some());

    query_label_ci(&harness, "Reset alarm").unwrap().click();
    harness.run_steps(2);
    assert_eq!(harness.state().safety.safety_state, SafetyState::Disarmed);
    assert!(
        !harness
            .state()
            .log_lines()
            .iter()
            .any(|l| l.contains("Unknown command:"))
    );
}

// =========================================================================
// 4. Context-Aware Escape vs F12 Global Shortcut Regression
// =========================================================================

#[test]
fn esc_and_f12_both_trigger_emergency_halt_while_running_armed() {
    for key in [Key::Escape, Key::F12] {
        let mut harness = build_harness(AppConfig::default(), 1280.0, 800.0);
        harness.state_mut().safety.safety_state = SafetyState::Running { armed: true };
        harness.state_mut().open_modal(ActiveModal::Settings);
        harness.run_steps(2);

        harness.key_press(key);
        harness.run_steps(2);

        assert_eq!(
            harness.state().safety.halt_count,
            1,
            "{key:?} must trigger EmergencyHalt while Running{{armed:true}}"
        );
        assert_eq!(harness.state().safety.safety_state, SafetyState::Disarmed);
        assert!(!harness.state().run_canvas().laser_firing);
    }
}

#[test]
fn f12_still_triggers_emergency_halt_when_idle() {
    let mut harness = build_harness(AppConfig::default(), 1280.0, 800.0);
    harness.state_mut().safety.safety_state = SafetyState::Disarmed;
    harness.state_mut().shell.palette.open = true;
    harness.run_steps(2);

    harness.key_press(Key::F12);
    harness.run_steps(2);

    assert_eq!(
        harness.state().safety.halt_count,
        1,
        "F12 must ALWAYS trigger EmergencyHalt even when idle with palette open"
    );
}

#[test]
fn escape_when_idle_closes_palette_and_modal_without_emergency_halt() {
    // Case A: CommandPalette open while idle
    let mut harness = build_harness(AppConfig::default(), 1280.0, 800.0);
    harness.state_mut().safety.safety_state = SafetyState::Disarmed;
    harness.state_mut().shell.palette.open = true;
    harness.run_steps(2);

    harness.key_press(Key::Escape);
    harness.run_steps(2);
    assert!(
        !harness.state().shell.palette.open,
        "Escape when idle must close CommandPalette"
    );
    assert_eq!(
        harness.state().safety.halt_count,
        0,
        "Escape closing CommandPalette when idle must NOT trigger EmergencyHalt"
    );

    // Case B: Modal dialog open while idle
    harness.state_mut().open_modal(ActiveModal::Settings);
    harness.run_steps(2);

    harness.key_press(Key::Escape);
    harness.run_steps(2);
    assert_eq!(
        harness.state().dialogs.active_modal,
        ActiveModal::None,
        "Escape when idle must close open modal dialog"
    );
    assert_eq!(
        harness.state().safety.halt_count,
        0,
        "Escape closing modal dialog when idle must NOT trigger EmergencyHalt"
    );
}

#[test]
fn escape_when_idle_cancels_active_draw_tool_without_emergency_halt() {
    let mut harness = build_harness(AppConfig::default(), 1280.0, 800.0);
    harness.state_mut().set_workspace(WorkspaceId::Design);
    harness.state_mut().safety.safety_state = SafetyState::Disarmed;
    harness
        .state_mut()
        .canvas_mut()
        .tools
        .install(CanvasTool::draw(DrawToolKind::Line));
    harness.run_steps(2);

    assert!(harness.state().canvas().tools.active.is_some());
    harness.key_press(Key::Escape);
    harness.run_steps(2);

    assert!(
        harness.state().canvas().tools.active.is_none(),
        "Escape when idle must cancel active draw tool"
    );
    assert_eq!(
        harness.state().safety.halt_count,
        0,
        "Escape cancelling active draw tool when idle must NOT trigger EmergencyHalt"
    );
}

// =========================================================================
// 5. Shell Stacking Order, Status Bar, Menus, Rail, Ribbon & Palette
// =========================================================================

#[test]
fn classic_ribbon_hides_duplicate_topbar_and_rail_and_shows_group_captions() {
    let harness = build_harness(
        AppConfig {
            theme: AppTheme::Dark,
            use_classic_ribbon: true,
            ..AppConfig::default()
        },
        1400.0,
        900.0,
    );

    assert!(
        find_ribbon_tab(&harness, "Start").is_some(),
        "ClassicRibbon 'Start' tab must be visible"
    );
    assert!(
        harness.query_by_label("Open command palette").is_none(),
        "TopBar duplicate chrome must be hidden when use_classic_ribbon=true"
    );
    assert!(
        harness.query_by_label("User mode selector").is_none(),
        "TopBar user mode combo must be hidden when use_classic_ribbon=true"
    );
    assert!(
        harness
            .query_by_label("Design workspace (Ctrl+1)")
            .is_none(),
        "WorkspaceRail must be hidden when use_classic_ribbon=true"
    );

    let texts: Vec<String> = all_rendered_texts(&harness)
        .into_iter()
        .map(|(t, _, _)| t)
        .collect();
    for caption in ["Initialize", "Coordinate", "Backup"] {
        assert!(
            texts.iter().any(|t| t == caption),
            "ClassicRibbon Start tab must render framed group caption '{caption}'"
        );
    }
}

#[test]
fn status_bar_renders_transient_msg_xyz_chips_and_cursor_below_runbar() {
    let mut harness = build_harness(
        AppConfig {
            theme: AppTheme::Dark,
            simulator_mode: true,
            ..AppConfig::default()
        },
        1400.0,
        900.0,
    );
    harness.state_mut().push_log("Status bar smoke test");
    harness.run_steps(2);

    let stop_rect = harness.get_by_label("Stop").rect();
    let below_runbar: Vec<(String, Rect)> = all_rendered_texts(&harness)
        .into_iter()
        .filter(|(_, r, _)| r.min.y >= stop_rect.max.y)
        .map(|(t, r, _)| (t, r))
        .collect();
    assert!(
        !below_runbar.is_empty(),
        "bottom StatusBar must be rendered strictly below RunBar (y >= {:.1})",
        stop_rect.max.y
    );

    let joined = below_runbar
        .iter()
        .map(|(t, _)| t.as_str())
        .collect::<Vec<_>>()
        .join(" | ");
    for token in ["X", "Y", "Z"] {
        assert!(
            joined.contains(token),
            "StatusBar must display {token} coordinate readout, got: {joined}"
        );
    }
    let lower = joined.to_ascii_lowercase();
    assert!(
        lower.contains("motion") || lower.contains("mc:"),
        "StatusBar must display motion state chip, got: {joined}"
    );
    assert!(
        lower.contains("follower") || lower.contains("zf:"),
        "StatusBar must display follower state chip, got: {joined}"
    );
    assert!(
        lower.contains("laser") || lower.contains("lf:"),
        "StatusBar must display laser source chip, got: {joined}"
    );
    assert!(
        lower.contains("cursor") || lower.contains("mm"),
        "StatusBar must display cursor XY coordinates with units, got: {joined}"
    );
    assert!(
        lower.contains("status bar smoke test") || lower.contains("ready"),
        "StatusBar must display transient status message, got: {joined}"
    );
}

#[test]
fn workspace_rail_hides_engineer_and_service_workspaces_in_operator_mode() {
    let mut harness = build_harness(
        AppConfig {
            theme: AppTheme::Dark,
            user_mode: UserMode::Engineer,
            ..AppConfig::default()
        },
        1400.0,
        900.0,
    );
    harness.state_mut().set_user_mode(UserMode::Operator);
    harness.run_steps(2);

    assert!(
        harness.query_by_label("Run workspace (Ctrl+4)").is_some(),
        "Run workspace must be visible in Operator mode"
    );
    for (ws, idx) in [
        (WorkspaceId::Design, 1),
        (WorkspaceId::Process, 2),
        (WorkspaceId::Nest, 3),
    ] {
        let lbl = format!("{} workspace (Ctrl+{idx})", ws.title());
        assert!(
            harness.query_by_label(&lbl).is_none(),
            "Operator mode must HIDE '{lbl}' from WorkspaceRail, not show it disabled"
        );
    }

    let lock_texts: Vec<String> = all_rendered_texts(&harness)
        .into_iter()
        .filter(|(t, r, _)| r.min.x < 90.0 && t.contains("LOCK"))
        .map(|(t, _, _)| t)
        .collect();
    assert!(
        lock_texts.is_empty(),
        "WorkspaceRail must never render 'LOCK' buttons: {lock_texts:?}"
    );
}

#[test]
fn ten_menus_have_exact_python_taxonomy_zero_duplicates_and_required_submenus() {
    let expected = [
        "File",
        "Edit",
        "View",
        "Draw",
        "Process",
        "Workspace",
        "Machine",
        "Tools",
        "Window",
        "Help",
    ];
    assert_eq!(
        MENU_NAMES, expected,
        "MENU_NAMES must match Python menu_spec.py taxonomy"
    );

    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    let mut duplicates = Vec::new();
    for menu in MENU_NAMES {
        for cmd in commands_catalog::commands_for_menu(menu) {
            if let Some(prev) = seen.insert(cmd.id.clone(), menu.to_string()) {
                duplicates.push(format!("{} in both '{prev}' and '{menu}'", cmd.id));
            }
        }
    }
    assert!(
        duplicates.is_empty(),
        "menus must place each command exactly once; found {} duplicates: {:?}",
        duplicates.len(),
        &duplicates[..duplicates.len().min(10)]
    );

    // Check Open Recent in File menu and Panels in Window menu
    let mut harness = build_harness(
        AppConfig {
            theme: AppTheme::Dark,
            user_mode: UserMode::Service,
            ..AppConfig::default()
        },
        1400.0,
        900.0,
    );
    harness.get_by_label("File").click();
    harness.run_steps(2);
    assert!(
        harness.query_by_label_contains("Open Recent").is_some(),
        "File menu must contain 'Open Recent' submenu"
    );
    harness.key_press(Key::Escape);
    harness.run_steps(1);

    harness.get_by_label("Window").click();
    harness.run_steps(2);
    assert!(
        harness.query_by_label_contains("Panels").is_some(),
        "Window menu must contain 'Panels' submenu"
    );
    harness.key_press(Key::Escape);
    harness.run_steps(1);

    harness.get_by_label("View").click();
    harness.run_steps(2);
    assert!(
        harness.query_by_label_contains("Appearance").is_some()
            || harness.query_by_label_contains("Theme").is_some(),
        "View menu must contain Appearance / Theme submenu with shell.theme_* items"
    );
}

#[test]
fn classic_ribbon_renders_all_12_tabs_file_corner_menu_and_split_dropdowns() {
    let tabs = ribbon_tabs();
    assert_eq!(tabs.len(), EXPECTED_RIBBON_TABS);

    let mut harness = build_harness(
        AppConfig {
            theme: AppTheme::Dark,
            use_classic_ribbon: true,
            user_mode: UserMode::Service,
            ..AppConfig::default()
        },
        1400.0,
        900.0,
    );

    // Verify File corner menu trigger exists in the ribbon band
    let start_rect = find_ribbon_tab(&harness, "Start")
        .expect("ClassicRibbon 'Start' tab missing")
        .rect();
    let ribbon_top_band = Rect::from_min_max(
        Pos2::new(0.0, start_rect.min.y - 8.0),
        Pos2::new(1400.0, start_rect.max.y + 8.0),
    );
    let has_file_corner = harness.query_all_by_role(egui::Role::Button).any(|n| {
        n.rect().intersects(ribbon_top_band)
            && n.accesskit_node()
                .label()
                .is_some_and(|l| l.starts_with("File"))
    });
    assert!(
        has_file_corner,
        "ClassicRibbon must render a 'File' corner menu trigger next to the tab strip"
    );

    // All 12 catalog tabs must be rendered and clickable, with split dropdowns where catalog specifies `.menu`
    for tab in &tabs {
        find_ribbon_tab(&harness, &tab.title)
            .unwrap_or_else(|| panic!("ClassicRibbon tab '{}' missing", tab.title))
            .click();
        harness.run_steps(2);

        let expected_dropdowns = tab.buttons.iter().filter(|b| !b.menu.is_empty()).count();
        if expected_dropdowns > 0 {
            let active_band = Rect::from_min_max(
                Pos2::new(0.0, start_rect.max.y),
                Pos2::new(1400.0, start_rect.max.y + 140.0),
            );
            let dropdown_count = harness
                .query_all_by_role(egui::Role::Button)
                .filter(|n| {
                    n.rect().intersects(active_band)
                        && n.accesskit_node().label().is_some_and(|l| {
                            l.contains('▾')
                                || l.contains('▼')
                                || l.to_ascii_lowercase().contains("more")
                        })
                })
                .count();
            assert!(
                dropdown_count >= expected_dropdowns,
                "ClassicRibbon tab '{}' expects {expected_dropdowns} split dropdown triggers, found {dropdown_count}",
                tab.title
            );
        }
    }
}

#[test]
fn fuzzy_command_palette_ranks_subsequence_matches_and_stars_recent_commands() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(
        AppConfig {
            theme: AppTheme::Dark,
            user_mode: UserMode::Service,
            data_dir: Some(dir.path().to_path_buf()),
            ..AppConfig::default()
        },
        1400.0,
        900.0,
    );

    // Open Command Palette via Ctrl+K
    harness.key_press_modifiers(Modifiers::CTRL, Key::K);
    harness.run_steps(2);
    assert!(harness.state().shell.palette.open);

    // Fuzzy subsequence "frm" (non-contiguous in "Frame"!)
    send_typed_text(&mut harness, "frm");
    let frame_texts: Vec<String> = all_rendered_texts(&harness)
        .into_iter()
        .map(|(t, _, _)| t)
        .collect();
    assert!(
        frame_texts
            .iter()
            .any(|t| t.to_ascii_lowercase().contains("frame")),
        "fuzzy palette query 'frm' must match 'Frame' / 'run.frame', got: {:?}",
        &frame_texts[..frame_texts.len().min(20)]
    );

    // Execute "kerf" via fuzzy query "krf"
    harness.state_mut().shell.palette.query.clear();
    harness.run_steps(1);
    send_typed_text(&mut harness, "krf");
    let krf_texts: Vec<String> = all_rendered_texts(&harness)
        .into_iter()
        .map(|(t, _, _)| t)
        .collect();
    assert!(
        krf_texts
            .iter()
            .any(|t| t.to_ascii_lowercase().contains("kerf")),
        "fuzzy palette query 'krf' must match Kerf commands"
    );

    // Execute "dxf" command and confirm recent persistence
    harness.state_mut().shell.palette.query = "app.dxf_modern".to_string();
    harness.run_steps(2);
    harness.key_press(Key::Enter);
    harness.run_steps(2);
    assert!(!harness.state().shell.palette.open);
    assert_eq!(
        harness.state().last_command_id.as_deref(),
        Some("app.dxf_modern")
    );

    let cfg_path = config_file_in_dir(dir.path())
        .expect("palette execution must persist recent commands to data_dir");
    let raw = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(
        raw.contains("app.dxf_modern"),
        "persisted config must contain recent command 'app.dxf_modern': {raw}"
    );
}

#[test]
fn shell_vertical_stack_ordering_and_narrow_adaptive_toolbar() {
    let harness = build_harness(
        AppConfig {
            theme: AppTheme::Dark,
            user_mode: UserMode::Engineer,
            use_classic_ribbon: false,
            ..AppConfig::default()
        },
        1400.0,
        900.0,
    );

    let menu_y = harness.get_by_label("File").rect().center().y;
    let topbar_y = harness
        .get_by_label("Open command palette")
        .rect()
        .center()
        .y;
    let banner_y = find_state_banner_label_rect(&harness)
        .expect("StateBanner label missing")
        .center()
        .y;
    let rail_y = harness
        .get_by_label("Design workspace (Ctrl+1)")
        .rect()
        .center()
        .y;
    let runbar_y = harness.get_by_label("Stop").rect().center().y;
    let status_y = all_rendered_texts(&harness)
        .into_iter()
        .filter(|(t, _, _)| t.contains("X") || t.to_ascii_lowercase().contains("motion"))
        .map(|(_, r, _)| r.center().y)
        .fold(0.0_f32, f32::max);

    assert!(
        menu_y < topbar_y,
        "MenuBar ({menu_y:.1}) must sit ABOVE TopBar ({topbar_y:.1})"
    );
    assert!(
        topbar_y < banner_y,
        "TopBar ({topbar_y:.1}) must sit ABOVE StateBanner ({banner_y:.1})"
    );
    assert!(
        banner_y < rail_y,
        "StateBanner ({banner_y:.1}) must sit ABOVE WorkspaceRail ({rail_y:.1})"
    );
    assert!(
        rail_y < runbar_y,
        "WorkspaceRail ({rail_y:.1}) must sit ABOVE RunBar ({runbar_y:.1})"
    );
    assert!(
        status_y > runbar_y,
        "StatusBar ({status_y:.1}) must sit BELOW RunBar ({runbar_y:.1})"
    );

    // Narrow half-screen 683x875 must keep Stop visible with zero horizontal overflow
    let narrow = build_harness(
        AppConfig {
            theme: AppTheme::Dark,
            user_mode: UserMode::Engineer,
            use_classic_ribbon: false,
            ..AppConfig::default()
        },
        683.0,
        875.0,
    );
    let stop_rect = narrow.get_by_label("Stop").rect();
    assert!(
        stop_rect.max.x <= 685.0,
        "RunBar Stop button overflowed 683px narrow viewport: max.x = {:.1}",
        stop_rect.max.x
    );
}

// =========================================================================
// 6. Non-Vacuous 350-Command Dispatch Audit
// =========================================================================

#[test]
fn all_350_catalog_commands_dispatch_without_generic_noop_stub() {
    let fixture = catalog_json();
    let arr = fixture["commands"].as_array().unwrap();
    assert_eq!(arr.len(), EXPECTED_COMMAND_COUNT);

    let dir = tempdir().unwrap();
    let mut app = RslaserApp::new(AppConfig {
        theme: AppTheme::Dark,
        user_mode: UserMode::Service,
        simulator_mode: true,
        data_dir: Some(dir.path().to_path_buf()),
        ..AppConfig::default()
    })
    .with_laser_off(true);

    let mut stubbed = Vec::new();
    let mut unknown = Vec::new();
    let mut rejected = Vec::new();

    for entry in arr {
        let id = entry["id"].as_str().unwrap();
        // Reset transient modal/state between commands so every command runs cleanly
        app.close_modal();
        app.safety.safety_state = SafetyState::Disarmed;

        let prev_len = app.log_lines().len();
        let prev_last = app.log_lines().last().cloned();
        let ok = app.dispatch_command(id);
        let after_lines = app.log_lines();
        let new_lines: Vec<String> = if after_lines.len() > prev_len {
            after_lines[prev_len..].to_vec()
        } else if after_lines.last() != prev_last.as_ref() {
            // Ring buffer capped at 200 lines: collect entries after the previous tail.
            after_lines
                .iter()
                .rev()
                .take_while(|line| Some(*line) != prev_last.as_ref())
                .cloned()
                .collect()
        } else {
            Vec::new()
        };

        if !ok {
            rejected.push(id.to_string());
        }
        if new_lines.iter().any(|l| l.contains("Unknown command:")) {
            unknown.push(id.to_string());
        }
        if new_lines.iter().any(|l| l.contains("Executed command: ")) {
            stubbed.push(id.to_string());
        }
    }

    assert!(unknown.is_empty(), "unknown catalog commands: {unknown:?}");
    assert!(
        rejected.is_empty(),
        "rejected in Service mode: {rejected:?}"
    );
    assert!(
        stubbed.is_empty(),
        "{} / 350 catalog commands fell through to generic no-op stub 'Executed command: ': {:?}",
        stubbed.len(),
        &stubbed[..stubbed.len().min(20)]
    );
}

#[test]
fn command_dispatch_respects_user_mode_gate_and_covers_every_catalog_prefix() {
    let fixture = catalog_json();
    let arr = fixture["commands"].as_array().unwrap();
    let mut prefixes = IndexSet::new();
    for entry in arr {
        let id = entry["id"].as_str().unwrap();
        if let Some((prefix, _)) = id.split_once('.') {
            prefixes.insert(prefix.to_string());
        }
    }
    assert!(
        prefixes.len() >= 40,
        "expected >= 40 distinct command prefixes in catalog, got {}",
        prefixes.len()
    );

    // Operator mode MUST be blocked from Engineer/Service commands
    let mut op_app = RslaserApp::new(AppConfig {
        user_mode: UserMode::Operator,
        simulator_mode: true,
        ..AppConfig::default()
    });
    for gated in ["craft.kerf", "nest.run", "machine.setup", "card.params"] {
        assert!(
            !op_app.dispatch_command(gated),
            "Operator mode must be denied '{gated}'"
        );
    }

    // Service mode dispatches one real handler per catalog prefix without hitting the stub
    let dir = tempdir().unwrap();
    let mut svc_app = RslaserApp::new(AppConfig {
        user_mode: UserMode::Service,
        simulator_mode: true,
        data_dir: Some(dir.path().to_path_buf()),
        ..AppConfig::default()
    })
    .with_laser_off(true);

    let mut stubbed_prefixes = Vec::new();
    for prefix in &prefixes {
        let sample_id = arr
            .iter()
            .filter_map(|e| e["id"].as_str())
            .find(|id| id.starts_with(&format!("{prefix}.")))
            .unwrap();
        svc_app.close_modal();
        svc_app.safety.safety_state = SafetyState::Disarmed;
        let prev_len = svc_app.log_lines().len();
        let prev_last = svc_app.log_lines().last().cloned();
        assert!(svc_app.dispatch_command(sample_id));
        let after_lines = svc_app.log_lines();
        let is_stub = if after_lines.len() > prev_len {
            after_lines[prev_len..]
                .iter()
                .any(|l| l.contains("Executed command: "))
        } else if after_lines.last() != prev_last.as_ref() {
            after_lines
                .iter()
                .rev()
                .take_while(|line| Some(*line) != prev_last.as_ref())
                .any(|l| l.contains("Executed command: "))
        } else {
            false
        };
        if is_stub {
            stubbed_prefixes.push(format!("{prefix} ({sample_id})"));
        }
    }
    assert!(
        stubbed_prefixes.is_empty(),
        "catalog prefixes still routed to generic no-op stub: {stubbed_prefixes:?}"
    );
}
