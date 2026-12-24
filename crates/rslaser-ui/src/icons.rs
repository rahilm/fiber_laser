//! Bundled 174 Tabler SVG icon loader, `usvg` + `tiny-skia` rasterizer, and
//! theme-aware semantic tinting cache stored on `egui::Context`.

use crate::workspaces::WorkspaceId;
use egui::load::SizedTexture;
use egui::{
    Color32, ColorImage, Context, CornerRadius, FontId, Id, Image, Rect, Response, Sense, Stroke,
    TextureHandle, TextureOptions, Ui, Vec2, WidgetText, pos2, vec2,
};
use indexmap::IndexMap;
use parking_lot::Mutex;
use std::sync::Arc;

/// All 174 bundled Tabler outline SVGs (embedded statically via `include_str!`).
pub const TABLER_SVGS: &[(&str, &str)] = &[
    (
        "activity",
        include_str!("../../../assets/ui/icons/tabler/activity.svg"),
    ),
    (
        "adjustments",
        include_str!("../../../assets/ui/icons/tabler/adjustments.svg"),
    ),
    (
        "adjustments-horizontal",
        include_str!("../../../assets/ui/icons/tabler/adjustments-horizontal.svg"),
    ),
    (
        "alert-triangle",
        include_str!("../../../assets/ui/icons/tabler/alert-triangle.svg"),
    ),
    (
        "angle",
        include_str!("../../../assets/ui/icons/tabler/angle.svg"),
    ),
    (
        "arrow-autofit-height",
        include_str!("../../../assets/ui/icons/tabler/arrow-autofit-height.svg"),
    ),
    (
        "arrow-back-up",
        include_str!("../../../assets/ui/icons/tabler/arrow-back-up.svg"),
    ),
    (
        "arrow-bar-right",
        include_str!("../../../assets/ui/icons/tabler/arrow-bar-right.svg"),
    ),
    (
        "arrow-bar-to-down",
        include_str!("../../../assets/ui/icons/tabler/arrow-bar-to-down.svg"),
    ),
    (
        "arrow-bar-to-up",
        include_str!("../../../assets/ui/icons/tabler/arrow-bar-to-up.svg"),
    ),
    (
        "arrow-down",
        include_str!("../../../assets/ui/icons/tabler/arrow-down.svg"),
    ),
    (
        "arrow-forward-up",
        include_str!("../../../assets/ui/icons/tabler/arrow-forward-up.svg"),
    ),
    (
        "arrow-left",
        include_str!("../../../assets/ui/icons/tabler/arrow-left.svg"),
    ),
    (
        "arrow-merge",
        include_str!("../../../assets/ui/icons/tabler/arrow-merge.svg"),
    ),
    (
        "arrow-narrow-right",
        include_str!("../../../assets/ui/icons/tabler/arrow-narrow-right.svg"),
    ),
    (
        "arrow-ramp-right",
        include_str!("../../../assets/ui/icons/tabler/arrow-ramp-right.svg"),
    ),
    (
        "arrow-right",
        include_str!("../../../assets/ui/icons/tabler/arrow-right.svg"),
    ),
    (
        "arrow-up",
        include_str!("../../../assets/ui/icons/tabler/arrow-up.svg"),
    ),
    (
        "arrows-exchange",
        include_str!("../../../assets/ui/icons/tabler/arrows-exchange.svg"),
    ),
    (
        "arrows-left-right",
        include_str!("../../../assets/ui/icons/tabler/arrows-left-right.svg"),
    ),
    (
        "arrows-maximize",
        include_str!("../../../assets/ui/icons/tabler/arrows-maximize.svg"),
    ),
    (
        "arrows-minimize",
        include_str!("../../../assets/ui/icons/tabler/arrows-minimize.svg"),
    ),
    (
        "arrows-move",
        include_str!("../../../assets/ui/icons/tabler/arrows-move.svg"),
    ),
    (
        "arrows-sort",
        include_str!("../../../assets/ui/icons/tabler/arrows-sort.svg"),
    ),
    (
        "arrows-split",
        include_str!("../../../assets/ui/icons/tabler/arrows-split.svg"),
    ),
    (
        "arrows-vertical",
        include_str!("../../../assets/ui/icons/tabler/arrows-vertical.svg"),
    ),
    (
        "bell-off",
        include_str!("../../../assets/ui/icons/tabler/bell-off.svg"),
    ),
    (
        "bolt",
        include_str!("../../../assets/ui/icons/tabler/bolt.svg"),
    ),
    (
        "bolt-off",
        include_str!("../../../assets/ui/icons/tabler/bolt-off.svg"),
    ),
    (
        "border-inner",
        include_str!("../../../assets/ui/icons/tabler/border-inner.svg"),
    ),
    (
        "border-outer",
        include_str!("../../../assets/ui/icons/tabler/border-outer.svg"),
    ),
    (
        "border-radius",
        include_str!("../../../assets/ui/icons/tabler/border-radius.svg"),
    ),
    (
        "brackets-contain",
        include_str!("../../../assets/ui/icons/tabler/brackets-contain.svg"),
    ),
    (
        "brush",
        include_str!("../../../assets/ui/icons/tabler/brush.svg"),
    ),
    (
        "building-bridge",
        include_str!("../../../assets/ui/icons/tabler/building-bridge.svg"),
    ),
    (
        "bulb",
        include_str!("../../../assets/ui/icons/tabler/bulb.svg"),
    ),
    (
        "chart-arcs",
        include_str!("../../../assets/ui/icons/tabler/chart-arcs.svg"),
    ),
    (
        "chart-arcs-3",
        include_str!("../../../assets/ui/icons/tabler/chart-arcs-3.svg"),
    ),
    (
        "chart-line",
        include_str!("../../../assets/ui/icons/tabler/chart-line.svg"),
    ),
    (
        "checks",
        include_str!("../../../assets/ui/icons/tabler/checks.svg"),
    ),
    (
        "circle",
        include_str!("../../../assets/ui/icons/tabler/circle.svg"),
    ),
    (
        "circle-check",
        include_str!("../../../assets/ui/icons/tabler/circle-check.svg"),
    ),
    (
        "circle-dashed",
        include_str!("../../../assets/ui/icons/tabler/circle-dashed.svg"),
    ),
    (
        "circle-dot",
        include_str!("../../../assets/ui/icons/tabler/circle-dot.svg"),
    ),
    (
        "circle-dotted",
        include_str!("../../../assets/ui/icons/tabler/circle-dotted.svg"),
    ),
    (
        "circle-minus",
        include_str!("../../../assets/ui/icons/tabler/circle-minus.svg"),
    ),
    (
        "circle-plus",
        include_str!("../../../assets/ui/icons/tabler/circle-plus.svg"),
    ),
    (
        "circle-x",
        include_str!("../../../assets/ui/icons/tabler/circle-x.svg"),
    ),
    (
        "circles",
        include_str!("../../../assets/ui/icons/tabler/circles.svg"),
    ),
    (
        "clipboard-check",
        include_str!("../../../assets/ui/icons/tabler/clipboard-check.svg"),
    ),
    (
        "clipboard-list",
        include_str!("../../../assets/ui/icons/tabler/clipboard-list.svg"),
    ),
    (
        "copy",
        include_str!("../../../assets/ui/icons/tabler/copy.svg"),
    ),
    (
        "cpu",
        include_str!("../../../assets/ui/icons/tabler/cpu.svg"),
    ),
    (
        "cpu-2",
        include_str!("../../../assets/ui/icons/tabler/cpu-2.svg"),
    ),
    (
        "crosshair",
        include_str!("../../../assets/ui/icons/tabler/crosshair.svg"),
    ),
    (
        "current-location",
        include_str!("../../../assets/ui/icons/tabler/current-location.svg"),
    ),
    (
        "cut",
        include_str!("../../../assets/ui/icons/tabler/cut.svg"),
    ),
    (
        "database-export",
        include_str!("../../../assets/ui/icons/tabler/database-export.svg"),
    ),
    (
        "database-import",
        include_str!("../../../assets/ui/icons/tabler/database-import.svg"),
    ),
    (
        "device-desktop",
        include_str!("../../../assets/ui/icons/tabler/device-desktop.svg"),
    ),
    (
        "device-floppy",
        include_str!("../../../assets/ui/icons/tabler/device-floppy.svg"),
    ),
    (
        "device-remote",
        include_str!("../../../assets/ui/icons/tabler/device-remote.svg"),
    ),
    (
        "dimensions",
        include_str!("../../../assets/ui/icons/tabler/dimensions.svg"),
    ),
    (
        "eraser",
        include_str!("../../../assets/ui/icons/tabler/eraser.svg"),
    ),
    (
        "file-code",
        include_str!("../../../assets/ui/icons/tabler/file-code.svg"),
    ),
    (
        "file-export",
        include_str!("../../../assets/ui/icons/tabler/file-export.svg"),
    ),
    (
        "file-import",
        include_str!("../../../assets/ui/icons/tabler/file-import.svg"),
    ),
    (
        "file-pencil",
        include_str!("../../../assets/ui/icons/tabler/file-pencil.svg"),
    ),
    (
        "file-plus",
        include_str!("../../../assets/ui/icons/tabler/file-plus.svg"),
    ),
    (
        "file-text",
        include_str!("../../../assets/ui/icons/tabler/file-text.svg"),
    ),
    (
        "flag",
        include_str!("../../../assets/ui/icons/tabler/flag.svg"),
    ),
    (
        "flame",
        include_str!("../../../assets/ui/icons/tabler/flame.svg"),
    ),
    (
        "flare",
        include_str!("../../../assets/ui/icons/tabler/flare.svg"),
    ),
    (
        "flip-horizontal",
        include_str!("../../../assets/ui/icons/tabler/flip-horizontal.svg"),
    ),
    (
        "flip-vertical",
        include_str!("../../../assets/ui/icons/tabler/flip-vertical.svg"),
    ),
    (
        "focus",
        include_str!("../../../assets/ui/icons/tabler/focus.svg"),
    ),
    (
        "focus-2",
        include_str!("../../../assets/ui/icons/tabler/focus-2.svg"),
    ),
    (
        "focus-centered",
        include_str!("../../../assets/ui/icons/tabler/focus-centered.svg"),
    ),
    (
        "folder",
        include_str!("../../../assets/ui/icons/tabler/folder.svg"),
    ),
    (
        "folder-open",
        include_str!("../../../assets/ui/icons/tabler/folder-open.svg"),
    ),
    (
        "frame",
        include_str!("../../../assets/ui/icons/tabler/frame.svg"),
    ),
    (
        "gauge",
        include_str!("../../../assets/ui/icons/tabler/gauge.svg"),
    ),
    (
        "grid-pattern",
        include_str!("../../../assets/ui/icons/tabler/grid-pattern.svg"),
    ),
    (
        "hand-click",
        include_str!("../../../assets/ui/icons/tabler/hand-click.svg"),
    ),
    (
        "help-circle",
        include_str!("../../../assets/ui/icons/tabler/help-circle.svg"),
    ),
    (
        "hexagon",
        include_str!("../../../assets/ui/icons/tabler/hexagon.svg"),
    ),
    (
        "highlight",
        include_str!("../../../assets/ui/icons/tabler/highlight.svg"),
    ),
    (
        "home",
        include_str!("../../../assets/ui/icons/tabler/home.svg"),
    ),
    (
        "home-2",
        include_str!("../../../assets/ui/icons/tabler/home-2.svg"),
    ),
    (
        "home-dot",
        include_str!("../../../assets/ui/icons/tabler/home-dot.svg"),
    ),
    (
        "home-question",
        include_str!("../../../assets/ui/icons/tabler/home-question.svg"),
    ),
    (
        "info-circle",
        include_str!("../../../assets/ui/icons/tabler/info-circle.svg"),
    ),
    (
        "language",
        include_str!("../../../assets/ui/icons/tabler/language.svg"),
    ),
    (
        "layout-align-bottom",
        include_str!("../../../assets/ui/icons/tabler/layout-align-bottom.svg"),
    ),
    (
        "layout-align-center",
        include_str!("../../../assets/ui/icons/tabler/layout-align-center.svg"),
    ),
    (
        "layout-align-left",
        include_str!("../../../assets/ui/icons/tabler/layout-align-left.svg"),
    ),
    (
        "layout-align-middle",
        include_str!("../../../assets/ui/icons/tabler/layout-align-middle.svg"),
    ),
    (
        "layout-align-right",
        include_str!("../../../assets/ui/icons/tabler/layout-align-right.svg"),
    ),
    (
        "layout-align-top",
        include_str!("../../../assets/ui/icons/tabler/layout-align-top.svg"),
    ),
    (
        "layout-board-split",
        include_str!("../../../assets/ui/icons/tabler/layout-board-split.svg"),
    ),
    (
        "layout-columns",
        include_str!("../../../assets/ui/icons/tabler/layout-columns.svg"),
    ),
    (
        "layout-dashboard",
        include_str!("../../../assets/ui/icons/tabler/layout-dashboard.svg"),
    ),
    (
        "layout-grid",
        include_str!("../../../assets/ui/icons/tabler/layout-grid.svg"),
    ),
    (
        "letter-case",
        include_str!("../../../assets/ui/icons/tabler/letter-case.svg"),
    ),
    (
        "letter-x",
        include_str!("../../../assets/ui/icons/tabler/letter-x.svg"),
    ),
    (
        "letter-y",
        include_str!("../../../assets/ui/icons/tabler/letter-y.svg"),
    ),
    (
        "line",
        include_str!("../../../assets/ui/icons/tabler/line.svg"),
    ),
    (
        "line-dashed",
        include_str!("../../../assets/ui/icons/tabler/line-dashed.svg"),
    ),
    (
        "link",
        include_str!("../../../assets/ui/icons/tabler/link.svg"),
    ),
    (
        "list-numbers",
        include_str!("../../../assets/ui/icons/tabler/list-numbers.svg"),
    ),
    (
        "logout",
        include_str!("../../../assets/ui/icons/tabler/logout.svg"),
    ),
    (
        "map-pin",
        include_str!("../../../assets/ui/icons/tabler/map-pin.svg"),
    ),
    (
        "map-pin-plus",
        include_str!("../../../assets/ui/icons/tabler/map-pin-plus.svg"),
    ),
    (
        "network",
        include_str!("../../../assets/ui/icons/tabler/network.svg"),
    ),
    (
        "oval",
        include_str!("../../../assets/ui/icons/tabler/oval.svg"),
    ),
    (
        "pencil",
        include_str!("../../../assets/ui/icons/tabler/pencil.svg"),
    ),
    (
        "photo",
        include_str!("../../../assets/ui/icons/tabler/photo.svg"),
    ),
    (
        "player-pause",
        include_str!("../../../assets/ui/icons/tabler/player-pause.svg"),
    ),
    (
        "player-play",
        include_str!("../../../assets/ui/icons/tabler/player-play.svg"),
    ),
    (
        "player-skip-back",
        include_str!("../../../assets/ui/icons/tabler/player-skip-back.svg"),
    ),
    (
        "player-skip-forward",
        include_str!("../../../assets/ui/icons/tabler/player-skip-forward.svg"),
    ),
    (
        "player-stop",
        include_str!("../../../assets/ui/icons/tabler/player-stop.svg"),
    ),
    (
        "plug-connected",
        include_str!("../../../assets/ui/icons/tabler/plug-connected.svg"),
    ),
    (
        "plug-connected-x",
        include_str!("../../../assets/ui/icons/tabler/plug-connected-x.svg"),
    ),
    (
        "plus",
        include_str!("../../../assets/ui/icons/tabler/plus.svg"),
    ),
    (
        "point",
        include_str!("../../../assets/ui/icons/tabler/point.svg"),
    ),
    (
        "pointer",
        include_str!("../../../assets/ui/icons/tabler/pointer.svg"),
    ),
    (
        "puzzle",
        include_str!("../../../assets/ui/icons/tabler/puzzle.svg"),
    ),
    (
        "qrcode",
        include_str!("../../../assets/ui/icons/tabler/qrcode.svg"),
    ),
    (
        "radar-2",
        include_str!("../../../assets/ui/icons/tabler/radar-2.svg"),
    ),
    (
        "refresh",
        include_str!("../../../assets/ui/icons/tabler/refresh.svg"),
    ),
    (
        "report",
        include_str!("../../../assets/ui/icons/tabler/report.svg"),
    ),
    (
        "report-analytics",
        include_str!("../../../assets/ui/icons/tabler/report-analytics.svg"),
    ),
    (
        "resize",
        include_str!("../../../assets/ui/icons/tabler/resize.svg"),
    ),
    (
        "restore",
        include_str!("../../../assets/ui/icons/tabler/restore.svg"),
    ),
    (
        "rotate",
        include_str!("../../../assets/ui/icons/tabler/rotate.svg"),
    ),
    (
        "rotate-clockwise",
        include_str!("../../../assets/ui/icons/tabler/rotate-clockwise.svg"),
    ),
    (
        "rotate-dot",
        include_str!("../../../assets/ui/icons/tabler/rotate-dot.svg"),
    ),
    (
        "route",
        include_str!("../../../assets/ui/icons/tabler/route.svg"),
    ),
    (
        "ruler-measure",
        include_str!("../../../assets/ui/icons/tabler/ruler-measure.svg"),
    ),
    (
        "scan",
        include_str!("../../../assets/ui/icons/tabler/scan.svg"),
    ),
    (
        "select-all",
        include_str!("../../../assets/ui/icons/tabler/select-all.svg"),
    ),
    (
        "settings",
        include_str!("../../../assets/ui/icons/tabler/settings.svg"),
    ),
    (
        "settings-cog",
        include_str!("../../../assets/ui/icons/tabler/settings-cog.svg"),
    ),
    (
        "slice",
        include_str!("../../../assets/ui/icons/tabler/slice.svg"),
    ),
    (
        "snowflake",
        include_str!("../../../assets/ui/icons/tabler/snowflake.svg"),
    ),
    (
        "sparkles",
        include_str!("../../../assets/ui/icons/tabler/sparkles.svg"),
    ),
    (
        "square",
        include_str!("../../../assets/ui/icons/tabler/square.svg"),
    ),
    (
        "square-plus",
        include_str!("../../../assets/ui/icons/tabler/square-plus.svg"),
    ),
    (
        "square-rounded",
        include_str!("../../../assets/ui/icons/tabler/square-rounded.svg"),
    ),
    (
        "stack-2",
        include_str!("../../../assets/ui/icons/tabler/stack-2.svg"),
    ),
    (
        "star",
        include_str!("../../../assets/ui/icons/tabler/star.svg"),
    ),
    (
        "steering-wheel",
        include_str!("../../../assets/ui/icons/tabler/steering-wheel.svg"),
    ),
    (
        "text-resize",
        include_str!("../../../assets/ui/icons/tabler/text-resize.svg"),
    ),
    (
        "texture",
        include_str!("../../../assets/ui/icons/tabler/texture.svg"),
    ),
    (
        "timeline",
        include_str!("../../../assets/ui/icons/tabler/timeline.svg"),
    ),
    (
        "toggle-left",
        include_str!("../../../assets/ui/icons/tabler/toggle-left.svg"),
    ),
    (
        "tool",
        include_str!("../../../assets/ui/icons/tabler/tool.svg"),
    ),
    (
        "transfer-in",
        include_str!("../../../assets/ui/icons/tabler/transfer-in.svg"),
    ),
    (
        "trash",
        include_str!("../../../assets/ui/icons/tabler/trash.svg"),
    ),
    (
        "triangle",
        include_str!("../../../assets/ui/icons/tabler/triangle.svg"),
    ),
    (
        "truck-loading",
        include_str!("../../../assets/ui/icons/tabler/truck-loading.svg"),
    ),
    (
        "typography",
        include_str!("../../../assets/ui/icons/tabler/typography.svg"),
    ),
    (
        "unlink",
        include_str!("../../../assets/ui/icons/tabler/unlink.svg"),
    ),
    (
        "upload",
        include_str!("../../../assets/ui/icons/tabler/upload.svg"),
    ),
    (
        "vector",
        include_str!("../../../assets/ui/icons/tabler/vector.svg"),
    ),
    (
        "vector-spline",
        include_str!("../../../assets/ui/icons/tabler/vector-spline.svg"),
    ),
    (
        "wand",
        include_str!("../../../assets/ui/icons/tabler/wand.svg"),
    ),
    (
        "wave-sine",
        include_str!("../../../assets/ui/icons/tabler/wave-sine.svg"),
    ),
    (
        "wave-square",
        include_str!("../../../assets/ui/icons/tabler/wave-square.svg"),
    ),
    (
        "wind",
        include_str!("../../../assets/ui/icons/tabler/wind.svg"),
    ),
    (
        "zoom-in",
        include_str!("../../../assets/ui/icons/tabler/zoom-in.svg"),
    ),
    (
        "zoom-out",
        include_str!("../../../assets/ui/icons/tabler/zoom-out.svg"),
    ),
    (
        "zoom-reset",
        include_str!("../../../assets/ui/icons/tabler/zoom-reset.svg"),
    ),
];

