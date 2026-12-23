# Process: technology database, properties, preview and cost

This page covers the Process features of rslaser: the material/technology database, the
Process workspace, the Properties panel, and the preview with its time and cost estimate.

> **The example technologies are examples.** rslaser ships a small set (mild steel with oxygen,
> stainless steel and aluminium with nitrogen, 1–6 mm, 1.5 kW). They are marked
> **EXAMPLE VALUES: verify on your machine before cutting** everywhere they appear. They were
> not tested on any machine. Cut test pieces, tune the values, then save them as your own
> version and tick *Tested on this machine*.

## 1. Technology database

A *technology* is everything one layer needs to cut one kind of sheet. It is identified by:

| Key | Example |
|---|---|
| material | `Mild steel S235` |
| thickness | `3 mm` |
| gas | `O2`, `N2`, `Air` |
| nozzle | `1.0 double` (a number in the name is used as the bore diameter for gas estimates) |
| laser power class (optional) | `1.5 kW` |

A technology holds:

* **Cut values**: speed (mm/s), laser power (peak current, %), duty (%), frequency (Hz), gas, gas
  pressure (bar), cut height (mm) and focus (mm).
* **Pierce**: the process type (direct cut, fixed height, one-step or two-step pierce) and the
  values of each stage: height, focus, power, duty, frequency, gas, pressure and time. Stages
  run from the last to the first, then the cut starts.
* **Start and delays**: slow start, laser on/off delays, lift height.
* **All parameters**: every other layer parameter of the original program (164 in total),
  so a technology loses nothing a layer can hold.
* **Craft defaults**: lead-in (type, length, angle, radius), kerf compensation and width,
  micro-joints per part and joint length.
* **Rules**: *small features*, holes smaller than a size get a shorter lead and no micro-joints;
  *corners*, cooling points at corners sharper than an angle; *lead placement* and *tipping*
  (see [Cutting strategy](cutting-strategy.md)).
* Optional **gas flow** at the cut pressure (l/min) and **material density** (g/cm³), used by
  the cost estimate. Notes, and a *Tested on this machine* mark.

Every field shows its unit, and the editor refuses values outside the range of the original
program's parameter table (hover a field to see its range and parameter name).

The records are edited on the **Library** page of the Process workspace (the switch *Drawing |
Library* at the top). The Library takes the whole width of the workspace (the drawing makes
room and comes back with *Drawing*): the record list is beside the editor when the page is wide
enough, above it when not, and the editor's sections sit in as many columns as fit. The form
fits without scrolling: sections fold (each folded one shows its values on one line) when the
room runs out. *Show all parameters* and the search box list every matching parameter, and that
list scrolls.

### What a technology is for: material, thickness, gas, nozzle

The first section of the editor, **Material**, holds what the record is for: material,
thickness, gas, nozzle and (optionally) the laser power. Change them like any other value and
press **Save version**: the record is renamed. It stays the same record, with its history, and
the layers that follow it keep following it. The material and the gas offer the names the
library already has, so one material is not stored under two spellings. The thickness takes
0.001 mm / 0.0001 in, so 0.1875 in can be typed as it is.

Two technologies cannot be for the same material, thickness, gas, nozzle and power: a save that
would make a second one is refused and says which record has that name already.

### One sheet under two numbers: the thickness tolerance

A sheet is often sold under another number than the drawing says: 3/16 in plate is 0.1875 in
and is listed as 0.190 in, 11 gauge (3.04 mm) is bought as 3 mm. These are the same stock and
take the same values, so thicknesses that differ by no more than the **thickness tolerance**
count as the same material: by default 3 % of the thicker one. A technology for 0.1875 in is
used for a 0.190 in sheet; 1/8 in (3.175 mm) and 3 mm, or 3/16 in and 5 mm, stay different.

The tolerance is used wherever a thickness is matched:

* Nest and Orders, when they pick the technology for the sheet's material and thickness (with
  records for more than one matching thickness the nearest is taken; the log says when the
  record is for another thickness than the sheet's);
* the check before a job starts that the sheet is the material the layers' technologies are
  for ([Run](run.md));
* the remnants offered for a job, and `--tech` of the command line.

Change it under [Settings › Run and queue](settings.md) › *Thickness tolerance* (0 to 10 %;
0 = the thicknesses must be equal). Order lines are still grouped by the exact thickness they
name.

### Where it is stored

There is one database per machine profile, in the rslaser data directory
(`technology/<profile>.sqlite3`; on Linux `~/.local/share/rslaser/`). The profile name is the
setting *Machine profile (technology database)*. The example set is added to a new database
once. If you delete examples, they are not added again.

### Delete and restore

