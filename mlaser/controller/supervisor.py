"""SafetySupervisor: the only holder of the card transport (docs/SAFETY.md).

``UiController`` owns one supervisor; the supervisor owns the sockets:

* the **main channel** (:class:`MotionController`), used by the poller, the in-thread job
  streamer, motion and IO commands.  Its ``guard`` hook runs :meth:`SafetySupervisor._guard`
  on **every** outgoing request: the request is classified
  (:func:`mlaser.machine.safety.classify_request`) and refused with :class:`CommandRefused`
  unless the safety state allows it (arming for emission, no motion while a fault is latched,
  no configuration writes during a job, nothing that moves after a halt until the operator
  starts something new).  Every non-read command is written to the audit trail;
* the **halt channel**: a second socket with a short timeout (``halt_timeout_ms``, 2 sends) and
  its own lock, so a halt never waits behind a blocked transaction of the main channel.  It
  carries halts and the "PC alive" heartbeat output only.

Everything else (UI, diag, devices) gets :attr:`SafetySupervisor.card`, a :class:`CardHandle`
that exposes the card methods but not the socket, the guard or ``close``.

:meth:`safe_halt` sends, each command on its own and best effort, in the order the original
uses for a program stop (parity ``test_stop_sequence``): decelerated stop ``[1, 0x1f, 2,
decel, 200000]``, PWM off ``[9999, 3, f, 0, 0]`` and ``[9999, 17, f, 0, 0]``, process outputs off
``[9999, 2, mask, 0]`` for outputs 1..10 and ``[9999, 13, mask, 0]`` for the extended IO
outputs 11..26 (:func:`mlaser.protocol.frames.output_bit`), follower stop ``[118, 5, 0]``, FIFO stop
(103 := 3), FIFO clear (103 := 1).  A halt that did not go through completely is repeated by
the monitor every ``halt_retry_s`` until one succeeds (the link may come back).

The monitor thread (``monitor_s``, 50 ms) also watches the link: no successful reply for
``link_deadline_ms`` (150 ms) while a job streams, or ``idle_link_deadline_ms`` otherwise,
calls ``on_link_lost``; and it toggles the heartbeat output (``heartbeat_output``,
``heartbeat_hz``) while connected and not faulted.
"""
from __future__ import annotations

import logging
import threading
import time
from collections import deque
from dataclasses import dataclass, field, replace
from typing import Callable, Optional

from ..machine.audit import audit
from ..machine.safety import Cmd, SafetyFSM, SafetyState, classify_request
from ..protocol import frames as F
from .client import (FRAME_RING, UNANSWERED_RING, ControllerError, MotionController, TransportConfig,
                     link_lost_detail, read_retry_ms)
from .clock import Clock, is_virtual

log = logging.getLogger(__name__)

REFUSED_CODE = 9101
# the main channel's lost datagrams are written to the audit log at most this often (seconds)
LINK_QUALITY_EVERY_S = 60.0
# a monitor wake-up later than this means the host stalled (timer jitter is well below it)
HOST_STALL_S = 0.3
# the safety monitor's deadlines (link tick, heartbeat edges): the last part before a deadline is
# slept in slices of this length; how late its timed waits come is remembered as the worst seen,
# halving every LATE_HALF_LIFE_S (a host that recovers gets back to one wait per deadline)
MONITOR_SLICE_S = 0.002
LATE_HALF_LIFE_S = 10.0
LATE_MAX_S = 1.0


class CommandRefused(ControllerError):
    """The safety supervisor refused an outgoing command (``reason``, ``cls``)."""

    def __init__(self, reason: str, cls: Cmd = Cmd.NONE):
        super().__init__(f"refused by the safety supervisor: {reason}", REFUSED_CODE)
        self.reason = reason
        self.cls = cls


@dataclass
class HaltParams:
    """Words of the halt sequence (UiController supplies them from the machine parameters)."""
    decel: int = 4000                 # [1, 0x1f, 2, decel, 200000] (FUN_10038de0)
    pwm_freq: int = 5000              # LC.PtLaserFreq
    outputs_mask: int = 0             # process + laser outputs, bit n-1 = output n (1..26)
    follower: bool = True


@dataclass
class HaltResult:
    reason: str
    steps: list = field(default_factory=list)       # (name, ok, error)
    t0: float = 0.0
    t1: float = 0.0
    channel: str = "halt"

    @property
    def ok(self) -> bool:
        return bool(self.steps) and all(ok for _n, ok, _e in self.steps)

    @property
    def duration_s(self) -> float:
        return self.t1 - self.t0


