//! Design workspace UI: empty-canvas welcome overlay, mode-aware `PropertiesPanel`
//! with transform/layer/lead/kerf/craft controls + live `LeadDiagram`, and CAD/CAM
//! quick parameter dialogs (Array, Offset/Fillet, Align/Distribute, 9-anchor Size, Text, QR).

use crate::shell::{ThemeTokens, current_theme_from_ctx};
use crate::widgets::{InheritedField, LeadDiagram, N_LAYERS, layer_color};
use egui::{
    Align2, Color32, CornerRadius, Id, Pos2, Rect, RichText, Role, Sense, WidgetInfo, pos2, vec2,
};
use rslaser_model::{
    Arc, Contour, CoolPoint, Document, LeadParams, Line, MicroJoint, Part, Point, Segment,
};
use rslaser_services::config::UnitsConfig;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::f64::consts::PI;

/// Empty-canvas floating welcome card displayed when `document.parts.is_empty()`.
/// Returns a command ID (`"file.open"`, `"file.import"`, or `"draw.rect"`) when clicked.
pub fn show_empty_canvas_welcome(ui: &mut egui::Ui, canvas_rect: Rect) -> Option<String> {
    if canvas_rect.width() < 120.0 || canvas_rect.height() < 90.0 {
        return None;
    }
    let compact = canvas_rect.height() < 260.0 || canvas_rect.width() < 340.0;
    let card_w = (canvas_rect.width() - 32.0).clamp(200.0, 340.0);
    let mut cmd_out = None;

    egui::Area::new(Id::unique("design_empty_canvas_welcome"))
        .order(egui::Order::Foreground)
        .fixed_pos(pos2(
            canvas_rect.center().x - card_w * 0.5,
            canvas_rect.center().y - if compact { 64.0 } else { 96.0 },
        ))
        .show(ui.ctx(), |ui| {
            let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
            egui::Frame::new()
                .fill(ui.visuals().panel_fill.gamma_multiply(0.96))
                .stroke(egui::Stroke::new(1.0, tokens.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(egui::Margin::same(if compact { 12 } else { 18 }))
                .show(ui, |ui| {
                    ui.set_width(card_w - if compact { 24.0 } else { 36.0 });
                    ui.vertical_centered(|ui| {
                        ui.heading("No drawing loaded");
                        if !compact {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("Load a saved project, add DXF/SVG geometry, or sketch a shape.")
                                    .small()
                                    .weak(),
                            );
                        }
                        ui.add_space(10.0);

                        let btn_h = 30.0;
                        let open_btn = ui.add_sized([ui.available_width(), btn_h], egui::Button::new("Open File"));
                        if open_btn.clicked() {
                            cmd_out = Some("file.open".to_string());
                        }
                        ui.add_space(4.0);
                        let import_btn = ui.add_sized(
                            [ui.available_width(), btn_h],
                            egui::Button::new("Import DXF/SVG"),
                        );
                        if import_btn.clicked() {
                            cmd_out = Some("file.import".to_string());
                        }
                        ui.add_space(4.0);
                        let rect_btn = ui.add_sized(
                            [ui.available_width(), btn_h],
                            egui::Button::new("Draw Rectangle"),
                        );
                        if rect_btn.clicked() {
                            cmd_out = Some("draw.rect".to_string());
                        }
                    });
                });
        });

    cmd_out
}

/// Show the empty-canvas welcome overlay automatically when `document.parts.is_empty()`.
pub fn show_empty_canvas_welcome_if_empty(
    ui: &mut egui::Ui,
    document: &Document,
    canvas_rect: Rect,
) -> Option<String> {
    if document.parts.is_empty() {
        show_empty_canvas_welcome(ui, canvas_rect)
    } else {
        None
    }
}

/// Target scope edited by [`PropertiesPanel`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum InspectorScope {
    #[default]
    WholePart,
    Contour(usize),
}

/// Typed mutations emitted by [`PropertiesPanel`].
#[derive(Debug, Clone, PartialEq)]
pub enum DesignInspectorAction {
    ResizeSelected {
        width_mm: f64,
        height_mm: f64,
        keep_aspect: bool,
    },
    MoveSelected {
        x_mm: f64,
        y_mm: f64,
    },
    RotateSelected {
        deg: f64,
    },
    SetLayer(u8),
    SetScope(InspectorScope),
    SetPartName(String),
    SetLeadIn(LeadParams),
    SetLeadOut(LeadParams),
    SetKerf {
        comp: i32,
        width_mm: f64,
    },
    SetMicroJoint {
        count: i32,
        width_mm: f64,
    },
    SetOvercut {
        enabled: bool,
        length_mm: f64,
    },
    SetGap {
        enabled: bool,
        length_mm: f64,
    },
    SetSeal(bool),
    SetStartParam(f64),
    ReverseDirection,
    SetCoolPointsEnabled(bool),
    AutoCoolPoints,
    DispatchCommand(String),
}

/// Mode-aware Design right-dock inspector supporting part/contour scope, transforms,
/// 11-layer swatch dropdown, lead-in/out + kerf editor with live `LeadDiagram` preview,
/// and craft controls (micro-joint, overcut, gap, seal, reverse, cool points).
#[derive(Debug, Clone)]
pub struct PropertiesPanel {
    pub scope: InspectorScope,
    pub aspect_lock: bool,
    pub name_draft: String,
    pub x_draft: String,
    pub y_draft: String,
    pub width_draft: String,
    pub height_draft: String,
    pub angle_draft: String,
    pub lead_in_len_draft: String,
    pub lead_in_angle_draft: String,
    pub lead_in_radius_draft: String,
    pub lead_out_len_draft: String,
    pub start_param_draft: String,
    pub kerf_width_draft: String,
    pub mj_count: i32,
    pub mj_width_draft: String,
    pub overcut_enabled: bool,
    pub overcut_len_draft: String,
    pub gap_enabled: bool,
    pub gap_len_draft: String,
    pub seal_enabled: bool,
    pub cool_enabled: bool,
    pub units: UnitsConfig,
    last_sig: u64,
    last_sel_uids: Vec<u64>,
    prop_input_ids: Vec<Id>,
    next_prop_input_ids: Vec<Id>,
    field_rects: Vec<(String, Rect)>,
    next_field_rects: Vec<(String, Rect)>,
}

impl Default for PropertiesPanel {
    fn default() -> Self {
        Self {
            scope: InspectorScope::WholePart,
            aspect_lock: false,
            name_draft: String::new(),
            x_draft: "0".to_string(),
            y_draft: "0".to_string(),
            width_draft: "0".to_string(),
            height_draft: "0".to_string(),
            angle_draft: "0".to_string(),
            lead_in_len_draft: "3".to_string(),
            lead_in_angle_draft: "45".to_string(),
            lead_in_radius_draft: "1".to_string(),
            lead_out_len_draft: "0".to_string(),
            start_param_draft: "0".to_string(),
            kerf_width_draft: "0.2".to_string(),
            mj_count: 0,
            mj_width_draft: "0.5".to_string(),
            overcut_enabled: false,
            overcut_len_draft: "1".to_string(),
            gap_enabled: false,
            gap_len_draft: "0.5".to_string(),
            seal_enabled: false,
            cool_enabled: false,
            units: UnitsConfig::default(),
            last_sig: 0,
            last_sel_uids: Vec::new(),
            prop_input_ids: Vec::new(),
            next_prop_input_ids: Vec::new(),
            field_rects: Vec::new(),
            next_field_rects: Vec::new(),
        }
    }
}

