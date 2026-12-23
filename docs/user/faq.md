# FAQ

## Has rslaser been tested on a real machine?

Not yet. The card protocol is reverse-engineered and checked against the original program under
Wine and against the simulator. Follow [Safety](safety.md) for the first sessions.

## Can I go back to the original Rslaser?

Yes. `.chf` drawings and `.nestproj` nest projects are written exactly the way the original
writes them, and rslaser does not change the original's install. Use **Export .chf…** for a
drawing you keep as an rslaser project (`.rsz`); see [Saving your work](design.md#saving-your-work).

## Should I save as .rsz or .chf?

Save your own work as `.rsz`: it keeps everything (cooling points, micro-joint widths, raster
engravings, nest results, the queue). Use `.chf` to exchange drawings with the original program.

## rslaser crashed. Is my work lost?

Usually not. rslaser autosaves the project every two minutes when something changed, and when a
job is prepared. At the next start it offers to recover the last state, also after the very first
session, and says exactly what it restores; **Tools › System recovery** does the same at any time.

If the machine was **held** (Hold, or a fault mid-job) when rslaser ended, the resume point comes
back too, when it belongs to the recovered drawing: it is offered in the resume bar ("Recovered
resume point ... Resume from here"). Nothing moves on its own: resuming runs the pre-flight check
and asks to arm the laser, and on a real machine you must home it first (an E-stop or a power
loss can lose the position). A job that was **cutting** when rslaser ended keeps no resume point:
the drawing is recovered, and the message says that parts may already be cut.

## Why is the interface in English only?

rslaser ships its own English texts. Other languages come from your own Rslaser install
([Importing your Rslaser setup](importing-rslaser-setup.md#languages)).

## Why does the text in my drawing look different from the original?

The original draws text with the Windows font SimSun, which differs between computers and is
not available on Linux or macOS. rslaser uses its bundled Noto Sans SC font, so text is the same
everywhere, but it is not identical to SimSun outlines. If you need the original's lookup (for
example to compare with a drawing made by the original), start rslaser with
`RSLASER_TEXT_FONT=system`.

## Where are my settings and logs?

In the operating system's usual folders (on Linux `~/.config/rslaser/`, `~/.local/share/rslaser/`
and `~/.local/state/rslaser/log/`); the table in
[Getting started](getting-started.md#where-rslaser-keeps-its-files) lists them for every system.
**Tools › Diagnostics › Open log directory** opens the logs.

## The help is empty

The help reads the documentation that is installed with rslaser. If you run from a source
checkout, it reads the `docs/` folder; `$RSLASER_HELP_DIR` points it at another folder.

## How do I report a problem?

Save a diagnostic bundle (**Help › Save diagnostic bundle…**, or `rslaser-cli diag-bundle
out.zip` without the window) and attach it. It is one zip file on your computer, nothing is sent:
the version and commit, the settings (tokens, passwords, notification credentials, e-mail
addresses and home-folder paths removed), the machine parameters, the alarm history, what the
safety supervisor did, the last card messages and the logs. The window lists what goes in before
you save; the drawing is included only when you tick it. The device report (**Tools › Diagnostics ›
Device report**) can go with it.
