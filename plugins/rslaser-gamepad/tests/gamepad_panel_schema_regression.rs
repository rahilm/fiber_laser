//! Red-phase regression test verifying that every `form_field` in the Gamepad
//! `RichUiPanelSpec` JSON serializes `value` as a JSON string per `UiFormFieldSpec`.

use rslaser_plugin_gamepad::{GamepadHudSnapshot, GamepadMpgConfig, build_gamepad_panel};
use serde_json::Value;

#[test]
fn gamepad_panel_json_form_fields_all_serialize_string_values_per_protocol() {
    let cfg = GamepadMpgConfig::default();
    let snap = GamepadHudSnapshot::initial(&cfg);
    let panel: Value = build_gamepad_panel(&snap, &cfg);

    let mut form_fields_checked = 0usize;
    let mut non_string_values = Vec::new();

    for section in ["left_elements", "elements"] {
        let elements = panel
            .get(section)
            .and_then(Value::as_array)
            .unwrap_or_else(|| panic!("missing `{section}` array in gamepad panel JSON"));
        for elem in elements {
            let field = elem.get("form_field").or_else(|| {
                (elem.get("kind").and_then(Value::as_str) == Some("form_field")).then_some(elem)
            });
            if let Some(field_obj) = field {
                form_fields_checked += 1;
                let id = field_obj
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("<missing-id>");
                let val = field_obj.get("value");
                if !val.is_some_and(Value::is_string) {
                    non_string_values.push(format!("{section}.{id} => {val:?}"));
                }
            }
        }
    }

    assert!(
        form_fields_checked > 0,
        "expected at least one form_field in gamepad panel JSON"
    );
    assert!(
        non_string_values.is_empty(),
        "UiFormFieldSpec.value must be a JSON string for every form_field; found non-string values:\n{}",
        non_string_values.join("\n")
    );
}
