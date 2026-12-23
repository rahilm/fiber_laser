//! Unified declarative UI schema (`RichUiPanelSpec`) and geometry DTOs shared by
//! both Wasm and `native-ipc` external add-ons (`plugins/PROTOCOL.md` §3).

use rslaser_model::{Arc as ModelArc, Contour, Craft, Line, Part, Point, Segment};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

fn default_true() -> bool {
    true
}

fn default_primary_priority() -> UiColumnPriorityJson {
    UiColumnPriorityJson::Primary
}

fn default_layer_u32() -> u32 {
    1
}

/// 2D point DTO matching `rslaser:plugin/types.point`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PointJsonDto {
    pub x: f64,
    pub y: f64,
}

impl From<PointJsonDto> for Point {
    fn from(p: PointJsonDto) -> Self {
        Point::new(p.x, p.y)
    }
}

/// Line segment DTO matching `rslaser:plugin/types.line-seg`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LineSegJsonDto {
    pub start: PointJsonDto,
    pub end: PointJsonDto,
}

/// Arc segment DTO matching `rslaser:plugin/types.arc-seg`.
/// Note: WIT `cw: true` maps to `rslaser_model::Arc.ccw = false`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ArcSegJsonDto {
    pub start: PointJsonDto,
    pub end: PointJsonDto,
    pub center: PointJsonDto,
    #[serde(default)]
    pub cw: bool,
}

/// Tagged segment DTO matching `rslaser:plugin/types.segment-dto`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentJsonDto {
    Line(LineSegJsonDto),
    Arc(ArcSegJsonDto),
}

impl SegmentJsonDto {
    pub fn to_model(self) -> Segment {
        match self {
            SegmentJsonDto::Line(l) => Segment::Line(Line::new(l.start.into(), l.end.into())),
            SegmentJsonDto::Arc(a) => Segment::Arc(ModelArc::new(
                a.start.into(),
                a.end.into(),
                a.center.into(),
                !a.cw,
            )),
        }
    }
}

/// Contour DTO matching `rslaser:plugin/types.contour-dto`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContourJsonDto {
    #[serde(default = "default_true")]
    pub closed: bool,
    #[serde(default)]
    pub segments: Vec<SegmentJsonDto>,
}

impl ContourJsonDto {
    pub fn to_model(&self) -> Contour {
        let segs = self
            .segments
            .iter()
            .copied()
            .map(SegmentJsonDto::to_model)
            .collect();
        Contour::new(segs, self.closed)
    }
}

/// Part DTO matching `rslaser:plugin/types.part-dto`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PartJsonDto {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_layer_u32")]
    pub layer: u32,
    #[serde(default)]
    pub contours: Vec<ContourJsonDto>,
}

impl PartJsonDto {
    pub fn to_model(&self) -> Part {
        let contours = self.contours.iter().map(ContourJsonDto::to_model).collect();
        let craft = Craft {
            layer: i32::try_from(self.layer).unwrap_or(1),
            ..Craft::default()
        };
        let label = if !self.name.is_empty() {
            self.name.clone()
        } else {
            self.id.clone()
        };
        let mut part = Part::new(label, contours, craft);
        if !self.id.is_empty() {
            part.extra.insert(
                "plugin_part_id".to_string(),
                serde_json::Value::String(self.id.clone()),
            );
        }
        part
    }
}

