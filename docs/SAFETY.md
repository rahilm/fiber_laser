# Safety architecture

rslaser drives a multi-kW fiber laser and heavy axes. This document says what the software
guarantees, how, and where the limits are. The rationale is docs/review/architecture.md §2.
The behaviour is checked by `tests/safety/` (marker `safety`, part of the default run).

**Software alone cannot make the machine safe.** A PC can freeze, lose power or be killed. The
hardware watchdog relay (§11) and the machine's own e-stop chain are required.

## 1. Components

| Piece | Module | Role |
|---|---|---|
| `SafetyFSM`, command policy | `machine/safety.py` | state machine; classifies every card request |
| `SafetySupervisor` | `controller/supervisor.py` | the **only** holder of the card transport; guard, halt channel, link monitor, heartbeat |
| pre-flight check | `machine/preflight.py` | structured report before Start / Frame / Dry run / Resume / moves |
| start gate | `controller/parts/gate.py` | the last check before anything moves: no Stop since the request, card idle, head at the job's start (§5a) |
| plugin view | `controller/plugin_view.py` | what a plugin sees of the controller; the plugin policy (§3a) |
| interlock monitor | `controller/interlocks.py` | follower, gas, laser source, door (50 ms) |
| streamer | `controller/stream.py` | buffered-motion cap, no auto-restart, child supervision |
| exit paths | `machine/lifecycle.py` | atexit, SIGINT/SIGTERM, `sys.excepthook`, `threading.excepthook` |
| audit and logs | `machine/audit.py`, `machine/logsetup.py` | rotating `rslaser.log`, JSON-lines `audit.log`, `crash.log` |
| UI | `ui/safety_ui.py`, `ui/run_rules.py`, `ui/qtbridge.py`, `ui/safety_texts.py` | banners, run bar, global keys, dialogs; the run controls' rules without Qt (`run_rules`; what the job is doing comes from `ctl.job_phase()` through `run_rules.JobView`, restrictive when the phase cannot be read) |
| typed interface | `machine/api.py` (`MachineAPI`), `machine/events.py` (`EventBus`) | what the UI may call / receive |

## 2. State machine

```
OFFLINE --connect--> DISARMED --arm--> ARMED --start--> RUNNING <--> PAUSED
   ^                    ^  ^  <-disarm-+                   |            |
   |                    |  |<- e-stop / servo alarm -+     |            |
   |                    |  |   (idle or held: disarm, run state E-STOP / ALARM until reset)
   |                    |  +--- job end, stop, failure ----+            |
   |                    |       (a job that fired: always disarmed)    |
   |                    +--reset (operator; link up, no alarm, no interlock)-- FAULT <-- any
   +------------------- disconnect / close --------------------------------  (latched)
```

Run state shown by the run bar (one alarm source, `ctl.active_alarms`, for the run state, the
banners and the status chips): FAULT > E-STOP (an emergency-stop alarm is active) > ALARM (any
other card alarm) > OFFLINE > HOLD > RUNNING > NOT HOMED (connected, the policy requires homing
and X/Y are not homed; the state banner offers *Home axes*) > READY.  It never says READY while
the card reports an alarm.

* A connection **always starts disarmed** (or in FAULT if a fault is still latched; a fault
  survives a reconnect until it is reset).
* Arming is an operator action (state banner or run bar, with a confirmation: *Arm laser* /
  *Cancel*, Cancel the default). It is refused in dry-run mode (`--laser-off`), while a fault is
  latched, while an interlock holds, while an emergency-stop or servo alarm is active, and while
  a job runs.
* **An emergency-stop or servo alarm disarms the machine in every state** (UX audit C3): during a
  job it latches a FAULT (below), idle or held at a breakpoint the arming is dropped at once
  (`ConnectionPart._disarm_on_alarm`, audited, "Laser disarmed: <alarm>" in the log). The run
  state is E-STOP (or ALARM) while the alarm is active; after the cause is gone and *Reset alarm*
  succeeded the machine stays **disarmed**: the operator arms again explicitly. Interlock trips
  latch a FAULT (§8), which disarms as well.
* **Start while disarmed** (UX audit C1) runs the pre-flight check first, as if armed (an e-stop,
  a missing technology or a job out of travel refuses before anything is armed); only when it
  passes one question follows with the arming safety text, *Arm and start* / *Cancel* (Cancel
  the default, warning icon). When the start is then refused for any reason (compile error, the
  start gate, the controller's own pre-flight, a Stop meanwhile) the machine is disarmed again
  and the operator told: a refused start never leaves the machine armed.
  The check before the question is the controller's own check of the planned job (its exact
  extent with leads and kerf, not the drawing's box: a part at the sheet edge is refused before
  the question, with *Show in Design*), and it runs off the GUI thread for Start and Dry run:
  the window and its Stop stay live meanwhile, and a Stop or a halt while it runs drops the
  start (no question, nothing armed). A Stop while the job worker still prepares the job leaves
  the preparation at once: no streaming deadline, no process signal and no FIFO reset follow.
  The worker then halts once more and sends its "off" commands (gas valve to 0, process signal
  off), as after every job that did not finish.
* **Reset alarm** (one name and one path for the banner, the Run screen, the dock and the menu,
  UX audit C2/W5) sends `[9999, 5, 0, 0]`, reads the card status again and clears only the alarms
  the card no longer reports. An alarm whose cause persists (e-stop still pressed) stays active
  and the reset is reported as refused: "Reset refused: <alarm> still active — <remedy>".
