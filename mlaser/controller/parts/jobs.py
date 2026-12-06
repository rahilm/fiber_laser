"""Job runner of the UI controller: compile, pre-flight, the worker, pause / resume / stop.

Safety behaviour (docs/SAFETY.md §3, §6):

* every action that moves the machine runs the pre-flight check first (:meth:`preflight`);
* the worker's ``finally`` halts the card (``SafetySupervisor.safe_halt``) on every exit other
  than a verified, complete run: cancel, stop, pause, a stream fault, a refused command, any
  exception;
* a fault during a tracked job keeps a breakpoint at the executed wire index, so after the
  reset the operator continues with Resume (laser-off rapid back, re-pierce, rest of the wire);
* :meth:`stop` never blocks the caller: it flags the cancel, then a background thread sends the
  halt first (halt channel) and only then waits for the worker;
* :meth:`pause` sets the hold (shared with the streaming child) **before** the program stop goes
  out, so the streamer never mistakes the pause for an unexpected idle;
* a job that fires the laser disarms the machine when it ends, is stopped or fails
  (:meth:`_end_job`, docs/SAFETY.md §2); a hold at a breakpoint keeps the arming for the resume,
  and the queue keeps it between its sheets (``keep_armed_after_next_job``).
"""
from __future__ import annotations

import logging
import threading
import time
from typing import Any, Callable, Optional

from ...machine import events as EV
from ...machine.audit import audit
from ...machine.jobphase import JobPhase
from ...machine.safety import SafetyState, wire_emits
from ...protocol import frames as F
from ..client import ControllerError
from ..commands import card_command
from ..supervisor import CommandRefused
from .motion import CANCEL_CMD
from ._shared import PartBase

P = JobPhase


