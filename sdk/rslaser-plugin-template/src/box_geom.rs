//! Pure `no_std` + `alloc` parametric 6-panel finger-joint laser box geometry
//! and declarative JSON serialization helpers.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

#[inline]
fn abs_f64(x: f64) -> f64 {
    if x < 0.0 { -x } else { x }
}

/// Parametric dimensions and fabrication settings for a 6-panel finger-joint box.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoxParams {
    pub width_mm: f64,
    pub depth_mm: f64,
    pub height_mm: f64,
    pub thickness_mm: f64,
    pub finger_count: u32,
    pub kerf_mm: f64,
    pub material: String,
    pub order_reference: String,
    pub quantity: u32,
    pub submit_orders: bool,
    pub open_top: bool,
}

impl Default for BoxParams {
    fn default() -> Self {
        Self {
            width_mm: 120.0,
            depth_mm: 80.0,
            height_mm: 60.0,
            thickness_mm: 3.0,
            finger_count: 5,
            kerf_mm: 0.15,
            material: "Birch Plywood".to_string(),
            order_reference: "BOX-001".to_string(),
            quantity: 1,
            submit_orders: true,
            open_top: false,
        }
    }
}

impl BoxParams {
    /// Merge any fields present in a JSON object into `self`.
    /// Passing empty string or `null` is a no-op.
    pub fn merge_json(&mut self, json: &str) -> Result<(), String> {
        let trimmed = json.trim();
        if trimmed.is_empty() || trimmed == "null" {
            return Ok(());
        }
        let val: serde_json::Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("invalid-input: invalid params JSON: {e}"))?;
        let Some(obj) = val.as_object() else {
            return Err("invalid-input: params JSON must be an object".to_string());
        };
        if let Some(v) = obj.get("width_mm").and_then(|v| v.as_f64()) {
            self.width_mm = v;
        }
        if let Some(v) = obj.get("depth_mm").and_then(|v| v.as_f64()) {
            self.depth_mm = v;
        }
        if let Some(v) = obj.get("height_mm").and_then(|v| v.as_f64()) {
            self.height_mm = v;
        }
        if let Some(v) = obj.get("thickness_mm").and_then(|v| v.as_f64()) {
            self.thickness_mm = v;
        }
        if let Some(v) = obj.get("finger_count").and_then(|v| v.as_u64()) {
            self.finger_count = v.min(u32::MAX as u64) as u32;
        }
        if let Some(v) = obj.get("kerf_mm").and_then(|v| v.as_f64()) {
            self.kerf_mm = v;
        }
        if let Some(v) = obj.get("material").and_then(|v| v.as_str()) {
            let m = v.trim();
            if !m.is_empty() {
                self.material = m.to_string();
            }
        }
        if let Some(v) = obj.get("order_reference").and_then(|v| v.as_str()) {
            let r = v.trim();
            if !r.is_empty() {
                self.order_reference = r.to_string();
            }
        }
        if let Some(v) = obj.get("quantity").and_then(|v| v.as_u64()) {
            self.quantity = v.min(u32::MAX as u64) as u32;
        }
        if let Some(v) = obj.get("submit_orders").and_then(|v| v.as_bool()) {
            self.submit_orders = v;
        }
        if let Some(v) = obj.get("open_top").and_then(|v| v.as_bool()) {
            self.open_top = v;
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), String> {
        for (label, v) in [
            ("width_mm", self.width_mm),
            ("depth_mm", self.depth_mm),
            ("height_mm", self.height_mm),
        ] {
            if !v.is_finite() || !(10.0..=2000.0).contains(&v) {
                return Err(format!(
                    "invalid-input: {label} ({v}) must be within 10.0..=2000.0 mm"
                ));
            }
        }
        if !self.thickness_mm.is_finite() || !(0.5..=25.0).contains(&self.thickness_mm) {
            return Err(format!(
                "invalid-input: thickness_mm ({}) must be within 0.5..=25.0 mm",
                self.thickness_mm
            ));
        }
        if !self.kerf_mm.is_finite() || !(0.0..=1.0).contains(&self.kerf_mm) {
            return Err(format!(
                "invalid-input: kerf_mm ({}) must be within 0.0..=1.0 mm",
                self.kerf_mm
            ));
        }
        if self.finger_count < 3 || self.finger_count > 51 || (self.finger_count & 1) == 0 {
            return Err(format!(
                "invalid-input: finger_count ({}) must be an odd integer in 3..=51",
                self.finger_count
            ));
        }
        if self.quantity == 0 || self.quantity > 10_000 {
            return Err(format!(
                "invalid-input: quantity ({}) must be within 1..=10000",
                self.quantity
            ));
        }
        let min_dim = 4.0 * self.thickness_mm;
        let min_seg = self.thickness_mm + self.kerf_mm;
        let n = self.finger_count as f64;
        for (label, len) in [
            ("width_mm", self.width_mm),
            ("depth_mm", self.depth_mm),
            ("height_mm", self.height_mm),
        ] {
            if len <= min_dim {
                return Err(format!(
                    "invalid-input: {label} ({len}) must exceed 4 * thickness_mm ({min_dim})"
                ));
            }
            if (len / n) <= min_seg {
                return Err(format!(
                    "invalid-input: {label}/finger_count ({}) must exceed thickness_mm + kerf_mm ({min_seg})",
                    len / n
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PointDto {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LineSegDto {
    pub start: PointDto,
    pub end: PointDto,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SegmentDto {
    Line(LineSegDto),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContourDto {
    pub closed: bool,
    pub segments: Vec<SegmentDto>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PartDto {
    pub id: String,
    pub name: String,
    pub layer: u32,
    pub contours: Vec<ContourDto>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PanelSummary {
    pub id: String,
    pub label: String,
    pub width_mm: f64,
    pub height_mm: f64,
    pub fingers: u32,
    pub perimeter_mm: f64,
    pub area_mm2: f64,
    pub segment_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeneratedBox {
    pub parts: Vec<PartDto>,
    pub summaries: Vec<PanelSummary>,
    pub total_perimeter_mm: f64,
    pub total_area_mm2: f64,
}

#[derive(Debug, Clone, Copy)]
struct PanelSpec {
    id: &'static str,
    label: &'static str,
    sx: f64,
    sy: f64,
    bot_tab_ends: bool,
    right_tab_ends: bool,
    top_tab_ends: bool,
    left_tab_ends: bool,
    col: usize,
    row: usize,
}

fn push_pt(pts: &mut Vec<PointDto>, x: f64, y: f64) {
    if let Some(last) = pts.last()
        && abs_f64(last.x - x) < 1e-9
        && abs_f64(last.y - y) < 1e-9
    {
        return;
    }
    pts.push(PointDto { x, y });
}

/// Generate orthogonal CCW points for a single rectangular panel `[0, sx] x [0, sy]`
/// with complementary interlocking finger joints along all four edges.
fn build_panel_polygon(spec: &PanelSpec, t: f64, n: u32, kerf: f64) -> Vec<PointDto> {
    let sx = spec.sx;
    let sy = spec.sy;
    let k = 0.5 * kerf;
    let bot_off = if spec.bot_tab_ends { 0.0 } else { t };
    let right_off = if spec.right_tab_ends { 0.0 } else { t };
    let top_off = if spec.top_tab_ends { 0.0 } else { t };
    let left_off = if spec.left_tab_ends { 0.0 } else { t };

    let mut pts = Vec::with_capacity((n as usize) * 8 + 8);
    let nf = n as f64;
    let seg_x = sx / nf;
    let seg_y = sy / nf;

    // Bottom edge: u in [0, sx] -> (u, d)
    for i in 0..n {
        let is_tab = if spec.bot_tab_ends {
            (i & 1) == 0
        } else {
            (i & 1) == 1
        };
        let d = if is_tab { 0.0 } else { t };
        let u0 = if i == 0 {
            left_off
        } else {
            let base = (i as f64) * seg_x;
            if is_tab { base - k } else { base + k }
        };
        let u1 = if i + 1 == n {
            sx - right_off
        } else {
            let base = ((i + 1) as f64) * seg_x;
            if is_tab { base + k } else { base - k }
        };
        push_pt(&mut pts, u0, d);
        push_pt(&mut pts, u1, d);
    }

    // Right edge: u in [0, sy] -> (sx - d, u)
    for i in 0..n {
        let is_tab = if spec.right_tab_ends {
            (i & 1) == 0
        } else {
            (i & 1) == 1
        };
        let d = if is_tab { 0.0 } else { t };
        let u0 = if i == 0 {
            bot_off
        } else {
            let base = (i as f64) * seg_y;
            if is_tab { base - k } else { base + k }
        };
        let u1 = if i + 1 == n {
            sy - top_off
        } else {
            let base = ((i + 1) as f64) * seg_y;
            if is_tab { base + k } else { base - k }
        };
        push_pt(&mut pts, sx - d, u0);
        push_pt(&mut pts, sx - d, u1);
    }

    // Top edge: traversed right -> left, u in [0, sx] -> (sx - u, sy - d)
    for i in 0..n {
        let is_tab = if spec.top_tab_ends {
            (i & 1) == 0
        } else {
            (i & 1) == 1
        };
        let d = if is_tab { 0.0 } else { t };
        let u0 = if i == 0 {
            right_off
        } else {
            let base = (i as f64) * seg_x;
            if is_tab { base - k } else { base + k }
        };
        let u1 = if i + 1 == n {
            sx - left_off
        } else {
            let base = ((i + 1) as f64) * seg_x;
            if is_tab { base + k } else { base - k }
        };
        push_pt(&mut pts, sx - u0, sy - d);
        push_pt(&mut pts, sx - u1, sy - d);
    }

    // Left edge: traversed top -> bottom, u in [0, sy] -> (d, sy - u)
    for i in 0..n {
        let is_tab = if spec.left_tab_ends {
            (i & 1) == 0
        } else {
            (i & 1) == 1
        };
        let d = if is_tab { 0.0 } else { t };
        let u0 = if i == 0 {
            top_off
        } else {
            let base = (i as f64) * seg_y;
            if is_tab { base - k } else { base + k }
        };
        let u1 = if i + 1 == n {
            sy - bot_off
        } else {
            let base = ((i + 1) as f64) * seg_y;
            if is_tab { base + k } else { base - k }
        };
        push_pt(&mut pts, d, sy - u0);
        push_pt(&mut pts, d, sy - u1);
    }

    if pts.len() >= 2 {
        let first = pts[0];
        let last = pts[pts.len() - 1];
        if abs_f64(first.x - last.x) < 1e-9 && abs_f64(first.y - last.y) < 1e-9 {
            pts.pop();
        }
    }
    pts
}

fn polygon_metrics(pts: &[PointDto]) -> (f64, f64) {
    let len = pts.len();
    if len < 3 {
        return (0.0, 0.0);
    }
    let mut perimeter = 0.0;
    let mut twice_area = 0.0;
    for i in 0..len {
        let a = pts[i];
        let b = pts[(i + 1) % len];
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        // Orthogonal segments: Manhattan length avoids libm `sqrt` in no_std.
        perimeter += abs_f64(dx) + abs_f64(dy);
        twice_area += a.x * b.y - b.x * a.y;
    }
    (perimeter, 0.5 * abs_f64(twice_area))
}

/// Generate all 6 finger-joint box panels arranged on a non-overlapping 3x2 sheet grid.
pub fn generate_box_parts(params: &BoxParams) -> Result<GeneratedBox, String> {
    params.validate()?;
    let w = params.width_mm;
    let d = params.depth_mm;
    let h = params.height_mm;
    let t = params.thickness_mm;
    let n = params.finger_count;
    let kerf = params.kerf_mm;
    let gap = 10.0;

    // 3x2 sheet layout:
    //   Row 0: Bottom (W x D), Front (W x H), Left  (D x H)
    //   Row 1: Top    (W x D), Back  (W x H), Right (D x H)
    let specs = [
        PanelSpec {
            id: "box_bottom",
            label: "Bottom",
            sx: w,
            sy: d,
            bot_tab_ends: true,
            right_tab_ends: true,
            top_tab_ends: true,
            left_tab_ends: true,
            col: 0,
            row: 0,
        },
        PanelSpec {
            id: "box_top",
            label: "Top",
            sx: w,
            sy: d,
            bot_tab_ends: true,
            right_tab_ends: true,
            top_tab_ends: true,
            left_tab_ends: true,
            col: 0,
            row: 1,
        },
        PanelSpec {
            id: "box_front",
            label: "Front",
            sx: w,
            sy: h,
            bot_tab_ends: false,
            right_tab_ends: false,
            top_tab_ends: false,
            left_tab_ends: false,
            col: 1,
            row: 0,
        },
        PanelSpec {
            id: "box_back",
            label: "Back",
            sx: w,
            sy: h,
            bot_tab_ends: false,
            right_tab_ends: false,
            top_tab_ends: false,
            left_tab_ends: false,
            col: 1,
            row: 1,
        },
        PanelSpec {
            id: "box_left",
            label: "Left",
            sx: d,
            sy: h,
            bot_tab_ends: false,
            right_tab_ends: true,
            top_tab_ends: false,
            left_tab_ends: true,
            col: 2,
            row: 0,
        },
        PanelSpec {
            id: "box_right",
            label: "Right",
            sx: d,
            sy: h,
            bot_tab_ends: false,
            right_tab_ends: true,
            top_tab_ends: false,
            left_tab_ends: true,
            col: 2,
            row: 1,
        },
    ];

    let col_x = [0.0, w + gap, 2.0 * w + 2.0 * gap];
    let row_y = [0.0, if d > h { d + gap } else { h + gap }];

    let mut parts = Vec::with_capacity(6);
    let mut summaries = Vec::with_capacity(6);
    let mut total_perimeter = 0.0;
    let mut total_area = 0.0;

    for spec in &specs {
        let local_pts = build_panel_polygon(spec, t, n, kerf);
        let (perimeter_mm, area_mm2) = polygon_metrics(&local_pts);
        let ox = col_x[spec.col];
        let oy = row_y[spec.row];
        let count = local_pts.len();
        let mut segments = Vec::with_capacity(count);
        for i in 0..count {
            let a = local_pts[i];
            let b = local_pts[(i + 1) % count];
            segments.push(SegmentDto::Line(LineSegDto {
                start: PointDto {
                    x: a.x + ox,
                    y: a.y + oy,
                },
                end: PointDto {
                    x: b.x + ox,
                    y: b.y + oy,
                },
            }));
        }
        parts.push(PartDto {
            id: spec.id.to_string(),
            name: format!("{} ({:.1}x{:.1}mm)", spec.label, spec.sx, spec.sy),
            layer: 0,
            contours: vec![ContourDto {
                closed: true,
                segments,
            }],
        });
        summaries.push(PanelSummary {
            id: spec.id.to_string(),
            label: spec.label.to_string(),
            width_mm: spec.sx,
            height_mm: spec.sy,
            fingers: n,
            perimeter_mm,
            area_mm2,
            segment_count: count,
        });
        total_perimeter += perimeter_mm;
        total_area += area_mm2;
    }

    Ok(GeneratedBox {
        parts,
        summaries,
        total_perimeter_mm: total_perimeter,
        total_area_mm2: total_area,
    })
}

/// Serializable mirror of `rslaser:plugin/types@3.0.0#ui-panel-spec` returned as JSON
/// by guest export `render-workspace`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PanelSpecJson {
    pub title: String,
    pub elements: Vec<serde_json::Value>,
}

pub fn build_panel_json_spec(
    params: &BoxParams,
    generated: &GeneratedBox,
    machine_state: &str,
    job_active: bool,
) -> PanelSpecJson {
    let rows: Vec<serde_json::Value> = generated
        .summaries
        .iter()
        .map(|s| {
            serde_json::json!({
                "id": s.id,
                "cells": [
                    s.label,
                    format!("{:.1}", s.width_mm),
                    format!("{:.1}", s.height_mm),
                    format!("{}", s.fingers),
                    format!("{:.1}", s.perimeter_mm),
                    format!("{:.2}", s.area_mm2 / 100.0),
                ],
                "selected": false,
            })
        })
        .collect();

    let banner = if job_active {
        serde_json::json!({
            "progress": {
                "message": "Document edits locked while a laser job is active",
                "fraction": serde_json::Value::Null,
                "cancellable": false,
            }
        })
    } else {
        serde_json::json!({
            "progress": {
                "message": format!(
                    "Ready ({} panels, total area {:.2} cm^2, machine={machine_state})",
                    generated.summaries.len(),
                    generated.total_area_mm2 / 100.0
                ),
                "fraction": 1.0,
                "cancellable": false,
            }
        })
    };

    let elements = vec![
        serde_json::json!({ "heading": "Parametric Finger-Joint Box Maker" }),
        serde_json::json!({
            "paragraph": format!(
                "Outer size {:.1} x {:.1} x {:.1} mm | Material {} ({:.1} mm) | Kerf {:.2} mm | Fingers {}",
                params.width_mm,
                params.depth_mm,
                params.height_mm,
                params.material,
                params.thickness_mm,
                params.kerf_mm,
                params.finger_count
            )
        }),
        banner,
        serde_json::json!({
            "form_field": {
                "id": "width_mm", "label": "Width (mm)",
                "kind": { "number": params.width_mm },
                "value": format!("{:.1}", params.width_mm), "enabled": true
            }
        }),
        serde_json::json!({
            "form_field": {
                "id": "depth_mm", "label": "Depth (mm)",
                "kind": { "number": params.depth_mm },
                "value": format!("{:.1}", params.depth_mm), "enabled": true
            }
        }),
        serde_json::json!({
            "form_field": {
                "id": "height_mm", "label": "Height (mm)",
                "kind": { "number": params.height_mm },
                "value": format!("{:.1}", params.height_mm), "enabled": true
            }
        }),
        serde_json::json!({
            "form_field": {
                "id": "thickness_mm", "label": "Sheet Thickness (mm)",
                "kind": { "number": params.thickness_mm },
                "value": format!("{:.2}", params.thickness_mm), "enabled": true
            }
        }),
        serde_json::json!({
            "form_field": {
                "id": "finger_count", "label": "Fingers per Edge (odd)",
                "kind": { "number": params.finger_count as f64 },
                "value": format!("{}", params.finger_count), "enabled": true
            }
        }),
        serde_json::json!({
            "form_field": {
                "id": "kerf_mm", "label": "Kerf Compensation (mm)",
                "kind": { "number": params.kerf_mm },
                "value": format!("{:.2}", params.kerf_mm), "enabled": true
            }
        }),
        serde_json::json!({
            "form_field": {
                "id": "material", "label": "Material",
                "kind": { "choice": ["Birch Plywood", "Acrylic", "MDF", "Stainless 304"] },
                "value": params.material, "enabled": true
            }
        }),
        serde_json::json!({
            "form_field": {
                "id": "order_reference", "label": "Order Reference",
                "kind": { "text": params.order_reference },
                "value": params.order_reference, "enabled": true
            }
        }),
        serde_json::json!({
            "form_field": {
                "id": "quantity", "label": "Box Quantity",
                "kind": { "number": params.quantity as f64 },
                "value": format!("{}", params.quantity), "enabled": true
            }
        }),
        serde_json::json!({
            "form_field": {
                "id": "open_top", "label": "Open Top",
                "kind": { "toggle": params.open_top },
                "value": if params.open_top { "true" } else { "false" }, "enabled": true
            }
        }),
        serde_json::json!("separator"),
        serde_json::json!({
            "table": {
                "id": "parts_preview",
                "columns": [
                    { "id": "panel", "label": "Panel", "priority": "primary", "width_px": 96 },
                    { "id": "width", "label": "W (mm)", "priority": "primary", "width_px": 72 },
                    { "id": "height", "label": "H (mm)", "priority": "primary", "width_px": 72 },
                    { "id": "fingers", "label": "Fingers", "priority": "secondary", "width_px": 64 },
                    { "id": "perim", "label": "Perim (mm)", "priority": "compact", "width_px": 88 },
                    { "id": "area", "label": "Area (cm^2)", "priority": "compact", "width_px": 88 }
                ],
                "rows": rows,
                "total_rows": generated.summaries.len(),
                "empty_text": "No panels computed"
            }
        }),
        serde_json::json!({
            "action_button": {
                "id": "generate",
                "label": "Generate 6 Panels",
                "enabled": !job_active,
                "primary": true
            }
        }),
        serde_json::json!({
            "action_button": {
                "id": "submit_orders",
                "label": "Submit Order Rows",
                "enabled": true,
                "primary": false
            }
        }),
        serde_json::json!({
            "action_button": {
                "id": "reset",
                "label": "Reset Defaults",
                "enabled": true,
                "primary": false
            }
        }),
    ];

    PanelSpecJson {
        title: "Box Maker".to_string(),
        elements,
    }
}
