# Native project format (.rsz)

`.rsz` is rslaser's own project file (`rslaser/project/`, Qt-free). It stores the typed document
model and everything that belongs to a job: layers, technology assignments, the nest job with its
last result, the job queue, raster engravings, embedded fonts. It also stores the opaque `.chf`
records, so that a drawing opened from `.chf` and exported again stays byte-identical.

`.chf` stays the import and export interchange format (`rslaser/formats/chf.py`, the byte-exact
port in `rslaser/parity_ports/cadmodule/chf.py`). The original program cannot read `.rsz`.

```python
from rslaser.project import Project, save_project, load_project, export_chf

save_project("job.rsz", Project(document=doc, technology={"1": {"material": "S235"}}))
pr = load_project("job.rsz")          # ProjectError with a readable message when damaged
chf_bytes = export_chf(pr.document)   # raster parts as their burn segments
```

## Archive layout (format version 1)

| Member | Content |
|---|---|
| `mimetype` | `application/vnd.rslaser.project+zip`, stored uncompressed as the first member |
| `manifest.json` | `format` (`"rslaser-project"`), `version`, `app`, `created`, `saved`, `files` (sha256 and size of every other member), `sections`, `chf`, `dropped` (what could not be saved) |
| `document.json` | the `Document` (below), schema in `rslaser/project/schema.py` |
| `sections/<name>.json` | `technology`, `queue` and any section a plugin registers |
| `nest/job.json` | the `NestJob`: parts, sheets, parameters and the last `NestResult` |
| `blobs/<n>.npy`, `blobs/<n>.bin` | raster engraving arrays (`np.save`, no pickle), large byte values |
| `chf/records.chf` | the `.chf` export of the document when it carries `.chf` records (below) |
| `fonts/<file>` | fonts of text outlines that are not bundled (when embedded) |

`python -m rslaser.project schema` prints the JSON schemas, `python -m rslaser.project info FILE`
the manifest and a summary of a file.

## document.json

* Floats are written with `repr`, so they round-trip exactly (`-0.0` too). NaN and infinities,
  tuples, dicts with non-string keys and bytes are tagged objects: `{"$float": "nan"}`,
  `{"$tuple": [...]}`, `{"$dict": [[k, v], ...]}`, `{"$b64": "..."}`, `{"$npy": "blobs/..."}`.
* Segments are compact arrays: `["L", x0, y0, x1, y1]` and `["A", x0, y0, x1, y1, cx, cy, ccw]`.
* A part is `name`, `selected`, `craft`, `contours`, `raster` (array blob names), `extra`, and
  `chf_graph`: the index of its graph in `chf/records.chf`.
* A contour is `closed`, `segments`, `craft` (per-contour override), `glyphs` and
  `glyphs_current`, and `extra`.
* A craft holds every typed field (see "Typed model" below). `joints_auto` and `joint_widths_chf`
  keep how the joint widths were resolved, so a later change of `joint_width` still applies to
  the joints that were given without a width.
* Model objects found inside `extra` (the contour that the alpha-corner tool keeps, fly-cut scan
  paths) and the nest classes are tagged dataclasses (`{"$dc": "ScanPath", "f": {...}}`). Only
  the classes listed in `rslaser.project.codec.DATACLASSES` are decoded. Nothing is imported by a
  name taken from the file, and there is no pickle.
* A value that cannot be encoded (a callable, an unknown object) is left out. Its path is listed
  in `manifest.json` `dropped` and in `Project.notes`. Saving does not fail because of it.

## Byte-exact .chf through the project

The `.chf` codec keeps the parsed record tree of a loaded file in the model:

* `Part.extra['chf']` and `['_chf_snapshot']`;
* `Contour.extra['chf']` and `['_chf_craft']`;
* `Document.extra['chf']`.

The writer folds model edits into these records. These records are not encoded as JSON. Instead,
when the document has any of them, the project stores the `.chf` export of the document
(`dumps_chf(doc, version=doc.version)`) as `chf/records.chf`. On load, the file is parsed again
and the records of graph `chf_graph` are grafted back onto that part and its contours.

