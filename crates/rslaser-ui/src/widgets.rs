//! Reusable domain widgets: zero-drift `QuantityInput`, 4-level `InheritedField`,
//! `LeadDiagram` (backed by `rslaser_cam_nc::cam::leads`), `CurvePlot`, `OutlineView`,
//! `DayChart`, concave-safe `SheetView` (triangulated `egui::Shape::Mesh`), `RunCanvas`
//! (real document contours + recut/resume), virtualized 8-column `PartList` with Python
//! filter grammar, and real 164-parameter `TechForm` loaded from `ParamRegistry::embedded()`.

use crate::shell::{ThemeTokens, current_theme_from_ctx};
use egui::{
    Align2, Color32, CornerRadius, FontId, Mesh, Pos2, Rect, RichText, Role, Sense, Stroke,
    StrokeKind, TextureId, WidgetInfo, pos2, vec2,
};
use egui_extras::{Column, TableBuilder};
use egui_plot::{Bar, BarChart, Line, Plot, PlotPoints, Points};
use indexmap::IndexMap;
use rslaser_cam_nc::cam::leads::{lead_in as cam_lead_in, lead_out as cam_lead_out};
use rslaser_formats_cad::params::{N_LAYERS as REGISTRY_N_LAYERS, ParamDef, ParamRegistry};
use rslaser_model::{Document, LeadParams, Point, Segment};
use rslaser_nest::NestJob;
use rslaser_nest::shapes::{
    contour_ring, ensure_ccw_ring, ensure_cw_ring, extract_part_geometry, signed_ring_area,
    triangulate_ring_with_holes,
};
use rslaser_services::config::UnitsConfig;
use rslaser_services::inheritance::ValueOrigin;
use rslaser_services::technology::{GAS_NAMES, pierce_stages};
use rslaser_services::units::{QuantityKind, Units};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

/// Canonical cutting layer count (`0..=10`).
pub const N_LAYERS: usize = REGISTRY_N_LAYERS;

/// Bit flag: part has at least one open contour.
pub const PART_WARN_OPEN: u8 = 1;
/// Bit flag: part's layer has no assigned/configured cutting settings.
pub const PART_WARN_NO_SETTINGS: u8 = 2;

const LAYER_COLORS_JSON: &str = include_str!("../../../assets/ui/layer_colors.json");

fn parse_hex_color(s: &str) -> Option<Color32> {
    let hex = s.trim().strip_prefix('#').unwrap_or(s.trim());
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Color32::from_rgb(r, g, b))
}

/// Bundled 11 layer swatch colors from `assets/ui/layer_colors.json`.
pub fn layer_colors() -> &'static [Color32; N_LAYERS] {
    static COLORS: OnceLock<[Color32; N_LAYERS]> = OnceLock::new();
    COLORS.get_or_init(|| {
        let mut out = [
            Color32::from_rgb(0x00, 0xFC, 0x00),
            Color32::from_rgb(0x00, 0xFC, 0xFC),
            Color32::from_rgb(0xFC, 0x80, 0xFC),
            Color32::from_rgb(0xFC, 0xFC, 0x00),
            Color32::from_rgb(0x00, 0xA0, 0xE8),
            Color32::from_rgb(0x6E, 0x91, 0xBE),
            Color32::from_rgb(0x96, 0xDC, 0xE6),
            Color32::from_rgb(0xB4, 0x78, 0x55),
            Color32::from_rgb(0xED, 0x1C, 0x24),
            Color32::from_rgb(0x99, 0x99, 0x99),
            Color32::from_rgb(0xE6, 0xE6, 0xE6),
        ];
        if let Ok(doc) = serde_json::from_str::<Value>(LAYER_COLORS_JSON)
            && let Some(arr) = doc.get("colors").and_then(Value::as_array)
        {
            for (i, item) in arr.iter().take(N_LAYERS).enumerate() {
                if let Some(s) = item.as_str()
                    && let Some(col) = parse_hex_color(s)
                {
                    out[i] = col;
                }
            }
        }
        out
    })
}

/// Return the canonical swatch color for layer index `layer` (clamped/wrapped into `0..=10`).
pub fn layer_color(layer: i32) -> Color32 {
    let idx = layer.rem_euclid(N_LAYERS as i32) as usize;
    layer_colors()[idx]
}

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

    /// Update canonical value without changing unit system.
    pub fn set_canonical_value(&mut self, value: f64) {
        if value.is_finite() {
            self.canonical_value = value;
            self.draft_text.clear();
            self.valid = true;
        }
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
        let (resp, _) = self.show_returning_change(ui);
        resp
    }

    /// Render the input and return `Some(new_canonical_value)` when a valid edit is committed.
    pub fn show_returning_change(&mut self, ui: &mut egui::Ui) -> (egui::Response, Option<f64>) {
        let unit_suffix = self.units.suffix(self.kind);
        let id = egui::Id::unique(("qty_input", &self.id));
        let is_focused = ui.memory(|m| m.has_focus(id));

        if !is_focused && self.draft_text.is_empty() {
            let disp = self.units.to_display(self.canonical_value, self.kind);
            self.draft_text = format_trimmed(disp, self.units.decimal_point);
        }

        let mut committed = None;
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
                    match self.commit_text(&submitted) {
                        Ok(v) => committed = Some(v),
                        Err(_) => self.valid = false,
                    }
                }
                r
            })
            .inner;

        (resp, committed)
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
    if s == "-0" {
        s = "0".to_string();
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

/// Render a compact semantic source badge (`Recipe`, `Layer`, `Part`, `Contour`).
pub fn show_source_tag_badge(ui: &mut egui::Ui, tag: ValueSourceTag) {
    egui::Frame::new()
        .fill(tag.badge_color())
        .corner_radius(CornerRadius::same(3))
        .inner_margin(egui::Margin::symmetric(5, 1))
        .show(ui, |ui| {
            let txt = RichText::new(tag.label()).small().strong().color(
                if tag == ValueSourceTag::Contour {
                    Color32::BLACK
                } else {
                    Color32::WHITE
                },
            );
            let resp = ui.label(txt);
            resp.widget_info(move || WidgetInfo::labeled(Role::Label, true, tag.label()));
        });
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
            show_source_tag_badge(ui, self.origin);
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
            if let Some(parent) = self.origin.parent()
                && ui
                    .small_button("Reset")
                    .on_hover_text(format!("Restore from {}", parent.label()))
                    .clicked()
            {
                self.origin = parent;
                restored = true;
            }
        });
        restored
    }
}

/// Live CAM lead-in / lead-out preview backed by `rslaser_cam_nc::cam::leads`.
#[derive(Debug, Clone)]
pub struct LeadDiagram {
    pub kind: i32, // 0=none, 1=line, 2=arc, 3=line+arc
    pub length_mm: f64,
    pub angle_deg: f64,
    pub radius_mm: f64,
    pub lead_out_kind: i32,
    pub lead_out_length_mm: f64,
    pub lead_out_angle_deg: f64,
    pub lead_out_radius_mm: f64,
    /// `-1 = none`, `0 = inner (left of CCW)`, `1 = outer (right of CCW)`.
    pub kerf_comp: i32,
    pub kerf_width_mm: f64,
    /// `false` for outer CCW contour scrap side (default), `true` for hole interior side.
    pub inside: bool,
}

impl Default for LeadDiagram {
    fn default() -> Self {
        Self {
            kind: 1,
            length_mm: 3.0,
            angle_deg: 45.0,
            radius_mm: 1.0,
            lead_out_kind: 0,
            lead_out_length_mm: 0.0,
            lead_out_angle_deg: 45.0,
            lead_out_radius_mm: 1.0,
            kerf_comp: -1,
            kerf_width_mm: 0.2,
            inside: false,
        }
    }
}

impl LeadDiagram {
    pub fn set_leads(&mut self, lead_in: &LeadParams, lead_out: &LeadParams) {
        self.kind = lead_in.kind;
        self.length_mm = lead_in.length;
        self.angle_deg = lead_in.angle_deg;
        self.radius_mm = lead_in.radius;
        self.lead_out_kind = lead_out.kind;
        self.lead_out_length_mm = lead_out.length;
        self.lead_out_angle_deg = lead_out.angle_deg;
        self.lead_out_radius_mm = lead_out.radius;
    }

    pub fn set_kerf(&mut self, comp: i32, width_mm: f64) {
        self.kerf_comp = comp;
        self.kerf_width_mm = width_mm.max(0.0);
    }

    /// Beam-centre offset relative to drawn edge (`+` = into part, `-` = scrap side).
    pub fn kerf_offset_mm(&self) -> f64 {
        if (self.kerf_comp != 0 && self.kerf_comp != 1) || self.kerf_width_mm <= 0.0 {
            return 0.0;
        }
        if self.kerf_comp == 0 {
            self.kerf_width_mm
        } else {
            -self.kerf_width_mm
        }
    }

    fn sample_segments(segs: &[Segment]) -> Vec<Vec<[f64; 2]>> {
        segs.iter()
            .map(|seg| match seg {
                Segment::Line(l) => vec![[l.start.x, l.start.y], [l.end.x, l.end.y]],
                Segment::Arc(a) => {
                    let steps = 24usize;
                    (0..=steps)
                        .map(|k| {
                            let p = a.point_at(k as f64 / steps as f64);
                            [p.x, p.y]
                        })
                        .collect()
                }
            })
            .collect()
    }

    fn draw_dashed_polyline(
        painter: &egui::Painter,
        pts: &[Pos2],
        stroke: Stroke,
        dash: f32,
        gap: f32,
    ) {
        for w in pts.windows(2) {
            let a = w[0];
            let b = w[1];
            let dvec = b - a;
            let len = dvec.length();
            if len < 1e-4 {
                continue;
            }
            let dir = dvec / len;
            let mut pos = 0.0_f32;
            while pos < len {
                let end = (pos + dash).min(len);
                painter.line_segment([a + dir * pos, a + dir * end], stroke);
                pos += dash + gap;
            }
        }
    }

    pub fn show(&self, ui: &mut egui::Ui) {
        let size = vec2(ui.available_width().clamp(160.0, 320.0), 144.0);
        let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
        let lin_desc = if self.kind != 0 {
            format!("{:.2} mm @ {:.0}°", self.length_mm, self.angle_deg)
        } else {
            "none".to_string()
        };
        resp.widget_info(move || {
            WidgetInfo::labeled(
                Role::Image,
                true,
                format!("Lead geometry preview ({lin_desc})"),
            )
        });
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

        let origin = Point::new(0.0, 0.0);
        let tangent = Point::new(1.0, 0.0);
        let lin_params = LeadParams {
            kind: self.kind,
            angle_deg: self.angle_deg,
            length: self.length_mm,
            radius: self.radius_mm.max(0.05),
            at_corner: false,
        };
        let lout_params = LeadParams {
            kind: self.lead_out_kind,
            angle_deg: self.lead_out_angle_deg,
            length: self.lead_out_length_mm,
            radius: self.lead_out_radius_mm.max(0.05),
            at_corner: false,
        };

        let lin_polys =
            Self::sample_segments(&cam_lead_in(origin, tangent, &lin_params, self.inside));
        let lout_polys =
            Self::sample_segments(&cam_lead_out(origin, tangent, &lout_params, self.inside));
        let w = 12.0_f64;
        let part_poly = vec![[-w, 0.0], [w, 0.0], [w, 8.0], [-w, 8.0], [-w, 0.0]];

        let mut x0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y0 = f64::INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        for poly in std::iter::once(&part_poly)
            .chain(lin_polys.iter())
            .chain(lout_polys.iter())
        {
            for &[x, y] in poly {
                x0 = x0.min(x);
                x1 = x1.max(x);
                y0 = y0.min(y);
                y1 = y1.max(y);
            }
        }
        x0 -= 1.0;
        x1 += 1.0;
        y0 -= 1.0;
        y1 += 1.0;

        let inner = Rect::from_min_max(
            pos2(rect.min.x + 8.0, rect.min.y + 8.0),
            pos2(rect.max.x - 8.0, rect.max.y - 22.0),
        );
        let scale_f64 = (inner.width() as f64 / (x1 - x0).max(1e-6))
            .min(inner.height() as f64 / (y1 - y0).max(1e-6))
            .max(1.0);
        let scale = scale_f64 as f32;
        let cx = inner.center().x - ((x0 + x1) * 0.5 * scale_f64) as f32;
        let cy = inner.center().y + ((y0 + y1) * 0.5 * scale_f64) as f32;
        let to_px =
            |xy: [f64; 2]| -> Pos2 { pos2(cx + xy[0] as f32 * scale, cy - xy[1] as f32 * scale) };

        // Dashed part outline
        let part_px: Vec<Pos2> = part_poly.iter().map(|&q| to_px(q)).collect();
        Self::draw_dashed_polyline(
            &p,
            &part_px,
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(0xC0, 0xC8, 0xD0, 110)),
            4.0,
            3.0,
        );

