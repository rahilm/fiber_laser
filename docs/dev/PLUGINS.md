# Writing an rslaser plugin

A plugin adds commands, panels and settings to the application through one object, the
`PluginContext` (`rslaser/services/plugins.py`).  The eight built-in feature modules
(`rslaser/ui/ext_*.py`) are plugins written against the same API, so they are the largest
examples; `examples/rslaser_hello/` is the smallest.

The **normative rules** for a third-party plugin (packaging, the manifest `rslaser-plugin.toml`,
plugin API 2, permissions, repositories, what the Plugin manager verifies) are in
[PLUGIN_STANDARD.md](PLUGIN_STANDARD.md); this guide is the how-to.

## 1. Shape of a plugin

A plugin is a module, or any object, with `register(ctx)`:

```python
from rslaser.services.config import Setting

PLUGIN_API = 2                     # the API version the plugin was written for

def register(ctx):
    s = ctx.settings_schema([Setting("size", "float", 10.0, unit="mm", min=0.1, max=1000.0)])
    ctx.register_command("hello.square", lambda: add_square(ctx, s["size"]), label="Square")
    ctx.add_ribbon_tab("Hello", ["hello.square"])
    return None                    # anything; the app keeps it as window.extension("hello")
```

`register` runs once while the main window starts.  If it raises, everything it registered is
removed again and the reason is shown in the log panel (nothing is silently skipped).

## 2. Making it discoverable

Declare an entry point in the group `rslaser.plugins` of your package:

```toml
[project.entry-points."rslaser.plugins"]
hello = "rslaser_hello:plugin"      # module, or module:object with register(ctx)
```