As a result:

* `.chf` → `.rsz` → `.chf` is byte-identical for an unedited drawing (`tests/test_project_format.py`,
  both samples);
* an edited drawing exports the same bytes before and after a project round trip;
* data that `.chf` cannot hold (cooling points in mm, `joint_width`, raster parts, sections)
  comes from the JSON.

## Typed model

`rslaser/model.py` has typed, documented fields for the data that used to live in `extra` keys:

| Field | Old key | Meaning |
|---|---|---|
| `Contour.craft` | `Contour.extra['craft']` | per-contour craft override (multi-contour parts) |
| `Contour.glyphs`, `glyph_key` | `['glyphs']`, `['glyph_segments']` | source glyphs; `glyph_key` is a fingerprint of the segments they describe (`model.segment_key`), not a deep copy |
| `Part.raster` | `Part.extra['raster']` | the `RasterEngraving` of a raster part |
| `Craft.micro_joints` | (positions) + `['micro_joint_widths']` | `MicroJoint(position, width)`, mm |
| `Craft.joint_width` | `['micro_joint_len']` | default width of joints given without one |
| `Craft.cool_points` | `['cool_points']` and `Craft.cool_point` | the one cooling-point list (mm of arc length; a legacy (x, y) point is projected) |
| `Craft.start_param` | `['start_param']` | start as a fraction of the contour length |
| `Craft.overcut` | `['overcut']` | signed overcut / gap, mm |
| `Craft.lead_error` | `['lead_error']` | lead-check error mark |

A micro-joint given without a width takes its width in this order:

1. the `.chf` per-joint width at the same index;
2. `joint_width`;
3. 0.5 mm.

This is the order `cam.toolpath` used before. `Craft.cool_point` is a deprecated property for
the first (x, y) entry of `cool_points`.

### The old keys still work

`extra` is a `model.LegacyExtra` view:

* the old keys read, write, test and delete the typed fields;
* iteration, `dict(extra)`, `extra.items()` and a standalone `copy.deepcopy(extra)` include them,
  so these give what the old dict gave;
* the dict itself stores only opaque data.

Every use of an old key issues `model.LegacyExtraWarning`, a `DeprecationWarning` that the test
configuration silences. The exception is the frozen parity ports: the `.chf` codec, the DXF rules
and the ordering keep using the old keys unchanged, and they do so without a warning.

`model.EXTRA_KEYS` lists the remaining `extra` keys, with their owner and meaning. They are
opaque round-trip data, importer notes and tool state.

Costs:

* `build_toolpath` and the goldens are unchanged (bit-identical);
* creating a `Contour` costs about 0.8 µs more, because of the `extra` descriptor;
* a deep copy of 600 random parts costs about 25 % more.

## Versions and migrations

`manifest.json` `version` is the format version. `rslaser.project.migrations` has one step per
version (`MIGRATIONS[n]`: the members of version n become the members of version n + 1). A step
rewrites JSON and never uses the model classes, so an old file keeps loading after the model
changes.

* Files newer than the program are refused: "made by a newer rslaser (project format N …)".
* A migrated file loads with the note "migrated from project format N". It is written in the
  current version the next time it is saved.
* Version 0 was the Wave 3 draft: one `project.json` with the pre-typed model. The fixture is
  `tests/data/project/v0_sample.rsz`.

When you change the layout of a member, do all of the following:

1. bump `CURRENT`;
2. add the migration step;
3. add a fixture of the old version to `tests/data/project/`;
4. extend `test_v0_fixture_migrates` (or add a test for the new step);
5. update this page.

## Validation and errors

Loading checks the following, in order:

1. the zip structure and the number of entries (65,536 at most);
2. the member names (no absolute paths, no `..`);
3. `mimetype` and `manifest.json` (or a format-0 `project.json`) are read first; then **only the
   members the manifest lists** are read (a member it does not list is never inflated);