def _outputs_off_step(mc, sub: int, m16: int) -> Callable[[], None]:
    """The halt step ``[9999, sub, m16, 0]`` (bound to this ``sub`` / ``m16``)."""
    return lambda: mc.command(F.mailbox_sys(sub, m16, 0))


def halt_steps(mc, p: HaltParams, pause: bool = False) -> list[tuple[str, Callable[[], None]]]:
    """The halt sequence as (name, thunk) pairs, original stop order first."""
    f = int(p.pwm_freq)
    steps: list[tuple[str, Callable[[], None]]] = [
        ("stop motion", lambda: mc.stop_motion(int(p.decel))),
        ("pwm off", lambda: mc.command(F.mailbox_sys(F.SYS_PWM, f, 0, 0))),
        ("pwm off (bus)", lambda: mc.command(F.mailbox_sys(F.SYS_PWM_BUS, f, 0, 0))),
    ]
    for sub, m16 in F.sub_masks_of_ports(p.outputs_mask):
        # outputs 1..10: [9999, 2, mask, 0]; outputs 11..26 (extended IO): [9999, 13, mask, 0]
        steps.append(("process outputs off" if sub == F.SYS_OUTPUTS else "process outputs off (ext)",
                      _outputs_off_step(mc, sub, m16)))
    if p.follower:
        steps.append(("follower stop", lambda: mc.command([F.OP_FOLLOW, 5, 0])))
    if not pause:
        steps.append(("fifo stop", mc.fifo_stop))
        steps.append(("fifo clear", mc.fifo_clear))
    return steps


def run_halt(mc, p: HaltParams, reason: str, pause: bool = False, channel: str = "halt") -> HaltResult:
    """Send the halt sequence, every command independently (a failure never skips the rest)."""
    res = HaltResult(reason, t0=time.monotonic(), channel=channel)
    for name, fn in halt_steps(mc, p, pause):
        try:
            fn()
            res.steps.append((name, True, ""))
        except Exception as e:  # noqa: BLE001 - best effort, every command on its own
            res.steps.append((name, False, str(e)))
    res.t1 = time.monotonic()
    return res


class CardHandle:
    """The card methods the UI, diag and devices may use; every call goes through the guarded
    main channel.  No access to the socket, the guard, ``open``/``close`` or ``connect``: an
    allowed name returns a plain function that forwards the call (not a bound method, whose
    ``__self__`` would be the raw channel), and the supervisor is held in a closure."""

    ALLOWED = frozenset({
        "read_regs", "read_reg", "write_regs", "write_reg", "transact", "command", "set_outputs",
        "set_output", "set_da", "set_pwm", "jog", "jog_mm", "move", "stop", "stop_axes",
        "zero_position", "home", "home_mode", "reset_alarms", "stop_motion", "stop_manu",
        "fifo_clear", "fifo_start", "fifo_stop", "fifo_write_frame", "read_status", "poll",
        "read_system_params", "read_axis_params", "read_scaling", "write_sys_param",
        "write_axis_param", "position_mm", "pulses_per_mm", "fast_len", "fast_map", "sys_rw",
        "axis_rw", "fifo_capacity", "hello", "apply_parameters", "download_parameters",
        "write_fast_map", "read_status_fast", "read_servo_info", "set_timeout",
    })

    __slots__ = ("_channel",)

    def __init__(self, sup: "SafetySupervisor"):
        def channel() -> Optional[MotionController]:
            return sup._mc
        object.__setattr__(self, "_channel", channel)

    def __getattr__(self, name: str):
        if name not in CardHandle.ALLOWED:
            raise AttributeError(f"card handle: {name!r} is not available outside the safety supervisor")
        channel = object.__getattribute__(self, "_channel")
        mc0 = channel()
        if mc0 is None:
            raise ControllerError("hardware is not connected", F.ERR_TIMEOUT)
        v = getattr(mc0, name)
        if not callable(v):
            return v                     # a data value (pulses_per_mm, fast_len, ...)

        def call(*a, **kw):
            mc = channel()
            if mc is None:
                raise ControllerError("hardware is not connected", F.ERR_TIMEOUT)
            return getattr(mc, name)(*a, **kw)
        call.__name__ = call.__qualname__ = name
        return call

    def __setattr__(self, name, value):
        raise AttributeError("card handle is read-only")

    @property
    def cfg(self) -> TransportConfig:
        mc = object.__getattribute__(self, "_channel")()
        return replace(mc.cfg) if mc is not None else TransportConfig()

    def __bool__(self) -> bool:
        return object.__getattribute__(self, "_channel")() is not None

    def __repr__(self) -> str:
        return f"<CardHandle connected={bool(self)}>"


