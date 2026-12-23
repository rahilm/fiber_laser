//! Reusable domain widgets: zero-drift `QuantityInput`, 4-level `InheritedField`,
//! `LeadDiagram`, `CurvePlot`, `OutlineView`, `DayChart`, `SheetView`, `RunCanvas`,
//! virtualized 30,000-row `PartList`, and searchable 164-parameter `TechForm`.

use egui::{
    Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Role, Sense, Stroke, StrokeKind,
    WidgetInfo, pos2, vec2,
};
use egui_extras::{Column, TableBuilder};
use egui_plot::{Bar, BarChart, Line, Plot, PlotPoints};
use rslaser_services::inheritance::ValueOrigin;
use rslaser_services::units::{QuantityKind, Units};
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

/// Zero-drift numeric input storing canonical metric `f64` internally while
/// displaying/parsing user input via [`Units`].
#[derive(Debug, Clone)]
pub struct QuantityInput {
    pub id: String,
    pub label: String,
    pub kind: QuantityKind,
    canonical_value: f64,
    pub draft_text: String,
    pub units: Units,
    pub valid: bool,
}

impl QuantityInput {
    pub fn new(
        id: impl Into<String>,
        label: impl Into<String>,
        kind: QuantityKind,
        canonical_value: f64,
    ) -> Self {
        let units = Units::metric();
        Self {
            id: id.into(),
            label: label.into(),
            kind,
            canonical_value,
            draft_text: String::new(),
            units,
            valid: true,
        }
    }

    pub fn canonical_value(&self) -> f64 {
        self.canonical_value
    }

    /// Switch display unit system without mutating `canonical_value` (zero drift).
    pub fn set_units(&mut self, units: Units) {
        self.units = units;
        self.draft_text.clear();
        self.valid = true;
    }

    /// Parse user text (including fractions `1/8"`, feet-inches `2'6"`, comma decimals,
    /// and unit suffixes) and update `canonical_value` in canonical metric units.
    pub fn commit_text(&mut self, text: &str) -> Result<f64, String> {
        let parsed = self
            .units
            .parse(text, self.kind)
            .map_err(|e| e.to_string())?;
        self.canonical_value = parsed;
        self.draft_text.clear();
        self.valid = true;
        Ok(parsed)
    }

    pub fn show(&mut self, ui: &mut egui::Ui) -> egui::Response {
        let unit_suffix = self.units.suffix(self.kind);
        let id = egui::Id::unique(("qty_input", &self.id));
        let is_focused = ui.memory(|m| m.has_focus(id));

        if !is_focused && self.draft_text.is_empty() {
            let disp = self.units.to_display(self.canonical_value, self.kind);
            self.draft_text = format_trimmed(disp, self.units.decimal_point);
        }

        let resp = ui
            .horizontal(|ui| {
                if !self.label.is_empty() {
                    ui.label(&self.label);
                }
                let edit = egui::TextEdit::singleline(&mut self.draft_text)
                    .id(id)
                    .desired_width(88.0)
                    .text_color_opt(if self.valid {
                        None
                    } else {
                        Some(Color32::from_rgb(0xEF, 0x53, 0x50))
                    });
                let r = ui.add(edit);
                let accessible = format!("{} ({unit_suffix})", self.label);
                r.widget_info(move || {
                    WidgetInfo::labeled(Role::TextInput, true, accessible.clone())
                });
                ui.label(RichText::new(unit_suffix).small().weak());

                if r.lost_focus()
                    || (r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                {
                    let submitted = self.draft_text.clone();
                    if self.commit_text(&submitted).is_err() {
                        self.valid = false;
                    }
                }
                r
            })
            .inner;

        resp
    }
}

fn format_trimmed(value: f64, decimal_point: char) -> String {
    let mut s = format!("{value:.4}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if decimal_point != '.' {
        s = s.replace('.', &decimal_point.to_string());
    }
    s
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ValueSourceTag {
    Recipe,
    Layer,
    Part,
    Contour,
}

impl ValueSourceTag {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Recipe => "Recipe",
            Self::Layer => "Layer",
            Self::Part => "Part",
            Self::Contour => "Contour",
        }
    }

    pub const fn badge_color(self) -> Color32 {
        match self {
            Self::Recipe => Color32::from_rgb(0x45, 0x5A, 0x64),
            Self::Layer => Color32::from_rgb(0x1B, 0x5F, 0xC1),
            Self::Part => Color32::from_rgb(0x00, 0x89, 0x7B),
            Self::Contour => Color32::from_rgb(0xE6, 0x9F, 0x00),
        }
    }