* Start, Frame and Dry run are disabled while a card alarm is active, with the reason "Reset the
  alarm first: <alarm>" (UX audit C4); the pre-flight check refuses them as well (`alarm`).
* RUNNING/PAUSED remember whether the job was started armed. Frame, dry run and
  Backward/Forward run disarmed.
* FAULT is latched: Start, Resume, jog, home, moves and FIFO starts are refused until
  `reset_fault()` (operator). The reset clears the card alarms (`[9999, 5, 0, 0]`), reads the
  status back, checks the interlocks, and leaves the machine **disarmed**. A breakpoint taken at
  the fault is kept, so the operator arms and presses Resume (laser-off rapid back, re-pierce,
  rest of the wire: `nc.resume`). With a breakpoint the reset goes to **PAUSED** (disarmed),
  not DISARMED: the job stays active (`job_active()`), so the document stays locked (no File >
  Open / New, no queue load, no plugin `replace_document`) until Resume or Stop. The breakpoint
  remembers the document's key (`nc.resume.document_key`): Resume / Start with another open
  document is refused instead of continuing the old job on it.
* **Stop while held** stays immediate (no question) and ends the job, but the resume point is
  not silently thrown away (UX audit W17): it is kept (`kept_breakpoint`) and the window shows
  "Stopped: resume point kept at X…, Y… mm" with *Resume from here* (the breakpoint comes back;
  Start / Continue resumes with the pre-flight and the start gate) and *Discard*. A new
  breakpoint or a new tracked job replaces it.
* **Arming lasts for one cut** (UX review finding 1): when a job that fires the laser ends,
  is stopped or fails, the machine is disarmed in the same FSM step as the job end
  (`SafetyFSM.job_ended(disarm=True)`, `JobRunnerPart._end_job`; audited `disarm` with reason
  "job end: ...", an `EV.Disarmed` for the UI). There is no moment of ARMED-and-idle after a
  cut, so the next Start (also F5 from any workspace) asks *Arm and start* again. A FAULT
  disarms as before. What keeps the arming: a **hold at a breakpoint** (PAUSED keeps the
  arming for Continue / Resume; after a fault reset the machine is disarmed and Resume asks
  once), a job that does not fire (Frame, Dry run, Backward/Forward leave the arming as it
  was), and **the queue between its sheets**: `QueueRunner` calls
  `ctl.keep_armed_after_next_job()` right before each sheet's start (withdrawn when the start is
  refused, and by any refused start, Stop, halt, fault or disarm); a sheet that ends normally
  then leaves the machine armed for the next sheet. A sheet that is stopped or fails disarms.
  The laser-test procedure does the same between its pulses (armed once at its *Arm* step; the
  last pulse disarms). A single laser test from the panel disarms after its pulse.
  `keep_armed_after_next_job` is not part of the plugin API.
* The queue disarms the machine when its last sheet is done (`QueueRunner(disarm=)`): the
  machine never stays armed unattended after a queue.
* `SafetyFSM` decides and transitions under one lock, and FAULT is left only by `reset()` (the
  operator) and `offline()` (the fault text stays latched and FAULT comes back on the next
  connect): a fault raised by the poll or monitor thread while a job ends or is held can no
  longer be overwritten by PAUSED / DISARMED (`tests/safety/test_fsm_fault_latch.py`).

Faults are raised by: link loss, a card alarm during a job, a stream fault (unexpected idle,
underrun, child died/stalled/lost its parent), a refused command inside a job, an interlock, an
uncaught exception anywhere (excepthooks), and a failed laser-off.

## 3. Command policy (every outgoing request)

`MotionController.transact` calls the supervisor's guard before every request. The request is
classified (`classify_request`):

| class | examples | allowed |
|---|---|---|
| READ | status, parameters | always |
| HALT | `[1, 0x1f, 2, ...]`, PWM/DA/laser-sync 0, outputs off, `[118, 5, 0]`, FIFO stop/clear, alarm reset | always |
| IO | non-laser outputs: gas valves (manual gas test), red light, follower, dust extraction, lube | connected |
| MOTION | jog, move, home, FIFO start, laser-off step frames, Z/follower moves, zero | not in FAULT/OFFLINE, not after a halt until a new operator action |
| EMISSION | step items with a duty, PWM duty > 0, DA > 0, laser outputs on (shutter/gate, `LGP.DOLaser*`, `LGP.DOLaserGate*`, `ProcessConfig.do_laser`), laser sync on, laser-source emission | armed, in ARMED or RUNNING |
| CONFIG | register 100, parameter blocks, fast map, firmware/byte downloads | not during a job |

**Off commands always pass.** The guard is direction-aware: anything that turns something off -
PWM duty 0, DA 0, an output to 0 (shutter close included), laser sync off, follower stop, axis
stop, FIFO stop/clear, alarm reset, laser-source emission off - is HALT class and is never
refused, in any state including FAULT and OFFLINE (`tests/safety/test_arming_and_preflight.py::
test_off_commands_always_pass`).  The laser button's release therefore always sends the PWM-off
pair, even when the press was refused.

**Which outputs need arming:** only the laser outputs (shutter/gate and the laser DOs).  Gas
valves and the other process outputs can be switched by hand while disarmed (they are still
switched off by every halt); the beam cannot come on without arming because PWM, DA, laser
sync, step duty and the shutter all need it.

