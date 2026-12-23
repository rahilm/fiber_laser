# Nest workspace and remnant stock

Open it with **Nest** in the rail, **Workspace › Nest** or `Ctrl+3`. It edits the same nest
project as the Nest panel (**Window › Panels › Nest**) and the commands of **Process › Nesting**.

* **Parts**: name, quantity, maximum (fill up to) and priority (higher is placed first), the
  **rotation** of each part and **mirror** (mirrored copies allowed). Rotation: *sheet setting*
  (the Rotation parameter below), *fixed 0°*, *0° / 180°*, *90° steps*, or *with the grain* (the
  part keeps its X axis along the sheet grain: 0° / 180° for grain along X, 90° / 270° for grain
  along Y).
  **+ From drawing** adds the drawing's *recognised parts* (an outline with its holes and
  features is one part, identical parts are counted; the selection, else everything) after a
  review where parts can be merged or split. **Import file...** takes several DXF / .chf / SVG
  files at once (each file's parts recognised) or a parts list (.csv, into the Orders tab);
  files can also be dropped on the workspace. See [Import](import.md#part-recognition).
  **Nest ▶** with no parts listed takes the drawing's parts by itself (the same review first).
* **Orders** (the tab next to Nest): parts lists with quantity, material, thickness, customer,
  order, due date and priority; **Load into Nest** fills the part list with one material ×
  thickness group ([Import](import.md#orders-several-files-and-parts-lists)).
* **Sheets / remnants**: standard sheets (width × height × count) and the remnants in stock that
  match the material and thickness above the list. The material and thickness follow the
  technology on the drawing's layers (set in the Process workspace, or by an order) until you
  type in them; the material field completes from the technology database, and **Technology**
  applies the matching technology to the layers the parts use. Tick a remnant to nest on it
  (remnants are filled first).
* **Parameters**: spacing and edge distance (mm), rotation, the engine (*Raster*, built in; or
  *Sparrow*, when the optional package `spyrrow` is installed), the time limit.
* **Options** opens two tabs (every option is off by default):
  * **Nesting**: *Common line* (neighbouring parts share one cut; the shortest shared edge,
    default 20 mm, and the kerf used as the part distance), *Part in part* (small parts in the
    holes of large ones), *Mirror (all parts)*, *Gravity* (the corner parts are pushed to: left,
    bottom, right, top or automatic) and *Sheet grain* (none, along X, along Y; for the parts set
    to *with the grain*). The Sparrow engine supports neither common line, part in part nor
    mirror (the run says so).
  * **Cutting strategy**: *Skeleton cut-up* (off, grid, in the gaps) with the largest scrap
    piece, *Remnant separation cut* with the narrowest remnant worth separating, *Fix lead
    collisions* and *Tip-avoiding order* (micro-joint, cut last, rapids avoid). These apply to the
    sheets sent to the queue or copied to the drawing, and need no new nesting run; the sheet view
    shows the cut-up lines (orange) and the separation cut (green). See
    [Cutting strategy](cutting-strategy.md).
* **Nest ▶** runs in the background with progress; **Cancel** keeps what was placed.
* **Results**: one thumbnail per sheet with utilisation, part count and the leftover strip; click
  one to see it large. **Compare runs** lists every run of this session with its engine, sheets,
  utilisation, **cut length** (m, the contours as cut: common line, cut-up and separation lines
  included, leads not) and **pierces** (one per contour), and the unplaced parts (★ = fewest
  unplaced parts, then fewest sheets, then the best utilisation); click one to go back to it.
* **Open sheet n of N in Run ▶** (the main button) is the way to cut one sheet: the selected
  sheet replaces the drawing as it is cut (undoable), its material and thickness are kept for
  the material check at Start, and the Run workspace is shown. Nothing starts: Start there names
  the sheet and its parts ("Start: Sheet 1 of 3 (gear.dxf): gear × 6").
* **Send all sheets to the queue** is the way to cut a series: it writes every sheet as a `.chf` (`<data dir>/production/sheets/`) and adds it
  to the job queue (identical sheets become one entry with their count), with the material,
  thickness, the sheet outline, the layer parameters and the customer / order references of the
  parts on each sheet. With common line on, the shared edges are cut once. A sheet with a
  cutting strategy (cut-up or separation lines, tip-avoiding order) is written as a `.rsz`
  project instead, which keeps the cut order.
* A sheet whose technology uses **example values** asks before its first Start (Cancel is the
  default). Going ahead confirms that recipe's example values until rslaser closes: the next
  sheets with the same recipe start without the question (the status bar still mentions it).
  A different recipe asks again.

## Remnants

After a nested sheet is cut, the unused area is stored as a remnant: a polygon with material,
thickness, its source job and an id (`R-0001`). The boundary is a *staircase*: each part is
extended to the sheet edge it was nested against, so the remnant can be separated with straight
cuts; slivers narrower than the minimum width and pieces smaller than the minimum area are
dropped. With the *Remnant separation cut* the remnant is the piece that cut frees, stored
exactly as cut. Remnants are offered in the Nest workspace, reserved while their sheet is queued
and marked used when it has been cut (`<data dir>/production/remnants.json`).
