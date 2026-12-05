"""The streaming child's link report, and its quick re-send of a register read.

Bring-up on the real card (2026-12-05): a Frame run faulted "link lost: no reply from the card
for 170 ms" 2.3 s into the job, and the card answered within 2 ms right after.  Nothing recorded
what the streaming process had been waiting for, so a lost datagram, a slow card and a held-up
process could not be told apart.  And one lost datagram was enough: a request waited the
transport's 500 ms for its reply before it went out again, past the 150 ms link deadline.

=====================================  =======================================  ====================
scenario                               before                                   asserted
=====================================  =======================================  ====================
one read reply lost while streaming    "link lost" (500 ms wait > 150 ms)       the job goes on; the
                                                                                report counts it
link down while streaming              "no reply from the card for N ms"        FAULT as before, and
                                                                                the text and report
                                                                                name the request
a write whose reply does not come      waits timeout_ms                         unchanged
=====================================  =======================================  ====================

The link deadline is not changed by any of this.
"""
from __future__ import annotations

import collections
import json
import time

import pytest

from mlaser.controller.client import ControllerError, MotionController, TransportConfig
from mlaser.controller.clock import ManualClock
from mlaser.controller.simulator import CardSimulator
from mlaser.controller.stream import link_lost_detail
from mlaser.machine.safety import SafetyState
from mlaser.protocol import frames as F

from safety_helpers import start_and_run, wait_until


def test_link_lost_detail_names_what_was_waiting():
    assert link_lost_detail((F.FUNC_READ, 0, 10.0, 1), 10.168, 10.0) == \
        "read of register 0 sent 168 ms ago is unanswered"
    assert link_lost_detail((F.FUNC_WRITE, F.REG_FIFO_DATA, 10.0, 2), 10.2, 10.1) == \
        "FIFO data write sent 200 ms ago is unanswered after 2 sends"
    assert link_lost_detail((F.FUNC_WRITE, 103, 10.0, 1), 10.2, 10.0) == \
        "write to register 103 sent 200 ms ago is unanswered"
    # nothing in flight: the process itself sent nothing (not a lost datagram)
    assert link_lost_detail(None, 10.17, 10.0) == \
        "no request was waiting for a reply, the last one went out 170 ms ago"
    assert link_lost_detail(None, 10.17, 10.0, late_s=0.16).endswith("; the link watch ran 160 ms late")
    assert "late" not in link_lost_detail(None, 10.17, 10.0, late_s=0.01)      # an ordinary tick


class _LossyLink:
    """An in-memory link that loses the first ``lose`` replies (the card executes the request)
    and notes what the client had marked as in flight at every send and how long it waited."""

    def __init__(self, sim, clock, lose: int) -> None:
        self.sim, self.clock, self.lose = sim, clock, lose
        self.mc: MotionController | None = None
        self.q: collections.deque = collections.deque()
        self.in_flight: list = []
        self.waits: list[float] = []

    def send(self, data: bytes) -> None:
        assert self.mc is not None
        self.in_flight.append(self.mc.pending)
        out = self.sim.handle(bytes(data))
        if self.lose > 0:
            self.lose -= 1
        elif out is not None:
            self.q.append(out)

    def recv(self, timeout_s: float):
        if self.q:
            return self.q.popleft()
        self.waits.append(timeout_s)
        self.clock.sleep(timeout_s)
        return None

    def drain(self) -> None:
        pass

    def close(self) -> None:
        self.q.clear()


def _client(lose: int, read_timeout_ms=None):
    clock = ManualClock()
    link = _LossyLink(CardSimulator(), clock, lose)
    mc = MotionController(config=TransportConfig(host="127.0.0.1", port=1), clock=clock, link=link)
    link.mc = mc
    mc.read_timeout_ms = read_timeout_ms
    return mc.open(), link, clock


def test_client_marks_the_request_in_flight_and_counts():
    mc, link, clock = _client(lose=1)
    t0 = clock.monotonic()
    assert mc.pending is None
    assert mc.read_reg(1001) == 20177
    # the vendor's policy: one 500 ms wait, then the re-send that is answered
    assert link.waits == [0.5] and clock.monotonic() - t0 == pytest.approx(0.501, abs=1e-6)
    assert link.in_flight == [(F.FUNC_READ, 1001, t0, 1), (F.FUNC_READ, 1001, t0, 2)]
    assert mc.pending is None                                    # cleared when the exchange ends
    assert (mc.timeouts, mc.resends, mc.stale) == (1, 1, 0)
    assert mc.worst_reply_s == pytest.approx(0.501, abs=1e-6)    # from the first send
    link.lose = 99                                               # and cleared after a failure too
    with pytest.raises(ControllerError):
        mc.read_reg(1001)
    assert mc.pending is None and mc.resends == 3