Next to the entry point the package ships its manifest, `<package>/rslaser-plugin.toml`
(package data; [PLUGIN_STANDARD.md §2](PLUGIN_STANDARD.md#2-the-manifest-rslaser-plugintoml)):
id, version, entry point, the API and application ranges and the permissions it uses.  The
application reads it from the installed distribution without importing the plugin.

`pip install -e examples/rslaser_hello` installs the example for development; users install
wheels with the **Plugin manager** (Options+ > Plugins, or `rslaser plugin install`), which
verifies them first ([PLUGIN_STANDARD.md §7](PLUGIN_STANDARD.md#7-installation-what-the-manager-checks-and-does)).  The application loads its
built-in plugins (`rslaser.ui.mainwindow.EXTENSIONS`) first.  Installed entry points are
**listed but not loaded** until a service engineer enables them in **Options+ > Plugins**
(Service mode; see [§6](#6-trust-model)); the enabled ones load at the next start, sorted by
name, after the safety UI exists (`MainWindow(..., entry_points=True)`).  An entry point whose
name is already taken is ignored with a log line.

## 3. The context

| Call | What it does |
|---|---|
| `ctx.register_command(id, handler, label="", checkable=False, min_mode="", workspace="")` | binds a command id.  `min_mode` (`"operator"` / `"engineer"` / `"service"`) is the lowest user mode that may run it (default: the policy table of `rslaser.services.usermodes.default_min_mode`); `workspace` the workspace it belongs to in the palette and the shortcut sheet.  A ribbon command keeps its button; a new id gets an action labelled `label` (a lang key or text).  A checkable command's handler receives the checked state.  **A second registration of an id raises `DuplicateCommandError`**; there is no override.  A handler that raises is logged and recorded (`tools/command_coverage.py` reports it); the app keeps running |
| `ctx.edit(fn, label, parts=None)` | runs `fn(document)` as one undoable transaction and refreshes the views.  `parts` is the scope: the parts `fn` changes in place (default all; `()` when `fn` only adds, removes or reorders parts or changes `layers` / `extra`).  The smaller the scope, the cheaper the undo step.  If `fn` raises, the scope is restored and nothing is recorded |
| `ctx.replace_document(doc, label)` | makes `doc` the open document (undoable) |
| `ctx.on_controller_changed(fn)` | `fn(controller)` after the machine controller was replaced (re-attach signals, hooks) |
| `ctx.on_mode_changed(fn)` | `fn(mode)` when the canvas mode changes (view.* commands, Esc) |
| `ctx.on_document_changed(fn)` | `fn(kind)` after an edit, undo, redo or a new document |
| `ctx.on("document_imported", fn)` | `fn(path, document)` after File > Open or Import read a drawing (DXF, SVG, G-code, chf); the built-in Orders plugin runs the import review from it ([import.md](../user/import.md)) |
| `ctx.on_plan(fn)` | `fn(planned_job)` when a new PlannedJob is ready (preview = what Start cuts) |
| `ctx.on_close(fn)` | before the window closes (save state, close devices) |
| `ctx.provide(name, fn)` | a single-slot provider; e.g. `"nudge"` takes over the arrow keys.  A second provider raises.  Used today: `dxf.mode` (ext_options), `machine.monitor_host` (ext_machine: `fn(key, factory)` shows a device monitor as a panel of the Machine workspace), `queue` / `queue_runner` / `remnants` / `intake` (run: the job queue, its runner, the remnant store, the jobs waiting for approval, `rslaser.services.intake`), `ledger` (report), `orders.load_group` (orders: `fn(key, replace=None)` loads one material × thickness group of the order book into the Nest workspace; the `orders.to_nest` command uses the group selected in the Orders workspace), `automation.server` (ext_automation, None while off), `practice.active` (ext_practice: `fn() -> bool`, a practice lesson runs; its jobs are recorded as source `practice`, `rslaser.services.runsource`); read when present: `user_mode` (`fn() -> "operator" / "engineer" / "service"`), `workspace.show` (`fn(name)`, the shell's switcher) |
| `ctx.add_dock(widget, title, area="right")` | a dock widget (`left` / `right` / `bottom` / `top`) |
| `ctx.add_ribbon_tab(title, command_ids)` | a ribbon tab with one button per command |
| `ctx.add_workspace(name, widget, title, **options)` | a task workspace in the shell's rail, or the content of a built-in slot (§5); kept in `window.workspaces` too |
| `ctx.show_workspace(id)`, `ctx.user_mode` | switch workspace (`"run"`, `"<plugin>.<name>"`); the current user mode |
| `ctx.on_workspace_changed(fn)`, `ctx.on_user_mode_changed(fn)` | `fn(workspace_id)` / `fn(mode)` after the shell switched |
| `ctx.settings_schema([Setting, ...])` | typed, validated, persisted settings stored as `plugin.<name>.<key>` in the ConfigService; returns a dict-like `PluginSettings` |
| `ctx.register_project_section(name, get, set)` | the plugin's job data in the `.rsz` project and its autosave ([project-format.md](project-format.md#plugin-sections)); a plugin that is not built in names the section after itself (`<id>` or `<id>.<part>`) and needs `document`; False when the application has no project support |
| `ctx.document`, `ctx.docs`, `ctx.config`, `ctx.jobs`, `ctx.commands`, `ctx.controller`, `ctx.tr`, `ctx.log(msg)` | the services; `ctx.window` is the Qt parent for dialogs.  For a plugin that is not built in, `ctx.config` is a view of the ConfigService that reads every value (as copies) and writes only `plugin.<name>.*` (`ProtectedSettingError`, audited, otherwise), and `ctx.controller` needs machine authority (§6) |

**Plugin API 2** (`PLUGIN_API = 2`; the contract is
[PLUGIN_STANDARD.md §4](PLUGIN_STANDARD.md#4-plugin-api-2)):

| Call | What it does |
|---|---|
| `ctx.manifest`, `ctx.permissions`, `ctx.icon` | the parsed manifest, the frozen permissions, the manifest icon's path |
| `ctx.data_dir` | the plugin's own writable directory `<data dir>/plugins/data/<id>/` |
| `ctx.http.get(url, params=, headers=, timeout=, max_bytes=, auth=)`, `ctx.http.post(url, json=, data=, ...)` | https to the hosts of `permissions.network` (and hosts granted in the Plugin manager); checked redirects, a size cap, retries with `Retry-After`; list values in `params` repeat the key |
| `ctx.secrets.get/set/delete(key)` | credentials in the keyring or a 0600 file, namespaced to the plugin (needs `secrets`) |
| `ctx.run_in_background(fn, on_done=, on_error=, on_progress=)` | `fn` (or `fn(progress=report)`) on a worker; the callbacks on the GUI thread, progress coalesced |
| `ctx.services.orders`, `.orders_load_group`, `.technology`, `.queue`, `.intake`, `.config` | the window's public services (orders / queue need their permission) |
| `ctx.show_message(text, level)` | a status-bar message |

A plugin with a manifest gets `PermissionError` when it uses an API it did not declare
(`document` for `ctx.edit`, `machine` for `ctx.controller`, ...).  Without a manifest a plugin is
*legacy*: API 1 only.

Data that belongs to the job (a technology assignment, queue entries, a plugin's own state) is
saved in the `.rsz` project and its autosave when the plugin registers a section:
`ctx.register_project_section(name, get, set)`; see
[project-format.md](project-format.md#plugin-sections).  Keep typed data in the model's typed
fields, not in new `extra` keys (`extra` is for opaque round-trip data, `model.EXTRA_KEYS`).

Rules:

* Change the document only inside `ctx.edit` / `ctx.replace_document`.  Never call the window's
  private methods (`_snapshot`, `_refresh`, `_edit`) and never replace window methods.
* Keep the logic Qt-free in a module of its own (as `rslaser.ops.cam` for ext_cam) and test it
  without a display; the plugin module holds the dialogs.
* Long work belongs in a worker; use `ctx.jobs` for anything that compiles a job, and run a cut
  only through `window.run_job(mode)` so it is the planned job.

**Trust.** A plugin is trusted code with machine authority: it runs in the application process
and Python cannot sandbox it ([SAFETY.md §3a](../SAFETY.md#3a-plugin-trust-boundary)).
`ctx.controller` is a read-only view of the controller (the `MachineAPI` members only): no
supervisor, no transport, no writable safety setting; a plugin that is not built in gets it only
with the machine-authority grant. `ctx.controller.arm(reason)`, `reset_fault()`,
`operator_action()`, `heartbeat_hold()` and `configure_safety()` are audited under
`plugin:<name>` and are refused unless the operator's plugin policy allows them. `ctx.replace_document` is refused while a job is
active (running, paused or kept at a breakpoint).

## 4. Testing

```python
from rslaser.services.plugins import PluginInfo, register_plugin

def test_hello(fake_host):          # see tests/test_services_plugins.py: FakeHost is Qt-free
    ctx, ext = register_plugin(fake_host, PluginInfo("hello", "rslaser_hello:plugin"))
    fake_host.commands.run("hello.grid")
    assert fake_host.docs.document.parts
    fake_host.docs.undo()
```

For the real application wiring, `tests/wiring.py:real_window()` builds the main window with
every built-in plugin, as the application does.  `python tools/command_coverage.py` triggers
every command headlessly and must report 0 unimplemented / 0 raising / 0 duplicates.

## 5. Workspaces (Wave 3 shell)

The shell (`rslaser/ui/shell/`, user docs: [docs/user/shell.md](../user/shell.md)) has a rail
with six built-in **slots**: `design` (Ctrl+1, the canvas, default), `process` (Ctrl+2),
`nest` (Ctrl+3), `run` (Ctrl+4), `report` (Ctrl+5) and `machine` (Ctrl+6).  Until a plugin fills
a slot it shows a placeholder with the task's classic commands.

```python
def register(ctx):
    panel = ProcessPanel(ctx)                      # any QWidget
    ctx.add_workspace("process", panel, "Process", # fills the Process slot (slot rule below)
                      canvas=True,                 # show the shared canvas, panel to its right
                      toolbar=["craft.lead", "craft.kerf", "-", "sort.run"],
                      docks=["lp0", "mf124"])      # docks shown while it is active
    ctx.add_workspace("techdb", TechDb(ctx), "Technology", icon="database-import",
                      order=25, min_mode="engineer", description="Material x thickness x gas")
```

Options (all optional; `rslaser.services.workspaces.WorkspaceSpec`):

| option | meaning |
|---|---|
| `icon` | Tabler icon name (`rslaser/ui/resources/icons/tabler/*.svg`) |
| `order` | rail position (slots 10..60; default 100) |
| `shortcut` | key sequence; plugins get the first free of Ctrl+7..9 |
| `min_mode` | lowest user mode that sees it (`operator`, `engineer` (default), `service`) |
| `canvas` | `True`: the page shows the shared canvas; `widget` goes into a side panel |
| `toolbar` | command ids of the slim workspace toolbar (`"-"` = separator), at most ~15 |
| `docks` | dock object names shown while active (`lp0` layers/parts, `mf141` run control, `mf124` log, `mf460` nest; your own `ctx.add_dock(..., key=...)`); a dock that some workspace lists but the active one does not is hidden, docks no workspace lists are left alone; `()` = no docks |
| `exclusive` | `True`: no docked panel shares the window while it is active (the docks come back on leaving), for a full-width workspace; the run bar (STOP / Hold / Start) is not a dock and stays |
| `description` | one line for the rail tooltip and the placeholder |
| `slot` | the slot to fill, when `name`/`title` do not say it |

**Slot rule.**  A workspace whose `slot`, `name` or `title` equals a slot id (case-insensitive:
`"process"`, `"Run"`) fills that slot: the placeholder goes, the rail keeps one button.  The
first contribution decides the page (canvas or not, toolbar, docks; options it leaves out keep
the slot's); a second contribution to the same slot becomes a tab of the page.  Every other
workspace gets a rail button of its own.  The id is always `"<plugin>.<name>"`, and the
three-argument call of Wave 2 (`ctx.add_workspace(name, widget, title)`) keeps working: a host
without the shell (the Qt-free `FakeHost` of the tests) receives `host_add_workspace(id, widget,
title)` and the options are dropped.

**User modes.**  `ctx.user_mode` is `operator`, `engineer` or `service`.  Commands are disabled
(and hidden from the palette) below their `min_mode`; workspaces are hidden from the rail.  A run
UI for operators should use only commands whose minimum mode is `operator` (`run.*`,
`machine.home*`, `file.open`, `card.*` alarms/resume ...) or declare its own commands with
`min_mode="operator"`.  Never use the user mode as a safety interlock: arming, pre-flight and
the supervisor are independent of it (docs/SAFETY.md).

**Run controls.**  The shell registers `run.start` (F5), `run.frame` (F6), `run.dry_run`
(Shift+F6), `run.hold`, `run.stop` (F12), `run.arm`, `run.simulate`; they call the safety UI
(`window.safety_ui.start()` ...), so a Run workspace can put them on its own buttons with
`QToolButton.setDefaultAction(window.ribbon.actions["run.start"])` and get the pre-flight check,
the arming dialog and the keys for free.  The keys of `run.start`, `run.frame` and
`run.dry_run` act only on the Run workspace (`rslaser/ui/shell/motion_keys.py`); a trigger
from a menu, a button or the palette is not gated.  The persistent run bar stays at the bottom of every
workspace; do not build a second one.

**Switching and the mode.**  `ctx.show_workspace(id)` switches (a slot name such as `"run"`, or
`"<plugin>.<name>"`; ids as in `window.workspaces`, `"run.run"`, `"ext_machine.machine"` ...,
resolve to their slot); `ctx.user_mode` is the mode.  The built-ins reach the same through the
providers `workspace.show` and `user_mode`.  A contributed page sits in a scroll area, so its
minimum size never makes the main window larger than 1280 × 800.

**What the plugin API does not cover yet.**  `ctx.window` is the main window itself.  The
built-in extensions (`rslaser/ui/ext_*.py`) do not use it: they get
`rslaser.ui.extension_context.ExtensionContext`, a subclass of the context with typed, named
access to the parts of the window they need (the canvas, the safety UI, the log panel, the
shell, the start interlock registration `add_start_guard`, `run_job`, the settings dialog, the
window as a Qt `parent` ...), read when used, so a misspelt name is an error rather than a
silent `None` (`tests/test_extension_context.py` checks that no `ext_*` module uses
`ctx.window`, keeps the window, or probes it with `getattr` / `hasattr`).  That subclass is
the application's own and is not part of the plugin API.  A plugin that is not built in needs
`ctx.window` only as the Qt parent of its dialogs.  The project's own plugin
(`plugins/rslaser-onshape`) uses no `ctx.window` at all (`tests/test_plugin_public_api.py`),
and `tests/test_plugin_api_contract.py` checks that every `ctx.` member named in this file
exists.  These needs have no `ctx` route today; a plugin that has them reaches into the window
and gets no compatibility promise:

| Need | Route today (window, no promise) | Why there is no `ctx` route yet |
|---|---|---|
| Put Start / Frame / Dry run on a plugin's own buttons | `QToolButton.setDefaultAction(window.ribbon.actions["run.start"])` | the run bar and the Run workspace already carry them; a second run UI is discouraged (above) |
| Start a cut from plugin code | `window.run_job(mode)` (pre-flight, the planned job, the arming question) | a plugin starting cuts is a safety decision that has not been made: there is no permission for it, and `machine` covers the controller only |
| Another plugin's object (an extension) | `window.extension(name)` | its public parts are offered one by one: `ctx.services`, `ctx.register_project_section` |
| Read a provider of the core (`project.current`, `queue_runner`, `practice.active` ...) | `window.hooks.provider(name)` | only the ones `ctx.services` names are public |
| The Safety UI (`window.safety_ui`: readiness, the job lock) | `window.safety_ui` | `ctx.replace_document` already refuses while a job runs; nothing else needs it so far |

Everything a plugin may rely on is in the tables of §3 and in
[PLUGIN_STANDARD.md §4](PLUGIN_STANDARD.md#4-plugin-api-2).

**Testing.**  `tests/wiring.py:real_window(user_mode="service")` (the default) enables every
command; pass `user_mode="operator"` to test an operator screen.  `window.show_workspace(id)`
switches; `window.shell.host.pages[id]` is the page.

## 6. Trust model

The plugin standard's security model and its limits:
[PLUGIN_STANDARD.md §5](PLUGIN_STANDARD.md#5-permissions-and-the-security-model).

**A plugin is trusted code.**  It runs inside the rslaser process with the user's operating-system
privileges and the machine's authority: it can read and write the user's files, open network
connections, start processes, and call everything the application can call, including the
motion controller.  Nothing sandboxes it, and Python cannot: a plugin can import any module,
replace functions, or reach objects through the garbage collector.  Install and enable a plugin
only when you would run its author's program on the machine's PC.

**What the application does about it:**

| Protection | What it gives | What it does not |
|---|---|---|
| Opt-in loading | Entry-point plugins are discovered and listed (Options+ > Plugins, with their entry point, package, permissions and status) but imported only when the allowlist `plugins.allowlist` in `config.json` names them **with the same target** (`module:attr`) and, for a plugin with a manifest, with the permissions accepted then (`plugins.accepted`).  Enabling needs Service mode and a confirmation listing the permissions, is audited (`plugin_allowlist`), and applies at the next start.  A package that points its name at other code, or declares other permissions, shows as `changed` and is not loaded until it is enabled again. | The sha256 / RECORD checks of the Plugin manager prove a download is the one the index lists, not who wrote it (no signatures); anyone who can write to the plugin site directory, the Python environment or `config.json` can change what runs. |
| Verified installs | The Plugin manager installs only pure wheels whose hash matches the index, whose `RECORD` hashes every file, whose manifest matches the index and the entry point, that are in the `api` / `rslaser` ranges, whose dependencies are present and whose modules collide with nothing; every install, update, removal and refusal is audited ([PLUGIN_STANDARD.md §7](PLUGIN_STANDARD.md#7-installation-what-the-manager-checks-and-does)). | Code is still code: verification is about integrity and compatibility, not intent. |
| Declared permissions | The manifest's `[permissions]` are shown before install and enable and enforced on the application's own APIs (http hosts, secrets, the controller, the document, orders, queue). | Not a sandbox: plugin code can import `socket`, `subprocess` or reach `ctx.window`. |
| Grants only from the operator | The grants (`plugins.allowlist`, `plugins.authority`, `plugins.accepted`, `plugins.network`) change only in the Plugin manager / Options+ > Plugins.  A plugin's `ctx.config`, `ctx.services.config` and settings write only `plugin.<name>.*`; a write to a grant, a `safety.*` value or another plugin's settings raises `ProtectedSettingError` and is audited (`plugin_refused`); values read through it are copies.  `on_controller_changed` hands the plugin what `ctx.controller` would (the view, or None). | `ctx.window` is the main window itself: its `config` and `ctl` attributes are the real ConfigService and controller, outside these checks (the rules below forbid using them).  Plugin code can also import `rslaser.services.plugin_manager` or edit `config.json`. |
| Load order | Enabled plugins load after the safety UI (state banner, run bar, Stop / Hold keys, pre-flight dialog) exists; every load is audited (`plugin_loaded`). | A plugin can still change the window afterwards. |
| Reserved commands | A plugin that is not built in cannot register `run.*`, `shell.*` or `workspace.*` command ids (`ReservedCommandError`): it can neither take over Stop / Hold / Arm nor make start-up fail by pre-claiming them.  A failing plugin is rolled back and logged. | Other commands are first come, first served (a duplicate raises). |
| The safety guard | Every request to the card goes through the supervisor's command policy (docs/SAFETY.md §3): emission while disarmed is refused, halts always pass, the interlocks and the watchdog work as for the core. | It prevents **accidents** (a plugin that forgets to arm, a bug that writes a laser word while disarmed); it does not stop a **hostile** plugin, which can reach the transport or the guard's configuration through Python. |
| Plugin view and policy | A third-party plugin's `ctx.controller` is `rslaser.controller.plugin_view.plugin_view(ctl, name)` (no guard internals; its `arm` is audited as `source="plugin:<name>"`).  Without the machine-authority grant a plugin that is not built in gets no view at all (`PermissionError`; a legacy plugin too), and a manifest plugin also needs `permissions.machine`.  The view asks the controller's plugin policy before a plugin arms, resets a fault, clears the halt latch (`operator_action`), holds or releases the heartbeat (`heartbeat_hold`) or changes the safety configuration (`machine.api.PLUGIN_PRIVILEGED`); the application's policy (`services.plugins.plugin_policy`) refuses unless the plugin is enabled **and** the service engineer granted it **machine authority** in Options+ > Plugins (`plugins.authority`).  Everything else the view offers (moves, the laser test, outputs) still passes the start gate, the pre-flight and the guard (no emission while disarmed). | A view narrows the documented API; it is not a security boundary. |
| User modes | Commands declare a minimum mode (Operator / Engineer / Service). | A user mode is not a safety interlock and not an access control for code. |

**Rules for plugin authors** (they keep a well-meaning plugin inside the safety design):

* talk to the machine only through `ctx.controller`'s `MachineAPI` methods (`rslaser.machine.api`)
  and, if a plugin must start a cut at all, only through `window.run_job(mode)` (pre-flight, the
  planned job, arming; no compatibility promise, §5);
* never arm on the operator's behalf, never clear a fault or the halt latch, never change a
  `safety.*` value, the guard, the supervisor or its tunables (deadlines, buffer, heartbeat);
* never replace the document while a job runs or a breakpoint is pending (`ctx.replace_document`
  raises `DocumentLockedError` and the operator sees why);
* never register a command in `run.*`, `shell.*`, `workspace.*`; keep your settings under
  `ctx.settings_schema` (`plugin.<name>.*`);
* never use `ctx.window.config` or `ctx.window.ctl` (the real store and controller, outside the
  checks above); use `ctx.config` and `ctx.controller`;
* treat files and network data as untrusted input (sizes, depth, expansion; see
  [project-format.md](project-format.md) for the limits the core applies).

**What this is and is not.**  The permission checks and the grants are a **guard against
mistakes and a consent record**: they keep a well-meaning plugin on the documented, audited path
and record what the operator agreed to.  They are **not a security boundary**: an in-process
Python plugin is not sandboxed, and hostile code can get round every check (`ctx.window`,
imports, `gc`, its own socket to the card).  Known gaps: `ctx.window` is the main window itself
(its `config` and `ctl` are not filtered); a plugin can replace the `process` profile or
providers such as `project.open` (by design for trusted code).  Report a plugin or a path around the guard that a well-meaning plugin could hit
by accident privately, as [SECURITY.md](../../SECURITY.md) describes.

## 7. Publishing

1. Package the plugin as in [PLUGIN_STANDARD.md §1-2](PLUGIN_STANDARD.md#1-packaging) (start
   from [plugin-repo-template](plugin-repo-template/README.md) or `examples/rslaser_hello`).
2. Check it: `python -m rslaser.services.plugin_index check dist/<wheel>.whl`.
3. Publish: tag a release; the template's workflow attaches the wheel, `SHA256SUMS` and
   `rslaser-plugin-index.json` (built by `python -m rslaser.services.plugin_index build`).  Or host
   an index anywhere over https.
4. Users add `github:<owner>/<repo>` (or your index URL) under Plugin manager > Repositories
   and install from Browse; a service engineer enables it.

The project's own plugins live in `plugins/<name>/`; `.github/workflows/package.yml` builds
their wheels and the index that is the application's default repository, and CI runs each
plugin's `tests/` with the plugin installed editable (`plugins/conftest.py` makes the core's
`tests/` helpers importable).
