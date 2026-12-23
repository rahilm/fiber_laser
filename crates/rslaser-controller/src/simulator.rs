//! Software emulation of the MCC100 motion card (`pessimistic = true` supported) with
//! fault injection, base/ext IO board split, op-3001 starvation alarm `9005`, `SimSheet`
//! capacitive edge-seek physics, and optional JSONL frame capture for parity testing.
//! Mirrors `rebuild/rslaser/controller/simulator.py`.

use parking_lot::Mutex;
use rslaser_protocol::frames as F;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread::JoinHandle;
use std::time::Duration;

pub const EXC_ILLEGAL_FUNCTION: u8 = 1;
pub const EXC_ILLEGAL_ADDRESS: u8 = 2;
pub const EXC_ILLEGAL_VALUE: u8 = 3;
pub const SOFT_LIMIT_SLICE_S: f64 = 0.002;
pub const OP_HOME: u32 = 2;
pub const EDGE_SEEK_CMD: u32 = 117;
pub const CANCEL_CMD: u32 = 101;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DupFifoModel {
    #[default]
    #[serde(rename = "accept-twice")]
    AcceptTwice,
    #[serde(rename = "dedupe")]
    Dedupe,
    #[serde(rename = "reject")]
    Reject,
}

impl DupFifoModel {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "accept-twice" => Ok(Self::AcceptTwice),
            "dedupe" => Ok(Self::Dedupe),
            "reject" => Ok(Self::Reject),
            other => Err(format!(
                "duplicate_fifo must be one of accept-twice, dedupe, reject (got '{other}')"
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AcceptTwice => "accept-twice",
            Self::Dedupe => "dedupe",
            Self::Reject => "reject",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SimAxis {
    pub pos: f64,
    pub vel: f64,
    pub target: Option<f64>,
    pub speed: f64,
    pub mode: u32,
    pub alarm: u32,
    pub homed: bool,
    pub limit_pos: bool,
    pub limit_neg: bool,
    pub servo_alarm: bool,
}

impl SimAxis {
    pub const fn busy(&self) -> bool {
        self.target.is_some()
    }
}

#[derive(Debug, Clone)]
pub struct SimState {
    pub axes: Vec<SimAxis>,
    pub outputs: u32,
    pub inputs: u32,
    pub da: [u32; 2],
    pub pwm: (u32, u32),
    pub control: u32,
    pub fifo: VecDeque<(u16, Vec<u32>, usize)>,
    pub fifo_bytes: usize,
    pub fifo_seq: u32,
    pub fifo_running: bool,
    pub step_format: u32,
    pub program_active: bool,
    pub laser: bool,
    pub laser_power: u16,
    pub step_left_s: f64,
    pub step_vel: (f64, f64),
    pub params: BTreeMap<u32, u32>,
    pub alarm_w1: u32,
    pub alarm_w2: u32,
    pub estop: bool,
    pub marks: u32,
    pub steps_since_mark: u32,
    pub underruns: u64,
    pub last_op: u16,
    pub min_fifo_bytes: Option<usize>,
    pub hold_left_s: f64,
    pub wait: Option<F::DecodedWait>,
    pub zf_state: u32,
    pub zf_height_um: i32,
    pub pwm_on: bool,
    pub laser_sync: u32,
    pub history: Vec<(u16, Vec<u32>)>,
    pub latch: [u32; F::N_AXES],
    pub zf_regs: BTreeMap<u32, u32>,
    pub zf_edge: Option<SimEdgeState>,
    pub downloads: Vec<(u32, Vec<u8>)>,
    pub control_writes: Vec<u32>,
    pub reboots: u32,
    pub hw_blocks: BTreeMap<u32, Vec<u32>>,
    pub commands: Vec<Vec<u32>>,
    pub command_tids: Vec<u16>,
    pub fast_map: Vec<u16>,
    pub fast_map_writes: u32,
    pub lag_left_s: f64,
    pub clear_after_lag: bool,
    pub pwm_off_latched: bool,
    pub fifo_frames: u64,
    pub fifo_duplicates: u64,
    pub fifo_duplicates_queued: u64,
    pub fifo_seq_received: bool,
    pub zf_props: BTreeMap<u32, u32>,
    pub zf_commits: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct SimEdgeState {
    pub out_speed: f64,
    pub start: Option<(f64, f64)>,
    pub found: bool,
}

impl Default for SimState {
    fn default() -> Self {
        Self {
            axes: vec![SimAxis::default(); F::N_AXES],
            outputs: 0,
            inputs: 0,
            da: [0, 0],
            pwm: (0, 0),
            control: 0,
            fifo: VecDeque::new(),
            fifo_bytes: 0,
            fifo_seq: 0,
            fifo_running: false,
            step_format: 0,
            program_active: false,
            laser: false,
            laser_power: 0,
            step_left_s: 0.0,
            step_vel: (0.0, 0.0),
            params: BTreeMap::new(),
            alarm_w1: 0,
            alarm_w2: 0,
            estop: false,
            marks: 0,
            steps_since_mark: 0,
            underruns: 0,
            last_op: 0,
            min_fifo_bytes: None,
            hold_left_s: 0.0,
            wait: None,
            zf_state: 0,
            zf_height_um: 0,
            pwm_on: false,
            laser_sync: 0,
            history: Vec::new(),
            latch: [0; F::N_AXES],
            zf_regs: BTreeMap::new(),
            zf_edge: None,
            downloads: Vec::new(),
            control_writes: Vec::new(),
            reboots: 0,
            hw_blocks: BTreeMap::new(),
            commands: Vec::new(),
            command_tids: Vec::new(),
            fast_map: rslaser_supervisor::default_fast_map(),
            fast_map_writes: 0,
            lag_left_s: 0.0,
            clear_after_lag: false,
            pwm_off_latched: false,
            fifo_frames: 0,
            fifo_duplicates: 0,
            fifo_duplicates_queued: 0,
            fifo_seq_received: false,
            zf_props: BTreeMap::new(),
            zf_commits: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimFaults {
    pub link_down: bool,
    pub request_loss: f64,
    pub reply_loss: f64,
    pub latency_ms: f64,
    pub jitter_ms: f64,
    pub duplicate_writes: bool,
    pub fifo_reply_loss: u32,
    pub read_reply_loss: u32,
    pub seed: u64,
    pub dropped: u64,
    pub lost_replies: u64,
}

impl Default for SimFaults {
    fn default() -> Self {
        Self {
            link_down: false,
            request_loss: 0.0,
            reply_loss: 0.0,
            latency_ms: 0.0,
            jitter_ms: 0.0,
            duplicate_writes: false,
            fifo_reply_loss: 0,
            read_reply_loss: 0,
            seed: 1,
            dropped: 0,
            lost_replies: 0,
        }
    }
}

impl SimFaults {
    pub fn active(&self) -> bool {
        self.link_down
            || self.request_loss != 0.0
            || self.reply_loss != 0.0
            || self.latency_ms != 0.0
            || self.jitter_ms != 0.0
            || self.duplicate_writes
            || self.fifo_reply_loss > 0
            || self.read_reply_loss > 0
    }
}

/// Sheet polygon (machine mm) for capacitive edge-seek simulation.
#[derive(Debug, Clone)]
pub struct SimSheet {
    pub polygon: Vec<(f64, f64)>,
}

impl SimSheet {
    pub fn rect(x0: f64, y0: f64, w: f64, h: f64, angle_deg: f64) -> Self {
        let rad = angle_deg.to_radians();
        let (c, s) = (rad.cos(), rad.sin());
        let pts = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)];
        Self {
            polygon: pts
                .iter()
                .map(|&(x, y)| (x0 + c * x - s * y, y0 + s * x + c * y))
                .collect(),
        }
    }

    pub fn disc(cx: f64, cy: f64, r: f64, n: usize) -> Self {
        let n = n.max(3);
        let pts = (0..n)
            .map(|i| {
                let a = 2.0 * std::f64::consts::PI * (i as f64) / (n as f64);
                (cx + r * a.cos(), cy + r * a.sin())
            })
            .collect();
        Self { polygon: pts }
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        let mut inside = false;
        let pts = &self.polygon;
        if pts.is_empty() {
            return false;
        }
        let mut j = pts.len() - 1;
        for (i, &(xi, yi)) in pts.iter().enumerate() {
            let (xj, yj) = pts[j];
            if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
                inside = !inside;
            }
            j = i;
        }
        inside
    }
}

/// Captured frame event emitted to `--capture-jsonl` for Wine `MainApp.exe` parity checks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureFrame {
    pub ts: f64,
    pub dir: String,
    pub hex: String,
    pub func: Option<u8>,
    pub addr: Option<u32>,
    pub tid: Option<u16>,
    pub values: Vec<u32>,
}

pub type CaptureCallback = Arc<dyn Fn(CaptureFrame) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct CardSimulatorConfig {
    pub host: String,
    pub port: u16,
    pub transport: String,
    pub version: u32,
    pub period_ms: f64,
    pub fifo_capacity: usize,
    pub onboard_zf: bool,
    pub time_scale: f64,
    pub drop_replies: u32,
    pub ppm: f64,
    pub step_ppm: Option<f64>,
    pub ppr: i32,
    pub home_speed: f64,
    pub soft_limits: BTreeMap<usize, (f64, f64)>,
    pub starvation_alarm: bool,
    pub sheet: Option<SimSheet>,
    pub pessimistic: bool,
    pub halt_lag_ms: f64,
    pub accept_start_in_alarm: bool,
    pub card_soft_limits: BTreeMap<usize, (f64, f64)>,
    pub lenient_step_format: bool,
    pub homed: bool,
    pub duplicate_fifo: DupFifoModel,
}

impl Default for CardSimulatorConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 0,
            transport: "udp".to_string(),
            version: 20177,
            period_ms: 1.0,
            fifo_capacity: 64 * 1024,
            onboard_zf: false,
            time_scale: 1.0,
            drop_replies: 0,
            ppm: 1000.0,
            step_ppm: None,
            ppr: 10000,
            home_speed: 200.0,
            soft_limits: BTreeMap::new(),
            starvation_alarm: true,
            sheet: None,
            pessimistic: false,
            halt_lag_ms: 30.0,
            accept_start_in_alarm: true,
            card_soft_limits: BTreeMap::new(),
            lenient_step_format: false,
            homed: false,
            duplicate_fifo: DupFifoModel::AcceptTwice,
        }
    }
}

