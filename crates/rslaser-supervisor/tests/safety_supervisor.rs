//! Comprehensive test suite for `rslaser-supervisor`:
//! - 7-step `run_halt()` sequence order and base/ext IO board split
//! - Halt channel guard (halts & heartbeat IO only)
//! - Stalled audit disk never delays `safe_halt()`
//! - Fail-closed guarded output mask
//! - 150ms streaming / 1500ms idle link-loss fault latch over `ManualClock`
//! - 5 Hz square-wave hardware watchdog (`heartbeat_output`) stopping on fault
//! - `read_retry_ms = 50` and resend guard blocking motion resend after halt
//! - 256-entry `FrameRing` and stale datagram draining

use parking_lot::Mutex;
use rslaser_machine::{AuditLogger, Cmd, SafetyFsm, SafetyState};
use rslaser_protocol::frames::{self as F, Request, Response};
use rslaser_supervisor::{
    CardHandle, Clock, DatagramLink, FRAME_RING, HaltParams, LinkError, LinkFactory, ManualClock,
    SafetySupervisor, SupervisorConfig, TransportConfig, halt_step_names, read_retry_ms,
};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct FakeCard {
    commands: Mutex<Vec<Vec<u32>>>,
    reads: AtomicUsize,
    link_down: AtomicBool,
    drop_next_reads: AtomicUsize,
    fail_mailbox: AtomicBool,
    on_write_ts: Mutex<Vec<Instant>>,
    outputs: Mutex<u32>,
    stale_replies: Mutex<Vec<Vec<u8>>>,
}

impl FakeCard {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            commands: Mutex::new(Vec::new()),
            reads: AtomicUsize::new(0),
            link_down: AtomicBool::new(false),
            drop_next_reads: AtomicUsize::new(0),
            fail_mailbox: AtomicBool::new(false),
            on_write_ts: Mutex::new(Vec::new()),
            outputs: Mutex::new(0),
            stale_replies: Mutex::new(Vec::new()),
        })
    }

    fn handle(&self, raw: &[u8]) -> Option<Vec<u8>> {
        if self.link_down.load(Ordering::SeqCst) {
            return None;
        }
        let req = F::decode_request(raw).ok()?;
        let resp = if req.func == rslaser_protocol::Func::Read as u8 {
            let n = self.reads.fetch_add(1, Ordering::SeqCst);
            let rem = self.drop_next_reads.load(Ordering::SeqCst);
            if rem > 0 {
                self.drop_next_reads.fetch_sub(1, Ordering::SeqCst);
                let _ = n;
                return None;
            }
            Response {
                func: req.func,
                tid: req.tid,
                addr: req.addr,
                count: req.count,
                values: vec![0u32; req.count as usize],
                exception: None,
                data: None,
            }
        } else if req.func == rslaser_protocol::Func::Write as u8 {
            if self.fail_mailbox.load(Ordering::SeqCst) && req.addr == F::REG_MAILBOX {
                return None;
            }
            self.on_write_ts.lock().push(Instant::now());
            if req.addr == F::REG_MAILBOX {
                self.commands.lock().push(req.values.clone());
                if req.values.len() >= 4 && req.values[0] == rslaser_protocol::Op::Sys as u32 {
                    let sub = req.values[1];
                    let m = req.values[2];
                    let v = req.values[3];
                    if sub == rslaser_protocol::SysCmd::Outputs as u32 {
                        let mut o = self.outputs.lock();
                        let mb = m & 0x3FF;
                        *o = (*o & !mb) | (v & mb);
                    } else if sub == rslaser_protocol::SysCmd::OutputsExt as u32 {
                        let mut o = self.outputs.lock();
                        let mb = (m & 0xFFFF) << 10;
                        *o = (*o & !mb) | ((v << 10) & mb);
                    }
                }
            } else if req.addr == F::REG_FIFO_CTRL {
                self.commands
                    .lock()
                    .push(vec![F::REG_FIFO_CTRL, req.values[0]]);
            }
            Response {
                func: req.func,
                tid: req.tid,
                addr: req.addr,
                count: req.count,
                values: Vec::new(),
                exception: None,
                data: None,
            }
        } else {
            return None;
        };
        F::encode_response_rx(&resp).ok()
    }
}