/// Verbatim port of Python `rslaser/ui/icons.py` `COMMAND_ICONS` (221 entries).
pub const COMMAND_ICONS: &[(&str, &str)] = &[
    // file / application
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
    // machine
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
    // view / edit / select / show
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
    // transforms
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
    // process (craft)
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
    // sort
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
    // tools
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
    // draw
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
    // system analysis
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
    // advanced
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
    // nest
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
    // CAM+ / Devices / card extensions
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
    // control panel / jog pad
    ("jog_Y+", "arrow-up"),
    ("jog_Y-", "arrow-down"),
    ("jog_X-", "arrow-left"),
    ("jog_X+", "arrow-right"),
    ("jog_Z+", "arrow-bar-to-up"),
    ("jog_Z-", "arrow-bar-to-down"),
    ("jog_zero", "focus-centered"),
    ("jog_home_z", "home"),
    // preview scrubber
    ("preview_prev_contour", "player-skip-back"),
    ("preview_next_contour", "player-skip-forward"),
    // run controls
    ("run.start", "player-play"),
    ("run.pause", "player-pause"),
    ("run.stop", "player-stop"),
];

/// Verbatim port of Python `rslaser/ui/icons.py` `COMMAND_COLORS` (4 entries).
pub const COMMAND_COLORS: &[(&str, &str)] = &[
    ("run.start", "success"),
    ("run.pause", "warning"),
    ("run.stop", "danger"),
    ("card.alarms", "warning"),
];

