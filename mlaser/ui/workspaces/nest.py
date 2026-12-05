"""Nest workspace: parts with quantities and priorities, sheet and remnant stock, the engine
choice, a nesting run with progress in a worker, graphical results (one thumbnail per sheet
with utilisation and part count), comparison of runs, and "send to queue"
(docs/review/ux.md P1-6, wireframe §4.3).

Nesting quality and cutting strategy (review 2 P1-5, docs/user/cutting-strategy.md): per-part
rotation (sheet setting, fixed, 0/180°, 90° steps, grain) and mirror columns; the *Options* drawer
with common line, part in part, mirror, gravity and grain direction, and the cutting strategy
(skeleton cut-up, remnant separation cut, lead collision fix, tip-avoiding order) applied to the
sheets that go to the queue; the comparison of runs shows cut length and pierces.

The nest project is the one of the Nest dock (``ui/ext_nest.NestExtension.job``), so both views
edit the same parts and sheets.  The run goes through :class:`mlaser.services.nesting.NestService`
(worker thread, results kept for comparison); the queue and the remnant stock are the Run
workspace's (``ctx`` providers ``queue`` / ``remnants``).
"""
from __future__ import annotations

import copy
import os
from typing import Any, Optional

from PySide6.QtCore import QRectF, QSize, Qt
from PySide6.QtGui import QColor, QIcon, QPainter, QPainterPath, QPalette, QPen, QPixmap
from PySide6.QtWidgets import (QAbstractItemView, QCheckBox, QComboBox, QCompleter, QDoubleSpinBox,
                               QFileDialog, QHBoxLayout, QHeaderView, QLabel,
                               QLineEdit, QListView, QListWidget, QListWidgetItem, QProgressBar,
                               QPushButton, QSizePolicy, QSpinBox, QTabWidget,
                               QTableWidget, QTableWidgetItem, QToolButton, QVBoxLayout,
                               QWidget)

from mlaser.nest import (ENGINE_RASTER, ENGINE_SPYRROW, GRAVITY_AUTO, GRAVITY_BOTTOM, GRAVITY_LEFT,
                         GRAVITY_RIGHT, GRAVITY_TOP, NestJob, NestSheet)
from mlaser.nest.engine import available_engines
from mlaser.nest.model import GRAIN_NONE, GRAIN_X, GRAIN_Y, SCRAP_GAPS, SCRAP_GRID, SCRAP_OFF, NestParams
from mlaser.services import units as U
from mlaser.services.nesting import NestRun, NestService, send_to_queue
from mlaser.ui.units_qt import QuantitySpinBox, on_units_changed

from .. import homes, style
from ..responsive import ColumnFitter, FlowLayout, TabsWhenNarrow
from . import TOUCH_MIN, show_workspace, tr, trn

#: per-part rotation choices of the parts table: (id, label key, default text, NestPart.angles, grain)
#: the job's rotation steps offered (a job's own step is added when it has another one)
ROTATION_STEPS = (0, 90, 45, 30, 15)

ROTATIONS = (("sheet", "nestws.rotp.sheet", "sheet setting", None, False),
             ("fixed", "nestws.rotp.fixed", "fixed 0°", [0.0], False),
             ("half", "nestws.rotp.half", "0° / 180°", [0.0, 180.0], False),
             ("quarter", "nestws.rotp.quarter", "90° steps", [0.0, 90.0, 180.0, 270.0], False),
             ("grain", "nestws.rotp.grain", "with the grain", None, True))


def util_pct(utilisation: float) -> float:
    """A sheet's or run's utilisation as the percentage every Nest text shows (one decimal:
    the result list, the sheet title, the total and the comparison agree; UX audit O5)."""
    return round(100.0 * float(utilisation), 1)


def size_text(w: float, h: float) -> str:
    """A sheet / remnant size in the display units: "3000 × 1500 mm", "118.11 × 59.06 in"."""
    u = U.current()
    dec = 0 if u.unit("length") == "mm" else 2
    return u.fmt_size(w, h, decimals=dec, trim=dec > 0)


def thickness_text(t: float) -> str:
    """A sheet thickness in the display units ("3 mm", "0.118 in")."""
    return U.current().fmt(t, "length", trim=True)


def remnant_label(r: Any) -> str:
    """``Remnant.label()`` in the display units (the store's own label is mm: it is data)."""
    try:
        w, h = r.size
    except Exception:  # noqa: BLE001 - a remnant without an outline
        return r.label()
    mat = f" {r.material}" if getattr(r, "material", "") else ""
    thk = f" {thickness_text(r.thickness_mm)}" if getattr(r, "thickness_mm", 0) else ""
    return f"{r.id} {size_text(w, h)}{mat}{thk}"


#: NestParams fields of the cutting strategy (applied to a finished run without nesting again)
STRATEGY_FIELDS = ("scrap_cut", "scrap_pitch", "scrap_clearance", "scrap_min_length", "remnant_cut",
                   "remnant_min_width", "strategy_kerf", "lead_fix", "tip_check")


def rotation_choice(np_) -> str:
    """The ROTATIONS id of a nest part."""
    if np_.extra.get("grain") and not np_.angles:
        return "grain"
    if not np_.angles:
        return "sheet"
    a = sorted(round(float(x) % 360.0, 6) for x in np_.angles)
    for rid, _k, _d, angles, _g in ROTATIONS:
        if angles is not None and a == sorted(angles):
            return rid
    return "custom"


def set_rotation(np_, rid: str) -> None:
    for r, _k, _d, angles, grain in ROTATIONS:
        if r == rid:
            np_.angles = None if angles is None else list(angles)
            if grain:
                np_.extra["grain"] = True
            else:
                np_.extra.pop("grain", None)
            return



# ============================================================================== drawing
def _part_path(parts, tol: float = 0.5) -> QPainterPath:
    path = QPainterPath()
    path.setFillRule(Qt.OddEvenFill)
    for p in parts:
        for c in p.contours:
            pts = list(c.points(tol))
            if len(pts) < 2:
                continue
            path.moveTo(pts[0][0], pts[0][1])
            for x, y in pts[1:]:
                path.lineTo(x, y)
            if c.closed:
                path.closeSubpath()
    return path


def paint_layout(p: QPainter, rect: QRectF, job: NestJob, layout: Any, palette: QPalette,
                 tol: float = 1.0, lines=()) -> None:
    """The sheet (or remnant outline) with its placed parts, fitted into ``rect`` (Y up)."""
    from mlaser.nest.apply import layout_parts, sheet_part
    sh = job.sheet(layout.sheet_id)
    sheet = _part_path([sheet_part(sh)], tol)
    br = sheet.boundingRect()
    if br.width() <= 0 or br.height() <= 0:
        return
    s = min(rect.width() / br.width(), rect.height() / br.height()) * 0.96
    p.save()
    p.translate(rect.center().x() - br.center().x() * s, rect.center().y() + br.center().y() * s)
    p.scale(s, -s)
    p.setPen(QPen(palette.color(QPalette.Mid), 0))
    p.setBrush(palette.color(QPalette.AlternateBase))
    p.drawPath(sheet)
    if layout.remnant:
        x0, y0, x1, y1 = layout.remnant
        pen = QPen(style.color("success"), 0)
        pen.setStyle(Qt.DashLine)
        p.setPen(pen)
        p.setBrush(Qt.NoBrush)
        p.drawRect(QRectF(x0, y0, x1 - x0, y1 - y0))
    part = style.color("info")
    p.setPen(QPen(part, 0))
    fill = QColor(part)
    fill.setAlpha(70)
    p.setBrush(fill)
    p.drawPath(_part_path(layout_parts(job, layout), tol))
    for a, b, kind in lines:            # cutting strategy: separation cut, skeleton cut-up
        pen = QPen(style.color("success") if kind == "remnant_cut" else style.color("warning"), 0)
        pen.setCosmetic(True)
        pen.setWidthF(2.0 if kind == "remnant_cut" else 1.2)
        p.setPen(pen)
        p.drawLine(a[0], a[1], b[0], b[1])
    p.restore()