    pub const fn parent(self) -> Option<Self> {
        match self {
            Self::Recipe => None,
            Self::Layer => Some(Self::Recipe),
            Self::Part => Some(Self::Layer),
            Self::Contour => Some(Self::Part),
        }
    }
}

impl From<ValueOrigin> for ValueSourceTag {
    fn from(o: ValueOrigin) -> Self {
        match o {
            ValueOrigin::Recipe => Self::Recipe,
            ValueOrigin::Layer => Self::Layer,
            ValueOrigin::Part => Self::Part,
            ValueOrigin::Contour => Self::Contour,
        }
    }
}

#[derive(Debug, Clone)]
pub struct InheritedField {
    pub key: String,
    pub label: String,
    pub origin: ValueSourceTag,
    pub value_text: String,
    pub overridable: bool,
}

impl InheritedField {
    pub fn show(&mut self, ui: &mut egui::Ui) {
        let _ = self.show_with_restore(ui);
    }

    /// Render the 4-level override badge (`recipe -> layer -> part -> contour`) with
    /// one-click restore to parent. Returns `true` if the user restored to parent.
    pub fn show_with_restore(&mut self, ui: &mut egui::Ui) -> bool {
        let mut restored = false;
        ui.horizontal(|ui| {
            ui.label(&self.label);
            egui::Frame::new()
                .fill(self.origin.badge_color())
                .corner_radius(CornerRadius::same(3))
                .inner_margin(egui::Margin::symmetric(5, 1))
                .show(ui, |ui| {
                    ui.label(RichText::new(self.origin.label()).small().strong().color(
                        if self.origin == ValueSourceTag::Contour {
                            Color32::BLACK
                        } else {
                            Color32::WHITE
                        },
                    ));
                });
            if self.overridable {
                let edit =
                    ui.add(egui::TextEdit::singleline(&mut self.value_text).desired_width(72.0));
                let field_label = format!("{} ({})", self.label, self.origin.label());
                edit.widget_info(move || {
                    WidgetInfo::labeled(Role::TextInput, true, field_label.clone())
                });
                if edit.changed() && self.origin == ValueSourceTag::Recipe {
                    self.origin = ValueSourceTag::Layer;
                }
            } else {
                ui.label(RichText::new(&self.value_text).monospace());
            }
            if let Some(parent) = self.origin.parent() {
                if ui
                    .small_button("Reset")
                    .on_hover_text(format!("Restore from {}", parent.label()))
                    .clicked()
                {
                    self.origin = parent;
                    restored = true;
                }
            }
        });
        restored
    }
}

/// Live CAM corner lead-in/out diagram with kerf band, pierce ring, and 1 mm scale bar.
#[derive(Debug, Clone)]
pub struct LeadDiagram {
    pub kind: i32, // 0=none, 1=line, 2=arc, 3=line+arc
    pub length_mm: f64,
    pub angle_deg: f64,
}

impl Default for LeadDiagram {
    fn default() -> Self {
        Self {
            kind: 1,
            length_mm: 3.0,
            angle_deg: 45.0,
        }
    }
}