def test_read_timeout_applies_to_reads_only():
    mc, link, clock = _client(lose=1, read_timeout_ms=50.0)
    t0 = clock.monotonic()
    assert mc.read_reg(1001) == 20177
    assert link.waits == [0.05] and clock.monotonic() - t0 == pytest.approx(0.051, abs=1e-6)
    link.waits.clear()
    link.lose = 1
    mc.write_reg(F.REG_FIFO_CTRL, int(F.FIFO_STOP))
    assert link.waits == [0.5]                                   # a write waits as before
    mc.read_timeout_ms = 5000.0                                  # never longer than the transport's
    link.waits.clear()
    link.lose = 1
    mc.read_reg(1001)
    assert link.waits == [0.5]


# One rerun allowed: the simulator runs in the test process with the real 150 ms deadline
# (docs/dev/TESTING.md "Timing-sensitive tests"); no bound is loosened.
@pytest.mark.flaky(reruns=1)
def test_one_lost_read_reply_does_not_end_the_job(make_ctl):
    ctl = make_ctl(process=True, link_deadline_ms=150.0)
    start_and_run(ctl, run_s=0.5)
    sim = ctl.sim
    sim.faults.read_reply_loss = 1
    assert wait_until(lambda: sim.faults.lost_replies == 1, 2.0) is not None
    moved = sim.position(0)
    assert wait_until(lambda: sim.position(0) != moved, 1.0) is not None
    assert wait_until(lambda: ctl.fsm.state == SafetyState.FAULT, 0.5) is None, ctl.fsm.fault
    assert ctl.stop().wait(10) and ctl.wait_job(10)
    rep = ctl.stream_link_reports[-1]
    assert rep.get("fault") is None and rep["timeouts"] >= 1 and rep["resends"] >= 1
    assert rep["read_retry_ms"] == pytest.approx(50.0) and rep["link_deadline_ms"] == pytest.approx(150.0)
    # the lost reply cost one retry period, as far as the clock that measures it can tell: its
    # step is 15.6 ms on Windows with Python 3.12, where a 50 ms wait can read as 46 ms
    # (CI: "assert 46.0 >= 50.0").  Elsewhere the step is far below a millisecond
    step_ms = time.get_clock_info("monotonic").resolution * 1000.0
    assert rep["worst_reply_ms"] >= 50.0 - step_ms


@pytest.mark.flaky(reruns=1)
def test_link_loss_says_what_was_waiting_and_reaches_the_bundle(make_ctl, tmp_path):
    from mlaser.diag import bundle as B
    ctl = make_ctl(process=True, link_deadline_ms=150.0)
    start_and_run(ctl, run_s=0.5)
    ctl.sim.link_down(True)
    t_fault = wait_until(lambda: ctl.fsm.state == SafetyState.FAULT, 3.0)
    assert t_fault is not None and t_fault < 0.4                 # the deadline is what it was
    why = ctl.fsm.fault
    assert why.startswith("link lost: no reply from the card for ") and "is unanswered" in why, why
    assert wait_until(lambda: any(r.get("fault") for r in ctl.stream_link_reports), 2.0) is not None
    rep = next(r for r in ctl.stream_link_reports if r.get("fault"))
    assert rep["fault"]["kind"] == "link_lost" and rep["fault"]["why"] in why
    assert rep["pending"] is not None and rep["pending"]["sends"] >= 1 and rep["pending"]["ms"] > 0
    assert rep["since_reply_ms"] > 150.0 and rep["frames"]
    ctl.sim.link_down(False)
    assert ctl.wait_job(8)
    c = B.controller_snapshot(ctl)
    json.dumps(c["stream_link"])                                 # plain data
    rec = next(r for r in c["stream_link"] if r.get("fault"))
    assert rec["t"] and rec["pending"] == rep["pending"]
    assert rec["frames"] and {f["channel"] for f in rec["frames"]} == {"stream"}
    assert all(f["outcome"] == "ok" for f in rec["frames"][:-1])  # it answered until the loss


def test_bundle_drops_out_of_scope_frames_of_a_link_report():
    from types import SimpleNamespace
    from mlaser.diag import bundle as B
    frames = [("stream", 1.0, 0x30, a, b"\x01", b"\x02", "ok") for a in (*B.EXCLUDED_REGISTERS, 0)]
    ctl = SimpleNamespace(stream_link_reports=[{"t": 1.0, "timeouts": 0, "frames": frames}, {"t": 2.0, "timeouts": 1}])
    out = B.controller_snapshot(ctl)["stream_link"]
    assert [f["addr"] for f in out[0]["frames"]] == [0] and "frames" not in out[1] and out[1]["timeouts"] == 1