**Output numbering (all 26 outputs):** outputs 1..10 are on the base board and go out as
`[9999, 2, mask, value]` (bit k = output k+1); outputs 11..26 are on the extended IO board,
`[9999, 13, mask, value]` (bit k = output 11+k). One helper, `protocol.frames.output_bit(port)`,
numbers them for the classifier, the halt, the guarded and process masks, the heartbeat and the
simulator; masks in the rebuild have bit n-1 = output n. A guarded output on any port 1..26 is
EMISSION class whether it is sent through the mailbox or as a FIFO item (`wire_emits`), and sub-2
bits 10..15 (no output on the base board) are classified as outputs 11..16 so the check fails
closed (`tests/safety/test_extended_io.py`, every port).

**The guarded mask fails closed:** an unreadable laser parameter (`LGP.DOLaser*`) or a failing
mask function guards every output except the heartbeat; with no laser output configured at all
(the default machine) every output that is not a named non-laser output (gas, red light,
dedust, lube, follow) is guarded. It is never 0.

Refusals raise `CommandRefused` (a `ControllerError`, code 9101) and are written to the audit
log. The UI, diag and devices get `ctl.card()`, a `CardHandle` without access to the socket,
the guard or `close`; `ctl.mc` is a deprecated alias of it. The streaming child applies the same
policy to its own socket (no emission unless the job was started armed; nothing after a cancel).
The laser source (`devices.laser`: `emission(True)`, `EMON`, `EMOD`, `ELE`) is refused unless the
machine is armed: every connected controller registers its own check and **all** must allow (a
second controller, such as the procedures' simulator rig, which does not register at all, can
never make a real source fire while the real machine is disarmed); a source can be bound to its
controller (`bind_guard`). `send()` checks the whole payload for an emission-on command, and the
raw `IpgLaser.query` takes one command only (CR, LF, `;` and control characters are refused) and
also guards the aiming laser (`ABN`, `EEABC`).

## 3a. Plugin trust boundary

Plugins are ordinary Python code in the application process: **they are trusted code with
machine authority**. Python cannot sandbox them (private attributes, `gc`, `ctypes`), and the card
protocol is unauthenticated, so a plugin (or any program on the PC or the machine network) can
open its own socket to the card. The command policy protects against *bugs* in trusted code, not
against hostile code; the wiring, the e-stop chain and the watchdog relay (§11) do.

What the software does guarantee is that **no route of the plugin context weakens the guard**,
so a well-meaning plugin stays on the supported, audited path (`ctx.window`, the main window
itself, is outside this: its `config` and `ctl` are the real ones, and the plugin rules forbid
using them, docs/dev/PLUGINS.md §6):

* `PluginContext.controller` is `controller.plugin_view`: the `MachineAPI` members only,
  read-only (every assignment refused), no `fsm`, no supervisor;
* the supervisor is private (`_sup`); a channel's guard is sealed (set once, never replaced or
  removed); the card handle returns plain forwarding functions (no bound methods, whose
  `__self__` was the raw channel) and holds the supervisor in a closure;
* `laser_enabled` and `require_homed` are read-only, `fsm.dry_run` can never be lifted again, and
  the safety tunables (`max_buffer_ms`, heartbeat output and rate, jog dead-man, child timeouts,
  the interlock configuration) change only through `configure_safety()` (bounded: a value
  outside the bounds is refused, never clamped; refused during a job; audited);
* `arm(reason=, source=)` is audited with its source. A plugin's arm (`source="plugin:<name>"`),
  fault reset, `operator_action` (it clears the halt latch), `heartbeat_hold` (either direction)
  and `configure_safety` need the
  controller's **plugin policy** (`set_plugin_policy(fn(source, action, reason))`, installed by
  the plugin allowlist UI); without one, or when it fails, they are refused and audited.
  Everything that moves still passes the start gate (§5a), the pre-flight and the guard.

`tests/safety/test_plugin_trust.py` registers the review's "evil" plugin and checks every public
route it used is closed and nothing emits while disarmed.


Plugin API 2 adds declared permissions (`rslaser-plugin.toml`, docs/dev/PLUGIN_STANDARD.md §5):
`ctx.controller` of a plugin that is not built in needs the service engineer's machine-authority
grant (and, with a manifest, `permissions.machine`), otherwise `PermissionError`; the plugin's
`ctx.config` writes only `plugin.<name>.*`, so it cannot grant itself authority, network hosts or
change a `safety.*` value through its context (`tests/safety/test_plugin_selfgrant.py`); the controller's plugin policy
above is unchanged and still refuses arm / reset / safety changes without the grant. The other
permissions (network hosts, secrets, the document, orders, queue) are enforced on the plugin
API the same way. They narrow the supported path; like the plugin view, they are not a security
boundary against hostile code. The plugin manager's verified installs (hashes, `RECORD`, pure
wheels, no module that shadows the core) protect the integrity of what is installed, not its
intent, and installing never enables.
## 4. `safe_halt()`

Sent through the **halt channel** (a second socket, 40 ms timeout, 2 sends, its own lock, so it
never waits behind a blocked transaction), every command on its own, best effort, in the order
of the original's program stop (parity `test_stop_sequence`):

1. decelerated stop `[1, 0x1f, 2, decel, 200000]`
2. PWM off `[9999, 3, LC.PtLaserFreq, 0, 0]`, `[9999, 17, ...]`
3. process and laser outputs off: `[9999, 2, mask, 0]` for outputs 1..10 and `[9999, 13, mask,
   0]` for the extended IO outputs 11..26 (gas valves, the process laser DO, the shutter/gate and
   the laser DOs; never the heartbeat)