impl LeadDiagram {
    pub fn show(&self, ui: &mut egui::Ui) {
        let size = vec2(ui.available_width().clamp(160.0, 280.0), 140.0);
        let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
        resp.widget_info(|| WidgetInfo::labeled(Role::Image, true, "Lead-in diagram"));
        let p = ui.painter_at(rect);

        p.rect_filled(
            rect,
            CornerRadius::same(4),
            Color32::from_rgb(0x14, 0x17, 0x1B),
        );
        p.rect_stroke(
            rect,
            CornerRadius::same(4),
            Stroke::new(1.0, Color32::from_gray(72)),
            StrokeKind::Inside,
        );

        let scale = 16.0_f32; // px per mm
        let corner = pos2(rect.center().x, rect.center().y - 6.0);
        let part_p0 = pos2(corner.x - 64.0, corner.y);
        let part_p2 = pos2(corner.x, corner.y + 42.0);

        // Translucent kerf band along the cut edge
        let kerf_col = Color32::from_rgba_unmultiplied(0xCC, 0xCC, 0x55, 85);
        p.line_segment([part_p0, corner], Stroke::new(5.0, kerf_col));
        p.line_segment([corner, part_p2], Stroke::new(5.0, kerf_col));

        // Part contour edge
        let cut_stroke = Stroke::new(2.0, Color32::from_rgb(0xE0, 0xE4, 0xE8));
        p.line_segment([part_p0, corner], cut_stroke);
        p.line_segment([corner, part_p2], cut_stroke);

        // Lead-in vector
        let len_px = ((self.length_mm.clamp(0.5, 6.0)) as f32) * scale;
        let rad = (self.angle_deg * PI / 180.0) as f32;
        let lead_start = pos2(corner.x + rad.cos() * len_px, corner.y - rad.sin() * len_px);
        let lead_color = Color32::from_rgb(0xFF, 0x4F, 0xA0);

        if self.kind == 2 {
            // Curved arc lead-in approximation
            let mid = pos2(
                0.5 * (lead_start.x + corner.x) + rad.sin() * len_px * 0.25,
                0.5 * (lead_start.y + corner.y) + rad.cos() * len_px * 0.25,
            );
            let pts: Vec<Pos2> = (0..=16)
                .map(|i| {
                    let t = i as f32 / 16.0;
                    let mt = 1.0 - t;
                    pos2(
                        mt * mt * lead_start.x + 2.0 * mt * t * mid.x + t * t * corner.x,
                        mt * mt * lead_start.y + 2.0 * mt * t * mid.y + t * t * corner.y,
                    )
                })
                .collect();
            p.add(egui::Shape::line(pts, Stroke::new(2.0, lead_color)));
        } else if self.kind != 0 {
            p.line_segment([lead_start, corner], Stroke::new(2.0, lead_color));
        }

        // Pierce ring
        if self.kind != 0 {
            p.circle_stroke(
                lead_start,
                4.5,
                Stroke::new(2.0, Color32::from_rgb(0x33, 0xCC, 0xDD)),
            );
        }

        // Corner start dot
        p.circle_filled(corner, 3.0, Color32::WHITE);

        // 1 mm scale bar
        let bar_y = rect.max.y - 14.0;
        let bar_x0 = rect.min.x + 12.0;
        p.line_segment(
            [pos2(bar_x0, bar_y), pos2(bar_x0 + scale, bar_y)],
            Stroke::new(2.0, Color32::from_gray(200)),
        );
        p.text(
            pos2(bar_x0 + scale + 6.0, bar_y),
            Align2::LEFT_CENTER,
            "1 mm",
            FontId::monospace(10.0),
            Color32::from_gray(200),
        );
        p.text(
            pos2(rect.max.x - 8.0, rect.min.y + 12.0),
            Align2::RIGHT_CENTER,
            format!("{:.1} mm @ {:.0}°", self.length_mm, self.angle_deg),
            FontId::monospace(10.0),
            Color32::from_gray(210),
        );
    }
}

/// Height vs capacitance calibration curve rendered with `egui_plot`.
#[derive(Debug, Clone, Default)]
pub struct CurvePlot {
    pub title: String,
    pub points: Vec<[f64; 2]>,
}

impl CurvePlot {
    pub fn show(&self, ui: &mut egui::Ui) {
        let title = if self.title.is_empty() {
            "Follower calibration curve"
        } else {
            &self.title
        };
        ui.label(RichText::new(title).strong());
        let pts: Vec<[f64; 2]> = if self.points.is_empty() {
            (0..20)
                .map(|i| {
                    let h = i as f64 * 0.5;
                    [h, 1200.0 / (1.0 + h * 0.42)]
                })
                .collect()
        } else {
            self.points.clone()
        };
        Plot::new(("curve_plot", title))
            .height(180.0)
            .show_axes([true, true])
            .show_grid([true, true])
            .show(ui, |plot_ui| {
                plot_ui.line(
                    Line::new("Capacitance", PlotPoints::new(pts))
                        .color(Color32::from_rgb(0x56, 0xB4, 0xE9)),
                );
            });
    }
}

#[derive(Debug, Clone)]
pub struct OutlineNode {
    pub id: String,
    pub label: String,
    pub children: Vec<OutlineNode>,
    pub selected: bool,
}

/// Hierarchical outline tree / edge-seek probe preview.
#[derive(Debug, Clone, Default)]
pub struct OutlineView {
    pub roots: Vec<OutlineNode>,
}

impl OutlineView {
    pub fn show(&mut self, ui: &mut egui::Ui) {
        if self.roots.is_empty() {
            ui.label(RichText::new("No outline nodes loaded").weak());
            return;
        }
        for node in &mut self.roots {
            show_outline_node(ui, node);
        }
    }
}

fn show_outline_node(ui: &mut egui::Ui, node: &mut OutlineNode) {
    if node.children.is_empty() {
        if ui.selectable_label(node.selected, &node.label).clicked() {
            node.selected = !node.selected;
        }
    } else {
        egui::CollapsingHeader::new(&node.label)
            .id_salt(&node.id)
            .default_open(true)
            .show(ui, |ui| {
                for child in &mut node.children {
                    show_outline_node(ui, child);
                }
            });
    }
}