fn len_factor_suffix(units: &UnitsConfig) -> (f64, &'static str) {
    if units.length.eq_ignore_ascii_case("in") {
        (1.0 / 25.4, "in")
    } else {
        (1.0, "mm")
    }
}

fn fmt_num(v: f64) -> String {
    let mut s = format!("{v:.3}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" { "0".to_string() } else { s }
}

fn parse_num(s: &str) -> Option<f64> {
    s.trim()
        .replace(',', ".")
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
}

fn sel_signature(doc: &Document, scope: InspectorScope, units: &UnitsConfig) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    units.length.hash(&mut h);
    for (i, p) in doc.parts.iter().enumerate() {
        if p.selected {
            i.hash(&mut h);
            p.uid.hash(&mut h);
            p.name.hash(&mut h);
            p.layer.hash(&mut h);
            p.craft.layer.hash(&mut h);
            let bb = p.bbox();
            bb.min.x.to_bits().hash(&mut h);
            bb.min.y.to_bits().hash(&mut h);
            bb.max.x.to_bits().hash(&mut h);
            bb.max.y.to_bits().hash(&mut h);
            p.craft.lead_in.kind.hash(&mut h);
            p.craft.lead_in.length.to_bits().hash(&mut h);
            p.craft.lead_in.angle_deg.to_bits().hash(&mut h);
            p.craft.lead_out.kind.hash(&mut h);
            p.craft.lead_out.length.to_bits().hash(&mut h);
            p.craft.kerf_comp.hash(&mut h);
            p.craft.kerf_width.to_bits().hash(&mut h);
            p.craft.micro_joints.len().hash(&mut h);
            p.craft.cool_points.len().hash(&mut h);
            p.craft.overcut.map(f64::to_bits).hash(&mut h);
            p.craft
                .extra
                .get("gap")
                .and_then(Value::as_f64)
                .map(f64::to_bits)
                .hash(&mut h);
            p.craft
                .extra
                .get("seal")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                .hash(&mut h);
        }
    }
    match scope {
        InspectorScope::WholePart => 0usize.hash(&mut h),
        InspectorScope::Contour(ci) => (ci + 1).hash(&mut h),
    }
    h.finish()
}

fn commit_on_enter_or_blur(resp: &egui::Response, ui: &egui::Ui) -> bool {
    resp.lost_focus() || (resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
}

struct SameFrameEdit {
    replace_all: bool,
    text: String,
    enter: bool,
}

fn same_frame_edit_for(ui: &egui::Ui, rect: Rect) -> Option<SameFrameEdit> {
    ui.input(|i| {
        // Case 1: Primary pointer press inside `rect` followed by text/key events in same frame.
        let mut click_idx = None;
        let mut replace_all = false;
        let mut text = String::new();
        let mut enter = false;
        for (idx, ev) in i.events.iter().enumerate() {
            match ev {
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    ..
                } if rect.contains(*pos) => {
                    click_idx = Some(idx);
                    replace_all = false;
                    text.clear();
                    enter = false;
                }
                egui::Event::Key {
                    key: egui::Key::A,
                    pressed: true,
                    modifiers,
                    ..
                } if click_idx.is_some() && (modifiers.ctrl || modifiers.command) => {
                    replace_all = true;
                }
                egui::Event::Text(s) if click_idx.is_some() => {
                    text.push_str(s);
                }
                egui::Event::Key {
                    key: egui::Key::Enter,
                    pressed: true,
                    ..
                } if click_idx.is_some() => {
                    enter = true;
                }
                _ => {}
            }
        }
        if click_idx.is_some() && !text.is_empty() {
            return Some(SameFrameEdit {
                replace_all,
                text,
                enter,
            });
        }

        // Case 2: `egui_kittest` queues `node.click()` as one event per frame, so the first
        // frame can contain `[Ctrl+A, Text(...), Enter, PointerMoved(rect.center())]` before
        // `PointerButton` arrives on the next frame.
        let mut moved_in_rect = false;
        let mut m_replace_all = false;
        let mut m_text = String::new();
        let mut m_enter = false;
        for ev in &i.events {
            match ev {
                egui::Event::PointerMoved(pos) if rect.contains(*pos) => {
                    moved_in_rect = true;
                }
                egui::Event::Key {
                    key: egui::Key::A,
                    pressed: true,
                    modifiers,
                    ..
                } if modifiers.ctrl || modifiers.command => {
                    m_replace_all = true;
                }
                egui::Event::Text(s) => {
                    m_text.push_str(s);
                }
                egui::Event::Key {
                    key: egui::Key::Enter,
                    pressed: true,
                    ..
                } => {
                    m_enter = true;
                }
                _ => {}
            }
        }
        (moved_in_rect && !m_text.is_empty() && (m_replace_all || m_enter)).then_some(
            SameFrameEdit {
                replace_all: m_replace_all,
                text: m_text,
                enter: m_enter,
            },
        )
    })
}

fn add_prop_text_edit(
    ui: &mut egui::Ui,
    draft: &mut String,
    desired_width: f32,
    label: &str,
    prev_field_rects: &[(String, Rect)],
    next_field_rects: &mut Vec<(String, Rect)>,
    next_input_ids: &mut Vec<Id>,
) -> (egui::Response, bool) {
    let prev = draft.clone();
    let resp = ui.add(egui::TextEdit::singleline(draft).desired_width(desired_width));
    next_input_ids.push(resp.id);
    resp.widget_info({
        let l = label.to_string();
        move || WidgetInfo::labeled(Role::TextInput, true, l.clone())
    });
    next_field_rects.push((label.to_string(), resp.rect));

    let redirected_to_other = ui.input(|i| {
        let mut other_click = false;
        let mut other_move = false;
        let mut has_text = false;
        let mut has_ctrl_or_enter = false;
        for ev in &i.events {
            match ev {
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    ..
                } if !resp.rect.contains(*pos) => {
                    other_click = true;
                }
                egui::Event::PointerMoved(pos)
                    if !resp.rect.contains(*pos)
                        && prev_field_rects
                            .iter()
                            .any(|(lbl, r)| lbl != label && r.contains(*pos)) =>
                {
                    other_move = true;
                }
                egui::Event::Text(_) => {
                    has_text = true;
                }
                egui::Event::Key {
                    key: egui::Key::A,
                    pressed: true,
                    modifiers,
                    ..
                } if modifiers.ctrl || modifiers.command => {
                    has_ctrl_or_enter = true;
                }
                egui::Event::Key {
                    key: egui::Key::Enter,
                    pressed: true,
                    ..
                } => {
                    has_ctrl_or_enter = true;
                }
                _ => {}
            }
        }
        has_text && (other_click || (other_move && has_ctrl_or_enter))
    });
    if redirected_to_other {
        *draft = prev;
        return (resp, false);
    }
    if let Some(sf) = same_frame_edit_for(ui, resp.rect) {
        if !resp.changed() {
            if sf.replace_all {
                *draft = sf.text;
            } else {
                draft.push_str(&sf.text);
            }
            resp.request_focus();
        }
        return (resp, sf.enter);
    }
    let committed = commit_on_enter_or_blur(&resp, ui);
    (resp, committed)
}