struct SimInner {
    state: SimState,
    faults: SimFaults,
    rng_state: u64,
    drop_replies: u32,
    requests: u64,
    onboard_zf: bool,
    duplicate_fifo: DupFifoModel,
    capture: Option<CaptureCallback>,
    follower_model: Option<rslaser_devices::FollowerModel>,
    port: u16,
}

/// Thread-safe MCC100 simulator runnable over UDP, TCP, or directly via `MemoryLink`.
pub struct CardSimulator {
    pub cfg: CardSimulatorConfig,
    inner: Mutex<SimInner>,
    stop: Arc<AtomicBool>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl CardSimulator {
    pub fn new(cfg: CardSimulatorConfig) -> Arc<Self> {
        let onboard_zf = cfg.onboard_zf || cfg.sheet.is_some();
        let drop_replies = cfg.drop_replies;
        let dup = cfg.duplicate_fifo;
        let port = cfg.port;
        let mut st = SimState::default();
        for ax in &mut st.axes {
            ax.homed = cfg.homed;
        }
        // Initialize parameter block in 16-bit strided layout (50000+2i, 50200+40a+2k)
        let step_ppm = cfg.step_ppm.unwrap_or(cfg.ppm);
        let lead = cfg.ppr as f64 / step_ppm.max(1e-9);
        st.params.insert(
            rslaser_supervisor::sys_param_addr(rslaser_supervisor::SYS_W_PERIOD_US),
            (cfg.period_ms * 1000.0).round_ties_even() as u32,
        );
        st.params.insert(
            rslaser_supervisor::sys_param_addr(rslaser_supervisor::SYS_W_PPM),
            cfg.ppm.round_ties_even() as u32,
        );
        for a in 0..F::N_AXES {
            st.params.insert(
                rslaser_supervisor::axis_param_addr(a, rslaser_supervisor::AX_W_LEAD),
                (lead * cfg.ppm).round_ties_even() as u32,
            );
            st.params.insert(
                rslaser_supervisor::axis_param_addr(a, rslaser_supervisor::AX_W_PPR),
                cfg.ppr as u32,
            );
            st.params.insert(
                rslaser_supervisor::axis_param_addr(a, rslaser_supervisor::AX_W_HOME_FAST),
                (cfg.home_speed * cfg.ppm).round_ties_even() as u32,
            );
            st.params.insert(
                rslaser_supervisor::axis_param_addr(a, rslaser_supervisor::AX_W_HOME_SLOW),
                (cfg.home_speed * 0.25 * cfg.ppm).round_ties_even() as u32,
            );
            st.params.insert(
                rslaser_supervisor::axis_param_addr(a, rslaser_supervisor::AX_W_HOME_RETURN),
                (10.0 * cfg.ppm).round_ties_even() as u32,
            );
            st.params.insert(
                rslaser_supervisor::axis_param_addr(a, rslaser_supervisor::AX_W_ACC),
                20000,
            );
        }
        for (&a, &(lo, hi)) in &cfg.card_soft_limits {
            st.params.insert(
                rslaser_supervisor::axis_param_addr(a, rslaser_supervisor::AX_W_SOFT_A),
                ((lo * cfg.ppm).round_ties_even() as i32) as u32,
            );
            st.params.insert(
                rslaser_supervisor::axis_param_addr(a, rslaser_supervisor::AX_W_SOFT_B),
                ((hi * cfg.ppm).round_ties_even() as i32) as u32,
            );
        }
        Arc::new(Self {
            cfg,
            inner: Mutex::new(SimInner {
                state: st,
                faults: SimFaults::default(),
                rng_state: 1,
                drop_replies,
                requests: 0,
                onboard_zf,
                duplicate_fifo: dup,
                capture: None,
                follower_model: None,
                port,
            }),
            stop: Arc::new(AtomicBool::new(false)),
            threads: Mutex::new(Vec::new()),
        })
    }

    pub fn set_capture_callback(&self, cb: Option<CaptureCallback>) {
        self.inner.lock().capture = cb;
    }

    pub fn set_onboard_zf(&self, on: bool) {
        self.inner.lock().onboard_zf = on;
    }

    pub fn set_duplicate_fifo(&self, model: DupFifoModel) {
        self.inner.lock().duplicate_fifo = model;
    }

    pub fn duplicate_fifo(&self) -> DupFifoModel {
        self.inner.lock().duplicate_fifo
    }

    pub fn set_follower_table(&self, table: rslaser_devices::CalibrationTable) {
        let mut inner = self.inner.lock();
        let fm = inner
            .follower_model
            .get_or_insert_with(rslaser_devices::FollowerModel::default);
        fm.table = table;
    }

    pub fn port(&self) -> u16 {
        self.inner.lock().port
    }

    pub fn requests(&self) -> u64 {
        self.inner.lock().requests
    }

    pub fn counts_per_step(&self) -> f64 {
        self.cfg.ppm / self.cfg.step_ppm.unwrap_or(self.cfg.ppm)
    }

    pub fn state_snapshot(&self) -> SimState {
        self.inner.lock().state.clone()
    }

    pub fn mutate_state<R>(&self, f: impl FnOnce(&mut SimState) -> R) -> R {
        f(&mut self.inner.lock().state)
    }

    pub fn mutate_faults<R>(&self, f: impl FnOnce(&mut SimFaults) -> R) -> R {
        let mut inner = self.inner.lock();
        let r = f(&mut inner.faults);
        inner.rng_state = inner.faults.seed.max(1);
        r
    }

    pub fn faults(&self) -> SimFaults {
        self.inner.lock().faults.clone()
    }

    pub fn clear_faults(&self) {
        self.inner.lock().faults = SimFaults::default();
    }

    pub fn link_down(&self, on: bool) {
        self.inner.lock().faults.link_down = on;
    }

    pub fn beam_on(&self) -> bool {
        let st = &self.inner.lock().state;
        st.laser || st.pwm_on
    }

    pub fn position(&self, axis: usize) -> f64 {
        self.inner.lock().state.axes[axis].pos
    }

    pub fn set_input(&self, n: usize, on: bool) {
        let bit = 1u32 << (n - 1);
        let mut inner = self.inner.lock();
        if on {
            inner.state.inputs |= bit;
        } else {
            inner.state.inputs &= !bit;
        }
    }

    pub fn set_limit(&self, axis: usize, positive: bool, on: bool) {
        let mut inner = self.inner.lock();
        let ax = &mut inner.state.axes[axis];
        if positive {
            ax.limit_pos = on;
        } else {
            ax.limit_neg = on;
        }
        if on {
            let bit = if positive {
                rslaser_protocol::AxisAlarmBit::HardPos
            } else {
                rslaser_protocol::AxisAlarmBit::HardNeg
            } as u32;
            ax.alarm |= 1 << bit;
            self.trip_locked(&mut inner);
        }
    }

    pub fn set_estop(&self, on: bool) {
        let mut inner = self.inner.lock();
        inner.state.estop = on;
        if on {
            inner.state.alarm_w1 |= 1 << (rslaser_protocol::AlarmWord1Bit::Estop as u32);
            self.trip_locked(&mut inner);
        }
    }

    pub fn set_servo_alarm(&self, axis: usize, on: bool) {
        let mut inner = self.inner.lock();
        let ax = &mut inner.state.axes[axis];
        ax.servo_alarm = on;
        if on {
            ax.alarm |= 1 << (rslaser_protocol::AxisAlarmBit::Servo as u32);
            self.trip_locked(&mut inner);
        }
    }

    pub fn reset_alarms(&self) {
        let mut inner = self.inner.lock();
        self.reset_alarms_locked(&mut inner);
    }

    pub fn firmware_image(&self) -> Vec<u8> {
        let inner = self.inner.lock();
        let mut buf = Vec::new();
        for (addr, data) in &inner.state.downloads {
            let end = *addr as usize + data.len();
            if buf.len() < end {
                buf.resize(end, 0);
            }
            buf[*addr as usize..end].copy_from_slice(data);
        }
        buf
    }

    pub fn start(self: &Arc<Self>, network: bool) -> std::io::Result<()> {
        use std::io::{Read, Write};
        use std::net::{TcpListener, UdpSocket};
        use std::sync::atomic::Ordering;

        self.stop.store(false, Ordering::SeqCst);
        let mut handles = Vec::new();
        if network {
            if self.cfg.transport == "tcp" {
                let listener = TcpListener::bind((self.cfg.host.as_str(), self.cfg.port))?;
                let actual = listener.local_addr()?.port();
                self.inner.lock().port = actual;
                listener.set_nonblocking(true)?;
                let me = Arc::clone(self);
                let stop = Arc::clone(&self.stop);
                let srv = std::thread::Builder::new()
                    .name("mcc-sim-tcp".into())
                    .spawn(move || {
                        while !stop.load(Ordering::SeqCst) {
                            match listener.accept() {
                                Ok((mut stream, _)) => {
                                    let _ = stream.set_nonblocking(false);
                                    let _ =
                                        stream.set_read_timeout(Some(Duration::from_millis(50)));
                                    let me_c = Arc::clone(&me);
                                    let stop_c = Arc::clone(&stop);
                                    let _ = std::thread::spawn(move || {
                                        let mut buf = Vec::<u8>::new();
                                        let mut tmp = [0u8; 4096];
                                        while !stop_c.load(Ordering::SeqCst) {
                                            match stream.read(&mut tmp) {
                                                Ok(0) => break,
                                                Ok(n) => {
                                                    buf.extend_from_slice(&tmp[..n]);
                                                    while buf.len() >= 6 {
                                                        let ln =
                                                            u16::from_be_bytes([buf[4], buf[5]])
                                                                as usize;
                                                        if buf.len() < 6 + ln {
                                                            break;
                                                        }
                                                        let fr: Vec<u8> =
                                                            buf.drain(0..6 + ln).collect();
                                                        if let Some(out) = me_c.handle(&fr)
                                                            && stream.write_all(&out).is_err()
                                                        {
                                                            return;
                                                        }
                                                    }
                                                }
                                                Err(ref e)
                                                    if e.kind()
                                                        == std::io::ErrorKind::WouldBlock
                                                        || e.kind()
                                                            == std::io::ErrorKind::TimedOut =>
                                                {
                                                    continue;
                                                }
                                                Err(_) => break,
                                            }
                                        }
                                    });
                                }
                                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                    std::thread::sleep(Duration::from_millis(10));
                                }
                                Err(_) => break,
                            }
                        }
                    })?;
                handles.push(srv);
            } else {
                let sock = UdpSocket::bind((self.cfg.host.as_str(), self.cfg.port))?;
                let actual = sock.local_addr()?.port();
                self.inner.lock().port = actual;
                sock.set_read_timeout(Some(Duration::from_millis(50)))?;
                let me = Arc::clone(self);
                let stop = Arc::clone(&self.stop);
                let srv = std::thread::Builder::new()
                    .name("mcc-sim-udp".into())
                    .spawn(move || {
                        let mut buf = [0u8; 2048];
                        while !stop.load(Ordering::SeqCst) {
                            match sock.recv_from(&mut buf) {
                                Ok((n, peer)) => {
                                    if let Some(out) = me.handle(&buf[..n]) {
                                        let _ = sock.send_to(&out, peer);
                                    }
                                }
                                Err(ref e)
                                    if e.kind() == std::io::ErrorKind::WouldBlock
                                        || e.kind() == std::io::ErrorKind::TimedOut =>
                                {
                                    continue;
                                }
                                Err(_) => break,
                            }
                        }
                    })?;
                handles.push(srv);
            }
        }
        let me = Arc::clone(self);
        let stop = Arc::clone(&self.stop);
        let mot = std::thread::Builder::new()
            .name("mcc-sim-motion".into())
            .spawn(move || {
                let mut last = std::time::Instant::now();
                while !stop.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(2));
                    let now = std::time::Instant::now();
                    let mut dt = now.duration_since(last).as_secs_f64() * me.cfg.time_scale;
                    last = now;
                    while !me.cfg.soft_limits.is_empty() && dt > SOFT_LIMIT_SLICE_S {
                        me.advance(SOFT_LIMIT_SLICE_S);
                        dt -= SOFT_LIMIT_SLICE_S;
                    }
                    me.advance(dt);
                }
            })?;
        handles.push(mot);
        self.threads.lock().extend(handles);
        Ok(())
    }

    pub fn stop(&self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let threads: Vec<_> = self.threads.lock().drain(..).collect();
        for h in threads {
            let _ = h.join();
        }
    }

    fn next_rand(inner: &mut SimInner) -> f64 {
        // Deterministic xorshift64*
        let mut x = inner.rng_state.max(1);
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        inner.rng_state = x;
        let v = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
        (v >> 11) as f64 / ((1u64 << 53) as f64)
    }

    fn hex_bytes(data: &[u8]) -> String {
        let mut s = String::with_capacity(data.len() * 2);
        for &b in data {
            use std::fmt::Write;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    }

    fn unix_ts() -> f64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
    }

    pub fn handle(&self, data: &[u8]) -> Option<Vec<u8>> {
        let (cap_cb, delay_s, encoded_resp) = {
            let mut inner = self.inner.lock();
            if inner.faults.link_down {
                inner.faults.dropped += 1;
                return None;
            }
            if inner.faults.request_loss > 0.0
                && Self::next_rand(&mut inner) < inner.faults.request_loss
            {
                inner.faults.dropped += 1;
                return None;
            }
            inner.requests += 1;
            let req = F::decode_request(data).ok()?;
            if let Some(cb) = inner.capture.clone() {
                cb(CaptureFrame {
                    ts: Self::unix_ts(),
                    dir: "rx".to_string(),
                    hex: Self::hex_bytes(data),
                    func: Some(req.func),
                    addr: Some(req.addr),
                    tid: Some(req.tid),
                    values: req.values.clone(),
                });
            }
            if inner.faults.duplicate_writes && req.func == rslaser_protocol::Func::Write as u8 {
                let _ = self.handle_req_locked(&mut inner, &req);
            }
            let resp = self.handle_req_locked(&mut inner, &req);
            if inner.faults.fifo_reply_loss > 0
                && req.func == rslaser_protocol::Func::Write as u8
                && req.addr == F::REG_FIFO_DATA
            {
                inner.faults.fifo_reply_loss -= 1;
                inner.faults.lost_replies += 1;
                return None;
            }
            if inner.faults.read_reply_loss > 0 && req.func == rslaser_protocol::Func::Read as u8 {
                inner.faults.read_reply_loss -= 1;
                inner.faults.lost_replies += 1;
                return None;
            }
            if inner.faults.reply_loss > 0.0
                && Self::next_rand(&mut inner) < inner.faults.reply_loss
            {
                inner.faults.lost_replies += 1;
                return None;
            }
            if inner.drop_replies > 0 {
                inner.drop_replies -= 1;
                return None;
            }
            let delay_ms = if inner.faults.latency_ms > 0.0 || inner.faults.jitter_ms > 0.0 {
                inner.faults.latency_ms + Self::next_rand(&mut inner) * inner.faults.jitter_ms
            } else {
                0.0
            };
            let out = F::encode_response_rx(&resp).ok()?;
            let cap_cb = inner.capture.clone();
            if let Some(ref cb) = cap_cb {
                cb(CaptureFrame {
                    ts: Self::unix_ts(),
                    dir: "tx".to_string(),
                    hex: Self::hex_bytes(&out),
                    func: Some(resp.func),
                    addr: Some(resp.addr),
                    tid: Some(resp.tid),
                    values: resp.values.clone(),
                });
            }
            (cap_cb, delay_ms / 1000.0, out)
        };
        let _ = cap_cb;
        if delay_s > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(delay_s));
        }
        Some(encoded_resp)
    }

    pub fn advance(&self, dt: f64) {
        if !(dt > 0.0) {
            return;
        }
        let mut inner = self.inner.lock();
        let prev = (inner.state.axes[0].pos, inner.state.axes[1].pos);
        let fifo_running = inner.state.fifo_running;
        for ax in &mut inner.state.axes {
            let Some(target) = ax.target else {
                if !fifo_running {
                    ax.vel = 0.0;
                }
                continue;
            };
            let d = target - ax.pos;
            let stepv = ax.speed * dt;
            if d.abs() <= stepv {
                ax.vel = d / dt;
                ax.pos = target;
                if ax.mode == 2 {
                    ax.homed = true;
                }
                ax.target = None;
                ax.mode = 0;
            } else {
                let s = if d > 0.0 { stepv } else { -stepv };
                ax.pos += s;
                ax.vel = s / dt;
            }
        }
        if inner.state.fifo_running {
            if inner.state.lag_left_s > 0.0 {
                let use_s = dt.min(inner.state.lag_left_s);
                self.run_fifo_locked(&mut inner, use_s);
                inner.state.lag_left_s -= use_s;
                if inner.state.lag_left_s <= 1e-12 {
                    inner.state.lag_left_s = 0.0;
                    self.halt_fifo_locked(&mut inner, true);
                    if inner.state.clear_after_lag {
                        inner.state.clear_after_lag = false;
                        self.clear_fifo_locked(&mut inner);
                    }
                }
            } else {
                self.run_fifo_locked(&mut inner, dt);
            }
        }
        if inner.state.zf_edge.is_some() && self.cfg.sheet.is_some() {
            self.edge_model_locked(&mut inner, prev);
        }
        self.check_soft_limits_locked(&mut inner);
    }

    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            {
                let inner = self.inner.lock();
                if !inner.state.fifo_running
                    && inner.state.fifo.is_empty()
                    && inner.state.axes.iter().all(|a| !a.busy())
                {
                    return true;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    // --------------------------------------------------------- internal locked helpers
    fn stride(addr: u32) -> u32 {
        if (50000..50400).contains(&addr) { 2 } else { 1 }
    }

    fn axis_alarm_bits(ax: &SimAxis) -> u32 {
        let mut v = ax.alarm;
        if ax.limit_pos {
            v |= 1 << (rslaser_protocol::AxisAlarmBit::HardPos as u32);
        }
        if ax.limit_neg {
            v |= 1 << (rslaser_protocol::AxisAlarmBit::HardNeg as u32);
        }
        if ax.servo_alarm {
            v |= 1 << (rslaser_protocol::AxisAlarmBit::Servo as u32);
        }
        v
    }

    fn alarm_word1_locked(st: &SimState) -> u32 {
        let mut w = st.alarm_w1;
        if st.estop {
            w |= 1 << (rslaser_protocol::AlarmWord1Bit::Estop as u32);
        }
        for (a, ax) in st.axes.iter().enumerate() {
            if Self::axis_alarm_bits(ax) != 0 {
                w |= 1 << a;
            }
        }
        w
    }

    fn reset_alarms_locked(&self, inner: &mut SimInner) {
        for ax in &mut inner.state.axes {
            let mut tmp = SimAxis {
                limit_pos: ax.limit_pos,
                limit_neg: ax.limit_neg,
                servo_alarm: ax.servo_alarm,
                ..SimAxis::default()
            };
            tmp.alarm = 0;
            ax.alarm = Self::axis_alarm_bits(&tmp);
        }
        inner.state.alarm_w1 = 0;
        inner.state.alarm_w2 = 0;
    }

    fn finish_step_locked(&self, inner: &mut SimInner) {
        if inner.state.step_left_s > 0.0 {
            let left = inner.state.step_left_s;
            let (vx, vy) = inner.state.step_vel;
            inner.state.axes[0].pos += vx * left;
            inner.state.axes[1].pos += vy * left;
            let cps = self.counts_per_step();
            if (cps - cps.round_ties_even()).abs() < 1e-9 {
                inner.state.axes[0].pos = inner.state.axes[0].pos.round_ties_even();
                inner.state.axes[1].pos = inner.state.axes[1].pos.round_ties_even();
            }
        }
        inner.state.step_left_s = 0.0;
    }

    fn halt_fifo_locked(&self, inner: &mut SimInner, immediate: bool) {
        if self.cfg.pessimistic {
            if !immediate && inner.state.fifo_running {
                if inner.state.lag_left_s > 0.0 {
                    return;
                }
                let lag = self.cfg.halt_lag_ms / 1000.0;
                if lag > 0.0 {
                    inner.state.lag_left_s = lag;
                    return;
                }
            }
            inner.state.fifo_running = false;
            inner.state.lag_left_s = 0.0;
            self.finish_step_locked(inner);
            for ax in &mut inner.state.axes[..2] {
                ax.vel = 0.0;
            }
            return;
        }
        inner.state.fifo_running = false;
        self.finish_step_locked(inner);
        inner.state.laser = false;
        for ax in &mut inner.state.axes[..2] {
            ax.vel = 0.0;
        }
    }

    fn clear_fifo_locked(&self, inner: &mut SimInner) {
        let st = &mut inner.state;
        st.fifo.clear();
        st.fifo_bytes = 0;
        st.program_active = false;
        st.marks = 0;
        st.steps_since_mark = 0;
        st.last_op = 0;
        st.min_fifo_bytes = None;
        st.hold_left_s = 0.0;
        st.wait = None;
    }

    fn trip_locked(&self, inner: &mut SimInner) {
        for ax in &mut inner.state.axes {
            ax.target = None;
            ax.vel = 0.0;
            if ax.mode != 0 {
                ax.mode = 0;
            }
        }
        self.halt_fifo_locked(inner, false);
    }

    fn ro_locked(&self, inner: &SimInner, i: u32) -> u32 {
        let st = &inner.state;
        match i {
            x if x == F::RO_CONFIG as u32 => 0,
            x if x == F::RO_VERSION as u32 => self.cfg.version,
            x if x == F::RO_INPUTS as u32 => st.inputs & 0xFFF,
            x if x == F::RO_OUTPUTS as u32 => st.outputs & 0x3FF,
            x if x == F::RO_ALARM1 as u32 => Self::alarm_word1_locked(st),
            x if x == F::RO_ALARM2 as u32 => st.alarm_w2,
            x if x == F::RO_FIFO_SEQ as u32 => st.fifo_seq,
            x if x == F::RO_FIFO_FREE as u32 => {
                self.cfg.fifo_capacity.saturating_sub(st.fifo_bytes) as u32
            }
            x if x == F::RO_RUNNING as u32 => {
                u32::from(st.program_active)
                    | if !st.fifo.is_empty() || st.fifo_running {
                        F::PROC_FIFO_DATA
                    } else {
                        0
                    }
                    | if st.fifo_running {
                        F::PROC_EXECUTING
                    } else {
                        0
                    }
            }
            23 => st.marks,
            24 => st.steps_since_mark,
            32 => self.cfg.fifo_capacity as u32,
            x if x == F::RO_INPUTS_EXT as u32 => (st.inputs >> 12) & 0xFFFF,
            x if x == F::RO_OUTPUTS_EXT as u32 => (st.outputs >> 10) & 0xFFFF,
            _ => 0,
        }
    }

    fn axis_ro_locked(&self, inner: &SimInner, a: usize, k: u32) -> u32 {
        let ax = &inner.state.axes[a];
        match k {
            x if x == F::AX_STATUS as u32 => {
                (ax.mode << 24)
                    | (u32::from(ax.busy()) << 16)
                    | if ax.homed { 0x8000 } else { 0 }
                    | (Self::axis_alarm_bits(ax) & 0x3F)
            }
            x if x == F::AX_VELOCITY as u32 => (ax.vel.round_ties_even() as i32) as u32,
            x if x == F::AX_POSITION as u32 || x == F::AX_FEEDBACK as u32 => {
                (ax.pos.round_ties_even() as i32) as u32
            }
            x if x == F::AX_EDGE_LATCH as u32 => inner.state.latch[a],
            _ => 0,
        }
    }

    fn reg16_locked(&self, inner: &SimInner, reg: u32) -> u32 {
        if reg >= F::REG_AXIS_RO
            && reg < F::REG_AXIS_RO + 2 * (F::N_AXES as u32) * F::AXIS_RO_STRIDE
        {
            let j = (reg - F::REG_AXIS_RO) / 2;
            return self.axis_ro_locked(
                inner,
                (j / F::AXIS_RO_STRIDE) as usize,
                j % F::AXIS_RO_STRIDE,
            );
        }
        self.read_reg_locked(inner, reg).unwrap_or(0)
    }

    fn read_reg_locked(&self, inner: &SimInner, addr: u32) -> Result<u32, u8> {
        if (F::REG_CONTROL..=F::REG_FIFO_CTRL).contains(&addr) {
            return Ok(if addr == F::REG_CONTROL {
                inner.state.control
            } else {
                0
            });
        }
        if (F::REG_STATUS_RO..F::REG_STATUS_RO + F::N_STATUS_RO as u32).contains(&addr) {
            return Ok(self.ro_locked(inner, addr - F::REG_STATUS_RO));
        }
        if (F::REG_LATCH..F::REG_LATCH + 3).contains(&addr) {
            return Ok(0);
        }
        if addr >= F::REG_AXIS_RO && addr < F::REG_AXIS_RO + (F::N_AXES as u32) * F::AXIS_RO_STRIDE
        {
            let off = addr - F::REG_AXIS_RO;
            return Ok(self.axis_ro_locked(inner, (off / 10) as usize, off % 10));
        }
        if (F::REG_ONBZF..F::REG_ONBZF + F::N_ONBZF as u32).contains(&addr) {
            if !inner.onboard_zf {
                return Err(EXC_ILLEGAL_ADDRESS);
            }
            let i = addr - F::REG_ONBZF;
            if let Some(&v) = inner.state.zf_regs.get(&i) {
                return Ok(v);
            }
            if i == 2 && self.cfg.sheet.is_some() {
                return Ok(0x8000_0000);
            }
            if i == 4
                && let Some(ref fm) = inner.follower_model
            {
                return Ok(fm.raw() as u32);
            }
            return Ok(inner.state.params.get(&addr).copied().unwrap_or(0));
        }
        if (11000..11041).contains(&addr) {
            if !inner.onboard_zf {
                return Err(EXC_ILLEGAL_ADDRESS);
            }
            return Ok(inner
                .state
                .zf_props
                .get(&(addr - 11000))
                .copied()
                .unwrap_or(0));
        }
        if addr == 12000 {
            if !inner.onboard_zf {
                return Err(EXC_ILLEGAL_ADDRESS);
            }
            return Ok(inner
                .follower_model
                .as_ref()
                .map(|fm| fm.table.points.len() as u32)
                .unwrap_or(0));
        }
        if addr >= 12002 && addr < 12002 + 2000 {
            if !inner.onboard_zf {
                return Err(EXC_ILLEGAL_ADDRESS);
            }
            let off = (addr - 12002) as usize;
            if let Some(ref fm) = inner.follower_model {
                if off == 0 {
                    return Ok(fm.table.reference as i32 as u32);
                }
                if off == 1 {
                    return Ok(fm.table.reference_b as i32 as u32);
                }
                let pt_idx = (off - 2) / 2;
                if let Some(&(h, r)) = fm.table.points.get(pt_idx) {
                    return Ok(if (off - 2) % 2 == 0 {
                        h as i32 as u32
                    } else {
                        r as i32 as u32
                    });
                }
            }
            return Ok(0);
        }
        if addr >= F::REG_FAST && addr < F::REG_FAST + 144 {
            let idx = (addr - F::REG_FAST) as usize;
            let Some(&r) = inner.state.fast_map.get(idx) else {
                return Ok(0);
            };
            return Ok(self.reg16_locked(inner, r as u32));
        }
        if (5000..=5008).contains(&addr)
            || (50000..50400).contains(&addr)
            || (59500..59700).contains(&addr)
            || (F::REG_SERVO_INFO..F::REG_SERVO_INFO + 0x80).contains(&addr)
        {
            return Ok(inner.state.params.get(&addr).copied().unwrap_or(0));
        }
        Err(EXC_ILLEGAL_ADDRESS)
    }

    fn sys_locked(&self, inner: &mut SimInner, sub: u32, p: &[u32], immediate: bool) {
        let g = |i: usize| p.get(i).copied().unwrap_or(0);
        let st = &mut inner.state;
        match sub {
            x if x == rslaser_protocol::SysCmd::Outputs as u32 => {
                // Base board reaches outputs 1..=10 only (bits 10..=15 address nothing!).
                let m = g(0) & 0x3FF;
                let v = g(1) & 0x3FF;
                st.outputs = (st.outputs & !m) | (v & m);
            }
            x if x == rslaser_protocol::SysCmd::OutputsExt as u32 => {
                let m = (g(0) & 0xFFFF) << 10;
                let v = (g(1) & 0xFFFF) << 10;
                st.outputs = (st.outputs & !m) | (v & m);
            }
            x if x == rslaser_protocol::SysCmd::Da as u32 => {
                let ch = g(0) as usize;
                if ch < 2 {
                    st.da[ch] = g(1);
                }
            }
            x if x == rslaser_protocol::SysCmd::Pwm as u32
                || x == rslaser_protocol::SysCmd::PwmBus as u32 =>
            {
                st.pwm = (g(0), g(1));
                st.pwm_on = g(2) != 0 && g(1) != 0;
                if g(1) == 0 {
                    st.laser = false;
                    st.pwm_off_latched = immediate;
                } else {
                    st.pwm_off_latched = false;
                }
            }
            x if x == rslaser_protocol::SysCmd::LaserSync as u32 => {
                st.laser_sync = g(0);
            }
            x if x == rslaser_protocol::SysCmd::Zero as u32 => {
                for ax in &mut st.axes {
                    ax.pos = 0.0;
                }
            }
            x if x == rslaser_protocol::SysCmd::Init as u32 => {
                self.reset_alarms_locked(inner);
            }
            x if x == rslaser_protocol::SysCmd::JobReset as u32 => {
                st.fifo_seq = 0;
                st.step_format = 0;
                st.fifo_seq_received = false;
            }
            x if x == rslaser_protocol::SysCmd::AxisCfg as u32 => {
                st.step_format = g(0);
            }
            _ => {}
        }
    }

    fn mailbox_locked(&self, inner: &mut SimInner, w: &[u32]) -> Result<(), u8> {
        let Some(&op) = w.first() else {
            return Err(EXC_ILLEGAL_VALUE);
        };
        let p = &w[1..];
        if op == rslaser_protocol::Op::Sys as u32 {
            let sub = p.first().copied().unwrap_or(0);
            let args = if p.len() > 1 { &p[1..] } else { &[] };
            self.sys_locked(inner, sub, args, true);
        } else if op == rslaser_protocol::MailboxOp::Jog as u32 && p.len() >= 5 {
            if Self::alarm_word1_locked(&inner.state) != 0 {
                return Ok(());
            }
            let a = (p[0] & 0x7FFF_FFFF) as usize;
            let speed = (p[1] as i32).unsigned_abs().max(1) as f64;
            let dist = (p[4] as i32) as f64;
            if a < F::N_AXES {
                let ax = &mut inner.state.axes[a];
                ax.target = Some(ax.pos + dist);
                ax.speed = speed;
                ax.mode = 3;
            }
        } else if op == rslaser_protocol::MailboxOp::Move as u32 && p.len() >= 4 {
            if Self::alarm_word1_locked(&inner.state) != 0 {
                return Ok(());
            }
            let mask = p[0] & 0x7FFF_FFFF;
            let speed = (p[1] as i32).unsigned_abs().max(1) as f64;
            let raw = |i: usize| p.get(4 + i).map(|&v| v as i32 as f64).unwrap_or(0.0);
            let deltas = [raw(0), raw(1), raw(3), raw(2)];
            let sel: Vec<usize> = (0..F::N_AXES)
                .filter(|a| ((mask >> a) & 1) != 0)
                .take(4)
                .collect();
            let norm = sel
                .iter()
                .enumerate()
                .map(|(k, _)| deltas[k] * deltas[k])
                .sum::<f64>()
                .sqrt();
            let norm = if norm == 0.0 { 1.0 } else { norm };
            for (k, &a) in sel.iter().enumerate() {
                let d = deltas[k];
                if d == 0.0 {
                    continue;
                }
                let ax = &mut inner.state.axes[a];
                ax.target = Some(ax.pos + d);
                ax.speed = (speed * d.abs() / norm).max(1e-6);
                ax.mode = 5;
            }
        } else if op == EDGE_SEEK_CMD {
            inner.state.zf_regs.insert(3, EDGE_SEEK_CMD);
            inner.state.zf_regs.insert(
                2,
                if self.cfg.sheet.is_some() {
                    0x8000_0003
                } else {
                    0x8000_0000
                },
            );
            inner.state.zf_regs.insert(14, 0);
            inner.state.zf_regs.insert(15, 0);
            let out_speed = p.get(6).map(|&v| v as i32 as f64 / 10.0).unwrap_or(50.0);
            inner.state.zf_edge = Some(SimEdgeState {
                out_speed,
                start: None,
                found: false,
            });
        } else if op == CANCEL_CMD {
            inner.state.zf_edge = None;
            inner.state.zf_regs.insert(3, CANCEL_CMD);
            inner.state.zf_regs.insert(2, 0x8000_0000);
        } else if op == OP_HOME && !p.is_empty() {
            if Self::alarm_word1_locked(&inner.state) != 0 {
                return Ok(());
            }
            let mask = p[0];
            for a in 0..F::N_AXES {
                if ((mask >> a) & 1) != 0 {
                    let sp = inner
                        .state
                        .params
                        .get(&rslaser_supervisor::axis_param_addr(
                            a,
                            rslaser_supervisor::AX_W_HOME_FAST,
                        ))
                        .copied()
                        .unwrap_or(0);
                    let speed = if sp > 0 {
                        sp as f64
                    } else {
                        50.0 * self.cfg.ppm
                    };
                    let ax = &mut inner.state.axes[a];
                    ax.target = Some(0.0);
                    ax.speed = speed;
                    ax.mode = 2;
                    ax.homed = false;
                }
            }
        } else if op == rslaser_protocol::MailboxOp::StopAxes as u32 {
            let mask = p.first().copied().unwrap_or(0x1F);
            let decel = p.get(2).map(|&v| v as i32).unwrap_or(0);
            for (a, ax) in inner.state.axes.iter_mut().enumerate() {
                if ((mask >> a) & 1) == 0 {
                    continue;
                }
                if self.cfg.pessimistic
                    && decel > 0
                    && let Some(target) = ax.target
                    && (ax.mode == 3 || ax.mode == 5)
                {
                    let left = target - ax.pos;
                    let d = left
                        .abs()
                        .min(ax.speed * ax.speed / (2.0 * decel as f64 * self.cfg.ppm));
                    ax.target = Some(ax.pos + if left > 0.0 { d } else { -d });
                    continue;
                }
                ax.target = None;
                ax.vel = 0.0;
                ax.mode = 0;
            }
            if p.len() >= 2 {
                self.halt_fifo_locked(inner, false);
            }
        }
        Ok(())
    }

    fn write_reg_locked(&self, inner: &mut SimInner, addr: u32, vals: &[u32]) -> Result<(), u8> {
        if addr == F::REG_CONTROL {
            let v = vals.first().copied().unwrap_or(0);
            inner.state.control = v;
            inner.state.control_writes.push(v);
            if v == F::CONTROL_HELLO && !inner.state.downloads.is_empty() {
                inner.state.reboots += 1;
            }
            return Ok(());
        }
        if addr == F::REG_MAILBOX {
            inner.state.commands.push(vals.to_vec());
            return self.mailbox_locked(inner, vals);
        }
        if addr == F::REG_FIFO_DATA {
            return self.fifo_frame_locked(inner, vals);
        }
        if addr == rslaser_supervisor::FAST_MAP_REG {
            if vals.is_empty() || vals.len() > rslaser_supervisor::FAST_LEN_MAX / 2 {
                return Err(EXC_ILLEGAL_VALUE);
            }
            let mut map = Vec::with_capacity(vals.len() * 2);
            for &w in vals {
                map.push((w & 0xFFFF) as u16);
                map.push(((w >> 16) & 0xFFFF) as u16);
            }
            inner.state.fast_map = map;
            inner.state.fast_map_writes += 1;
            return Ok(());
        }
        if addr == F::REG_FIFO_CTRL {
            let v = vals.first().copied().unwrap_or(0);
            if v == F::FIFO_CLEAR
                && self.cfg.pessimistic
                && inner.state.fifo_running
                && inner.state.lag_left_s > 0.0
            {
                inner.state.clear_after_lag = true;
            } else if v == F::FIFO_CLEAR {
                inner.state.fifo_running = false;
                self.finish_step_locked(inner);
                self.clear_fifo_locked(inner);
            } else if v == F::FIFO_START {
                if Self::alarm_word1_locked(&inner.state) != 0 && !self.cfg.accept_start_in_alarm {
                    return Ok(());
                }
                if !inner.state.fifo.is_empty()
                    && !inner.state.fifo_running
                    && !self.cfg.lenient_step_format
                    && (inner.state.step_format & 0xFFF0_0000) != F::STEP_FORMAT_STEP_CARD
                {
                    inner.state.alarm_w2 |=
                        1 << (rslaser_protocol::AlarmWord2Bit::InterpLength as u32);
                    return Ok(());
                }
                inner.state.fifo_running = true;
                inner.state.program_active = true;
                inner.state.lag_left_s = 0.0;
                inner.state.pwm_off_latched = false;
            } else if v == F::FIFO_STOP {
                inner.state.program_active = false;
                self.halt_fifo_locked(inner, false);
            } else {
                return Err(EXC_ILLEGAL_VALUE);
            }
            return Ok(());
        }
        if (11000..11200).contains(&addr) && (addr - 11000) % 2 == 0 {
            let idx = (addr - 11000) / 2;
            if let Some(&v) = vals.first() {
                inner.state.zf_props.insert(idx, v);
            }
            return Ok(());
        }
        if addr == 150 {
            if let Some(&v) = vals.first() {
                inner.state.zf_commits.push(v);
            }
            return Ok(());
        }
        if (5000..=5008).contains(&addr)
            || (50000..50400).contains(&addr)
            || (59500..59700).contains(&addr)
        {
            let k = Self::stride(addr);
            for (i, &v) in vals.iter().enumerate() {
                inner.state.params.insert(addr + k * i as u32, v);
            }
            return Ok(());
        }
        Err(EXC_ILLEGAL_ADDRESS)
    }

    fn fifo_frame_locked(&self, inner: &mut SimInner, words: &[u32]) -> Result<(), u8> {
        if words.is_empty() {
            return Err(EXC_ILLEGAL_VALUE);
        }
        let items = F::parse_fifo_items(&words[1..]).map_err(|_| EXC_ILLEGAL_VALUE)?;
        inner.state.fifo_frames += 1;
        if inner.state.fifo_seq_received && words[0] == inner.state.fifo_seq {
            inner.state.fifo_duplicates += 1;
            match inner.duplicate_fifo {
                DupFifoModel::Dedupe => return Ok(()),
                DupFifoModel::Reject => return Err(EXC_ILLEGAL_VALUE),
                DupFifoModel::AcceptTwice => {
                    inner.state.fifo_duplicates_queued += 1;
                }
            }
        }
        let nbytes = 4 * words.len();
        if nbytes
            > self
                .cfg
                .fifo_capacity
                .saturating_sub(inner.state.fifo_bytes)
        {
            return Err(EXC_ILLEGAL_VALUE);
        }
        inner.state.fifo_seq = words[0];
        inner.state.fifo_seq_received = true;
        for (op, params) in items {
            let nb = 4 * (1 + params.len());
            inner.state.fifo.push_back((op, params, nb));
            inner.state.fifo_bytes += nb;
        }
        Ok(())
    }

    fn handle_req_locked(&self, inner: &mut SimInner, req: &F::Request) -> F::Response {
        let mut resp = F::Response {
            func: req.func,
            tid: req.tid,
            addr: req.addr,
            count: req.count,
            values: Vec::new(),
            exception: None,
            data: None,
        };
        let res: Result<(), u8> = (|| {
            if req.func == rslaser_protocol::Func::Read as u8
                && (F::REG_HWPARAM..F::REG_HWPARAM + 32).contains(&req.addr)
            {
                let Some(blk) = inner.state.hw_blocks.get(&req.addr) else {
                    return Err(EXC_ILLEGAL_ADDRESS);
                };
                let mut vals = blk.clone();
                vals.resize(req.count as usize, 0);
                resp.values = vals;
            } else if req.func == rslaser_protocol::Func::Write as u8
                && (F::REG_HWPARAM..F::REG_HWPARAM + 32).contains(&req.addr)
            {
                if req.values.len() < 2 || req.values[0] != 0xFFFF_FFFF || req.values[1] != 0xE0 {
                    return Err(EXC_ILLEGAL_VALUE);
                }
                inner.state.hw_blocks.insert(req.addr, req.values.clone());
            } else if req.func == rslaser_protocol::Func::WriteBytesAt as u8 {
                let bytes: Vec<u8> = req.values.iter().map(|&b| (b & 0xFF) as u8).collect();
                inner.state.downloads.push((req.addr, bytes));
            } else if req.func == rslaser_protocol::Func::Read as u8 {
                let k = Self::stride(req.addr);
                let mut vals = Vec::with_capacity(req.count as usize);
                for i in 0..req.count as u32 {
                    vals.push(self.read_reg_locked(inner, req.addr + k * i)?);
                }
                resp.values = vals;
            } else if req.func == rslaser_protocol::Func::Write as u8 {
                self.write_reg_locked(inner, req.addr, &req.values)?;
                if req.addr == F::REG_MAILBOX {
                    inner.state.command_tids.push(req.tid);
                }
            } else {
                return Err(EXC_ILLEGAL_FUNCTION);
            }
            Ok(())
        })();
        if let Err(exc) = res {
            resp.exception = Some(exc);
        }
        resp
    }

    fn wait_ok(st: &SimState, w: &F::DecodedWait) -> bool {
        match *w {
            F::DecodedWait::Input { input, value, .. } => {
                ((st.inputs >> input) & 1) == (value as u32 & 1)
            }
            F::DecodedWait::Zf { state, .. } => st.zf_state == state,
            _ => true,
        }
    }

    fn run_fifo_locked(&self, inner: &mut SimInner, mut dt: f64) {
        while dt > 0.0 {
            if inner.state.hold_left_s > 0.0 {
                if let Some(ref w) = inner.state.wait
                    && Self::wait_ok(&inner.state, w)
                {
                    inner.state.wait = None;
                    inner.state.hold_left_s = 0.0;
                    continue;
                }
                let use_s = dt.min(inner.state.hold_left_s);
                inner.state.hold_left_s -= use_s;
                dt -= use_s;
                inner.state.axes[0].vel = 0.0;
                inner.state.axes[1].vel = 0.0;
                if inner.state.hold_left_s <= 1e-12 {
                    inner.state.hold_left_s = 0.0;
                    if let Some(w) = inner.state.wait.take() {
                        let bit = if matches!(w, F::DecodedWait::Zf { .. }) {
                            3
                        } else {
                            4
                        };
                        inner.state.alarm_w2 |= 1 << bit;
                        self.halt_fifo_locked(inner, false);
                        return;
                    }
                }
                continue;
            }
            if inner.state.step_left_s > 0.0 {
                let use_s = dt.min(inner.state.step_left_s);
                let (vx, vy) = inner.state.step_vel;
                inner.state.axes[0].pos += vx * use_s;
                inner.state.axes[1].pos += vy * use_s;
                inner.state.axes[0].vel = vx;
                inner.state.axes[1].vel = vy;
                inner.state.step_left_s -= use_s;
                dt -= use_s;
                if inner.state.step_left_s <= 1e-12 {
                    let cps = self.counts_per_step();
                    if (cps - cps.round_ties_even()).abs() < 1e-9 {
                        inner.state.axes[0].pos = inner.state.axes[0].pos.round_ties_even();
                        inner.state.axes[1].pos = inner.state.axes[1].pos.round_ties_even();
                    }
                    inner.state.step_left_s = 0.0;
                }
                continue;
            }
            let Some((op, params, nb)) = inner.state.fifo.pop_front() else {
                inner.state.fifo_running = false;
                inner.state.lag_left_s = 0.0;
                if !self.cfg.pessimistic {
                    inner.state.laser = false;
                }
                inner.state.axes[0].vel = 0.0;
                inner.state.axes[1].vel = 0.0;
                inner.state.underruns += 1;
                if self.cfg.starvation_alarm
                    && inner.state.last_op != rslaser_protocol::Op::Mark as u16
                {
                    inner.state.alarm_w2 |=
                        1 << (rslaser_protocol::AlarmWord2Bit::FifoStarvation as u32);
                }
                return;
            };
            inner.state.fifo_bytes = inner.state.fifo_bytes.saturating_sub(nb);
            let fb = inner.state.fifo_bytes;
            if inner.state.min_fifo_bytes.is_none_or(|prev| fb < prev) {
                inner.state.min_fifo_bytes = Some(fb);
            }
            inner.state.history.push((op, params.clone()));
            inner.state.last_op = op;
            if op == rslaser_protocol::Op::Step as u16
                && params.len() >= 2
                && let Ok((dx, dy, _freq, duty, power)) = F::decode_step(&params)
            {
                let dur = (self.cfg.period_ms * 1e-3).max(1e-6);
                let k = self.counts_per_step();
                inner.state.laser =
                    duty != 0 && !(self.cfg.pessimistic && inner.state.pwm_off_latched);
                inner.state.laser_power = power;
                inner.state.step_vel = (dx as f64 * k / dur, dy as f64 * k / dur);
                inner.state.step_left_s = dur;
                inner.state.steps_since_mark += 1;
            } else if op == rslaser_protocol::Op::Mark as u16 {
                inner.state.marks += 1;
                inner.state.steps_since_mark = 0;
            } else if op == rslaser_protocol::Op::Wait as u16
                && params.len() >= 2
                && let Ok(w) = F::decode_wait(&params)
            {
                match w {
                    F::DecodedWait::Time { ms, .. } => {
                        inner.state.hold_left_s = ms as f64 / 1000.0;
                    }
                    other => {
                        if !Self::wait_ok(&inner.state, &other) {
                            let tmo = match other {
                                F::DecodedWait::Input { timeout_ms, .. }
                                | F::DecodedWait::Axis { timeout_ms, .. }
                                | F::DecodedWait::Zf { timeout_ms, .. } => timeout_ms.max(1),
                                F::DecodedWait::Time { .. } => 1,
                            };
                            inner.state.wait = Some(other);
                            inner.state.hold_left_s = tmo as f64 / 1000.0;
                        }
                    }
                }
            } else if op == 103 && params.len() >= 2 {
                inner.state.zf_height_um = params[1] as i32;
                inner.state.zf_state = 2;
            } else if op == 109 && params.len() >= 2 {
                inner.state.zf_height_um -= params[1] as i32;
                inner.state.zf_state = 2;
            } else if op == 108 && params.len() >= 3 {
                inner.state.zf_height_um = params[2] as i32;
                inner.state.zf_state = 2;
            } else if op == 104 {
                inner.state.zf_state = 3;
            } else if op == 105 {
                inner.state.zf_state = 4;
            } else if op == 3 && params.len() >= 5 {
                let a = (params[0] & 0xFF) as usize;
                if a < F::N_AXES {
                    inner.state.axes[a].pos = params[4] as i32 as f64;
                }
            } else if op == rslaser_protocol::Op::Sys as u16 && !params.is_empty() {
                self.sys_locked(inner, params[0], &params[1..], false);
            }
        }
    }

    fn edge_model_locked(&self, inner: &mut SimInner, prev: (f64, f64)) {
        let Some(ref sheet) = self.cfg.sheet else {
            return;
        };
        let cur = (inner.state.axes[0].pos, inner.state.axes[1].pos);
        let moving = inner.state.axes[0].busy() || inner.state.axes[1].busy();
        let Some(ref mut e) = inner.state.zf_edge else {
            return;
        };
        if e.found || !moving {
            if !moving && !e.found {
                e.start = None;
            }
            return;
        }
        let start = *e.start.get_or_insert(prev);
        let p = self.cfg.ppm;
        if sheet.contains(prev.0 / p, prev.1 / p) && !sheet.contains(cur.0 / p, cur.1 / p) {
            let (mut lo, mut hi) = (0.0f64, 1.0f64);
            for _ in 0..40 {
                let m = 0.5 * (lo + hi);
                let q = (prev.0 + (cur.0 - prev.0) * m, prev.1 + (cur.1 - prev.1) * m);
                if sheet.contains(q.0 / p, q.1 / p) {
                    lo = m;
                } else {
                    hi = m;
                }
            }
            let q = (
                prev.0 + (cur.0 - prev.0) * hi,
                prev.1 + (cur.1 - prev.1) * hi,
            );
            let dist_mm = ((q.0 - start.0).powi(2) + (q.1 - start.1).powi(2)).sqrt() / p;
            let samples = (dist_mm / e.out_speed.max(1e-6) / 0.00025).round_ties_even() as u32;
            e.found = true;
            inner.state.latch[0] = (q.0.round_ties_even() as i32) as u32;
            inner.state.latch[1] = (q.1.round_ties_even() as i32) as u32;
            inner.state.zf_regs.insert(15, samples);
            inner.state.zf_regs.insert(14, samples);
            inner.state.zf_regs.insert(2, 0x8000_0006);
        }
    }

    fn check_soft_limits_locked(&self, inner: &mut SimInner) {
        let mut trip = false;
        for (&a, &(lo, hi)) in &self.cfg.soft_limits {
            let ax = &mut inner.state.axes[a];
            let mm = ax.pos / self.cfg.ppm;
            let bit = if mm > hi {
                Some(rslaser_protocol::AxisAlarmBit::SoftPos as u32)
            } else if mm < lo {
                Some(rslaser_protocol::AxisAlarmBit::SoftNeg as u32)
            } else {
                None
            };
            if let Some(b) = bit
                && ((ax.alarm >> b) & 1) == 0
                && ax.mode != 2
            {
                ax.alarm |= 1 << b;
                trip = true;
            }
        }
        if trip {
            self.trip_locked(inner);
        }
    }
}

impl rslaser_supervisor::SimStepper for CardSimulator {
    fn step(&self, dt: f64) {
        self.advance(dt);
    }
}

impl Drop for CardSimulator {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Convenience helper creating a simulator pre-configured with an on-board follower model.
pub fn make_follower_card_simulator() -> Arc<CardSimulator> {
    let sim = CardSimulator::new(CardSimulatorConfig {
        onboard_zf: true,
        homed: true,
        ..CardSimulatorConfig::default()
    });
    sim.inner.lock().follower_model = Some(rslaser_devices::FollowerModel::default());
    sim
}