/// Verbatim port of Python `rslaser/ui/icons.py` `STATE_ICONS` (16 entries).
pub const STATE_ICONS: &[(&str, &str)] = &[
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

/// Verbatim port of Python `rslaser/ui/icons.py` `STATUS_ICONS` (8 entries): `(status, icon, role)`.
pub const STATUS_ICONS: &[(&str, &str, &str)] = &[
    ("pass", "circle-check", "success"),
    ("done", "circle-check", "success"),
    ("warn", "alert-triangle", "warning"),
    ("fail", "circle-x", "danger"),
    ("skipped", "circle-minus", "muted"),
    ("todo", "circle-dashed", "muted"),
    ("current", "arrow-right", "accent"),
    ("fixable", "circle-check", "success"),
];

/// Workspace rail Tabler icon names matching Python `workspace_host.py`.
pub const RAIL_ICONS: &[&str] = &[
    "pencil",
    "adjustments",
    "layout-board-split",
    "player-play",
    "report-analytics",
    "tool",
];

/// RunBar action Tabler icon names.
pub const RUNBAR_ICONS: &[&str] = &[
    "player-play",
    "player-pause",
    "player-stop",
    "frame",
    "route",
    "bolt-off",
];

/// Lookup embedded Tabler SVG XML source by stem name (e.g. `"player-play"`).
pub fn svg_source(name: &str) -> Option<&'static str> {
    TABLER_SVGS
        .binary_search_by_key(&name, |(k, _)| k)
        .ok()
        .map(|idx| TABLER_SVGS[idx].1)
}