def strategy_segments(job: NestJob, layout: Any) -> list:
    """(a, b, kind) of the cut-up / separation lines the job's options give for ``layout``."""
    from mlaser.nest.apply import layout_parts
    from mlaser.nest.shapes import parts_geometry, sheet_geometry
    from mlaser.nest.skeleton import strategy_lines
    prm = job.params
    if prm.scrap_cut == SCRAP_OFF and not prm.remnant_cut:
        return []
    full, _ = sheet_geometry(job.sheet(layout.sheet_id), 0.0)
    used = parts_geometry(layout_parts(job, layout))
    res = strategy_lines(full, used, layout.remnant, getattr(job.result, "gravity", "") or prm.gravity, prm)
    out = []
    for part in res.lines:
        for c in part.contours:
            for sg in c.segments:
                out.append((sg.start, sg.end, part.extra.get("strategy", "")))
    return out


def layout_pixmap(job: NestJob, layout: Any, size: QSize, palette: QPalette) -> QPixmap:
    pm = QPixmap(size)
    pm.fill(palette.color(QPalette.Base))
    p = QPainter(pm)
    try:
        p.setRenderHint(QPainter.Antialiasing, True)
        paint_layout(p, QRectF(2, 2, size.width() - 4, size.height() - 4), job, layout, palette, 2.0)
    finally:
        p.end()
    return pm


class SheetView(QWidget):
    """The selected result sheet, large."""

    def __init__(self) -> None:
        super().__init__()
        self.setMinimumSize(260, 160)          # as the shared canvas (CANVAS_MIN): a half-screen window
        self.setSizePolicy(QSizePolicy.Expanding, QSizePolicy.Expanding)
        self.job: Optional[NestJob] = None
        self.layout_: Any = None
        self.lines: list = []

    def show_layout(self, job: Optional[NestJob], layout: Any, lines=()) -> None:
        self.job, self.layout_, self.lines = job, layout, list(lines)
        self._a11y()
        self.update()

    def _a11y(self) -> None:
        """Accessible name and what the painted sheet shows (F7)."""
        from .. import a11y
        t = a11y.translator_for(self)
        placed = getattr(self.layout_, "placements", None)
        desc = (t.plural("a11y.nest.sheet_desc", len(placed)) if placed is not None
                else t.tr("nestws.empty"))
        a11y.name(self, t.tr("a11y.nest.sheet_view"), desc)

    def showEvent(self, ev) -> None:  # noqa: N802 - Qt API
        super().showEvent(ev)
        self._a11y()

    def paintEvent(self, _ev) -> None:  # noqa: N802 - Qt API
        p = QPainter(self)
        try:
            p.setRenderHint(QPainter.Antialiasing, True)
            pal = self.palette()
            p.fillRect(self.rect(), pal.color(QPalette.Base))
            if self.job is None or self.layout_ is None:
                p.setPen(pal.color(QPalette.PlaceholderText))
                p.drawText(self.rect(), Qt.AlignCenter | Qt.TextWordWrap,
                           tr(self.window(), "nestws.empty", "Add parts and a sheet, then press Nest"))
                return
            paint_layout(p, QRectF(self.rect()).adjusted(12, 12, -12, -12), self.job, self.layout_, pal, 0.5,
                         self.lines)
        finally:
            p.end()


