# User guide

This guide is for people who run a fiber-laser cutter with rslaser: preparing drawings, setting
the cutting process, nesting sheets and running jobs. It ships with the program (**Help › Help**, F1) and works offline.

> **Read [Safety](safety.md) before you connect rslaser to a machine.** The motion-card protocol
> was reverse-engineered and has not yet been tested on real hardware.

| Guide | What it covers |
|---|---|
| [Getting started](getting-started.md) | install, first start, the demo and the simulator |
| [The window](shell.md) | workspaces and the rail, the command palette (Ctrl+K), user modes and PINs, themes, the classic ribbon |
| [Units](units.md) | metric or imperial everywhere, per-quantity overrides, typing values with units (`1/8"`, `2'6"`, `3.2 mm`) |
| [Keyboard shortcuts](keyboard.md) | every key, generated from the command registry |
| [Settings](settings.md) | the application's preferences (Settings… / Options… / Preferences…): every setting, its default and what it does |
| [Safety](safety.md) | arming, pre-flight checks, faults, the laser-off mode, what software cannot do |
| [Importing your Rslaser setup](importing-rslaser-setup.md) | machine parameters, layer parameters, languages and drawings from an existing Rslaser install |
| [Design](design.md) | importing DXF/SVG/G-code, drawing and editing, text |
| [Import](import.md) | the import review (repair), part recognition, orders and parts lists (CSV) |
| [Process](process.md) | layers, leads, kerf, micro-joints, cooling points, ordering |
| [Nest](nest.md) | placing parts on sheets, remnants, the nest project |
| [Cutting strategy](cutting-strategy.md) | lead-in collision check and placement, tipping on the slats, skeleton cut-up, remnant separation cut |
| [Run](run.md) | connecting, framing, dry runs, cutting, pause and resume |
| [Report](report.md) | production reports, logs and statistics |
| [Practice](practice.md) | guided lessons on the simulator: load a sheet, frame, cut, hold, alarms, resume |
| [Labels and marking](labels.md) | part labels, QR job tickets, remnant labels, part-ID etching |
| [Notifications](notifications.md) | sheet done, queue waiting, alarms, maintenance: ntfy, e-mail, webhook |
| [Plugins](plugins.md) | the Plugin manager: install, enable, update and remove plugins, repositories, `rslaser plugin` |
| [Automation](automation.md) | the command line (compile, estimate, nest, validate, convert, queue) and the automation API |
| [Machine](machine.md) | homing, jogging, outputs, follower, calibration and diagnostics |
| [FAQ](faq.md) | common questions and problems |

The task guides (Design to Machine) follow the workspaces in the rail on the left of the window.
Menu paths are written **Menu › Submenu › Command** as they read on Windows and Linux; on macOS
a few commands sit in the **rslaser** application menu instead ([The window](shell.md#1-menu-bar-and-top-bar)).

Other documentation: the [developer docs](../dev/README.md) (architecture, plugins, testing,
release) and the [reverse-engineering notes](../re/README.md) (how the original program works).