4. the size limits of [Limits](#limits) while each member is inflated, and its CRC;
5. the manifest (schema, format, version);
6. the sha256 and size of every listed member;
7. `document.json` against the schema, with the JSON path of the first errors;
8. the decoding.

Every failure is a `ProjectError` whose message names the file and the problem, for example
`job.rsz: document.json is damaged (checksum mismatch)` or
`job.rsz: not an rslaser project (.rsz) file`. That includes JSON nested too deeply, integers
longer than Python's 4300-digit limit and running out of memory: a crafted file never reaches
the crash handler (which would latch a FAULT).

### Limits

A project file is untrusted input, like a customer drawing. These limits (constants in
`rslaser/project/format.py`) bound what a small file can cost:

| limit | value | |
|---|---|---|
| one member, inflated | 256 MB | `MAX_MEMBER` |
| all members read, together | 1 GB | `MAX_TOTAL`; the sizes the manifest claims count first |
| entries in the archive | 65,536 | `MAX_MEMBERS` |
| compression ratio | 200 : 1 | `MAX_RATIO`, for members above 16 MB; raster arrays under `blobs/` are exempt (a mostly empty bitmap compresses about 1000 : 1), the size limits still apply |
| one JSON member | 256 MB | `MAX_JSON` |
| JSON nesting | 100 levels | `MAX_JSON_DEPTH`; a document needs about 13 |

Members are inflated in 1 MB chunks with running counts, so the sizes in the zip headers are
not trusted; a member that grows past the size the manifest lists stops there as damaged.
Measured with the Review 2 probe files: the 3.6 MB zip bomb (an unlisted 3.5 GB member) now
opens in 0.01 s at 27 MB peak memory instead of 14 s and 7.2 GB.

The application opens projects in a worker thread with a progress dialog and Cancel
(`rslaser.ui.import_worker`); `load_project(path, progress=...)` reports the bytes read and
checks the Cancel flag of `rslaser.io.limits.context`. The drawing importers' limits (DXF
block expansion, SVG `<use>`) are in `rslaser/io/limits.py`.

## Atomic save, autosave and recovery

`save_project` (and `atomic_write`) writes a temporary file in the target folder, calls fsync,
then `os.replace`, then fsyncs the folder. A crash during the save leaves either the old file or
the new one.

`rslaser.project.Autosave(dir)` writes two files:

* `autosave.rsz`, the whole project;
* `autosave.chf`, which the original writes when a job is prepared. The breakpoint and resume
  path (`AutosaveParam*.ini`, `nc/resume.py`) indexes the graphs of this file.

`recover()` prefers `autosave.rsz`. It falls back to `autosave.chf` when the project is missing,
damaged, or older than the `.chf` (for example a `.chf` written by the original program).

In the application:

* `ext_machine` autosaves when a job is prepared;
* System Recovery and the start-up crash prompt use `recover()`;
* `ext_project` also autosaves every `autosave_interval_s` seconds (setting
  `plugin.ext_project.autosave_interval_s`, default 120, 0 = off) when the document has changed.

## Plugin sections

```python
ctx.register_project_section("myplugin", get=lambda: state.to_json(), set=state.load_json)
```

A plugin that is not built in names its section after its id (`myplugin` or `myplugin.<part>`)
and needs `permissions.document`. The built-ins use other names (the Orders workspace registers
`orders`) and the well-known `technology` and `queue` below.

`get()` returns JSON-able data. It may also contain model objects, nest objects, tuples or numpy
arrays, which are encoded as described above. `set(value)` receives the loaded value when a
project is opened or recovered. `technology` (an object) and `queue` (a list of objects) have
schemas; any other name holds free data.

The providers `project.open(path)`, `project.save(path)` and `project.current()` are what the
Shell's File > Open / Save use for `.rsz`. The commands are `file.open_project`,
`file.save_project` and `file.export_chf`.
