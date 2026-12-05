"""A register read is asked again before the link deadline, on the main channel too.

Bring-up on the real card (2026-12-05): "link lost: no reply from the card for 1516 ms (idle,
deadline 1500 ms)" every twenty minutes or so with the machine sitting idle, and "link restored"
half a second later.  The link lost about one datagram in 250 (the status poll's frames show a
562 ms gap now and then: one 500 ms wait, the re-send answered at once).  Under the vendor's
retry policy a read waits 500 ms for its first send and 3 x 500 ms for its second without
sending again: two lost datagrams in a row are 2000 ms of silence, past the idle link deadline,
with a card that answered the halt 10 ms later.  The streaming child already asked its reads
again after 50 ms, but only twice in the first 200 ms: two in a row were past its 150 ms too.

=====================================  =====================================  ====================
scenario                               before                                 asserted
=====================================  =====================================  ====================
two (or ten) replies to the idle       FAULT "link lost ... (idle, deadline   no fault: the read is
status poll lost in a row              1500 ms)"                              sent again every 50 ms
two read replies lost in a row while   FAULT "link lost" (50 + 150 ms)        the job goes on
a job streams (deadline 150 ms)
the card gone while idle               FAULT after 1500 ms                    FAULT after 1500 ms,
                                                                              and the text names
                                                                              the request
a read nobody answers                  given up after 3.5 s                   given up after 3.5 s
a write whose reply does not come      waits 500 ms, then 3 x 500 ms          unchanged
late replies of a read sent twice      each used up a receive try of the      they are skipped; the
                                       next request (a write went out again   wait is one timeout
                                       with no timeout)                       in all
=====================================  =====================================  ====================

No deadline is changed: a link on which nothing is answered is lost after the same time.
"""
from __future__ import annotations

import collections
import json

import pytest

from mlaser.controller.client import ControllerError, MotionController, TransportConfig, read_retry_ms
from mlaser.controller.clock import ManualClock
from mlaser.controller.memlink import MemoryLink
from mlaser.controller.simulator import CardSimulator
from mlaser.machine.safety import SafetyState
from mlaser.protocol import frames as F

from safety_helpers import start_and_run, wait_until
from test_stream_link_report import _client


def test_read_retry_period():
    assert read_retry_ms(150.0) == pytest.approx(50.0)                 # the streaming child's
    assert read_retry_ms(150.0, 1500.0) == pytest.approx(50.0)         # the main channel's
    assert read_retry_ms(1000.0, 200.0) == pytest.approx(40.0)         # five sends in the idle deadline
    assert read_retry_ms(20.0, 200.0) == pytest.approx(10.0)           # never a busy loop


def test_quick_read_is_sent_again_every_period_until_answered():
    mc, link, clock = _client(lose=5, read_timeout_ms=50.0)
    t0 = clock.monotonic()
    assert mc.read_reg(1001) == 20177
    assert link.waits == [0.05] * 5                                  # before: 0.05, then 3 x 0.05 listening
    assert clock.monotonic() - t0 == pytest.approx(5 * 0.051, abs=1e-6)
    assert [p[3] for p in link.in_flight] == [1, 2, 3, 4, 5, 6] and {p[2] for p in link.in_flight} == {t0}
    assert (mc.timeouts, mc.resends, mc.stale) == (5, 5, 0)
    assert [(fn, addr, n) for _t, fn, addr, n in mc.unanswered] == [(F.FUNC_READ, 1001, n) for n in range(1, 6)]