pub fn has_icon(name: &str) -> bool {
    svg_source(name).is_some()
}

pub fn command_icon_name(cmd: &str) -> Option<&'static str> {
    if let Some((_, name)) = COMMAND_ICONS.iter().find(|(c, _)| *c == cmd) {
        return Some(*name);
    }
    match cmd {
        "run.dry_run" => Some("route"),
        "run.frame" => Some("frame"),
        "run.hold" => Some("player-pause"),
        "run.arm" => Some("bolt"),
        "run.disarm" => Some("bolt-off"),
        "run.simulate" => Some("device-desktop"),
        "run.start_selection" => Some("player-play"),
        "run.cut_remaining" => Some("player-skip-forward"),
        "shell.palette" => Some("zoom-in"),
        "shell.classic_ribbon" => Some("layout-dashboard"),
        "shell.theme_light"
        | "shell.theme_dark"
        | "shell.theme_high_contrast"
        | "shell.theme_system" => Some("bulb"),
        "workspace.design" => Some("pencil"),
        "workspace.process" => Some("adjustments"),
        "workspace.nest" => Some("layout-board-split"),
        "workspace.run" => Some("player-play"),
        "workspace.report" => Some("report-analytics"),
        "workspace.machine" => Some("tool"),
        "app.plugin_manager" | "app.plugins" => Some("puzzle"),
        "app.netcheck" => Some("activity"),
        "app.profile" => Some("settings-cog"),
        "app.dxf_modern" => Some("file-import"),
        "practice.open" => Some("help-circle"),
        "props.show" => Some("adjustments-horizontal"),
        "process.show" => Some("adjustments"),
        "process.library" => Some("clipboard-list"),
        "process.apply" => Some("checks"),
        "process.rates" => Some("chart-line"),
        "preview.play" => Some("player-play"),
        "preview.clear" => Some("eraser"),
        "diag.bundle" => Some("file-export"),
        "diag.work_report_all" => Some("report-analytics"),
        "craft.kerf_set" => Some("brackets-contain"),
        "craft.kerf_clipper" => Some("brackets-contain"),
        "craft.chamfer_manual" => Some("border-radius"),
        "cam.lead_place" => Some("arrow-ramp-right"),
        "cam.lead_check" => Some("checks"),
        "cam.lead_fix" => Some("wand"),
        "cam.tip_check" => Some("alert-triangle"),
        "cam.tip_fix" => Some("wand"),
        "edit.cut" => Some("cut"),
        "edit.copy" => Some("copy"),
        "edit.paste" => Some("clipboard-list"),
        "edit.delete" => Some("trash"),
        "file.open_project" => Some("folder-open"),
        "file.save_project" => Some("device-floppy"),
        "file.export_chf" => Some("file-export"),
        "machine.setup" => Some("settings-cog"),
        "machine.workspace" => Some("tool"),
        "machine.safety_io" => Some("alert-triangle"),
        "queue.add_current" => Some("plus"),
        "queue.confirm_sheet" => Some("circle-check"),
        "orders.add_files" | "orders.import_csv" => Some("file-import"),
        "orders.template" => Some("file-export"),
        "orders.to_nest" => Some("layout-board-split"),
        "labels.part_labels" | "labels.remnant_labels" | "labels.job_tickets" => Some("file-text"),
        "labels.etch_part_ids" => Some("typography"),
        "labels.remove_marking" => Some("eraser"),
        "api.settings" | "api.toggle" => Some("network"),
        "notify.settings" | "notify.test" => Some("bell-off"),
        "window.minimize" | "window.zoom" | "window.fullscreen" => Some("arrows-maximize"),
        "window.close" => Some("circle-x"),
        "shell.docs" => Some("file-text"),
        "shell.shortcuts" => Some("help-circle"),
        "shell.welcome" => Some("info-circle"),
        "shell.reset_layout" => Some("refresh"),
        "app.check_updates" => Some("upload"),
        _ => None,
    }
}