        // Kerf offset band & beam center
        let kerf_off = self.kerf_offset_mm();
        if kerf_off.abs() > 1e-6 {
            let band_w = (2.0 * self.kerf_width_mm as f32 * scale).max(3.5);
            let a = to_px([-w, kerf_off]);
            let b = to_px([w, kerf_off]);
            p.line_segment(
                [a, b],
                Stroke::new(
                    band_w,
                    Color32::from_rgba_unmultiplied(0x56, 0xB4, 0xE9, 75),
                ),
            );
            Self::draw_dashed_polyline(
                &p,
                &[a, b],
                Stroke::new(1.2, Color32::from_rgb(0x56, 0xB4, 0xE9)),
                4.0,
                3.0,
            );
            p.text(
                pos2(a.x + 2.0, a.y + if kerf_off < 0.0 { 10.0 } else { -8.0 }),
                Align2::LEFT_CENTER,
                format!("kerf {:.2}", self.kerf_width_mm),
                FontId::monospace(9.0),
                Color32::from_rgb(0x56, 0xB4, 0xE9),
            );
        }

        // Main cut edge
        p.line_segment(
            [to_px([-w, 0.0]), to_px([w, 0.0])],
            Stroke::new(2.0, Color32::from_rgb(0xE0, 0xE4, 0xE8)),
        );

        // Lead-in (solid)
        let lin_col = Color32::from_rgb(0xFF, 0x4F, 0xA0);
        for poly in &lin_polys {
            let pts: Vec<Pos2> = poly.iter().map(|&q| to_px(q)).collect();
            if pts.len() >= 2 {
                p.add(egui::Shape::line(pts, Stroke::new(2.2, lin_col)));
            }
        }

        // Lead-out (dashed)
        let lout_col = Color32::from_rgb(0x33, 0xCC, 0xDD);
        for poly in &lout_polys {
            let pts: Vec<Pos2> = poly.iter().map(|&q| to_px(q)).collect();
            if pts.len() >= 2 {
                Self::draw_dashed_polyline(&p, &pts, Stroke::new(2.0, lout_col), 4.0, 3.0);
            }
        }

        // Pierce point ring at start of lead-in (or origin)
        let pierce_mm = lin_polys
            .first()
            .and_then(|poly| poly.first())
            .copied()
            .unwrap_or([0.0, 0.0]);
        p.circle_stroke(to_px(pierce_mm), 4.5, Stroke::new(1.8, lin_col));
        p.circle_filled(to_px([0.0, 0.0]), 2.8, Color32::WHITE);

        // Cut direction chevron arrow
        let arrow = to_px([6.0, 0.0]);
        let arrow_stroke = Stroke::new(1.5, Color32::from_rgb(0xE0, 0xE4, 0xE8));
        p.line_segment([pos2(arrow.x - 5.0, arrow.y - 4.0), arrow], arrow_stroke);
        p.line_segment([pos2(arrow.x - 5.0, arrow.y + 4.0), arrow], arrow_stroke);

        // 1 mm scale bar
        let bar_y = rect.max.y - 11.0;
        let bar_x0 = rect.min.x + 10.0;
        let bar_len = scale.clamp(6.0, 80.0);
        p.line_segment(
            [pos2(bar_x0, bar_y), pos2(bar_x0 + bar_len, bar_y)],
            Stroke::new(1.5, Color32::from_gray(200)),
        );
        p.text(
            pos2(bar_x0 + bar_len + 5.0, bar_y),
            Align2::LEFT_CENTER,
            "1 mm",
            FontId::monospace(9.5),
            Color32::from_gray(200),
        );

        let info = if self.kind != 0 {
            if self.kind == 3 {
                format!(
                    "{:.1} mm · {:.0}° · r {:.1}",
                    self.length_mm, self.angle_deg, self.radius_mm
                )
            } else if self.kind == 2 {
                let eff_r = if self.angle_deg > 0.1 {
                    (self.length_mm / (self.angle_deg.to_radians() * 0.5).tan()).max(0.05)
                } else {
                    self.radius_mm
                };
                format!(
                    "{:.1} mm · {:.0}° · r {:.1}",
                    self.length_mm, self.angle_deg, eff_r
                )
            } else {
                format!("{:.1} mm @ {:.0}°", self.length_mm, self.angle_deg)
            }
        } else {
            "No lead-in".to_string()
        };
        p.text(
            pos2(rect.max.x - 8.0, rect.max.y - 11.0),
            Align2::RIGHT_CENTER,
            info,
            FontId::monospace(9.5),
            Color32::from_gray(215),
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
        if self.points.is_empty() {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_min_height(96.0);
                ui.centered_and_justified(|ui| {
                    ui.label(
                        RichText::new("Uncalibrated — run calibration or add curve nodes")
                            .small()
                            .weak(),
                    );
                });
            });
            return;
        }
        let pts = self.points.clone();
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

/// 30-day production bar chart backed by `egui_plot::BarChart` (starts empty when ledger has 0 records).
#[derive(Debug, Clone, Default)]
pub struct DayChart {
    pub bars: Vec<DayBar>,
}

impl DayChart {
    pub fn show(&self, ui: &mut egui::Ui) {
        if self.bars.is_empty() {
            ui.label(RichText::new("No production records yet.").weak());
            return;
        }
        let labels: Vec<String> = self
            .bars
            .iter()
            .map(|b| {
                if b.day.len() >= 10 && b.day.as_bytes().get(4) == Some(&b'-') {
                    b.day[5..10].to_string()
                } else {
                    b.day.clone()
                }
            })
            .collect();
        let bars: Vec<Bar> = self
            .bars
            .iter()
            .enumerate()
            .map(|(idx, b)| {
                Bar::new(idx as f64, b.cut_m)
                    .width(0.72)
                    .name(&b.day)
                    .fill(Color32::from_rgb(0x4D, 0x8F, 0xF0))
            })
            .collect();
        Plot::new("day_production_chart")
            .height(200.0)
            .show_axes([true, true])
            .show_grid([false, true])
            .x_axis_formatter(move |mark, _range| {
                let rounded = mark.value.round();
                if (mark.value - rounded).abs() > 1e-4 {
                    return String::new();
                }
                let idx = rounded as isize;
                if idx >= 0 && (idx as usize) < labels.len() {
                    labels[idx as usize].clone()
                } else {
                    String::new()
                }
            })
            .show(ui, |plot_ui| {
                plot_ui.bar_chart(BarChart::new("Cut meters", bars));
            });
    }
}

/// Triangulable solid region for one placed part in [`SheetView`].
#[derive(Debug, Clone)]
pub struct PlacedSheetSolid {
    pub outer: Vec<[f64; 2]>,
    pub holes: Vec<Vec<[f64; 2]>>,
    pub depth: usize,
    pub open_polylines: Vec<Vec<[f64; 2]>>,
    pub part_name: String,
    pub part_id: usize,
    pub placement_index: usize,
}

/// Nested sheet preview with concave-safe `egui::Shape::Mesh` triangulation,
/// multi-sheet lookup, irregular remnant boundaries/defects, part-in-part depth sorting,
/// interactive zoom/pan/selection, and `120×72` thumbnail support.
#[derive(Debug, Clone)]
pub struct SheetView {
    pub width_mm: f64,
    pub height_mm: f64,
    pub utilisation: f64,
    /// Placed shapes transformed into sheet coordinates: `(rings, part_name, part_id)`.
    /// `rings[0]` is the outer boundary and `rings[1..]` are interior through-holes.
    pub placed_contours: Vec<(Vec<Vec<[f64; 2]>>, String, usize)>,
    /// Depth-sorted solids (outer + holes + open polylines) used for exact earcut mesh rendering.
    pub placed_solids: Vec<PlacedSheetSolid>,
    /// Optional irregular remnant outer boundary in sheet mm coordinates.
    pub sheet_boundary: Option<Vec<[f64; 2]>>,
    /// Optional remnant defect cutout rings in sheet mm coordinates.
    pub sheet_holes: Vec<Vec<[f64; 2]>>,
    pub layout_index: usize,
    pub layout_count: usize,
    pub sheet_name: String,
    pub selected_placement: Option<usize>,
    pub zoom: f32,
    pub pan_px: [f32; 2],
    pub show_remnant_cut: bool,
    pub units: rslaser_services::config::UnitsConfig,
}

impl Default for SheetView {
    fn default() -> Self {
        Self {
            width_mm: 3000.0,
            height_mm: 1500.0,
            utilisation: 0.0,
            placed_contours: Vec::new(),
            placed_solids: Vec::new(),
            sheet_boundary: None,
            sheet_holes: Vec::new(),
            layout_index: 0,
            layout_count: 0,
            sheet_name: String::new(),
            selected_placement: None,
            zoom: 1.0,
            pan_px: [0.0, 0.0],
            show_remnant_cut: true,
            units: rslaser_services::config::UnitsConfig::default(),
        }
    }
}

impl SheetView {
    /// Populate `SheetView` from the first layout of a real [`rslaser_nest::NestJob`].
    pub fn sync_from_nest_job(&mut self, job: &NestJob) {
        self.sync_from_nest_job_sheet(job, 0);
    }

    /// Populate `SheetView` from `job.result.layouts[layout_index]`, matching its exact
    /// `NestSheet` by `layout.sheet_id` and triangulating concave outer+hole hierarchies.
    pub fn sync_from_nest_job_sheet(&mut self, job: &NestJob, layout_index: usize) {
        self.placed_contours.clear();
        self.placed_solids.clear();
        self.sheet_boundary = None;
        self.sheet_holes.clear();
        self.layout_count = job.result.layouts.len();
        self.layout_index = if self.layout_count == 0 {
            0
        } else {
            layout_index.min(self.layout_count - 1)
        };
        self.selected_placement = None;

        let Some(layout) = job.result.layouts.get(self.layout_index) else {
            if let Some(sheet) = job.sheets.first() {
                self.width_mm = sheet.width;
                self.height_mm = sheet.height;
                self.sheet_name = sheet.name.clone();
                if let Some(ref b) = sheet.boundary {
                    let r = contour_ring(b, 0.5);
                    if r.len() >= 3 {
                        self.sheet_boundary = Some(ensure_ccw_ring(r));
                    }
                }
                for h in &sheet.holes {
                    let r = contour_ring(h, 0.5);
                    if r.len() >= 3 {
                        self.sheet_holes.push(ensure_cw_ring(r));
                    }
                }
            }
            self.utilisation = 0.0;
            return;
        };

        if let Some(sheet) = job.sheets.iter().find(|s| s.id == layout.sheet_id) {
            self.width_mm = sheet.width;
            self.height_mm = sheet.height;
            self.sheet_name = sheet.name.clone();
            if let Some(ref b) = sheet.boundary {
                let r = contour_ring(b, 0.5);
                if r.len() >= 3 {
                    self.sheet_boundary = Some(ensure_ccw_ring(r));
                }
            }
            for h in &sheet.holes {
                let r = contour_ring(h, 0.5);
                if r.len() >= 3 {
                    self.sheet_holes.push(ensure_cw_ring(r));
                }
            }
        }
        self.utilisation = layout.utilization;

        let parts_by_id: BTreeMap<usize, &rslaser_nest::NestPart> =
            job.parts.iter().map(|p| (p.id, p)).collect();

        for (pl_idx, pl) in layout.placements.iter().enumerate() {
            let Some(np) = parts_by_id.get(&pl.part_id) else {
                continue;
            };
            let extracted = extract_part_geometry(&np.parts, 0.5);
            let mut legacy_rings: Vec<Vec<[f64; 2]>> = Vec::new();
            let open_polylines: Vec<Vec<[f64; 2]>> = extracted
                .open_polylines
                .iter()
                .map(|poly| {
                    poly.iter()
                        .map(|xy| {
                            let q = pl.apply(Point::new(xy[0], xy[1]));
                            [q.x, q.y]
                        })
                        .collect()
                })
                .collect();

            for (s_idx, solid) in extracted.solids.iter().enumerate() {
                let outer_raw: Vec<[f64; 2]> = solid
                    .outer
                    .iter()
                    .map(|xy| {
                        let q = pl.apply(Point::new(xy[0], xy[1]));
                        [q.x, q.y]
                    })
                    .collect();
                let outer = ensure_ccw_ring(outer_raw);
                if outer.len() < 3 || signed_ring_area(&outer).abs() <= 1e-9 {
                    continue;
                }
                let holes: Vec<Vec<[f64; 2]>> = solid
                    .holes
                    .iter()
                    .filter_map(|hr| {
                        let tr: Vec<[f64; 2]> = hr
                            .iter()
                            .map(|xy| {
                                let q = pl.apply(Point::new(xy[0], xy[1]));
                                [q.x, q.y]
                            })
                            .collect();
                        let cw = ensure_cw_ring(tr);
                        (cw.len() >= 3 && signed_ring_area(&cw).abs() > 1e-9).then_some(cw)
                    })
                    .collect();
                legacy_rings.push(outer.clone());
                legacy_rings.extend(holes.iter().cloned());
                self.placed_solids.push(PlacedSheetSolid {
                    outer,
                    holes,
                    depth: solid.depth,
                    open_polylines: if s_idx == 0 {
                        open_polylines.clone()
                    } else {
                        Vec::new()
                    },
                    part_name: np.name.clone(),
                    part_id: np.id,
                    placement_index: pl_idx,
                });
            }

            if !legacy_rings.is_empty() {
                legacy_rings.sort_by(|a, b| {
                    signed_ring_area(b)
                        .abs()
                        .total_cmp(&signed_ring_area(a).abs())
                });
                self.placed_contours
                    .push((legacy_rings, np.name.clone(), np.id));
            }
        }

        // Render depth-0 plates first, then depth-2+ part-in-part islands cleanly on top.
        self.placed_solids.sort_by(|a, b| {
            a.depth
                .cmp(&b.depth)
                .then_with(|| a.placement_index.cmp(&b.placement_index))
        });
    }