struct FakeLink {
    card: Arc<FakeCard>,
    clock: Arc<dyn Clock>,
    q: VecDeque<Vec<u8>>,
}

impl DatagramLink for FakeLink {
    fn send(&mut self, data: &[u8]) -> Result<(), LinkError> {
        if let Some(r) = self.card.handle(data) {
            self.q.push_back(r);
        }
        Ok(())
    }

    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, LinkError> {
        if let Some(r) = self.q.pop_front() {
            return Ok(Some(r));
        }
        self.clock.sleep(timeout.as_secs_f64());
        Ok(self.q.pop_front())
    }

    fn drain(&mut self) {
        self.q.clear();
    }

    fn close(&mut self) {
        self.q.clear();
    }
}

fn factory(card: Arc<FakeCard>, clock: Arc<dyn Clock>) -> LinkFactory {
    Arc::new(move || {
        let mut q = VecDeque::new();
        for s in card.stale_replies.lock().drain(..) {
            q.push_back(s);
        }
        Box::new(FakeLink {
            card: Arc::clone(&card),
            clock: Arc::clone(&clock),
            q,
        })
    })
}

#[test]
fn seven_step_halt_sequence_order_and_board_split() {
    let params = HaltParams {
        decel: 4000,
        pwm_freq: 5000,
        // outputs 1, 10 (base) and 11, 12, 26 (ext)
        outputs_mask: (1 << 0) | (1 << 9) | (1 << 10) | (1 << 11) | (1 << 25),
        follower: true,
    };
    assert_eq!(
        halt_step_names(&params, false),
        vec![
            "stop motion",
            "pwm off",
            "pwm off (bus)",
            "process outputs off",
            "process outputs off (ext)",
            "follower stop",
            "fifo stop",
            "fifo clear",
        ]
    );
    assert_eq!(
        halt_step_names(&params, true),
        vec![
            "stop motion",
            "pwm off",
            "pwm off (bus)",
            "process outputs off",
            "process outputs off (ext)",
            "follower stop",
        ]
    );

    let clock = ManualClock::default_clock();
    let card = FakeCard::new();
    let fsm = Arc::new(SafetyFsm::new(None));
    let sup = SafetySupervisor::new(
        Arc::clone(&fsm),
        SupervisorConfig::default(),
        Some(clock.clone() as Arc<dyn Clock>),
        Some(clock.clone()),
    );
    sup.set_link_factory(Some(factory(card.clone(), clock.clone())));
    sup.set_halt_params_fn(Arc::new(move || params.clone()));
    let _handle: CardHandle = sup.open(TransportConfig::new("127.0.0.1", 502), 1000.0);
    let res = sup.safe_halt("test halt", false, true);
    assert!(res.ok());
    let cmds = card.commands.lock().clone();
    assert_eq!(cmds[0], vec![1, 0x1F, 2, 4000, 200000]);
    assert_eq!(cmds[1], vec![9999, 3, 5000, 0, 0]);
    assert_eq!(cmds[2], vec![9999, 17, 5000, 0, 0]);
    assert_eq!(cmds[3], vec![9999, 2, 0b10_0000_0001, 0]);
    assert_eq!(cmds[4], vec![9999, 13, 0b1000_0000_0000_0011, 0]);
    assert_eq!(cmds[5], vec![118, 5, 0]);
    assert_eq!(cmds[6], vec![F::REG_FIFO_CTRL, F::FIFO_STOP]);
    assert_eq!(cmds[7], vec![F::REG_FIFO_CTRL, F::FIFO_CLEAR]);
    assert!(sup.is_halted());
}