pub fn command_color_role(cmd: &str) -> Option<&'static str> {
    COMMAND_COLORS
        .iter()
        .find(|(c, _)| *c == cmd)
        .map(|(_, role)| *role)
}

pub fn state_icon_name(state: &str) -> Option<&'static str> {
    STATE_ICONS
        .iter()
        .find(|(s, _)| *s == state)
        .map(|(_, name)| *name)
}

pub fn status_icon_spec(status: &str) -> (&'static str, &'static str) {
    STATUS_ICONS
        .iter()
        .find(|(s, _, _)| *s == status)
        .map(|(_, name, role)| (*name, *role))
        .unwrap_or(("circle-dashed", "muted"))
}

pub const fn workspace_icon_name(ws: WorkspaceId) -> &'static str {
    match ws {
        WorkspaceId::Design => "pencil",
        WorkspaceId::Process => "adjustments",
        WorkspaceId::Nest => "layout-board-split",
        WorkspaceId::Run => "player-play",
        WorkspaceId::Report => "report-analytics",
        WorkspaceId::Machine => "tool",
    }
}

/// Cache key: `(icon_name, pixel_size, light_stroke_for_large_icon)`.
type CacheKey = (String, u32, bool);

#[derive(Clone, Default)]
pub struct IconCache {
    inner: Arc<Mutex<IndexMap<CacheKey, TextureHandle>>>,
}

fn cache_id() -> Id {
    Id::unique("rslaser_tabler_icon_cache")
}

fn get_or_insert_cache(ctx: &Context) -> IconCache {
    ctx.data_mut(|d| {
        if let Some(existing) = d.get_temp::<IconCache>(cache_id()) {
            existing
        } else {
            let fresh = IconCache::default();
            d.insert_temp(cache_id(), fresh.clone());
            fresh
        }
    })
}