def test_quick_read_gives_up_after_the_vendors_time():
    vendor, vlink, vclock = _client(lose=10**6)
    t0 = vclock.monotonic()
    with pytest.raises(ControllerError):
        vendor.read_reg(1001)
    patience = sum(vlink.waits)
    assert vlink.waits == [0.5] * 7 and vendor.resends == 2          # 1 wait, then 3 for each further send
    assert vclock.monotonic() - t0 == pytest.approx(patience + 0.003, abs=1e-6)

    mc, link, clock = _client(lose=10**6, read_timeout_ms=50.0)
    with pytest.raises(ControllerError) as e:
        mc.read_reg(1001)
    assert e.value.code == F.ERR_TIMEOUT
    assert sum(link.waits) == pytest.approx(patience) and set(link.waits) == {0.05}
    assert mc.resends == 69 and mc.pending is None
    assert len(mc.unanswered) == mc.unanswered.maxlen                # a ring, not a log

    # a link that is known to be lost: one vendor wait in all, as before
    for m, ln in ((vendor, vlink), (mc, link)):
        m.link_lost = True
        ln.waits.clear()
        with pytest.raises(ControllerError):
            m.read_reg(1001)
        assert sum(ln.waits) == pytest.approx(0.5)


def test_quick_read_stops_when_the_link_watch_gives_the_link_up():
    mc, link, clock = _client(lose=10**6, read_timeout_ms=50.0)
    n = [0]

    def recv(timeout_s, _recv=link.recv):
        n[0] += 1
        if n[0] == 4:
            mc.link_lost = True                                      # the supervisor's monitor, at its deadline
        return _recv(timeout_s)
    link.recv = recv
    with pytest.raises(ControllerError):
        mc.read_reg(1001)
    assert len(link.waits) == 4                                      # not the other 66


def test_a_write_waits_as_before():
    mc, link, clock = _client(lose=2, read_timeout_ms=50.0)
    mc.write_reg(F.REG_FIFO_CTRL, int(F.FIFO_STOP))
    assert link.waits == [0.5] * 4 and mc.resends == 2               # the second send listens 3 x 500 ms
    link.lose, link.waits[:] = 10**6, []
    with pytest.raises(ControllerError):
        mc.write_reg(F.REG_FIFO_CTRL, int(F.FIFO_STOP))
    assert link.waits == [0.5] * 7


class _SendFails:
    """A link whose send fails at once (macOS: EHOSTDOWN when the card has no power)."""

    def __init__(self, clock) -> None:
        self.clock, self.sends = clock, 0

    def send(self, data: bytes) -> None:
        self.sends += 1
        raise OSError(64, "Host is down")

    def recv(self, timeout_s: float):
        self.clock.sleep(timeout_s)
        return None

    def drain(self) -> None:
        pass

    def close(self) -> None:
        pass


def test_a_refused_send_is_tried_as_often_as_before():
    clock = ManualClock()
    link = _SendFails(clock)
    mc = MotionController(config=TransportConfig(host="127.0.0.1", port=1), clock=clock, link=link)
    mc.read_timeout_ms = 50.0
    mc.open()
    t0 = clock.monotonic()
    with pytest.raises(ControllerError) as e:
        mc.read_reg(1001)
    assert e.value.code == F.ERR_HOST_UNREACHABLE
    assert link.sends == 3 and clock.monotonic() - t0 == pytest.approx(0.03, abs=1e-6)   # not 70 sends


class _Scripted:
    """A link on a simulator whose replies the test can hold back and deliver later."""

    def __init__(self, sim, clock) -> None:
        self.sim, self.clock = sim, clock
        self.q: collections.deque = collections.deque()
        self.held: list[bytes] = []
        self.hold = 0                       # replies to hold back
        self.sent: list[bytes] = []
        self.waits: list[float] = []
        self.late: list[tuple[float, bytes]] = []       # (after this much of a wait, datagram)

    def send(self, data: bytes) -> None:
        self.sent.append(bytes(data))
        out = self.sim.handle(bytes(data))
        if out is None:
            return
        if self.hold > 0:
            self.hold -= 1
            self.held.append(out)
        else:
            self.q.append(out)

    def recv(self, timeout_s: float):
        if self.q:
            return self.q.popleft()
        if self.late and self.late[0][0] <= timeout_s:
            dt, data = self.late.pop(0)
            self.clock.sleep(dt)
            return data
        self.waits.append(timeout_s)
        self.clock.sleep(timeout_s)
        return None

    def drain(self) -> None:
        self.q.clear()

    def close(self) -> None:
        self.q.clear()


