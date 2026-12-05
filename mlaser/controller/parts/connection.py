"""Connection, status poller, alarms, interlocks and link events of the UI controller."""
from __future__ import annotations

import errno
import logging
import sys
import threading
import time
from typing import Optional

from ...devices import laser as _laser
from ...machine import events as EV
from ...machine import lifecycle
from ...machine.api import MachineState
from ...machine.audit import audit
from ...machine.safety import SafetyState
from .. import alarms as A
from ...machine.jobphase import derive_mode
from .. import cardlock
from ..client import ControllerError
from ...protocol import frames as F
from ._shared import PartBase

log = logging.getLogger("mlaser.controller.ui_adapter")

AXES = {"X": 0, "Y": 1, "Z": 2, "W": 3}



# streaming link deadline while the in-process simulator is the card (connect_simulator)
SIM_LINK_DEADLINE_MS = 1000.0


def local_network_hint(e: BaseException, platform: Optional[str] = None) -> str:
    """What to add to a failed connect on macOS when the send itself was refused ("no route to
    host"): macOS asks once per build whether the app may reach devices on the local network,
    and until the question is answered every packet to the card fails this way (bring-up
    2026-12-05: the first Connect of every new build failed, the second worked)."""
    if (platform or sys.platform) != "darwin":
        return ""
    if getattr(e, "code", None) != F.ERR_HOST_UNREACHABLE and \
            getattr(e, "errno", None) not in (errno.EHOSTUNREACH, errno.ENETUNREACH):
        return ""
    return ("; if macOS has just asked whether mlaser may find devices on your local network, "
            "allow it and connect again (System Settings > Privacy & Security > Local Network)")