/// Responsive column priority matching `rslaser:plugin/types.ui-column-priority`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum UiColumnPriorityJson {
    #[default]
    Primary,
    Secondary,
    Compact,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiTableColumnSpec {
    pub id: String,
    pub label: String,
    #[serde(default = "default_primary_priority")]
    pub priority: UiColumnPriorityJson,
    #[serde(default)]
    pub width_px: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiTableRowSpec {
    pub id: String,
    #[serde(default)]
    pub cells: Vec<String>,
    #[serde(default)]
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiTableSpec {
    pub id: String,
    #[serde(default)]
    pub columns: Vec<UiTableColumnSpec>,
    #[serde(default)]
    pub rows: Vec<UiTableRowSpec>,
    #[serde(default)]
    pub total_rows: u32,
    #[serde(default)]
    pub empty_text: Option<String>,
    #[serde(default)]
    pub row_selectable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiFieldKindJson {
    Text(String),
    Multiline(String),
    Number(f64),
    Toggle(bool),
    Choice(Vec<String>),
    Secret(String),
}

fn deserialize_string_or_scalar<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    match val {
        serde_json::Value::String(s) => Ok(s),
        serde_json::Value::Bool(b) => Ok(if b { "true" } else { "false" }.to_string()),
        serde_json::Value::Number(n) => Ok(n.to_string()),
        serde_json::Value::Null => Ok(String::new()),
        other => Err(D::Error::custom(format!(
            "expected string, bool, number, or null for form field value, got {other}"
        ))),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiFormFieldSpec {
    pub id: String,
    pub label: String,
    pub kind: UiFieldKindJson,
    #[serde(default, deserialize_with = "deserialize_string_or_scalar")]
    pub value: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiActionButtonSpec {
    pub id: String,
    pub label: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub danger: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiProgressSpec {
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub fraction: Option<f32>,
    #[serde(default)]
    pub cancellable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiBadgeSpec {
    #[serde(default)]
    pub tone: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiVectorPreviewSpec {
    pub id: String,
    #[serde(default)]
    pub contours: Vec<ContourJsonDto>,
    #[serde(default)]
    pub width_mm: f64,
    #[serde(default)]
    pub height_mm: f64,
    #[serde(default)]
    pub hole_count: u32,
    #[serde(default)]
    pub badge: Option<String>,
    #[serde(default)]
    pub caption: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiXyPadGaugeSpec {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    #[serde(default)]
    pub inner_deadzone: f64,
    #[serde(default)]
    pub outer_saturation: f64,
    #[serde(default)]
    pub curved_output: f64,
    #[serde(default)]
    pub dpad: [i32; 2],
    #[serde(default)]
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiImagePngSpec {
    pub id: String,
    #[serde(default)]
    pub data_b64: String,
    #[serde(default)]
    pub caption: Option<String>,
}

/// Declarative UI element matching `plugins/PROTOCOL.md` §3 and backward-compatible
/// with `rslaser-box-maker` v3 panel JSON.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UiElementJson {
    Heading(String),
    Paragraph(String),
    Separator,
    Progress(UiProgressSpec),
    Badge(UiBadgeSpec),
    FormField(UiFormFieldSpec),
    ActionButton(UiActionButtonSpec),
    ButtonRow(Vec<UiActionButtonSpec>),
    Table(UiTableSpec),
    VectorPreview(UiVectorPreviewSpec),
    XyPadGauge(UiXyPadGaugeSpec),
    ImagePngBase64(UiImagePngSpec),
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum UiElementWire {
    Heading(String),
    Paragraph(String),
    Separator,
    Progress(UiProgressSpec),
    Badge(UiBadgeSpec),
    FormField(UiFormFieldSpec),
    ActionButton(UiActionButtonSpec),
    ButtonRow(Vec<UiActionButtonSpec>),
    Table(UiTableSpec),
    VectorPreview(UiVectorPreviewSpec),
    XyPadGauge(UiXyPadGaugeSpec),
    ImagePngBase64(UiImagePngSpec),
}

impl From<UiElementWire> for UiElementJson {
    fn from(wire: UiElementWire) -> Self {
        match wire {
            UiElementWire::Heading(s) => Self::Heading(s),
            UiElementWire::Paragraph(s) => Self::Paragraph(s),
            UiElementWire::Separator => Self::Separator,
            UiElementWire::Progress(v) => Self::Progress(v),
            UiElementWire::Badge(v) => Self::Badge(v),
            UiElementWire::FormField(v) => Self::FormField(v),
            UiElementWire::ActionButton(v) => Self::ActionButton(v),
            UiElementWire::ButtonRow(v) => Self::ButtonRow(v),
            UiElementWire::Table(v) => Self::Table(v),
            UiElementWire::VectorPreview(v) => Self::VectorPreview(v),
            UiElementWire::XyPadGauge(v) => Self::XyPadGauge(v),
            UiElementWire::ImagePngBase64(v) => Self::ImagePngBase64(v),
        }
    }
}

impl<'de> Deserialize<'de> for UiElementJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        if let serde_json::Value::Object(ref map) = value
            && map.len() == 1
            && map.get("separator").is_some_and(serde_json::Value::is_null)
        {
            return Ok(UiElementJson::Separator);
        }
        let wire: UiElementWire = serde_json::from_value(value).map_err(D::Error::custom)?;
        Ok(wire.into())
    }
}

/// Top-level panel payload returned by `render-workspace` / `on-ui-event` or pushed via
/// `native-ipc` `panel_push`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RichUiPanelSpec {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub status_pill: Option<String>,
    #[serde(default)]
    pub close_modal: bool,
    #[serde(default)]
    pub left_elements: Vec<UiElementJson>,
    #[serde(default)]
    pub elements: Vec<UiElementJson>,
}

impl RichUiPanelSpec {
    /// Parse a JSON string only if it actually looks like a panel object
    /// (contains `"elements"` or `"left_elements"`), preventing action-result JSON
    /// such as `{"action":"refresh"}` from overwriting a rendered panel.
    pub fn try_parse_panel_json(text: &str) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_str(text).ok()?;
        let obj = value.as_object()?;
        if !obj.contains_key("elements") && !obj.contains_key("left_elements") {
            return None;
        }
        serde_json::from_value(value).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_legacy_box_maker_and_rich_protocol_elements() {
        let legacy = r#"{
            "title": "Box Maker",
            "elements": [
                {"heading": "Dimensions"},
                {"paragraph": "Finger-joint box"},
                "separator",
                {"separator": null},
                {"form_field": {"id": "width_mm", "label": "Width", "kind": {"number": 100.0}, "value": "180.0", "enabled": true}},
                {"action_button": {"id": "generate", "label": "Generate", "enabled": true, "primary": true}},
                {"progress": {"message": "Ready", "fraction": 0.5, "cancellable": false}},
                {"table": {"id": "parts_preview", "columns": [{"id": "name", "label": "Name", "priority": "primary", "width_px": null}], "rows": [{"id": "p1", "cells": ["Front"], "selected": false}], "total_rows": 1, "empty_text": "None"}}
            ]
        }"#;
        let spec: RichUiPanelSpec = serde_json::from_str(legacy).unwrap();
        assert_eq!(spec.title, "Box Maker");
        assert!(spec.left_elements.is_empty());
        assert!(!spec.close_modal);
        assert_eq!(spec.elements.len(), 8);
        assert_eq!(spec.elements[2], UiElementJson::Separator);
        assert_eq!(spec.elements[3], UiElementJson::Separator);

        let rich = r#"{
            "title": "Import CAD",
            "subtitle": "Signed in",
            "status_pill": "MPG: X · STEP 1.00 mm",
            "close_modal": true,
            "left_elements": [
                {"badge": {"tone": "safe", "label": "CLEAN", "detail": "0 extra"}},
                {"button_row": [{"id": "x", "label": "X", "primary": true}, {"id": "y", "label": "Y", "danger": true}]},
                {"image_png_base64": {"id": "thumb", "data_b64": "AAAA", "caption": "3D"}}
            ],
            "elements": [
                {"vector_preview": {"id": "vp", "contours": [{"closed": true, "segments": [{"line": {"start": {"x": 0.0, "y": 0.0}, "end": {"x": 10.0, "y": 0.0}}}, {"arc": {"start": {"x": 10.0, "y": 0.0}, "end": {"x": 0.0, "y": 0.0}, "center": {"x": 5.0, "y": 0.0}, "cw": true}}]}], "width_mm": 10.0, "height_mm": 5.0, "hole_count": 0, "badge": "OK", "caption": "10x5"}},
                {"xy_pad_gauge": {"id": "stick", "label": "Left Stick", "x": 0.25, "y": -0.5, "inner_deadzone": 0.18, "outer_saturation": 0.95, "curved_output": 0.3, "dpad": [1, 0], "status": "ACTIVE"}}
            ]
        }"#;
        let rich_spec: RichUiPanelSpec = serde_json::from_str(rich).unwrap();
        assert_eq!(
            rich_spec.status_pill.as_deref(),
            Some("MPG: X · STEP 1.00 mm")
        );
        assert!(rich_spec.close_modal);
        assert_eq!(rich_spec.left_elements.len(), 3);
        if let UiElementJson::VectorPreview(vp) = &rich_spec.elements[0] {
            let contour = vp.contours[0].to_model();
            assert!(contour.closed);
            match contour.segments[1] {
                Segment::Arc(a) => assert!(!a.ccw, "WIT cw=true must map to model ccw=false"),
                _ => panic!("expected arc segment"),
            }
        } else {
            panic!("expected vector_preview");
        }
        assert!(RichUiPanelSpec::try_parse_panel_json(r#"{"action":"refresh"}"#).is_none());
        assert!(RichUiPanelSpec::try_parse_panel_json(rich).is_some());
    }
}
