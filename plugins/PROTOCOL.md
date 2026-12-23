# rslaser External Add-on Protocol & Packaging Contract (v3)

Core `rslaser` (`crates/*`) contains **zero** Onshape or Gamepad code and ships **neither** add-on.
Add-ons live in standalone workspaces under `plugins/*`, package into `.rsplugin` archives via
`sdk/rsplugin-packer`, publish to `rslaser-plugin-index.json`, and are downloaded, installed,
enabled, disabled, and uninstalled on demand via `rslaser_services::plugin_manager::PluginManager`.

---

## 1. `.rsplugin` Manifest (`rslaser-plugin.toml`) & Index Extensions

Backward-compatible optional fields on `[plugin]` and `[permissions]`:

```toml
[plugin]
id = "onshape"               # or "gamepad"
name = "Onshape CAD Importer"
version = "0.1.0"
entry = "onshape.wasm"       # or "rslaser-gamepad-addon" / "rslaser-gamepad-addon.exe"
runtime = "wasm"             # "wasm" (default) | "native-ipc"
platform = "any"             # "any" (default) | "linux-x86_64" | "linux-aarch64" | "windows-x86_64" | "macos-aarch64"
api = "3"
rslaser = ">=0.1"
summary = "..."
min_mode = "engineer"        # "operator" | "engineer" | "service"

[permissions]
network = ["cad.onshape.com", "*.onshape.com"]
files = false
document = true
orders = true
queue = false
machine = false
secrets = true
pendant = false              # true for zero-emission MPG pendant motion add-ons
```

In `rslaser-plugin-index.json`, each `versions[]` entry carries the same backward-compatible
`runtime` (default `"wasm"`) and `platform` (default `"any"`) fields.
`PluginManager` selects versions where `platform == "any" || platform == current_host_platform()`.

**Install Rule**: Downloading or installing an add-on leaves `enabled = false` by default in
`installed.json`; the add-on only runs while the user has explicitly enabled it (`set_enabled(id, true)`).
Disabling or uninstalling immediately tears down the runtime (and for `permissions.pendant = true`,
immediately calls `jog_stop(None)` fail-closed).

---

## 2. Dynamic Host UI Extension Slots (`WorkspaceMetadata.slot`)

Both Wasm (`describe()`) and Native-IPC (`describe`) add-ons return `PluginMetadata`:
- `slot = Some("nest.import")`: When the add-on is **enabled**, `rslaser-ui` dynamically displays a
  button labeled `workspace.title` (e.g. `"Import from Onshape…"`) in the **Nest** workspace
  (`Nest` and `Orders` tabs). Clicking it opens the generic **Plugin Modal** rendering
  `render_workspace(workspace.id, "{}")`. Also renders inline as a dynamic sub-tab in `Nest`!
- `slot = Some("machine.pendant")`: When the add-on is **enabled**, `rslaser-ui` dynamically
  displays the add-on's live `status_pill` badge + configuration button (e.g. `workspace.title`
  `"MPG Pendant…"`) in `Machine -> Homing & jog` and `Design -> Quick Jog`. Clicking it opens the
  generic **Plugin Modal** rendering `render_workspace(workspace.id, "{}")`.
- Any other `slot` / `None`: Rendered in the `Plugins UI` tab / plugin workspace selector when enabled.

---

## 3. Unified `RichUiPanelSpec` JSON Schema

Returned as JSON string by `render-workspace(workspace_id, state_json)` and `on-ui-event(workspace_id, event_json)` (or pushed via `PanelUpdate` in `native-ipc`):

```json
{
  "title": "Import from Onshape",
  "subtitle": "Signed in as Ada Lovelace (ada@example.com)",
  "status_pill": "MPG: X · STEP 1.00 mm · HOLD LB",
  "close_modal": false,
  "left_elements": [ ... ],
  "elements": [ ... ]
}
```