class ConnectionPart(PartBase):
    # ------------------------------------------------------------------ connection
    def connect(self, host: Optional[str] = None, port: Optional[int] = None) -> bool:
        """Open the socket, read RO[0..1] (checkMCStatus FUN_1004ed60), write 101 := [9999, 5, 0, 0]
        (or the full ``MotionController.startup`` when ``card_params`` is set), read the card
        parameters (FUN_10039f20) and adopt the scaling.  The connection always starts
        **disarmed** (or in FAULT when a fault is still latched)."""
        self._settle_commands(15.0)          # a queued disconnect (or command) ends first
        self._invalidate_starts("disconnect")
        self._disconnect(True, True, None)   # here, before the new channel opens
        self._invalidate_starts("connect")
        # the streaming link deadline: the configured one for a real card, the simulator's own
        # (see connect_simulator) while self.sim runs in this process
        if self.sim is None:
            self._sup.link_deadline_ms = self._card_link_deadline_ms()
        if host:
            self.cfg.host = host
        if port:
            self.cfg.port = int(port)
        # one process drives a card at a time (controller/cardlock.py): an OS lock keyed by the
        # address, taken before any socket exists and released by disconnect() or the OS
        self.connect_error, self.card_busy = "", False
        self._sup.link_factory = None
        try:
            if self.cfg.transport == "memory":
                # the in-process simulator without a socket (tests: connect_simulator(link=
                # "memory")); private to this controller, so no card lock
                sim, clock = self.sim, self.clock
                if sim is None:
                    self.connect_error = "no in-memory simulator (connect_simulator(link='memory'))"
                    return False
                from ..memlink import MemoryLink
                self._sup.link_factory = lambda: MemoryLink(sim, clock)
                self._card_lock = None
            else:
                self._card_lock = cardlock.acquire(self.cfg.host, self.cfg.port, self.cfg.transport)
        except cardlock.CardBusy as e:
            self.connect_error, self.card_busy = str(e), True
            self._log(f"mf166: {e}", logging.WARNING)
            audit("connect_refused", logging.WARNING, host=self.cfg.host, port=self.cfg.port,
                  reason="card in use by another process", owner_pid=e.owner.get("pid"))
            return False
        mc = self._sup.open(self.cfg, self.machine.pulses_per_mm_x)
        self._sup.guarded_outputs = self._guarded_outputs_mask()
        self._sup.heartbeat_output = int(self.heartbeat_output or 0)
        self._sup.heartbeat_hz = float(self.heartbeat_hz)
        try:
            if self.card_params is not None:
                cfgw, ver = mc.startup(self.card_params)
            else:
                cfgw, ver = mc.connect()
        except (ControllerError, OSError) as e:
            hint = local_network_hint(e)
            self._log(f"cannot connect to the motion card at {self.cfg.host}:{self.cfg.port} ({e}){hint}",
                      logging.WARNING)
            self.connect_error = f"no answer from the motion card at {self.cfg.host}:{self.cfg.port} ({e}){hint}"
            self._sup.close()
            self._release_card_lock()
            return False
        self.version = ver
        self.config_word = cfgw              # RO[0] as read at connect (the diagnostic bundle)
        with self._slock:
            s = self._s
            s.connected, s.mode, s.laser, s.link_ok = True, "ready", "ready", True
            s.ftc = "ready" if self._zf_type() else "offline"
        self.fsm.simulator = self.sim is not None
        self._sync_dry_run()
        self.fsm.connected()
        self._sup.link_ok = True
        self._log(f"connected to MCC {self.cfg.host}:{self.cfg.port} ({self.cfg.transport}), "
                  f"version {ver} (V{ver // 100}.{ver % 100:02d}), config 0x{cfgw:08x}; "
                  f"{'SIMULATOR, ' if self.sim is not None else ''}"
                  f"{'DRY-RUN (laser disabled)' if not self.laser_enabled else 'DISARMED'}")
        audit("connect", host=self.cfg.host, port=self.cfg.port, transport=self.cfg.transport,
              version=ver, simulator=self.sim is not None, dry_run=not self.laser_enabled)
        if ver and ver < 20177:
            self._log(f"warning: firmware version {ver} < MinHardwareVer 20177")
        self._read_scaling()
        self._poll_stop.clear()
        if not self.clock.virtual:          # virtual time (tests): the test polls (_poll_once)
            self._poll_thread = threading.Thread(target=self._poll_loop, name="mlaser-poll", daemon=True)
            self._poll_thread.start()
        self._sup.start_monitor()
        self._commands.start()               # before the first GUI command (no thread start there)
        lifecycle.register(self)
        if self.registers_laser_guard:
            # one entry per controller; every registered one must allow (devices.laser): a
            # second controller can never make a laser source fire for a disarmed machine
            _laser.register_emission_guard(self.laser_source_guard, self)
        for fn in list(self.connect_hooks):
            try:
                fn(self)
            except Exception as e:  # noqa: BLE001
                self._log(f"connect hook failed: {e}")
        return True

    config_word = 0                      # RO[0] read at the last connect
    #: why the last connect() failed ("" after a success): the card in use elsewhere, no answer
    connect_error = ""
    card_busy = False                    # ... because another process holds the card (cardlock)
    _card_lock: Optional[cardlock.FileLock] = None

    def _release_card_lock(self) -> None:
        lock, self._card_lock = self._card_lock, None
        if lock is not None:
            lock.release()

    # False for a private controller (the procedures' simulator rig): it never takes part in
    # the laser-source decision of the process (devices.laser registry)
    registers_laser_guard = True

    def laser_source_guard(self, on: bool) -> None:
        """Laser source emission on (devices.laser) needs this machine armed.  Bind a laser
        source this controller owns with ``laser.bind_guard(ctl.laser_source_guard)``."""
        if on and not (self.fsm.armed and self.fsm.state in (SafetyState.ARMED, SafetyState.RUNNING)):
            audit("command", logging.WARNING, cls="EMISSION", target="laser source", refused="not armed")
            raise _laser.LaserError("laser source emission refused: the machine is not armed")

    def _read_scaling(self) -> None:
        mc = self._mc
        if mc is None:                       # disconnected meanwhile: keep Machine scaling
            return
        try:
            sc = mc.read_scaling(AXES["X"], AXES["Y"])
        except (ControllerError, OSError) as e:
            self._log(f"card parameters not readable ({e}); keeping Machine scaling")
            return
        self.scaling = sc
        if sc.soft_limits:
            self._log("card soft limits: " + ", ".join(
                f"axis {a} {lo:g}..{hi:g} mm" for a, (lo, hi) in sorted(sc.soft_limits.items())))
        if sc.ppm <= 0:
            self._log("Hardware restore failed: the card reports 0 counts/mm (gp97); keeping "
                      "Machine scaling")
            return
        mc.pulses_per_mm = sc.position_ppm
        if self._sup._halt is not None:
            self._sup._halt.pulses_per_mm = sc.position_ppm
        self._log(f"card parameters: {sc.summary()}")
        if self.adopt_card_scaling:
            sx, sy = sc.step_ppm(sc.x_axis), sc.step_ppm(sc.y_axis)
            if sx > 0 and sy > 0 and sc.period_us > 0:
                self.machine.pulses_per_mm_x, self.machine.pulses_per_mm_y = sx, sy
                self.machine.period_ms = sc.period_ms
                if self.sim is not None:
                    self.sim.period_ms = sc.period_ms

    def connect_simulator(self, time_scale: float = 1.0, require_homed: bool = False,
                          link_deadline_ms: Optional[float] = None, link: str = "udp", **sim_kw) -> bool:
        """Start an in-process :class:`CardSimulator` on localhost UDP and connect to it.  The
        simulator's parameter image matches ``machine`` (period, pulses/mm).  The pre-flight
        homing requirement is off for the simulator unless ``require_homed``.

        The streaming link deadline defaults to ``SIM_LINK_DEADLINE_MS`` (1 s) here: the simulated
        card shares this Python process (and its GIL) with the streamer, so on a loaded PC a
        150 ms gap measures thread scheduling, not the link, and faulted demo jobs spuriously.  A
        real card keeps the configured deadline (150 ms default); pass ``link_deadline_ms`` to
        test link-loss behaviour at the real value.

        ``link="memory"`` (tests, docs/dev/TESTING.md): no socket; the requests go straight to
        the simulator's ``handle()`` (:mod:`mlaser.controller.memlink`) and the simulator is
        stepped by the controller's clock when it is a ``ManualClock`` (virtual time, no
        simulator thread), else by its own motion thread.  The job streams in a thread."""
        from ..simulator import CardSimulator
        if link not in ("udp", "memory"):
            raise ValueError(f"link must be 'udp' or 'memory', not {link!r}")
        self._settle_commands(15.0)
        self._invalidate_starts("disconnect")
        self._disconnect(True, False, None)
        self._card_link_deadline_ms()                       # remember the configured value
        self._sup.link_deadline_ms = float(link_deadline_ms if link_deadline_ms is not None
                                          else SIM_LINK_DEADLINE_MS)
        m = self.machine
        sim_kw.setdefault("ppm", m.pulses_per_mm_x)          # position counts = step pulses
        sim_kw.setdefault("step_ppm", m.pulses_per_mm_x)
        self.sim = CardSimulator("127.0.0.1", 0, period_ms=m.period_ms,
                                 time_scale=time_scale, **sim_kw)
        self._require_homed = bool(require_homed)
        if link == "memory":
            attach = getattr(self.clock, "attach", None)
            if callable(attach):
                attach(self.sim)                # stepped by the clock: virtual time
            else:
                self.sim.start(network=False)
            self._log("simulator started in memory (no socket)")
            self.cfg.transport = "memory"
            return self.connect("memory", 1)
        self.sim.start()
        self._log(f"simulator started on 127.0.0.1:{self.sim.port} (UDP)")
        self.cfg.transport = "udp"
        return self.connect("127.0.0.1", self.sim.port)

    def _settle_commands(self, timeout: float) -> None:
        """Wait for the queued commands, again while the GUI events processed meanwhile queued
        more: a disconnect queued by the last event pump ran on the command worker during the
        connect and stopped the simulator just started (Windows CI: ``self.sim`` None)."""
        end = time.monotonic() + timeout
        while self.wait_commands(max(0.0, end - time.monotonic())) and self.commands_pending():
            if time.monotonic() >= end:
                break

    def _card_link_deadline_ms(self) -> float:
        """The deadline configured for a real card (captured once, before any simulator)."""
        v = getattr(self, "_card_deadline_ms", None)
        if v is None:
            v = self._card_deadline_ms = float(self._sup.link_deadline_ms)
        return v

    def is_simulator(self) -> bool:
        return self.sim is not None

    def disconnect(self, quiet: bool = False, keep_sim: bool = False):
        """Halt the card first (program stop, PWM 0, process outputs off, FIFO stop/clear), then
        stop the job worker, the poller and close the sockets.

        On the GUI thread (Disconnect, the window closing) the halt goes out at once from its
        own thread and the rest - waiting for the job worker and the poller, which takes
        seconds when the card is off - runs on the command worker after the commands queued
        before it; returns its ticket then."""
        self._invalidate_starts("disconnect")
        if self._offload() and not self._commands.on_worker():
            halted = self._sup.safe_halt_soon("disconnect") if self._sup.connected else None
            self._stop_reason = "disconnect"
            self._cancel.set()
            st = self._streamer
            if st is not None and hasattr(st, "set_cancel"):
                st.set_cancel()
            self._jogging = None
            self._jog_active = False
            return self._commands.submit("disconnect", lambda: self._disconnect(quiet, keep_sim, halted))
        return self._disconnect(quiet, keep_sim, None)

    def _disconnect(self, quiet: bool, keep_sim: bool, halted) -> None:
        if halted is None and self._sup.connected:
            self._sup.safe_halt("disconnect")
        # every halt given before the disconnect (the window's "main window closed", this
        # disconnect's own, a Hold) has gone out before the worker joins and the sockets close
        self._sup.wait_halts(10.0)
        self._stop_reason = "disconnect"
        self._cancel.set()
        st = self._streamer
        if st is not None and hasattr(st, "set_cancel"):
            st.set_cancel()
        if self._worker is not None and self._worker is not threading.current_thread():
            self._worker.join(timeout=5.0)
        if not self._busy() and self._lc.phase.value != "idle":
            self._lc.reset("disconnect")        # the Stop / Hold that owned it cannot finish now
        self._poll_stop.set()
        if self._poll_thread is not None and self._poll_thread is not threading.current_thread():
            self._poll_thread.join(timeout=2.0)
            self._poll_thread = None
        was = self._sup.connected
        self._sup.close()
        self._release_card_lock()
        lifecycle.unregister(self)
        _laser.unregister_emission_guard(self)
        if self.sim is not None and not keep_sim:
            self.sim.stop()
            self.sim = None
            if self.cfg.transport == "memory":
                self.cfg.transport = "udp"      # a later connect() is to a card again
        with self._slock:
            self._s = MachineState(x=self._s.x, y=self._s.y)
        self.breakpoint = None
        self._jogging = None
        self._jog_active = False
        self.fsm.offline("disconnected")
        if was:
            audit("disconnect")
        if not quiet:
            self._log("disconnected")

    def state(self) -> MachineState:
        """The current state, as a copy taken under the state lock (review A6): every field
        from one moment, and ``outputs`` / ``alarms`` that no other thread changes while the
        caller reads them.  A write made before the call (a command, the poll) is in it; the
        copy does not follow later writes (call again).  Same as :meth:`snapshot`."""
        return self.snapshot()

    def snapshot(self) -> MachineState:
        """Thread-safe copy of the current state: every field from one moment (the status
        poll writes under the same lock).  About 2 us (the GUI status tick reads it)."""
        import copy
        with self._slock:
            s = self._s
            self._fill_safety(s)
            s.link_ok = self._sup.link_ok and s.connected
            c = copy.copy(s)
            c.outputs = dict(s.outputs)
            c.alarms = list(s.alarms)
            return c

    def card(self):
        """The supervised card handle (None while disconnected)."""
        return self._sup.card if self._sup.connected else None

    def endpoint(self) -> Optional[tuple[str, int]]:
        return (str(self.cfg.host), int(self.cfg.port))

    def operator_action(self, what: str = "") -> None:
        """A new operator action (wizard step): clears the halt latch, nothing else (a latched
        FAULT still refuses motion in the guard)."""
        self._sup.clear_latch(what or "operator action")

    def heartbeat_status(self) -> dict:
        s = self._sup
        return {"output": int(s.heartbeat_output or 0), "hz": float(s.heartbeat_hz),
                "toggles": int(s.heartbeat_toggles), "hold": bool(s.heartbeat_held),
                "active": bool(s.heartbeat_output) and s.connected and not s.heartbeat_held}

    def heartbeat_hold(self, hold: bool) -> None:
        self._sup.heartbeat_held = bool(hold)
        audit("heartbeat_hold", hold=bool(hold))

    # ------------------------------------------------------------------ link events
    def _on_link_lost(self, why: str) -> None:
        with self._slock:
            self._s.link_ok = False
        job = self._busy()
        self.events.publish(EV.LinkLost(why, job))
        self.raise_fault(f"link lost: {why}")

    def _on_link_restored(self) -> None:
        with self._slock:
            self._s.link_ok = True
        self._log("link restored (the fault stays latched until it is reset)")
        self.events.publish(EV.LinkRestored())

    # ------------------------------------------------------------------ polling
    def _poll_loop(self) -> None:
        while not self._poll_stop.is_set():
            mc = self._mc
            if mc is None:
                break
            if self._sup.polling_streamer():
                # a job streams: the streamer owns the link and relays the status (a streaming
                # process from its hello on: until then this poller keeps watching the card)
                self._poll_stop.wait(self.poll_s)
                self._deadman_tick()
                continue
            if not self._poll_once(mc):
                self._poll_stop.wait(max(self.poll_s, 0.2))
                continue
            self._deadman_tick()
            self._poll_stop.wait(self.poll_s)

    def _poll_once(self, mc=None) -> bool:
        """One status read and its evaluation (the poll loop; tests on a virtual clock call it
        themselves).  False when the card did not answer."""
        mc = mc or self._mc
        if mc is None:
            return False
        try:
            # FUN_1004eab0: fast read once the fast-status map is written (startup)
            st = mc.poll() if getattr(mc, "fast_len", 0) > 0 else mc.read_status()
            zf = self._read_follower(mc)
            self._errors = 0
        except (ControllerError, OSError) as e:
            self._errors += 1
            if self._errors == 3:
                self._log(f"mf166: status polling failed ({e})", logging.WARNING)
                self._poll_failing = True
                self._refresh_mode()        # "offline" until a status comes again
            return False
        self._apply_status(st, zf)
        return True

    def _read_follower(self, mc) -> Optional[list]:
        """Follower status words (10000 x 18) for the interlock, when an on-board FTC exists."""
        if not (self._zf_type() and self.interlocks.cfg.follower):
            return None
        now = time.monotonic()
        if now - self._zf_read_t < self.interlocks.cfg.period_s:
            return self._zf_words
        self._zf_read_t = now
        from ...protocol import frames as F
        try:
            self._zf_words = mc.read_regs(F.REG_ONBZF, F.N_ONBZF)
        except (ControllerError, OSError):
            # not read: unknown, which the interlock never takes for clear (a follower alarm
            # it holds keeps holding); an OSError (socket error) used to escape from here, out
            # of the poll's status handling and the fault reset
            self._zf_words = None
        return self._zf_words

    def _stream_status(self, st, zf=None) -> None:
        """Status relayed by the streamer (in-thread or child process) during a job."""
        if zf is None and self._sup.streaming == "thread" and self._mc is not None:
            zf = self._read_follower(self._mc)
        self._apply_status(st, zf)

    def _apply_status(self, st, zf=None) -> None:
        self._poll_failing = False           # the card answered
        ppm = st.pulses_per_mm or self.position_ppm
        new_alarms = A.from_status(st)
        raised, cleared = A.diff(self.active_alarms, new_alarms)
        homing_done = False
        with self._slock:
            s = self._s
            s.connected = True
            s.x = st.axes[AXES["X"]].position / ppm
            s.y = st.axes[AXES["Y"]].position / ppm
            s.z = st.axes[AXES["Z"]].position / ppm
            vx, vy = st.axes[AXES["X"]].velocity / ppm, st.axes[AXES["Y"]].velocity / ppm
            s.speed = (vx * vx + vy * vy) ** 0.5          # FUN_1002bb20
            self._homed_mask = st.homed_mask()            # NC +0x224 (FUN_10039590)
            ms = st.machine_state()
            for name, n in self.output_map.items():
                if name in s.outputs and n:
                    try:
                        s.outputs[name] = st.output(n)
                    except ValueError:
                        pass
            # one alarm source (UX audit C2): the state's list mirrors the card's active alarms
            # on every status, never a local copy a reset could empty while the card still
            # reports the alarm (the time each one was first seen is kept)
            seen = {t: when for t, when in s.alarms}
            now = time.time()
            s.alarms[:] = [(a.text_en, seen.get(a.text_en, now)) for a in new_alarms]
            if self._homing and ms != 1:
                self._homing = False
                homing_done = True
                # MainApp FUN_00598280: done when the homed mask (status bit 15, FUN_10039590)
                # covers the homed axes
                want = self._home_mask & 0xFFFF
                s.homed = not new_alarms and (st.homed_mask() & want) == want
            elif not self._homing and (self._homed_mask & 3) == 3:
                s.homed = True
            # from the job phase and this status, never from the mode shown before (it kept
            # "offline" after a link fault was reset, arch A1)
            s.mode = self._derive_mode(ms)
        self.active_alarms = new_alarms
        for a in raised:
            self._log(f"card alarm: {a.text_en} (code {a.code})", logging.WARNING)
            audit("alarm", logging.WARNING, status="raised", code=a.code, text=a.text_en)
        for a in cleared:
            self._log(f"card alarm cleared: {a.text_en}")
            audit("alarm", status="cleared", code=a.code, text=a.text_en)
        if raised:
            self.events.publish(EV.AlarmRaised(tuple(raised), tuple(new_alarms)))
        if cleared:
            self.events.publish(EV.AlarmCleared(tuple(cleared), tuple(new_alarms)))
        if homing_done:
            self._log("Homing done" if not new_alarms else "Homing ended with alarms")
            self.events.publish(EV.HomingDone(not new_alarms))
        if raised and self._busy() and (not self._held() or self.pause_mode == "fifo"):
            # MainApp FUN_00598280: any alarm during a job -> "Sys Pause" (FUN_005b9a60).  The
            # rebuild latches a FAULT (halt + breakpoint); reset, then Resume continues there.
            # A FIFO hold (pause_mode "fifo") keeps the worker alive: an alarm (e-stop) while
            # held faults too.
            self.raise_fault("card alarm during the job: " + ", ".join(f"{a.text_en} ({a.code})" for a in raised))
        self._disarm_on_alarm(raised)
        trips = self.interlocks.evaluate(
            st, zf, follower_present=bool(self._zf_type()), job_active=self.job_active(),
            emitting=self._job_emits and self._busy(), armed=self.fsm.armed)
        for t in trips:
            audit("interlock", logging.ERROR, source=t.source, message=t.message)
            self.raise_fault(f"interlock {t.source}: {t.message}")

    def _derive_mode(self, card_state: Optional[int] = None) -> str:
        """``MachineState.mode`` (machine.jobphase.derive_mode); ``card_state``: the machine
        state of the status just read, None between status reads.  Reads only (the caller may
        hold the state lock)."""
        return derive_mode(self._lc.state, connected=self._s.connected, worker_alive=self._busy(),
                           breakpoint=self.breakpoint is not None, card_state=card_state,
                           poll_failing=self._poll_failing)

    def _refresh_mode(self) -> None:
        """Show the mode of a phase change (no new card status: the card's own state is not
        used, it may be from before the change)."""
        with self._slock:
            self._s.mode = self._derive_mode()

    def _disarm_on_alarm(self, raised) -> None:
        """An e-stop or servo alarm disarms the machine in every state, idle included (UX audit
        C3, docs/SAFETY.md §2): during a job the alarm latches a FAULT (above), which disarms;
        idle or held at a breakpoint the arming is dropped here.  Arming is refused while such
        an alarm is active (:meth:`UiController.arm`), so after the reset the operator arms
        again explicitly."""
        hit = [a for a in raised if getattr(a, "kind", "") in A.DISARM_KINDS]
        if not hit or not self.fsm.armed:
            return
        what = ", ".join(f"{a.text_en} ({a.code})" for a in hit)
        self._invalidate_starts("alarm")
        self.fsm.disarm(f"disarmed: card alarm {what}")
        audit("disarm", logging.WARNING, reason=f"card alarm {what}")
        from ... import i18n
        self._log(i18n.tr("log.disarmed_by_alarm", alarm=hit[0].text_en), logging.WARNING, detail=what)

    def _deadman_tick(self) -> None:
        """Hold-to-jog dead-man: a continuous jog without a keep-alive for ``jog_deadman_s``
        (UI hung, release lost, pendant silent) is stopped."""
        ax = self._jogging
        if ax is None or self.jog_deadman_s is None or not self._jog_active:
            return
        if time.monotonic() - self._jog_alive > self.jog_deadman_s:
            self._jogging = None
            self._jog_active = False
            self._log(f"jog {ax}: no keep-alive for {self.jog_deadman_s:.2f} s (dead-man) - stopping",
                      logging.WARNING)
            audit("deadman", axis=ax)
            try:
                self._vm_stop_jog()
            except Exception:  # noqa: BLE001
                self._sup.safe_halt("jog dead-man")


__all__ = ["ConnectionPart", "AXES"]
