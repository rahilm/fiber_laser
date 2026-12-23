//! `UiController`: binds `MachineApi` to the sealed `SafetySupervisor`, `InterlockMonitor`,
//! `JobLifecycle`, `CommandExecutor`, `StartGate`, `JobStreamer`/`ProcessStreamer`, and optional
//! in-process `CardSimulator`.
//! Mirrors `rebuild/rslaser/controller/ui_adapter.py` + `controller/parts/*`.

use crate::alarms::Alarm;
use crate::commands::CommandExecutor;
use crate::coords::CoordSystems;
use crate::interlocks::{InterlockConfig, InterlockMonitor};
use crate::simulator::{CardSimulator, CardSimulatorConfig};
use crate::stream::{BufferStats, DEFAULT_MAX_BUFFER_MS, WireJob};
use arc_swap::ArcSwap;
use parking_lot::Mutex;
use rslaser_machine::{
    AlarmEntry, AuditLogger, EventBus, HaltTarget, JobLifecycle, JobPhase, JobSpec, MachineApi,
    MachineState, OsFileLock, PluginPolicy, PreflightAction, PreflightReport, SafetyFsm,
    SafetyStatus, TravelLimits,
};
use rslaser_model::{Document, LayerParams};
use rslaser_supervisor::{
    CardHandle, CardScaling, Clock, HeartbeatStatus, ManualClock, SafetySupervisor,
    SupervisorConfig, SystemClock, TransportConfig,
};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

pub const SIM_LINK_DEADLINE_MS: f64 = 1000.0;

pub const DEFAULT_OUTPUT_MAP: &[(&str, u8)] = &[
    ("gas", 1),
    ("shutter", 2),
    ("red_light", 3),
    ("dedust", 4),
    ("lube", 5),
];

/// Bounded safety configuration changes accepted by `UiController::configure_safety`.
#[derive(Debug, Clone, Default)]
pub struct SafetyConfigUpdate {
    pub max_buffer_ms: Option<f64>,
    pub heartbeat_output: Option<u8>,
    pub heartbeat_hz: Option<f64>,
    pub jog_deadman_s: Option<Option<f64>>,
    pub require_homed: Option<bool>,
    pub interlocks: Option<InterlockConfig>,
    pub link_deadline_ms: Option<f64>,
    pub idle_link_deadline_ms: Option<f64>,
    pub source: String,
}

#[derive(Debug, Clone)]
pub struct BreakpointInfo {
    pub index: usize,
    pub x: f64,
    pub y: f64,
    pub job: WireJob,
    pub job_start_mm: (f64, f64),
    pub emits: bool,
    pub home_first: bool,
}

#[derive(Debug, Clone)]
pub struct UiControllerOptions {
    pub host: String,
    pub port: u16,
    pub poll_s: f64,
    pub laser_enabled: bool,
    pub pause_mode: String,
    pub stream_process: bool,
    pub max_buffer_ms: f64,
    pub link_deadline_ms: f64,
    pub idle_link_deadline_ms: f64,
    pub halt_timeout_ms: u32,
    pub heartbeat_output: u8,
    pub heartbeat_hz: f64,
    pub interlocks: InterlockConfig,
    pub jog_deadman_s: Option<f64>,
    pub require_homed: bool,
    pub ppm: f64,
    pub pt_laser_freq: u16,
    pub decel: i32,
    pub zf_type: u32,
    pub travel: Option<TravelLimits>,
    pub output_map: BTreeMap<String, u8>,
    pub laser_do_ports: Vec<u8>,
}

impl Default for UiControllerOptions {
    fn default() -> Self {
        let mut output_map = BTreeMap::new();
        for &(k, v) in DEFAULT_OUTPUT_MAP {
            output_map.insert(k.to_string(), v);
        }
        Self {
            host: "10.1.1.168".to_string(),
            port: 502,
            poll_s: 0.05,
            laser_enabled: true,
            pause_mode: "breakpoint".to_string(),
            stream_process: false,
            max_buffer_ms: DEFAULT_MAX_BUFFER_MS,
            link_deadline_ms: 150.0,
            idle_link_deadline_ms: 1500.0,
            halt_timeout_ms: 40,
            heartbeat_output: 0,
            heartbeat_hz: 5.0,
            interlocks: InterlockConfig::default(),
            jog_deadman_s: Some(0.5),
            require_homed: true,
            ppm: 1000.0,
            pt_laser_freq: 5000,
            decel: 4000,
            zf_type: 0,
            travel: Some(TravelLimits::new(
                (0.0, 1000.0),
                (0.0, 1000.0),
                "machine parameters",
            )),
            output_map,
            laser_do_ports: Vec::new(),
        }
    }
}

struct CtrlInner {
    cfg: TransportConfig,
    sim: Option<Arc<CardSimulator>>,
    card_lock: Option<OsFileLock>,
    state: MachineState,
    active_alarms: Vec<Alarm>,
    alarm_entries: Vec<AlarmEntry>,
    last_preflight: Option<PreflightReport>,
    scaling: Option<CardScaling>,
    version: u32,
    config_word: u32,
    output_map: BTreeMap<String, u8>,
    laser_do_ports: Vec<u8>,
    travel: Option<TravelLimits>,
    layers: BTreeMap<i32, LayerParams>,
    #[allow(dead_code)]
    coords: CoordSystems,
    plugin_policy: Option<PluginPolicy>,
    arm_holds: BTreeMap<String, String>,
    breakpoint: Option<BreakpointInfo>,
    kept_breakpoint: Option<BreakpointInfo>,
    stream_stats: BufferStats,
    job_emits: bool,
    homing: bool,
    jogging: Option<String>,
    jog_alive_s: f64,
    jog_active: bool,
    zf_words: Option<Vec<u32>>,
    poll_failing: bool,
    poll_failures: u32,
    max_buffer_ms: f64,
    card_link_deadline_ms: f64,
    idle_link_deadline_ms: f64,
    jog_deadman_s: Option<f64>,
    require_homed: bool,
    heartbeat_output: u8,
    heartbeat_hz: f64,
    zf_type: u32,
    pt_laser_freq: u16,
    decel: i32,
    poll_thread: Option<JoinHandle<()>>,
    worker_thread: Option<JoinHandle<()>>,
    connect_error: String,
    card_busy: bool,
    audit: Option<Arc<AuditLogger>>,
}