Select a technology in the record list and press **Delete…** (also the Delete key and the
right-click menu). Select a thickness or a material instead and *Delete…* takes every
technology under it. The program asks first and names the layers of the open drawing that use
what you delete.

A deleted technology leaves the library, but nothing that uses it breaks: a layer that follows
it keeps its values and shows *recipe deleted from the library*. **Restore deleted…** (shown
while there is something to restore) brings a technology back with its history. If another
technology has taken its name in the meantime, rename one of them first.

### Versions, "what changed", revert

* **Save version** stores your edits as a new version, with an optional comment. Nothing is
  overwritten: the *History* tab lists every version, and *Restore this version* makes an old
  version current again (as a new version).
* **What changed** compares:
  * *Technology vs factory values*: the current version against the version that was shipped
    or imported (for a technology you created, against the defaults);
  * *Layer vs its technology*: what was changed on a layer after the technology was applied;
  * *Unsaved edits*: the editor against the stored version.
* **Revert to factory** goes back to the shipped or imported values (again as a new version).
* **Save as new…** copies the technology to a new record (your own, not an example). It asks
  what the new record is for: material, thickness, gas, nozzle and laser power.

### Import and export

* **JSON** (`rslaser-technology/1`): export all technologies, import them on another machine.
  Imported records keep their version history from the import on.