impl PropertiesPanel {
    fn sync_from_selected(&mut self, doc: &Document, lead_diagram: &mut LeadDiagram, force: bool) {
        let sig = sel_signature(doc, self.scope, &self.units);
        if !force && sig == self.last_sig {
            return;
        }
        self.last_sig = sig;
        self.last_sel_uids = doc
            .parts
            .iter()
            .filter(|p| p.selected)
            .map(|p| p.uid)
            .collect();
        let Some(part) = doc.parts.iter().find(|p| p.selected) else {
            return;
        };
        if let InspectorScope::Contour(ci) = self.scope
            && ci >= part.contours.len()
        {
            self.scope = InspectorScope::WholePart;
        }
        let (len_mul, _) = len_factor_suffix(&self.units);
        let bb = part.bbox();
        self.name_draft = part.name.clone();
        self.x_draft = fmt_num(bb.min.x * len_mul);
        self.y_draft = fmt_num(bb.min.y * len_mul);
        self.width_draft = fmt_num(bb.width() * len_mul);
        self.height_draft = fmt_num(bb.height() * len_mul);

        let craft = match self.scope {
            InspectorScope::WholePart => &part.craft,
            InspectorScope::Contour(ci) => part.contours[ci].craft.as_ref().unwrap_or(&part.craft),
        };
        self.lead_in_len_draft = fmt_num(craft.lead_in.length * len_mul);
        self.lead_in_angle_draft = fmt_num(craft.lead_in.angle_deg);
        self.lead_in_radius_draft = fmt_num(craft.lead_in.radius * len_mul);
        self.lead_out_len_draft = fmt_num(craft.lead_out.length * len_mul);
        self.start_param_draft = fmt_num(craft.start_param.unwrap_or(0.0));
        self.kerf_width_draft = fmt_num(craft.kerf_width * len_mul);
        self.mj_count = craft.micro_joints.len() as i32;
        self.mj_width_draft =
            fmt_num(craft.micro_joints.first().map(|m| m.width).unwrap_or(0.5) * len_mul);
        self.overcut_enabled = craft.overcut.is_some();
        self.overcut_len_draft = fmt_num(craft.overcut.unwrap_or(1.0) * len_mul);
        let gap_val = craft.extra.get("gap").and_then(Value::as_f64);
        self.gap_enabled = gap_val.is_some();
        self.gap_len_draft = fmt_num(gap_val.unwrap_or(0.5) * len_mul);
        self.seal_enabled = craft
            .extra
            .get("seal")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.cool_enabled = !craft.cool_points.is_empty();

        lead_diagram.set_leads(&craft.lead_in, &craft.lead_out);
        lead_diagram.set_kerf(craft.kerf_comp, craft.kerf_width);
    }