    pub fn reset_view(&mut self) {
        self.zoom = 1.0;
        self.pan_px = [0.0, 0.0];
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        let avail_w = ui.available_width().clamp(160.0, 820.0);
        let ratio = if self.width_mm > 1e-6 {
            (self.height_mm / self.width_mm).clamp(0.28, 1.0)
        } else {
            0.5
        };
        let size = vec2(avail_w, (avail_w * ratio as f32).clamp(150.0, 360.0));
        self.paint_rect_interactive(ui, size, true, true);
    }

    pub fn show_thumbnail(&self, ui: &mut egui::Ui) {
        let mut copy = self.clone();
        copy.zoom = 1.0;
        copy.pan_px = [0.0, 0.0];
        copy.paint_rect_interactive(ui, vec2(120.0, 72.0), false, false);
    }

    fn triangulate_to_mesh(
        outer: &[[f64; 2]],
        holes: &[Vec<[f64; 2]>],
        to_px: &impl Fn([f64; 2]) -> Pos2,
        fill: Color32,
    ) -> Option<Mesh> {
        let (verts, tris) = triangulate_ring_with_holes(outer, holes);
        if verts.len() < 3 || tris.is_empty() {
            return None;
        }
        let mut mesh = Mesh::default();
        mesh.texture_id = TextureId::default();
        mesh.vertices.reserve(verts.len());
        for v in &verts {
            mesh.vertices.push(egui::epaint::Vertex {
                pos: to_px(*v),
                uv: egui::epaint::WHITE_UV,
                color: fill,
            });
        }
        mesh.indices.reserve(tris.len() * 3);
        for [i0, i1, i2] in tris {
            mesh.indices.push(i0);
            mesh.indices.push(i1);
            mesh.indices.push(i2);
        }
        Some(mesh)
    }

    fn paint_rect_interactive(
        &mut self,
        ui: &mut egui::Ui,
        size: egui::Vec2,
        labels: bool,
        interactive: bool,
    ) {
        let sense = if interactive {
            Sense::click_and_drag()
        } else {
            Sense::hover()
        };
        let (rect, resp) = ui.allocate_exact_size(size, sense);
        let len_is_in = self.units.length.eq_ignore_ascii_case("in");
        let (disp_w, disp_h, unit_lbl) = if len_is_in {
            (
                format!("{:.2}", self.width_mm / 25.4)
                    .trim_end_matches('0')
                    .trim_end_matches('.')
                    .to_string(),
                format!("{:.2}", self.height_mm / 25.4)
                    .trim_end_matches('0')
                    .trim_end_matches('.')
                    .to_string(),
                "in",
            )
        } else {
            (
                format!("{:.0}", self.width_mm),
                format!("{:.0}", self.height_mm),
                "mm",
            )
        };
        resp.widget_info({
            let util_pct = self.utilisation * 100.0;
            move || {
                WidgetInfo::labeled(
                    Role::Image,
                    true,
                    format!(
                        "Nested sheet {disp_w}x{disp_h} {unit_lbl}, {util_pct:.1}% utilisation"
                    ),
                )
            }
        });

        if interactive && resp.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll.abs() > 0.1 {
                let factor = (1.0 + scroll * 0.0025).clamp(0.5, 2.0);
                self.zoom = (self.zoom * factor).clamp(0.4, 12.0);
            }
        }
        if interactive && resp.dragged() {
            let d = resp.drag_delta();
            self.pan_px[0] += d.x;
            self.pan_px[1] += d.y;
        }

        let p = ui.painter_at(rect);
        let bg = Color32::from_rgb(0x18, 0x1B, 0x20);
        p.rect_filled(rect, CornerRadius::same(3), bg);
        p.rect_stroke(
            rect,
            CornerRadius::same(3),
            Stroke::new(1.5, Color32::from_rgb(0x8B, 0x90, 0x99)),
            StrokeKind::Inside,
        );

        let pad = 8.0_f32;
        let inner = rect.shrink(pad);
        let has_dims = self.width_mm > 1e-6 && self.height_mm > 1e-6;

        let (scale, ox, oy) = if has_dims {
            let base =
                (inner.width() / self.width_mm as f32).min(inner.height() / self.height_mm as f32);
            let s = base * self.zoom.max(0.1);
            let drawn_w = self.width_mm as f32 * s;
            let drawn_h = self.height_mm as f32 * s;
            let ox = inner.center().x - drawn_w * 0.5 + self.pan_px[0];
            let oy = inner.center().y + drawn_h * 0.5 + self.pan_px[1];
            (s, ox, oy)
        } else {
            (1.0, inner.min.x, inner.max.y)
        };
        let to_px =
            |xy: [f64; 2]| -> Pos2 { pos2(ox + xy[0] as f32 * scale, oy - xy[1] as f32 * scale) };

        // Irregular remnant sheet outline & defect hole cutouts
        if has_dims {
            if let Some(ref boundary) = self.sheet_boundary {
                if let Some(mesh) = Self::triangulate_to_mesh(
                    boundary,
                    &self.sheet_holes,
                    &to_px,
                    Color32::from_rgb(0x23, 0x28, 0x30),
                ) {
                    p.add(egui::Shape::mesh(mesh));
                }
                let mut pts: Vec<Pos2> = boundary.iter().map(|&q| to_px(q)).collect();
                if pts.len() >= 3 {
                    pts.push(pts[0]);
                    p.add(egui::Shape::line(
                        pts,
                        Stroke::new(1.5, Color32::from_rgb(0xCC, 0xA8, 0x4E)),
                    ));
                }
            }
            for defect in &self.sheet_holes {
                let mut pts: Vec<Pos2> = defect.iter().map(|&q| to_px(q)).collect();
                if pts.len() >= 3 {
                    if let Some(dmesh) = Self::triangulate_to_mesh(
                        defect,
                        &[],
                        &to_px,
                        Color32::from_rgba_unmultiplied(0xEF, 0x53, 0x50, 48),
                    ) {
                        p.add(egui::Shape::mesh(dmesh));
                    }
                    pts.push(pts[0]);
                    p.add(egui::Shape::line(
                        pts,
                        Stroke::new(1.3, Color32::from_rgb(0xEF, 0x53, 0x50)),
                    ));
                }
            }
        }

        // Okabe-Ito-inspired high-contrast fills
        let colors = [
            Color32::from_rgb(0x00, 0x72, 0xB2),
            Color32::from_rgb(0x00, 0x9E, 0x73),
            Color32::from_rgb(0x56, 0xB4, 0xE9),
            Color32::from_rgb(0xCC, 0x79, 0xA7),
            Color32::from_rgb(0xE6, 0x9F, 0x00),
        ];

        // Build unified list if caller manually populated `placed_contours` without `placed_solids`.
        let fallback_solids: Vec<PlacedSheetSolid> =
            if self.placed_solids.is_empty() && !self.placed_contours.is_empty() {
                self.placed_contours
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, (rings, name, pid))| {
                        let outer = ensure_ccw_ring(rings.first()?.clone());
                        let holes = rings[1..]
                            .iter()
                            .map(|h| ensure_cw_ring(h.clone()))
                            .collect();
                        Some(PlacedSheetSolid {
                            outer,
                            holes,
                            depth: 0,
                            open_polylines: Vec::new(),
                            part_name: name.clone(),
                            part_id: *pid,
                            placement_index: idx,
                        })
                    })
                    .collect()
            } else {
                Vec::new()
            };
        let solids: &[PlacedSheetSolid] = if !self.placed_solids.is_empty() {
            &self.placed_solids
        } else {
            &fallback_solids
        };

        if !solids.is_empty() && has_dims {
            let mut max_px_x = ox;
            let click_pos = if interactive && resp.clicked() {
                resp.interact_pointer_pos()
            } else {
                None
            };
            let hover_pos = if interactive { resp.hover_pos() } else { None };
            let mut hovered_name: Option<String> = None;

            for solid in solids {
                let col_idx = (solid.part_id + solid.depth) % colors.len();
                let base_col = colors[col_idx];
                let selected = self.selected_placement == Some(solid.placement_index);
                let fill_alpha = if selected {
                    0.82
                } else if solid.depth >= 2 {
                    0.78
                } else {
                    0.58
                };
                let fill = base_col.linear_multiply(fill_alpha);

                if let Some(mesh) =
                    Self::triangulate_to_mesh(&solid.outer, &solid.holes, &to_px, fill)
                {
                    p.add(egui::Shape::mesh(mesh));
                }

                // Compute screen bounds for labels / hit-test / remnant cut line.
                let mut outer_px: Vec<Pos2> = solid.outer.iter().map(|&q| to_px(q)).collect();
                let mut min_x = f32::INFINITY;
                let mut max_x = f32::NEG_INFINITY;
                let mut min_y = f32::INFINITY;
                let mut max_y = f32::NEG_INFINITY;
                for pt in &outer_px {
                    min_x = min_x.min(pt.x);
                    max_x = max_x.max(pt.x);
                    min_y = min_y.min(pt.y);
                    max_y = max_y.max(pt.y);
                }
                max_px_x = max_px_x.max(max_x);
                let part_rect = Rect::from_min_max(pos2(min_x, min_y), pos2(max_x, max_y));

                if let Some(cp) = click_pos
                    && part_rect.contains(cp)
                {
                    self.selected_placement = Some(solid.placement_index);
                }
                if let Some(hp) = hover_pos
                    && part_rect.contains(hp)
                {
                    hovered_name = Some(format!(
                        "{} (#{}){}",
                        solid.part_name,
                        solid.part_id,
                        if solid.depth >= 2 { " · in-hole" } else { "" }
                    ));
                }

                if outer_px.len() >= 3 {
                    outer_px.push(outer_px[0]);
                    let outline = if selected {
                        Stroke::new(2.0, Color32::WHITE)
                    } else {
                        Stroke::new(1.2, base_col)
                    };
                    p.add(egui::Shape::line(outer_px, outline));
                }
                for hole in &solid.holes {
                    let mut hpx: Vec<Pos2> = hole.iter().map(|&q| to_px(q)).collect();
                    if hpx.len() >= 3 {
                        hpx.push(hpx[0]);
                        p.add(egui::Shape::line(
                            hpx,
                            Stroke::new(1.0, Color32::from_rgb(0xFF, 0xB3, 0x00)),
                        ));
                    }
                }
                for op in &solid.open_polylines {
                    let opx: Vec<Pos2> = op.iter().map(|&q| to_px(q)).collect();
                    if opx.len() >= 2 {
                        p.add(egui::Shape::line(
                            opx,
                            Stroke::new(1.0, Color32::from_rgb(0x96, 0xDC, 0xE6)),
                        ));
                    }
                }

                if labels && (max_x - min_x) > 36.0 && (max_y - min_y) > 16.0 {
                    p.text(
                        pos2((min_x + max_x) * 0.5, (min_y + max_y) * 0.5),
                        Align2::CENTER_CENTER,
                        &solid.part_name,
                        FontId::monospace(9.5),
                        Color32::WHITE,
                    );
                }
            }

            if let Some(tip) = hovered_name {
                resp.clone().on_hover_text(tip);
            }

            // Skeleton / remnant dashed cutoff line
            let sheet_right = ox + self.width_mm as f32 * scale;
            let rem_x = max_px_x + 3.0;
            if self.show_remnant_cut && rem_x < sheet_right - 4.0 && rem_x < inner.max.x - 4.0 {
                let top_y = (oy - self.height_mm as f32 * scale).max(inner.min.y);
                let bot_y = oy.min(inner.max.y);
                let mut y = top_y;
                while y < bot_y {
                    p.line_segment(
                        [pos2(rem_x, y), pos2(rem_x, (y + 6.0).min(bot_y))],
                        Stroke::new(1.5, Color32::from_rgb(0xE6, 0x9F, 0x00)),
                    );
                    y += 10.0;
                }
            }
        } else if labels {
            p.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "Empty sheet — import or add parts and click Run Nest",
                FontId::proportional(11.5),
                Color32::from_gray(145),
            );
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

