"""Every job ends with the end marker (FIFO op 3001).

Bring-up on the real card (2026-12-05): the first Frame that ran to its end faulted there, "card
alarm during the job: FIFO starvation (9005)", with the head at the end of the rectangle.  The
rebuild's stream ended with its last step; the original's ends with one more item, the 3001 of
ManuItem class 0xe (the owner's capture of the original's Frame: 24 512 steps, then 3001, and the
alarm word stays 0).  The card takes a FIFO that runs empty after the marker as the end of the
program, and one that runs empty after a step as starvation.

==================================  ==================================  ========================
scenario                            before                              asserted
==================================  ==================================  ========================
Frame / dry run / cut to the end    stream ends with a step or a        the last item is 3001;
                                    process item; alarm 9005 on the     no alarm, no fault
                                    card at the end
a stream without the marker         (the simulator took it)             the simulator raises the
                                                                        alarm like the card and
                                                                        the job ends in FAULT
jog back / resume                   no marker                           the last item is 3001
==================================  ==================================  ========================

The alarm is not masked anywhere: a FIFO that really runs dry in a job still stops it.
"""
from __future__ import annotations

from mlaser.controller import alarms as A
from mlaser.controller.client import MotionController, TransportConfig
from mlaser.controller.simulator import CardSimulator
from mlaser.controller.stream import JobStreamer, WireJob
from mlaser.machine.safety import SafetyState
from mlaser.nc import resume as R
from mlaser.nc.compiler import compile_frame, compile_items, compile_job
from mlaser.protocol import frames as F
from mlaser.toolpath import items as I

from safety_helpers import rect_doc, wait_until


def _ops(wire) -> list[int]:
    return [w[0] & 0xFFFF for w in wire]


def test_frame_ends_with_the_marker_like_the_original():
    job = compile_frame((10.0, 20.0, 223.0, 195.2))
    ops = _ops(job.wire)
    # the original's Frame: steps, then exactly one 3001 as the last item
    assert ops[-1] == F.OP_MARK and ops.count(F.OP_MARK) == 1 and set(ops[:-1]) == {F.OP_STEP}
    assert job.steps == len(ops) - 1 and job.process_items == 1
    assert job.frames(1)[-1][-1] & 0xFFFF == F.OP_MARK              # and it is what goes to the card
    idx, mi = job.manu[-1]
    assert idx == len(ops) - 1 and int(mi.cls) == 0xE               # ManuItem class 0xe, as in MainApp


def test_every_compiled_job_ends_with_the_marker():
    doc = rect_doc(w=40, h=30)
    for dry in (False, True):
        job = compile_job(doc, dry_run=dry)
        ops = _ops(job.wire)
        assert ops[-1] == F.OP_MARK, (dry, ops[-5:])
        assert job.steps == ops.count(F.OP_STEP)                    # the marker is no step
    # nothing to do: nothing is sent (the original's Frame leaves early without samples too)
    assert len(compile_items([]).wire) == 0
    # a piece that is put in front of another stream stays open
    piece = compile_items([I.Rapid((0.0, 0.0), (5.0, 0.0))], dry_run=True, end_mark=False)
    assert F.OP_MARK not in _ops(piece.wire)


def test_jog_back_and_resume_end_with_the_marker():
    job = compile_job(rect_doc(w=40, h=30))
    mid = len(job.wire) // 2
    back, _new = R.along_path(job, mid, -5.0)
    ops = _ops(back.wire)
    assert ops[-1] == F.OP_MARK and ops.count(F.OP_MARK) == 1 and back.steps == len(ops) - 1
    px, py = R.position_mm(job, mid)
    res = R.resume_job(job, mid, current_mm=(px + 3.0, py + 2.0))
    ops = _ops(res.wire)
    assert ops[-1] == F.OP_MARK and ops[-2] != F.OP_MARK            # one, not two
    # the approach rapid in front carries no marker of its own: none sits between two steps
    assert not [i for i in range(1, len(ops) - 1)
                if ops[i] == F.OP_MARK and ops[i - 1] == F.OP_STEP and ops[i + 1] == F.OP_STEP]
    assert ops[0] == F.OP_STEP                                      # the approach is there
    # a breakpoint at the very end: the approach alone is still a closed program
    end = R.resume_job(job, len(job.wire), current_mm=(px, py))
    assert not end.wire or _ops(end.wire)[-1] == F.OP_MARK


def _run(wire) -> tuple[int, bool]:
    """Stream ``wire`` to a simulator to the end: (alarm word 2, FIFO left running)."""
    sim = CardSimulator(time_scale=4.0).start()
    try:
        with MotionController(config=TransportConfig(host="127.0.0.1", port=sim.port)) as mc:
            JobStreamer(mc).run_job(WireJob(wire, period_ms=1.0), timeout_s=30)
            assert sim.wait_idle(5)
            return sim.state.alarm_w2, sim.state.fifo_running
    finally:
        sim.stop()


def test_card_model_starves_without_the_marker_and_not_with_it():
    steps = [F.encode_step(20, 0, 5000, 0, 0) for _ in range(600)]
    w2, _ = _run(steps)                                            # the owner's fault
    assert w2 & (1 << A.W2_FIFO_STARVATION)
    w2, running = _run(steps + [F.encode_mark()])
    assert w2 == 0 and not running


def test_frame_runs_to_the_end_without_an_alarm(make_ctl):
    ctl = make_ctl(homed=True)
    assert ctl.sim.starvation_alarm                                 # the card's behaviour is the default
    ctl.frame(rect_doc(w=30, h=20))
    assert ctl.wait_job(30)
    assert wait_until(lambda: not ctl.sim.state.fifo_running, 5) is not None
    assert ctl.fsm.state != SafetyState.FAULT, ctl.fsm.fault
    assert ctl.sim.state.alarm_w2 == 0 and ctl.sim.state.last_op == F.OP_MARK


def test_dry_run_and_cut_run_to_the_end_without_an_alarm(make_ctl):
    ctl = make_ctl(homed=True)
    doc = rect_doc(w=30, h=20)
    for run in (ctl.dry_run, ctl.start):
        if not ctl.fsm.armed:
            assert ctl.arm()
        assert wait_until(lambda: not ctl.sim.state.fifo_running, 5) is not None
        run(doc)
        assert ctl.wait_job(60)
        assert ctl.fsm.state != SafetyState.FAULT, (run.__name__, ctl.fsm.fault)
        assert ctl.sim.state.alarm_w2 == 0 and ctl.sim.state.last_op == F.OP_MARK, run.__name__