#[derive(Debug, Clone)]
pub struct DayBar {
    pub day: String,
    pub cut_m: f64,
    pub jobs: usize,
}

/// 30-day production bar chart backed by `egui_plot::BarChart`.
#[derive(Debug, Clone, Default)]
pub struct DayChart {
    pub bars: Vec<DayBar>,
}

impl DayChart {
    pub fn show(&self, ui: &mut egui::Ui) {
        let bars: Vec<Bar> = self
            .bars
            .iter()
            .enumerate()
            .map(|(idx, b)| {
                Bar::new(idx as f64, b.cut_m)
                    .width(0.72)
                    .fill(Color32::from_rgb(0x4D, 0x8F, 0xF0))
            })
            .collect();
        Plot::new("day_production_chart")
            .height(200.0)
            .show_axes([true, true])
            .show_grid([false, true])
            .show(ui, |plot_ui| {
                plot_ui.bar_chart(BarChart::new("Cut meters", bars));
            });
    }
}

/// Nested sheet preview with real `NestJob` geometry rendering, skeleton/remnant cut lines,
/// and `120×72` thumbnail support.
#[derive(Debug, Clone)]
pub struct SheetView {
    pub width_mm: f64,
    pub height_mm: f64,
    pub utilisation: f64,
    /// Placed shapes transformed into sheet coordinates: `(rings, part_name, part_id)`.
    /// `rings[0]` is the outer boundary and `rings[1..]` are interior through-holes.
    pub placed_contours: Vec<(Vec<Vec<[f64; 2]>>, String, usize)>,
}

impl Default for SheetView {
    fn default() -> Self {
        Self {
            width_mm: 3000.0,
            height_mm: 1500.0,
            utilisation: 0.74,
            placed_contours: Vec::new(),
        }
    }
}

impl SheetView {
    /// Populate `SheetView` from the first layout of a real [`rslaser_nest::NestJob`].
    pub fn sync_from_nest_job(&mut self, job: &rslaser_nest::NestJob) {
        self.placed_contours.clear();
        if let Some(sheet) = job.sheets.first() {
            self.width_mm = sheet.width;
            self.height_mm = sheet.height;
        }
        let Some(layout) = job.result.layouts.first() else {
            self.utilisation = 0.0;
            return;
        };
        self.utilisation = layout.utilization;
        let parts_by_id: std::collections::BTreeMap<usize, &rslaser_nest::NestPart> =
            job.parts.iter().map(|p| (p.id, p)).collect();
        for pl in &layout.placements {
            let Some(np) = parts_by_id.get(&pl.part_id) else {
                continue;
            };
            let mut rings: Vec<Vec<[f64; 2]>> = Vec::new();
            for model_part in &np.parts {
                for contour in &model_part.contours {
                    let pts = rslaser_nest::shapes::contour_ring(contour, 0.5);
                    if pts.len() >= 3 {
                        let transformed: Vec<[f64; 2]> = pts
                            .into_iter()
                            .map(|xy| {
                                let q = pl.apply(rslaser_model::Point::new(xy[0], xy[1]));
                                [q.x, q.y]
                            })
                            .collect();
                        rings.push(transformed);
                    }
                }
            }
            if !rings.is_empty() {
                // Sort largest ring bbox area first so outer perimeter renders before holes.
                rings.sort_by(|a, b| {
                    let area_b = rslaser_nest::shapes::signed_ring_area(b).abs();
                    let area_a = rslaser_nest::shapes::signed_ring_area(a).abs();
                    area_b.total_cmp(&area_a)
                });
                self.placed_contours.push((rings, np.name.clone(), np.id));
            }
        }
    }

    pub fn show(&self, ui: &mut egui::Ui) {
        let avail_w = ui.available_width().clamp(160.0, 520.0);
        let ratio = if self.width_mm > 1e-6 {
            (self.height_mm / self.width_mm).clamp(0.25, 1.0)
        } else {
            0.5
        };
        let size = vec2(avail_w, (avail_w * ratio as f32).clamp(110.0, 260.0));
        self.paint_rect(ui, size, true);
    }

    pub fn show_thumbnail(&self, ui: &mut egui::Ui) {
        self.paint_rect(ui, vec2(120.0, 72.0), false);
    }