/// Resume / cut-from-contour mode on [`RunCanvas`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunResumeMode {
    #[default]
    ContourStart,
    CutRemaining,
    RecutSelected,
}

/// Companion scene data synced from the active [`Document`] for [`RunCanvas::show_document`].
#[derive(Debug, Clone, Default)]
pub struct RunCanvasSceneData {
    pub contours: Vec<Vec<[f64; 2]>>,
    pub contour_closed: Vec<bool>,
    pub contour_layers: Vec<i32>,
    pub completed_contours: usize,
    pub selected_contour: Option<usize>,
    pub resume_mode: RunResumeMode,
    pub sheet_bounds_mm: Option<[f64; 4]>,
    pub job_title: String,
}

impl RunCanvasSceneData {
    /// Extract flattened polylines from every contour of `doc`.
    pub fn sync_from_document(&mut self, doc: &Document) {
        self.contours.clear();
        self.contour_closed.clear();
        self.contour_layers.clear();
        for part in &doc.parts {
            let part_layer = part.layer.unwrap_or(part.craft.layer);
            for contour in &part.contours {
                if contour.segments.is_empty() {
                    continue;
                }
                let mut ring = contour_ring(contour, 0.5);
                if contour.closed && ring.len() >= 3 {
                    ring.push(ring[0]);
                }
                if ring.len() >= 2 {
                    self.contours.push(ring);
                    self.contour_closed.push(contour.closed);
                    let clayer = contour
                        .craft
                        .as_ref()
                        .map(|c| c.layer)
                        .unwrap_or(part_layer);
                    self.contour_layers.push(clayer);
                }
            }
        }
        self.sheet_bounds_mm = match (
            doc.extra.get("sheet_width_mm").and_then(Value::as_f64),
            doc.extra.get("sheet_height_mm").and_then(Value::as_f64),
        ) {
            (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some([0.0, 0.0, w, h]),
            _ => None,
        };
        if let Some(first_name) = doc.parts.first().map(|p| p.name.as_str())
            && !first_name.is_empty()
        {
            self.job_title = first_name.to_string();
        } else {
            self.job_title.clear();
        }
        if let Some(sel) = self.selected_contour
            && sel >= self.contours.len()
        {
            self.selected_contour = None;
        }
        if self.completed_contours > self.contours.len() {
            self.completed_contours = self.contours.len();
        }
    }
}

/// Interactive action emitted by [`RunCanvas::show_document`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunCanvasAction {
    SelectContour(usize),
    RecutSelected(usize),
    ResumeFrom(usize),
    CutRemaining(usize),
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
    /// Legacy render entry point when no synced [`RunCanvasSceneData`] is supplied.
    pub fn show(&self, ui: &mut egui::Ui) {
        let mut empty = RunCanvasSceneData::default();
        let _ = self.show_document(ui, &mut empty);
    }

    /// Render the actual `Document` contours with done/current/remaining/selected styling,
    /// clickable selection, head crosshair, and recut/resume actions.
    pub fn show_document(
        &self,
        ui: &mut egui::Ui,
        scene: &mut RunCanvasSceneData,
    ) -> Option<RunCanvasAction> {
        let mut action = None;
        let size = vec2(
            ui.available_width().max(220.0),
            ui.available_height().clamp(220.0, 440.0),
        );
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        let label = if scene.contours.is_empty() {
            "Live cutting monitor (no contours loaded)".to_string()
        } else {
            format!(
                "Live cutting monitor ({} contours, {} done)",
                scene.contours.len(),
                scene.completed_contours
            )
        };
        resp.widget_info(move || WidgetInfo::labeled(Role::Canvas, true, label.clone()));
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

        let inner = rect.shrink(22.0);
        for i in 0..=4 {
            let t = i as f32 / 4.0;
            let gx = inner.min.x + inner.width() * t;
            let gy = inner.min.y + inner.height() * t;
            p.line_segment(
                [pos2(gx, inner.min.y), pos2(gx, inner.max.y)],
                Stroke::new(1.0, Color32::from_gray(26)),
            );
            p.line_segment(
                [pos2(inner.min.x, gy), pos2(inner.max.x, gy)],
                Stroke::new(1.0, Color32::from_gray(26)),
            );
        }

        let head_px = if scene.contours.is_empty() {
            p.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "No contours loaded — open a drawing or select a queued sheet",
                FontId::proportional(12.0),
                Color32::from_gray(140),
            );
            rect.center()
        } else {
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            if let Some([sx0, sy0, sx1, sy1]) = scene.sheet_bounds_mm {
                min_x = sx0;
                min_y = sy0;
                max_x = sx1;
                max_y = sy1;
            }
            for poly in &scene.contours {
                for &[x, y] in poly {
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                }
            }
            if !min_x.is_finite() || (max_x - min_x) < 1e-6 {
                min_x = 0.0;
                max_x = 100.0;
            }
            if !min_y.is_finite() || (max_y - min_y) < 1e-6 {
                min_y = 0.0;
                max_y = 100.0;
            }
            let world_w = (max_x - min_x).max(1.0);
            let world_h = (max_y - min_y).max(1.0);
            let scale =
                (inner.width() as f64 / world_w).min(inner.height() as f64 / world_h) as f32;
            let ox = inner.center().x - (world_w as f32 * scale) * 0.5 - min_x as f32 * scale;
            let oy = inner.center().y + (world_h as f32 * scale) * 0.5 + min_y as f32 * scale;
            let to_px = |xy: [f64; 2]| -> Pos2 {
                pos2(ox + xy[0] as f32 * scale, oy - xy[1] as f32 * scale)
            };

            let done_n = scene.completed_contours.max(
                ((self.progress.clamp(0.0, 1.0)) * scene.contours.len() as f64).floor() as usize,
            );
            let click_pos = resp
                .clicked()
                .then(|| resp.interact_pointer_pos())
                .flatten();
            let mut hit: Option<(usize, f32)> = None;

            for (idx, poly) in scene.contours.iter().enumerate() {
                let pts: Vec<Pos2> = poly.iter().map(|&q| to_px(q)).collect();
                if pts.len() < 2 {
                    continue;
                }
                if let Some(cp) = click_pos {
                    let dist = pts
                        .windows(2)
                        .map(|w| dist_point_to_seg_px(cp, w[0], w[1]))
                        .fold(f32::INFINITY, f32::min);
                    if dist <= 10.0 && hit.is_none_or(|(_, best)| dist < best) {
                        hit = Some((idx, dist));
                    }
                }

                let is_selected = scene.selected_contour == Some(idx);
                let (col, width) = if is_selected {
                    (Color32::from_rgb(0xFF, 0xD4, 0x00), 3.0)
                } else if idx < done_n {
                    (Color32::from_rgb(0x66, 0xBB, 0x6A), 2.0)
                } else if idx == done_n && self.progress < 1.0 {
                    (Color32::from_rgb(0x4D, 0x8F, 0xF0), 2.5)
                } else {
                    (Color32::from_gray(145), 1.5)
                };
                p.add(egui::Shape::line(pts, Stroke::new(width, col)));
            }

            if let Some((idx, _)) = hit {
                scene.selected_contour = Some(idx);
                action = Some(RunCanvasAction::SelectContour(idx));
            }

            p.text(
                pos2(rect.min.x + 10.0, rect.min.y + 10.0),
                Align2::LEFT_CENTER,
                format!(
                    "{}{} contours · {done_n} / {}",
                    if scene.job_title.is_empty() {
                        String::new()
                    } else {
                        format!("{} · ", scene.job_title)
                    },
                    scene.contours.len(),
                    scene.contours.len()
                ),
                FontId::monospace(10.0),
                Color32::from_gray(215),
            );

            to_px([self.head_x_mm, self.head_y_mm])
        };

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

        // Right-click re-cut / resume menu
        let target_idx = scene.selected_contour.unwrap_or(0);
        resp.context_menu(|ui| {
            ui.label(RichText::new("Contour actions").strong());
            if ui.button("Cut this contour again").clicked() {
                scene.resume_mode = RunResumeMode::RecutSelected;
                action = Some(RunCanvasAction::RecutSelected(target_idx));
                ui.close();
            }
            if ui.button("Resume here").clicked() {
                scene.resume_mode = RunResumeMode::ContourStart;
                action = Some(RunCanvasAction::ResumeFrom(target_idx));
                ui.close();
            }
            if ui.button("Cut remaining").clicked() {
                scene.resume_mode = RunResumeMode::CutRemaining;
                action = Some(RunCanvasAction::CutRemaining(target_idx));
                ui.close();
            }
        });

        action
    }
}

fn dist_point_to_seg_px(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let l2 = ab.length_sq();
    let t = if l2 <= 1e-6 {
        0.0
    } else {
        ((p - a).dot(ab) / l2).clamp(0.0, 1.0)
    };
    (p - (a + ab * t)).length()
}

/// Core row representation displayed by [`PartList`] (preserved for struct-literal callers).
#[derive(Debug, Clone)]
pub struct PartRow {
    pub uid: String,
    pub name: String,
    pub layer: i32,
    pub contours: usize,
    pub width_mm: f64,
    pub height_mm: f64,
}

/// Optional per-row metadata powering the `Tech`, `State`, and `Order` columns in [`PartList`].
#[derive(Debug, Clone, Default)]
pub struct PartRowMeta {
    pub tech: String,
    pub warnings: u8,
    pub state_label: String,
    pub order: Option<usize>,
    pub is_open: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PartSortColumn {
    #[default]
    Num,
    Name,
    Layer,
    Tech,
    State,
    Size,
    Order,
    Contours,
}

/// Companion state for sorting, multi-selection, and layer/warning filters in [`PartList`].
#[derive(Debug, Clone, Default)]
pub struct PartListExtras {
    pub meta: Vec<PartRowMeta>,
    pub selected_indices: BTreeSet<usize>,
    pub sort_col: PartSortColumn,
    pub sort_desc: bool,
    pub layer_filter: Option<i32>,
    pub warnings_only: bool,
}

impl PartListExtras {
    /// Populate `meta` (tech recipe label, open-contour / missing-settings flags, cut order) from `doc`.
    pub fn sync_from_document(&mut self, doc: &Document) {
        self.meta.clear();
        self.meta.reserve(doc.parts.len());
        let mut order_counter = 1usize;
        for part in &doc.parts {
            let layer_idx = part.layer.unwrap_or(part.craft.layer);
            let lp = doc.layers.get(&layer_idx);
            let tech = lp
                .and_then(|l| l.extra.get("technology"))
                .and_then(|t| t.get("key").or(Some(t)))
                .and_then(|k| {
                    let mat = k.get("material").and_then(Value::as_str)?;
                    let thk = k.get("thickness_mm").and_then(Value::as_f64);
                    Some(match thk {
                        Some(t) if t > 0.0 => format!("{mat} {t:.1}mm"),
                        _ => mat.to_string(),
                    })
                })
                .unwrap_or_default();
            let is_open = part.contours.iter().any(|c| !c.closed);
            let mut warnings = 0u8;
            if is_open {
                warnings |= PART_WARN_OPEN;
            }
            if lp.is_none() {
                warnings |= PART_WARN_NO_SETTINGS;
            }
            let state_label = match (is_open, lp.is_none()) {
                (true, true) => "Open, No tech".to_string(),
                (true, false) => "Open".to_string(),
                (false, true) => "No tech".to_string(),
                (false, false) => "OK".to_string(),
            };
            let order = if !part.contours.is_empty() {
                let o = order_counter;
                order_counter += 1;
                Some(o)
            } else {
                None
            };
            self.meta.push(PartRowMeta {
                tech,
                warnings,
                state_label,
                order,
                is_open,
            });
        }
    }
}

/// Interactive event emitted when a user selects/activates rows in [`PartList`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PartListAction {
    SelectionChanged(Vec<usize>),
}

#[derive(Debug, Clone)]
enum FilterTerm {
    Index(usize),
    GreaterThan(f64),
    LessThan(f64),
    Text(String),
}

fn parse_filter_terms(filter: &str) -> Vec<FilterTerm> {
    let mut terms = Vec::new();
    for raw_word in filter.split_whitespace() {
        let word = raw_word.to_ascii_lowercase();
        if let Some(rest) = word.strip_prefix('#')
            && !rest.is_empty()
            && rest.chars().all(|c| c.is_ascii_digit())
            && let Ok(idx) = rest.parse::<usize>()
        {
            terms.push(FilterTerm::Index(idx));
            continue;
        }
        if let Some(rest) = word.strip_prefix('>')
            && !rest.is_empty()
            && let Ok(val) = rest.replace(',', ".").parse::<f64>()
            && val.is_finite()
        {
            terms.push(FilterTerm::GreaterThan(val));
            continue;
        }
        if let Some(rest) = word.strip_prefix('<')
            && !rest.is_empty()
            && let Ok(val) = rest.replace(',', ".").parse::<f64>()
            && val.is_finite()
        {
            terms.push(FilterTerm::LessThan(val));
            continue;
        }
        terms.push(FilterTerm::Text(word));
    }
    terms
}