def _scripted():
    clock = ManualClock()
    link = _Scripted(CardSimulator(), clock)
    mc = MotionController(config=TransportConfig(host="127.0.0.1", port=1), clock=clock, link=link)
    return mc.open(), link, clock


def test_stale_replies_neither_use_up_nor_restart_a_wait():
    mc, link, clock = _scripted()
    # the late replies of other requests (a read that was sent again and answered each time)
    stale = [link.sim.handle(F.encode_request(F.Request(F.FUNC_READ, 1001, 1, tid=0x7000 + i))) for i in range(4)]
    # they arrive 100 ms apart while a write waits for its own reply, which is lost
    link.late = [(0.1, d) for d in stale]
    link.hold = 1
    t0 = clock.monotonic()
    mc.write_reg(F.REG_FIFO_CTRL, int(F.FIFO_STOP))
    # before: the four used up the first send's try and the second send's three, and the write
    # went out a third time 0.4 s after the first, with no timeout at all
    assert len(link.sent) == 2 and (mc.stale, mc.timeouts, mc.resends) == (4, 1, 1)
    assert link.waits == [pytest.approx(0.1)]                        # 4 x 100 ms + this: one 500 ms wait
    assert clock.monotonic() - t0 == pytest.approx(0.501, abs=1e-6)
    # and one that comes after the wait is over does not start another
    link.late = [(0.5, stale[0])]
    link.hold, link.sent[:], link.waits[:] = 1, [], []
    t0 = clock.monotonic()
    mc.write_reg(F.REG_FIFO_CTRL, int(F.FIFO_STOP))
    assert len(link.sent) == 2 and link.waits == [] and clock.monotonic() - t0 == pytest.approx(0.501, abs=1e-6)


def test_drain_drops_every_pending_datagram():
    import socket
    srv = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    srv.bind(("127.0.0.1", 0))
    mc = MotionController(config=TransportConfig(host="127.0.0.1", port=srv.getsockname()[1]))
    try:
        mc.open()
        mc._send(b"x")                                               # so the server knows the client's port
        _, peer = srv.recvfrom(64)
        for i in range(5):
            srv.sendto(b"late %d" % i, peer)
        assert wait_until(lambda: mc._recv(0.2) is not None, 1.0) is not None    # they are there
        mc._drain()
        assert mc._recv(0.05) is None                                # before: three were still waiting
    finally:
        mc.close()
        srv.close()
    # and the in-memory link of the unit seam does the same
    link = MemoryLink(CardSimulator(), ManualClock())
    for _ in range(3):
        link.send(F.encode_request(F.Request(F.FUNC_READ, 1001, 1)))
    link.drain()
    assert not link._pending


# ----------------------------------------------------------------------------- the idle machine
def _poll(ctl) -> bool:
    return ctl._poll_once()


def test_lost_poll_replies_while_idle_are_no_fault(seam_ctl):
    ctl, clock = seam_ctl(link_deadline_ms=150.0)       # the real card's
    mc = ctl._sup._mc
    assert mc.read_timeout_ms == pytest.approx(50.0)                 # set by the supervisor
    assert ctl._sup.idle_link_deadline_ms == 1500.0 and ctl._sup.link_deadline_ms == 150.0
    assert _poll(ctl)
    for lost in (2, 10):                                             # the owner's fault was two
        before = mc.timeouts
        ctl.sim.faults.read_reply_loss = lost
        t0 = clock.monotonic()
        assert _poll(ctl)
        assert mc.timeouts - before == lost
        assert clock.monotonic() - t0 < 1.0                          # 10 x 50 ms, far from 1500 ms
        clock.advance(0.2)                                           # the monitor ticks
        assert ctl.fsm.state != SafetyState.FAULT, ctl.fsm.fault
        assert ctl._sup.link_ok and not mc.link_lost
    stats = ctl._sup.link_stats()
    assert stats["timeouts"] == 12 and stats["resends"] == 12 and stats["read_retry_ms"] == pytest.approx(50.0)
    assert len(stats["unanswered"]) == 12