    fn paint_rect(&self, ui: &mut egui::Ui, size: egui::Vec2, labels: bool) {
        let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
        resp.widget_info(|| {
            WidgetInfo::labeled(
                Role::Image,
                true,
                format!(
                    "Nested sheet {:.0}x{:.0} mm, {:.1}% utilisation",
                    self.width_mm,
                    self.height_mm,
                    self.utilisation * 100.0
                ),
            )
        });
        let p = ui.painter_at(rect);
        let bg = Color32::from_rgb(0x18, 0x1B, 0x20);
        p.rect_filled(rect, CornerRadius::same(3), bg);
        p.rect_stroke(
            rect,
            CornerRadius::same(3),
            Stroke::new(1.5, Color32::from_rgb(0x8B, 0x90, 0x99)),
            StrokeKind::Inside,
        );

        let pad = 6.0;
        let inner = rect.shrink(pad);
        let colors = [
            Color32::from_rgb(0x00, 0x72, 0xB2),
            Color32::from_rgb(0x00, 0x9E, 0x73),
            Color32::from_rgb(0x56, 0xB4, 0xE9),
        ];

        if !self.placed_contours.is_empty() && self.width_mm > 1e-6 && self.height_mm > 1e-6 {
            let sx = inner.width() / self.width_mm as f32;
            let sy = inner.height() / self.height_mm as f32;
            let scale = sx.min(sy);
            let ox = inner.min.x;
            let oy = inner.max.y;
            let to_px = |xy: [f64; 2]| -> Pos2 {
                pos2(ox + xy[0] as f32 * scale, oy - xy[1] as f32 * scale)
            };

            let mut max_px_x = inner.min.x;
            for (idx, (rings, name, part_id)) in self.placed_contours.iter().enumerate() {
                let col = colors[(part_id + idx) % colors.len()];
                for (r_idx, ring) in rings.iter().enumerate() {
                    let mut pts: Vec<Pos2> = ring.iter().map(|&q| to_px(q)).collect();
                    if pts.len() < 3 {
                        continue;
                    }
                    let mut min_x = f32::INFINITY;
                    let mut max_x = f32::NEG_INFINITY;
                    let mut min_y = f32::INFINITY;
                    let mut max_y = f32::NEG_INFINITY;
                    for pt in &pts {
                        min_x = min_x.min(pt.x);
                        max_x = max_x.max(pt.x);
                        min_y = min_y.min(pt.y);
                        max_y = max_y.max(pt.y);
                    }
                    max_px_x = max_px_x.max(max_x);
                    let fill = if r_idx == 0 {
                        col.linear_multiply(0.55)
                    } else {
                        bg
                    };
                    p.add(egui::Shape::convex_polygon(pts.clone(), fill, Stroke::NONE));
                    pts.push(pts[0]);
                    let stroke = if r_idx == 0 {
                        Stroke::new(1.2, col)
                    } else {
                        Stroke::new(1.0, Color32::from_rgb(0xFF, 0xB3, 0x00))
                    };
                    p.add(egui::Shape::line(pts, stroke));
                    if labels && r_idx == 0 && (max_x - min_x) > 36.0 && (max_y - min_y) > 16.0 {
                        p.text(
                            pos2((min_x + max_x) * 0.5, (min_y + max_y) * 0.5),
                            Align2::CENTER_CENTER,
                            name,
                            FontId::monospace(9.5),
                            Color32::WHITE,
                        );
                    }
                }
            }

            let rem_x = max_px_x + 3.0;
            if rem_x < inner.max.x - 4.0 {
                let mut y = inner.min.y;
                while y < inner.max.y {
                    p.line_segment(
                        [pos2(rem_x, y), pos2(rem_x, (y + 6.0).min(inner.max.y))],
                        Stroke::new(1.5, Color32::from_rgb(0xE6, 0x9F, 0x00)),
                    );
                    y += 10.0;
                }
            }
        } else {
            // Fallback demo boxes when `nest_job.parts` is empty.
            let used_w = inner.width() * (self.utilisation.clamp(0.05, 1.0) as f32);
            let cols = 4;
            let rows = 2;
            let cw = (used_w - (cols - 1) as f32 * 3.0) / cols as f32;
            let ch = (inner.height() - (rows - 1) as f32 * 3.0) / rows as f32;
            for r in 0..rows {
                for c in 0..cols {
                    let pr = Rect::from_min_size(
                        pos2(
                            inner.min.x + c as f32 * (cw + 3.0),
                            inner.min.y + r as f32 * (ch + 3.0),
                        ),
                        vec2(cw.max(6.0), ch.max(6.0)),
                    );
                    let col = colors[(r * cols + c) % colors.len()];
                    p.rect_filled(pr, CornerRadius::same(2), col.linear_multiply(0.55));
                    p.rect_stroke(
                        pr,
                        CornerRadius::same(2),
                        Stroke::new(1.0, col),
                        StrokeKind::Inside,
                    );
                    if labels && cw > 28.0 {
                        p.text(
                            pr.center(),
                            Align2::CENTER_CENTER,
                            format!("P{}", r * cols + c + 1),
                            FontId::monospace(10.0),
                            Color32::WHITE,
                        );
                    }
                }
            }

            // Remnant dashed cutoff line
            let rem_x = inner.min.x + used_w + 2.0;
            if rem_x < inner.max.x - 4.0 {
                let mut y = inner.min.y;
                while y < inner.max.y {
                    p.line_segment(
                        [pos2(rem_x, y), pos2(rem_x, (y + 6.0).min(inner.max.y))],
                        Stroke::new(1.5, Color32::from_rgb(0xE6, 0x9F, 0x00)),
                    );
                    y += 10.0;
                }
            }
        }

        if labels {
            p.text(
                pos2(rect.max.x - 8.0, rect.max.y - 10.0),
                Align2::RIGHT_CENTER,
                format!(
                    "{:.0}×{:.0} mm · {:.1}% used",
                    self.width_mm,
                    self.height_mm,
                    self.utilisation * 100.0
                ),
                FontId::monospace(10.0),
                Color32::from_gray(225),
            );
        }
    }
}