4. follower stop `[118, 5, 0]`
5. FIFO stop (103 := 3), FIFO clear (103 := 1) (not for a pause)

A halt that did not get through completely is repeated every 0.5 s until it does (the link may
come back). After a halt nothing moves until the operator starts a new action (halt latch in the
guard), so a streamer racing the stop cannot restart the card. A request that moves or fires
and is still waiting for its reply when a halt comes is never sent again by the client's retry
policy (`MotionController.transact` asks the supervisor before every re-send; in the streaming
process the child's guard, which sees the cancel and its own halt): the motion a halt stopped
cannot follow it. Reads, halts and output-off commands keep the retry policy.

Called from: the job worker's `finally` (every exit except a verified complete run),
`disconnect()`, `closeEvent`, `atexit`, SIGINT/SIGTERM, `sys.excepthook` / `threading.excepthook`,
every FAULT, Stop, Pause (without the FIFO part), the jog dead-man fallback.

### 4a. Audit records never delay a halt (review fw F2)

The halt channel's guard writes an audit record (`command`, `channel="halt"`) for each halt
command before it is sent, and `safe_halt` writes the `halt` summary after the sequence. None of
this touches a file on the calling thread: `machine/logsetup.py` puts `rslaser.log` and
`audit.log` behind a `logging.handlers.QueueHandler`; the caller formats the record (its time
stamp is the time of the call) and enqueues it, and one writer thread (`rslaser-log`) writes the
files in order. A stalled disk (an antivirus-held write, a rollover on a slow disk) therefore
never delays a halt command or the GUI thread (`tests/safety/test_halt_not_behind_log_io.py`:
with every `audit.log` write stalled 250 ms, `safe_halt` takes ~1 ms instead of ~1.75 s, and the
first halt command reaches the card before the first audit write is done).

The trail stays complete and ordered in normal operation. The queue is drained at normal exit
(`atexit`; afterwards the exit hooks' own halts and records are written directly), in
`sys.excepthook` / `threading.excepthook` and after a signal's halt (`machine.lifecycle`,
bounded to 1 s each, after the halt). Records are written continuously, so at fault time the
writer is at most the stalled write behind. **The trade:** a hard kill (SIGKILL, power loss,
`os._exit`) can lose the records still queued; before, a record was on disk when `audit()`
returned. `crash.log` (`faulthandler`) is written directly and is not affected.

### 4b. Card loss: no command waits on the GUI thread (issue #5)

With the card switched off (an e-stop that cuts its power) one request waits out the retry
policy, ~3.5 s. The GUI thread never waits for it:

* operator commands given on the GUI thread (jog, jog release, outputs, laser, Reset alarm,
  fault reset, home, moves, Start/Resume, ...) are queued on **one** command worker
  (`controller/commands.py`), in order, so they reach the wire in the order given;
* Stop, Hold, `safe_halt`, a fault halt and the halt of Disconnect / window close never wait in
  that queue: they are latched at once and sent from their own thread at once;
* a queued command that moves or turns something on carries the start generation of the moment
  it was given: after a Stop / halt / fault it is dropped, and while it runs the guard refuses
  its motion and emission requests (a Stop always wins over queued and in-flight commands);
  off-commands (jog release, outputs off, laser off, alarm reset) are never dropped;
* once the monitor declared the link lost, the guard refuses every request that is not a pure
  halt class at once ("the card does not answer"), halt-class requests are still sent (once,
  one receive timeout, instead of the whole retry policy) and the monitor keeps repeating the
  full halt on the halt channel; a jog release then sends the full halt on the halt channel;
* the window closes at once; the disconnect (halt first, then the worker and poller joins) ends
  on the command worker, and the exit hooks halt again synchronously. Every halt sent from its
  own thread is waited for (bounded) before the channels close, so a disconnect never ends
  before the halts given ahead of it went out. The disconnect's events and command callbacks
  after the main loop are dropped, never run on the worker: the window's dispatcher and
  background calls are closed before its widgets are deleted (`ui/qtbridge.py`,
  `release_widgets`; a window handler run there corrupted the heap, exit codes -6 / -11,
  `tests/test_gui_teardown_threads.py`). The halts do not go through the dispatcher.

## 5. Pre-flight check

`ctl.preflight(action, document, ...)` returns errors (blocking) and warnings (acknowledged in
the dialog). The controller runs it itself before Start, Frame, Dry run, Resume, `move_to`,
Return-to-zero and Backward/Forward (with the exact extent of the compiled job); the UI runs it
first on the document to show the dialog.

| code | severity |
|---|---|
| `fault`, `alarm` | error |
| `not_homed` (X/Y status bit 15; policy `require_homed`, on for real cards, off for the simulator) | error |
| `not_armed` (the job fires the laser) | error |
| `layer_undefined` (no parameters in the document or the machine layer table; UI placeholders count as undefined) | error for a cut, warning laser-off |
| `out_of_travel` (card soft limits read back at connect, else `MAC*.SoftLimitMaxLen`) | error |
| `bad_geometry` (NaN/inf) | error |
| `open_contour` (one line with the count), `zero_length`, `travel_unknown`, `homed_unknown` | warning |
| `start_gate` (the start gate refused it, §5a) | error |
| `material_mismatch` (the sheet's material/thickness, from the queue entry or the nest, differs from the technology on a used layer; added by the Orders plugin as a pre-flight contributor and enforced by its `JobService` start guard) | error for a cut; the operator may override it for that one sheet with a confirmation, audited as `material_override` in `audit.log` (`machine/audit.py`) |
| `material_unverified` (a layer set by hand, a sheet without material), `technology_example` | warning |

The extent of a compiled job is translated to the head: the wire is relative steps, so from a
head away from the job's start it would run shifted by (head - start).

The dialog (UX audit W6) is titled with the action ("Before Start", "Before Frame", "Before Dry
run") and lists the issues grouped by kind, each with a severity icon **and** word (Error,
Warning, Info). Blocking errors offer their fix (*Choose technology…* opens the Process
workspace, *Home axes*, *Reset alarm*, *Arm laser*) and only *Close*; warnings need
"<Action> anyway" (*Dry run anyway*), Cancel is the default button. For a laser-off run (Frame,
Dry run, a move) the cutting-only warnings (`machine.preflight.CUTTING_ONLY`: undefined
layers, lead collisions, tipping, open contours) are information: shown when the dialog opens
for another reason, never to acknowledge. Errors are never demoted.

## 5a. The start gate

Every motion start goes through one check in the controller (`controller/parts/gate.py`) right
before the card gets the first command: Start, Dry run, Frame, laser test, Resume,
Backward/Forward, a planned job (`start_job`: the JobService's plan, the queue's sheets, the
procedures) and the absolute moves (`move_to`, `move_by`, Return-to-zero). It refuses when:

1. **a Stop or a halt happened since the request.** `start_generation()` changes on every Stop,
   halt (any path), fault, disarm, connect and disconnect. The `ControllerSubmitter` reads it when
   the operator presses Start and passes it to `start_job(plan, generation=)`, so a Stop while
   the plan still compiles cancels the start. `_run_job` checks it once more after making the
   job's cancel flag, and Stop always sets the current flag: a Stop racing with a start never
   lets the job run;
2. the controller is not connected, a fault is latched, a job worker runs, a jog or Go Origin is
   in progress, or the card, **read back at gate time**, is not idle (machine state 0, X/Y
   velocity 0) or reports an alarm;
3. **the head is not at the job's start** (0.05 mm, read back from the card): a plan made from a
   stale head position (a jog or a move during the compile) is refused, never run offset. Start,
   Frame, Resume and the laser test compile from the head read back from the card;
4. a breakpoint is pending and the start is a new job, not its Resume (plain moves stay allowed
   while paused: Resume rapids back from wherever the head is);
5. an interlock holds that would trip in the started state (door / gas for a cut, follower and
   laser alarm while armed), or the job fires the beam and the machine is not armed.

Backward/Forward begin with a laser-off rapid from the head (read back) to the breakpoint, so a
jog or a move while paused never shifts them, and they are pre-flighted on their whole extent.
`pause_mode="fifo"`: an alarm (e-stop) while held latches a FAULT, and Resume never releases the
hold in place; the hold becomes a breakpoint and the resume goes through the gate and the
re-pierce. The re-pierce uses the layer values the job was compiled with (`Job.layers`: the
document's merged with the machine layer table).

A refusal is logged, audited (`start_refused`) and becomes `last_preflight` (code `start_gate`),
which the UI shows like a pre-flight refusal (`tests/safety/test_start_gate.py`).

## 6. Streaming

* The card FIFO holds at most `max_buffer_ms` (default 1200 ms) of motion, prefill included:
  whatever happens to the PC or the link, the card runs on for at most that long.
* The streamer never restarts the FIFO on its own (only to release its own hold). An unexpected
  idle (external stop, alarm, FIFO dry) or an underrun (`watchdog_ms`) is a `StreamFault`.
* Every job ends with the end marker (FIFO op 3001, the last item of every program of the
  original). The card takes a FIFO that runs empty after it as the end of the program; a FIFO
  that runs empty anywhere else raises its "FIFO starvation" alarm (9005), which stops the job
  like every card alarm. The alarm is not masked or ignored at the end of a job: the first
  Frame that reached its end on the real card faulted there because the marker was missing
  (bring-up 2026-12-05, `tests/safety/test_job_end_marker.py`).
* `ProcessStreamer` (default for real cards): the child is the only user of the main connection
  during the job and relays the status. The child halts the card itself when `os.getppid()`
  changes, when the parent's heartbeat counter stops for 0.3 s, or when the card has not answered
  for `link_deadline_ms` (the shared hold / cancel / heartbeat flags have no cross-process lock,
  so a parent killed at any moment cannot leave the child blocked). The parent faults when the child dies or, once it has sent its first
  message, is silent for 0.5 s; the child's start-up (an interpreter start, often more than
  0.5 s on Windows) is bounded by `ProcessStreamer.startup_s` (20 s) instead, and the card
  holds nothing of the job before the child has spoken. The child says hello just before its
  first request (after its preparation and its sockets); until then the parent keeps polling
  the card itself and watches the link as when idle, so a dead link during the child's start-up
  is still noticed, and nobody's silence counts against the 0.5 s streaming deadline. Hold and
  cancel are shared-memory flags: the pause hold is visible to the child before the stop goes
  out. `multiprocessing.freeze_support()` is called for frozen builds.
* The job's packed wire reaches the child through a shared-memory block (`WireJob.share`), which
  the parent frees once the child has introduced itself and in its `finally` on every other exit
  (a dead child included); after a crash of the parent, multiprocessing's resource tracker
  (POSIX) or the OS (Windows) frees it. The child copies the wire out before it opens any
  socket; when the block is missing it says so in its hello and the parent faults the job
  (`StreamFault("handoff")`): nothing is streamed. The parent-death watch, the heartbeat and the
  child's own halt do not use the block.
* The parent's heartbeat counter is bumped every 20 ms by a thread of its own
  (`ProcessStreamer._heartbeat`), not by the relay loop that unpickles and dispatches the
  status messages; it is bumped only while the relay loop has run within the same 0.3 s, so it
  still means "the relay loop is alive" (a stuck relay loop stops it; the child then halts
  within 0.3 s + 0.3 s, `tests/safety/test_stream_robustness.py`). The 0.3 s parent timeout,
  the 0.5 s child watch, the 150 ms link deadline and the 1.2 s buffer cap are unchanged.
* While a job streams (in-thread streamer, streaming child and its parent), the heap that
  existed before it is frozen and automatic full (generation 2) garbage collections are off
  (`gc.freeze` plus a generation-2 threshold of 2^30, `stream.quiet_gc`); the young generations
  keep their automatic collections. (CPython 3.14.0-3.14.4's incremental collector crashes the
  process when it scans a thread's stack while a PySide6 deallocator has released the GIL, so on
  those versions rslaser turns its automatic collections off and a thread runs young and full
  collections instead, `rslaser._gcsafe`; that thread's full collections wait while `quiet_gc` is
  open; `stream.full_gc_held_off`.) A full collection of a large drawing's objects stopped every
  thread of the process for up to 1.3 s (review 2 §3.1). The GIL switch interval is 0.5 ms
  instead of 5 ms meanwhile (`rslaser._sched.responsive_gil`): with two CPU-bound threads in the parent
  (`tools/bench_stream.py --load 2`) the heartbeat had gaps up to 544 ms at 5 ms and the process
  streamer faulted `parent_lost` in 10 of 10 runs; at 0.5 ms the largest gap was 58 ms and 0 of
  20 runs faulted.

## 7. Link loss

While a job streams, no successful reply for `link_deadline_ms` (150 ms) latches FAULT (in the
process streamer the child detects it; the parent watches the child with 500 ms). While idle the
deadline is `idle_link_deadline_ms` (1.5 s), counted only while a request is unanswered, and from the end of a host stall at the latest
(a monitor wake-up more than 0.3 s late: a GUI thread held the interpreter for seconds, and the
requests timed out on the wall clock without the card being at fault). The halt is attempted at once and repeated; the card
can only run out what is buffered (≤ 1.2 s). The in-thread streamer prepares the job (wire copy,
timing, FIFO frames: about 0.1 s for 30 000 items, more on a slow PC) before the streaming
deadline applies, while the status poller still talks to the card (`JobStreamer.prepare`):
before, that preparation ran inside the 150 ms and latched a spurious "link lost" at the start of
long jobs on slow hosts.

A lost datagram is not a lost link. A register read whose reply has not come is sent again
after a third of the link deadline (50 ms at 150 ms), and again every 50 ms until it is
answered, on the streaming child's channel and on the main one (`read_retry_ms` in
`rslaser/controller/client.py`; on the main channel never more than a fifth of the idle deadline).
Under the vendor's retry policy a read waits 500 ms for its first send and then 3 x 500 ms for
its second without sending again, so on the real card (bring-up, 2026-12-05, a link that lost
about one datagram in 250) a single lost status reply latched "link lost" in a job, and two in
a row latched it on the idle machine every twenty minutes or so, with a card that answered the
halt 10 ms later. Reads only: a read changes nothing on the card, and the original re-sends it
too. A write waits as before (what the card does with a FIFO frame it receives twice is not
known, docs/dev/BENCH_CHECKS.md), so a FIFO write whose reply is lost in a job still ends it.
The deadlines are unchanged: a card that answers none of the sends faults after 150 ms in a job
and 1.5 s idle as before, and a read is given up after the same 3.5 s in all (at once when the
link watch has given the link up). Late replies of a read that was sent more than once are
dropped before the next request, and one that still arrives is skipped without using up or
restarting that request's wait.

The "link lost" text says what was waiting ("read of register 1000 sent 159 ms ago is
unanswered after 4 sends", or that no request was waiting: the process itself was held up), in
a job and idle. The streaming child reports its link counters (time-outs, re-sends, the longest
wait for a reply) with the fault and at the end of every job: `stream_link` in the audit log
and in the diagnostic bundle's `controller.json`, with the child's last requests at a fault.
The main channel's counters are in the bundle's `link` block with its last unanswered sends,
and in the audit log (`link_quality`, at most once a minute, only when a datagram was lost): a
link that loses datagrams shows there before it is bad enough to fault.

## 8. Interlocks, jog, Stop

* Interlocks (`InterlockConfig`, values `safety.*`): follower status word 1 non-zero (on-board
  FTC), gas-low input during a cut, laser-source alarm input when armed or running, door input
  during a cut. A trip latches FAULT and halts; an active interlock refuses arming and reset
  (the reset reads the follower words afresh, and a status without them never clears a
  follower alarm: unknown is not clear).
  The original has no readable laser-source alarm (docs/re/devices.md §4), so the source's alarm
  output must be wired to an input to be monitored.
* Hold-to-jog: a continuous jog needs a keep-alive (`jog_keepalive()`, sent every 100 ms by the
  run panel and by the pendant reader); without one for `jog_deadman_s` (0.5 s) the jog is
  stopped. Release, focus loss, panel hidden, Stop and pendant HID errors stop it at once.
  `jog_stop` is idempotent: a jog already stopped (by the dead-man, a Stop, a halt) sends no
  second stop sequence, so the wire matches the original's single stop.
* Stop never blocks the caller: it flags the cancel, a background thread sends the halt first,
  then waits for the worker. Global keys while a job runs: Space = Hold only, never continue (not
  while typing in a text field), Esc and F12 = Stop.  A held job continues only by Start /
  Continue (the button, or F5 on the Run workspace).  The motion-starting keys (F5 Start, F6
  Frame, Shift+F6 Dry run) act only while the Run workspace is showing and no text field has the
  focus; elsewhere they switch to the Run workspace and focus the button without starting
  anything; they never auto-repeat, and Space / Enter never press a focused Start, Frame, Dry run
  or Resume button (`rslaser/ui/shell/motion_keys.py`).  Stop is not gated: F12 and Esc stop from
  every workspace and from text fields.
* Esc = Stop applies in every window, dialogs included (decision of the UI evaluation, F10: the
  platform guides say Esc only cancels a dialog, but an operator reaching for Esc in a hurry must
  stop the machine wherever the focus is). In a dialog the key then goes on to the dialog too, so
  its own Esc = Cancel keeps working: one press stops the job and closes the dialog
  (`safety_ui._KeyFilter`, `tests/test_clipboard_undo.py`). In the main window the key is taken
  (Esc = deselect does not also run).

## 9. Simulator and fault injection

`CardSimulator(pessimistic=True)`: after a FIFO stop or a decelerated stop the card keeps
executing buffered items for `halt_lag_ms`; the beam keeps its state until an explicit PWM off;
a FIFO start is accepted while an alarm is latched; a jog or move decelerates over v²/2a after a
decelerated stop instead of stopping dead. In every mode the simulator models the output boards
exactly (sub 2 reaches outputs 1..10 only, sub 13 outputs 11..26) and reports a jog in progress
(machine state 2, axis velocity, live position), so it cannot hide a halt that misses the
extended board or a start during a jog. `sim.inject(...)` / `SimFaults`: `link_down`,
`request_loss`, `reply_loss`, `latency_ms`, `jitter_ms`, `duplicate_writes`, `fifo_reply_loss`
(the replies of the next n FIFO frames). What the card does with a FIFO frame it receives twice
(the client's re-send after a lost reply) is unknown and switchable, `duplicate_fifo`
(`accept-twice` by default, `dedupe`, `reject`; [Bench checks](dev/BENCH_CHECKS.md)). The safety
tests use the pessimistic mode. A halt completes the step being executed (the 1-pulse resume flake).
Like the card, the simulator raises "FIFO starvation" when the FIFO runs empty while it runs,
unless the last item executed was the end marker (`starvation_alarm`, on by default).

## 10. UI

State banner (ARMED amber with Disarm laser, DRY RUN and DISARMED grey with Arm laser, *Home
axes* while NOT HOMED; the dark slate of motion with a HOMING / MOVING / RUNNING chip while the
axes move, so "disarmed" never reads as "idle"; a violet SIMULATOR chip in every state, never red
or amber). While an alarm or a fault is active the banner is the one alarm block, the same on
every workspace (E-STOP and ALARM red, FAULT dark red, each with its own icon, a lost link with
a broken-link icon): the alarm or fault with its time, the remedy (`ui/safety_texts.py`) or the
reason a reset was refused, the laser's state as a chip, the one *Reset alarm* (also for a
fault: one block when a fault and alarms are both present) and Details; on the Run workspace
its state block carries the remedy and *Reset alarm* and the banner keeps the state only.
Details (the raw fault reason and the alarm list: the banners show a
plain headline, `machine/fault_text.py`, never card words, wire indices or deadlines), the
status bar never shows Ready while an alarm or fault is latched, a run bar at the bottom (not in
a scroll area, 56 px targets; one row, or two rows in a narrow window such as a half-screen one,
the break after Stop or later, where the wider row is narrowest: every control keeps its full text, size, order, keys and enabled rules,
none goes into an overflow menu or icon-only; checked at 1280×720 = 1920×1080 at 150 % and at
683 px wide, `tests/test_half_screen.py`; on the Run operator
screen, which is a workspace page in the shell's scroll area, Stop, Hold, Start, Frame, Dry run
and Arm are always in view, the resume and queue controls below them may need a vertical
scroll at that size), the laser fire button
only when armed, no file open / import / new document while a job runs, start-up homing as one
dialog asked on every connect ("Home now" / "Not now", "Not now" the default and the Escape
answer, the axes that move named, never "don't ask again": reconnecting never moves the axes
unprompted; "Go to origin" asks the same way), crash recovery as a dialog.  Recovery (deep review 2026-11, UX 6): the clean-exit marker is
written from the first session on; the dialog says exactly what Recover restores; the resume
point of a held job (`File/resume_point.json`, `rslaser/services/resume_point.py`) comes back only
when its document fingerprint matches the recovered document and the recompiled job reaches the
same position, and only as a *kept* point (no motion); on a real card it cannot be brought back
before a homing in this session (`ControllerFacade.restore_kept_breakpoint`, `home_first`), and
the resume itself is an ordinary resume: the controller's pre-flight and start gate (a laser
resume needs the machine armed; the Run screen's Resume asks to arm first).

## 11. Hardware watchdog ("PC alive")

`UiController(heartbeat_output=N, heartbeat_hz=5)` toggles card output N as a square wave
(N toggles 10 times a second at 5 Hz) through the halt channel while connected, and stops it
(output off) on FAULT, link loss and disconnect. Default: off (0).

Wiring concept: output N drives a **retriggerable watchdog relay** (a "missing pulse" detector,
e.g. a timer relay in retrigger mode with ~300-500 ms timeout) whose normally-open contact sits
in series in the laser-enable (interlock) chain of the source, and optionally the gas valve
supply. When the pulses stop (PC frozen, program killed, link lost, fault) the relay drops and
the laser cannot emit, whatever the card does with its buffered FIFO.

**Caveat:** this is a concept. The owner must choose a relay rated for the circuit, wire it
according to the laser source's interlock documentation and the machine's risk assessment, and
validate it with the laser physically disabled: pull the network cable mid-job, kill the
program, power off the PC, and check that the enable chain opens within the timeout. The MCC100's
own behaviour on link loss is unknown (docs/re/protocol.md §9) and must be bench-tested too.

## 12. Measured bounds (simulator, pessimistic mode)

See the tables at the top of `tests/safety/test_*.py` (each asserted) and the report of the
Wave 2 Safety track. Real hardware timing (link deadline, prefill cap) must be re-tuned on the
machine (architecture review P0-3 risk: underrun tuning).

## 13. Known limits

* The card's own link-loss reaction is unknown; the buffered motion (≤ 1.2 s) runs out.
* Whether a FIFO stop holds the beam on the real card is INFERRED; the halt sends PWM off
  explicitly.
* The application compiles in the JobService worker; only a direct `ctl.start()` (scripts,
  MachineAPI users) compiles on the caller's thread.
* Plugins are trusted code (§3a); the guard cannot stop hostile code in the process.
* Follower status bit layout is unknown: any non-zero alarm word trips.
* The audit and log files are written by a writer thread (§4a): a hard kill can lose the last
  queued records.
* Start interlocks installed by built-in plugins (the planned-quantity guard of `ext_diag`, the
  material guard of `orders`) fail closed: when such a plugin fails to load, a cut is refused
  with "Start is blocked: the <check> could not be installed" and the operator is told at
  start-up (`safety_ui.require_start_guards`). A script calling `ctl.start()` directly does not
  go through the JobService guards (as before).

## 14. Guided procedures (Wave 3)

The wizards of the Machine workspace (`rslaser.services.procedures`, docs/user/machine.md) keep
these rules:

* **Abort** is enabled in every step and always calls `safe_halt` (also when nothing moves),
  then the procedure's clean-up (disarm, follower calibration cancel, edge-seek mode cancel).
  A step that fails halts too; a step that fails *because* of the abort counts as aborted.
* A step that moves or fires starts only from its button and first calls
  `MachineAPI.operator_action(what)`: that clears the halt latch (§4) for this new operator
  action and nothing else (a latched FAULT still refuses motion in the guard).  Workers never
  clear the latch on their own.
* The laser power test arms only inside the procedure (with a confirmation before Arm and before
  Fire), and disarms at the end, on abort and on failure.  It is refused in dry-run mode, with
  alarms or a fault.
* `MachineAPI.heartbeat_hold(True)` stops the "PC alive" output (§11) for the commissioning
  test of the watchdog relay; it can only ever drop the relay.  The checklist releases it when
  the question is answered, aborted or finished.
* A dry run uses a private simulator controller; nothing is sent to the real card.

## 15. Automation, notifications and practice (Review 2)

Nothing outside the machine can start it.

* **The automation API** (`rslaser.api`, [dev/API.md](dev/API.md)) is off by default, on
  `127.0.0.1` by default, token-protected and limited like the LAN monitor. It serves a status
  dict and events the application publishes and has exactly one write: queue intake. It holds no
  controller, window or queue object, and an import-linter contract forbids `rslaser.api` (and
  `rslaser.notify`) to import the controller, the devices, the card protocol, the streamer,
  `machine.api` and `machine.safety`. There is no remote start, stop, hold, resume, arm, move,
  home or approval; control-sounding paths answer `403 no_remote_control`. A remote Stop is
  deliberately not offered: stopping belongs to the e-stop chain (§11) and the operator at the
  machine ([dev/API.md](dev/API.md#why-no-remote-stop)).
* **Intake needs the operator.** A job from the API or the CLI (`rslaser queue add`,
  `rslaser.services.intake`) waits in `pending.json`, never in `queue.json`, until the operator
  approves it on the Run screen; approval only adds a queue entry, which runs after **Sheet
  loaded: start** through the normal Start (arming, pre-flight, start gate). A submission carries
  no cutting parameters. Submissions, approvals and rejections are audited (`intake_*`).
* **The CLI** (`rslaser.cli`) has no controller: it compiles, estimates, nests, validates and
  converts files and never opens a card connection.
* **Notifications** (`rslaser.notify`) are send-only; nothing received can control the machine.
  Sending runs on its own thread with a bounded queue, so a slow server never blocks the GUI or
  the streamer.
* **Practice lessons** (`rslaser.services.practice`) refuse any controller that is not the
  simulator, inject their alarm through the simulator's e-stop input, and halt on abort; their
  jobs are recorded as `practice` and never count as production.

`tests/safety/test_automation_api.py` runs every method on every path against the real wiring
with a spy controller and asserts that nothing reaches a motion, arming or output method.