/// Virtualized 8-column part table (`#`, `Name`, `Layer`, `Tech`, `State`, `Size`, `Order`, `Contours`)
/// supporting 30,000+ rows, column sorting, multi-select, and Python filter grammar
/// (`#2`, `>150`, `<150`, and case-insensitive substring matching).
#[derive(Debug, Clone, Default)]
pub struct PartList {
    pub rows: Vec<PartRow>,
    pub selected_index: Option<usize>,
    pub filter: String,
}

impl PartList {
    /// Return row indices matching `self.filter` using the Python filter grammar.
    pub fn filtered_indices(&self) -> Vec<usize> {
        let empty = PartListExtras::default();
        self.filtered_indices_with(&empty)
    }

    /// Return sorted row indices matching `self.filter`, `extras.layer_filter`, and `extras.warnings_only`.
    pub fn filtered_indices_with(&self, extras: &PartListExtras) -> Vec<usize> {
        let terms = parse_filter_terms(&self.filter);
        let mut out: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(idx, row)| {
                let meta = extras.meta.get(idx);
                if let Some(lf) = extras.layer_filter
                    && row.layer != lf
                {
                    return None;
                }
                if extras.warnings_only && !meta.is_some_and(|m| m.warnings != 0) {
                    return None;
                }
                let max_dim = row.width_mm.max(row.height_mm);
                let num_1 = idx + 1;
                let matches = terms.iter().all(|term| match term {
                    FilterTerm::Index(n) => num_1 == *n || row.uid == format!("part_{n}"),
                    FilterTerm::GreaterThan(v) => max_dim > *v,
                    FilterTerm::LessThan(v) => max_dim < *v,
                    FilterTerm::Text(q) => {
                        row.name.to_ascii_lowercase().contains(q)
                            || row.uid.to_ascii_lowercase().contains(q)
                            || format!("l{}", row.layer).contains(q)
                            || meta.is_some_and(|m| {
                                m.tech.to_ascii_lowercase().contains(q)
                                    || m.state_label.to_ascii_lowercase().contains(q)
                            })
                    }
                });
                matches.then_some(idx)
            })
            .collect();

        out.sort_by(|&a, &b| {
            let ra = &self.rows[a];
            let rb = &self.rows[b];
            let ma = extras.meta.get(a);
            let mb = extras.meta.get(b);
            let ord = match extras.sort_col {
                PartSortColumn::Num => a.cmp(&b),
                PartSortColumn::Name => ra
                    .name
                    .to_ascii_lowercase()
                    .cmp(&rb.name.to_ascii_lowercase())
                    .then_with(|| a.cmp(&b)),
                PartSortColumn::Layer => ra.layer.cmp(&rb.layer).then_with(|| a.cmp(&b)),
                PartSortColumn::Tech => ma
                    .map(|m| m.tech.as_str())
                    .unwrap_or("")
                    .cmp(mb.map(|m| m.tech.as_str()).unwrap_or(""))
                    .then_with(|| a.cmp(&b)),
                PartSortColumn::State => mb
                    .map(|m| m.warnings)
                    .unwrap_or(0)
                    .cmp(&ma.map(|m| m.warnings).unwrap_or(0))
                    .then_with(|| a.cmp(&b)),
                PartSortColumn::Size => ra
                    .width_mm
                    .max(ra.height_mm)
                    .total_cmp(&rb.width_mm.max(rb.height_mm))
                    .then_with(|| a.cmp(&b)),
                PartSortColumn::Order => ma
                    .and_then(|m| m.order)
                    .unwrap_or(a + 1)
                    .cmp(&mb.and_then(|m| m.order).unwrap_or(b + 1)),
                PartSortColumn::Contours => ra.contours.cmp(&rb.contours).then_with(|| a.cmp(&b)),
            };
            if extras.sort_desc { ord.reverse() } else { ord }
        });

        out
    }

    pub fn visible_count(&self) -> usize {
        self.filtered_indices().len()
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        let state_id = egui::Id::unique(("part_list_extras", ui.scope_id()));
        let mut extras = ui
            .ctx()
            .data_mut(|d| d.get_temp::<PartListExtras>(state_id).unwrap_or_default());
        let _ = self.show_with_extras(ui, &mut extras);
        ui.ctx().data_mut(|d| d.insert_temp(state_id, extras));
    }

    /// Render the full 8-column virtualized table with sorting, multi-select, layer filter,
    /// and warnings-only toggle.
    pub fn show_with_extras(
        &mut self,
        ui: &mut egui::Ui,
        extras: &mut PartListExtras,
    ) -> Option<PartListAction> {
        let mut action = None;

        let vis = self.filtered_indices_with(extras).len();
        let avail_filter_w = ui.available_width();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let count_txt = format!("{vis}");
            let badge_reserve = (count_txt.len() as f32 * 8.0 + 18.0).max(32.0);
            let filter_resp = ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .hint_text("Filter (#2, >150, <150, name)…")
                    .desired_width((avail_filter_w - badge_reserve).max(72.0)),
            );
            filter_resp.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Filter parts"));
            ui.add(
                egui::Label::new(RichText::new(count_txt).monospace().small())
                    .wrap_mode(egui::TextWrapMode::Extend),
            );
        });

        ui.horizontal_wrapped(|ui| {
            let lf_label = match extras.layer_filter {
                Some(l) => format!("L{l}"),
                None => "All".to_string(),
            };
            let lf_cb = egui::ComboBox::from_id_salt("part_list_layer_filter")
                .selected_text(&lf_label)
                .width(56.0)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(extras.layer_filter.is_none(), "All")
                        .clicked()
                    {
                        extras.layer_filter = None;
                    }
                    for l in 0..N_LAYERS as i32 {
                        let sel = extras.layer_filter == Some(l);
                        if ui.selectable_label(sel, format!("L{l}")).clicked() {
                            extras.layer_filter = Some(l);
                        }
                    }
                });
            lf_cb.response.widget_info({
                let lbl = format!("Filter by layer ({lf_label})");
                move || WidgetInfo::labeled(Role::ComboBox, true, lbl.clone())
            });
            ui.checkbox(&mut extras.warnings_only, "Warn");
        });

        let filtered = self.filtered_indices_with(extras);
        let mods = ui.input(|i| i.modifiers);

        let headers = [
            (PartSortColumn::Num, "#", 26.0_f32),
            (PartSortColumn::Name, "Name", 104.0),
            (PartSortColumn::Layer, "Layer", 46.0),
            (PartSortColumn::Tech, "Tech", 62.0),
            (PartSortColumn::State, "State", 46.0),
            (PartSortColumn::Size, "Size", 70.0),
            (PartSortColumn::Order, "Order", 42.0),
            (PartSortColumn::Contours, "Contours", 58.0),
        ];

        egui::ScrollArea::horizontal()
            .id_salt("part_list_hscroll")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let mut table = TableBuilder::new(ui)
                    .striped(true)
                    .resizable(false)
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center));
                for &(_, _, w) in &headers {
                    table = table.column(Column::exact(w).clip(true));
                }

                table
                    .header(22.0, |mut header| {
                        for (col, title, _) in headers {
                            header.col(|ui| {
                                let is_cur = extras.sort_col == col;
                                let resp = ui.selectable_label(is_cur, title);
                                resp.widget_info(move || {
                                    WidgetInfo::labeled(Role::Button, true, title)
                                });
                                if resp.clicked() {
                                    if is_cur {
                                        extras.sort_desc = !extras.sort_desc;
                                    } else {
                                        extras.sort_col = col;
                                        extras.sort_desc = false;
                                    }
                                }
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(20.0, filtered.len(), |mut row| {
                            let view_pos = row.index();
                            let row_idx = filtered[view_pos];
                            let item = &self.rows[row_idx];
                            let meta = extras.meta.get(row_idx);
                            let selected = self.selected_index == Some(row_idx)
                                || extras.selected_indices.contains(&row_idx);

                            let mut row_clicked = false;
                            // #
                            row.col(|ui| {
                                ui.label(
                                    RichText::new(format!("{}", row_idx + 1))
                                        .monospace()
                                        .small(),
                                );
                            });
                            // Name
                            row.col(|ui| {
                                let resp = ui
                                    .add(egui::Button::selectable(selected, &item.name).truncate())
                                    .on_hover_text(&item.name);
                                if resp.clicked() {
                                    row_clicked = true;
                                }
                            });
                            // Layer with swatch
                            row.col(|ui| {
                                let (swatch, _) =
                                    ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                                ui.painter().rect_filled(
                                    swatch,
                                    CornerRadius::same(2),
                                    layer_color(item.layer),
                                );
                                ui.label(RichText::new(format!("L{}", item.layer)).small());
                            });
                            // Tech
                            row.col(|ui| {
                                let tech_txt = meta
                                    .map(|m| m.tech.as_str())
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or("—");
                                ui.add(
                                    egui::Label::new(RichText::new(tech_txt).small()).truncate(),
                                );
                            });
                            // State
                            row.col(|ui| {
                                let (txt, col) = match meta {
                                    Some(m) if m.warnings != 0 => (
                                        m.state_label.as_str(),
                                        Color32::from_rgb(0xFF, 0xB3, 0x00),
                                    ),
                                    Some(m) if !m.state_label.is_empty() => (
                                        m.state_label.as_str(),
                                        Color32::from_rgb(0x66, 0xBB, 0x6A),
                                    ),
                                    _ => ("OK", Color32::from_gray(170)),
                                };
                                ui.add(
                                    egui::Label::new(RichText::new(txt).small().color(col))
                                        .truncate(),
                                );
                            });
                            // Size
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
                            // Order
                            row.col(|ui| {
                                let ord = meta.and_then(|m| m.order).unwrap_or(row_idx + 1);
                                ui.label(RichText::new(format!("{ord}")).monospace().small());
                            });
                            // Contours
                            row.col(|ui| {
                                ui.label(
                                    RichText::new(format!("{}", item.contours))
                                        .monospace()
                                        .small(),
                                );
                            });

                            if row_clicked {
                                if mods.ctrl || mods.command {
                                    if !extras.selected_indices.remove(&row_idx) {
                                        extras.selected_indices.insert(row_idx);
                                    }
                                    self.selected_index = Some(row_idx);
                                } else if mods.shift
                                    && let Some(anchor) = self.selected_index
                                    && let Some(a_pos) = filtered.iter().position(|&i| i == anchor)
                                {
                                    let lo = a_pos.min(view_pos);
                                    let hi = a_pos.max(view_pos);
                                    extras.selected_indices.clear();
                                    for &fi in &filtered[lo..=hi] {
                                        extras.selected_indices.insert(fi);
                                    }
                                } else {
                                    extras.selected_indices.clear();
                                    extras.selected_indices.insert(row_idx);
                                    self.selected_index = Some(row_idx);
                                }
                                let sel_vec: Vec<usize> =
                                    extras.selected_indices.iter().copied().collect();
                                action = Some(PartListAction::SelectionChanged(sel_vec));
                            }
                        });
                    });
            });

        action
    }
}

/// Real `GP.*` layer parameter entry backed by `ParamRegistry::embedded().layer_params()`.
#[derive(Debug, Clone)]
pub struct TechParamEntry {
    pub key: String,
    pub group: String,
    pub label: String,
    pub value: String,
    pub unit: String,
    pub type_name: String,
    pub default_value: String,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub options: IndexMap<String, String>,
    pub primary: bool,
    pub stage: Option<usize>,
    pub origin: ValueSourceTag,
    pub overridden_from: Option<ValueSourceTag>,
}

/// Interactive edit emitted by [`TechForm::show_interactive`].
#[derive(Debug, Clone, PartialEq)]
pub enum TechFormEvent {
    ValueChanged { key: String, value: Value },
    ResetKey { key: String },
}

const TECH_GROUPS: [&str; 10] = [
    "Cut",
    "Pierce",
    "Pierce Stage 1",
    "Pierce Stage 2",
    "Pierce Stage 3",
    "Pierce Stage 4",
    "Pierce Stage 5",
    "Gas & Nozzle",
    "Height Follower",
    "Corner / Speed Curve",
];

fn stage_index_of(key: &str) -> Option<usize> {
    const PREFIXES: &[&str] = &[
        "GP.DrillHeight",
        "GP.DrillFocusPos",
        "GP.DrillPower",
        "GP.DrillFreq",
        "GP.DrillPeakCurrent",
        "GP.DrillGasType",
        "GP.DrillGasPressure",
        "GP.DrillDelay",
        "GP.EnableFocusGradual",
        "GP.FocusGradualEndPos",
        "GP.FocusGradualTime",
        "GP.EnableGradualDrill",
        "GP.GradualTime",
        "GP.BeforeLaserOffDelay",
        "GP.AfterLaserOffDelay",
    ];
    for p in PREFIXES {
        if let Some(rest) = key.strip_prefix(p)
            && !rest.is_empty()
            && rest.chars().all(|c| c.is_ascii_digit())
            && let Ok(s) = rest.parse::<usize>()
            && s < 5
        {
            return Some(s);
        }
    }
    None
}