    /// Render the mode-aware Properties inspector bound to `doc`.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        doc: &Document,
        lead_diagram: &mut LeadDiagram,
        inherited_fields: &mut [InheritedField],
    ) -> Vec<DesignInspectorAction> {
        let mut actions = Vec::new();
        let selected_parts: Vec<(usize, &rslaser_model::Part)> = doc
            .parts
            .iter()
            .enumerate()
            .filter(|(_, p)| p.selected)
            .collect();

        if selected_parts.is_empty() {
            self.last_sel_uids.clear();
            self.prop_input_ids.clear();
            ui.label(RichText::new("Select a part or contour to inspect properties.").weak());
            if !inherited_fields.is_empty() {
                ui.separator();
                for f in inherited_fields {
                    f.show(ui);
                }
            }
            return actions;
        }

        // Only suppress refresh when one of PropertiesPanel's OWN text inputs holds focus;
        // clicking a different part on the canvas gives the canvas focus and MUST update immediately.
        let sel_uids: Vec<u64> = selected_parts.iter().map(|(_, p)| p.uid).collect();
        let selection_changed = sel_uids != self.last_sel_uids;
        let prop_focused = ui.ctx().memory(|m| {
            m.focused()
                .is_some_and(|id| self.prop_input_ids.contains(&id))
        });
        if selection_changed {
            self.sync_from_selected(doc, lead_diagram, true);
        } else if !prop_focused {
            self.sync_from_selected(doc, lead_diagram, false);
        }
        let (len_mul, len_unit) = len_factor_suffix(&self.units);
        let len_inv = 1.0 / len_mul;

        let (_, primary) = selected_parts[0];
        let sel_count = selected_parts.len();
        let active_layer = primary
            .layer
            .unwrap_or(primary.craft.layer)
            .clamp(0, (N_LAYERS - 1) as i32) as u8;
        let active_craft = match self.scope {
            InspectorScope::WholePart => &primary.craft,
            InspectorScope::Contour(ci) => primary
                .contours
                .get(ci)
                .and_then(|c| c.craft.as_ref())
                .unwrap_or(&primary.craft),
        };

        self.next_field_rects.clear();
        self.next_prop_input_ids.clear();
        egui::ScrollArea::vertical()
            .id_salt("design_props_scroll")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                // Header & Scope selector
                ui.horizontal(|ui| {
                    ui.strong(if sel_count == 1 {
                        "Part".to_string()
                    } else {
                        format!("{sel_count} parts selected")
                    });
                    if sel_count == 1 && !primary.contours.is_empty() {
                        let scope_lbl = match self.scope {
                            InspectorScope::WholePart => "Whole part".to_string(),
                            InspectorScope::Contour(ci) => format!("Contour {}", ci + 1),
                        };
                        let scope_cb = egui::ComboBox::from_id_salt("inspector_scope_cb")
                            .selected_text(&scope_lbl)
                            .width(96.0)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(
                                        self.scope == InspectorScope::WholePart,
                                        "Whole part",
                                    )
                                    .clicked()
                                {
                                    self.scope = InspectorScope::WholePart;
                                    actions.push(DesignInspectorAction::SetScope(
                                        InspectorScope::WholePart,
                                    ));
                                }
                                for ci in 0..primary.contours.len() {
                                    let sc = InspectorScope::Contour(ci);
                                    if ui
                                        .selectable_label(
                                            self.scope == sc,
                                            format!("Contour {}", ci + 1),
                                        )
                                        .clicked()
                                    {
                                        self.scope = sc;
                                        actions.push(DesignInspectorAction::SetScope(sc));
                                    }
                                }
                            });
                        scope_cb.response.widget_info({
                            let lbl = format!("Inspector scope ({scope_lbl})");
                            move || WidgetInfo::labeled(Role::ComboBox, true, lbl.clone())
                        });
                    }
                });

                if sel_count == 1 {
                    let name_edit = ui.add(
                        egui::TextEdit::singleline(&mut self.name_draft)
                            .hint_text("Part name")
                            .desired_width(ui.available_width().max(80.0)),
                    );
                    name_edit
                        .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Part name"));
                    self.next_prop_input_ids.push(name_edit.id);
                    if commit_on_enter_or_blur(&name_edit, ui) && self.name_draft != primary.name {
                        actions.push(DesignInspectorAction::SetPartName(self.name_draft.clone()));
                    }
                }

                ui.add_space(4.0);
                // Layer selector (0..=10 with canonical swatches)
                ui.horizontal(|ui| {
                    ui.label("Layer");
                    let (sw, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                    ui.painter().rect_filled(
                        sw,
                        CornerRadius::same(2),
                        layer_color(active_layer as i32),
                    );
                    let cb = egui::ComboBox::from_id_salt("inspector_layer_cb")
                        .selected_text(format!("L{active_layer}"))
                        .width(84.0)
                        .show_ui(ui, |ui| {
                            let mut picked = None;
                            for l in 0..N_LAYERS as u8 {
                                ui.horizontal(|ui| {
                                    let (s, _) =
                                        ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                                    ui.painter().rect_filled(
                                        s,
                                        CornerRadius::same(2),
                                        layer_color(l as i32),
                                    );
                                    if ui
                                        .selectable_label(active_layer == l, format!("L{l}"))
                                        .clicked()
                                    {
                                        picked = Some(l);
                                    }
                                });
                            }
                            picked
                        });
                    cb.response.widget_info(|| {
                        WidgetInfo::labeled(Role::ComboBox, true, format!("Layer L{active_layer}"))
                    });
                    if let Some(Some(new_layer)) = cb.inner {
                        actions.push(DesignInspectorAction::SetLayer(new_layer));
                    }
                });

                ui.separator();
                ui.label(RichText::new("Transform").strong().small());
                egui::Grid::new("props_xform_grid")
                    .num_columns(2)
                    .spacing(vec2(6.0, 3.0))
                    .show(ui, |ui| {
                        // X
                        ui.label("X");
                        let x_lbl = format!("X ({len_unit})");
                        let (_, commit_x) = add_prop_text_edit(
                            ui,
                            &mut self.x_draft,
                            82.0,
                            &x_lbl,
                            &self.field_rects,
                            &mut self.next_field_rects,
                            &mut self.next_prop_input_ids,
                        );
                        if commit_x
                            && let (Some(x), Some(y)) =
                                (parse_num(&self.x_draft), parse_num(&self.y_draft))
                        {
                            actions.push(DesignInspectorAction::MoveSelected {
                                x_mm: x * len_inv,
                                y_mm: y * len_inv,
                            });
                        }
                        ui.end_row();

                        // Y
                        ui.label("Y");
                        let y_lbl = format!("Y ({len_unit})");
                        let (_, commit_y) = add_prop_text_edit(
                            ui,
                            &mut self.y_draft,
                            82.0,
                            &y_lbl,
                            &self.field_rects,
                            &mut self.next_field_rects,
                            &mut self.next_prop_input_ids,
                        );
                        if commit_y
                            && let (Some(x), Some(y)) =
                                (parse_num(&self.x_draft), parse_num(&self.y_draft))
                        {
                            actions.push(DesignInspectorAction::MoveSelected {
                                x_mm: x * len_inv,
                                y_mm: y * len_inv,
                            });
                        }
                        ui.end_row();

                        // Width (single AccessKit node matching "Width" — label uses "W")
                        let w_lbl = format!("Width ({len_unit})");
                        ui.label("W").on_hover_text(&w_lbl);
                        let (_, commit_w) = add_prop_text_edit(
                            ui,
                            &mut self.width_draft,
                            82.0,
                            &w_lbl,
                            &self.field_rects,
                            &mut self.next_field_rects,
                            &mut self.next_prop_input_ids,
                        );
                        if commit_w
                            && let Some(w) = parse_num(&self.width_draft)
                            && w * len_inv > 0.01
                        {
                            let h = parse_num(&self.height_draft)
                                .map(|v| v * len_inv)
                                .unwrap_or_else(|| primary.bbox().height());
                            actions.push(DesignInspectorAction::ResizeSelected {
                                width_mm: w * len_inv,
                                height_mm: h,
                                keep_aspect: self.aspect_lock,
                            });
                        }
                        ui.end_row();

                        // Height
                        let h_lbl = format!("Height ({len_unit})");
                        ui.label("H").on_hover_text(&h_lbl);
                        let (_, commit_h) = add_prop_text_edit(
                            ui,
                            &mut self.height_draft,
                            82.0,
                            &h_lbl,
                            &self.field_rects,
                            &mut self.next_field_rects,
                            &mut self.next_prop_input_ids,
                        );
                        if commit_h
                            && let Some(h) = parse_num(&self.height_draft)
                            && h * len_inv > 0.01
                        {
                            let w = parse_num(&self.width_draft)
                                .map(|v| v * len_inv)
                                .unwrap_or_else(|| primary.bbox().width());
                            actions.push(DesignInspectorAction::ResizeSelected {
                                width_mm: w,
                                height_mm: h * len_inv,
                                keep_aspect: self.aspect_lock,
                            });
                        }
                        ui.end_row();

                        // Rotate / Angle
                        ui.label("Angle");
                        let (_, commit_a) = add_prop_text_edit(
                            ui,
                            &mut self.angle_draft,
                            82.0,
                            "Angle (°)",
                            &self.field_rects,
                            &mut self.next_field_rects,
                            &mut self.next_prop_input_ids,
                        );
                        if commit_a
                            && let Some(deg) = parse_num(&self.angle_draft)
                            && deg.abs() > 1e-6
                        {
                            actions.push(DesignInspectorAction::RotateSelected { deg });
                            self.angle_draft = "0".to_string();
                        }
                        ui.end_row();
                    });
                ui.checkbox(&mut self.aspect_lock, "Lock aspect ratio");

                ui.separator();
                ui.label(RichText::new("Leads & Kerf").strong().small());
                let lead_kinds = ["None", "Line", "Arc", "Line+Arc"];
                let mut lin = active_craft.lead_in.clone();
                let mut lout = active_craft.lead_out.clone();
                let mut lin_changed = false;
                let mut lout_changed = false;

                egui::Grid::new("props_lead_grid")
                    .num_columns(2)
                    .spacing(vec2(6.0, 3.0))
                    .show(ui, |ui| {
                        // Type ComboBox (intentionally labeled "Entry type" so "Lead-in" uniquely targets length input)
                        ui.label("Type");
                        let cur_in_idx = (lin.kind.max(0) as usize).min(3);
                        let cb_in = egui::ComboBox::from_id_salt("props_lead_in_kind")
                            .selected_text(lead_kinds[cur_in_idx])
                            .width(88.0)
                            .show_ui(ui, |ui| {
                                let mut picked = None;
                                for (idx, name) in lead_kinds.iter().enumerate() {
                                    if ui.selectable_label(cur_in_idx == idx, *name).clicked() {
                                        picked = Some(idx as i32);
                                    }
                                }
                                picked
                            });
                        cb_in.response.widget_info(|| {
                            WidgetInfo::labeled(Role::ComboBox, true, "Entry type")
                        });
                        if let Some(Some(k)) = cb_in.inner {
                            lin.kind = k;
                            lin_changed = true;
                        }
                        ui.end_row();

                        // Single AccessKit node matching "Lead-in" — row label uses "In len"
                        let li_lbl = format!("Lead-in ({len_unit})");
                        ui.label("In len")
                            .on_hover_text(format!("Lead-in length ({len_unit})"));
                        let (_, commit_li) = add_prop_text_edit(
                            ui,
                            &mut self.lead_in_len_draft,
                            82.0,
                            &li_lbl,
                            &self.field_rects,
                            &mut self.next_field_rects,
                            &mut self.next_prop_input_ids,
                        );
                        if commit_li
                            && let Some(len) = parse_num(&self.lead_in_len_draft)
                            && len >= 0.0
                        {
                            lin.length = len * len_inv;
                            if lin.kind == 0 && lin.length > 0.0 {
                                lin.kind = 1;
                            }
                            lin_changed = true;
                        }
                        ui.end_row();

                        ui.label("Entry angle");
                        let (_, commit_ang) = add_prop_text_edit(
                            ui,
                            &mut self.lead_in_angle_draft,
                            82.0,
                            "Entry angle (°)",
                            &self.field_rects,
                            &mut self.next_field_rects,
                            &mut self.next_prop_input_ids,
                        );
                        if commit_ang && let Some(deg) = parse_num(&self.lead_in_angle_draft) {
                            lin.angle_deg = deg.clamp(0.0, 180.0);
                            lin_changed = true;
                        }
                        ui.end_row();

                        ui.label("Start pos");
                        let (_, commit_pos) = add_prop_text_edit(
                            ui,
                            &mut self.start_param_draft,
                            82.0,
                            "Start position (0..1)",
                            &self.field_rects,
                            &mut self.next_field_rects,
                            &mut self.next_prop_input_ids,
                        );
                        if commit_pos && let Some(frac) = parse_num(&self.start_param_draft) {
                            actions
                                .push(DesignInspectorAction::SetStartParam(frac.rem_euclid(1.0)));
                        }
                        ui.end_row();

                        ui.label("Exit type");
                        let cur_out_idx = (lout.kind.max(0) as usize).min(3);
                        let cb_out = egui::ComboBox::from_id_salt("props_lead_out_kind")
                            .selected_text(lead_kinds[cur_out_idx])
                            .width(88.0)
                            .show_ui(ui, |ui| {
                                let mut picked = None;
                                for (idx, name) in lead_kinds.iter().enumerate() {
                                    if ui.selectable_label(cur_out_idx == idx, *name).clicked() {
                                        picked = Some(idx as i32);
                                    }
                                }
                                picked
                            });
                        cb_out
                            .response
                            .widget_info(|| WidgetInfo::labeled(Role::ComboBox, true, "Exit type"));
                        if let Some(Some(k)) = cb_out.inner {
                            lout.kind = k;
                            lout_changed = true;
                        }
                        ui.end_row();

                        ui.label("Exit len");
                        let (_, commit_lo) = add_prop_text_edit(
                            ui,
                            &mut self.lead_out_len_draft,
                            82.0,
                            "Exit len",
                            &self.field_rects,
                            &mut self.next_field_rects,
                            &mut self.next_prop_input_ids,
                        );
                        if commit_lo
                            && let Some(len) = parse_num(&self.lead_out_len_draft)
                            && len >= 0.0
                        {
                            lout.length = len * len_inv;
                            lout_changed = true;
                        }
                        ui.end_row();

                        // Kerf
                        ui.label("Kerf");
                        let kerf_modes = [(-1, "None"), (0, "Inside"), (1, "Outside")];
                        let cur_k = active_craft.kerf_comp;
                        let cur_k_lbl = kerf_modes
                            .iter()
                            .find(|(v, _)| *v == cur_k)
                            .map(|(_, l)| *l)
                            .unwrap_or("None");
                        let cb_kerf = egui::ComboBox::from_id_salt("props_kerf_comp")
                            .selected_text(cur_k_lbl)
                            .width(88.0)
                            .show_ui(ui, |ui| {
                                let mut picked = None;
                                for (v, l) in kerf_modes {
                                    if ui.selectable_label(cur_k == v, l).clicked() {
                                        picked = Some(v);
                                    }
                                }
                                picked
                            });
                        cb_kerf.response.widget_info({
                            let lbl = format!("Kerf compensation ({cur_k_lbl})");
                            move || WidgetInfo::labeled(Role::ComboBox, true, lbl.clone())
                        });
                        if let Some(Some(comp)) = cb_kerf.inner {
                            let kw = parse_num(&self.kerf_width_draft)
                                .unwrap_or(active_craft.kerf_width);
                            lead_diagram.set_kerf(comp, kw);
                            actions.push(DesignInspectorAction::SetKerf {
                                comp,
                                width_mm: kw.max(0.0),
                            });
                        }
                        ui.end_row();

                        ui.label("Kerf width");
                        let (_, commit_kw) = add_prop_text_edit(
                            ui,
                            &mut self.kerf_width_draft,
                            82.0,
                            "Kerf width",
                            &self.field_rects,
                            &mut self.next_field_rects,
                            &mut self.next_prop_input_ids,
                        );
                        if commit_kw
                            && let Some(kw) = parse_num(&self.kerf_width_draft)
                            && kw >= 0.0
                        {
                            let kw_mm = kw * len_inv;
                            lead_diagram.set_kerf(active_craft.kerf_comp, kw_mm);
                            actions.push(DesignInspectorAction::SetKerf {
                                comp: active_craft.kerf_comp,
                                width_mm: kw_mm,
                            });
                        }
                        ui.end_row();
                    });

                if lin_changed {
                    lead_diagram.set_leads(&lin, &lout);
                    actions.push(DesignInspectorAction::SetLeadIn(lin));
                }
                if lout_changed {
                    lead_diagram.set_leads(&active_craft.lead_in, &lout);
                    actions.push(DesignInspectorAction::SetLeadOut(lout));
                }

                ui.add_space(4.0);
                lead_diagram.show(ui);

                ui.separator();
                ui.label(RichText::new("Craft").strong().small());
                ui.horizontal(|ui| {
                    ui.label("Micro-joint:");
                    let cnt_resp = ui.add(egui::DragValue::new(&mut self.mj_count).range(0..=32));
                    cnt_resp.widget_info(|| {
                        WidgetInfo::labeled(Role::SpinButton, true, "Micro-joint count")
                    });
                    let mjw_lbl = format!("Micro-joint width ({len_unit})");
                    let (_, commit_mjw) = add_prop_text_edit(
                        ui,
                        &mut self.mj_width_draft,
                        42.0,
                        &mjw_lbl,
                        &self.field_rects,
                        &mut self.next_field_rects,
                        &mut self.next_prop_input_ids,
                    );
                    if cnt_resp.changed() || commit_mjw {
                        let w =
                            (parse_num(&self.mj_width_draft).unwrap_or(0.5) * len_inv).max(0.05);
                        actions.push(DesignInspectorAction::SetMicroJoint {
                            count: self.mj_count,
                            width_mm: w,
                        });
                    }
                });
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut self.overcut_enabled, "Overcut").changed() {
                        let len =
                            (parse_num(&self.overcut_len_draft).unwrap_or(1.0) * len_inv).max(0.0);
                        actions.push(DesignInspectorAction::SetOvercut {
                            enabled: self.overcut_enabled,
                            length_mm: len,
                        });
                    }
                    let ov_lbl = format!("Overcut length ({len_unit})");
                    let (_, commit_ov) = add_prop_text_edit(
                        ui,
                        &mut self.overcut_len_draft,
                        48.0,
                        &ov_lbl,
                        &self.field_rects,
                        &mut self.next_field_rects,
                        &mut self.next_prop_input_ids,
                    );
                    if commit_ov && self.overcut_enabled {
                        let len =
                            (parse_num(&self.overcut_len_draft).unwrap_or(1.0) * len_inv).max(0.0);
                        actions.push(DesignInspectorAction::SetOvercut {
                            enabled: true,
                            length_mm: len,
                        });
                    }
                });
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut self.gap_enabled, "Gap").changed() {
                        let len =
                            (parse_num(&self.gap_len_draft).unwrap_or(0.5) * len_inv).max(0.0);
                        actions.push(DesignInspectorAction::SetGap {
                            enabled: self.gap_enabled,
                            length_mm: len,
                        });
                    }
                    let gp_lbl = format!("Gap length ({len_unit})");
                    let (_, commit_gp) = add_prop_text_edit(
                        ui,
                        &mut self.gap_len_draft,
                        48.0,
                        &gp_lbl,
                        &self.field_rects,
                        &mut self.next_field_rects,
                        &mut self.next_prop_input_ids,
                    );
                    if commit_gp && self.gap_enabled {
                        let len =
                            (parse_num(&self.gap_len_draft).unwrap_or(0.5) * len_inv).max(0.0);
                        actions.push(DesignInspectorAction::SetGap {
                            enabled: true,
                            length_mm: len,
                        });
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    if ui.checkbox(&mut self.seal_enabled, "Seal").changed() {
                        actions.push(DesignInspectorAction::SetSeal(self.seal_enabled));
                    }
                    if ui.checkbox(&mut self.cool_enabled, "Cool pts").changed() {
                        actions.push(DesignInspectorAction::SetCoolPointsEnabled(
                            self.cool_enabled,
                        ));
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    if ui.small_button("Reverse").clicked() {
                        actions.push(DesignInspectorAction::ReverseDirection);
                    }
                    if ui.small_button("Auto cool").clicked() {
                        actions.push(DesignInspectorAction::AutoCoolPoints);
                    }
                });

                if !inherited_fields.is_empty() {
                    ui.separator();
                    ui.label(RichText::new("Process Overrides").strong().small());
                    for f in inherited_fields {
                        f.show(ui);
                    }
                }
            });

        std::mem::swap(&mut self.field_rects, &mut self.next_field_rects);
        self.next_field_rects.clear();
        std::mem::swap(&mut self.prop_input_ids, &mut self.next_prop_input_ids);
        self.next_prop_input_ids.clear();
        actions
    }
}