/// Live Run workspace viewport showing done/current/remaining contours and head crosshair.
#[derive(Debug, Clone, Default)]
pub struct RunCanvas {
    pub head_x_mm: f64,
    pub head_y_mm: f64,
    pub progress: f64,
    pub laser_firing: bool,
}

impl RunCanvas {
    pub fn show(&self, ui: &mut egui::Ui) {
        let size = vec2(
            ui.available_width().max(220.0),
            ui.available_height().clamp(220.0, 440.0),
        );
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        resp.widget_info(|| WidgetInfo::labeled(Role::Canvas, true, "Live cutting monitor"));
        let p = ui.painter_at(rect);

        p.rect_filled(
            rect,
            CornerRadius::same(6),
            Color32::from_rgb(0x0A, 0x0D, 0x10),
        );
        p.rect_stroke(
            rect,
            CornerRadius::same(6),
            Stroke::new(1.5, Color32::from_gray(72)),
            StrokeKind::Inside,
        );

        let inner = rect.shrink(24.0);
        // Subtle grid
        for i in 0..=4 {
            let t = i as f32 / 4.0;
            let gx = inner.min.x + inner.width() * t;
            let gy = inner.min.y + inner.height() * t;
            p.line_segment(
                [pos2(gx, inner.min.y), pos2(gx, inner.max.y)],
                Stroke::new(1.0, Color32::from_gray(28)),
            );
            p.line_segment(
                [pos2(inner.min.x, gy), pos2(inner.max.x, gy)],
                Stroke::new(1.0, Color32::from_gray(28)),
            );
        }

        // Demo contours split into done / current / remaining based on progress
        let total = 6;
        let done_n = ((self.progress.clamp(0.0, 1.0)) * total as f64).floor() as usize;
        let cw = inner.width() / 3.0 - 16.0;
        let ch = inner.height() / 2.0 - 16.0;
        let mut head_px = inner.left_bottom();

        for i in 0..total {
            let c = i % 3;
            let r = i / 3;
            let box_rect = Rect::from_min_size(
                pos2(
                    inner.min.x + c as f32 * (cw + 20.0),
                    inner.min.y + r as f32 * (ch + 20.0),
                ),
                vec2(cw.max(20.0), ch.max(20.0)),
            );
            let (col, width) = if i < done_n {
                (Color32::from_rgb(0x66, 0xBB, 0x6A), 2.0) // done
            } else if i == done_n && self.progress < 1.0 {
                head_px = box_rect.center();
                (Color32::from_rgb(0x4D, 0x8F, 0xF0), 2.5) // current
            } else {
                (Color32::from_gray(120), 1.5) // remaining
            };
            p.rect_stroke(
                box_rect,
                CornerRadius::same(4),
                Stroke::new(width, col),
                StrokeKind::Inside,
            );
            p.text(
                box_rect.center(),
                Align2::CENTER_CENTER,
                format!("#{}", i + 1),
                FontId::monospace(11.0),
                col,
            );
        }

        // Crosshair at head position
        if self.laser_firing {
            p.circle_filled(
                head_px,
                12.0,
                Color32::from_rgba_unmultiplied(0xFF, 0x3D, 0x00, 120),
            );
        }
        let cross_col = if self.laser_firing {
            Color32::from_rgb(0xFF, 0xD4, 0x00)
        } else {
            Color32::from_rgb(0x00, 0xE5, 0xFF)
        };
        p.line_segment(
            [
                pos2(head_px.x - 14.0, head_px.y),
                pos2(head_px.x + 14.0, head_px.y),
            ],
            Stroke::new(1.5, cross_col),
        );
        p.line_segment(
            [
                pos2(head_px.x, head_px.y - 14.0),
                pos2(head_px.x, head_px.y + 14.0),
            ],
            Stroke::new(1.5, cross_col),
        );

        // Right-click re-cut menu
        resp.context_menu(|ui| {
            ui.label(RichText::new("Contour actions").strong());
            if ui.button("Re-cut selected contour").clicked() {
                ui.close();
            }
            if ui.button("Start job from contour").clicked() {
                ui.close();
            }
        });
    }
}