/// Real-card and simulator controller implementing [`MachineApi`] and [`HaltTarget`].
pub struct UiController {
    events: EventBus,
    fsm: Arc<SafetyFsm>,
    sup: SafetySupervisor,
    lifecycle: JobLifecycle,
    interlocks: InterlockMonitor,
    commands: CommandExecutor,
    clock: Arc<dyn Clock>,
    #[allow(dead_code)]
    manual_clock: Option<Arc<ManualClock>>,
    laser_enabled: bool,
    #[allow(dead_code)]
    poll_s: f64,
    #[allow(dead_code)]
    stream_process: bool,
    gen_ctr: AtomicU64,
    keep_armed_next: AtomicBool,
    poll_stop: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    hold: Arc<AtomicBool>,
    snapshot: ArcSwap<MachineState>,
    inner: Mutex<CtrlInner>,
    guard_owner: String,
}

impl UiController {
    pub fn new(
        opts: UiControllerOptions,
        clock: Option<Arc<dyn Clock>>,
        manual_clock: Option<Arc<ManualClock>>,
    ) -> Arc<Self> {
        let clock: Arc<dyn Clock> = clock.unwrap_or_else(|| Arc::new(SystemClock::new()));
        let fsm = Arc::new(SafetyFsm::new(None));
        if !opts.laser_enabled {
            let _ = fsm.try_set_dry_run(true);
        }
        let sup_cfg = SupervisorConfig {
            halt_timeout_ms: opts.halt_timeout_ms,
            halt_sends: 2,
            link_deadline_ms: opts.link_deadline_ms,
            idle_link_deadline_ms: opts.idle_link_deadline_ms,
            monitor_s: 0.05,
            halt_retry_s: 0.5,
            heartbeat_output: opts.heartbeat_output,
            heartbeat_hz: opts.heartbeat_hz,
        };
        let sup = SafetySupervisor::new(
            Arc::clone(&fsm),
            sup_cfg,
            Some(Arc::clone(&clock)),
            manual_clock.clone(),
        );
        let init_state = MachineState::default();
        let owner = format!("ctl-{:p}", Arc::as_ptr(&fsm));
        let ctl = Arc::new(Self {
            events: EventBus::new(),
            fsm,
            sup,
            lifecycle: JobLifecycle::new(),
            interlocks: InterlockMonitor::new(opts.interlocks),
            commands: CommandExecutor::new("rslaser-commands", None, None, None),
            clock,
            manual_clock,
            laser_enabled: opts.laser_enabled,
            poll_s: opts.poll_s,
            stream_process: opts.stream_process,
            gen_ctr: AtomicU64::new(0),
            keep_armed_next: AtomicBool::new(false),
            poll_stop: Arc::new(AtomicBool::new(false)),
            cancel: Arc::new(AtomicBool::new(false)),
            hold: Arc::new(AtomicBool::new(false)),
            snapshot: ArcSwap::from_pointee(init_state.clone()),
            inner: Mutex::new(CtrlInner {
                cfg: TransportConfig::new(opts.host, opts.port),
                sim: None,
                card_lock: None,
                state: init_state,
                active_alarms: Vec::new(),
                alarm_entries: Vec::new(),
                last_preflight: None,
                scaling: None,
                version: 0,
                config_word: 0,
                output_map: opts.output_map,
                laser_do_ports: opts.laser_do_ports,
                travel: opts.travel,
                layers: BTreeMap::new(),
                coords: CoordSystems::default(),
                plugin_policy: None,
                arm_holds: BTreeMap::new(),
                breakpoint: None,
                kept_breakpoint: None,
                stream_stats: BufferStats::default(),
                job_emits: false,
                homing: false,
                jogging: None,
                jog_alive_s: 0.0,
                jog_active: false,
                zf_words: None,
                poll_failing: false,
                poll_failures: 0,
                max_buffer_ms: opts.max_buffer_ms,
                card_link_deadline_ms: opts.link_deadline_ms,
                idle_link_deadline_ms: opts.idle_link_deadline_ms,
                jog_deadman_s: opts.jog_deadman_s,
                require_homed: opts.require_homed,
                heartbeat_output: opts.heartbeat_output,
                heartbeat_hz: opts.heartbeat_hz,
                zf_type: opts.zf_type,
                pt_laser_freq: opts.pt_laser_freq,
                decel: opts.decel,
                poll_thread: None,
                worker_thread: None,
                connect_error: String::new(),
                card_busy: false,
                audit: None,
            }),
            guard_owner: owner,
        });
        ctl.sup.set_guarded_fn(Some({
            let weak = Arc::downgrade(&ctl);
            Arc::new(move || match weak.upgrade() {
                Some(c) => Ok(c.guarded_outputs_mask()),
                None => Ok(rslaser_machine::guarded_mask_fail_closed(0)),
            })
        }));
        self_install_halt_fn(&ctl);
        ctl
    }

    pub fn card(&self) -> CardHandle {
        self.sup.card()
    }

    pub fn set_audit_logger(&self, logger: Option<Arc<AuditLogger>>) {
        self.sup.set_audit_logger(logger.clone());
        self.inner.lock().audit = logger;
    }

    fn publish_snapshot(&self) {
        let mut st = self.inner.lock().state.clone();
        let ss = self.fsm.status();
        st.safety = ss.state.as_str().to_string();
        st.armed = ss.armed;
        st.fault = ss.fault.clone();
        st.link_ok = self.sup.link_ok();
        self.snapshot.store(Arc::new(st));
    }