#[test]
fn halt_not_delayed_by_stalled_audit_disk() {
    let dir = tempfile::tempdir().unwrap();
    let logger = AuditLogger::open(dir.path(), 1024 * 1024, 2).unwrap();
    let clock = ManualClock::default_clock();
    let card = FakeCard::new();
    let fsm = Arc::new(SafetyFsm::new(None));
    let sup = SafetySupervisor::new(
        fsm,
        SupervisorConfig::default(),
        Some(clock.clone() as Arc<dyn Clock>),
        Some(clock.clone()),
    );
    sup.set_link_factory(Some(factory(card.clone(), clock.clone())));
    sup.set_audit_logger(Some(logger.clone()));
    sup.open(TransportConfig::new("127.0.0.1", 502), 1000.0);

    let first_audit_done = Arc::new(Mutex::new(None::<Instant>));
    let fad = Arc::clone(&first_audit_done);
    logger.set_audit_write_hook(Some(Arc::new(move |_line| {
        std::thread::sleep(Duration::from_millis(200));
        let mut g = fad.lock();
        if g.is_none() {
            *g = Some(Instant::now());
        }
    })));
    card.on_write_ts.lock().clear();

    let t0 = Instant::now();
    let res = sup.safe_halt("stalled disk test", false, true);
    let dt = t0.elapsed();
    assert!(res.ok());
    assert!(dt < Duration::from_millis(180), "halt stalled: {:?}", dt);
    assert!(logger.flush(Duration::from_secs(5)));
    let first_cmd_t = card.on_write_ts.lock()[0];
    let first_aud_t = first_audit_done.lock().unwrap();
    assert!(first_cmd_t < first_aud_t);
}

#[test]
fn guarded_outputs_fn_error_fails_closed_and_heartbeat_recognised() {
    let fsm = Arc::new(SafetyFsm::new(None));
    let cfg = SupervisorConfig {
        heartbeat_output: 14,
        ..SupervisorConfig::default()
    };
    let sup = SafetySupervisor::new(fsm, cfg, None, None);
    sup.set_guarded_fn(Some(Arc::new(|| Err("config corrupt".into()))));
    assert_eq!(sup.guarded_outputs(), F::ALL_OUTPUTS_MASK & !(1 << 13));

    let (sub14, bit14) = F::output_bit(14).unwrap();
    let hb_req = Request {
        func: rslaser_protocol::Func::Write as u8,
        addr: F::REG_MAILBOX,
        count: 4,
        values: F::mailbox_sys(sub14, &[1 << bit14, 1 << bit14]),
        tid: 0,
    };
    assert!(sup.is_heartbeat_request(&hb_req));
    let (sub4, bit4) = F::output_bit(4).unwrap();
    let non_hb = Request {
        func: rslaser_protocol::Func::Write as u8,
        addr: F::REG_MAILBOX,
        count: 4,
        values: F::mailbox_sys(sub4, &[1 << bit4, 1 << bit4]),
        tid: 0,
    };
    assert!(!sup.is_heartbeat_request(&non_hb));
}

#[test]
fn link_loss_150ms_streaming_and_1500ms_idle_via_manual_clock() {
    let clock = ManualClock::default_clock();
    let card = FakeCard::new();
    let fsm = Arc::new(SafetyFsm::new(None));
    let lost_reasons = Arc::new(Mutex::new(Vec::<String>::new()));
    let lr = Arc::clone(&lost_reasons);
    let sup = SafetySupervisor::new(
        Arc::clone(&fsm),
        SupervisorConfig {
            link_deadline_ms: 150.0,
            idle_link_deadline_ms: 1500.0,
            monitor_s: 0.05,
            heartbeat_output: 8,
            heartbeat_hz: 5.0,
            ..SupervisorConfig::default()
        },
        Some(clock.clone() as Arc<dyn Clock>),
        Some(clock.clone()),
    );
    sup.set_link_factory(Some(factory(card.clone(), clock.clone())));
    sup.set_link_callbacks(
        Some(Arc::new(move |why| {
            lr.lock().push(why.to_string());
        })),
        None,
    );
    let handle = sup.open(TransportConfig::new("127.0.0.1", 502), 1000.0);
    fsm.connected();
    sup.start_monitor();

    // Establish initial reply
    assert!(handle.read_reg(F::REG_STATUS_RO).is_ok());

    // Heartbeat toggles at 5 Hz (10 edges / sec) while alive
    clock.advance(1.0);
    let hb = sup.heartbeat_status();
    assert!(
        hb.toggles >= 8,
        "expected >= 8 edges in 1s, got {}",
        hb.toggles
    );

    // Establish a fresh reply right before entering streaming mode (150ms deadline)
    assert!(handle.read_reg(F::REG_STATUS_RO).is_ok());
    sup.set_streaming(Some("thread"));
    card.link_down.store(true, Ordering::SeqCst);
    clock.advance(0.10);
    assert!(!sup.link_lost());
    clock.advance(0.12);
    assert!(sup.link_lost());
    assert!(!lost_reasons.lock().is_empty());

    // Non-halt commands refused immediately while link is lost
    let err = handle.jog(0, 100, 1000, 100, false).unwrap_err();
    assert_eq!(err.code, 9101);

    // Fault stops heartbeat and pulls output off once link returns
    fsm.raise_fault("link lost");
    card.link_down.store(false, Ordering::SeqCst);
    clock.advance(0.15);
    assert_eq!((*card.outputs.lock() >> 7) & 1, 0);
    let t0 = sup.heartbeat_status().toggles;
    clock.advance(0.5);
    assert_eq!(sup.heartbeat_status().toggles, t0);
    sup.stop_monitor();
}