def test_a_dead_link_while_idle_faults_at_the_same_deadline_and_says_what_waited(seam_ctl):
    from mlaser.diag import bundle as B
    ctl, clock = seam_ctl(link_deadline_ms=150.0)       # the real card's
    mc = ctl._sup._mc
    assert _poll(ctl)
    ctl.sim.link_down(True)
    t0 = clock.monotonic()
    seen: list[float] = []
    lost = ctl._sup.on_link_lost
    ctl._sup.on_link_lost = lambda why: (seen.append(clock.monotonic()), lost(why))
    assert not _poll(ctl)
    assert ctl.fsm.state == SafetyState.FAULT
    why = ctl.fsm.fault
    assert why.startswith("link lost: no reply from the card for 15"), why
    assert "(idle, deadline 1500 ms): read of register " in why and " is unanswered after 3" in why, why
    # the deadline is what it was: the fault comes with the first monitor tick after 1500 ms
    assert seen and 1.5 < seen[0] - t0 <= 1.5 + 0.05 + 0.051
    # the read that was waiting ends with the link (before: it listened on to 3.5 s); the
    # poll's other reads then take the one 500 ms each that a lost link is given
    first = [n for _t, _fn, addr, n in mc.unanswered if addr == mc.unanswered[0][2]]
    assert 29 <= max(first) <= 32 and clock.monotonic() - t0 < 3.4
    c = B.controller_snapshot(ctl)
    json.dumps(c["link"])                                            # plain data
    assert c["link"]["timeouts"] == mc.timeouts >= 30 and c["link"]["read_retry_ms"] == pytest.approx(50.0)
    un = c["link"]["unanswered"]
    assert un and un[-1]["func"] == f"0x{int(F.FUNC_READ):02x}" and un[-1]["send"] >= 30 and un[-1]["t"]


def test_changing_a_deadline_moves_the_read_retry(seam_ctl):
    ctl, _clock = seam_ctl(link_deadline_ms=150.0)
    sup = ctl._sup
    sup.idle_link_deadline_ms = 200.0
    assert sup._mc.read_timeout_ms == pytest.approx(40.0)
    sup.idle_link_deadline_ms = 1500.0
    sup.link_deadline_ms = 60.0
    assert sup._mc.read_timeout_ms == pytest.approx(20.0)
    sup.link_deadline_ms = 150.0
    assert sup._mc.read_timeout_ms == pytest.approx(50.0)


def test_bundle_drops_out_of_scope_requests_of_the_link_block():
    from types import SimpleNamespace
    from mlaser.diag import bundle as B
    un = [(1.0, 0x30, a, 1) for a in (*B.EXCLUDED_REGISTERS, 1000)]
    sup = SimpleNamespace(link_stats=lambda: {"timeouts": 3, "unanswered": un})
    out = B.controller_snapshot(SimpleNamespace(_sup=sup))["link"]
    assert out["timeouts"] == 3 and [u["addr"] for u in out["unanswered"]] == [1000]


# ----------------------------------------------------------------------------- while streaming
# One rerun allowed: the simulator runs in the test process with the real 150 ms deadline
# (docs/dev/TESTING.md "Timing-sensitive tests"); no bound is loosened.
@pytest.mark.flaky(reruns=1)
@pytest.mark.parametrize("process", [True, False], ids=["process", "thread"])
def test_two_lost_read_replies_in_a_row_do_not_end_the_job(make_ctl, process):
    ctl = make_ctl(process=process, link_deadline_ms=150.0)
    start_and_run(ctl, run_s=0.5)
    sim = ctl.sim
    sim.faults.read_reply_loss = 2
    assert wait_until(lambda: sim.faults.lost_replies >= 2, 2.0) is not None
    moved = sim.position(0)
    assert wait_until(lambda: sim.position(0) != moved, 1.0) is not None
    assert wait_until(lambda: ctl.fsm.state == SafetyState.FAULT, 0.5) is None, ctl.fsm.fault
    assert ctl.stop().wait(10) and ctl.wait_job(10)
    assert ctl.fsm.fault is None or "link lost" not in ctl.fsm.fault