class JobRunnerPart(PartBase):
    # ------------------------------------------------------------------ compile / pre-flight
    def _compile(self, document, selected_only: bool, dry_run: bool):
        from ...model import Document
        from ...nc import compile_job
        doc = document
        if selected_only:
            doc = Document(parts=[p for p in document.parts if p.selected], layers=document.layers,
                           version=document.version, extra=document.extra)
        doc = self.place(doc)
        return compile_job(doc, self.cam_params, self.machine, start=(self._s.x, self._s.y),
                           dry_run=dry_run or not self.laser_enabled, layers=self.layers)

    def place(self, document):
        """Job placement for the active coordinate system (MainApp FUN_0045cc20, see
        controller.coords): a shallow copy with ``extra["job_offset"]``; the edge-seek rotation
        (``extra["rotated"]``...) is centred on the placed origin.  No-op when ``coords`` is None."""
        if self.coords is None or not getattr(document, "parts", None):
            return document
        from ...model import Document
        head = (self._s.x, self._s.y)
        off = self.coords.job_offset(document.bbox(), head)
        extra = dict(document.extra)
        extra["job_offset"] = off
        if extra.get("rotated") and extra.get("rotate_center_is_origin", True):
            extra["rotate_center"] = self.coords.job_origin(head)
        return Document(parts=document.parts, layers=document.layers, version=document.version,
                        extra=extra)

    def travel_limits(self):
        """Card soft limits read back at connect, else the machine parameters."""
        from ...machine import preflight as PF
        sc = self.scaling
        lim = PF.travel_from_card(getattr(sc, "soft_limits", None), getattr(sc, "x_axis", 0),
                                  getattr(sc, "y_axis", 1)) if sc is not None else None
        return lim or PF.travel_from_machine(self.machine)

    def job_emits(self, job) -> bool:
        return (not getattr(job, "dry_run", False)) and wire_emits(job.wire, self._sup.guarded_outputs)

    def _refuse(self, rep) -> bool:
        refused = super()._refuse(rep)
        if refused:
            audit("preflight", logging.WARNING, action=rep.action, errors=[i.code for i in rep.errors])
        return refused

    # ------------------------------------------------------------------ start
    @card_command("start", drop_if_stale=True)
    def start(self, document, selected_only: bool = False) -> None:
        if self.breakpoint is not None and not self._busy():
            self.resume(document=document)       # refused when it is not the paused job's document
            return
        self._start_doc(document, selected_only, False, "process")

    @card_command("dry run", drop_if_stale=True)
    def dry_run(self, document) -> None:
        self._start_doc(document, False, True, "dry_run")

    def _fresh_head(self) -> tuple[float, float]:
        """The head position read from the card now (the poll's cached one when the read
        fails); also stored as the state's position, which compiles and placements use."""
        x, y = self._current_xy()
        with self._slock:
            self._s.x, self._s.y = x, y
        return x, y

    def head_position(self, fresh: bool = False) -> tuple[float, float]:
        """MachineAPI: the polled head position; ``fresh`` reads the card now (and stores it as
        the state's position) unless a job owns the link, and never on the GUI thread (a card
        read can take the link timeout: there the polled position is returned).  The pre-flight
        worker of Start asks for it: the poll's position is behind while the axes run out
        after a Stop."""
        if (fresh and self._mc is not None and not self._busy() and not self._sup.streaming
                and not self._on_ui_thread()):
            return self._fresh_head()
        s = self.state()
        return float(s.x), float(s.y)

    def _start_doc(self, document, selected_only, dry, mode) -> None:
        gen = self.start_generation()               # the request: a Stop from now on cancels it
        if not self._motion_ok("start"):
            return
        if self._busy():
            self._log("a job is already running")
            return
        if self.active_alarms:
            self._log("mp74: cannot start while alarms are active (Reset alarm first)")
            return
        if not getattr(document, "parts", None) or (selected_only and not any(p.selected for p in document.parts)):
            self._log("mp74: graphic data is empty, cannot start")
            return
        if not self._start_gate(mode if mode == "dry_run" else "start", generation=gen):
            return                                  # not idle (jog, move, coasting): no compile
        for fn in list(self.job_start_hooks):
            try:
                fn(document)
            except Exception as e:  # noqa: BLE001 - a hook must not stop the job
                self._log(f"job start hook failed: {e}")
        self._fresh_head()                          # compile from where the head is now
        try:
            job = self._compile(document, selected_only, dry)
        except Exception as e:  # noqa: BLE001 - surface CAM errors to the user
            self._log(f"compile failed: {e}", logging.WARNING)
            return
        if not job.wire:
            self._log("mp74: nothing to cut")
            return
        emits = self.job_emits(job)
        action = "start" if emits else "dry_run"
        rep = self.preflight(action, document, selected_only, job=job, emits=emits)
        if self._refuse(rep):
            return
        if not self._start_gate(action, job=job, generation=gen, emits=emits):
            return
        if job.dry_run and mode == "process":
            self._log("laser disabled: running the job as a dry run")
        self.document = document
        self._run_job(job, mode, job.summary(), emits=emits, generation=gen)

    @card_command("start", drop_if_stale=True)
    def start_job(self, job, generation: Optional[int] = None) -> bool:
        """Run a :class:`mlaser.services.jobs.PlannedJob` (the JobSubmitter protocol: the plan
        the canvas shows, compiled off the GUI thread) without recompiling it: connected, idle,
        no alarms, the job-start hooks with the unplaced document, the pre-flight on the plan,
        then the start gate (``generation`` = :meth:`start_generation` read when the operator
        asked for the start; a Stop or a halt since then refuses it, as does a head that moved
        away from the plan's start).  Returns True when the job started."""
        plan = job
        frame = plan.mode == "frame"
        action = "frame" if frame else "start"
        if not self._motion_ok(action):
            return False
        if self._busy():
            self._log("a job is already running")
            return False
        job = plan.job
        if frame:
            if self._refuse(self.preflight("frame", job=job, emits=False)):
                return False
            if not self._start_gate("frame", job=job, generation=generation):
                return False
            x0, y0, x1, y1 = plan.document.bbox()
            return self._run_job(job, "frame", f"frame {x1 - x0:.1f} x {y1 - y0:.1f} mm", track=False,
                                 generation=generation)
        if self.active_alarms:
            self._log("mp74: cannot start while alarms are active (Reset alarm first)")
            return False
        src = plan.source if plan.source is not None else plan.document
        for hook in list(self.job_start_hooks):
            try:
                hook(src)
            except Exception as e:  # noqa: BLE001 - a hook must not stop the job
                self._log(f"job start hook failed: {e}")
        if not job.wire:
            self._log("mp74: nothing to cut")
            return False
        emits = self.job_emits(job)
        action = "start" if emits else "dry_run"
        if self._refuse(self.preflight(action, src, plan.selected_only, job=job, emits=emits)):
            return False
        if not self._start_gate(action, job=job, generation=generation, emits=emits):
            return False
        if job.dry_run and plan.mode == "process":
            self._log("laser disabled: running the job as a dry run")
        self.document = src
        return self._run_job(job, plan.mode, job.summary(), emits=emits, generation=generation)

    @card_command("frame", drop_if_stale=True)
    def frame(self, document) -> None:
        """mp58 Frame: trace the job bounding box with the laser off."""
        gen = self.start_generation()
        if not self._motion_ok("frame") or self._busy():
            return
        if not self._start_gate("frame", generation=gen):
            return
        head = self._fresh_head()
        if hasattr(document, "bbox"):
            from ...nc.compiler import placed_document
            bb = placed_document(self.place(document)).bbox()
        else:
            bb = (0, 0, 0, 0)
        if bb == (0, 0, 0, 0):
            self._log("mp78: graphic data is empty, cannot go frame")
            return
        from ...nc import compile_frame
        job = compile_frame(bb, self.machine, head)
        if self._refuse(self.preflight("frame", job=job, emits=False)):
            return
        if not self._start_gate("frame", job=job, generation=gen):
            return
        self._run_job(job, "frame", f"frame {bb[2] - bb[0]:.1f} x {bb[3] - bb[1]:.1f} mm", track=False,
                      generation=gen)

    # ------------------------------------------------------------------ streaming
    def _halt_params(self):
        from ..supervisor import HaltParams
        return HaltParams(decel=self._decel_counts(), pwm_freq=int(self.machine.pt_laser_freq),
                          outputs_mask=self._process_outputs_mask(), follower=True)

    def _make_streamer(self, emits: bool):
        from dataclasses import asdict

        from ...protocol import frames as PF
        from .. import stream as S
        kw: dict[str, Any] = dict(max_buffer_ms=self.max_buffer_ms, pwm_freq=int(self.machine.pt_laser_freq))
        if self._use_process():
            policy = dict(armed=bool(emits and self.fsm.armed), guarded=self._sup.guarded_outputs,
                          halt=asdict(self._halt_params()), link_deadline_ms=self._sup.link_deadline_ms,
                          child_deadline_ms=self._sup.child_deadline_ms,
                          halt_timeout_ms=self._sup.halt_timeout_ms, parent_timeout_s=self.child_parent_timeout_s,
                          follower_regs=(PF.REG_ONBZF, PF.N_ONBZF) if (self._zf_type() and self.interlocks.cfg.follower) else None)
            ps = S.ProcessStreamer(self.cfg, self.position_ppm, policy=policy, stall_s=self.child_stall_s, **kw)
            ps.on_status = self._stream_status
            ps.on_alive = self._child_alive
            ps.on_link = self._stream_link
            ps.on_fault = lambda kind, why: self.raise_fault(f"streaming child: {kind}: {why}"
                                                             if kind != "link_lost" else f"link lost: {why}")
            return ps
        mc = self._mc
        if mc is None:                       # _start_worker refused this before the FSM moved
            raise ControllerError("hardware is not connected", F.ERR_TIMEOUT)
        js = S.JobStreamer(mc, clock=self.clock, **kw)
        js.on_status = self._stream_status
        return js

    def _child_alive(self) -> None:
        self._sup.child_seen = self.clock.monotonic()

    def _stream_link(self, rep: dict) -> None:
        """The streaming child's link report (with a "link lost" and at the end of every job):
        kept for the diagnostic bundle, and its counters written to the audit log (a warning
        when a reply was late enough for a time-out, or the link was lost)."""
        rep = {"t": time.time(), **rep}
        self.stream_link_reports.append(rep)
        bad = bool(rep.get("fault") or rep.get("timeouts") or rep.get("resends"))
        audit("stream_link", logging.WARNING if bad else logging.INFO,
              **{k: v for k, v in rep.items() if k not in ("t", "frames")})

    def _use_process(self) -> bool:
        if self.cfg.transport == "memory":
            return False                    # the in-memory simulator lives in this process
        if self.stream_process is not None:
            return bool(self.stream_process)
        return self.sim is None

    def _run_job(self, job, mode: str, what: str, track: bool = True, base_job=None,
                 offset: int = 0, after: Optional[Callable[[bool], None]] = None,
                 emits: Optional[bool] = None, resume: bool = False,
                 generation: Optional[int] = None) -> bool:
        """Stream ``job`` in a worker thread.  ``base_job``/``offset`` map the streaming wire index
        to the breakpoint job (resume jobs); ``track=False`` for frame/laser-test/aux moves.
        Returns False when the safety state refused the start (or a Stop came after the
        request ``generation``: the gate checked it, this closes the window up to the worker)."""
        # the job's cancel flag exists before the last generation check: a Stop that advances
        # the generation after the check sets this flag (stop() always sets the current one)
        self._cancel = threading.Event()
        if generation is not None and generation != self.start_generation():
            self._gate_refuse(mode, "Stop or a halt since the request (press Start again)")
            return False
        # the job phase (machine.jobphase): IDLE -> STARTING, atomically; refused while the
        # previous job's Stop or Hold is still being completed.  From here a Stop counts the
        # job as running: its worker starts with the cancel set and the Stop joins it (before,
        # a Stop in that window - 0.2-0.5 s on a slow runner for a resume - found no worker,
        # and the late one left a stale hold).  The poller shows the job's mode from here
        # (before the worker runs: it showed the card's idle status as "ready" in between, a
        # resume clears the breakpoint before this; Windows CI: "Ready", progress 0, 0.2 s after
        # Continue) until the worker's end (it showed "process" again after the end while the
        # worker thread was still finishing)
        self._take_hold_at_start()               # (a Hold kept for a start that failed)
        if not self._lc.begin_start(mode, f"{mode} start"):
            self._gate_refuse(mode, f"the previous job is still being ended ({self._lc.phase.value})")
            return False
        started = False
        try:
            return (started := self._start_worker(job, mode, what, track, base_job, offset, after,
                                                  emits, resume))
        finally:
            self._lc.end_start(started)
            self._refresh_mode()
            # a Hold pressed in the start window is made now that the worker runs (a Stop
            # meanwhile: the phase is STOPPING, the Hold does nothing)
            if self._take_hold_at_start() and started:
                self.pause()

    def _take_hold_at_start(self) -> bool:
        with self._hold_at_start_lock:
            kept, self._hold_at_start = self._hold_at_start, False
            return kept

    def _start_worker(self, job, mode, what, track, base_job, offset, after, emits, resume) -> bool:
        if emits is None:
            emits = self.job_emits(job)
        if self._mc is None and not self._use_process():
            # disconnected since the start gate: refused before the FSM moves (the in-thread
            # streamer needs the main channel; it used to fail in the worker)
            self._log(f"{mode} refused: the card is not connected", logging.WARNING)
            audit("start_refused", logging.WARNING, mode=mode, reason="not connected")
            return False
        why = self.fsm.job_started(bool(emits))
        if why:
            self._log(why, logging.WARNING)
            audit("start_refused", logging.WARNING, mode=mode, reason=why)
            return False
        self._sup.clear_latch(f"{mode} start")
        if base_job is None and track:
            self.job = job
        self._bp_job = (base_job or job) if track else None
        self._run_job_obj = job
        self._run_offset = offset
        self._exec_index = -1
        self._program_ran = True             # VM +0x38 (FUN_10055840, event 9 "start manu")
        if self._lc.phase is not P.STOPPING:
            self._stop_reason = ""           # (a Stop in the start window keeps its reason)
        self._job_emits = bool(emits)
        keep_armed = self._take_keep_armed()     # the queue's sheet / the laser-test series
        with self._slock:
            self._s.mode = self._derive_mode()
            self._s.progress, self._s.job_index = 0.0, -1
            self._s.outputs["laser"] = False     # updated from the executed step's laser byte
        self._log(f"{mode}: {what}")
        audit("job_start", mode=mode, what=what[:160], emits=bool(emits), armed=self.fsm.armed,
              items=len(job.wire), track=track)
        streamer = self._make_streamer(bool(emits))
        self._streamer = streamer
        if hasattr(streamer, "on_event"):
            streamer.on_event = self._stream_event
        markers = (base_job or job).markers
        f0 = (self._sup.fifo_frames, self._sup.fifo_emitting)
        if track and not resume:
            self.kept_breakpoint = None          # a new tracked job: the kept point is history
        self.events.publish(EV.JobStarted(mode, what, resume=resume, tracked=track))
        last_pub = [0.0]

        def progress(frac, idx):
            self._exec_index = idx
            bidx = idx + offset
            k = -1
            for j, (wi, _p, _c) in enumerate(markers):
                if wi <= bidx:
                    k = j
            w = job.wire[idx] if 0 <= idx < len(job.wire) else None
            on = bool(w and (w[0] & 0xFFFF) == F.OP_STEP and (w[1] >> 16) & 0xFF)
            with self._slock:
                self._s.progress, self._s.job_index = frac, k
                self._s.outputs["laser"] = on and frac < 1.0
            now = self.clock.monotonic()
            if now - last_pub[0] >= 0.1 or frac >= 1.0:
                last_pub[0] = now
                self.events.publish(EV.JobProgress(mode, frac, k))

        def work():
            t0 = self.clock.monotonic()
            ok = False
            reason = "done"
            try:
                # the host-side preparation (wire copy, timing, frames) runs while the poller
                # still talks to the card: once ``streaming`` is set the streaming link deadline
                # counts from the card's last reply (supervisor.deadline_s)
                if hasattr(streamer, "prepare"):
                    streamer.prepare(job, cancel=self._cancel)
                if self._cancel.is_set():
                    # a Stop / Hold / fault during the preparation: it has halted the card
                    # already; leave before the streaming deadline, the process signal and
                    # the FIFO reset (perf review 2026-11-09, finding 2).  The end below
                    # still halts once more and sends its "off" commands, as after any job
                    # that did not finish: they cost milliseconds and never depend on the
                    # first halt having arrived
                    reason = self._stop_reason or ("paused" if self._pausing() else "stopped")
                    self._log(f"{mode} stopped" if reason != "paused" else f"{mode} paused")
                    return
                # process streamer: the parent's link watch starts with the child's first
                # message (0 = not seen yet; the child's start-up is bounded by
                # ProcessStreamer.startup_s, and the card has nothing of this job before it)
                self._sup.child_seen = 0.0
                self._sup.streaming = "process" if self._use_process() else "thread"
                self._process_signal(True)
                streamer.run_job(job, progress, self._cancel, self._held)
                if self._cancel.is_set():
                    reason = self._stop_reason or ("paused" if self._pausing() else "stopped")
                    self._log(f"{mode} stopped" if reason != "paused" else f"{mode} paused")
                else:
                    ok = True
                    self._log(f"done: {mode} in {self.clock.monotonic() - t0:.1f} s")
                    if track:
                        self.breakpoint = None
            except CommandRefused as e:
                reason = f"refused: {e.reason}"
                if not self._cancel.is_set() and not self._pausing():
                    self.raise_fault(f"{mode}: a command was refused ({e.reason})")
            except ControllerError as e:            # StreamFault, link errors, timeouts
                reason = f"fault: {e}"
                if self._cancel.is_set() and not self.fsm.faulted:
                    reason = self._stop_reason or "stopped"
                else:
                    self.raise_fault(f"{mode} aborted: {e}")
            except BaseException as e:  # noqa: BLE001 - every exit path ends in a safe state
                reason = f"error: {type(e).__name__}: {e}"
                logging.getLogger("mlaser.controller").exception("job worker")
                self.raise_fault(f"{mode}: unexpected error {type(e).__name__}: {e}")
            finally:
                if self._sup.streaming == "process" and self._mc is not None and self._sup.child_seen:
                    # the child owned the link during the job and relayed the card's status
                    # until child_seen; the parent's own connection last heard the card before
                    # the job, so without this the idle deadline (1.5 s) counted the whole job
                    # as silence and a stop / hold right after it read as a lost link
                    self._mc.last_ok = max(self._mc.last_ok, self._sup.child_seen)
                self._sup.streaming = None
                if not ok:
                    self._sup.safe_halt(f"{mode} ended: {reason}", pause=self._pausing())
                self._exec_index = getattr(streamer, "exec_index", self._exec_index)
                b = getattr(streamer, "buf", None)
                self.stream_stats = b if isinstance(b, dict) else (b.__dict__.copy() if b else {})
                frames = self._sup.fifo_frames - f0[0]
                audit("fifo", mode=mode, frames=frames, emitting=self._sup.fifo_emitting - f0[1],
                      ok=ok, reason=reason[:160])
                if (not ok and track and self._bp_job is not None and self.fsm.faulted
                        and self.breakpoint is None and not self._pausing()):
                    # keep the place: after the reset, Resume continues here with a re-pierce
                    idx = max(0, min(len(self._bp_job.wire), self._exec_index + offset))
                    try:
                        self._set_breakpoint(self._bp_job, idx, f"fault: {self.fsm.fault}")
                    except Exception:  # noqa: BLE001
                        logging.getLogger("mlaser.controller").exception("breakpoint after fault")
                # the process-signal output (DO.ManuSignal) goes off 200 ms after a normal end,
                # at once otherwise (owner's capture: [9999, 2, 1, 0] 0.2 s after 103 := 3)
                self._gas_da_off()
                if ok and not self._cancel.is_set():
                    self.clock.sleep(0.2)
                self._process_signal(False)
                with self._slock:
                    self._s.outputs["laser"] = False
                # the stream is over: RUNNING / HOLDING -> IDLE; a Hold (PAUSING) or a
                # Stop (STOPPING) ends the phase itself once it has joined this worker
                self._lc.worker_ended(f"{mode} worker ended: {reason}"[:80])
                self._refresh_mode()
                if after is not None:
                    try:
                        after(ok)
                    except Exception as e:  # noqa: BLE001
                        self._log(f"{mode}: {e}")
                if not self.fsm.faulted and not self._pausing():
                    if self.breakpoint is not None:
                        self.fsm.job_paused()
                    else:
                        self._end_job(reason, bool(emits), keep_armed=ok and keep_armed)
                self.events.publish(EV.JobFinished(mode, ok, reason, resume=resume, tracked=track,
                                                   duration_s=self.clock.monotonic() - t0))

        self._worker = threading.Thread(target=work, name="mlaser-job", daemon=True)
        self._worker.start()
        return True

    # ------------------------------------------------------------------ the job phase
    def job_phase(self) -> JobPhase:
        """The job lifecycle's phase (machine.jobphase): IDLE, STARTING, RUNNING, HOLDING,
        PAUSING, STOPPING, or AT_BREAKPOINT (idle with a breakpoint kept for Resume)."""
        ph = self._lc.phase
        if ph is P.IDLE and self.breakpoint is not None:
            return P.AT_BREAKPOINT
        return ph

    def _held(self) -> bool:
        """The streamer's hold (shared with the streaming child): HOLDING, PAUSING, STOPPING."""
        return self._lc.state.hold

    def _pausing(self) -> bool:
        """A Hold is taking the breakpoint (PAUSING)."""
        return self._lc.phase is P.PAUSING

    def _end_job(self, reason: str, emits: bool, keep_armed: bool = False) -> None:
        """The FSM's job end.  A job that fired the laser disarms with it (done, stopped or
        failed: the machine never stays armed idle after a cut, UX review finding 1), in the same
        step as the end, unless the queue keeps the arming for its next sheet (``keep_armed``,
        a sheet that ended normally; the queue disarms after its last sheet)."""
        disarm = bool(emits) and not keep_armed
        was = self.fsm.armed
        self.fsm.job_ended(reason, disarm=disarm)
        if disarm and was and not self.fsm.armed:
            audit("disarm", reason=f"job end: {reason}"[:160])
            self._log("disarmed: laser emission disabled (the job ended)")

    def _process_signal(self, on: bool) -> None:
        """The "process signal" output (DO.ManuSignal: a tower light, a dust extractor...): on
        while any job runs, Frame included, as the original does ([9999, 2, 1<<p, v<<p] right after
        the FIFO start, off 0.2 s after the end).  Best effort: a failure is logged, never fatal;
        a guarded (laser) port is never switched by this."""
        n = int(self.output_map.get("process", 0) or 0)
        if not n or self._mc is None or not self._sup.link_ok:
            return                  # link lost: the halt (retried by the monitor) covers outputs
        if on and self._port_guarded(n):
            self._log(f"process signal: output {n} is a guarded laser output, not switched", logging.WARNING)
            return
        if self._try("process signal", self._mc.set_output, n, bool(on)):
            with self._slock:
                if "process" in self._s.outputs:
                    self._s.outputs["process"] = bool(on)

    def _gas_da_off(self) -> None:
        """Proportional gas valve DA(s) to 0 after every job, Frame included (owner's capture of
        the original: [9999, 4, 1, 0] right after 103 := 3, with MGP.RatioO2 = DA port 2).  A DA
        value of 0 is a halt-class command; a failure is logged, never fatal."""
        pc = getattr(self.machine, "process", None)
        if self._mc is None or pc is None or not self._sup.link_ok:
            return                  # link lost: each write would wait out the retry policy
        for port in sorted({int(p) for p in getattr(pc, "ratio_da", ()) or () if p in (1, 2)}):
            self._try("gas pressure off", self._mc.set_da, port, 0)

    def _stream_event(self, kind, *a) -> None:
        if kind == "underrun":
            self._log(f"FIFO watchdog: only {a[1]:.0f} ms of motion buffered at wire {a[0]} - "
                      "laser off and FIFO stopped (FAULT, continue from the breakpoint)", logging.ERROR)

    def wait_job(self, timeout: float = 60.0) -> bool:
        """Block until the running job's worker ends (tests / scripting)."""
        if self._worker is None:
            return True
        self._worker.join(timeout)
        return not self._worker.is_alive()

    # ------------------------------------------------------------------ fault
    def raise_fault(self, reason: str) -> None:
        """Latch a FAULT: halt the card at once (halt channel), cancel the job (the worker keeps a
        breakpoint), publish the state change.  Callable from any thread."""
        first = self.fsm.raise_fault(reason)
        self._invalidate_starts("fault")
        from ...machine.fault_text import headline
        self._log(headline(reason), logging.ERROR,
                  detail=f"FAULT: {reason}" if first else f"(fault already latched) {reason}")
        audit("fault", logging.ERROR, reason=reason, first=first, job=self._busy())
        if self._busy():
            st = self._streamer
            if st is not None and hasattr(st, "set_cancel"):
                st.set_cancel()
            self._cancel.set()
        self._jogging = None
        self._jog_active = False
        if self._sup.connected:
            self._halt_now(f"fault: {reason}")

    def _halt_now(self, reason: str, pause: bool = False) -> None:
        """The supervisor halt; on the GUI thread its sequence goes out from its own thread at
        once (counted and latched here first), never queued behind other commands."""
        if self._offload():
            self._sup.safe_halt_soon(reason, pause=pause)
        else:
            self._sup.safe_halt(reason, pause=pause)

    @card_command("fault reset")
    def reset_fault(self) -> bool:
        """Operator reset of a latched FAULT: link must answer, the card alarms are cleared
        (``[9999, 5, 0, 0]``) and must stay clear, no interlock may hold.  The machine is
        disarmed afterwards; a breakpoint is kept for Resume, and with it the job stays active
        (FSM PAUSED, :meth:`job_active`): the document stays locked until Resume or Stop."""
        if not self.fsm.faulted and not self.fsm.fault:
            return True
        if self._busy():
            self._log("fault reset refused: the job worker is still stopping")
            return False
        mc = self._mc
        if self._sup.connected:
            if mc is None:                   # disconnected since the check
                self._log("fault reset refused: the card is not connected", logging.WARNING)
                return False
            try:
                mc.reset_alarms()
                st = mc.read_status()
            except (ControllerError, OSError) as e:
                self._log(f"fault reset refused: the card does not answer ({e})", logging.WARNING)
                return False
            from .. import alarms as A
            left = A.from_status(st)
            if left:
                self._log("fault reset refused: card alarm still active: "
                          + ", ".join(a.text_en for a in left), logging.WARNING)
                return False
            # the interlocks as they are now, follower words included (a fresh read): without
            # them the follower alarm used to drop out of the active set and the reset passed
            # while it still held (timing-dependent: the evaluation is rate-limited)
            self._zf_read_t = 0.0
            zf = self._read_follower(mc)
            self._apply_status(st, zf)
            self.interlocks.evaluate(st, zf, follower_present=bool(self._zf_type()),
                                     job_active=self.job_active(), emitting=False,
                                     armed=self.fsm.armed, force=True)
        why = self.interlocks.blocking_arm()
        if why:
            self._log(f"fault reset refused: interlock active: {why}", logging.WARNING)
            return False
        reason = self.fsm.fault
        self.fsm.reset(paused=self.breakpoint is not None)
        self._sup.clear_latch("fault reset")
        audit("fault_reset", reason=reason)
        self._log("fault reset: the machine is disarmed" + (" (breakpoint kept: Resume continues there)"
                                                            if self.breakpoint is not None else ""))
        self._refresh_mode()                 # "pause" with the breakpoint, else "ready"
        return True

    def safe_halt(self, reason: str = "") -> None:
        """Stop motion, PWM 0, process outputs off, follower stop, FIFO stop + clear (each
        command independent), and stop the worker without waiting for it."""
        self._invalidate_starts("safe_halt")
        st = self._streamer
        busy = self._busy()
        if busy and st is not None and hasattr(st, "set_cancel"):
            # the streaming child first (a shared-memory flag, no wait): its re-send check reads
            # it, so a FIFO frame waiting for its reply is never sent again after this halt has
            # reached the card (raise_fault and the Hold do the same)
            st.set_cancel()
        if self._sup.connected:
            self._halt_now(reason or "safe_halt")
        self._jogging = None
        self._jog_active = False
        if busy or self._busy():
            self._stop_reason = reason or "safe_halt"
            if st is not None and hasattr(st, "set_cancel"):
                st.set_cancel()
            self._cancel.set()

    # ------------------------------------------------------------------ pause / resume / stop
    def pause(self) -> None:
        """Pause.  ``pause_mode="breakpoint"`` (original, MainApp FUN_005b9a60): stop the program
        ("vm stop manu": decelerated stop, PWM and process outputs off, follower stop), keep the
        executed wire index as the breakpoint and write AutosaveParam.  ``"fifo"``: 103 := 3 and
        keep streaming (INFERRED phase-1 behaviour, exact continuation).  The hold is set before
        the stop is sent."""
        if self._lc.phase is P.STARTING:
            # a Hold in the start window (before the worker runs: 0.2-0.5 s on a slow machine,
            # more with the spawned streamer) was dropped: the job ran on (Windows CI, a Hold
            # right after Start).  It is kept, and _run_job makes it when the window closes
            with self._hold_at_start_lock:
                self._hold_at_start = True
            if self._lc.phase is P.STARTING or not self._take_hold_at_start():
                return                              # (closed meanwhile and not taken: made here)
        if not self._busy():
            return
        # hold first (shared with the child): RUNNING -> HOLDING / PAUSING in one locked step
        # (a second Hold, or a Hold during a Stop, finds the phase taken and does nothing)
        if not self._lc.go(P.HOLDING if self.pause_mode == "fifo" else P.PAUSING, "hold",
                           frm=(P.RUNNING,)):
            return
        st = self._streamer
        if st is not None and hasattr(st, "set_hold"):
            st.set_hold(True)
        if self.pause_mode == "fifo":
            hc = self._sup._halt_channel()
            self._try("pause", hc.fifo_stop) if hc is not None else None
            self._refresh_mode()
            self.fsm.job_paused()
            self._log("paused (FIFO stop)")
            return
        self._pause_to_breakpoint()

    def _pause_to_breakpoint(self, blocking: bool = False) -> None:
        """The breakpoint pause: cancel the stream, halt (pause halt), keep the executed wire
        index as the breakpoint once the worker ended (``blocking``: wait for it here)."""
        st = self._streamer
        bp_job, offset = self._bp_job, self._run_offset
        self._lc.go(P.PAUSING, "hold to a breakpoint", frm=(P.RUNNING, P.HOLDING, P.PAUSING))
        self._stop_reason = "paused"
        # cancel the stream BEFORE latching the halt: a request already in flight is otherwise
        # refused by the latch while _cancel is still clear, which the worker took for a fault
        # (Hold sometimes latched FAULT under load; Wave 3 Run-track finding)
        self._cancel.set()
        if st is not None and hasattr(st, "set_cancel"):
            st.set_cancel()
        if not blocking and self._offload():
            # the GUI's Hold: the hold and the cancel are set above; the pause halt (halt
            # channel: up to ~0.6 s with the card off) and the wait for the worker go on in
            # their own thread at once, never behind the command queue
            self._sup._mark_halt("pause", True)

            def halt_then_finish() -> None:
                self._sup._send_halt("pause", True)
                self._pause_finish(bp_job, offset, False)
            self._sup.send_soon(halt_then_finish, "mlaser-pause")
            return
        self._sup.safe_halt("pause", pause=True)
        self._pause_finish(bp_job, offset, blocking)

    def _pause_finish(self, bp_job, offset: int, blocking: bool) -> None:
        """The rest of :meth:`_pause_to_breakpoint` once the pause halt went out."""
        def finish():
            if self._worker is not None:
                self._worker.join(timeout=10.0)
            if bp_job is None:                    # frame / laser test: a plain stop
                self._lc.end_job("hold of a job without a breakpoint: stopped", frm=(P.PAUSING,))
                hc = self._sup._halt_channel()
                if hc is not None:
                    self._try("stop", hc.fifo_clear)
                self._refresh_mode()
                if not self.fsm.faulted:
                    self._end_job("stopped", self._job_emits)
                self._log("stopped")
                return
            idx = max(0, min(len(bp_job.wire), self._exec_index + offset))
            self._set_breakpoint(bp_job, idx, "send pause manu cmd")
            if not self.fsm.faulted:
                self.fsm.job_paused()
            self._lc.end_job("breakpoint kept", frm=(P.PAUSING,))

        w = self._worker
        if w is not None and w is not threading.current_thread():
            w.join(timeout=10.0 if blocking else 0.5)
        if w is None or not w.is_alive():
            finish()
        else:
            threading.Thread(target=finish, name="mlaser-pause", daemon=True).start()

    def _set_breakpoint(self, job, idx: int, why: str) -> None:
        from ...nc.resume import Breakpoint, BreakpointStore, document_key, position_mm
        hc = self._sup._halt_channel()
        if hc is not None:
            self._try("pause", hc.fifo_clear)
        x, y = position_mm(job, idx)
        try:
            key = document_key(self.document)
        except Exception:  # noqa: BLE001 - unknown: Resume then cannot compare (logged)
            key = ""
        self.breakpoint = Breakpoint(job, idx, x, y, doc_key=key)
        with self._slock:
            # what _derive_mode shows once the worker has ended (a fault's breakpoint is taken
            # in the worker's end, while it still counts as running)
            self._s.mode = "pause"
            self._s.outputs["laser"] = False
        if self.autosave_dir:
            try:
                if self._store is None:
                    self._store = BreakpointStore(self.autosave_dir)
                self._store.save_job_point(job, idx, (self._s.x, self._s.y))
            except OSError as e:
                self._log(f"AutosaveParam not written: {e}")
        from ... import i18n
        self._log(i18n.tr("log.paused_at" if why.startswith("send pause") else "log.stopped_at_fault",
                          x=f"{x:.1f}", y=f"{y:.1f}"),
                  detail=f"paused ({why}): breakpoint at wire {idx} ({x:.3f}, {y:.3f})")
        self.kept_breakpoint = None          # a new resume point replaces a kept one (W17)
        audit("breakpoint", index=idx, x=round(x, 3), y=round(y, 3), why=why[:120])
        self.events.publish(EV.BreakpointChanged(self.breakpoint))

    @card_command("resume", drop_if_stale=True)
    def resume(self, mode: str = "exact", document=None) -> None:
        """Continue from the breakpoint: laser-off rapid from the head back to it, the
        contour's start-cut (re-pierce) there, then the rest of the wire.  Refused while a
        fault is latched; it passes the pre-flight (travel, homed, alarms, arming when it fires)
        and the start gate.  ``document``: the document open now - refused when it is not the
        one the paused job was started from (open it again, or Stop to drop the breakpoint).

        ``pause_mode="fifo"``: the FIFO hold is not released in place (the beam would restart
        mid-contour with no checks); the hold becomes a breakpoint first (the stream is
        cancelled and the card halted) and the resume runs from it like any other."""
        if self._busy() and self._held():
            if self.fsm.faulted:
                self._log(f"resume refused: a fault is latched ({self.fsm.fault})")
                return
            if self._cancel.is_set() and not self._pausing():
                # a Stop (or a disarm, which stops a laser job) is ending the held job: turning
                # the hold into a breakpoint now would keep the place the operator dropped
                # (it raced with the stop: the stop's worker join decided which one won)
                self._log("resume refused: the job is being stopped")
                return
            if self.pause_mode == "fifo" and not self._pausing():
                self._log("resume from the FIFO hold: continuing through a breakpoint (re-pierce)")
                self._pause_to_breakpoint(blocking=True)
                if self._busy() or self.breakpoint is None:
                    self._log("resume refused: the held job did not stop in time", logging.WARNING)
                    return
            else:
                return                             # a breakpoint pause is still being taken
        gen = self.start_generation()
        bp = self.breakpoint
        if bp is None or self._busy() or not self._motion_ok("resume"):
            return
        if self._lc.phase is not P.IDLE:
            # the Hold is still taking the breakpoint, or a Stop is ending the job
            self._log(f"resume refused: the job is being {self._lc.phase.value}")
            return
        if self.active_alarms:
            self._log("cannot resume while alarms are active (Clear Alarm first)")
            return
        if document is not None and bp.doc_key:
            from ...nc.resume import document_key
            if document_key(document) != bp.doc_key:
                self._gate_refuse("resume", "the open document is not the one the paused job was "
                                  "started from: open that document again, or Stop to abandon the breakpoint")
                return
        if not self._start_gate("resume", generation=gen, resume=True):
            return
        from ...nc.resume import resume_job
        head = self._fresh_head()                   # the laser-off rapid back starts here
        rj = resume_job(bp.job, bp.index, head, mode=mode, doc=self.document)
        emits = self.job_emits(rj)
        if self._refuse(self.preflight("resume", self.document, job=rj, emits=emits)):
            return
        if not self._start_gate("resume", job=rj, generation=gen, emits=emits, resume=True):
            return
        self.breakpoint = None
        self.events.publish(EV.BreakpointChanged(None))
        if not self._run_job(rj, bp.mode, f"resume from wire {bp.index}", base_job=bp.job,
                             offset=-rj.resume_offset, emits=emits, resume=True, generation=gen):
            self.breakpoint = bp                   # refused by the safety state: keep it
            self._refresh_mode()
            self.events.publish(EV.BreakpointChanged(bp))

    @card_command("resume", drop_if_stale=True)
    def resume_saved(self, document, autosave_dir: Optional[str] = None, mode: str = "contour") -> bool:
        """BreakCon after a restart: compile ``document`` and continue from the newest
        AutosaveParam record (rebuild index convention, see mlaser.nc.resume)."""
        from ...nc.resume import Breakpoint, BreakpointStore, document_key, position_mm
        d = autosave_dir or self.autosave_dir
        if not d or not self._ok():
            return False
        store = BreakpointStore(d)
        self.document = document
        job = self._compile(document, False, False)
        idx = store.wire_index(job)
        if idx is None:
            self._log("no breakpoint record found")
            return False
        x, y = position_mm(job, idx)
        self.job = job
        self.breakpoint = Breakpoint(job, idx, x, y, doc_key=document_key(document))
        self.events.publish(EV.BreakpointChanged(self.breakpoint))
        self.resume(mode)
        return True

    def stop(self, wait: bool = False) -> threading.Event:
        """停止 (mp56, CManuPanel::OnStopBtn FUN_005ba0d0, O); never blocks the caller (returns
        an Event set when the stop is complete; ``wait=True`` waits for it).

        * Job running or paused: the cancel is flagged at once, then (background thread) the halt
          goes out first through the halt channel - the program stop ("vm stop manu":
          decelerated stop, PWM off ``[9999, 3|17, LC.PtLaserFreq, 0, 0]``, process outputs off,
          follower stop), FIFO stop and clear - and only then the worker is joined.
        * No job (job state 0): CNCModule +0xe8 ``[101]`` (follower cancel, FUN_1002c460) when
          the follower link is up (NC +0x34; the on-board follower shares the card link), then
          CNCModule +0x58 with no program on the card = "vm stop jog" (:meth:`_vm_stop_jog`:
          ``[1, 0x1f, 2, decel, 200000]``, 103 := 3, 103 := 1).  A job paused at a breakpoint
          (state 11) skips the ``[101]``.
        """
        done = threading.Event()
        # first: every start requested before this Stop is stale (a plan still compiling, a
        # start between its gate and its worker: _run_job checks it after making its cancel
        # flag, which is set just below)
        self._invalidate_starts("stop")
        # a job between its start and its worker counts as running: its worker starts with the
        # cancel flag set below and is joined (before, a Stop in that window - 0.2-0.5 s on a
        # slow runner for a resume - found no worker, and the late one left a stale hold)
        ph = self._lc.state
        running = self._busy() or ph.starting
        # a Hold that is still taking its breakpoint: this Stop waits for its end (do_stop)
        pausing = ph.phase is P.PAUSING
        self._stop_reason = "stopped by operator"
        self._cancel.set()
        if running:
            # hold: no FIFO activity from the streamer (STOPPING; a Hold already taking the
            # breakpoint stays PAUSING: it finishes, then this Stop drops the breakpoint,
            # pause_ended below)
            self._lc.go(P.STOPPING, "stop", frm=(P.STARTING, P.RUNNING, P.HOLDING))
            st = self._streamer
            if st is not None and hasattr(st, "set_cancel"):
                st.set_cancel()
        self._jogging = None
        self._jog_active = False
        audit("stop", running=running, breakpoint=self.breakpoint is not None)

        def pause_ended() -> None:
            # the Hold's end sets the breakpoint and leaves PAUSING once the worker has ended.
            # A Stop that came before it found no breakpoint to drop, and the Hold's end then
            # set one: the job stayed held although Stop had been pressed
            if pausing:
                self._lc.wait_for(lambda st: st.phase is not P.PAUSING, 12.0)

        def do_stop():
            try:
                if self._sup.connected:
                    if running:
                        self._sup.safe_halt("stop")
                    else:
                        pause_ended()           # (halted by the Hold; its breakpoint decides below)
                        mc = self._mc
                        if self.breakpoint is None and self._s.connected and mc is not None:
                            self._try("stop", mc.command, [CANCEL_CMD])
                        self._vm_stop_jog()
                self._lc.wait_started(10.0)     # the starting job's worker, to join it below
                w = self._worker
                if w is not None and w is not threading.current_thread():
                    w.join(timeout=10.0)
                pause_ended()
                self._lc.end_job("stopped", frm=(P.STOPPING,))
                bp = self.breakpoint
                had_bp = bp is not None
                self.breakpoint = None
                if had_bp and (pausing or not running):     # a paused / faulted job is abandoned
                    # ... but its resume point is kept, never silently thrown away (UX audit
                    # W17): "Stopped: resume point kept · Resume · Discard"
                    self.kept_breakpoint = bp
                    self.events.publish(EV.JobFinished(getattr(bp, "mode", "process"), False, "stopped"))
                if had_bp or running:
                    self.events.publish(EV.BreakpointChanged(None))
                with self._slock:
                    self._s.outputs["laser"] = False
                self._refresh_mode()
                if self.fsm.state in (SafetyState.RUNNING, SafetyState.PAUSED):
                    self._end_job("stopped", self._job_emits)
                self._log("stopped")
            except Exception:  # noqa: BLE001 - a stop must always complete
                logging.getLogger("mlaser.controller").exception("stop")
                self._sup.safe_halt("stop (after an error)")
            finally:
                done.set()

        # never waits for the thread to start (threading.Thread.start did: 10-60 ms with busy
        # threads in the process, while the caller - the GUI's Stop - waited)
        from ..._sched import start_now
        start_now(do_stop, "mlaser-stop")
        if wait:
            done.wait(15.0)
        return done

    def _along(self, distance: float) -> None:
        """Backward/Forward along the path from the breakpoint.  The move replays the path's
        step deltas from the breakpoint position; it starts with a laser-off rapid from the head
        (read back from the card) to the breakpoint, so a jog or a move while paused never
        shifts it, and the pre-flight checks the move's whole extent from the head, not only
        its end.  The start gate checks the head is still where the move starts."""
        gen = self.start_generation()
        bp = self.breakpoint
        if bp is None:
            self._log("Backward / forward only while a job is held")
            return
        if self._busy() or not self._motion_ok("Backward/Forward"):
            return
        if not self._start_gate("move", generation=gen, resume=True):
            return
        from ...nc.resume import Breakpoint, along_path
        # from the head as it is (a laser-off rapid back to the breakpoint first when the head
        # is elsewhere): the pre-flight below then checks the extent that is really travelled
        seg, new = along_path(bp.job, bp.index, distance, self._fresh_head())
        if not seg.wire:
            self._log("Backward/Forward: at the end of the path")
            return
        if self._refuse(self.preflight("move", job=seg, target=seg.end_mm)):
            return
        if not self._start_gate("move", job=seg, generation=gen, resume=True):
            return
        keep = bp

        def after(ok: bool) -> None:
            idx = new if ok else keep.index
            x, y = seg.end_mm if ok else (keep.x, keep.y)
            self.breakpoint = Breakpoint(keep.job, idx, x, y, keep.mode, keep.doc_key)
            self._refresh_mode()
            self.events.publish(EV.BreakpointChanged(self.breakpoint))

        self.breakpoint = None
        if not self._run_job(seg, "pause", f"{'backward' if distance < 0 else 'forward'} "
                             f"{abs(distance):.2f} mm along the path (laser off)", track=False,
                             after=after, emits=False, generation=gen):
            self.breakpoint = keep
            self._refresh_mode()

    @card_command("backward", drop_if_stale=True)
    def step_backward(self, length_mm: float) -> None:
        """mp61 Backward along the path (laser off) by ``length_mm`` (mp65) while paused."""
        self._along(-abs(float(length_mm)))

    @card_command("forward", drop_if_stale=True)
    def step_forward(self, length_mm: float) -> None:
        """mp62 Forward along the path (laser off) while paused."""
        self._along(abs(float(length_mm)))

    @card_command("clear alarm")
    def clear_alarms(self) -> bool:
        """gp90 Clear Alarm ("Reset alarm"): ``[9999, 5, 0, 0]`` (FUN_100315f0), then the card
        status is read again and only the alarms the card no longer reports are cleared
        (docs/SAFETY.md §10, UX audit C2): an alarm whose cause persists (e-stop still pressed)
        stays active and the reset is reported as refused.  Returns True when no alarm is left.
        A latched FAULT stays latched (reset it with :meth:`reset_fault`)."""
        from ... import i18n
        if self._mc is not None and self._s.connected:
            try:
                self._mc.reset_alarms()
                st = self._mc.read_status()
            except (ControllerError, OSError, CommandRefused) as e:
                self._log(i18n.tr("log.reset_refused_no_answer"), logging.WARNING, detail=str(e))
                return False
            self._apply_status(st)
        left = list(self.active_alarms or ())
        with self._slock:
            keep = {getattr(a, "text_en", str(a)) for a in left}
            self._s.alarms[:] = [x for x in self._s.alarms if x[0] in keep]
        if left:
            a = left[0]
            self._log(i18n.tr("log.reset_refused_alarm", alarm=getattr(a, "text_en", str(a))), logging.WARNING,
                      detail="[9999, 5, 0, 0]; still reported: " + ", ".join(
                          f"{getattr(x, 'text_en', x)} ({getattr(x, 'code', '')})" for x in left))
            audit("alarm_reset", logging.WARNING, ok=False, left=[getattr(x, "code", None) for x in left])
            return False
        self._log(i18n.tr("log.alarms_reset"), detail="[9999, 5, 0, 0]")
        audit("alarm_reset", ok=True)
        return True


__all__ = ["JobRunnerPart"]