fn classify_gp_param(key: &str) -> (&'static str, bool, Option<usize>) {
    if let Some(stage) = stage_index_of(key) {
        let group = match stage {
            0 => "Pierce Stage 1",
            1 => "Pierce Stage 2",
            2 => "Pierce Stage 3",
            3 => "Pierce Stage 4",
            _ => "Pierce Stage 5",
        };
        let is_primary = key.starts_with("GP.DrillHeight")
            || key.starts_with("GP.DrillFocusPos")
            || key.starts_with("GP.DrillPeakCurrent")
            || key.starts_with("GP.DrillPower")
            || key.starts_with("GP.DrillFreq")
            || key.starts_with("GP.DrillGasType")
            || key.starts_with("GP.DrillGasPressure")
            || key.starts_with("GP.DrillDelay");
        return (group, is_primary, Some(stage));
    }

    match key {
        "GP.CutSpeed" | "GP.CutPeakCurrent" | "GP.CutPower" | "GP.CutFreq" => ("Cut", true, None),
        "GP.SlowStart"
        | "GP.SlowStartLength"
        | "GP.SlowStartSpeed"
        | "GP.LaserOnDelay"
        | "GP.LaserOffBeforeDelay"
        | "GP.LaserOffAfterDelay"
        | "GP.PreLaserOnFactor" => ("Cut", false, None),
        "GP.ManuType" => ("Pierce", true, None),
        k if k == "GP.PreDrill"
            || k == "GP.EnableSmoothPierce"
            || k.starts_with("GP.SmoothPierce")
            || k == "GP.NoManu"
            || k == "GP.PreDrillIsNotUp"
            || k == "GP.AfterPreDrillMustDrillBeforeCut"
            || k.starts_with("GP.BoltDrill_") =>
        {
            ("Pierce", false, None)
        }
        "GP.CutGasType" | "GP.CutAirPressure" => ("Gas & Nozzle", true, None),
        "GP.ShortDistGasKeepOn" | "GP.NoCloseGasInManu" | "GP.WithFilm" => {
            ("Gas & Nozzle", false, None)
        }
        k if k.starts_with("GP.CleanResidue_") => ("Gas & Nozzle", false, None),
        "GP.CutHeight" | "GP.CutFocusPos" | "GP.UpHeight" => ("Height Follower", true, None),
        k if k == "GP.NoFollow"
            || k == "GP.ShortDistNoUp"
            || k == "GP.AdvFixHeightCutPos"
            || k.starts_with("GP.ZFVibAbat") =>
        {
            ("Height Follower", false, None)
        }
        k if k.contains("Curve")
            || k.contains("AdjustWithSpeed")
            || k.starts_with("GP.UD_")
            || k == "GP.LeadLineParam_Enable" =>
        {
            ("Corner / Speed Curve", false, None)
        }
        _ => ("Advanced", false, None),
    }
}

fn friendly_label_for_gp(key: &str) -> String {
    if let Some(s) = stage_index_of(key) {
        let sn = s + 1;
        let suffix = key.trim_end_matches(|c: char| c.is_ascii_digit());
        let field = match suffix {
            "GP.DrillHeight" => "pierce height",
            "GP.DrillFocusPos" => "focus pos",
            "GP.DrillPeakCurrent" => "peak power",
            "GP.DrillPower" => "duty cycle",
            "GP.DrillFreq" => "frequency",
            "GP.DrillGasType" => "assist gas",
            "GP.DrillGasPressure" => "gas pressure",
            "GP.DrillDelay" => "pierce time",
            "GP.EnableFocusGradual" => "gradual focus",
            "GP.FocusGradualEndPos" => "focus end pos",
            "GP.FocusGradualTime" => "focus ramp time",
            "GP.EnableGradualDrill" => "gradual pierce",
            "GP.GradualTime" => "pierce ramp time",
            "GP.BeforeLaserOffDelay" => "pre-off delay",
            "GP.AfterLaserOffDelay" => "post-off delay",
            _ => return humanize_key(key),
        };
        return format!("Stage {sn} {field}");
    }

    match key {
        "GP.CutSpeed" => "Cut speed".to_string(),
        "GP.CutPeakCurrent" => "Peak power".to_string(),
        "GP.CutPower" => "Duty cycle".to_string(),
        "GP.CutFreq" => "PWM frequency".to_string(),
        "GP.CutGasType" => "Assist gas".to_string(),
        "GP.CutAirPressure" => "Gas pressure".to_string(),
        "GP.CutHeight" => "Cutting height".to_string(),
        "GP.CutFocusPos" => "Focus position".to_string(),
        "GP.UpHeight" => "Lift height".to_string(),
        "GP.ManuType" => "Pierce mode".to_string(),
        "GP.NoManu" => "Skip piercing".to_string(),
        "GP.NoFollow" => "Disable height follow".to_string(),
        "GP.ShortDistNoUp" => "Short move no lift".to_string(),
        "GP.ShortDistGasKeepOn" => "Keep gas on short move".to_string(),
        "GP.NoCloseGasInManu" => "Keep gas on during pierce".to_string(),
        "GP.PreDrill" => "Pre-pierce".to_string(),
        "GP.WithFilm" => "Cut with protective film".to_string(),
        "GP.SlowStart" => "Slow start".to_string(),
        "GP.SlowStartLength" => "Slow start length".to_string(),
        "GP.SlowStartSpeed" => "Slow start speed".to_string(),
        "GP.LaserOnDelay" => "Laser-on delay".to_string(),
        "GP.LaserOffBeforeDelay" => "Pre-laser-off delay".to_string(),
        "GP.LaserOffAfterDelay" => "Post-laser-off delay".to_string(),
        "GP.PreLaserOnFactor" => "Pre-laser-on factor".to_string(),
        "GP.PowerAdjustWithSpeed" => "Power curve with speed".to_string(),
        "GP.FreqAdjustWithSpeed" => "Frequency curve with speed".to_string(),
        "GP.PWMCurveNodes" => "PWM curve nodes".to_string(),
        "GP.FreqCurveNodes" => "Frequency curve nodes".to_string(),
        "GP.PowerCurveSmoothType" => "Power curve smoothing".to_string(),
        "GP.FreqCurveSmoothType" => "Frequency curve smoothing".to_string(),
        "GP.EnableSmoothPierce" => "Smooth pierce".to_string(),
        "GP.ZFVibAbatType" => "Follower vibration damping".to_string(),
        "GP.LeadLineParam_Enable" => "Lead-in process params".to_string(),
        "GP.Note" => "Layer note".to_string(),
        "GP.LayerFileName" => "Layer file name".to_string(),
        "GP.RecentFile" => "Recent file".to_string(),
        _ => humanize_key(key),
    }
}

fn humanize_key(key: &str) -> String {
    let bare = key.strip_prefix("GP.").unwrap_or(key);
    let mut out = String::with_capacity(bare.len() + 8);
    let chars: Vec<char> = bare.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c == '_' {
            out.push(' ');
            continue;
        }
        if i > 0 && c.is_ascii_uppercase() {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase());
            if prev.is_ascii_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_ascii_uppercase() && next_lower)
            {
                out.push(' ');
            }
        }
        out.push(c);
    }
    out
}

fn resolved_enum_options(def: &ParamDef) -> IndexMap<String, String> {
    let mut out = IndexMap::new();
    if def.key.contains("GasType") {
        for (i, name) in GAS_NAMES.iter().enumerate() {
            out.insert(i.to_string(), (*name).to_string());
        }
        return out;
    }
    if def.key == "GP.ManuType" {
        let labels = [
            "Direct (no pierce)",
            "Direct pierce",
            "1-stage pierce",
            "2-stage pierce",
            "3-stage pierce",
            "Pre-pierce (direct)",
            "4-stage pierce",
            "5-stage pierce",
        ];
        for (i, lbl) in labels.iter().enumerate() {
            out.insert(i.to_string(), (*lbl).to_string());
        }
        return out;
    }
    if def.key == "GP.ZFVibAbatType" {
        out.insert("0".to_string(), "Off".to_string());
        out.insert("1".to_string(), "Standard".to_string());
        out.insert("2".to_string(), "Strong".to_string());
        return out;
    }
    if def.key == "GP.PowerCurveSmoothType" || def.key == "GP.FreqCurveSmoothType" {
        out.insert("0".to_string(), "Linear".to_string());
        out.insert("1".to_string(), "Smooth".to_string());
        out.insert("2".to_string(), "Cubic".to_string());
        return out;
    }
    for (k, v) in &def.options {
        out.insert(k.clone(), v.clone());
    }
    out
}