/// Rasterize an SVG icon string onto a white premultiplied `tiny_skia::Pixmap`.
/// When `light_stroke` is `true` (logical size `>= 28.0`), Tabler's `stroke-width="2"`
/// is thinned to `1.6` to match Python `SvgIconEngine`.
pub fn rasterize_svg_white(svg: &str, px: u32, light_stroke: bool) -> Option<ColorImage> {
    let px = px.max(1);
    let mut prepared = svg.replace("currentColor", "#ffffff");
    if light_stroke {
        prepared = prepared.replace("stroke-width=\"2\"", "stroke-width=\"1.6\"");
    }
    let tree = usvg::Tree::from_str(
        &prepared,
        &usvg::Options::default(),
        &usvg::Resolvers::default(),
    )
    .ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(px, px)?;
    let tw = tree.size().width().max(1.0);
    let th = tree.size().height().max(1.0);
    let sx = (px as f32) / tw;
    let sy = (px as f32) / th;
    let scale = sx.min(sy);
    let ox = ((px as f32) - tw * scale) * 0.5;
    let oy = ((px as f32) - th * scale) * 0.5;

    fn paint_group(
        group: &usvg::Group,
        scale: f32,
        ox: f32,
        oy: f32,
        pixmap: &mut tiny_skia::Pixmap,
    ) {
        for node in group.children() {
            match node {
                usvg::Node::Group(g) => paint_group(g, scale, ox, oy, pixmap),
                usvg::Node::Path(p) => {
                    if !p.is_visible() {
                        continue;
                    }
                    let mut pb = tiny_skia::PathBuilder::new();
                    let tf = p.abs_transform();
                    let map = |pt: usvg::tiny_skia_path::Point| {
                        let x = (tf.sx * pt.x + tf.kx * pt.y) + tf.tx;
                        let y = (tf.ky * pt.x + tf.sy * pt.y) + tf.ty;
                        (x * scale + ox, y * scale + oy)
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
                    paint.anti_alias = true;
                    if let Some(fill) = p.fill() {
                        let alpha = (fill.opacity().get().clamp(0.0, 1.0) * 255.0)
                            .round_ties_even()
                            .clamp(0.0, 255.0) as u8;
                        if alpha > 0 {
                            paint.set_color_rgba8(255, 255, 255, alpha);
                            let rule = match fill.rule() {
                                usvg::FillRule::NonZero => tiny_skia::FillRule::Winding,
                                usvg::FillRule::EvenOdd => tiny_skia::FillRule::EvenOdd,
                            };
                            pixmap.fill_path(
                                &path,
                                &paint,
                                rule,
                                tiny_skia::Transform::identity(),
                                None,
                            );
                        }
                    }
                    if let Some(st) = p.stroke() {
                        let alpha = (st.opacity().get().clamp(0.0, 1.0) * 255.0)
                            .round_ties_even()
                            .clamp(0.0, 255.0) as u8;
                        if alpha > 0 {
                            paint.set_color_rgba8(255, 255, 255, alpha);
                            let line_cap = match st.linecap() {
                                usvg::LineCap::Butt => tiny_skia::LineCap::Butt,
                                usvg::LineCap::Round => tiny_skia::LineCap::Round,
                                usvg::LineCap::Square => tiny_skia::LineCap::Square,
                            };
                            let line_join = match st.linejoin() {
                                usvg::LineJoin::Miter | usvg::LineJoin::MiterClip => {
                                    tiny_skia::LineJoin::Miter
                                }
                                usvg::LineJoin::Round => tiny_skia::LineJoin::Round,
                                usvg::LineJoin::Bevel => tiny_skia::LineJoin::Bevel,
                            };
                            let stroke = tiny_skia::Stroke {
                                width: (st.width().get() * scale).max(0.5),
                                line_cap,
                                line_join,
                                miter_limit: st.miterlimit().get(),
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
                }
                _ => {}
            }
        }
    }

    paint_group(tree.root(), scale, ox, oy, &mut pixmap);
    Some(ColorImage::from_rgba_premultiplied(
        [px as usize, px as usize],
        pixmap.data(),
    ))
}

/// Retrieve (or rasterize & cache) a white-alpha `TextureHandle` for `name` at `logical_size`.
pub fn icon_texture(ctx: &Context, name: &str, logical_size: f32) -> Option<TextureHandle> {
    let svg = svg_source(name)?;
    let ppp = ctx.pixels_per_point().max(1.0);
    let px = (f64::from(logical_size) * f64::from(ppp))
        .round_ties_even()
        .max(1.0) as u32;
    let light_stroke = logical_size >= 28.0;
    let key = (name.to_string(), px, light_stroke);
    let cache = get_or_insert_cache(ctx);
    {
        let guard = cache.inner.lock();
        if let Some(handle) = guard.get(&key) {
            return Some(handle.clone());
        }
    }
    let img = rasterize_svg_white(svg, px, light_stroke)?;
    let tex_name = format!(
        "tabler_{name}_{px}{}",
        if light_stroke { "_thin" } else { "" }
    );
    let handle = ctx.load_texture(tex_name, img, TextureOptions::LINEAR);
    let mut guard = cache.inner.lock();
    guard.insert(key, handle.clone());
    Some(handle)
}

/// Build a tinted `egui::Image` for a bundled Tabler icon.
pub fn icon_image(
    ctx: &Context,
    name: &str,
    logical_size: f32,
    tint: Color32,
) -> Option<Image<'static>> {
    let tex = icon_texture(ctx, name, logical_size)?;
    Some(
        Image::from_texture(SizedTexture::new(
            tex.id(),
            vec2(logical_size, logical_size),
        ))
        .fit_to_exact_size(vec2(logical_size, logical_size))
        .tint(tint),
    )
}

/// Paint a Tabler SVG icon at the given exact `rect` on an `egui::Painter`.
pub fn paint_icon_at(
    ctx: &Context,
    painter: &egui::Painter,
    rect: Rect,
    name: &str,
    tint: Color32,
) -> bool {
    let logical_size = rect.width().min(rect.height()).max(1.0);
    let Some(tex) = icon_texture(ctx, name, logical_size) else {
        return false;
    };
    painter.image(
        tex.id(),
        rect,
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        tint,
    );
    true
}

/// Add an inline Tabler SVG icon widget into `ui`.
pub fn show_icon(ui: &mut Ui, name: &str, logical_size: f32, tint: Color32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(logical_size, logical_size), Sense::hover());
    if ui.is_rect_visible(rect) {
        paint_icon_at(ui.ctx(), ui.painter(), rect, name, tint);
    }
    resp
}

/// Render a button containing a crisp Tabler SVG icon beside a text label.
#[allow(clippy::too_many_arguments)]
pub fn icon_text_button(
    ui: &mut Ui,
    icon_name: &str,
    icon_size: f32,
    label: impl Into<WidgetText>,
    icon_tint: Color32,
    min_size: Vec2,
    fill: Option<Color32>,
    stroke: Option<Stroke>,
    selected: bool,
) -> Response {
    let widget_text: WidgetText = label.into();
    let label_str = widget_text.text().to_string();
    let text_font = FontId::proportional(13.0);
    let galley = widget_text.into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        text_font,
    );
    let gap = if label_str.is_empty() { 0.0 } else { 6.0 };
    let pad = ui.spacing().button_padding;
    let content_w = icon_size + gap + galley.size().x;
    let content_h = icon_size.max(galley.size().y);
    let desired = vec2(
        (content_w + pad.x * 2.0).max(min_size.x),
        (content_h + pad.y * 2.0).max(min_size.y),
    );
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    let enabled = ui.is_enabled();
    resp.widget_info(move || {
        egui::WidgetInfo::labeled(egui::Role::Button, enabled, label_str.clone())
    });
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact_selectable(&resp, selected);
        let bg_fill = fill.unwrap_or(visuals.bg_fill);
        let bg_stroke = stroke.unwrap_or(visuals.bg_stroke);
        ui.painter().rect(
            rect.expand(visuals.expansion),
            visuals.corner_radius,
            bg_fill,
            bg_stroke,
            egui::StrokeKind::Inside,
        );
        let start_x = rect.center().x - content_w * 0.5;
        let icon_rect = Rect::from_center_size(
            pos2(start_x + icon_size * 0.5, rect.center().y),
            vec2(icon_size, icon_size),
        );
        let tint = if ui.is_enabled() {
            icon_tint
        } else {
            icon_tint.gamma_multiply(0.45)
        };
        paint_icon_at(ui.ctx(), ui.painter(), icon_rect, icon_name, tint);
        if !galley.is_empty() {
            let text_pos = pos2(
                start_x + icon_size + gap,
                rect.center().y - galley.size().y * 0.5,
            );
            ui.painter().galley(text_pos, galley, visuals.text_color());
        }
    }
    resp
}