- When `left_elements` is non-empty, `rslaser-ui` renders a 2-column split pane (`left_elements` on the left ~42%, `elements` on the right ~58%). When empty/omitted, renders single-column `elements`.
- When `close_modal` is `true` in an `on_ui_event` response (e.g. after `"Add to Nesting"`), `rslaser-ui` closes the active plugin modal cleanly.

### Supported `UiElementJson` objects inside `left_elements` and `elements`
Each element is a tagged JSON object (backward-compatible with `box_maker`'s `{"heading": ...}`, `{"paragraph": ...}`, `{"form_field": ...}`, `{"action_button": ...}`, `{"table": ...}`, `{"progress": ...}`, `"separator"`):

1. `{"heading": "String"}`
2. `{"paragraph": "String"}`
3. `"separator"` or `{"separator": null}`
4. `{"progress": {"message": "...", "fraction": 0.5, "cancellable": false}}`
5. `{"badge": {"tone": "safe|info|warn|danger", "label": "CLEAN LARGEST-AREA FACE", "detail": "0 center marks / extra features"}}`
6. `{"form_field": {"id": "access_key", "label": "Access Key", "kind": {"text": ""}|{"secret": ""}|{"number": 1.0}|{"toggle": true}|{"choice": ["A","B"]}, "value": "...", "enabled": true}}`
7. `{"action_button": {"id": "sign_in", "label": "Sign In & Connect", "enabled": true, "primary": true, "danger": false}}`
8. `{"button_row": [{"id": "axis_x", "label": "X", "enabled": true, "primary": true, "danger": false}, ...]}`
9. `{"table": {"id": "parts_table", "columns": [{"id": "name", "label": "Name", "priority": "primary", "width_px": null}], "rows": [{"id": "P1", "cells": ["Plate", "Aluminum"], "selected": true}], "total_rows": 1, "empty_text": "No items", "row_selectable": true}}`
10. `{"vector_preview": {"id": "cut_preview", "contours": [ContourDto...], "width_mm": 100.0, "height_mm": 60.0, "hole_count": 1, "badge": "Largest planar face · 0 extra features", "caption": "100.0 × 60.0 mm · 3.0 mm"}}`
    where `ContourDto` is `{"closed": true, "segments": [{"line": {"start": {"x":0,"y":0}, "end": {"x":10,"y":0}}} | {"arc": {"start": {"x":...,"y":...}, "end": {"x":...,"y":...}, "center": {"x":...,"y":...}, "cw": false}}]}`
11. `{"xy_pad_gauge": {"id": "left_stick", "label": "Left Stick", "x": 0.0, "y": 0.0, "inner_deadzone": 0.18, "outer_saturation": 0.95, "curved_output": 0.0, "dpad": [0, 0], "status": "NEUTRAL"}}`
12. `{"image_png_base64": {"id": "shaded_thumb", "data_b64": "...", "caption": "3D Shaded View"}}`

### UI Events sent from Host -> Add-on (`on-ui-event(workspace_id, event_json)`)
- Button click: `{"type": "button", "id": "<button_id>", "values": {"<field_id>": <val>, ...}}`
- Form field change (immediate on toggle/choice, or committed text/number): `{"type": "change", "field": "<field_id>", "value": <val>, "values": {...}}`
- Table row click (`row_selectable == true`): `{"type": "row_select", "table_id": "<table_id>", "row_id": "<row_id>", "values": {...}}`

---

## 4. Special Host Hooks for Wasm Guests (Zero WIT Breaking Changes)

1. **Current Unix Timestamp (for RFC-2822 UTC HMAC-SHA256 `Date` header without WASI)**:
   - `host-config.get-setting("__host.now_unix_secs")` returns current UTC epoch seconds as JSON number string (e.g. `"1766444700"`).
2. **Adding Clean Parts directly to Nesting vs Main Document via `host-document.apply-parts-json(label, parts_json)`**:
   - Requires `permissions.document = true` and `!job_active`.
   - If `parts_json` is a JSON object `{"target": "nest", "name": "Plate", "quantity": 2, "allow_rotations": true, "parts": [PartDto...]}`, `PluginManager` queues a `PluginHostEffect::AddNestPart { name, parts, quantity, allow_rotations }` consumed by `rslaser-ui` (or CLI) into `NestJob` + `run_nesting()`!
   - If `parts_json` is `[PartDto...]` or `{"target": "document", "parts": [PartDto...]}`, `PluginManager` queues `PluginHostEffect::ApplyDocumentParts { label, parts }`.

---

## 5. `native-ipc` Stdio JSONL Protocol (Host <-> `rslaser-gamepad-addon`)

Line-delimited JSON (`\n`-terminated UTF-8) over child `stdin` (Host -> Addon) and `stdout` (Addon -> Host). Child `stderr` is for diagnostics only.

### Host -> Addon (`stdin`)
- `{"op": "init", "plugin_id": "gamepad", "settings": {"plugin.gamepad.config": ...}}`
- `{"op": "describe", "req_id": 1}`
- `{"op": "activate", "req_id": 2}`
- `{"op": "render_workspace", "req_id": 3, "workspace_id": "ws_gamepad", "state_json": "{}"}`
- `{"op": "ui_event", "req_id": 4, "workspace_id": "ws_gamepad", "event_json": "{...}"}`
- `{"op": "invoke_command", "req_id": 5, "cmd_id": "plugin.gamepad.estop", "args_json": "{}"}`
- `{"op": "machine_status", "connected": true, "faulted": false, "armed": false, "homed": true, "require_homed": false, "job_busy": false, "red_light_on": false}`
- `{"op": "shutdown"}`

### Addon -> Host (`stdout`)
- Response to `req_id`:
  - `{"op": "response", "req_id": 1, "ok": true, "metadata": { "id": "gamepad", "name": "Gamepad MPG Pendant", "version": "0.1.0", "api_version": "3.0.0", "summary": "...", "commands": [...], "workspaces": [{"id": "ws_gamepad", "title": "MPG Pendant…", "icon": null, "order": 50, "min_mode": "operator", "slot": "machine.pendant", "description": "..."}] }}`
  - `{"op": "response", "req_id": 3, "ok": true, "result_json": "<RichUiPanelSpec JSON>"}`
  - `{"op": "response", "req_id": 4, "ok": false, "error": "..."}`
- Asynchronous push events from Addon -> Host (no `req_id`):
  - `{"op": "panel_push", "workspace_id": "ws_gamepad", "panel": <RichUiPanelSpec object>}` (throttled ~15-20 Hz when state changes, updating `status_pill` & `xy_pad_gauge`)
  - `{"op": "save_setting", "key": "plugin.gamepad.config", "value": {...}}` (enforced `plugin.<id>.*` by host!)
  - `{"op": "pendant_cmd", "cmd": ...}` (enforced `permissions.pendant == true` & zero-emission by host!):
    - `{"kind": "jog_start", "axis": "X"|"Y"|"Z"|"W", "direction": 1|-1, "fast": false}`
    - `{"kind": "jog_stop", "axis": "X"|"Y"|"Z"|"W"|null}`
    - `{"kind": "jog_keepalive"}`
    - `{"kind": "jog_step", "axis": "X"|"Y"|"Z"|"W", "direction": 1|-1, "step_mm": 1.0, "fast": false}`
    - `{"kind": "emergency_stop", "reason": "gamepad MPG E-Stop"}`
    - `{"kind": "pause_job"}`
    - `{"kind": "set_red_light", "on": true}`
    - `{"kind": "home_xy"}`
  - `{"op": "heartbeat", "ts_ms": 12345}` (host auto-halts `jog_stop(None)` if active jog loses addon heartbeat or child process exits!)