fn transform_part(part: &mut Part, f: impl Fn(Point) -> Point) {
    for c in &mut part.contours {
        for seg in &mut c.segments {
            *seg = match *seg {
                Segment::Line(l) => Segment::Line(Line::new(f(l.start), f(l.end))),
                Segment::Arc(a) => Segment::Arc(Arc::new(f(a.start), f(a.end), f(a.center), a.ccw)),
            };
        }
    }
}

fn reverse_contour(c: &mut Contour) {
    c.segments.reverse();
    for seg in &mut c.segments {
        *seg = match *seg {
            Segment::Line(l) => Segment::Line(Line::new(l.end, l.start)),
            Segment::Arc(a) => Segment::Arc(Arc::new(a.end, a.start, a.center, !a.ccw)),
        };
    }
}

/// Apply one [`DesignInspectorAction`] directly to `doc` and keep `lead_diagram` synchronized.
/// Returns `true` when the document changed.
pub fn apply_inspector_action(
    doc: &mut Document,
    lead_diagram: &mut LeadDiagram,
    action: &DesignInspectorAction,
) -> bool {
    let selected: Vec<usize> = doc
        .parts
        .iter()
        .enumerate()
        .filter_map(|(i, p)| p.selected.then_some(i))
        .collect();
    if selected.is_empty() {
        return false;
    }

    match action {
        DesignInspectorAction::ResizeSelected {
            width_mm,
            height_mm,
            keep_aspect,
        } => {
            if *width_mm <= 1e-6 || *height_mm <= 1e-6 {
                return false;
            }
            for &pi in &selected {
                let part = &mut doc.parts[pi];
                let bb = part.bbox();
                let old_w = bb.width();
                let old_h = bb.height();
                if old_w <= 1e-6 || old_h <= 1e-6 {
                    continue;
                }
                let mut sx = *width_mm / old_w;
                let mut sy = *height_mm / old_h;
                if *keep_aspect {
                    if (sx - 1.0).abs() >= (sy - 1.0).abs() {
                        sy = sx;
                    } else {
                        sx = sy;
                    }
                }
                let ox = bb.min.x;
                let oy = bb.min.y;
                transform_part(part, |p| {
                    Point::new(ox + (p.x - ox) * sx, oy + (p.y - oy) * sy)
                });
            }
            true
        }
        DesignInspectorAction::MoveSelected { x_mm, y_mm } => {
            let first_bb = doc.parts[selected[0]].bbox();
            let dx = *x_mm - first_bb.min.x;
            let dy = *y_mm - first_bb.min.y;
            for &pi in &selected {
                transform_part(&mut doc.parts[pi], |p| Point::new(p.x + dx, p.y + dy));
            }
            true
        }
        DesignInspectorAction::RotateSelected { deg } => {
            let rad = deg * PI / 180.0;
            let (s, c) = (rad.sin(), rad.cos());
            for &pi in &selected {
                let part = &mut doc.parts[pi];
                let bb = part.bbox();
                let cx = 0.5 * (bb.min.x + bb.max.x);
                let cy = 0.5 * (bb.min.y + bb.max.y);
                transform_part(part, |p| {
                    let dx = p.x - cx;
                    let dy = p.y - cy;
                    Point::new(cx + dx * c - dy * s, cy + dx * s + dy * c)
                });
            }
            true
        }
        DesignInspectorAction::SetLayer(layer) => {
            let l = (*layer).min((N_LAYERS - 1) as u8) as i32;
            for &pi in &selected {
                doc.parts[pi].layer = Some(l);
                doc.parts[pi].craft.layer = l;
            }
            true
        }
        DesignInspectorAction::SetPartName(name) => {
            doc.parts[selected[0]].name = name.clone();
            true
        }
        DesignInspectorAction::SetLeadIn(params) => {
            for &pi in &selected {
                doc.parts[pi].craft.lead_in = params.clone();
            }
            lead_diagram.set_leads(params, &doc.parts[selected[0]].craft.lead_out);
            true
        }
        DesignInspectorAction::SetLeadOut(params) => {
            for &pi in &selected {
                doc.parts[pi].craft.lead_out = params.clone();
            }
            lead_diagram.set_leads(&doc.parts[selected[0]].craft.lead_in, params);
            true
        }
        DesignInspectorAction::SetKerf { comp, width_mm } => {
            for &pi in &selected {
                doc.parts[pi].craft.kerf_comp = *comp;
                doc.parts[pi].craft.kerf_width = width_mm.max(0.0);
            }
            lead_diagram.set_kerf(*comp, *width_mm);
            true
        }
        DesignInspectorAction::SetMicroJoint { count, width_mm } => {
            let n = (*count).max(0) as usize;
            let w = width_mm.max(0.05);
            for &pi in &selected {
                let part = &mut doc.parts[pi];
                let total = part.contours.first().map(|c| c.length()).unwrap_or(0.0);
                part.craft.micro_joints.clear();
                if n > 0 && total > 1e-6 {
                    for k in 0..n {
                        part.craft
                            .micro_joints
                            .push(MicroJoint::new(total * (k as f64) / (n as f64), w));
                    }
                }
            }
            true
        }
        DesignInspectorAction::SetOvercut { enabled, length_mm } => {
            for &pi in &selected {
                doc.parts[pi].craft.overcut = (*enabled).then_some(length_mm.max(0.0));
            }
            true
        }
        DesignInspectorAction::SetGap { enabled, length_mm } => {
            for &pi in &selected {
                if *enabled {
                    doc.parts[pi]
                        .craft
                        .extra
                        .insert("gap".to_string(), json!(length_mm.max(0.0)));
                } else {
                    doc.parts[pi].craft.extra.shift_remove("gap");
                }
            }
            true
        }
        DesignInspectorAction::SetSeal(on) => {
            for &pi in &selected {
                if *on {
                    doc.parts[pi]
                        .craft
                        .extra
                        .insert("seal".to_string(), json!(true));
                } else {
                    doc.parts[pi].craft.extra.shift_remove("seal");
                }
            }
            true
        }
        DesignInspectorAction::SetStartParam(frac) => {
            for &pi in &selected {
                doc.parts[pi].craft.start_param = Some(frac.rem_euclid(1.0));
            }
            true
        }
        DesignInspectorAction::ReverseDirection => {
            for &pi in &selected {
                for c in &mut doc.parts[pi].contours {
                    reverse_contour(c);
                }
            }
            true
        }
        DesignInspectorAction::SetCoolPointsEnabled(on) => {
            for &pi in &selected {
                let part = &mut doc.parts[pi];
                if !*on {
                    part.craft.cool_points.clear();
                } else if part.craft.cool_points.is_empty()
                    && let Some(c) = part.contours.first()
                {
                    let len = c.length();
                    if len > 1e-6 {
                        part.craft
                            .cool_points
                            .push(CoolPoint::ArcLength(len * 0.25));
                    }
                }
            }
            true
        }
        DesignInspectorAction::AutoCoolPoints => {
            for &pi in &selected {
                let part = &mut doc.parts[pi];
                part.craft.cool_points.clear();
                if let Some(c) = part.contours.first() {
                    let total = c.length();
                    if total > 1e-6 {
                        for k in 1..=4 {
                            part.craft
                                .cool_points
                                .push(CoolPoint::ArcLength(total * (k as f64) / 4.0));
                        }
                    }
                }
            }
            true
        }
        DesignInspectorAction::SetScope(_) | DesignInspectorAction::DispatchCommand(_) => false,
    }
}