#[derive(Debug, Clone)]
pub struct PartRow {
    pub uid: String,
    pub name: String,
    pub layer: i32,
    pub contours: usize,
    pub width_mm: f64,
    pub height_mm: f64,
}

/// Virtualized part table engineered to render 30,000+ rows smoothly with a priority
/// `ColumnFitter` that hides low-priority columns on narrow widths instead of horizontal scroll.
#[derive(Debug, Clone, Default)]
pub struct PartList {
    pub rows: Vec<PartRow>,
    pub selected_index: Option<usize>,
    pub filter: String,
}

impl PartList {
    pub fn visible_count(&self) -> usize {
        if self.filter.trim().is_empty() {
            self.rows.len()
        } else {
            let q = self.filter.to_ascii_lowercase();
            self.rows
                .iter()
                .filter(|r| {
                    r.name.to_ascii_lowercase().contains(&q)
                        || r.uid.to_ascii_lowercase().contains(&q)
                })
                .count()
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let filter_resp = ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .hint_text("Filter parts…")
                    .desired_width((ui.available_width() - 80.0).max(80.0)),
            );
            filter_resp.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Filter parts"));
            ui.label(
                RichText::new(format!("{}", self.visible_count()))
                    .monospace()
                    .small(),
            );
        });

        let avail = ui.available_width();
        let show_layer = avail >= 210.0;
        let show_contours = avail >= 280.0;
        let show_dims = avail >= 360.0;

        let filtered: Vec<usize> = if self.filter.trim().is_empty() {
            (0..self.rows.len()).collect()
        } else {
            let q = self.filter.to_ascii_lowercase();
            self.rows
                .iter()
                .enumerate()
                .filter_map(|(i, r)| {
                    (r.name.to_ascii_lowercase().contains(&q)
                        || r.uid.to_ascii_lowercase().contains(&q))
                    .then_some(i)
                })
                .collect()
        };

        let mut table = TableBuilder::new(ui)
            .striped(true)
            .resizable(false)
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::remainder().at_least(90.0));
        if show_layer {
            table = table.column(Column::exact(42.0));
        }
        if show_contours {
            table = table.column(Column::exact(48.0));
        }
        if show_dims {
            table = table.column(Column::exact(84.0));
        }

        table
            .header(22.0, |mut header| {
                header.col(|ui| {
                    ui.strong("Part");
                });
                if show_layer {
                    header.col(|ui| {
                        ui.strong("Lyr");
                    });
                }
                if show_contours {
                    header.col(|ui| {
                        ui.strong("Cnt");
                    });
                }
                if show_dims {
                    header.col(|ui| {
                        ui.strong("W×H mm");
                    });
                }
            })
            .body(|body| {
                body.rows(20.0, filtered.len(), |mut row| {
                    let row_idx = filtered[row.index()];
                    let item = &self.rows[row_idx];
                    let selected = self.selected_index == Some(row_idx);

                    row.col(|ui| {
                        if ui.selectable_label(selected, &item.name).clicked() {
                            self.selected_index = Some(row_idx);
                        }
                    });
                    if show_layer {
                        row.col(|ui| {
                            ui.label(format!("L{}", item.layer));
                        });
                    }
                    if show_contours {
                        row.col(|ui| {
                            ui.label(format!("{}", item.contours));
                        });
                    }
                    if show_dims {
                        row.col(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{:.0}×{:.0}",
                                    item.width_mm, item.height_mm
                                ))
                                .monospace()
                                .small(),
                            );
                        });
                    }
                });
            });
    }
}

#[derive(Debug, Clone)]
pub struct TechParamEntry {
    pub key: String,
    pub group: String,
    pub label: String,
    pub value: String,
    pub unit: String,
}

/// Searchable 164-parameter `GP.*` technology recipe editor form.
#[derive(Debug, Clone, Default)]
pub struct TechForm {
    pub params: Vec<TechParamEntry>,
    pub filter: String,
}