/// Format a `serde_json::Value` into the string representation stored in [`TechParamEntry::value`].
pub fn json_value_to_param_str(val: &Value, type_name: &str) -> String {
    match val {
        Value::Bool(b) => if *b { "1" } else { "0" }.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(f) = n.as_f64() {
                if type_name == "int" || type_name == "enum" {
                    (f.round_ties_even() as i64).to_string()
                } else {
                    format_trimmed(f, '.')
                }
            } else {
                n.to_string()
            }
        }
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Parse a [`TechParamEntry`] text value back into a typed `serde_json::Value`.
pub fn parse_param_str_to_json(entry: &TechParamEntry, raw: &str) -> Result<Value, String> {
    let t = raw.trim();
    match entry.type_name.as_str() {
        "bool" => {
            let b = matches!(t.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
            Ok(Value::Bool(b))
        }
        "int" | "enum" => {
            let i = if let Ok(v) = t.parse::<i64>() {
                v
            } else if let Ok(f) = t.replace(',', ".").parse::<f64>()
                && f.is_finite()
            {
                f.round_ties_even() as i64
            } else {
                return Err(format!("{}: expected integer", entry.key));
            };
            if let (Some(lo), Some(hi)) = (entry.min, entry.max)
                && hi > lo
                && ((i as f64) < lo || (i as f64) > hi)
            {
                return Err(format!("{}: {i} outside [{lo}, {hi}]", entry.key));
            }
            Ok(json!(i))
        }
        "double" => {
            let f = t
                .replace(',', ".")
                .parse::<f64>()
                .map_err(|_| format!("{}: expected number", entry.key))?;
            if !f.is_finite() {
                return Err(format!("{}: non-finite number", entry.key));
            }
            if let (Some(lo), Some(hi)) = (entry.min, entry.max)
                && hi > lo
                && (f < lo || f > hi)
            {
                return Err(format!("{}: {f} outside [{lo}, {hi}]", entry.key));
            }
            Ok(json!(f))
        }
        _ => Ok(Value::String(raw.to_string())),
    }
}

/// Parent switch parameter (`DEPENDS` map matching Python `techform.py`).
fn parent_switch_for(key: &str) -> Option<&'static str> {
    match key {
        "GP.SlowStartLength" | "GP.SlowStartSpeed" => Some("GP.SlowStart"),
        k if k.starts_with("GP.SmoothPierce") => Some("GP.EnableSmoothPierce"),
        k if k.starts_with("GP.CleanResidue_") && k != "GP.CleanResidue_Enable" => {
            Some("GP.CleanResidue_Enable")
        }
        "GP.PWMCurveNodes" | "GP.PowerCurveSmoothType" => Some("GP.PowerAdjustWithSpeed"),
        "GP.FreqCurveNodes" | "GP.FreqCurveSmoothType" => Some("GP.FreqAdjustWithSpeed"),
        "GP.BoltDrill_Power_1" | "GP.BoltDrill_Freq_1" => Some("GP.BoltDrill_Enable_1"),
        "GP.BoltDrill_Power_2" | "GP.BoltDrill_Freq_2" => Some("GP.BoltDrill_Enable_2"),
        "GP.BoltDrill_Power_3" | "GP.BoltDrill_Freq_3" => Some("GP.BoltDrill_Enable_3"),
        "GP.BoltDrill_Power_4" | "GP.BoltDrill_Freq_4" => Some("GP.BoltDrill_Enable_4"),
        "GP.BoltDrill_Power_5" | "GP.BoltDrill_Freq_5" => Some("GP.BoltDrill_Enable_5"),
        "GP.FocusGradualEndPos0" | "GP.FocusGradualTime0" => Some("GP.EnableFocusGradual0"),
        "GP.FocusGradualEndPos1" | "GP.FocusGradualTime1" => Some("GP.EnableFocusGradual1"),
        "GP.FocusGradualEndPos2" | "GP.FocusGradualTime2" => Some("GP.EnableFocusGradual2"),
        "GP.FocusGradualEndPos3" | "GP.FocusGradualTime3" => Some("GP.EnableFocusGradual3"),
        "GP.FocusGradualEndPos4" | "GP.FocusGradualTime4" => Some("GP.EnableFocusGradual4"),
        "GP.GradualTime0" => Some("GP.EnableGradualDrill0"),
        "GP.GradualTime1" => Some("GP.EnableGradualDrill1"),
        "GP.GradualTime2" => Some("GP.EnableGradualDrill2"),
        "GP.GradualTime3" => Some("GP.EnableGradualDrill3"),
        "GP.GradualTime4" => Some("GP.EnableGradualDrill4"),
        _ => None,
    }
}

fn tech_unit_conversion(canonical_unit: &str, units: &UnitsConfig) -> (f64, String) {
    let norm = canonical_unit.replace(' ', "");
    match norm.as_str() {
        "mm/s" => {
            if units.speed.eq_ignore_ascii_case("mm/min") {
                (60.0, "mm/min".to_string())
            } else if units.speed.eq_ignore_ascii_case("in/min") {
                (60.0 / 25.4, "in/min".to_string())
            } else {
                (1.0, "mm/s".to_string())
            }
        }
        "mm" => {
            if units.length.eq_ignore_ascii_case("in") {
                (1.0 / 25.4, "in".to_string())
            } else {
                (1.0, "mm".to_string())
            }
        }
        "bar" => {
            if units.pressure.eq_ignore_ascii_case("MPa") {
                (0.1, "MPa".to_string())
            } else if units.pressure.eq_ignore_ascii_case("psi") {
                (14.503_773_773_020_923, "psi".to_string())
            } else {
                (1.0, "bar".to_string())
            }
        }
        _ => (1.0, canonical_unit.to_string()),
    }
}

fn parse_curve_nodes(raw: &str) -> Vec<[f64; 2]> {
    let s = raw.trim();
    if s.is_empty() {
        return vec![[0.0, 20.0], [50.0, 60.0], [100.0, 100.0]];
    }
    if s.starts_with('[')
        && let Ok(pts) = serde_json::from_str::<Vec<[f64; 2]>>(s)
        && !pts.is_empty()
    {
        return pts;
    }
    let mut out = Vec::new();
    for pair in s.split(';') {
        let mut it = pair.split(',');
        if let (Some(xs), Some(ys)) = (it.next(), it.next())
            && let (Ok(x), Ok(y)) = (xs.trim().parse::<f64>(), ys.trim().parse::<f64>())
            && x.is_finite()
            && y.is_finite()
        {
            out.push([x.clamp(0.0, 100.0), y.clamp(0.0, 100.0)]);
        }
    }
    if out.is_empty() {
        vec![[0.0, 20.0], [50.0, 60.0], [100.0, 100.0]]
    } else {
        out.sort_by(|a, b| a[0].total_cmp(&b[0]));
        out
    }
}

fn format_curve_nodes(nodes: &[[f64; 2]]) -> String {
    nodes
        .iter()
        .map(|p| {
            format!(
                "{:.1},{:.1}",
                p[0].clamp(0.0, 100.0),
                p[1].clamp(0.0, 100.0)
            )
        })
        .collect::<Vec<_>>()
        .join(";")
}

fn render_speed_curve_editor(
    ui: &mut egui::Ui,
    id_salt: &str,
    title: &str,
    y_label: &str,
    raw_value: &mut String,
    read_only: bool,
) -> Option<String> {
    let mut nodes = parse_curve_nodes(raw_value);
    let mut changed = false;
    ui.push_id(id_salt, |ui| {
        ui.label(RichText::new(title).small().strong());
        let plot_resp = Plot::new(("speed_curve_plot", id_salt))
            .height(140.0)
            .include_x(0.0)
            .include_x(100.0)
            .include_y(0.0)
            .include_y(100.0)
            .allow_scroll(false)
            .show_axes([true, true])
            .show_grid([true, true])
            .show(ui, |plot_ui| {
                let tokens = ThemeTokens::for_theme(current_theme_from_ctx(plot_ui.ctx()));
                let line_pts = PlotPoints::new(nodes.clone());
                plot_ui.line(Line::new(y_label, line_pts).color(tokens.info));
                let dot_pts = PlotPoints::new(nodes.clone());
                plot_ui.points(
                    Points::new("Nodes", dot_pts)
                        .radius(4.5)
                        .color(tokens.warning),
                );
                if !read_only && plot_ui.response().clicked() {
                    plot_ui.pointer_coordinate()
                } else {
                    None
                }
            });
        if let Some(coord) = plot_resp.inner {
            let nx = coord.x.clamp(0.0, 100.0);
            let ny = coord.y.clamp(0.0, 100.0);
            if let Some(near) = nodes.iter_mut().find(|p| (p[0] - nx).abs() < 4.0) {
                near[1] = ny;
            } else if nodes.len() < 16 {
                nodes.push([nx, ny]);
                nodes.sort_by(|a, b| a[0].total_cmp(&b[0]));
            }
            changed = true;
        }
        ui.horizontal_wrapped(|ui| {
            for idx in 0..nodes.len() {
                ui.label(RichText::new(format!("#{}:", idx + 1)).small().weak());
                changed |= ui
                    .add_enabled(
                        !read_only,
                        egui::DragValue::new(&mut nodes[idx][0])
                            .range(0.0..=100.0)
                            .speed(1.0)
                            .suffix("%"),
                    )
                    .on_disabled_hover_text("Curve is read-only")
                    .changed();
                changed |= ui
                    .add_enabled(
                        !read_only,
                        egui::DragValue::new(&mut nodes[idx][1])
                            .range(0.0..=100.0)
                            .speed(1.0)
                            .suffix("%"),
                    )
                    .on_disabled_hover_text("Curve is read-only")
                    .changed();
            }
            if !read_only && nodes.len() > 2 && ui.small_button("Remove last").clicked() {
                nodes.pop();
                changed = true;
            }
            if !read_only && ui.small_button("Reset curve").clicked() {
                nodes = vec![[0.0, 20.0], [50.0, 60.0], [100.0, 100.0]];
                changed = true;
            }
        });
    });
    if changed {
        nodes.sort_by(|a, b| a[0].total_cmp(&b[0]));
        let s = format_curve_nodes(&nodes);
        *raw_value = s.clone();
        Some(s)
    } else {
        None
    }
}

/// Searchable 164-parameter `GP.*` technology recipe editor form loaded strictly from
/// `ParamRegistry::embedded().layer_params()`.
#[derive(Debug, Clone)]
pub struct TechForm {
    pub params: Vec<TechParamEntry>,
    pub filter: String,
    pub show_all: bool,
    pub units: UnitsConfig,
    pub supports_height_follower: bool,
    input_ids: Vec<egui::Id>,
    next_input_ids: Vec<egui::Id>,
    display_drafts: IndexMap<String, String>,
}

impl Default for TechForm {
    fn default() -> Self {
        Self {
            params: Vec::new(),
            filter: String::new(),
            show_all: false,
            units: UnitsConfig::default(),
            supports_height_follower: true,
            input_ids: Vec::new(),
            next_input_ids: Vec::new(),
            display_drafts: IndexMap::new(),
        }
    }
}

impl TechForm {
    /// Populate all 164 real `"layer"` table parameters from `ParamRegistry::embedded()`.
    pub fn with_default_gp_params() -> Self {
        let reg = ParamRegistry::embedded().expect("embedded rslaser_params.json must load");
        let layer_defs = reg.layer_params();
        let mut params = Vec::with_capacity(layer_defs.len());

        for def in layer_defs {
            let (group, primary, stage) = classify_gp_param(&def.key);
            let options = resolved_enum_options(def);
            let (min, max) = def.effective_range();
            let unit = if def.type_name == "enum" {
                String::new()
            } else {
                def.unit.clone()
            };
            params.push(TechParamEntry {
                key: def.key.clone(),
                group: group.to_string(),
                label: friendly_label_for_gp(&def.key),
                value: def.default.clone(),
                unit,
                type_name: def.type_name.clone(),
                default_value: def.default.clone(),
                min,
                max,
                options,
                primary,
                stage,
                origin: ValueSourceTag::Recipe,
                overridden_from: None,
            });
        }

        Self {
            params,
            filter: String::new(),
            show_all: false,
            units: UnitsConfig::default(),
            supports_height_follower: true,
            input_ids: Vec::new(),
            next_input_ids: Vec::new(),
            display_drafts: IndexMap::new(),
        }
    }

    pub fn set_units(&mut self, units: UnitsConfig) {
        if self.units != units {
            self.units = units;
            self.display_drafts.clear();
        }
    }

    pub fn has_focused_input(&self, ctx: &egui::Context) -> bool {
        ctx.memory(|m| m.focused().is_some_and(|id| self.input_ids.contains(&id)))
    }

    fn bool_param_is_on(&self, key: &str) -> bool {
        self.entry(key).is_some_and(|e| {
            matches!(
                e.value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
    }

    pub fn entry(&self, key: &str) -> Option<&TechParamEntry> {
        self.params.iter().find(|p| p.key == key)
    }

    pub fn entry_mut(&mut self, key: &str) -> Option<&mut TechParamEntry> {
        self.params.iter_mut().find(|p| p.key == key)
    }

    pub fn get_value(&self, key: &str) -> Option<Value> {
        let e = self.entry(key)?;
        parse_param_str_to_json(e, &e.value).ok()
    }

    pub fn set_value_and_source(
        &mut self,
        key: &str,
        value: &Value,
        origin: ValueSourceTag,
        overridden_from: Option<ValueSourceTag>,
    ) {
        if let Some(e) = self.entry_mut(key) {
            e.value = json_value_to_param_str(value, &e.type_name);
            e.origin = origin;
            e.overridden_from = overridden_from;
        }
    }

    pub fn set_from_map(&mut self, values: &IndexMap<String, Value>) {
        for entry in &mut self.params {
            if let Some(v) = values.get(&entry.key) {
                entry.value = json_value_to_param_str(v, &entry.type_name);
            } else {
                entry.value = entry.default_value.clone();
            }
            entry.origin = ValueSourceTag::Recipe;
            entry.overridden_from = None;
        }
    }

    pub fn to_json_map(&self) -> IndexMap<String, Value> {
        let mut out = IndexMap::with_capacity(self.params.len());
        for e in &self.params {
            if let Ok(v) = parse_param_str_to_json(e, &e.value) {
                out.insert(e.key.clone(), v);
            }
        }
        out
    }

    pub fn reset_to_defaults(&mut self) {
        for e in &mut self.params {
            e.value = e.default_value.clone();
            e.origin = ValueSourceTag::Recipe;
            e.overridden_from = None;
        }
    }

    fn active_pierce_stages(&self) -> usize {
        let manu = self
            .entry("GP.ManuType")
            .and_then(|e| e.value.trim().parse::<i64>().ok())
            .unwrap_or(2);
        pierce_stages(manu)
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        let _ = self.show_interactive(ui, false);
    }

    /// Render the grouped, searchable 164-parameter editor wrapped in a vertical `ScrollArea`.
    pub fn show_interactive(&mut self, ui: &mut egui::Ui, read_only: bool) -> Vec<TechFormEvent> {
        self.show_interactive_impl(ui, read_only, true)
    }

    /// Render the grouped, searchable 164-parameter editor without adding an inner `ScrollArea`
    /// (for callers that already wrap the panel inside their own vertical scroll container).
    pub fn show_interactive_unscrolled(
        &mut self,
        ui: &mut egui::Ui,
        read_only: bool,
    ) -> Vec<TechFormEvent> {
        self.show_interactive_impl(ui, read_only, false)
    }

    fn show_interactive_impl(
        &mut self,
        ui: &mut egui::Ui,
        read_only: bool,
        with_scroll: bool,
    ) -> Vec<TechFormEvent> {
        let mut events = Vec::new();
        self.next_input_ids.clear();
        let override_count = self
            .params
            .iter()
            .filter(|p| p.origin != ValueSourceTag::Recipe || p.overridden_from.is_some())
            .count();

        ui.horizontal(|ui| {
            let search_w = (ui.available_width() - 96.0).max(120.0);
            let search = ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .hint_text("Search 164 GP.* parameters…")
                    .desired_width(search_w),
            );
            self.next_input_ids.push(search.id);
            search.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Search parameters"));
            ui.checkbox(&mut self.show_all, "Show all");
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            ui.add(
                egui::Label::new(
                    RichText::new(format!("{} params", self.params.len()))
                        .small()
                        .weak(),
                )
                .wrap_mode(egui::TextWrapMode::Extend),
            );
            if override_count > 0 {
                let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("{override_count} overridden"))
                            .small()
                            .strong()
                            .color(tokens.warning),
                    )
                    .wrap_mode(egui::TextWrapMode::Extend),
                );
            }
        });
        ui.add_space(4.0);

        let q = self.filter.trim().to_ascii_lowercase();
        let active_stages = self.active_pierce_stages();
        let power_curve_on = self.bool_param_is_on("GP.PowerAdjustWithSpeed");
        let freq_curve_on = self.bool_param_is_on("GP.FreqAdjustWithSpeed");
        let parent_states: IndexMap<&'static str, bool> = [
            "GP.SlowStart",
            "GP.EnableSmoothPierce",
            "GP.CleanResidue_Enable",
            "GP.PowerAdjustWithSpeed",
            "GP.FreqAdjustWithSpeed",
            "GP.BoltDrill_Enable_1",
            "GP.BoltDrill_Enable_2",
            "GP.BoltDrill_Enable_3",
            "GP.BoltDrill_Enable_4",
            "GP.BoltDrill_Enable_5",
            "GP.EnableFocusGradual0",
            "GP.EnableFocusGradual1",
            "GP.EnableFocusGradual2",
            "GP.EnableFocusGradual3",
            "GP.EnableFocusGradual4",
            "GP.EnableGradualDrill0",
            "GP.EnableGradualDrill1",
            "GP.EnableGradualDrill2",
            "GP.EnableGradualDrill3",
            "GP.EnableGradualDrill4",
        ]
        .into_iter()
        .map(|k| (k, self.bool_param_is_on(k)))
        .collect();
        let units_snapshot = self.units.clone();
        let all_groups = [
            TECH_GROUPS[0],
            TECH_GROUPS[1],
            TECH_GROUPS[2],
            TECH_GROUPS[3],
            TECH_GROUPS[4],
            TECH_GROUPS[5],
            TECH_GROUPS[6],
            TECH_GROUPS[7],
            TECH_GROUPS[8],
            TECH_GROUPS[9],
            "Advanced",
        ];

        let mut render_groups = |ui: &mut egui::Ui| {
            for group in all_groups {
                if !self.show_all && q.is_empty() && group == "Advanced" {
                    continue;
                }
                let idxs: Vec<usize> = self
                    .params
                    .iter()
                    .enumerate()
                    .filter_map(|(i, p)| {
                        if p.group != group {
                            return None;
                        }
                        if !q.is_empty() {
                            let matches = p.label.to_ascii_lowercase().contains(&q)
                                || p.key.to_ascii_lowercase().contains(&q)
                                || p.group.to_ascii_lowercase().contains(&q);
                            return matches.then_some(i);
                        }
                        if let Some(st) = p.stage
                            && !self.show_all
                            && st >= active_stages
                        {
                            return None;
                        }
                        if let Some(parent_key) = parent_switch_for(&p.key)
                            && !self.show_all
                            && !parent_states.get(parent_key).copied().unwrap_or(false)
                        {
                            return None;
                        }
                        let is_overridden =
                            p.origin != ValueSourceTag::Recipe || p.overridden_from.is_some();
                        if self.show_all || p.primary || is_overridden {
                            Some(i)
                        } else {
                            None
                        }
                    })
                    .collect();
                if idxs.is_empty() {
                    continue;
                }
                let open = if group == "Height Follower" && !self.supports_height_follower {
                    false
                } else {
                    !q.is_empty()
                        || matches!(
                            group,
                            "Cut"
                                | "Pierce"
                                | "Pierce Stage 1"
                                | "Gas & Nozzle"
                                | "Height Follower"
                        )
                        || (group == "Corner / Speed Curve" && (power_curve_on || freq_curve_on))
                };
                let sec_salt = (
                    "tech_sec",
                    group,
                    group != "Height Follower" || self.supports_height_follower,
                );
                egui::CollapsingHeader::new(format!("{group} ({})", idxs.len()))
                    .id_salt(sec_salt)
                    .default_open(open)
                    .show(ui, |ui| {
                        egui::Grid::new(("tech_group_grid", group))
                            .num_columns(4)
                            .spacing(vec2(8.0, 4.0))
                            .show(ui, |ui| {
                                for i in idxs {
                                    let entry = &mut self.params[i];
                                    let parent_req = parent_switch_for(&entry.key);
                                    let dep_enabled = parent_req.is_none_or(|pk| {
                                        parent_states.get(pk).copied().unwrap_or(false)
                                    });
                                    let row_editable = !read_only && dep_enabled;
                                    let (unit_factor, display_unit) =
                                        tech_unit_conversion(&entry.unit, &units_snapshot);
                                    let scaled = (unit_factor - 1.0).abs() > 1e-9
                                        && matches!(entry.type_name.as_str(), "double" | "int");
                                    let hover_txt = match (entry.min, entry.max) {
                                        (Some(lo), Some(hi)) if hi > lo => {
                                            let base = format!(
                                                "{}\nRange: {} .. {} {}",
                                                entry.key,
                                                format_trimmed(lo * unit_factor, '.'),
                                                format_trimmed(hi * unit_factor, '.'),
                                                display_unit
                                            );
                                            if let Some(pk) = parent_req.filter(|_| !dep_enabled) {
                                                format!("{base}\nRequires {pk}")
                                            } else {
                                                base
                                            }
                                        }
                                        _ => {
                                            if let Some(pk) = parent_req.filter(|_| !dep_enabled) {
                                                format!("{}\nRequires {pk}", entry.key)
                                            } else {
                                                entry.key.clone()
                                            }
                                        }
                                    };
                                    ui.horizontal(|ui| {
                                        let lbl_rt = if dep_enabled {
                                            RichText::new(&entry.label)
                                        } else {
                                            RichText::new(&entry.label).weak()
                                        };
                                        ui.label(lbl_rt).on_hover_text(&hover_txt);
                                        if entry.origin != ValueSourceTag::Recipe
                                            || entry.overridden_from.is_some()
                                        {
                                            show_source_tag_badge(ui, entry.origin);
                                        }
                                    });

                                    if !entry.options.is_empty() {
                                        let cur_key = entry.value.trim().to_string();
                                        let cur_label = entry
                                            .options
                                            .get(&cur_key)
                                            .cloned()
                                            .unwrap_or_else(|| cur_key.clone());
                                        let combo_id = egui::Id::unique(("tech_cb", &entry.key));
                                        let selected_disp = cur_label.to_string();
                                        let combo = egui::ComboBox::from_id_salt(combo_id)
                                            .selected_text(&selected_disp)
                                            .width(136.0);
                                        let inner = ui.add_enabled_ui(row_editable, |ui| {
                                            combo.show_ui(ui, |ui| {
                                                let mut chosen = None;
                                                for (opt_k, opt_v) in &entry.options {
                                                    let sel = *opt_k == cur_key;
                                                    if ui.selectable_label(sel, opt_v).clicked() {
                                                        chosen = Some(opt_k.clone());
                                                    }
                                                }
                                                chosen
                                            })
                                        });
                                        let a11y_label = format!("{} ({})", entry.label, cur_label);
                                        inner.inner.response.widget_info(move || {
                                            WidgetInfo::labeled(
                                                Role::ComboBox,
                                                row_editable,
                                                a11y_label.clone(),
                                            )
                                        });
                                        if let Some(Some(new_k)) = inner.inner.inner
                                            && new_k != entry.value
                                        {
                                            entry.value = new_k.clone();
                                            if let Ok(jv) = parse_param_str_to_json(entry, &new_k) {
                                                events.push(TechFormEvent::ValueChanged {
                                                    key: entry.key.clone(),
                                                    value: jv,
                                                });
                                            }
                                        }
                                    } else if entry.type_name == "bool" {
                                        let mut flag = matches!(
                                            entry.value.trim().to_ascii_lowercase().as_str(),
                                            "1" | "true" | "yes" | "on"
                                        );
                                        let cb = ui.add_enabled(
                                            row_editable,
                                            egui::Checkbox::without_text(&mut flag),
                                        );
                                        let lbl = entry.label.clone();
                                        cb.widget_info(move || {
                                            WidgetInfo::labeled(
                                                Role::CheckBox,
                                                row_editable,
                                                lbl.clone(),
                                            )
                                        });
                                        if cb.changed() {
                                            entry.value = if flag { "1" } else { "0" }.to_string();
                                            events.push(TechFormEvent::ValueChanged {
                                                key: entry.key.clone(),
                                                value: Value::Bool(flag),
                                            });
                                        }
                                    } else if scaled {
                                        let canonical_val = entry
                                            .value
                                            .trim()
                                            .replace(',', ".")
                                            .parse::<f64>()
                                            .unwrap_or(0.0);
                                        let disp_buf = self
                                            .display_drafts
                                            .entry(entry.key.clone())
                                            .or_insert_with(|| {
                                                format_trimmed(canonical_val * unit_factor, '.')
                                            });
                                        let edit = ui.add_enabled(
                                            row_editable,
                                            egui::TextEdit::singleline(disp_buf)
                                                .desired_width(96.0)
                                                .min_size(vec2(78.0, 20.0)),
                                        );
                                        self.next_input_ids.push(edit.id);
                                        let param_label = entry.label.clone();
                                        edit.widget_info(move || {
                                            WidgetInfo::labeled(
                                                Role::TextInput,
                                                row_editable,
                                                param_label.clone(),
                                            )
                                        });
                                        let committed = edit.lost_focus()
                                            || (edit.has_focus()
                                                && ui.input(|inp| {
                                                    inp.key_pressed(egui::Key::Enter)
                                                }));
                                        if committed {
                                            if let Ok(dv) =
                                                disp_buf.trim().replace(',', ".").parse::<f64>()
                                                && dv.is_finite()
                                            {
                                                let canon = dv / unit_factor;
                                                let canon_str = if entry.type_name == "int" {
                                                    (canon.round_ties_even() as i64).to_string()
                                                } else {
                                                    format_trimmed(canon, '.')
                                                };
                                                entry.value = canon_str.clone();
                                                if let Ok(jv) =
                                                    parse_param_str_to_json(entry, &canon_str)
                                                {
                                                    events.push(TechFormEvent::ValueChanged {
                                                        key: entry.key.clone(),
                                                        value: jv,
                                                    });
                                                }
                                            }
                                            self.display_drafts.shift_remove(&entry.key);
                                        } else if !edit.has_focus() {
                                            *disp_buf =
                                                format_trimmed(canonical_val * unit_factor, '.');
                                        }
                                    } else {
                                        let edit = ui.add_enabled(
                                            row_editable,
                                            egui::TextEdit::singleline(&mut entry.value)
                                                .desired_width(96.0)
                                                .min_size(vec2(78.0, 20.0)),
                                        );
                                        self.next_input_ids.push(edit.id);
                                        let param_label = entry.label.clone();
                                        edit.widget_info(move || {
                                            WidgetInfo::labeled(
                                                Role::TextInput,
                                                row_editable,
                                                param_label.clone(),
                                            )
                                        });
                                        if (edit.lost_focus()
                                            || (edit.has_focus()
                                                && ui.input(|inp| {
                                                    inp.key_pressed(egui::Key::Enter)
                                                })))
                                            && let Ok(jv) =
                                                parse_param_str_to_json(entry, &entry.value)
                                        {
                                            events.push(TechFormEvent::ValueChanged {
                                                key: entry.key.clone(),
                                                value: jv,
                                            });
                                        }
                                    }

                                    ui.label(RichText::new(display_unit).small().weak());

                                    if !read_only
                                        && (entry.origin != ValueSourceTag::Recipe
                                            || entry.overridden_from.is_some())
                                    {
                                        let rbtn = ui
                                            .small_button("Reset")
                                            .on_hover_text(format!("Reset {}", entry.key));
                                        if rbtn.clicked() {
                                            events.push(TechFormEvent::ResetKey {
                                                key: entry.key.clone(),
                                            });
                                        }
                                    } else {
                                        ui.label("");
                                    }

                                    ui.end_row();
                                }
                            });

                        // Interactive Speed-vs-Power / Speed-vs-Frequency curve editors
                        if group == "Corner / Speed Curve" {
                            if power_curve_on
                                && let Some(entry) =
                                    self.params.iter_mut().find(|p| p.key == "GP.PWMCurveNodes")
                                && let Some(serialized) = render_speed_curve_editor(
                                    ui,
                                    "pwm_speed_curve",
                                    "PWM Power vs Speed Curve (%)",
                                    "Power %",
                                    &mut entry.value,
                                    read_only,
                                )
                            {
                                events.push(TechFormEvent::ValueChanged {
                                    key: "GP.PWMCurveNodes".to_string(),
                                    value: Value::String(serialized),
                                });
                            }
                            if freq_curve_on
                                && let Some(entry) = self
                                    .params
                                    .iter_mut()
                                    .find(|p| p.key == "GP.FreqCurveNodes")
                                && let Some(serialized) = render_speed_curve_editor(
                                    ui,
                                    "freq_speed_curve",
                                    "PWM Frequency vs Speed Curve (%)",
                                    "Frequency %",
                                    &mut entry.value,
                                    read_only,
                                )
                            {
                                events.push(TechFormEvent::ValueChanged {
                                    key: "GP.FreqCurveNodes".to_string(),
                                    value: Value::String(serialized),
                                });
                            }
                        }
                    });
            }
        };
        if with_scroll {
            egui::ScrollArea::vertical()
                .id_salt(("tech_form_scroll", ui.scope_id()))
                .auto_shrink([false, false])
                .show(ui, |ui| render_groups(ui));
        } else {
            render_groups(ui);
        }

        std::mem::swap(&mut self.input_ids, &mut self.next_input_ids);
        self.next_input_ids.clear();
        events
    }
}