    fn finish_connect(
        &self,
        cfg: TransportConfig,
        ppm: f64,
        sim: Option<Arc<CardSimulator>>,
    ) -> bool {
        self.gen_ctr.fetch_add(1, Ordering::SeqCst);
        self.sup.set_guarded_outputs(self.guarded_outputs_mask());
        let card = self.sup.open(cfg.clone(), ppm);
        match card.connect_handshake() {
            Ok((cfg_word, ver)) => {
                let sc_opt = card.read_scaling(0, 1).ok();
                {
                    let mut inner = self.inner.lock();
                    inner.cfg = cfg;
                    inner.sim = sim;
                    inner.config_word = cfg_word;
                    inner.version = ver;
                    inner.state.connected = true;
                    inner.state.mode = "idle".to_string();
                    inner.connect_error.clear();
                    inner.poll_failing = false;
                    inner.poll_failures = 0;
                    if let Some(sc) = sc_opt {
                        if let (Some(&(x0, x1)), Some(&(y0, y1))) =
                            (sc.soft_limits.get(&0), sc.soft_limits.get(&1))
                        {
                            inner.travel = Some(TravelLimits::new((x0, x1), (y0, y1), "card"));
                        }
                        inner.scaling = Some(sc);
                    }
                }
                self.fsm.connected();
                self.sup.clear_latch("connect");
                self.sup.start_monitor();
                let _ = self.poll_once();
                self.publish_snapshot();
                true
            }
            Err(e) => {
                self.inner.lock().connect_error = e.to_string();
                self.sup.close();
                false
            }
        }
    }

    pub fn connect_simulator(&self, mut cfg: CardSimulatorConfig) -> bool {
        self.disconnect();
        let ppm = cfg.ppm;
        cfg.port = 0;
        let sim = CardSimulator::new(cfg.clone());
        if let Err(e) = sim.start(true) {
            self.inner.lock().connect_error = e.to_string();
            return false;
        }
        let mut tcfg = TransportConfig::new(&cfg.host, sim.port());
        tcfg.transport = if cfg.transport == "tcp" {
            rslaser_supervisor::TransportKind::Tcp
        } else {
            rslaser_supervisor::TransportKind::Udp
        };
        tcfg.timeout_ms = 200;
        self.sup.set_link_factory(None);
        self.sup.set_link_deadline_ms(SIM_LINK_DEADLINE_MS);
        let ok = self.finish_connect(tcfg, ppm, Some(sim.clone()));
        if !ok {
            sim.stop();
        }
        ok
    }

    pub fn connect_simulator_memory(
        &self,
        cfg: CardSimulatorConfig,
        clock: Arc<ManualClock>,
    ) -> bool {
        self.disconnect();
        let ppm = cfg.ppm;
        let sim = CardSimulator::new(cfg);
        clock.attach_stepper(sim.clone());
        let sim_c = sim.clone();
        let clk_c: Arc<dyn Clock> = clock;
        self.sup.set_link_factory(Some(Arc::new(move || {
            Box::new(crate::memlink::MemoryLink::new(
                sim_c.clone(),
                clk_c.clone(),
            ))
        })));
        let tcfg = TransportConfig::new("127.0.0.1", 0);
        self.finish_connect(tcfg, ppm, Some(sim))
    }

    pub fn simulator(&self) -> Option<Arc<CardSimulator>> {
        self.inner.lock().sim.clone()
    }

    pub fn guarded_outputs_mask(&self) -> u32 {
        let inner = self.inner.lock();
        let hb = inner.heartbeat_output;
        if inner.output_map.is_empty() {
            return rslaser_machine::guarded_mask_fail_closed(hb);
        }
        let mut mask = 0u32;
        for (name, &port) in &inner.output_map {
            if port == 0 || port > rslaser_protocol::frames::N_OUTPUTS {
                return rslaser_machine::guarded_mask_fail_closed(hb);
            }
            if matches!(
                name.as_str(),
                "shutter" | "red_light" | "gas" | "laser" | "follow"
            ) {
                mask |= 1u32 << (port - 1);
            }
        }
        for &p in &inner.laser_do_ports {
            if (1..=rslaser_protocol::frames::N_OUTPUTS).contains(&p) {
                mask |= 1u32 << (p - 1);
            }
        }
        if hb > 0 && hb <= rslaser_protocol::frames::N_OUTPUTS {
            mask &= !(1u32 << (hb - 1));
        }
        mask
    }

    pub fn process_outputs_mask(&self) -> u32 {
        let inner = self.inner.lock();
        let hb = inner.heartbeat_output;
        let mut mask = 0u32;
        for &port in inner.output_map.values() {
            if (1..=rslaser_protocol::frames::N_OUTPUTS).contains(&port) {
                mask |= 1u32 << (port - 1);
            }
        }
        for &p in &inner.laser_do_ports {
            if (1..=rslaser_protocol::frames::N_OUTPUTS).contains(&p) {
                mask |= 1u32 << (p - 1);
            }
        }
        if hb > 0 && hb <= rslaser_protocol::frames::N_OUTPUTS {
            mask &= !(1u32 << (hb - 1));
        }
        mask
    }

    pub fn set_output_port(&self, name: &str, port: u8) {
        self.inner.lock().output_map.insert(name.to_string(), port);
        self.sup.set_guarded_outputs(self.guarded_outputs_mask());
    }

    pub fn set_laser_do_ports(&self, ports: Vec<u8>) {
        self.inner.lock().laser_do_ports = ports;
        self.sup.set_guarded_outputs(self.guarded_outputs_mask());
    }

    pub fn set_zf_type(&self, zf_type: u32) {
        self.inner.lock().zf_type = zf_type;
    }

    pub fn set_layers(&self, layers: BTreeMap<i32, LayerParams>) {
        self.inner.lock().layers = layers;
    }

    pub fn set_arm_hold(&self, key: &str, reason: Option<&str>) {
        let mut inner = self.inner.lock();
        if let Some(r) = reason {
            inner.arm_holds.insert(key.to_string(), r.to_string());
        } else {
            inner.arm_holds.remove(key);
        }
    }