/// Render a left-aligned menu/popup row with a flush-left `20px` icon gutter, label, and
/// right-aligned monospace shortcut.
#[allow(clippy::too_many_arguments)]
pub fn menu_row_button(
    ui: &mut Ui,
    icon_name: &str,
    icon_size: f32,
    label: &str,
    shortcut: &str,
    icon_tint: Color32,
    min_width: f32,
    selected: bool,
) -> Response {
    let text_font = FontId::proportional(13.0);
    let label_g =
        ui.painter()
            .layout_no_wrap(label.to_string(), text_font, ui.visuals().text_color());
    let shortcut_font = FontId::monospace(11.0);
    let sc_color = ui.visuals().weak_text_color();
    let sc_g = if shortcut.is_empty() {
        None
    } else {
        Some(
            ui.painter()
                .layout_no_wrap(shortcut.to_string(), shortcut_font, sc_color),
        )
    };
    let gutter_w = 20.0_f32;
    let left_pad = 6.0_f32;
    let icon_gap = 6.0_f32;
    let sc_gap = if sc_g.is_some() { 20.0 } else { 0.0 };
    let sc_w = sc_g.as_ref().map(|g| g.size().x).unwrap_or(0.0);
    let right_pad = 8.0_f32;
    let content_w = left_pad + gutter_w + icon_gap + label_g.size().x + sc_gap + sc_w + right_pad;
    let row_h = icon_size.max(label_g.size().y).max(18.0) + 6.0;
    let desired = vec2(
        content_w
            .max(min_width)
            .max(ui.available_width().min(420.0)),
        row_h,
    );
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    let enabled = ui.is_enabled();
    let acc = label.to_string();
    resp.widget_info(move || egui::WidgetInfo::labeled(egui::Role::Button, enabled, acc.clone()));
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact_selectable(&resp, selected);
        let fill = if selected {
            ui.visuals().selection.bg_fill.gamma_multiply(0.28)
        } else if resp.hovered() && enabled {
            visuals.bg_fill
        } else {
            Color32::TRANSPARENT
        };
        let stroke = if selected {
            Stroke::new(1.0, ui.visuals().selection.bg_fill.gamma_multiply(0.6))
        } else {
            Stroke::NONE
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(3),
            fill,
            stroke,
            egui::StrokeKind::Inside,
        );
        let icon_rect = Rect::from_center_size(
            pos2(rect.min.x + left_pad + gutter_w * 0.5, rect.center().y),
            vec2(icon_size, icon_size),
        );
        let tint = if enabled {
            icon_tint
        } else {
            icon_tint.gamma_multiply(0.45)
        };
        paint_icon_at(ui.ctx(), ui.painter(), icon_rect, icon_name, tint);
        let text_color = if enabled {
            ui.visuals().text_color()
        } else {
            ui.visuals().weak_text_color()
        };
        ui.painter().galley(
            pos2(
                rect.min.x + left_pad + gutter_w + icon_gap,
                rect.center().y - label_g.size().y * 0.5,
            ),
            label_g,
            text_color,
        );
        if let Some(sg) = sc_g {
            ui.painter().galley(
                pos2(
                    rect.max.x - right_pad - sg.size().x,
                    rect.center().y - sg.size().y * 0.5,
                ),
                sg,
                if enabled {
                    sc_color
                } else {
                    sc_color.gamma_multiply(0.5)
                },
            );
        }
    }
    resp
}