# ============================================================================== workspace
class NestWorkspace(QWidget):
    PART_COLS = (("nestws.col.part", "Part"), ("nestws.col.qty", "Qty"), ("nestws.col.max", "Max"),
                 ("nestws.col.priority", "Priority"), ("nestws.col.rotation", "Rotation"),
                 ("nestws.col.mirror", "Mirror"))
    # the engine and the options of a run are the Run cell's tooltip (the column is narrow)
    COMPARE_COLS = (("nestws.col.run", "Run"), ("nestws.col.sheets", "Sheets"), ("nestws.col.util", "Util."),
                    ("nestws.col.cut", "Cut"), ("nestws.col.pierces", "Pierces"),
                    ("nestws.col.unplaced", "Unplaced"))

    def __init__(self, ctx: Any) -> None:
        super().__init__()
        self.ctx = ctx
        self.window_ = w = ctx.window
        self.setObjectName("nest_workspace")
        bridge = getattr(w, "_bridge", None)
        self.service = NestService(post=bridge.call.emit if bridge is not None else (lambda fn: fn()))
        self.run: Optional[NestRun] = None
        self._sync = False
        root = QHBoxLayout(self)
        style.margins(root, "dense")
        # the parts, the sheet and the results side by side; in tabs in a narrow (half-screen)
        # window, so the parts table keeps its Qty / Max / Priority columns and the page its
        # height (the results column 157 px wide wrapped the page taller than a 14" screen)
        # the parts and the sheet columns share their width for the least height (a larger font)
        # (and the results column gives them width, down to its minimum, when that helps)
        split = TabsWhenNarrow(extra=240, balance=(0, 1), give=2)
        root.addWidget(split)

        # ---------------- left: parts, sheets, remnants
        left = QWidget()
        lv = QVBoxLayout(left)
        lv.setContentsMargins(0, 0, 0, 0)
        # the heading and the parts' actions in one row above the table (wraps when narrow)
        row = FlowLayout(justify=False)
        row.addWidget(self._heading(tr(w, "nestws.parts", "PARTS")))
        lv.addLayout(row)
        self.parts = style.table_look(QTableWidget(0, len(self.PART_COLS)), numeric=(1, 2, 3), empty=tr(w, "nestws.parts.empty", "No parts yet"))
        self.parts.setObjectName("nestws_parts")
        self.parts.setAccessibleName(tr(w, "a11y.nest.parts", "Parts to nest"))
        self.parts.setHorizontalHeaderLabels([tr(w, k, d) for k, d in self.PART_COLS])
        self.parts.verticalHeader().setVisible(False)
        self.parts.verticalHeader().setDefaultSectionSize(34)
        self.parts.setSelectionBehavior(QAbstractItemView.SelectRows)
        hh = self.parts.horizontalHeader()
        hh.setSectionResizeMode(QHeaderView.ResizeToContents)
        hh.setSectionResizeMode(0, QHeaderView.Stretch)
        ColumnFitter(self.parts, {1: 5, 2: 1, 3: 2, 4: 3, 5: 0}, stretch=0)    # no sideways scrolling
        self.parts.itemChanged.connect(self._part_edited)
        lv.addWidget(self.parts, 2)
        row.addWidget(self._button("nestws.btn.add_drawing", "+ From drawing", self.add_from_drawing))
        row.addWidget(self._button("nestws.btn.import", "Import file...", self.import_part))
        row.addWidget(self._button("nestws.btn.remove", "Remove", self.remove_part))
        lv.addWidget(self._heading(tr(w, "nestws.stock", "SHEETS / REMNANTS")))
        mat = FlowLayout(justify=True)
        self.material = QLineEdit()
        self.material.setObjectName("nestws_material")
        self.material.setAccessibleName(tr(w, "nestws.material", "Material"))
        self.material.setMinimumHeight(TOUCH_MIN - 8)
        self.thickness = QuantitySpinBox("length", minimum=0.0, maximum=100.0, decimals=2)
        self.thickness.setObjectName("nestws_thickness")
        self.thickness.setAccessibleName(tr(w, "a11y.nest.thickness", "Sheet thickness"))
        self.thickness.setMinimumHeight(TOUCH_MIN - 8)
        self.material.editingFinished.connect(self.refresh_stock)
        self.thickness.valueChanged.connect(lambda _v: self.refresh_stock())
        # Import & orders: material and thickness are set once; they come from the layers'
        # technology (Process) until typed here, and "Technology" applies the matching one
        self._material_auto = True
        self._prefilling = False
        self.material.textChanged.connect(self._material_typed)
        self.thickness.valueChanged.connect(self._material_typed)
        # visible labels, not placeholders only (UX audit O5): each field with its label, the
        # pairs wrap as a unit in a narrow column
        mat.addWidget(self._labelled(tr(w, "nestws.material", "Material"), self.material))
        mat.addWidget(self._labelled(tr(w, "nestws.field.thickness", "Thickness"), self.thickness))
        self.tech_btn = self._button("nestws.btn.technology", "Technology", self.apply_technology)
        self.tech_btn.setObjectName("nestws_technology")
        mat.addWidget(self.tech_btn)
        lv.addLayout(mat)
        self.setAcceptDrops(True)
        self.stock = QListWidget()
        self.stock.setObjectName("nestws_stock")
        self.stock.setAccessibleName(tr(w, "a11y.nest.stock", "Sheets and remnants"))
        self.stock.itemChanged.connect(self._stock_checked)
        lv.addWidget(self.stock, 1)
        srow = FlowLayout(justify=True)
        self.sheet_w = self._qspin("length", 1, 100000, 3000.0)
        self.sheet_h = self._qspin("length", 1, 100000, 1500.0)
        self.sheet_n = QSpinBox()
        self.sheet_n.setRange(1, 999)
        self.sheet_n.setValue(5)
        self.sheet_n.setMinimumHeight(TOUCH_MIN - 8)
        for x, key, text, lkey, ltext in (
                (self.sheet_w, "a11y.nest.sheet_width", "Sheet width", "nestws.field.width", "Width"),
                (self.sheet_h, "a11y.nest.sheet_height", "Sheet height", "nestws.field.height", "Height"),
                (self.sheet_n, "a11y.nest.sheet_count", "Number of sheets", "nestws.field.count", "Count")):
            x.setAccessibleName(tr(w, key, text))
            srow.addWidget(self._labelled(tr(w, lkey, ltext), x))
        srow.addWidget(self._button("nestws.btn.add_sheet", "Add sheet", self.add_sheet))
        lv.addLayout(srow)
        split.addWidget(left, tr(w, "nestws.parts", "Parts"))

        # ---------------- centre: sheet view, parameters, run
        mid = QWidget()
        mv = QVBoxLayout(mid)
        mv.setContentsMargins(0, 0, 0, 0)
        self.sheet_title = QLabel()
        self.sheet_title.setObjectName("nestws_sheet_title")
        style.set_font(self.sheet_title, "title")
        mv.addWidget(self.sheet_title)
        self.view = SheetView()
        mv.addWidget(self.view, 1)
        # the job parameters (Nest › Job, the one home of every nest value: WORK_ITEMS R-5):
        # label + field pairs that wrap to the next row in a narrow window
        prm = FlowLayout(justify=False)
        self.spacing = self._qspin("length", 0, 100, 3.0)
        self.margin = self._qspin("length", 0, 500, 5.0)
        self.rot = QComboBox()
        for deg in ROTATION_STEPS:
            self.rot.addItem(tr(w, "nestws.rot.none", "no rotation") if deg == 0 else f"{deg:g}°", float(deg))
        self.rot.setMinimumHeight(TOUCH_MIN - 8)
        self.engine = QComboBox()
        self.engine.setObjectName("nestws_engine")
        self.engine.addItem(tr(w, "nestws.engine.raster", "Raster (built-in)"), ENGINE_RASTER)
        self.engine.addItem(tr(w, "nestws.engine.spyrrow", "Sparrow (spyrrow)"), ENGINE_SPYRROW)
        if ENGINE_SPYRROW not in available_engines():
            it = self.engine.model().item(1)
            if it is not None:
                it.setEnabled(False)
            self.engine.setItemData(1, tr(w, "nestws.engine.missing", "needs the optional package spyrrow"),
                                    Qt.ToolTipRole)
        self.engine.setMinimumHeight(TOUCH_MIN - 8)
        self.time_limit = self._spin(1, 3600, 30.0, " s", 0)
        for key, text, wid in (("nestws.spacing", "Spacing", self.spacing),
                               ("nestws.margin", "Edge", self.margin),
                               ("nestws.rotation", "Rotation", self.rot),
                               ("nestws.engine", "Engine", self.engine),
                               ("nestws.time", "Time limit", self.time_limit)):
            prm.addWidget(_pair(tr(w, key, text), wid))
        for wid, vid in ((self.spacing, "nest.spacing"), (self.margin, "nest.margin"),
                         (self.rot, "nest.rotation_step"), (self.engine, "nest.engine"),
                         (self.time_limit, "nest.time_limit_s"), (self.material, "nest.material"),
                         (self.thickness, "nest.thickness")):
            homes.bind_editor(wid, vid)
        self.options_btn = QToolButton()
        self.options_btn.setObjectName("nestws_options_btn")
        self.options_btn.setProperty("responsive_views", True)   # the layout harness opens it
        self.options_btn.setCheckable(True)
        self.options_btn.setText(tr(w, "nestws.options", "Options"))
        self.options_btn.setToolButtonStyle(Qt.ToolButtonTextBesideIcon)
        self.options_btn.setArrowType(Qt.RightArrow)
        style.control_size(self.options_btn, "touch")
        self.options_btn.toggled.connect(self.show_options)
        prm.addWidget(self.options_btn)
        mv.addLayout(prm)
        self.options = self._options_panel()
        self.options.setVisible(False)
        mv.addWidget(self.options)
        run = FlowLayout(justify=True)
        self.nest_btn = self._button("nestws.btn.nest", "Nest", self.start)
        self.nest_btn.setObjectName("nestws_nest")
        style.set_font(self.nest_btn, "title")
        self.cancel_btn = self._button("nestws.btn.cancel", "Cancel", self.service.cancel)
        style.set_enabled(self.cancel_btn, False, tr(self.window_, "nestws.why.not_running", "No nest is running"))
        self.progress = QProgressBar()
        self.progress.setObjectName("nestws_progress")
        self.progress.setRange(0, 1000)
        self.progress.setMinimumHeight(28)
        run.addWidget(self.nest_btn)
        run.addWidget(self.cancel_btn)
        run.addWidget(self.progress)
        mv.addLayout(run)
        self.status = QLabel()
        self.status.setObjectName("nestws_status")
        self.status.setWordWrap(True)
        mv.addWidget(self.status)
        split.addWidget(mid, tr(w, "nestws.tab.sheet", "Sheet"))

        # ---------------- right: results, compare, send
        right = QWidget()
        rv = QVBoxLayout(right)
        rv.setContentsMargins(0, 0, 0, 0)
        rv.addWidget(self._heading(tr(w, "nestws.results", "RESULTS")))
        self.results = QListWidget()
        self.results.setObjectName("nestws_results")
        self.results.setAccessibleName(tr(w, "a11y.nest.results", "Nest results"))
        self.results.setViewMode(QListView.ListMode)
        self.results.setIconSize(QSize(120, 72))
        self.results.setSpacing(style.SP1)
        self.results.currentRowChanged.connect(self._result_selected)
        rv.addWidget(self.results, 3)
        self.total = QLabel()
        self.total.setObjectName("nestws_total")
        self.total.setWordWrap(True)
        rv.addWidget(self.total)
        rv.addWidget(self._heading(tr(w, "nestws.compare", "COMPARE RUNS")))
        self.compare = style.table_look(QTableWidget(0, len(self.COMPARE_COLS)), numeric=(1, 2, 3, 4, 5))
        self.compare.setObjectName("nestws_compare")
        self.compare.setAccessibleName(tr(w, "a11y.nest.compare", "Compare nest runs"))
        self._set_compare_headers()
        self.compare.verticalHeader().setVisible(False)
        self.compare.setSelectionBehavior(QAbstractItemView.SelectRows)
        self.compare.setEditTriggers(QAbstractItemView.NoEditTriggers)
        self.compare.horizontalHeader().setSectionResizeMode(QHeaderView.ResizeToContents)
        # no horizontal scroll bar: the run column stretches, the others hide by priority
        ColumnFitter(self.compare, {1: 4, 2: 5, 3: 2, 4: 1, 5: 3}, stretch=0)
        self.compare.itemSelectionChanged.connect(self._run_selected)
        rv.addWidget(self.compare, 2)
        # the hand-off (deep review 2026-11, UX 13): one primary way to cut a sheet, "Open sheet
        # n of N in Run" (the sheet becomes the drawing, the Run workspace is shown with Start
        # naming it); the queue is the second way, for all the sheets, named as such
        self.main_btn = self._button("nestws.btn.to_run", "Open sheet in Run", self.to_run)
        self.main_btn.setObjectName("nestws_to_run")
        style.set_font(self.main_btn, "title")
        rv.addWidget(self.main_btn)
        self.queue_btn = self._button("nestws.btn.queue_all", "Send all sheets to the queue", self.send_to_queue)
        self.queue_btn.setObjectName("nestws_send")
        rv.addWidget(self.queue_btn)
        split.addWidget(right, tr(w, "nestws.results", "Results"))
        # the left column wide enough for material, thickness and Technology on one row (a
        # row less on a 1280 x 800 screen); the sheet in the middle takes what is left
        split.set_sizes([max(300, mat.sizeHint().width()), 540, 280])
        split.splitter.setStretchFactor(1, 1)
        self._update_buttons()
        # the default sheet is remembered from the last nest (nest.*; this panel is its home)
        self._sheet_defaults("*")
        cfg = getattr(w, "config", None)
        if cfg is not None:
            cfg.subscribe(self._sheet_defaults)
        on_units_changed(self, self._units_changed, now=False)

    def _remember(self, values: dict) -> None:
        """The panel is the home of these values: the next nest starts from the last used ones."""
        cfg = getattr(self.window_, "config", None)
        for k, v in values.items():
            try:
                if cfg is not None and cfg.get(k) != v:
                    cfg.set(k, v)
            except ValueError:
                pass

    def _sheet_defaults(self, key: str) -> None:
        cfg = getattr(self.window_, "config", None)
        if cfg is None or key not in ("*", "nest.sheet_width", "nest.sheet_height"):
            return
        self.sheet_w.setValue(float(cfg.get("nest.sheet_width", 3000.0)))
        self.sheet_h.setValue(float(cfg.get("nest.sheet_height", 1500.0)))

    def _units_changed(self, _u: Any = None) -> None:
        """Relabel the texts that carry a length (sheet list, results, titles, compare table)."""
        self._set_compare_headers()
        self.refresh_stock()
        row = self.results.currentRow()
        self._show_run(self.run)
        if 0 <= row < self.results.count():
            self.results.setCurrentRow(row)

    def _set_compare_headers(self) -> None:
        w = self.window_
        self.compare.setHorizontalHeaderLabels(
            [U.current().header(tr(w, k, d), "long_length") if k == "nestws.col.cut" else tr(w, k, d)
             for k, d in self.COMPARE_COLS])

    # ------------------------------------------------------------------ options drawer
    def _check(self, key: str, text: str, name: str) -> QCheckBox:
        cb = QCheckBox(tr(self.window_, key, text))
        cb.setObjectName(name)
        cb.setMinimumHeight(TOUCH_MIN - 12)
        return cb

    def _combo(self, items, name: str) -> QComboBox:
        cb = QComboBox()
        cb.setObjectName(name)
        for data, key, text in items:
            cb.addItem(tr(self.window_, key, text), data)
        cb.setMinimumHeight(TOUCH_MIN - 12)
        return cb

    def _options_panel(self) -> QWidget:
        """Nesting options (engine) and cutting strategy (sheets as cut): two compact tabs."""
        w = self.window_
        box = style.tabs(QTabWidget())
        box.setObjectName("nestws_options")
        box.setDocumentMode(True)
        nb = QWidget()
        ng = FlowLayout(nb, justify=False)
        style.margins(ng, "tight")
        self.common_line = self._check("nestws.opt.common_line", "Common line", "nestws_common_line")
        self.share_min = self._qspin("length", 0.1, 10000, 20.0)
        self.share_min.setToolTip(tr(w, "nestws.opt.share_min", "shortest shared edge"))
        # the cut width of a common line: the layer's kerf, read-only (one home: SETTINGS_MAP §3.4)
        self.kerf_info = QLabel()
        self.kerf_info.setObjectName("nestws_kerf")
        self.kerf_info.setWordWrap(True)
        homes.bind_mirror(self.kerf_info, "layer.craft.kerf_width", getattr(w, "tr_", None))
        self.part_in_part = self._check("nestws.opt.part_in_part", "Part in part", "nestws_part_in_part")
        self.mirror = self._check("nestws.opt.mirror", "Mirror (all parts)", "nestws_mirror")
        self.gravity = self._combo(((GRAVITY_LEFT, "nestws.grav.left", "left"),
                                    (GRAVITY_BOTTOM, "nestws.grav.bottom", "bottom"),
                                    (GRAVITY_RIGHT, "nestws.grav.right", "right"),
                                    (GRAVITY_TOP, "nestws.grav.top", "top"),
                                    (GRAVITY_AUTO, "nestws.grav.auto", "automatic")), "nestws_gravity")
        self.grain = self._combo(((GRAIN_NONE, "nestws.grain.none", "none"),
                                  (GRAIN_X, "nestws.grain.x", "along X"),
                                  (GRAIN_Y, "nestws.grain.y", "along Y")), "nestws_grain")
        # the former Nest parameters dialog's own fields (nothing is lost: WORK_ITEMS R-5)
        self.accuracy = self._qspin("small_length", 0.1, 1.0, 0.5, 2)     # curve tolerance
        self.accuracy.setObjectName("nestws_accuracy")
        self.cell = self._qspin("length", 0, 50, 0.0, 1)
        self.cell.setObjectName("nestws_cell")
        self.cell.setSpecialValueText(tr(w, "nestws.opt.auto", "auto"))
        ng.addWidget(_pair("", self.common_line, self.share_min))
        ng.addWidget(self.kerf_info)
        ng.addWidget(self.part_in_part)
        ng.addWidget(self.mirror)
        ng.addWidget(_pair(tr(w, "nestws.opt.gravity", "Gravity"), self.gravity))
        ng.addWidget(_pair(tr(w, "nestws.opt.grain", "Sheet grain"), self.grain))
        ng.addWidget(_pair(tr(w, "nestws.opt.accuracy", "Accuracy"), self.accuracy))
        ng.addWidget(_pair(tr(w, "nestws.opt.cell", "Raster cell"), self.cell))
        box.addTab(nb, tr(w, "nestws.opt.nesting", "Nesting"))
        sb = QWidget()
        sg = FlowLayout(sb, justify=False)
        style.margins(sg, "tight")
        self.scrap = self._combo(((SCRAP_OFF, "nestws.scrap.off", "off"),
                                  (SCRAP_GRID, "nestws.scrap.grid", "grid"),
                                  (SCRAP_GAPS, "nestws.scrap.gaps", "in the gaps")), "nestws_scrap")
        self.scrap_pitch = self._qspin("length", 10, 10000, 500.0, 0)
        self.scrap_pitch.setToolTip(tr(w, "nestws.opt.scrap_pitch", "largest scrap piece"))
        self.remnant_cut = self._check("nestws.opt.remnant_cut", "Remnant separation cut",
                                       "nestws_remnant_cut")
        self.remnant_min = self._qspin("length", 1, 10000, 100.0, 0)
        self.remnant_min.setToolTip(tr(w, "nestws.opt.remnant_min", "narrowest remnant worth separating"))
        self.lead_fix = self._check("nestws.opt.lead_fix", "Fix lead collisions", "nestws_lead_fix")
        self.tip_check = self._check("nestws.opt.tip_check", "Tip-avoiding order", "nestws_tip_check")
        # the tip strategy is a recipe rule (Process › Library): shown read-only
        self.tip_info = QLabel()
        self.tip_info.setObjectName("nestws_tip_strategy")
        self.tip_info.setWordWrap(True)
        homes.bind_mirror(self.tip_info, "recipe.rules.tip.strategy", getattr(w, "tr_", None))
        sg.addWidget(_pair(tr(w, "nestws.opt.scrap", "Skeleton cut-up"), self.scrap, self.scrap_pitch))
        sg.addWidget(_pair("", self.remnant_cut, self.remnant_min))
        sg.addWidget(self.lead_fix)
        sg.addWidget(self.tip_check)
        sg.addWidget(self.tip_info)
        box.addTab(sb, tr(w, "nestws.opt.strategy", "Cutting strategy"))
        for wid, vid in ((self.common_line, "nest.common_line"), (self.share_min, "nest.share_edge_min_len"),
                         (self.part_in_part, "nest.part_in_part"),
                         (self.mirror, "nest.allow_mirror"), (self.gravity, "nest.gravity"),
                         (self.grain, "nest.grain"), (self.accuracy, "nest.accuracy"),
                         (self.cell, "nest.resolution"), (self.scrap, "nest.scrap_cut"),
                         (self.scrap_pitch, "nest.scrap_pitch"), (self.remnant_cut, "nest.remnant_cut"),
                         (self.remnant_min, "nest.remnant_min_width"), (self.lead_fix, "nest.lead_fix"),
                         (self.tip_check, "nest.tip_check")):
            homes.bind_editor(wid, vid)
        for wid in (self.scrap, self.scrap_pitch, self.remnant_cut, self.remnant_min):
            sig = getattr(wid, "currentIndexChanged", None) or getattr(wid, "valueChanged", None) \
                or wid.toggled
            sig.connect(lambda *_a: self._strategy_changed())
        return box

    def _strategy_changed(self) -> None:
        if not self._sync and self.run is not None:
            self._result_selected(self.results.currentRow())

    def show_options(self, on: bool = True) -> None:
        if self.options_btn.isChecked() != bool(on):
            self.options_btn.setChecked(bool(on))
            return
        self.options.setVisible(bool(on))
        self.options_btn.setArrowType(Qt.DownArrow if on else Qt.RightArrow)

    # ------------------------------------------------------------------ derived values (read-only)
    def _layer_parts(self) -> list:
        return [q for np_ in self.job.parts for q in np_.parts]

    def cut_width(self) -> Optional[tuple[float, int]]:
        """(cut width in mm, layer) of the job's parts: twice the effective kerf offset of their
        layers (``Craft.kerf_width`` is the compensation, half the cut), the widest; None when no
        part has a kerf.  The common line spaces the parts by it, the cut-up lines assume it."""
        best: Optional[tuple[float, int]] = None
        for q in self._layer_parts():
            k = float(getattr(q.craft, "kerf_width", 0.0) or 0.0)
            if k > 0 and (best is None or 2 * k > best[0]):
                best = (2 * k, int(q.craft.layer))
        return best

    def tip_strategy(self) -> str:
        """The tip-avoiding strategy: the rule of the recipe of the job's (first) layer."""
        from mlaser.services import inheritance as I

        from .cutting_strategy import recipe_rules
        ext = self.window_.extension("ext_process") if hasattr(self.window_, "extension") else None
        store = getattr(ext, "store", None)
        parts = self._layer_parts()
        tech = None
        if store is not None and parts:
            tech = I.recipe_of(self.window_.document, int(parts[0].craft.layer), store)
        return str(recipe_rules(tech)[("tip", "strategy")])

    def refresh_derived(self) -> None:
        """The read-only kerf and tip strategy lines."""
        w = self.window_
        cut = self.cut_width()
        if cut is None:
            self.kerf_info.setText(tr(w, "nestws.kerf_none", "Common line cut width {cut}: no kerf on the parts' "
                                      "layers, the default beam width",
                                      cut=U.current().fmt(NestParams().strategy_kerf, "small_length", trim=True)))
        else:
            self.kerf_info.setText(tr(w, "nestws.kerf_from", "Common line cut width {cut} (kerf {kerf} from layer {n})",
                                      cut=U.current().fmt(cut[0], "small_length", trim=True),
                                      kerf=U.current().fmt(cut[0] / 2, "small_length", trim=True), n=cut[1]))
        names = {"joint": ("nestws.tip.joint", "micro-joint"), "last": ("nestws.tip.last", "cut last"),
                 "avoid": ("nestws.tip.avoid", "rapids avoid")}
        key, text = names.get(self.tip_strategy(), names["joint"])
        self.tip_info.setText(tr(w, "nestws.tip_from", "Tip strategy: {strategy} (recipe rule)",
                                 strategy=tr(w, key, text)))

    def bed(self) -> Any:
        """The slat bed of the tip check (ConfigService ``bed.*``)."""
        from mlaser.cam.tipping import BedModel
        cfg = getattr(self.ctx, "config", None)
        return BedModel.from_config(cfg) if cfg is not None else BedModel()

    # ------------------------------------------------------------------ small widgets
    def _on_off(self, on: bool) -> str:
        return tr(self.window_, "nestws.tip.on", "on") if on else tr(self.window_, "nestws.tip.off", "off")

    def _heading(self, text: str) -> QLabel:
        lb = QLabel(text)
        f = lb.font()
        f.setBold(True)
        lb.setFont(f)
        return lb

    @staticmethod
    def _labelled(text: str, field: QWidget) -> QWidget:
        """``field`` with its visible label before it (the label is the field's buddy: its
        mnemonic and a click on it focus the field)."""
        box = QWidget()
        box.setObjectName("nestws_labelled")
        h = QHBoxLayout(box)
        h.setContentsMargins(0, 0, 0, 0)
        h.setSpacing(style.SP1)
        lab = QLabel(text)
        lab.setBuddy(field)
        h.addWidget(lab)
        h.addWidget(field, 1)
        return box

    def _button(self, key: str, text: str, fn) -> QPushButton:
        """A touch-size button (style.button: the height lives there, docs/dev/STYLE.md)."""
        return style.button(tr(self.window_, key, text), size="touch", on_click=fn)

    def _qspin(self, kind: str, lo: float, hi: float, val: float, dec: int = 1) -> QuantitySpinBox:
        """A spin box for a quantity (value and range in mm; shown in the display units)."""
        s = QuantitySpinBox(kind, minimum=lo, maximum=hi, decimals=dec, value=val)
        s.setMinimumHeight(TOUCH_MIN - 8)
        return s

    def _spin(self, lo: float, hi: float, val: float, suffix: str, dec: int = 1) -> QDoubleSpinBox:
        s = QDoubleSpinBox()
        s.setRange(lo, hi)
        s.setDecimals(dec)
        s.setValue(val)
        s.setSuffix(suffix)
        s.setMinimumHeight(TOUCH_MIN - 8)
        return s

    # ------------------------------------------------------------------ model
    @property
    def ext(self) -> Any:
        e = self.window_.extension("ext_nest") if hasattr(self.window_, "extension") else None
        return e[0] if isinstance(e, tuple) else e

    @property
    def job(self) -> NestJob:
        ext = self.ext
        if ext is None:
            if not hasattr(self, "_own_job"):
                self._own_job = NestJob()
            return self._own_job
        return ext.job

    def _provider(self, name: str) -> Any:
        hooks = getattr(self.window_, "hooks", None)
        fn = hooks.provider(name) if hooks is not None else None
        return fn() if fn is not None else None

    @property
    def remnants(self) -> Any:
        return self._provider("remnants")

    @property
    def queue(self) -> Any:
        return self._provider("queue")

    def showEvent(self, ev) -> None:  # noqa: N802 - Qt API
        super().showEvent(ev)
        self.refresh()

    def refresh(self) -> None:
        job = self.job
        p = job.params
        self._prefill_material()
        self._sync = True
        self.spacing.setValue(p.spacing)
        self.margin.setValue(p.margin)
        step = float(p.rotation_step if 0 < p.rotation_step < 360 else 0.0)
        i = self.rot.findData(step)
        if i < 0:                                # a step of its own (e.g. 30°): kept, not lost
            self.rot.addItem(f"{step:g}°", step)
            i = self.rot.count() - 1
        self.rot.setCurrentIndex(i)
        self.accuracy.setValue(p.accuracy)
        self.cell.setValue(p.resolution or 0.0)
        self.engine.setCurrentIndex(max(0, self.engine.findData(p.engine)))
        self.time_limit.setValue(p.time_limit_s)
        self.common_line.setChecked(p.common_line)
        self.share_min.setValue(p.share_edge_min_len)
        self.refresh_derived()
        self.part_in_part.setChecked(p.part_in_part)
        self.mirror.setChecked(p.allow_mirror)
        self.gravity.setCurrentIndex(max(0, self.gravity.findData(p.gravity)))
        self.grain.setCurrentIndex(max(0, self.grain.findData(p.grain)))
        self.scrap.setCurrentIndex(max(0, self.scrap.findData(p.scrap_cut)))
        self.scrap_pitch.setValue(p.scrap_pitch)
        self.remnant_cut.setChecked(p.remnant_cut)
        self.remnant_min.setValue(p.remnant_min_width)
        self.lead_fix.setChecked(p.lead_fix)
        self.tip_check.setChecked(p.tip_check)
        self.parts.setRowCount(len(job.parts))
        for r, np_ in enumerate(job.parts):
            vals = [np_.name, str(np_.quantity), "" if np_.max_quantity is None else str(np_.max_quantity),
                    str(np_.priority)]
            for c, v in enumerate(vals):
                self.parts.setItem(r, c, QTableWidgetItem(v))
            self.parts.setCellWidget(r, 4, self._rotation_combo(np_))
            it = QTableWidgetItem("")
            it.setFlags((it.flags() | Qt.ItemIsUserCheckable) & ~Qt.ItemIsEditable)
            it.setCheckState(Qt.Checked if np_.mirror else Qt.Unchecked)
            self.parts.setItem(r, 5, it)
        self._sync = False
        self.refresh_stock()
        self._show_run(self.run)

    def refresh_stock(self) -> None:
        w = self.window_
        self._sync = True
        self.stock.clear()
        job = self.job
        used_remnants = {s.extra.get("remnant_id") for s in job.sheets if s.is_remnant}
        for s in job.sheets:
            if s.is_remnant and s.extra.get("remnant_id"):
                continue
            it = QListWidgetItem(tr(w, "nestws.sheet_item", "▭ {name} {size} × {n}",
                                    name=s.name, size=size_text(s.width, s.height), n=s.quantity))
            it.setData(Qt.UserRole, ("sheet", s.id))
            it.setFlags(it.flags() | Qt.ItemIsUserCheckable)
            it.setCheckState(Qt.Checked)
            self.stock.addItem(it)
        store = self.remnants
        if store is not None:
            for r in store.available(self.material.text().strip(), self.thickness.value()):
                it = QListWidgetItem(tr(w, "nestws.remnant_item", "◩ remnant {label}", label=remnant_label(r)))
                it.setData(Qt.UserRole, ("remnant", r.id))
                it.setFlags(it.flags() | Qt.ItemIsUserCheckable)
                it.setCheckState(Qt.Checked if r.id in used_remnants else Qt.Unchecked)
                self.stock.addItem(it)
        self._sync = False

    def _stock_checked(self, it: QListWidgetItem) -> None:
        if self._sync:
            return
        kind, ident = it.data(Qt.UserRole)
        job = self.job
        on = it.checkState() == Qt.Checked
        if kind == "sheet":
            sh = job.sheet(ident)
            sh.extra["disabled"] = not on
        elif kind == "remnant":
            have = [s for s in job.sheets if s.extra.get("remnant_id") == ident]
            if on and not have and self.remnants is not None:
                rs = self.remnants.get(ident).nest_sheet()
                job.sheets.insert(0, rs)                    # remnants are used first
                rs.id = max([s.id for s in job.sheets] + [-1]) + 1
            elif not on:
                for s in have:
                    job.sheets.remove(s)
        self._mark_dirty()

    def _mark_dirty(self) -> None:
        ext = self.ext
        if ext is not None:
            ext.dirty = True

    def _rotation_combo(self, np_) -> QComboBox:
        cb = QComboBox()
        for rid, key, text, _a, _g in ROTATIONS:
            cb.addItem(tr(self.window_, key, text), rid)
        cur = rotation_choice(np_)
        if cur == "custom":
            cb.addItem(", ".join(f"{a:g}°" for a in np_.angles or []), "custom")
        cb.setCurrentIndex(max(0, cb.findData(cur)))
        cb.currentIndexChanged.connect(lambda _i, n=np_, c=cb: self._rotation_changed(n, c))
        return cb

    def _rotation_changed(self, np_, cb: QComboBox) -> None:
        if self._sync or cb.currentData() == "custom":
            return
        set_rotation(np_, str(cb.currentData()))
        self._mark_dirty()

    def _part_edited(self, it: QTableWidgetItem) -> None:
        if self._sync:
            return
        np_ = self.job.parts[it.row()]
        if it.column() == 5:
            np_.mirror = it.checkState() == Qt.Checked
            self._mark_dirty()
            return
        txt = it.text().strip()
        try:
            if it.column() == 0:
                np_.name = txt
            elif it.column() == 1:
                np_.quantity = max(0, int(txt))
            elif it.column() == 2:
                np_.max_quantity = int(txt) if txt else None
            elif it.column() == 3:
                np_.priority = int(txt)
        except ValueError:
            self._sync = True
            it.setText({1: str(np_.quantity), 2: "" if np_.max_quantity is None else str(np_.max_quantity),
                        3: str(np_.priority)}.get(it.column(), np_.name))
            self._sync = False
        self._mark_dirty()

    def _apply_params(self) -> None:
        p = self.job.params
        p.spacing, p.margin = self.spacing.value(), self.margin.value()
        self._remember({"nest.spacing": p.spacing, "nest.margin": p.margin})
        p.rotation_step = float(self.rot.currentData() or 0.0) or 360.0
        p.engine = self.engine.currentData() or ENGINE_RASTER
        p.time_limit_s = self.time_limit.value()
        p.accuracy = self.accuracy.value()
        p.resolution = self.cell.value() or None
        p.common_line = self.common_line.isChecked()
        p.share_edge_min_len = self.share_min.value()
        cut = self.cut_width()
        # no kerf on the parts' layers: the default beam width of the strategy lines
        p.kerf = p.strategy_kerf = cut[0] if cut is not None else NestParams().strategy_kerf
        p.part_in_part = self.part_in_part.isChecked()
        p.allow_mirror = self.mirror.isChecked()
        p.gravity = self.gravity.currentData() or GRAVITY_LEFT
        p.grain = self.grain.currentData() or GRAIN_NONE
        p.scrap_cut = self.scrap.currentData() or SCRAP_OFF
        p.scrap_pitch = self.scrap_pitch.value()
        p.remnant_cut = self.remnant_cut.isChecked()
        p.remnant_min_width = self.remnant_min.value()
        p.lead_fix = self.lead_fix.isChecked()
        p.tip_check = self.tip_check.isChecked()
        self.job.extra["tip_strategy"] = self.tip_strategy()
        if not self._material_auto:
            self.job.extra["material"] = {"name": self.material.text().strip(),
                                          "thickness_mm": self.thickness.value(), "typed": True}

    def _strategy_job(self, run: NestRun) -> NestJob:
        """The run's job with the cutting strategy as set now (it needs no new nesting run)."""
        self._apply_params()
        job = copy.copy(run.job)
        job.params = copy.copy(run.job.params)
        for k in STRATEGY_FIELDS:
            setattr(job.params, k, getattr(self.job.params, k))
        return job

    def strategy_options(self) -> dict:
        """Keyword arguments of ``services.nesting.sheet_document`` for the queue / drawing."""
        self._apply_params()
        return {"bed": self.bed(), "tip_strategy": str(self.job.extra.get("tip_strategy", "joint"))}

    # ------------------------------------------------------------------ actions
    # ---- intake entry points (Import & orders track: recognised parts, several files, CSV)
    def _orders(self) -> Any:
        e = self.window_.extension("orders") if hasattr(self.window_, "extension") else None
        return e[0] if isinstance(e, tuple) else e

    def add_from_drawing(self) -> int:
        """The drawing's recognised parts (outline + holes + features, identical parts counted;
        the selection, else everything), after the review dialog.  Returns the parts added."""
        orders = self._orders()
        if orders is None:                       # without the orders plugin: one part per object
            ext = self.ext
            n = ext.add_part_from_selection() if ext is not None else 0
            self.refresh()
            return n
        doc = self.window_.document
        sel = [i for i, p in enumerate(doc.parts) if p.selected and p.contours]
        nps = orders.recognize_drawing(sel or None)
        for np_ in nps:
            self.job.add_part(np_)
        if nps:
            self._mark_dirty()
            self.status.setText(trn(self.window_, "nestws.msg.recognized", sum(p.quantity for p in nps), k=len(nps)))
        self.refresh()
        return len(nps)

    def import_part(self, path: Optional[Any] = None) -> int:
        """Import drawings (several at once) as recognised parts, or a parts list (.csv) into
        the Orders tab.  ``path``: a path or a list of paths (None: the file dialog)."""
        w = self.window_
        if path is None:
            paths, _ = QFileDialog.getOpenFileNames(w, tr(w, "nestws.btn.import", "Import file..."), "",
                                                    "Parts (*.dxf *.chf *.svg *.csv);;All (*)")
        else:
            paths = [path] if isinstance(path, (str, os.PathLike)) else list(path)
        paths = [str(p) for p in paths if p]
        if not paths:
            return 0
        orders = self._orders()
        if orders is None:
            ext = self.ext
            n = sum(ext.import_part(p) for p in paths) if ext is not None else 0
            self.refresh()
            return n
        from mlaser.services.orders import lines_from_files, nest_parts_for
        csvs = [p for p in paths if p.lower().endswith((".csv", ".txt"))]
        for p in csvs:
            orders.import_csv(p)
        lines = lines_from_files([p for p in paths if p not in csvs])
        notes: list[str] = []          # drawings that were not in mm (scaled; the operator is told)
        nps, problems = nest_parts_for(lines, orders.rules(), notes=notes)
        for np_ in nps:
            self.job.add_part(np_)
        for msg in notes + problems:
            self.ctx.log(tr(w, "nestws.msg.problem", "nest: {problem}", problem=msg))
        if nps:
            self._mark_dirty()
        lines_out = [trn(w, "nestws.msg.imported", sum(p.quantity for p in nps), k=len(lines))]
        self.status.setText("\n".join(lines_out + notes + problems))
        self.refresh()
        return len(nps)

    def dragEnterEvent(self, ev) -> None:  # noqa: N802 - Qt API
        if ev.mimeData().hasUrls():
            ev.acceptProposedAction()

    def dropEvent(self, ev) -> None:  # noqa: N802 - Qt API
        paths = [u.toLocalFile() for u in ev.mimeData().urls() if u.isLocalFile()]
        if paths:
            self.import_part(paths)
        ev.acceptProposedAction()

    # ---- material: one place (the layers' technology, the Process selection)
    def _material_typed(self, *_a) -> None:
        if not self._prefilling:
            self._material_auto = False

    def _prefill_material(self) -> None:
        """Material and thickness from the technology on the drawing's layers while the operator
        has not typed one; the completer offers the technology database's materials."""
        orders = self._orders()
        store = orders.store() if orders is not None else None
        if store is not None and self.material.completer() is None:
            try:
                comp = QCompleter(list(store.materials()), self.material)
                comp.setCaseSensitivity(Qt.CaseInsensitive)
                self.material.setCompleter(comp)
            except Exception:  # noqa: BLE001 - a completion is a convenience
                pass
        saved = self.job.extra.get("material")
        if isinstance(saved, dict) and self._material_auto and saved.get("typed"):
            # the job's own material and thickness (saved with the job: WORK_ITEMS R-5)
            self._prefilling = True
            try:
                self.material.setText(str(saved.get("name", "")))
                self.thickness.setValue(float(saved.get("thickness_mm", 0.0) or 0.0))
            finally:
                self._prefilling = False
            self._material_auto = False
        if not self._material_auto:
            return
        from mlaser.services.material_check import layer_techs
        keys = {(r["key"].get("material", ""), float(r["key"].get("thickness_mm", 0.0) or 0.0))
                for r in layer_techs(self.window_.document).values() if r and isinstance(r.get("key"), dict)}
        if len(keys) == 1:
            m, t = next(iter(keys))
            if m != self.material.text() or abs(t - self.thickness.value()) > 1e-9:
                self._prefilling = True
                try:
                    self.material.setText(m)
                    self.thickness.setValue(t)
                finally:
                    self._prefilling = False

    def apply_technology(self) -> Any:
        """Apply the technology of the material and thickness above to the layers the nest
        parts use (the Process workspace shows it as applied)."""
        orders = self._orders()
        if orders is None:
            return None
        tech = orders.use_technology(self.material.text().strip(), self.thickness.value(), list(self.job.parts))
        if tech is None:
            self.status.setText(tr(self.window_, "nestws.msg.no_tech", "No technology for {material} {t}",
                                   material=self.material.text().strip() or "?",
                                   t=thickness_text(self.thickness.value())))
        return tech

    def remove_part(self) -> None:
        rows = sorted({i.row() for i in self.parts.selectedIndexes()}, reverse=True)
        for r in rows:
            del self.job.parts[r]
        if rows:
            self._mark_dirty()
            self.refresh()

    def add_sheet(self) -> NestSheet:
        sh = self.job.add_sheet(NestSheet(self.sheet_w.value(), self.sheet_h.value(), self.sheet_n.value()))
        self._remember({"nest.sheet_width": sh.width, "nest.sheet_height": sh.height})
        self._mark_dirty()
        self.refresh_stock()
        return sh

    def _nest_job(self) -> NestJob:
        """The project as the engine gets it: unchecked sheets left out."""
        job = copy.copy(self.job)
        job.sheets = [s for s in self.job.sheets if not s.extra.get("disabled")]
        return job

    def start(self) -> bool:
        w = self.window_
        self._apply_params()
        job = self._nest_job()
        doc = getattr(w, "document", None)
        if not job.parts and doc is not None and any(p.contours for p in doc.parts):
            # the drawing's parts are the parts to nest (one action fewer, UX 13)
            if self.add_from_drawing():
                job = self._nest_job()
        if not job.parts:
            self.status.setText(tr(w, "nestws.msg.no_parts", "Add parts first (from the drawing or a file)."))
            return False
        if not job.sheets:
            from ..ext_nest import default_sheet
            job.sheets = [default_sheet(getattr(w, "config", None))]
            self.job.add_sheet(job.sheets[0])
            self.refresh_stock()
        ok = self.service.start(job, self._done, self._failed, self._progress)
        if ok:
            self.status.setText(tr(w, "nestws.msg.running", "Nesting..."))
            self.progress.setValue(0)
        self._update_buttons()
        return ok

    def _progress(self, frac: float, msg: str) -> None:
        self.progress.setValue(int(1000 * min(1.0, frac)))
        if msg:
            self.status.setText(msg)

    def _failed(self, exc: BaseException) -> None:
        self.status.setText(tr(self.window_, "nestws.msg.failed", "Nesting failed: {err}", err=exc))
        self._update_buttons()

    def _done(self, run: NestRun) -> None:
        self.progress.setValue(1000)
        ext = self.ext
        if ext is not None:
            ext.job.result = run.result
            ext.dirty = True
            try:
                ext.panel.refresh()
            except RuntimeError:
                pass
        for note in run.result.notes:
            self.ctx.log(f"nest: {note}")
        self.run = run
        w = self.window_
        self.status.setText(tr(w, "nestws.msg.done",
                               "Run {n}: {parts} on {sheets}, utilisation {util:.1f} %, {unplaced} unplaced, {t:.1f} s",
                               n=run.number, parts=trn(w, "nestws.n_parts", run.placed),
                               sheets=trn(w, "nestws.n_sheets", run.sheets), util=util_pct(run.utilisation),
                               unplaced=run.unplaced, t=run.elapsed_s))
        self._show_run(run)
        self._update_buttons()

    def _show_run(self, run: Optional[NestRun]) -> None:
        w = self.window_
        self.results.clear()
        pal = self.palette()
        if run is not None:
            for k, lay in enumerate(run.result.layouts):
                sh = run.job.sheet(lay.sheet_id)
                pm = layout_pixmap(run.job, lay, QSize(120, 72), pal)
                label = tr(w, "nestws.result_item", "Sheet {n}  {util:.1f} %  ·  {parts}\n{sheet}",
                           n=k + 1, util=util_pct(lay.utilisation), parts=trn(w, "nestws.n_parts", len(lay.placements)),
                           sheet=sh.extra.get("remnant_id") or size_text(sh.width, sh.height))
                if lay.remnant:
                    x0, y0, x1, y1 = lay.remnant
                    label += tr(w, "nestws.leftover", "  → leftover {size}", size=size_text(x1 - x0, y1 - y0))
                it = QListWidgetItem(QIcon(pm), label)
                it.setSizeHint(QSize(260, 80))
                self.results.addItem(it)
            self.total.setText(tr(w, "nestws.total", "Total {sheets} · {util:.1f} % · {placed} placed · {unplaced} unplaced",
                                  sheets=trn(w, "nestws.n_sheets", run.sheets), util=util_pct(run.utilisation),
                                  placed=run.placed,
                                  unplaced=run.unplaced))
            if run.result.layouts:
                self.results.setCurrentRow(0)
        else:
            self.total.setText("")
            self.view.show_layout(None, None)
            self.sheet_title.setText(tr(w, "nestws.no_result", "No result yet"))
        self._fill_compare()

    def _fill_compare(self) -> None:
        runs = self.service.runs
        self.compare.blockSignals(True)
        self.compare.setRowCount(len(runs))
        best = self.service.best()
        for r, run in enumerate(runs):
            vals = [str(run.number), str(run.sheets),
                    f"{util_pct(run.utilisation):.1f} %", U.current().number(run.cut_length_mm, "long_length", 1),
                    str(run.pierces),
                    str(run.unplaced)]
            p = run.job.params
            tip = tr(self.window_, "nestws.run_tip",
                     "{engine}, spacing {spacing}, common line {cl}, part in part {pip}",
                     engine=run.engine, spacing=U.current().fmt(p.spacing, "length", trim=True),
                     cl=self._on_off(p.common_line), pip=self._on_off(p.part_in_part))
            for c, v in enumerate(vals):
                it = QTableWidgetItem(v)
                it.setToolTip(tip)
                if c == 0 and run is best:
                    # the best run: an SVG star and its words, never a font glyph ("★")
                    from ..icons import icon
                    it.setIcon(icon("star", "accent"))
                    it.setData(Qt.AccessibleTextRole, tr(self.window_, "nestws.best_run", "Run {n}, the best",
                                                         n=run.number))
                self.compare.setItem(r, c, it)
            if run is self.run:
                self.compare.selectRow(r)
        self.compare.blockSignals(False)

    def _run_selected(self) -> None:
        rows = sorted({i.row() for i in self.compare.selectedIndexes()})
        if rows and rows[0] < len(self.service.runs):
            run = self.service.runs[rows[0]]
            if run is not self.run:
                self.run = run
                ext = self.ext
                if ext is not None:
                    ext.job.result = run.result
                self._show_run(run)

    def _result_selected(self, row: int) -> None:
        if hasattr(self, "main_btn"):
            self._hand_off_text()
        run = self.run
        if run is None or not (0 <= row < len(run.result.layouts)):
            return
        lay = run.result.layouts[row]
        sh = run.job.sheet(lay.sheet_id)
        job = self._strategy_job(run)
        try:
            lines = strategy_segments(job, lay)
        except Exception as exc:  # noqa: BLE001 - a preview must not break the workspace
            self.ctx.log(f"nest: strategy preview: {exc}")
            lines = []
        self.view.show_layout(run.job, lay, lines)
        self.sheet_title.setText(tr(self.window_, "nestws.sheet_title", "Sheet {n} / {total}   {size}   {util:.1f} %",
                                    n=row + 1, total=len(run.result.layouts), size=size_text(sh.width, sh.height),
                                    util=util_pct(lay.utilisation)))

    def _update_buttons(self) -> None:
        """The buttons follow the nest; a disabled one says why (DESIGN.md §3)."""
        w = self.window_
        busy = self.service.running
        running = tr(w, "nestws.why.running", "The nest is running")
        style.set_enabled(self.nest_btn, not busy, running)
        style.set_enabled(self.cancel_btn, busy, tr(w, "nestws.why.not_running", "No nest is running"))
        has = self.run is not None and bool(self.run.result.layouts)
        no_result = tr(w, "nestws.why.no_result", "Run the nest first")
        why = running if busy else no_result if not has else ""
        style.set_enabled(self.queue_btn, not why and self.queue is not None,
                          why or tr(w, "nestws.why.no_queue", "The job queue is not available"))
        style.set_enabled(self.main_btn, not why, why)
        self._hand_off_text()

    def _hand_off_text(self) -> None:
        """The primary button names the sheet it opens ("Open sheet 2 of 3 in Run")."""
        w = self.window_
        run = self.run
        lays = run.result.layouts if run is not None else []
        if lays:
            row = min(max(0, self.results.currentRow()), len(lays) - 1)
            text = tr(w, "nestws.btn.to_run_n", "Open sheet {n} of {total} in Run", n=row + 1, total=len(lays))
        else:
            text = tr(w, "nestws.btn.to_run", "Open sheet in Run")
        if self.main_btn.text() != text:
            self.main_btn.setText(text)
            self.main_btn.setAccessibleName(text)

    def send_to_queue(self) -> list:
        w = self.window_
        run, q = self.run, self.queue
        if run is None or q is None:
            return []
        from mlaser.services.config import data_dir
        d = os.path.join(str(w.settings.get("data_dir") or data_dir()), "production", "sheets")
        name = (self.ext.path and os.path.splitext(os.path.basename(self.ext.path))[0]) if self.ext else None
        # the order references of each sheet travel with its queue entry (Import & orders);
        # the path's extension (.mlz for cutting-strategy sheets, .chf) picks the format
        from mlaser.services.orders import sheet_order_refs
        job = self._strategy_job(run)
        refs: dict[str, list] = {}

        def save(doc, path: str) -> None:
            refs[path] = sheet_order_refs(doc, job)
            if path.endswith(".mlz"):
                from mlaser.project.format import save_project
                save_project(path, doc)
            else:
                from mlaser.cam.raster_engraving import expand_document
                from mlaser.formats.chf import save_chf
                save_chf(expand_document(doc), path)
        material = self.material.text().strip()
        entries = send_to_queue(job, q, d, name or "nest", layers=copy.deepcopy(w.document.layers),
                                material=material, thickness_mm=self.thickness.value(),
                                remnants=self.remnants, strategy=self.strategy_options(), save=save)
        tagged = False
        for e in entries:
            if refs.get(e.path):
                e.extra["orders"] = refs[e.path]
                tagged = True
        if tagged:
            q.changed()
        notes = [trn(w, "nestws.msg.queued", len(entries))]
        if not material or not self.thickness.value():
            notes.append(tr(w, "nestws.msg.no_material", "no material set: the sheets are not checked "
                            "against the technology"))
        self.status.setText(" · ".join(notes))
        self.refresh_stock()
        return entries

    def to_drawing(self) -> bool:
        ext = self.ext
        run = self.run
        if ext is None or run is None:
            return False
        ext.job.result = run.result
        row = max(0, self.results.currentRow())
        base = self.window_.document
        from mlaser.services.nesting import sheet_document
        job = self._strategy_job(run)
        opts = self.strategy_options()
        lays = run.result.layouts
        if not lays:
            return False
        k = min(row, len(lays) - 1)
        doc, _info = sheet_document(job, lays[k], base.layers, **opts)
        doc.layers = copy.deepcopy(base.layers)
        # what Start names in the run bar and on the Run screen ("Sheet 1 of 3 (gear.dxf): gear × 6")
        src = (self.ext.path if self.ext is not None else None) or getattr(self.window_, "path", None)
        doc.extra["nest_sheet"] = {"n": k + 1, "total": len(lays),
                                   "source": os.path.basename(src) if src else ""}
        if self.material.text().strip() or self.thickness.value():   # the material check (Start)
            from mlaser.services.material_check import SheetSpec, set_sheet
            set_sheet(doc, SheetSpec(self.material.text().strip(), self.thickness.value(), "nest"))
        self.ctx.replace_document(doc, tr(self.window_, "nestws.undo.to_drawing", "nest result"))
        return True

    def to_run(self) -> bool:
        """The hand-off: the selected sheet becomes the drawing (undoable) and the Run workspace
        is shown, its Start naming the sheet.  Nothing starts."""
        if not self.to_drawing():
            return False
        switch = getattr(self.window_, "show_workspace", None)
        if callable(switch):
            switch("run")
        return True


def _pair(label: str, *widgets: QWidget) -> QWidget:
    """A label and its field(s) kept together on one row of a wrapping layout."""
    box = QWidget()
    lay = QHBoxLayout(box)
    lay.setContentsMargins(0, 0, 0, 0)
    if label:
        lb = QLabel(label)
        lb.setBuddy(widgets[0])
        lay.addWidget(lb)
    for wd in widgets:
        lay.addWidget(wd)
    return box


def register(ctx: Any) -> NestWorkspace:
    homes.register_home("nest.", homes.Home("nest", "job", "home.nest_job", implemented=True))
    ws = NestWorkspace(ctx)
    title = tr(ctx.window, "ws.nest", "Nest")
    ctx.add_workspace("nest", ws, title)
    ctx.register_command("workspace.nest", lambda: show_workspace(ctx, "nest", ws, title), label="ws.nest")
    return ws


__all__ = ["register", "NestWorkspace", "SheetView", "layout_pixmap", "paint_layout", "strategy_segments",
           "ROTATIONS", "rotation_choice", "set_rotation"]