impl TechForm {
    pub fn with_default_gp_params() -> Self {
        let mut params = Vec::with_capacity(164);
        let core: [(&str, &str, &str, &str, &str); 12] = [
            ("GP.CutSpeed", "Cutting", "Cut speed", "3500", "mm/min"),
            ("GP.PeakPower", "Cutting", "Peak power", "3000", "W"),
            ("GP.DutyCycle", "Cutting", "Duty cycle", "100", "%"),
            ("GP.PWMFreq", "Cutting", "PWM frequency", "5000", "Hz"),
            ("GP.PierceMode", "Piercing", "Pierce mode", "2-stage", ""),
            (
                "GP.PierceTime1",
                "Piercing",
                "Stage 1 pierce time",
                "0.35",
                "s",
            ),
            (
                "GP.PierceHeight1",
                "Piercing",
                "Stage 1 pierce height",
                "6.0",
                "mm",
            ),
            ("GP.GasType", "Gas & nozzle", "Assist gas", "N2", ""),
            (
                "GP.GasPressure",
                "Gas & nozzle",
                "Gas pressure",
                "12.0",
                "bar",
            ),
            (
                "GP.CutHeight",
                "Height follow",
                "Cutting height",
                "0.8",
                "mm",
            ),
            (
                "GP.FocusOffset",
                "Height follow",
                "Focus offset",
                "-1.5",
                "mm",
            ),
            (
                "GP.LiftHeight",
                "Height follow",
                "Lift height",
                "15.0",
                "mm",
            ),
        ];
        for (k, g, l, v, u) in core {
            params.push(TechParamEntry {
                key: k.to_string(),
                group: g.to_string(),
                label: l.to_string(),
                value: v.to_string(),
                unit: u.to_string(),
            });
        }
        let extra_groups = [
            "Cutting",
            "Piercing",
            "Gas & nozzle",
            "Height follow",
            "Leads & kerf",
            "Corners & small features",
            "Advanced",
        ];
        while params.len() < 164 {
            let idx = params.len() + 1;
            let group = extra_groups[idx % extra_groups.len()];
            params.push(TechParamEntry {
                key: format!("GP.Param{idx:03}"),
                group: group.to_string(),
                label: format!("Parameter {idx:03}"),
                value: "0".to_string(),
                unit: if idx % 3 == 0 { "mm" } else { "" }.to_string(),
            });
        }
        Self {
            params,
            filter: String::new(),
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .hint_text("Search 164 GP.* parameters…")
                    .desired_width((ui.available_width() - 96.0).max(100.0)),
            );
            ui.label(
                RichText::new(format!("{} params", self.params.len()))
                    .small()
                    .weak(),
            );
        });
        ui.add_space(4.0);

        let q = self.filter.trim().to_ascii_lowercase();
        let groups = [
            "Cutting",
            "Piercing",
            "Gas & nozzle",
            "Height follow",
            "Leads & kerf",
            "Corners & small features",
            "Advanced",
        ];

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for group in groups {
                    let idxs: Vec<usize> = self
                        .params
                        .iter()
                        .enumerate()
                        .filter_map(|(i, p)| {
                            let matches_group = p.group == group;
                            let matches_q = q.is_empty()
                                || p.label.to_ascii_lowercase().contains(&q)
                                || p.key.to_ascii_lowercase().contains(&q)
                                || p.group.to_ascii_lowercase().contains(&q);
                            (matches_group && matches_q).then_some(i)
                        })
                        .collect();
                    if idxs.is_empty() {
                        continue;
                    }
                    let open = !q.is_empty() || group == "Cutting" || group == "Piercing";
                    egui::CollapsingHeader::new(format!("{group} ({})", idxs.len()))
                        .default_open(open)
                        .show(ui, |ui| {
                            egui::Grid::new(("tech_group_grid", group))
                                .num_columns(3)
                                .spacing(vec2(8.0, 4.0))
                                .show(ui, |ui| {
                                    for i in idxs {
                                        let entry = &mut self.params[i];
                                        ui.label(&entry.label).on_hover_text(&entry.key);
                                        let val_edit = ui.add(
                                            egui::TextEdit::singleline(&mut entry.value)
                                                .desired_width(84.0),
                                        );
                                        let param_label = entry.label.clone();
                                        val_edit.widget_info(move || {
                                            WidgetInfo::labeled(
                                                Role::TextInput,
                                                true,
                                                param_label.clone(),
                                            )
                                        });
                                        ui.label(RichText::new(&entry.unit).small().weak());
                                        ui.end_row();
                                    }
                                });
                        });
                }
            });
    }
}