* **The original program's craft and `LayerPara.xml` files**: every layer that the file
  defines becomes one technology with all of its values. Such a file does not say what it is
  for, so the import asks: material and thickness (started from the file's name, "Mild steel
  0.190in.xml" gives Mild steel, 0.190 in), nozzle and laser power. The gas comes from each
  layer's gas type; with several layers in the file you choose which to take, and each becomes
  a record of its own. Everything can be changed afterwards in the record's *Material*
  section. Export to `LayerPara.xml` writes the selected technology as layer 1.

## 2. Process workspace

Open it with **Process** in the rail, **Workspace › Process**, **Process › Process** or `Ctrl+2`.
The switch at the top of its side panel shows the **Drawing** page (the layers of the open
drawing) or the **Library** page (the technology records, [above](#1-technology-database)).

On the **Drawing** page the **Layers** table lists each layer in use with its technology and its
state:

* *As recipe*: the layer follows its technology record unchanged;
* *n set on the layer*: n values were changed on the layer itself (they are bold in the layer's
  values; *What changed* on the Library page compares the layer with its technology);
* *example values*: from the example set;
* *recipe version n available: Update*: the record was saved again after it was assigned;
  **Update** takes the new version;
* *recipe deleted from the library*: the record was deleted; the layer keeps its values
  (*Restore deleted…* on the Library page brings the record back);
* *Recipe no longer in the library*: the record is not in this machine's database (a drawing
  from another machine);
* *No recipe*: every value is set on the layer by hand;
* *Not defined: choose a recipe*: the layer has no cutting values yet. It cannot be cut; the
  pre-flight check refuses it (with *Choose technology…*).

Select a layer: its **Layer** tab shows

1. **Choose technology…** (first and open while the layer has none; *Recipe* afterwards): pick
   the material and thickness chips, the gas and the nozzle, then **Use for layer n** (*Assign
   recipe* once the layer has one). This is one undo step (Ctrl+Z restores the layer and its
   parts). The layer then follows the record: its values and the parts' leads and kerf come
   from it, except what is set on the layer, a part or a contour. **Process › Apply technology**
   does the same for the selected layer (all layers in use when none is selected).
2. The layer's values, grouped (*Cutting*, *Piercing*, *Gas and nozzle*, *Height follow*,
   *Leads and kerf (layer defaults)*); they stay folded until a technology is chosen. A value
   changed here is set on this layer: bold, with a restore button.
3. **Save as new recipe…** stores the layer's values as a new technology; **Put changes into the
   recipe…** saves the values set on the layer as a new version of its record (it asks first);
   **Restore all** goes back to the record's values.

The **Estimate** tab is the time and cost estimate ([§4](#4-preview-and-estimate)); the
**Cutting strategy** tab is described [below](#technology-for-some-parts). **Process › Layer
parameters…** opens the Layer tab of the current layer.

### Technology for some parts

A technology belongs to a layer: every part on a layer is cut with the layer's technology. To
cut some parts with another one, select them (on the canvas, or in the **Parts** list; see
[Design › Parts list](design.md#parts-list)) and press **Assign technology…** in the Parts list
(also **Process › Assign technology to selected parts…**). Pick the material, thickness, gas and
nozzle and press **Assign**. rslaser then, as one undo step:

* moves the parts to a layer that already uses that technology (unchanged since it was
  assigned), when there is one;
* else moves them to the lowest layer no part uses and assigns the technology to that layer;
* when the selection is exactly all parts of one layer, assigns the technology to that layer and
  moves nothing.

The status bar and the log say what happened, for example "12 parts moved to layer 3 · Mild
steel S235 2 mm · O2 · …". **Ctrl+Z** undoes it all. When every layer is in use, it says so and
changes nothing: move some parts to another layer first (Properties › Layer).

The tab **Cutting strategy** (next to *Layer* and *Estimate* on the Drawing page) works on the
drawing (details in [Cutting strategy](cutting-strategy.md)):

* **Lead-ins**: *Check* lists the lead-ins that reach another contour, cross their own contour or
  pierce at the sheet edge, and draws them red on the canvas; *Fix* moves their start or shortens
  them (the original's 0.7 rule); *Place starts* puts every start on a corner or a long straight
  segment by the rules (start on, smallest feature, clearance).
* **Tipping on the slats**: the bed (shown; edited in Machine › Setup › Bed), the strategy of the
  layer's recipe (micro-joint on the heavy side, cut last, rapids around; shown), *Check* and *Fix*.

Each change is one undo step. The pre-flight check of a Start warns about colliding lead-ins
(and, when turned on, about pieces that can tip).

The rules (start on, smallest feature, clearance, tipping strategy) are the recipe's: edit them
in **Library**, section *Cutting strategy*. The tab shows them with a link there.

## 3. Properties panel

The *Properties* panel follows the selection on the canvas. Changes preview live on the canvas
(the dashed outline is the toolpath the change will produce, computed by the same CAM code as
the job) and are applied when you confirm the field (Enter, Tab or leaving it, choosing from a
list, or a button). Each applied change is one undo step.

| Section | Fields |
|---|---|
| Transform | X / Y of the lower-left corner (mm), width / height (mm, they scale together so arcs stay arcs), rotate by (°) |
| Layer | the layer of the selection, its technology, a link to the layer's values (*Edit in Process › Layers*) |
| Leads | lead in and lead out: type, then the sizes that type uses (a line: angle and length; line + arc: the radius too), with a live diagram of the lead on the scrap side |
| Kerf | compensation (none / inside / outside) and width (mm) |
| Start point | position along the contour (%) or *Automatic (long side)* |
| Micro-joints | joints per part and length (mm): *Apply* / *Clear* |
| Overcut and gap | length (mm): *Gap*, *Overcut*, *Seal* |
| Cooling points | at corners sharper than an angle (°), or *Clear* |

Under each value, where it comes from: *from Mild steel S235 3 mm* (the recipe), *from layer 2*,
or *set on this part* with a restore button. Click the source to edit it there.

**It fits the panel.** When the panel is short, the sections you use least fold first (leads and
kerf stay open longest); a folded section shows its values on one line (*Leads: in: Line 3 mm ·
out: None*). Click a title to open it: the one you opened stays open, others fold to make room.
Titles too long for a narrow panel end in "…" (the whole title is in the tooltip).

**One contour of a part.** A part with several contours shows *Applies to*: choose a contour
(*Contour 2 (hole)*) to give it its own lead, kerf or start point; the other contours keep the
part's values. *Whole part* goes back to the part.

**In Design** the panel shows *Transform* and *Layer* only; the cut settings are edited in the
Process workspace (one place for each setting; the link takes you there).

## 4. Preview and estimate

The **Preview** panel plays the job that **Start** will send to the card. It is the same
planned job, not a separate simulation, so the times are those of the job itself.

* the slider is the job's timeline; drag it, or press **▶** to play (speed ×1 to ×50);
* The **previous / next contour** buttons (beside Play) jump to the previous / next contour; *Contour* jumps to contour *n*;
* on the canvas, amber is the cut so far, dashed blue the rapids, small rings the pierces; the
  head marker is filled red while the beam is on;
* the status line shows what the machine is doing (cutting, rapid, piercing…), the laser state,
  the contour and the head position;
* **Clear** removes the preview from the canvas.

The **Estimate** tab (next to *Layer* on the Drawing page) lists:

| Line | Source |
|---|---|
| total, cutting, rapid, pierce and process time; pierces; cut and rapid length | the planned job |
| gas (m³) | the technology's gas flow, else an estimate from the nozzle bore and the pressure (orifice flow with an assumed discharge coefficient). If none is known the card asks for the flow |
| laser and machine energy (kWh), electrical power while cutting (kW) | rated laser power × power % ÷ wall-plug efficiency (an assumption, 35 % by default), plus the machine's own draw |
| material (kg) | the bounding box of the cut × thickness × density |
| costs | machine hour rate, gas, electricity and material prices |

Lines marked **≈** are estimates; lines with **⚠** need an input. A price of 0 counts as *not
set*: the card says so instead of showing 0. Set prices and assumptions in
[Settings › Costing](settings.md) (**Rates and assumptions…** opens that page); the Report
ledger uses the same rates and currency.