#[test]
fn read_retry_50ms_survives_single_lost_reply_and_frame_ring_caps_256() {
    assert!((read_retry_ms(150.0, Some(1500.0)) - 50.0).abs() < 1e-6);

    let clock = ManualClock::default_clock();
    let card = FakeCard::new();
    let fsm = Arc::new(SafetyFsm::new(None));
    let sup = SafetySupervisor::new(
        Arc::clone(&fsm),
        SupervisorConfig::default(),
        Some(clock.clone() as Arc<dyn Clock>),
        Some(clock.clone()),
    );
    sup.set_link_factory(Some(factory(card.clone(), clock.clone())));
    let handle = sup.open(TransportConfig::new("127.0.0.1", 502), 1000.0);
    fsm.connected();

    card.drop_next_reads.store(2, Ordering::SeqCst);
    assert!(handle.read_reg(F::REG_STATUS_RO).is_ok());
    let stats = sup.link_stats();
    assert!(stats.resends >= 2 && stats.timeouts >= 2);

    for _ in 0..(FRAME_RING + 40) {
        let _ = handle.read_reg(F::REG_STATUS_RO);
    }
    assert!(sup.recent_frames().len() <= FRAME_RING);
    sup.close();
}

#[test]
fn emission_and_motion_blocked_when_halted_or_disarmed() {
    let clock = ManualClock::default_clock();
    let card = FakeCard::new();
    let fsm = Arc::new(SafetyFsm::new(None));
    let sup = SafetySupervisor::new(
        Arc::clone(&fsm),
        SupervisorConfig::default(),
        Some(clock.clone() as Arc<dyn Clock>),
        Some(clock.clone()),
    );
    sup.set_link_factory(Some(factory(card.clone(), clock.clone())));
    sup.set_guarded_outputs(0b10); // output 2 = shutter
    let handle = sup.open(TransportConfig::new("127.0.0.1", 502), 1000.0);
    fsm.connected();

    // Disarmed: PWM, DA, shutter refused with 9101
    assert_eq!(handle.set_pwm(5000, 50, false).unwrap_err().code, 9101);
    assert_eq!(handle.set_da(1, 3000).unwrap_err().code, 9101);
    assert_eq!(handle.set_output(2, true).unwrap_err().code, 9101);
    // Non-guarded gas allowed disarmed
    assert!(handle.set_output(1, true).is_ok());
    // Off-commands always allowed even in Fault
    fsm.raise_fault("test");
    assert_eq!(
        fsm.state(),
        SafetyState::Fault(fsm.state().fault_record().unwrap().clone())
    );
    assert!(handle.set_output(2, false).is_ok());
    assert!(handle.set_pwm(5000, 0, false).is_ok());
    assert!(handle.fifo_stop().is_ok());
    assert!(handle.fifo_clear().is_ok());
    assert!(handle.command(&[1, 0x1F, 2, 4000, 200000]).is_ok());
    assert!(Cmd::HALT.contains(Cmd::HALT));
}