    pub fn keep_armed_after_next_job(&self, on: bool) {
        self.keep_armed_next.store(on, Ordering::SeqCst);
    }

    pub fn configure_safety(&self, update: SafetyConfigUpdate) -> Result<(), String> {
        if update.source.starts_with("plugin:")
            && let Some(why) =
                self.plugin_policy_check(&update.source, "configure_safety", "safety config update")
        {
            return Err(why);
        }
        if let Some(ms) = update.max_buffer_ms
            && !(50.0..=5000.0).contains(&ms)
        {
            return Err(format!("max_buffer_ms {ms} out of range 50..=5000"));
        }
        if let Some(hz) = update.heartbeat_hz
            && !(0.0..=20.0).contains(&hz)
        {
            return Err(format!("heartbeat_hz {hz} out of range 0..=20"));
        }
        if let Some(out) = update.heartbeat_output
            && out > rslaser_protocol::frames::N_OUTPUTS
        {
            return Err(format!("heartbeat_output {out} out of range 0..=26"));
        }
        if let Some(ms) = update.link_deadline_ms
            && ms < 50.0
        {
            return Err(format!("link_deadline_ms {ms} must be >= 50"));
        }
        if let Some(ms) = update.idle_link_deadline_ms
            && ms < 100.0
        {
            return Err(format!("idle_link_deadline_ms {ms} must be >= 100"));
        }
        if let Some(Some(s)) = update.jog_deadman_s
            && !(0.05..=10.0).contains(&s)
        {
            return Err(format!("jog_deadman_s {s} out of range 0.05..=10"));
        }
        {
            let mut inner = self.inner.lock();
            if let Some(ms) = update.max_buffer_ms {
                inner.max_buffer_ms = ms;
            }
            if let Some(out) = update.heartbeat_output {
                inner.heartbeat_output = out;
            }
            if let Some(hz) = update.heartbeat_hz {
                inner.heartbeat_hz = hz;
            }
            if let Some(dm) = update.jog_deadman_s {
                inner.jog_deadman_s = dm;
            }
            if let Some(rh) = update.require_homed {
                inner.require_homed = rh;
            }
            if let Some(ms) = update.link_deadline_ms {
                inner.card_link_deadline_ms = ms;
            }
            if let Some(ms) = update.idle_link_deadline_ms {
                inner.idle_link_deadline_ms = ms;
            }
        }
        if let Some(out) = update.heartbeat_output {
            self.sup.set_heartbeat_output(out);
        }
        if let Some(hz) = update.heartbeat_hz {
            self.sup.set_heartbeat_hz(hz);
        }
        if let Some(ms) = update.link_deadline_ms {
            self.sup.set_link_deadline_ms(ms);
        }
        if let Some(ms) = update.idle_link_deadline_ms {
            self.sup.set_idle_link_deadline_ms(ms);
        }
        if let Some(il) = update.interlocks {
            self.interlocks.configure(il);
        }
        Ok(())
    }

    pub fn heartbeat_status(&self) -> HeartbeatStatus {
        self.sup.heartbeat_status()
    }

    pub fn travel_limits(&self) -> Option<TravelLimits> {
        self.inner.lock().travel.clone()
    }

    pub fn breakpoint(&self) -> Option<BreakpointInfo> {
        self.inner.lock().breakpoint.clone()
    }

    pub fn kept_breakpoint(&self) -> Option<BreakpointInfo> {
        self.inner.lock().kept_breakpoint.clone()
    }

    pub fn stream_stats(&self) -> BufferStats {
        self.inner.lock().stream_stats.clone()
    }

    pub fn link_deadline_ms(&self) -> f64 {
        self.sup.link_deadline_ms()
    }

    pub fn connect_error(&self) -> String {
        self.inner.lock().connect_error.clone()
    }

    pub fn card_busy(&self) -> bool {
        self.inner.lock().card_busy
    }

    pub fn raise_fault(&self, reason: &str) {
        self.gen_ctr.fetch_add(1, Ordering::SeqCst);
        self.cancel.store(true, Ordering::SeqCst);
        self.fsm.raise_fault(reason);
        let _ = self.sup.safe_halt(reason, false, true);
        self.publish_snapshot();
    }

    pub fn poll_once(&self) -> bool {
        let card = self.card();
        if !card.is_connected() {
            return false;
        }
        let st = match card.read_status() {
            Ok(s) => s,
            Err(_) => {
                let mut inner = self.inner.lock();
                inner.poll_failing = true;
                inner.poll_failures += 1;
                return false;
            }
        };
        let zf_type = self.inner.lock().zf_type;
        let zf_words = if zf_type != 0 {
            card.read_regs(rslaser_protocol::frames::REG_ONBZF, 18).ok()
        } else {
            None
        };
        let alarms = crate::alarms::from_status(&st);
        let now_s = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let (job_active, emitting, armed) = (
            self.job_active(),
            self.inner.lock().job_emits,
            self.fsm.armed(),
        );
        let trips = self.interlocks.evaluate(
            &st,
            zf_words.as_deref(),
            zf_type != 0,
            job_active,
            emitting,
            armed,
            false,
        );
        let jog_deadman_trip = {
            let mut inner = self.inner.lock();
            inner.poll_failing = false;
            inner.poll_failures = 0;
            inner.zf_words = zf_words;
            inner.state.x = st.position_mm(0);
            inner.state.y = st.position_mm(1);
            inner.state.z = st.position_mm(2);
            inner.state.w = st.position_mm(3);
            inner.state.homed = st.axes[0].homed() && st.axes[1].homed();
            inner.alarm_entries = alarms.iter().map(|a| a.to_entry(now_s)).collect();
            inner.state.alarms = inner.alarm_entries.clone();
            inner.active_alarms = alarms.clone();
            if let Some(dm) = inner.jog_deadman_s
                && inner.jog_active
                && self.clock.monotonic() - inner.jog_alive_s > dm
            {
                inner.jog_active = false;
                inner.jogging = None;
                true
            } else {
                false
            }
        };
        if jog_deadman_trip {
            let _ = self.card().stop_axes(0x1F);
        }
        if let Some(t) = trips.first() {
            self.raise_fault(&format!("interlock: {}", t.message));
        } else if alarms
            .iter()
            .any(|a| crate::alarms::DISARM_KINDS.contains(&a.kind.as_str()))
            && self.fsm.armed()
        {
            self.disarm("card alarm");
        }
        self.publish_snapshot();
        true
    }