class SafetySupervisor:
    def __init__(self, fsm: SafetyFSM, *, halt_timeout_ms: int = 40, halt_sends: int = 2,
                 link_deadline_ms: float = 150.0, idle_link_deadline_ms: float = 1500.0,
                 monitor_s: float = 0.05, halt_retry_s: float = 0.5,
                 heartbeat_output: int = 0, heartbeat_hz: float = 5.0,
                 on_link_lost: Optional[Callable[[str], None]] = None,
                 on_link_restored: Optional[Callable[[], None]] = None,
                 halt_params: Optional[Callable[[], HaltParams]] = None, clock=None):
        from .clock import SYSTEM
        self.fsm = fsm
        # the time of the link watch and the heartbeat (controller.clock; tests: virtual time)
        self.clock: Clock = clock or SYSTEM
        # tests only: () -> an in-memory link per channel (controller.memlink) instead of a socket
        self.link_factory: Optional[Callable[[], object]] = None
        self.halt_timeout_ms = int(halt_timeout_ms)
        self.halt_sends = max(1, int(halt_sends))
        self._mc: Optional[MotionController] = None
        self._link_deadline_ms = float(link_deadline_ms)
        self._idle_link_deadline_ms = float(idle_link_deadline_ms)
        self.child_deadline_ms = 500.0
        self.monitor_s = float(monitor_s)
        self.halt_retry_s = float(halt_retry_s)
        self.heartbeat_output = int(heartbeat_output)
        self.heartbeat_hz = float(heartbeat_hz)
        self.on_link_lost = on_link_lost
        self.on_link_restored = on_link_restored
        self.halt_params = halt_params or HaltParams
        self._guarded = 0                     # bit n = output n+1 needs arming to switch on
        self._guarded_fn: Optional[Callable[[], int]] = None  # live mask (owner's output map)
        self._halt: Optional[MotionController] = None
        self.card = CardHandle(self)
        self._latch = False                   # set by a halt: nothing moves until cleared
        self._latch_reason = ""
        self.streaming: Optional[str] = None  # None | "thread" | "process"
        self.child_seen = 0.0                 # monotonic time of the last relay from the child
        self.link_ok = False
        self._lost = False
        self.halts: list[HaltResult] = []
        self.halt_count = 0                   # halts so far (the controller's start generation)
        self._retry: Optional[tuple[str, bool]] = None
        self._mon: Optional[threading.Thread] = None
        self._mon_stop = threading.Event()
        self._hb_state = False
        self._hb_next = 0.0
        self.heartbeat_toggles = 0
        self._link_epoch = 0.0                # end of the last host stall (idle link age)
        self.heartbeat_errors = 0             # heartbeat writes that failed (no reply in time)
        self.heartbeat_held = False           # commissioning test: output off, no toggling
        self.fifo_frames = 0
        self.fifo_emitting = 0
        self.refused: list[tuple[float, str, str]] = []
        self._rings: dict[str, deque] = {"main": deque(maxlen=FRAME_RING), "halt": deque(maxlen=FRAME_RING)}
        # the main channel's last receive timeouts (MotionController.unanswered), kept like the rings
        self._unanswered: deque = deque(maxlen=UNANSWERED_RING)
        self._quality = (0, 0.0)              # (timeouts, time) of the last link_quality audit line
        self._halt_lock = threading.RLock()
        self._soon: set = set()               # halts on their way (send_soon)
        self._soon_lock = threading.Lock()
        # the controller's command executor (controller.commands): why the command running on
        # the calling thread must not move or fire any more (a Stop / halt since it was queued)
        self.request_veto: Optional[Callable[[], Optional[str]]] = None
        # True on the GUI thread: a main-channel request there is counted and logged (issue #5:
        # with the card off one request blocks the window for seconds)
        self.ui_thread_probe: Optional[Callable[[], bool]] = None
        self.ui_thread_requests = 0
        self._ui_warned: set = set()

    @property
    def guarded_outputs(self) -> int:
        fn = self._guarded_fn
        if fn is not None:
            try:
                return int(fn())
            except Exception:  # noqa: BLE001 - fails closed: every output but the heartbeat
                hb = self.heartbeat_output
                return F.ALL_OUTPUTS_MASK & ~((1 << (hb - 1)) if 1 <= hb <= F.N_OUTPUTS else 0)
        return self._guarded

    @guarded_outputs.setter
    def guarded_outputs(self, v: int) -> None:
        self._guarded = int(v)

    # ------------------------------------------------------------------ channels
    @property
    def connected(self) -> bool:
        return self._mc is not None

    def open(self, cfg: TransportConfig, pulses_per_mm: float) -> MotionController:
        """Create the main channel (guarded) and the halt channel; does not send anything."""
        self.close()
        lf = self.link_factory
        mc = MotionController(config=cfg, pulses_per_mm=pulses_per_mm, guard=self._guard,
                              clock=self.clock, link=lf() if lf is not None else None)
        mc.resend_guard = self._resend_guard
        self._mc = mc
        hcfg = replace(cfg, timeout_ms=self.halt_timeout_ms,
                       fifo_time_ms=self.halt_timeout_ms * self.halt_sends, max_recv=1)
        self._halt = MotionController(config=hcfg, pulses_per_mm=pulses_per_mm, guard=self._halt_guard,
                                      clock=self.clock, link=lf() if lf is not None else None)
        # the channels' frame rings outlive a disconnect (a bug report after a link loss)
        mc.recent, self._halt.recent = self._rings["main"], self._rings["halt"]
        mc.unanswered = self._unanswered
        mc.read_timeout_ms = self.read_retry_ms()
        self._quality = (0, 0.0)
        self._latch = False
        self.link_ok = False
        self._lost = False
        return mc

    # ------------------------------------------------------------------ the link's deadlines
    @property
    def link_deadline_ms(self) -> float:
        """No reply for this long while a job streams = link lost."""
        return self._link_deadline_ms

    @link_deadline_ms.setter
    def link_deadline_ms(self, ms: float) -> None:
        self._link_deadline_ms = float(ms)
        self._set_read_retry()

    @property
    def idle_link_deadline_ms(self) -> float:
        """No reply to a request for this long while no job streams = link lost."""
        return self._idle_link_deadline_ms

    @idle_link_deadline_ms.setter
    def idle_link_deadline_ms(self, ms: float) -> None:
        self._idle_link_deadline_ms = float(ms)
        self._set_read_retry()

    def read_retry_ms(self) -> float:
        """After how long the main channel asks an unanswered register read again
        (:func:`mlaser.controller.client.read_retry_ms`): the status poll of an idle machine
        waited the vendor's 500 ms, then 1500 ms on its second send, so two lost datagrams in a
        row were the idle link deadline (bring-up on the real card, 2026-12-05: "link lost ...
        (idle, deadline 1500 ms)" every few minutes on a link that lost one datagram in 250,
        with a card that answered the halt 10 ms later).  The deadlines are unchanged."""
        return read_retry_ms(self._link_deadline_ms, self._idle_link_deadline_ms)

    def _set_read_retry(self) -> None:
        mc = self._mc
        if mc is not None:
            mc.read_timeout_ms = self.read_retry_ms()

    def link_stats(self) -> dict:
        """The main channel's link counters since it was opened and its last receive timeouts
        (``(time.time(), func, addr, send)``), for the diagnostic bundle; sends nothing."""
        mc = self._mc
        out: dict = {"unanswered": list(self._unanswered)}
        if mc is not None:
            out.update(requests=mc.requests, timeouts=mc.timeouts, resends=mc.resends, stale=mc.stale,
                       worst_reply_ms=round(mc.worst_reply_s * 1000, 1), read_retry_ms=mc.read_timeout_ms,
                       timeout_ms=mc.cfg.timeout_ms, idle_link_deadline_ms=self._idle_link_deadline_ms)
        return out

    def close(self) -> None:
        if not self.wait_halts(10.0):          # a halt on its way goes out on these channels
            log.warning("closing the card channels with a halt still pending")
        self.stop_monitor()
        for m in (self._mc, self._halt):
            if m is not None:
                try:
                    m.close()
                except OSError:
                    pass
        self._mc = self._halt = None
        self.streaming = None

    def recent_frames(self) -> list[tuple]:
        """The last requests of both channels, oldest first: ``(channel, time.time(), func,
        addr, request bytes, reply bytes or None, outcome)``.  A copy of the in-memory rings
        (:attr:`MotionController.recent`); sends nothing (the diagnostic bundle)."""
        out = []
        for ch, ring in self._rings.items():
            for _ in range(5):            # a copy taken while another thread appends: try again
                try:
                    items = list(ring)
                    break
                except RuntimeError:
                    items = []
            out += [(ch, *e) for e in items]
        out.sort(key=lambda e: e[1])
        return out

    def _halt_channel(self) -> Optional[MotionController]:
        h = self._halt
        if h is None:
            return self._mc
        if h.cfg.transport == "tcp" and h._sock is None:
            try:
                h.open()
            except OSError:
                return self._mc           # second TCP connection refused: main channel
        return h

    # ------------------------------------------------------------------ guard
    def clear_latch(self, why: str = "") -> None:
        """A new deliberate operator action (start, jog, move, home): motion allowed again."""
        if self._latch:
            self._latch = False
            audit("halt_latch", cleared_by=why)

    @property
    def halted(self) -> bool:
        return self._latch

    def _check(self, req: F.Request, cls: Cmd) -> Optional[str]:
        why = self.fsm.check(cls)
        if why is None and self._latch and cls & (Cmd.MOTION | Cmd.EMISSION):
            why = f"halted ({self._latch_reason}): start a new action first"
        return why

    def _guard(self, req: F.Request) -> None:
        cls = classify_request(req, self.guarded_outputs)
        probe = self.ui_thread_probe
        if probe is not None and probe():
            self._ui_thread_request(req)
        if cls == Cmd.READ:
            return
        why = self._check(req, cls)
        if why is None and self._lost and cls != Cmd.HALT:
            # the link is known to be down: a command that is not a halt would only wait out
            # the retry policy (seconds per request) and fail; refused at once.  Halt-class
            # commands (stop, PWM / DA 0, outputs off, FIFO stop / clear, alarm reset) still go
            # out, and the monitor keeps repeating the full halt on the halt channel
            why = "the card does not answer (link lost): only halt commands are sent"
        veto = self.request_veto
        if why is None and veto is not None and cls & (Cmd.MOTION | Cmd.EMISSION):
            why = veto()
        if req.func == F.FUNC_WRITE and req.addr == F.REG_FIFO_DATA:
            self.fifo_frames += 1
            if cls & Cmd.EMISSION:
                self.fifo_emitting += 1
            if why:
                audit("command", logging.WARNING, cls=cls.name or str(int(cls)), addr=req.addr,
                      words=list(req.values[:8]), refused=why)
        else:
            audit("command", logging.WARNING if why else logging.INFO, cls=cls.name or str(int(cls)),
                  func=req.func, addr=req.addr, words=list(req.values[:16]), refused=why or None)
        if why:
            self.refused.append((time.time(), cls.name or str(int(cls)), why))
            del self.refused[:-100]
            raise CommandRefused(why, cls)

    def _resend_guard(self, req: F.Request) -> Optional[Callable[[], None]]:
        """The main channel's re-send check (``MotionController.transact``): a request that moves
        or fires and found no reply is sent again only when no halt came since its first send
        and the guard still allows it; otherwise it is refused (CommandRefused) and never goes
        out again (the motion a halt stopped must not follow the halt).  Reads, halts and IO
        are re-sent as before."""
        n = self.halt_count

        def check() -> None:
            cls = classify_request(req, self.guarded_outputs)
            if not cls & (Cmd.MOTION | Cmd.EMISSION):
                return
            why = (f"halted since it was sent ({self._latch_reason or 'halt'}): not sent again"
                   if self.halt_count != n else self._check(req, cls))
            if why:
                audit("command", logging.WARNING, cls=cls.name or str(int(cls)), func=req.func, addr=req.addr,
                      words=list(req.values[:8]), refused=why, resend=True)
                self.refused.append((time.time(), cls.name or str(int(cls)), why))
                del self.refused[:-100]
                raise CommandRefused(why, cls)
        return check

    def _ui_thread_request(self, req: F.Request) -> None:
        self.ui_thread_requests += 1
        import traceback
        site = ""
        for fr in reversed(traceback.extract_stack(limit=12)[:-3]):
            if "/controller/" not in fr.filename.replace("\\", "/"):
                site = f"{fr.filename}:{fr.lineno} {fr.name}"
                break
        if site not in self._ui_warned and len(self._ui_warned) < 50:
            self._ui_warned.add(site)
            log.warning("card request on the GUI thread (func %s addr %s) from %s: it blocks the "
                        "window while the card does not answer", int(req.func), req.addr, site or "?")

    def _halt_guard(self, req: F.Request) -> None:
        cls = classify_request(req, self.guarded_outputs)
        if cls & ~(Cmd.READ | Cmd.HALT | Cmd.IO):
            raise CommandRefused(f"the halt channel carries halts only ({cls!r})", cls)
        if cls != Cmd.READ and not (cls & Cmd.IO and self._is_heartbeat(req)):
            # a queue put, no file I/O here: the log writer thread writes it (logsetup), so a
            # stalled disk never delays the halt command that follows (docs/SAFETY.md §4a)
            audit("command", cls=cls.name or str(int(cls)), func=req.func, addr=req.addr,
                  words=list(req.values[:16]), channel="halt")

    def _is_heartbeat(self, req: F.Request) -> bool:
        n = self.heartbeat_output
        if not n or req.addr != F.REG_MAILBOX or len(req.values) < 4:
            return False
        try:
            sub, bit = F.output_bit(n)
        except ValueError:
            return False
        return req.values[1] == sub and req.values[2] == 1 << bit

    # ------------------------------------------------------------------ halt
    def safe_halt(self, reason: str, pause: bool = False, latch: bool = True) -> HaltResult:
        """Bring the card to a safe state (see the module doc); idempotent, never raises."""
        self._mark_halt(reason, latch)
        return self._send_halt(reason, pause)

    def safe_halt_soon(self, reason: str, pause: bool = False, latch: bool = True) -> threading.Event:
        """:meth:`safe_halt` for the GUI thread: the halt is counted and latched here (pending
        starts are stale, motion is refused from now on), the sequence goes out at once from
        its own thread (with the card off a halt-channel sequence takes up to ~0.6 s).  Returns
        an Event set when it was sent."""
        self._mark_halt(reason, latch)
        return self.send_soon(lambda: self._send_halt(reason, pause), "mlaser-halt")

    def send_soon(self, fn: Callable[[], object], name: str) -> threading.Event:
        """Run a halt sequence (``fn``) from its own thread at once; :meth:`wait_halts` and
        :meth:`close` wait for it, so the channels never close under a halt still on its way
        and every halt given before a disconnect is sent (and recorded) before it ends."""
        from .._sched import start_now
        done = threading.Event()
        with self._soon_lock:
            self._soon.add(done)

        def run() -> None:
            try:
                fn()
            finally:
                with self._soon_lock:
                    self._soon.discard(done)
                done.set()
        start_now(run, name)
        return done

    def wait_halts(self, timeout: float = 10.0) -> bool:
        """Block until every halt started by :meth:`send_soon` ended (bounded)."""
        end = time.monotonic() + timeout
        while True:
            with self._soon_lock:
                pending = list(self._soon)
            if not pending:
                return True
            for ev in pending:
                if not ev.wait(max(0.0, end - time.monotonic())):
                    return False

    def _mark_halt(self, reason: str, latch: bool) -> None:
        self.halt_count += 1                  # every halt makes pending start requests stale
        if latch:
            self._latch = True
            self._latch_reason = reason

    def _send_halt(self, reason: str, pause: bool) -> HaltResult:
        mc = self._halt_channel()
        if mc is None:
            res = HaltResult(reason, [("connection", False, "not connected")], time.monotonic(),
                             time.monotonic(), "none")
        else:
            try:
                p = self.halt_params()
            except Exception:  # noqa: BLE001 - never let a parameter error skip the halt
                p = HaltParams()
            with self._halt_lock:      # whole sequences, never interleaved on the wire
                res = run_halt(mc, p, reason, pause, "halt" if mc is self._halt else "main")
        self.halts.append(res)
        del self.halts[:-50]
        audit("halt", logging.WARNING, reason=reason, ok=res.ok, pause=pause, channel=res.channel,
              ms=round(res.duration_s * 1000, 1),
              failed=[n for n, ok, _e in res.steps if not ok] or None)
        if not res.ok and mc is not None and not pause:
            # the monitor repeats it until it succeeds (under the original reason: the repeat's
            # own " (repeat)" suffix used to be stored and grew on every round)
            self._retry = (reason.removesuffix(" (repeat)"), pause)
        elif res.ok:
            self._retry = None
        return res

    # ------------------------------------------------------------------ monitor
    def start_monitor(self) -> None:
        if is_virtual(self.clock):
            # tests (controller.clock.ManualClock): the ticks come with the clock, no thread
            self._v_next_tick = self.clock.monotonic() + self.monitor_s
            self._v_next_retry = 0.0
            self.clock.add_listener(self._virtual_tick)
            return
        if self._mon is not None and self._mon.is_alive():
            return
        self._mon_stop.clear()
        self._mon = threading.Thread(target=self._monitor, name="mlaser-safety", daemon=True)
        self._mon.start()

    def stop_monitor(self) -> None:
        if is_virtual(self.clock):
            self.clock.remove_listener(self._virtual_tick)
        self._mon_stop.set()
        t = self._mon
        if t is not None and t is not threading.current_thread():
            t.join(timeout=2.0)
        self._mon = None
        if self.heartbeat_output and self._hb_state:
            self._heartbeat_write(False)

    def link_age_s(self, now: Optional[float] = None) -> float:
        """Seconds without a reply (see deadline_s); ``now`` is the monitor's wake-up time, so
        that a host stall during the tick itself is judged on the next tick."""
        now = self.clock.monotonic() if now is None else now
        if self.streaming == "process" and self.child_seen:
            return now - self.child_seen
        mc = self._mc
        if mc is None or not mc.last_ok:
            return 0.0
        if not self.polling_streamer():
            if getattr(mc, "last_sent", 0.0) <= mc.last_ok:
                # idle, and every request sent so far was answered: silence since the last reply
                # is this host not asking (a GUI thread holding the GIL for seconds, e.g. while
                # a large window is built), not the card or the link failing to answer.  A dead
                # link shows as requests sent after the last reply (the poller keeps asking).
                return 0.0
            return now - max(mc.last_ok, self._link_epoch)   # (the end of a host stall, _monitor)
        return now - mc.last_ok

    def deadline_s(self) -> float:
        """No reply for this long = link lost.  While the child process streams it owns the link
        and detects a loss itself (``link_deadline_ms``); the parent only watches the child's
        relays (``child_deadline_ms``, longer: the parent's GIL may be busy with the GUI)."""
        if self.streaming == "process" and self.child_seen:
            return self.child_deadline_ms / 1000.0
        return (self.link_deadline_ms if self.polling_streamer() else self.idle_link_deadline_ms) / 1000.0

    def polling_streamer(self) -> bool:
        """A streamer owns the link (the poller rests).  Not yet while the streaming process
        starts (``streaming == "process"`` before its hello, ``child_seen`` 0): the card has
        nothing of the job, the parent keeps polling it and watches it as when idle, and the
        child's start-up is bounded by ``ProcessStreamer.startup_s`` (CI, Windows: the parent
        counted the child's start-up against the 0.5 s streaming deadline, "link lost")."""
        return self.streaming == "thread" or (self.streaming == "process" and bool(self.child_seen))

    def _monitor(self) -> None:
        # Absolute deadlines: the link / retry tick (monitor_s) and each heartbeat edge.  A
        # timed wait on a host whose timers fire late (the macOS runners' VMs: a 16-50 ms wait
        # comes 50-150 ms late, a 2 ms sleep 8-25 ms) overran the next deadline by its lateness;
        # once that was more than half a heartbeat period the edge was resynchronised and lost
        # (CI: 2.9-3.2 edges/s of 4 under 300 ms late waits).  So a timed wait ends ``late``
        # before the deadline (``late``: the worst lateness of the timed waits, decaying with
        # LATE_HALF_LIFE_S), and the rest is slept in short slices (MONITOR_SLICE_S), whose
        # lateness is small: the edge comes within about one slice's lateness of its time,
        # however late the long waits are.  Where timers are accurate ``late`` stays near zero
        # (one wait and a slice or two per deadline).
        next_retry = 0.0
        next_tick = time.monotonic() + self.monitor_s
        late = 0.0
        t_late = time.monotonic()
        stop = self._mon_stop
        while True:
            due = next_tick
            if self.heartbeat_output and self.heartbeat_hz > 0 and self._hb_next > 0.0:
                due = min(due, self._hb_next)
            t0 = time.monotonic()
            late *= 0.5 ** ((t0 - t_late) / LATE_HALF_LIFE_S)
            t_late = t0
            req = due - t0 - late - MONITOR_SLICE_S
            if req >= 0.001:
                if stop.wait(req):
                    break
                now = time.monotonic()
                late = min(max(late, now - t0 - req), LATE_MAX_S)
            else:
                req = min(max(0.0, due - t0), MONITOR_SLICE_S)
                if req > 0.0:
                    time.sleep(req)
                if stop.is_set():
                    break
                now = time.monotonic()
            # this thread itself woke far too late: the whole host stalled (another thread
            # held the interpreter), the poller's requests timed out on the wall clock
            # without the card being at fault; while idle the card gets a full deadline
            # again from the end of the stall
            if now - t0 - req > HOST_STALL_S and not self.polling_streamer():
                self._link_epoch = now
            if now < due:
                continue                        # a slice before the deadline
            try:
                if now >= next_tick:
                    next_tick = now + self.monitor_s
                    self._tick_link(now)
                    now = time.monotonic()
                    if self._retry is not None and now >= next_retry:
                        next_retry = now + self.halt_retry_s
                        reason, pause = self._retry
                        self.safe_halt(f"{reason} (repeat)", pause, latch=False)
                self._tick_heartbeat(time.monotonic())
            except Exception:  # noqa: BLE001 - the monitor must keep running
                log.exception("safety monitor")

    _v_next_tick = 0.0
    _v_next_retry = 0.0

    def _virtual_tick(self, now: float) -> None:
        """The monitor on an injected clock (tests, controller.clock.ManualClock): the link and
        retry ticks and the heartbeat edges when that clock passes their time, in the thread
        that moved it.  No host-stall allowance: virtual time does not stall."""
        if self._mc is None:
            return
        try:
            if now >= self._v_next_tick:
                self._v_next_tick = now + self.monitor_s
                self._tick_link(now)
                if self._retry is not None and now >= self._v_next_retry:
                    self._v_next_retry = now + self.halt_retry_s
                    reason, pause = self._retry
                    self.safe_halt(f"{reason} (repeat)", pause, latch=False)
            self._tick_heartbeat(now)
        except Exception:  # noqa: BLE001 - the monitor must keep running
            log.exception("safety monitor")

    def _tick_link(self, now: Optional[float] = None) -> None:
        mc = self._mc
        if mc is None or not mc.last_ok:
            return
        age = self.link_age_s(now)
        if age > self.deadline_s():
            if not self._lost:
                self._lost = True
                self.link_ok = False
                mc.link_lost = True
                why = (f"no reply from the card for {age * 1000:.0f} ms "
                       f"({'streaming' if self.streaming else 'idle'}, deadline "
                       f"{self.deadline_s() * 1000:.0f} ms)")
                detail = None
                if not (self.streaming == "process" and self.child_seen):
                    # this channel was the one waiting: say for what (a request sent again and
                    # again without a reply, or nothing sent at all)
                    t = self.clock.monotonic() if now is None else now
                    detail = link_lost_detail(mc.pending, t, getattr(mc, "last_sent", 0.0))
                    why += f": {detail}"
                audit("link", logging.ERROR, status="lost", age_ms=round(age * 1000), streaming=self.streaming,
                      pending=detail, requests=mc.requests, timeouts=mc.timeouts, resends=mc.resends)
                if self.on_link_lost is not None:
                    self.on_link_lost(why)
        else:
            if self._lost:
                self._lost = False
                mc.link_lost = False
                audit("link", status="restored")
                if self.on_link_restored is not None:
                    self.on_link_restored()
            self.link_ok = True
        self._tick_quality(mc)

    def _tick_quality(self, mc: MotionController) -> None:
        """One audit line when the main channel has lost datagrams since the last one, at most
        every LINK_QUALITY_EVERY_S: a link that loses some shows nowhere else (a re-sent read
        is answered), and how many it loses is the first question after a "link lost"."""
        n, t0 = self._quality
        if mc.timeouts == n:
            return
        t = time.monotonic()
        if t0 and t - t0 < LINK_QUALITY_EVERY_S:
            return
        self._quality = (mc.timeouts, t)
        audit("link_quality", logging.WARNING, requests=mc.requests, timeouts=mc.timeouts, resends=mc.resends,
              stale=mc.stale, worst_reply_ms=round(mc.worst_reply_s * 1000, 1), read_retry_ms=mc.read_timeout_ms)

    def _tick_heartbeat(self, now: float) -> None:
        if not self.heartbeat_output or self.heartbeat_hz <= 0:
            return
        alive = (self._mc is not None and self.fsm.state not in (SafetyState.FAULT, SafetyState.OFFLINE)
                 and not self._lost and not self.heartbeat_held)
        if not alive:
            if self._hb_state:
                self._heartbeat_write(False)
            # no edge is due while stopped: a deadline left in the past made the monitor loop
            # spin (a whole core, and the interpreter's lock, for as long as a fault stayed
            # latched); the first edge after it comes at once, as after any stall
            self._hb_next = 0.0
            return
        if now >= self._hb_next:
            half = 1.0 / (2.0 * self.heartbeat_hz)
            # phase-locked (the edges keep the configured rate however late a wake-up is),
            # resynchronised after a stall of more than half a period
            self._hb_next = self._hb_next + half if now - self._hb_next < half else now + half
            self._heartbeat_write(not self._hb_state)

    def set_heartbeat_output(self, output: int) -> None:
        """Move the heartbeat to another output (or 0 = off).  The old output is switched off
        first if it is high, so a watchdog relay on it cannot stay energised by a stale level."""
        output = int(output)
        if output == self.heartbeat_output:
            return
        if self.heartbeat_output and self._hb_state:
            self._heartbeat_write(False)
        self.heartbeat_output = output
        self._hb_state = False
        self._hb_next = 0.0

    def _heartbeat_write(self, on: bool) -> None:
        mc = self._halt_channel()
        if mc is None:
            return
        try:
            mc.set_output(self.heartbeat_output, on)
            self._hb_state = on
            self.heartbeat_toggles += 1
        except (ControllerError, OSError, ValueError):
            self.heartbeat_errors += 1


__all__ = ["SafetySupervisor", "CardHandle", "CommandRefused", "HaltParams", "HaltResult",
           "halt_steps", "run_halt", "REFUSED_CODE"]
