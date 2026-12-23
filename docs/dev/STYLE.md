# Design system

`rslaser/ui/style.py` holds the tokens and a helper for every rule of the UI, so code follows
the rules by calling the helper instead of remembering them. `tests/test_style_lint.py` and
`tests/test_ui_consistency.py` keep the code on them. Layout rules that depend on the space a panel gets are in
[Responsive layout](RESPONSIVE.md); platform rules are in [Native platform](NATIVE.md).

Three principles:

1. **Native first.** Standard widgets (buttons, inputs, tabs, lists, dialogs) are drawn by the
   platform's style with its palette. Only the app's own domain widgets get style sheets: STOP,
   the run bar, the state banner and chips, the canvas and its overlays, the Run screen.
2. **Content and space decide the layout**, never a screen size.
3. **One way per thing**: one button factory, one form row, one section header, one jog pad,
   one run-button set, one word per concept.

## Tokens

| Token | Value | Use |
|---|---|---|
| `SP0`..`SP5` | 0, 4, 8, 16, 24, 32 px | spacing on an 8 px grid; `style.margins(w, "panel" / "dialog" / "dense" / "dock" / "tight" / "none")` |
| `ICON_S`, `ICON_M`, `ICON_L` | 16, 20, 28 px | menus and inline / toolbars and buttons / touch, rail, Run screen |
| `TARGET`, `TARGET_TOUCH`, `TARGET_RUN` | 32, 44, 56 px | the control sizes `mouse` / `touch` / `run` (`style.SIZES`, see "Two control heights"; STOP wider) |

`responsive.TARGET` / `TARGET_MIN`, `safety_ui.MIN_TARGET`, `workspaces.TOUCH` / `TOUCH_MIN` and
`wizards.common.MIN_TARGET` are these constants.

**Type scale** (`style.font(role)`, `style.set_font(widget, role)`): sizes are ratios of the
platform font (SF 13 pt on macOS, Segoe UI 9 pt on Windows, the desktop font on Linux), never an
absolute `pt`, because a macOS point is about 25 % smaller than a Windows or Linux one and
because a user who enlarges the system font should get a larger UI.