    pub fn wait_job(&self, timeout: Duration) -> bool {
        let end = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < end {
            if !self.job_active() && self.inner.lock().worker_thread.is_none() {
                return true;
            }
            if let Some(h) = self.inner.lock().worker_thread.take() {
                let _ = h.join();
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    pub fn start_wire_job(
        &self,
        mut job: WireJob,
        mode: &str,
        start_mm: (f64, f64),
        emits: bool,
        generation: Option<u64>,
    ) -> bool {
        job.ensure_end_marker();
        let action = match mode {
            "dry_run" => PreflightAction::DryRun,
            "frame" => PreflightAction::Frame,
            "resume" => PreflightAction::Resume,
            _ => PreflightAction::Start,
        };
        let (zf_words, zf_present, has_bp, jog_act, homing) = {
            let inner = self.inner.lock();
            (
                inner.zf_words.clone(),
                inner.zf_type != 0,
                inner.breakpoint.is_some(),
                inner.jog_active,
                inner.homing,
            )
        };
        let card = self.card();
        let fault_reason = self.fsm.fault_reason();
        let req = crate::gate::StartGateRequest {
            action,
            expected_generation: generation,
            current_generation: self.start_generation(),
            connected: self.inner.lock().state.connected,
            faulted: self.fsm.faulted(),
            fault_reason: &fault_reason,
            job_busy: self.job_active(),
            jog_active: jog_act,
            homing,
            has_breakpoint: has_bp,
            resume: mode == "resume",
            job_like: true,
            emits,
            armed: self.fsm.armed(),
            laser_enabled: self.laser_enabled,
            job_start_mm: Some(start_mm),
            start_position_tol_mm: rslaser_machine::START_POSITION_TOL_MM,
            follower_present: zf_present,
            zf_words: zf_words.as_deref(),
            card: &card,
            interlocks: &self.interlocks,
        };
        let token = match crate::gate::StartGate::verify(req) {
            Ok((tok, _)) => tok,
            Err(refusal) => {
                self.inner.lock().last_preflight = Some(refusal.report);
                self.keep_armed_next.store(false, Ordering::SeqCst);
                return false;
            }
        };
        self.cancel.store(false, Ordering::SeqCst);
        self.hold.store(false, Ordering::SeqCst);
        self.sup.clear_latch("start_job");
        if self.fsm.job_started(emits).is_err() {
            return false;
        }
        self.lifecycle.begin_start(mode, mode);
        self.lifecycle.end_start(true);
        self.inner.lock().job_emits = emits;
        self.publish_snapshot();

        let mut streamer = crate::stream::JobStreamer::new(card, Some(Arc::clone(&self.clock)));
        streamer.max_buffer_ms = Some(self.inner.lock().max_buffer_ms);
        streamer.prefill_ms = Some(self.inner.lock().max_buffer_ms);
        streamer.pwm_freq = self.inner.lock().pt_laser_freq;
        let res = streamer.start(token, &job, None, &self.cancel, &self.hold, 0.01, None);
        self.inner.lock().stream_stats = streamer.buf.clone();
        self.inner.lock().job_emits = false;
        let keep = self.keep_armed_next.swap(false, Ordering::SeqCst);
        self.fsm.job_ended("finished", !keep);
        self.lifecycle
            .end_job("finished", &[JobPhase::Running, JobPhase::Starting]);
        if let Err(e) = res {
            self.raise_fault(&e.to_string());
            return false;
        }
        self.publish_snapshot();
        true
    }

    pub fn laser_source_guard(&self, on: bool) -> Result<(), rslaser_devices::LaserError> {
        if !on {
            return Ok(());
        }
        if !self.laser_enabled {
            return Err(rslaser_devices::LaserError("laser is disabled".into()));
        }
        if self.fsm.state().is_faulted() {
            return Err(rslaser_devices::LaserError("machine is faulted".into()));
        }
        if !self.fsm.armed() {
            return Err(rslaser_devices::LaserError("machine is not armed".into()));
        }
        Ok(())
    }

    pub fn restore_kept_breakpoint(&self) -> bool {
        let mut inner = self.inner.lock();
        if let Some(bp) = inner.kept_breakpoint.take() {
            inner.breakpoint = Some(bp);
            true
        } else {
            false
        }
    }

    pub fn discard_kept_breakpoint(&self) {
        self.inner.lock().kept_breakpoint = None;
    }

    pub fn halt_supervisor(&self, reason: &str, pause: bool) -> rslaser_supervisor::HaltResult {
        self.gen_ctr.fetch_add(1, Ordering::SeqCst);
        self.sup.safe_halt(reason, pause, true)
    }

    pub fn link_age_s(&self) -> f64 {
        self.sup.link_age_s(None)
    }
}

impl HaltTarget for UiController {
    fn safe_halt(&self, reason: &str) {
        MachineApi::safe_halt(self, reason);
    }

    fn raise_fault(&self, reason: &str) {
        UiController::raise_fault(self, reason);
    }

    fn wait_commands(&self, timeout: Duration) {
        let _ = self.commands.wait_idle(timeout);
    }
}

impl MachineApi for UiController {
    fn events(&self) -> &EventBus {
        &self.events
    }
    fn active_alarms(&self) -> Vec<AlarmEntry> {
        self.inner.lock().alarm_entries.clone()
    }
    fn laser_enabled(&self) -> bool {
        self.laser_enabled
    }
    fn require_homed(&self) -> bool {
        self.inner.lock().require_homed
    }
    fn last_preflight(&self) -> Option<PreflightReport> {
        self.inner.lock().last_preflight.clone()
    }
    fn connect(&self, host: Option<&str>, port: Option<u16>) -> bool {
        self.disconnect();
        let (h, p, ppm) = {
            let inner = self.inner.lock();
            (
                host.map(str::to_string)
                    .unwrap_or_else(|| inner.cfg.host.clone()),
                port.unwrap_or(inner.cfg.port),
                inner
                    .scaling
                    .as_ref()
                    .map(|s| s.position_ppm())
                    .unwrap_or(1000.0),
            )
        };
        let cfg = TransportConfig::new(&h, p);
        match crate::cardlock::acquire(&h, p, "udp") {
            Ok(lock) => {
                self.inner.lock().card_lock = lock;
                self.inner.lock().card_busy = false;
            }
            Err(_) => {
                self.inner.lock().card_busy = true;
                self.inner.lock().connect_error = format!("card {h}:{p} busy");
                return false;
            }
        }
        self.sup.set_link_factory(None);
        self.finish_connect(cfg, ppm, None)
    }
    fn disconnect(&self) {
        self.gen_ctr.fetch_add(1, Ordering::SeqCst);
        self.poll_stop.store(true, Ordering::SeqCst);
        self.cancel.store(true, Ordering::SeqCst);
        let (pt, wt, sim) = {
            let mut inner = self.inner.lock();
            (
                inner.poll_thread.take(),
                inner.worker_thread.take(),
                inner.sim.take(),
            )
        };
        if let Some(h) = pt {
            let _ = h.join();
        }
        if let Some(h) = wt {
            let _ = h.join();
        }
        rslaser_devices::unregister_emission_guard(&self.guard_owner);
        self.sup.close();
        if let Some(s) = sim {
            s.stop();
        }
        self.inner.lock().card_lock = None;
        self.inner.lock().state.connected = false;
        self.inner.lock().state.mode = "offline".to_string();
        self.lifecycle.reset("disconnect");
        self.fsm.offline("disconnect");
        self.publish_snapshot();
    }
    fn state(&self) -> MachineState {
        self.snapshot.load_full().as_ref().clone()
    }
    fn snapshot(&self) -> Arc<MachineState> {
        self.snapshot.load_full()
    }
    fn is_simulator(&self) -> bool {
        self.inner.lock().sim.is_some()
    }
    fn is_demo(&self) -> bool {
        false
    }
    fn endpoint(&self) -> Option<(String, u16)> {
        let inner = self.inner.lock();
        if inner.state.connected {
            Some((inner.cfg.host.clone(), inner.cfg.port))
        } else {
            None
        }
    }
    fn safety(&self) -> SafetyStatus {
        self.fsm.status()
    }
    fn arm(&self, reason: &str, source: &str) -> bool {
        if self.plugin_policy_check(source, "arm", reason).is_some() {
            return false;
        }
        if !self.inner.lock().state.connected {
            return false;
        }
        if self.fsm.state().is_faulted() {
            return false;
        }
        if self.interlocks.blocking_arm().is_some() {
            return false;
        }
        if !self.inner.lock().arm_holds.is_empty() {
            return false;
        }
        let blocking = crate::alarms::blocks_arming(&self.inner.lock().active_alarms);
        if !blocking.is_empty() {
            return false;
        }
        let ok = self.fsm.arm().is_ok();
        if ok {
            self.sup.clear_latch("arm");
            self.publish_snapshot();
        }
        ok
    }
    fn set_plugin_policy(&self, policy: Option<PluginPolicy>) {
        self.inner.lock().plugin_policy = policy;
    }
    fn plugin_policy_check(&self, source: &str, action: &str, reason: &str) -> Option<String> {
        let policy = self.inner.lock().plugin_policy.clone();
        if let Some(p) = policy {
            return p(source, action, reason);
        }
        if source.starts_with("plugin:")
            && (rslaser_machine::PLUGIN_PRIVILEGED.contains(&action)
                || action == "set_plugin_policy")
        {
            return Some(format!(
                "plugin source '{source}' is not allowed to run '{action}'"
            ));
        }
        None
    }
    fn start_generation(&self) -> u64 {
        self.gen_ctr.load(Ordering::SeqCst) + self.sup.halt_count()
    }
    fn start_job(&self, job: &JobSpec, generation: Option<u64>) -> bool {
        if let Some(doc) = &job.document {
            let emits = !job.dry_run && job.mode == "start";
            let wj = compile_doc_wire(doc, job.selected_only, emits);
            let _ = generation;
            return self.start_wire_job(wj, &job.mode, job.start_mm, emits, generation);
        }
        false
    }
    fn disarm(&self, reason: &str) {
        self.gen_ctr.fetch_add(1, Ordering::SeqCst);
        self.fsm.disarm(reason);
        self.publish_snapshot();
    }
    fn reset_fault(&self) -> bool {
        self.gen_ctr.fetch_add(1, Ordering::SeqCst);
        let ok = self.fsm.reset(false).is_ok();
        if ok {
            self.sup.clear_latch("reset_fault");
            self.publish_snapshot();
        }
        ok
    }
    fn safe_halt(&self, reason: &str) {
        self.gen_ctr.fetch_add(1, Ordering::SeqCst);
        self.cancel.store(true, Ordering::SeqCst);
        let _ = self.sup.safe_halt(reason, false, true);
        self.inner.lock().breakpoint = None;
        self.fsm.job_ended(reason, true);
        self.publish_snapshot();
    }
    fn operator_action(&self, what: &str) {
        self.sup.clear_latch(what);
    }
    fn heartbeat_held(&self) -> bool {
        self.sup.heartbeat_status().held
    }
    fn heartbeat_hold(&self, hold: bool) {
        self.sup.set_heartbeat_held(hold);
    }
    fn preflight(
        &self,
        action: PreflightAction,
        document: Option<&Document>,
        selected_only: bool,
        target: Option<(f64, f64)>,
    ) -> PreflightReport {
        let inner = self.inner.lock();
        let alarm_texts: Vec<String> = inner
            .active_alarms
            .iter()
            .map(|a| a.text_en.clone())
            .collect();
        let layers = if inner.layers.is_empty() {
            document.map(|d| d.layers.iter().map(|(&k, v)| (k, v.clone())).collect())
        } else {
            Some(inner.layers.clone())
        };
        let fault_reason = self.fsm.fault_reason();
        let rep = rslaser_machine::preflight_check(rslaser_machine::PreflightInput {
            action: Some(action),
            document,
            target,
            travel: inner.travel.clone(),
            homed: Some(inner.state.homed),
            require_homed: inner.require_homed,
            armed: self.fsm.armed(),
            emits: action == PreflightAction::Start && self.laser_enabled,
            layer_table: layers.as_ref(),
            alarms: &alarm_texts,
            fault: &fault_reason,
            selected_only,
            head: Some((inner.state.x, inner.state.y)),
            ..rslaser_machine::PreflightInput::default()
        });
        drop(inner);
        self.inner.lock().last_preflight = Some(rep.clone());
        rep
    }
    fn home(&self, axes: &str) {
        let mut mask = 0u32;
        for ch in axes.chars() {
            match ch.to_ascii_uppercase() {
                'X' => mask |= 1 << 0,
                'Y' => mask |= 1 << 1,
                'Z' => mask |= 1 << 2,
                'W' => mask |= 1 << 3,
                _ => {}
            }
        }
        if mask != 0 {
            self.inner.lock().homing = true;
            let _ = self.card().home(mask);
            self.inner.lock().homing = false;
        }
    }
    fn jog_start(&self, axis: &str, direction: i32, fast: bool) {
        let idx = match axis.to_ascii_uppercase().as_str() {
            "X" => 0,
            "Y" => 1,
            "Z" => 2,
            "W" => 3,
            _ => return,
        };
        let speed = if fast { 100.0 } else { 20.0 };
        let dist = if direction >= 0 { 1000.0 } else { -1000.0 };
        let now = self.clock.monotonic();
        {
            let mut inner = self.inner.lock();
            inner.jogging = Some(axis.to_string());
            inner.jog_active = true;
            inner.jog_alive_s = now;
        }
        let _ = self.card().jog_mm(idx, speed, 20000, dist);
    }
    fn jog_stop(&self, axis: Option<&str>) {
        let mask = match axis.map(|a| a.to_ascii_uppercase()).as_deref() {
            Some("X") => 1 << 0,
            Some("Y") => 1 << 1,
            Some("Z") => 1 << 2,
            Some("W") => 1 << 3,
            _ => 0x1F,
        };
        {
            let mut inner = self.inner.lock();
            inner.jog_active = false;
            inner.jogging = None;
        }
        let _ = self.card().stop_axes(mask);
    }
    fn jog_keepalive(&self) {
        let now = self.clock.monotonic();
        self.inner.lock().jog_alive_s = now;
    }
    fn jog_step(&self, axis: &str, direction: i32, step_mm: f64, fast: bool) {
        let idx = match axis.to_ascii_uppercase().as_str() {
            "X" => 0,
            "Y" => 1,
            "Z" => 2,
            "W" => 3,
            _ => return,
        };
        let speed = if fast { 100.0 } else { 20.0 };
        let dist = if direction >= 0 {
            step_mm.abs()
        } else {
            -step_mm.abs()
        };
        let _ = self.card().jog_mm(idx, speed, 20000, dist);
    }
    fn move_to(&self, x: f64, y: f64) {
        let (hx, hy) = self.head_position(true);
        self.move_by(x - hx, y - hy, None, None);
    }
    fn move_by(&self, dx: f64, dy: f64, speed: Option<f64>, acc: Option<f64>) {
        let ppm = self.card().pulses_per_mm();
        let sp = (speed.unwrap_or(100.0) * ppm).round_ties_even() as i32;
        let ac = acc.unwrap_or(20000.0).round_ties_even() as i32;
        let _ = self.card().move_rel(
            0x3,
            sp,
            ac,
            &[
                (dx * ppm).round_ties_even() as i32,
                (dy * ppm).round_ties_even() as i32,
            ],
            false,
        );
    }
    fn set_origin(&self) {
        let _ = self.card().zero_position(0);
    }
    fn go_origin_point(&self) {
        self.move_to(0.0, 0.0);
    }
    fn set_output(&self, name: &str, on: bool) -> Result<(), String> {
        let port = self
            .inner
            .lock()
            .output_map
            .get(name)
            .copied()
            .ok_or_else(|| format!("unknown output '{name}'"))?;
        self.card()
            .set_output(port, on)
            .map_err(|e| e.to_string())?;
        self.inner.lock().state.outputs.insert(name.to_string(), on);
        self.publish_snapshot();
        Ok(())
    }
    fn set_gas_type(&self, gas_type: i32) {
        self.inner.lock().state.gas_type = gas_type;
    }
    fn set_laser_power(&self, pct: f64) {
        self.inner.lock().state.laser_power_pct = pct;
    }
    fn laser_press(&self) {
        if !self.laser_enabled || !self.fsm.armed() {
            return;
        }
        let freq = self.inner.lock().pt_laser_freq as u32;
        let duty = self.inner.lock().state.laser_power_pct.clamp(0.0, 100.0) as u32;
        let _ = self.card().set_pwm(freq, duty, false);
    }
    fn laser_release(&self) {
        let freq = self.inner.lock().pt_laser_freq as u32;
        let _ = self.card().set_pwm(freq, 0, false);
        let _ = self.card().set_pwm(freq, 0, true);
    }
    fn laser_off(&self) {
        self.laser_release();
    }
    fn laser_test(&self, duration_s: f64, power_pct: Option<f64>) {
        if !self.laser_enabled || !self.fsm.armed() {
            return;
        }
        if let Some(p) = power_pct {
            self.set_laser_power(p);
        }
        self.laser_press();
        let ms = (duration_s.clamp(0.0, 5.0) * 1000.0) as u64;
        std::thread::sleep(Duration::from_millis(ms));
        self.laser_release();
    }
    fn start(&self, document: &Document, selected_only: bool) {
        let rep = self.preflight(PreflightAction::Start, Some(document), selected_only, None);
        if !rep.ok() {
            self.keep_armed_next.store(false, Ordering::SeqCst);
            return;
        }
        let head = self.head_position(true);
        let wj = compile_doc_wire(document, selected_only, self.laser_enabled);
        let _ = self.start_wire_job(wj, "start", head, self.laser_enabled, None);
    }
    fn dry_run(&self, document: &Document) {
        let rep = self.preflight(PreflightAction::DryRun, Some(document), false, None);
        if !rep.ok() {
            return;
        }
        let head = self.head_position(true);
        let wj = compile_doc_wire(document, false, false);
        let _ = self.start_wire_job(wj, "dry_run", head, false, None);
    }
    fn frame(&self, document: &Document) {
        let rep = self.preflight(PreflightAction::Frame, Some(document), false, None);
        if !rep.ok() {
            return;
        }
        let head = self.head_position(true);
        let wj = compile_doc_wire(document, false, false);
        let _ = self.start_wire_job(wj, "frame", head, false, None);
    }
    fn pause(&self) {
        self.hold.store(true, Ordering::SeqCst);
        let _ = self.sup.safe_halt("pause", true, false);
        let has_bp = self.inner.lock().breakpoint.is_some();
        self.fsm.job_paused(has_bp);
        self.publish_snapshot();
    }
    fn resume(&self, mode: &str, document: Option<&Document>) {
        let _ = (mode, document);
        self.hold.store(false, Ordering::SeqCst);
        self.fsm.job_resumed();
        self.publish_snapshot();
    }
    fn stop(&self, wait: bool) {
        self.gen_ctr.fetch_add(1, Ordering::SeqCst);
        self.cancel.store(true, Ordering::SeqCst);
        let _ = self.sup.safe_halt("stop", false, true);
        if wait {
            let _ = self.wait_job(Duration::from_secs(2));
        }
        self.inner.lock().breakpoint = None;
        self.fsm.job_ended("stopped", true);
        self.lifecycle.end_job(
            "stop",
            &[
                JobPhase::Running,
                JobPhase::Starting,
                JobPhase::Pausing,
                JobPhase::Holding,
            ],
        );
        self.publish_snapshot();
    }
    fn step_backward(&self, length_mm: f64) {
        let _ = length_mm;
    }
    fn step_forward(&self, length_mm: f64) {
        let _ = length_mm;
    }
    fn job_active(&self) -> bool {
        self.fsm.state().is_job_state() || self.lifecycle.state().is_live()
    }
    fn job_phase(&self) -> JobPhase {
        let ph = self.lifecycle.phase();
        if ph == JobPhase::Idle && self.inner.lock().breakpoint.is_some() {
            JobPhase::AtBreakpoint
        } else {
            ph
        }
    }
    fn head_position(&self, fresh: bool) -> (f64, f64) {
        if fresh && let Ok(st) = self.card().read_status() {
            return (st.position_mm(0), st.position_mm(1));
        }
        let inner = self.inner.lock();
        (inner.state.x, inner.state.y)
    }
    fn clear_alarms(&self) {
        let _ = self.card().reset_alarms();
        self.inner.lock().active_alarms.clear();
        self.inner.lock().alarm_entries.clear();
        self.publish_snapshot();
    }
    fn commands_pending(&self) -> usize {
        self.commands.pending()
    }
    fn wait_commands(&self, timeout_s: f64) -> bool {
        self.commands
            .wait_idle(Duration::from_secs_f64(timeout_s.max(0.0)))
    }
}

fn self_install_halt_fn(ctl: &Arc<UiController>) {
    let weak = Arc::downgrade(ctl);
    ctl.sup
        .set_halt_params_fn(Arc::new(move || match weak.upgrade() {
            Some(c) => {
                let (decel, pwm_freq, zf_type) = {
                    let inner = c.inner.lock();
                    (inner.decel, inner.pt_laser_freq, inner.zf_type)
                };
                rslaser_supervisor::HaltParams {
                    decel,
                    pwm_freq,
                    outputs_mask: c.process_outputs_mask(),
                    follower: zf_type != 0,
                }
            }
            None => rslaser_supervisor::HaltParams::default(),
        }));
}

fn compile_doc_wire(doc: &Document, selected_only: bool, emits: bool) -> WireJob {
    let mut wire = Vec::new();
    let ppm = 1000.0;
    for part in &doc.parts {
        if selected_only && !part.selected {
            continue;
        }
        let lp = doc.layers.get(&part.craft.layer);
        let duty = if emits {
            lp.map(|p| p.power_pct.clamp(0.0, 100.0) as u8)
                .unwrap_or(50)
        } else {
            0
        };
        let freq = lp
            .map(|p| p.frequency_hz.clamp(1.0, 65535.0) as u16)
            .unwrap_or(5000);
        let power = if emits {
            lp.map(|p| p.power_pct.clamp(0.0, 100.0) as u16)
                .unwrap_or(50)
        } else {
            0
        };
        for c in &part.contours {
            for seg in &c.segments {
                let (p0, p1) = (seg.start(), seg.end());
                let mut dx = ((p1.x - p0.x) * ppm).round_ties_even() as i64;
                let mut dy = ((p1.y - p0.y) * ppm).round_ties_even() as i64;
                while dx != 0 || dy != 0 {
                    let sx = dx.clamp(-127, 127) as i8;
                    let sy = dy.clamp(-127, 127) as i8;
                    if let Ok(item) =
                        rslaser_protocol::frames::encode_step(sx, sy, freq, duty, power)
                    {
                        wire.push(item);
                    }
                    dx -= sx as i64;
                    dy -= sy as i64;
                }
            }
        }
    }
    let mut wj = WireJob::new(wire, 1.0);
    wj.ensure_end_marker();
    wj
}