/// Render a vertical ribbon/rail button with a crisp Tabler SVG icon stacked above a caption.
#[allow(clippy::too_many_arguments)]
pub fn icon_under_label_button(
    ui: &mut Ui,
    icon_name: &str,
    icon_size: f32,
    label: &str,
    accessible_label: &str,
    icon_tint: Color32,
    min_size: Vec2,
    selected: bool,
    wrap_lines: bool,
    font_size: f32,
) -> Response {
    let display_text = if wrap_lines {
        wrap_ribbon_label(label, 10)
    } else {
        label.to_string()
    };
    let line_gap = 1.0_f32;
    let line_galleys: Vec<_> = display_text
        .lines()
        .map(|line| {
            ui.painter().layout_no_wrap(
                line.to_string(),
                FontId::proportional(font_size),
                ui.visuals().text_color(),
            )
        })
        .collect();
    let max_line_w = line_galleys
        .iter()
        .map(|g| g.size().x)
        .fold(0.0_f32, f32::max);
    let total_text_h = line_galleys.iter().map(|g| g.size().y).sum::<f32>()
        + line_gap * line_galleys.len().saturating_sub(1) as f32;
    let pad = vec2(6.0, 4.0);
    let gap = 3.0;
    let content_h = icon_size + gap + total_text_h;
    let desired = vec2(
        (icon_size.max(max_line_w) + pad.x * 2.0).max(min_size.x),
        (content_h + pad.y * 2.0).max(min_size.y),
    );
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    let acc = accessible_label.to_string();
    let enabled = ui.is_enabled();
    resp.widget_info(move || egui::WidgetInfo::labeled(egui::Role::Button, enabled, acc.clone()));
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact_selectable(&resp, selected);
        let fill = if selected {
            ui.visuals().selection.bg_fill.gamma_multiply(0.28)
        } else if resp.hovered() && enabled {
            visuals.bg_fill
        } else {
            Color32::TRANSPARENT
        };
        let border = if selected {
            Stroke::new(1.5, ui.visuals().selection.bg_fill)
        } else if resp.hovered() && enabled {
            visuals.bg_stroke
        } else {
            Stroke::NONE
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(4),
            fill,
            border,
            egui::StrokeKind::Inside,
        );
        let top_y = rect.center().y - content_h * 0.5;
        let icon_rect = Rect::from_center_size(
            pos2(rect.center().x, top_y + icon_size * 0.5),
            vec2(icon_size, icon_size),
        );
        let tint = if enabled {
            icon_tint
        } else {
            icon_tint.gamma_multiply(0.4)
        };
        paint_icon_at(ui.ctx(), ui.painter(), icon_rect, icon_name, tint);
        let text_color = if enabled {
            ui.visuals().text_color()
        } else {
            ui.visuals().weak_text_color()
        };
        let mut cursor_y = top_y + icon_size + gap;
        for g in line_galleys {
            let lh = g.size().y;
            let text_pos = pos2(rect.center().x - g.size().x * 0.5, cursor_y);
            ui.painter().galley(text_pos, g, text_color);
            cursor_y += lh + line_gap;
        }
    }
    resp
}

/// Render a small icon-only button with required accessible label and hover tooltip.
pub fn icon_only_button(
    ui: &mut Ui,
    icon_name: &str,
    icon_size: f32,
    accessible_label: &str,
    tint: Color32,
    min_size: Vec2,
    selected: bool,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(min_size, Sense::click());
    let acc = accessible_label.to_string();
    let enabled = ui.is_enabled();
    resp.widget_info(move || egui::WidgetInfo::labeled(egui::Role::Button, enabled, acc.clone()));
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact_selectable(&resp, selected);
        let fill = if selected {
            ui.visuals().selection.bg_fill.gamma_multiply(0.28)
        } else if resp.hovered() && enabled {
            visuals.bg_fill
        } else {
            Color32::TRANSPARENT
        };
        let border = if selected {
            Stroke::new(1.5, ui.visuals().selection.bg_fill)
        } else if resp.hovered() && enabled {
            visuals.bg_stroke
        } else {
            Stroke::NONE
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(4),
            fill,
            border,
            egui::StrokeKind::Inside,
        );
        let icon_rect = Rect::from_center_size(rect.center(), vec2(icon_size, icon_size));
        let draw_tint = if enabled {
            tint
        } else {
            tint.gamma_multiply(0.4)
        };
        paint_icon_at(ui.ctx(), ui.painter(), icon_rect, icon_name, draw_tint);
    }
    resp
}

/// Wrap a large ribbon button label onto two lines near the middle space, matching `ribbon.py`.
pub fn wrap_ribbon_label(text: &str, limit: usize) -> String {
    let t = text.replace('\n', " ");
    let t = t.trim();
    if t.chars().count() <= limit || !t.contains(' ') {
        return t.to_string();
    }
    let mid = t.len() / 2;
    let best = t
        .match_indices(' ')
        .min_by_key(|(idx, _)| idx.abs_diff(mid))
        .map(|(idx, _)| idx);
    if let Some(cut) = best {
        format!("{}\n{}", &t[..cut], &t[cut + 1..])
    } else {
        t.to_string()
    }
}

/// Render a colored pill badge with an SVG icon and text label (zero ASCII brackets).
pub fn state_chip(
    ui: &mut Ui,
    icon_name: &str,
    text: &str,
    bg: Color32,
    fg: Color32,
    icon_px: f32,
) -> Response {
    let font = FontId::proportional(11.5);
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, fg);
    let pad_x = 6.0;
    let pad_y = 2.0;
    let gap = if text.is_empty() { 0.0 } else { 4.0 };
    let size = vec2(
        pad_x * 2.0 + icon_px + gap + galley.size().x,
        (icon_px.max(galley.size().y) + pad_y * 2.0).max(20.0),
    );
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().rect_filled(rect, CornerRadius::same(4), bg);
        let icon_rect = Rect::from_center_size(
            pos2(rect.min.x + pad_x + icon_px * 0.5, rect.center().y),
            vec2(icon_px, icon_px),
        );
        paint_icon_at(ui.ctx(), ui.painter(), icon_rect, icon_name, fg);
        if !galley.is_empty() {
            let tx = rect.min.x + pad_x + icon_px + gap;
            let ty = rect.center().y - galley.size().y * 0.5;
            ui.painter().galley(pos2(tx, ty), galley, fg);
        }
    }
    resp
}