| Role | Size | Weight |
|---|---|---|
| `caption` | 0.85× | regular, muted colour (`style.caption()`) |
| `body` | 1.0× | regular |
| `label_strong` | 1.0× | semibold |
| `title` | 1.25× | semibold |
| `display` | 1.6× | bold |
| `display_run` | 2.0× | bold (the Run screen's state) |

**Case:** sentence case everywhere. Capitals only for the state pill words (READY, ARMED,
FAULT...) and STOP. `style.menu_text()` gives Title Case for macOS menus only.

**Colour roles** (`style.color(role)`, `style.css(role)`): every theme in
`rslaser/ui/shell/theme.py` defines `danger`, `warning`, `info`, `success`, each with a `*_fill`
and an `on_*` text colour (at least 4.5:1, checked by `tests/test_style.py`), plus `muted`,
`text`, `border` and the palette tokens. `danger_fill` (STOP) is the same in every theme.
The machine and laser states have their own tokens per theme, `STATE_TOKENS` in
`rslaser/ui/shell/theme.py` (`style.state_colors(kind)`, `rslaser.ui.safety_ui.COLORS`), in the
ISA-101 manner: the normal states (OFFLINE, NOT HOMED, READY, RUNNING, HOMING, MOVING, HOLD,
DISARMED, DRY-RUN) are neutral greys and slates (RUNNING, HOMING and MOVING the dark slate of
motion); ARMED is the amber hazard colour; ALARM and E-STOP red; FAULT dark red; SIMULATOR is a
violet mode marker (never red, amber or grey). STOP is the only red control. Every text reads at 4.5:1 on its fill in the light, dark and
high-contrast themes (`tests/test_state_display.py`). The states are one vocabulary on two named
axes, Machine and Laser (`rslaser/ui/state_display.py`): the banner, the chips, the run bar's
pill and the Run screen draw them with `StateBadge` (an SVG icon, the axis name and the word),
never by colour alone. Red and amber are reserved: red for alarm, STOP and emission, amber for
hazard (ARMED, a tripped interlock); a configuration notice ("Interlocks: 4 not configured")
is neutral, and the canvas head marker and cut track are not red.

**Icons** are the vendored SVG set (`rslaser/ui/icons.py`), never a font glyph ("▶", "⚠", "✓"
take the platform font's shape, a colour emoji on Windows; `tests/test_glyph_icons.py`). A
tinted icon names a colour role, `icons.icon("alert-triangle", "warning")`, looked up when the
icon is painted, so it follows a live theme switch; a step's or a check's result is
`icons.status_icon(status)` beside its word. A status line or a notice that is a warning is a
`style.IconLabel` (the icon before its text, indenting every line): `style.set_status(label,
style.warning_text(text))`; a plain text clears the icon. Disabled text reads at 3.5:1 or more on the window
and on a button; in high contrast push buttons have a border-coloured edge.

A domain widget's style sheet is built from roles with `style.styled(widget, build)`, which
rebuilds it when the theme changes; `style.chip(label, role)` is a notice chip.

## Buttons

| Kind | Helper | When |
|---|---|---|
| Primary | `style.primary_button(text)` | the one action a dialog or card exists for |
| Secondary | `style.button(text)` | everything else |
| Danger | `style.danger_button(text)` | Delete, Reset, Disarm (text in the danger colour; STOP is the only filled red button, and the wizard's Abort, which stops the machine like STOP) |
| Tool | `style.tool_button(text, icon)` | icon only, in toolbars and dense rows; the text is the accessible name and the tooltip |
| Run | `style.run_button(kind, tr)` | Start, Hold/Continue, STOP, Frame, Dry run, Arm laser: the run bar and the Run screen |

### Two control heights

Every push button gets its height from `style.button(text, size=...)` (or
`style.control_size(widget, size)` for a button made elsewhere, `style.size_buttons(box, size)`
for a `QDialogButtonBox`, also for the buttons added to it later):

| Size | Height | Where |
|---|---|---|
| `mouse` (default) | `TARGET` 32 px | at the PC: Design and Process panels and docks, dialogs, Settings, Safety I/O, diagnostics |
| `touch` | `TARGET_TOUCH` 44 px | at the machine: the Control dock (Mark / Return, Follow, Gas, Shutter, Red light, Simulate, Backward / Forward: they move the machine or switch an output), the jog pad, the Run, Nest, Orders, Report and Machine workspaces and their dialogs, the wizards, the plugin manager |
| `run` | `TARGET_RUN` 56 px | the run controls only (`style.run_button`) |

One size per row and per panel. A push button is never made with `QPushButton(` outside
`style.py`: `tests/test_ui_consistency.py` counts the files not migrated yet (their counts may
only go down) and checks the Control dock, the Process and the Orders workspaces at run time.

A button gets an icon if and only if every button of its group has one and the icons differ;
inside a text row every button is text. Buttons in a row are equal width (a choice set) or
content width aligned to the trailing edge (dialog actions), never a mix
(`style.button_row`). Dialog actions always come from `QDialogButtonBox`.

A disabled control says why: `style.set_enabled(widget, ok, reason)` puts the reason in its
tooltip and restores the normal tooltip when it is enabled again.

## Forms, sections, dialogs, tables

* `style.form(parent)` is a `QFormLayout` (`style.Form`) with the platform's label alignment,
  SP2 rows, and labels that move above their fields when the form is narrower than its widest
  label plus field.
* `style.form_row(form, label, field, unit_kind=..., hint=..., disabled_reason=...)`: the unit
  is in the field's suffix (`units_qt.QuantitySpinBox`), never also in the label; the label
  takes the platform's colon (Windows, Linux) or none (macOS).
* `style.section(title)`: a `label_strong` heading and an inset body, no group-box frame.
* `style.Dialog` / `style.dialog(...)`: the one dialog frame: window title, optional heading and
  explanation, the body (`dialog.body`, `dialog.form()`), a `QDialogButtonBox` in the platform's
  order, SP3 margins, size from the content, a window-modal sheet on macOS.
* `style.table(columns, empty=...)`: a stretched key column that elides, the others hidden by
  priority when narrow, and the table recipe below.

## Sections, tabs, tables: one way each

* **Section header**: `style.section(title)` (or the Control dock's and the forms'
  `CollapsibleSection`): a `label_strong` heading, no frame, the body inset by SP2. A section
  that folds has the arrow before its title and looks the same open or folded (its header is
  never drawn as a pressed button; the checked state stays for the keyboard and screen readers).
  No `QGroupBox` in the UI.
* **Tabs**, two looks, `style.tabs(widget, kind)` wraps the constructor:
  `workspace` for a workspace's main views (Run's Live view / Queue, Process's Drawing /
  Library, Nest / Orders, Report): touch-height tabs, at least two touch targets wide, the selected one bold on the field colour with a bar in the
  highlight colour (`style.touch_tab_qss()`, palette roles only); `dock` (the default) for docks,
  monitors and dialogs: the platform's own tabs in document mode.
* **Tables**: every table and tree goes through `style.table` or
  `style.table_look(view, numeric=..., empty=...)`: headers left-aligned in sentence case; a
  numeric column right-aligned, header included, with the unit in the header; one row height
  (`ROW_RATIO` = 1.8 font heights); zebra rows only above `ZEBRA_COLUMNS` (6) columns; an
  empty-state line (`empty`, `style.set_empty_text` on a language switch) while there are no
  rows. A table operated at the machine by touch (the Run queue) keeps rows of at least
  `TARGET_TOUCH`. A tree whose values sit in their own column caps its stretched label column at
  the widest label (`ColumnFitter(cap=...)`, Machine › Setup), so a value stays next to its name.

`tests/test_ui_consistency.py` checks that every `QTabWidget(` / `QTabBar(`, table, tree and
`QDialogButtonBox(` is wrapped by its helper on the same line, and that no `QGroupBox(` is made.

## The jog pad and the run controls

`rslaser/ui/jogpad.py` is the one jog pad of the Run Control dock, the Machine workspace and the
wizards: the original's cross (Y+ top, X− left, X+ right, Y− bottom, Z+/Z− in a column on the
right), every cell the same touch square with its icon and axis, **Go to origin** (program zero)
in the centre where the page has no other Go-to-origin control, **Home** (the reference
switches) only in its own row below, one step choice (Continuous · 0.1 · 1 · 10 mm, inch steps
in imperial) and Fast, hold-to-jog with the dead-man.

The run bar and the Run screen build their controls with `style.run_button`, and their enable
rules and reasons come from `run_rules.run_enabled` (Qt-free; re-exported by `safety_ui`).

## The lint

`tests/test_style_lint.py` scans `rslaser/ui` and the bundled plugin UI for colour literals
(outside `shell/theme.py`, `style.py` and the safety colour table between the
`# style-lint: colour table` and `# style-lint: end` comments), absolute font sizes, and literal
layout margins and spacings other than 0. Files not migrated yet are in its `ALLOWLIST` with
their counts, which may only go down.