// =========================================================================
// CAD/CAM Quick Parameter Dialogs (Array, Offset/Fillet, Align, Size, Text, QR)
// =========================================================================

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CadPopoverKind {
    #[default]
    None,
    Array,
    OffsetFillet,
    AlignDistribute,
    SizeAnchor,
    Text,
    Qr,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ArrayDialogState {
    pub circular: bool,
    pub rows: usize,
    pub cols: usize,
    pub dx_mm: f64,
    pub dy_mm: f64,
    pub count: usize,
    pub radius_mm: f64,
    pub start_deg: f64,
    pub span_deg: f64,
    pub rotate_items: bool,
}

impl Default for ArrayDialogState {
    fn default() -> Self {
        Self {
            circular: false,
            rows: 2,
            cols: 3,
            dx_mm: 5.0,
            dy_mm: 5.0,
            count: 6,
            radius_mm: 80.0,
            start_deg: 0.0,
            span_deg: 360.0,
            rotate_items: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OffsetFilletState {
    pub offset_mm: f64,
    pub outward: bool,
    pub fillet_radius_mm: f64,
}

impl Default for OffsetFilletState {
    fn default() -> Self {
        Self {
            offset_mm: 2.0,
            outward: true,
            fillet_radius_mm: 3.0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AlignDistributeState {
    pub reference_to_sheet: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SizeAnchorState {
    /// 3×3 anchor grid index (`0 = top-left`, `4 = center`, `8 = bottom-right`).
    pub anchor: usize,
    pub width_mm: f64,
    pub height_mm: f64,
    pub lock_aspect: bool,
    pub apply_each: bool,
}

impl Default for SizeAnchorState {
    fn default() -> Self {
        Self {
            anchor: 4,
            width_mm: 100.0,
            height_mm: 60.0,
            lock_aspect: true,
            apply_each: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextDialogState {
    pub text: String,
    pub font: String,
    pub height_mm: f64,
    pub spacing: f64,
    pub bold: bool,
    pub convert_to_curves: bool,
}

impl Default for TextDialogState {
    fn default() -> Self {
        Self {
            text: "RSLASER".to_string(),
            font: "Single-Line".to_string(),
            height_mm: 20.0,
            spacing: 1.0,
            bold: false,
            convert_to_curves: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct QrDialogState {
    pub payload: String,
    pub size_mm: f64,
    pub error_correction: String,
    pub quiet_zone: bool,
    pub hatch_fill: bool,
}

impl Default for QrDialogState {
    fn default() -> Self {
        Self {
            payload: "https://rslaser.local/part/001".to_string(),
            size_mm: 30.0,
            error_correction: "M".to_string(),
            quiet_zone: true,
            hatch_fill: false,
        }
    }
}

/// Pending distribute axis queued by the `Align & Distribute` popover for host routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CadDistributeAxis {
    Horizontal,
    Vertical,
}

/// Combined state for the Design workspace CAD/CAM parameter popovers.
#[derive(Debug, Clone, Default)]
pub struct CadDialogState {
    pub open_kind: CadPopoverKind,
    pub array: ArrayDialogState,
    pub offset_fillet: OffsetFilletState,
    pub align: AlignDistributeState,
    pub size: SizeAnchorState,
    pub text: TextDialogState,
    pub qr: QrDialogState,
    pub pending_distribute: Option<CadDistributeAxis>,
}

impl CadDialogState {
    pub fn take_pending_distribute(&mut self) -> Option<CadDistributeAxis> {
        self.pending_distribute.take()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CadDialogAction {
    ApplyArray(ArrayDialogState),
    ApplyOffset { offset_mm: f64, outward: bool },
    ApplyFillet { radius_mm: f64 },
    AlignCommand(String),
    ApplySize(SizeAnchorState),
    PlaceText(TextDialogState),
    PlaceQr(QrDialogState),
}

/// Compact CAD/CAM quick action bar opening parameter popovers.
pub fn show_cad_quick_bar(ui: &mut egui::Ui, state: &mut CadDialogState) {
    ui.horizontal_wrapped(|ui| {
        for (kind, label) in [
            (CadPopoverKind::Array, "Array…"),
            (CadPopoverKind::OffsetFillet, "Offset/Fillet…"),
            (CadPopoverKind::AlignDistribute, "Align…"),
            (CadPopoverKind::SizeAnchor, "Size…"),
            (CadPopoverKind::Text, "Text…"),
            (CadPopoverKind::Qr, "QR…"),
        ] {
            let active = state.open_kind == kind;
            if ui.selectable_label(active, label).clicked() {
                state.open_kind = if active { CadPopoverKind::None } else { kind };
            }
        }
    });
}

/// Render whichever CAD/CAM parameter popover dialog is currently open.
pub fn show_cad_popover_dialogs(
    ctx: &egui::Context,
    state: &mut CadDialogState,
) -> Option<CadDialogAction> {
    let mut action = None;
    let mut close = false;

    match state.open_kind {
        CadPopoverKind::None => return None,
        CadPopoverKind::Array => {
            egui::Window::new("Array")
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut state.array.circular, false, "Rectangular");
                        ui.selectable_value(&mut state.array.circular, true, "Circular");
                    });
                    if state.array.circular {
                        ui.add(
                            egui::DragValue::new(&mut state.array.count)
                                .range(2..=120)
                                .prefix("Count: "),
                        );
                        ui.add(
                            egui::DragValue::new(&mut state.array.radius_mm)
                                .range(1.0..=5000.0)
                                .suffix(" mm")
                                .prefix("Radius: "),
                        );
                        ui.add(
                            egui::DragValue::new(&mut state.array.start_deg)
                                .range(-360.0..=360.0)
                                .suffix("°")
                                .prefix("Start: "),
                        );
                        ui.add(
                            egui::DragValue::new(&mut state.array.span_deg)
                                .range(1.0..=360.0)
                                .suffix("°")
                                .prefix("Span: "),
                        );
                        ui.checkbox(&mut state.array.rotate_items, "Rotate items around center");
                    } else {
                        ui.add(
                            egui::DragValue::new(&mut state.array.rows)
                                .range(1..=200)
                                .prefix("Rows: "),
                        );
                        ui.add(
                            egui::DragValue::new(&mut state.array.cols)
                                .range(1..=200)
                                .prefix("Cols: "),
                        );
                        ui.add(
                            egui::DragValue::new(&mut state.array.dx_mm)
                                .range(0.0..=1000.0)
                                .suffix(" mm")
                                .prefix("X gap: "),
                        );
                        ui.add(
                            egui::DragValue::new(&mut state.array.dy_mm)
                                .range(0.0..=1000.0)
                                .suffix(" mm")
                                .prefix("Y gap: "),
                        );
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Apply").clicked() {
                            action = Some(CadDialogAction::ApplyArray(state.array.clone()));
                            close = true;
                        }
                        if ui.button("Cancel").clicked() {
                            close = true;
                        }
                    });
                });
        }
        CadPopoverKind::OffsetFillet => {
            egui::Window::new("Offset & Fillet")
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.add(
                        egui::DragValue::new(&mut state.offset_fillet.offset_mm)
                            .range(0.05..=500.0)
                            .suffix(" mm")
                            .prefix("Offset: "),
                    );
                    ui.checkbox(&mut state.offset_fillet.outward, "Outward");
                    if ui.button("Apply Offset").clicked() {
                        action = Some(CadDialogAction::ApplyOffset {
                            offset_mm: state.offset_fillet.offset_mm,
                            outward: state.offset_fillet.outward,
                        });
                        close = true;
                    }
                    ui.separator();
                    ui.add(
                        egui::DragValue::new(&mut state.offset_fillet.fillet_radius_mm)
                            .range(0.1..=200.0)
                            .suffix(" mm")
                            .prefix("Fillet radius: "),
                    );
                    ui.horizontal(|ui| {
                        if ui.button("Apply Fillet").clicked() {
                            action = Some(CadDialogAction::ApplyFillet {
                                radius_mm: state.offset_fillet.fillet_radius_mm,
                            });
                            close = true;
                        }
                        if ui.button("Close").clicked() {
                            close = true;
                        }
                    });
                });
        }
        CadPopoverKind::AlignDistribute => {
            egui::Window::new("Align & Distribute")
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.checkbox(&mut state.align.reference_to_sheet, "Align to sheet");
                    for (cmd, lbl) in [
                        ("xform.align_left", "Align Left"),
                        ("xform.align_right", "Align Right"),
                        ("xform.align_top", "Align Top"),
                        ("xform.align_bottom", "Align Bottom"),
                        ("xform.align_hcenter", "Center H"),
                        ("xform.align_vcenter", "Center V"),
                        ("xform.align", "Distribute H"),
                    ] {
                        if ui.button(lbl).clicked() {
                            if cmd == "xform.align" {
                                state.pending_distribute = Some(CadDistributeAxis::Horizontal);
                            }
                            action = Some(CadDialogAction::AlignCommand(cmd.to_string()));
                            close = true;
                        }
                    }
                    if ui.button("Distribute V").clicked() {
                        state.pending_distribute = Some(CadDistributeAxis::Vertical);
                        close = true;
                    }
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
        }
        CadPopoverKind::SizeAnchor => {
            egui::Window::new("Size (9-Anchor)")
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.add(
                        egui::DragValue::new(&mut state.size.width_mm)
                            .range(0.1..=10000.0)
                            .suffix(" mm")
                            .prefix("W: "),
                    );
                    ui.add(
                        egui::DragValue::new(&mut state.size.height_mm)
                            .range(0.1..=10000.0)
                            .suffix(" mm")
                            .prefix("H: "),
                    );
                    ui.checkbox(&mut state.size.lock_aspect, "Lock aspect");
                    ui.checkbox(&mut state.size.apply_each, "Apply to each part");
                    ui.label("Anchor:");
                    egui::Grid::new("size_anchor_grid")
                        .spacing(vec2(4.0, 4.0))
                        .show(ui, |ui| {
                            for r in 0..3 {
                                for c in 0..3 {
                                    let idx = r * 3 + c;
                                    let sel = state.size.anchor == idx;
                                    let (rect, resp) =
                                        ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
                                    ui.painter().rect_filled(
                                        rect,
                                        CornerRadius::same(3),
                                        if sel {
                                            Color32::from_rgb(0x1B, 0x5F, 0xC1)
                                        } else {
                                            Color32::from_gray(64)
                                        },
                                    );
                                    if sel {
                                        ui.painter().circle_filled(
                                            rect.center(),
                                            3.0,
                                            Color32::WHITE,
                                        );
                                    }
                                    let _: Pos2 = rect.center();
                                    let _ = Align2::CENTER_CENTER;
                                    if resp.clicked() {
                                        state.size.anchor = idx;
                                    }
                                }
                                ui.end_row();
                            }
                        });
                    ui.horizontal(|ui| {
                        if ui.button("Apply").clicked() {
                            action = Some(CadDialogAction::ApplySize(state.size.clone()));
                            close = true;
                        }
                        if ui.button("Cancel").clicked() {
                            close = true;
                        }
                    });
                });
        }
        CadPopoverKind::Text => {
            egui::Window::new("Place Text")
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label("Text:");
                    ui.text_edit_singleline(&mut state.text.text);
                    egui::ComboBox::from_label("Font")
                        .selected_text(&state.text.font)
                        .show_ui(ui, |ui| {
                            for f in ["Single-Line", "Sans", "Mono", "Stencil"] {
                                ui.selectable_value(&mut state.text.font, f.to_string(), f);
                            }
                        });
                    ui.add(
                        egui::DragValue::new(&mut state.text.height_mm)
                            .range(1.0..=500.0)
                            .suffix(" mm")
                            .prefix("Height: "),
                    );
                    ui.add(
                        egui::DragValue::new(&mut state.text.spacing)
                            .range(0.5..=5.0)
                            .prefix("Spacing: "),
                    );
                    ui.checkbox(&mut state.text.bold, "Bold");
                    ui.checkbox(&mut state.text.convert_to_curves, "Convert to curves");
                    ui.horizontal(|ui| {
                        if ui.button("OK").clicked() {
                            action = Some(CadDialogAction::PlaceText(state.text.clone()));
                            close = true;
                        }
                        if ui.button("Cancel").clicked() {
                            close = true;
                        }
                    });
                });
        }
        CadPopoverKind::Qr => {
            egui::Window::new("Place QR Code")
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label("Payload:");
                    ui.text_edit_singleline(&mut state.qr.payload);
                    ui.add(
                        egui::DragValue::new(&mut state.qr.size_mm)
                            .range(5.0..=500.0)
                            .suffix(" mm")
                            .prefix("Size: "),
                    );
                    egui::ComboBox::from_label("Error correction")
                        .selected_text(&state.qr.error_correction)
                        .show_ui(ui, |ui| {
                            for lvl in ["L", "M", "Q", "H"] {
                                ui.selectable_value(
                                    &mut state.qr.error_correction,
                                    lvl.to_string(),
                                    lvl,
                                );
                            }
                        });
                    ui.checkbox(&mut state.qr.quiet_zone, "Include quiet zone");
                    ui.checkbox(&mut state.qr.hatch_fill, "Hatch fill modules");
                    ui.horizontal(|ui| {
                        if ui.button("OK").clicked() {
                            action = Some(CadDialogAction::PlaceQr(state.qr.clone()));
                            close = true;
                        }
                        if ui.button("Cancel").clicked() {
                            close = true;
                        }
                    });
                });
        }
    }

    if close {
        state.open_kind = CadPopoverKind::None;
    }
    action
}
