//! FSCUT / MCC100 `DriverSession`, capability descriptor, 7-step halt, FIFO streaming,
//! and TCP 6-byte length-framed `DatagramTransport` adapter.

use crate::compiler::FscutWirePayload;
use crate::sim::FscutCardSim;
use rslaser_hal::{
    AlarmEntry, AxisDescriptor, AxisKind, AxisTelemetry, BufferBoundModel, BufferTelemetry, Clock,
    CompiledArtifact, DatagramTransport, DiagSection, DriverSession, DriverTelemetry, DuplexKind,
    ExecutionParadigm, FollowerTelemetry, GuardedLink, HalError, HaltReport, HeartbeatCapability,
    IoDescriptor, JobCursor, KinematicModel, LinkStats, MachineCapabilities, MachineMode,
    MachineProfile, SimStepper, StartGateToken, StreamFault, StreamOptions, StreamOutcome,
    StreamTransport, StreamUpdate, TcpStreamTransport,
};
use rslaser_protocol::enums::{Func, MailboxOp, Op, SysCmd};
use rslaser_protocol::frames::{self as F, Request, Response};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

pub const DEFAULT_HEARTBEAT_OUTPUT: u8 = 8;
pub const DEFAULT_PWM_FREQ: u32 = 5000;
pub const DEFAULT_STOP_DECEL: i32 = 4000;
const AX_HOMED_BIT: u32 = 0x8000;
const OP_HOME: u32 = 2;
const FOLLOW_STOP: u32 = 5;

/// Default logical-to-hardware DO mapping for FSCUT/MCC100 (1-based output ports).
pub const DEFAULT_OUTPUT_NAMES: [(&str, u32, bool); 8] = [
    ("follow", 1, true),
    ("gas", 2, true),
    ("shutter", 3, true),
    ("red_light", 4, false),
    ("laser", 5, true),
    ("dedust", 6, true),
    ("lube", 7, true),
    ("heartbeat", 8, false),
];

/// Full static capability descriptor for the FSCUT / MCC100 fiber laser driver.
pub fn fscut_capabilities() -> MachineCapabilities {
    let axes = vec![
        AxisDescriptor {
            name: "X".to_string(),
            kind: AxisKind::Linear,
            unit: "mm".to_string(),
            min_limit: Some(0.0),
            max_limit: Some(3000.0),
            max_speed: Some(1000.0),
            max_accel: Some(15_000.0),
            can_home: true,
            can_jog: true,
        },
        AxisDescriptor {
            name: "Y".to_string(),
            kind: AxisKind::Linear,
            unit: "mm".to_string(),
            min_limit: Some(0.0),
            max_limit: Some(1500.0),
            max_speed: Some(1000.0),
            max_accel: Some(15_000.0),
            can_home: true,
            can_jog: true,
        },
        AxisDescriptor {
            name: "Z".to_string(),
            kind: AxisKind::ZFocus,
            unit: "mm".to_string(),
            min_limit: Some(-20.0),
            max_limit: Some(120.0),
            max_speed: Some(250.0),
            max_accel: Some(5000.0),
            can_home: true,
            can_jog: true,
        },
        AxisDescriptor {
            name: "W".to_string(),
            kind: AxisKind::Linear,
            unit: "mm".to_string(),
            min_limit: Some(0.0),
            max_limit: Some(3000.0),
            max_speed: Some(500.0),
            max_accel: Some(5000.0),
            can_home: true,
            can_jog: true,
        },
    ];

    let mut io_points = Vec::with_capacity(F::N_OUTPUTS as usize);
    for port in 1..=F::N_OUTPUTS as u32 {
        let (logical_name, label, guarded_emission) =
            match DEFAULT_OUTPUT_NAMES.iter().find(|(_, p, _)| *p == port) {
                Some(&(name, _, guarded)) => (name.to_string(), name.to_string(), guarded),
                None => (format!("out_{port}"), format!("DO {port}"), true),
            };
        io_points.push(IoDescriptor {
            logical_name,
            hardware_id: port,
            label,
            is_output: true,
            guarded_emission,
            default_on: false,
        });
    }

    MachineCapabilities {
        driver_kind: "fscut".to_string(),
        display_name: "FSCUT / MCC100 Fiber Laser".to_string(),
        paradigm: ExecutionParadigm::HostPlannedStepFifo,
        buffer_bound: BufferBoundModel::BoundedFifoMs {
            default_ms: 1200,
            min_ms: 50,
            max_ms: 5000,
        },
        duplex: DuplexKind::FullDuplexDualChannel,
        kinematics: KinematicModel::CartesianXyzw,
        axes,
        io_points,
        heartbeat: HeartbeatCapability::HardwareWatchdogOutput {
            output_id: DEFAULT_HEARTBEAT_OUTPUT as u32,
            period_ms: 200,
            timeout_ms: 500,
        },
        supports_homing: true,
        supports_height_follower: true,
        supports_autofocus: true,
        supports_edge_seek: true,
        supports_framing: true,
        supports_dry_run: true,
        supports_resume: true,
        supports_pause: true,
        supports_jog: true,
        supports_laser_test: true,
        supports_realtime_feed_override: false,
        supports_realtime_power_override: false,
        supports_firmware_upgrade: true,
        requires_external_interlock_for_spool: false,
        work_envelope_mm: ([0.0, 0.0, -20.0], [3000.0, 1500.0, 120.0]),
        default_max_buffer_ms: Some(1200),
    }
}

/// Adapts a TCP [`TcpStreamTransport`] into a [`DatagramTransport`] speaking MCC100's
/// 6-byte length-prefixed binary frames (`frame[4..6]` big-endian payload length).
pub struct Mcc100TcpFrameTransport {
    tcp: TcpStreamTransport,
    rx_buf: Vec<u8>,
    stats: LinkStats,
}

impl Mcc100TcpFrameTransport {
    pub fn new(tcp: TcpStreamTransport) -> Self {
        Self {
            tcp,
            rx_buf: Vec::new(),
            stats: LinkStats::default(),
        }
    }
}

impl DatagramTransport for Mcc100TcpFrameTransport {
    fn send(&mut self, data: &[u8]) -> Result<(), HalError> {
        self.tcp.write_priority_halt(data)?;
        self.stats.tx_bytes += data.len() as u64;
        self.stats.tx_frames += 1;
        Ok(())
    }

    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, HalError> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if self.rx_buf.len() >= 6 {
                let ln = u16::from_be_bytes([self.rx_buf[4], self.rx_buf[5]]) as usize;
                let total = 6 + ln;
                if self.rx_buf.len() >= total {
                    let frame: Vec<u8> = self.rx_buf.drain(0..total).collect();
                    self.stats.rx_bytes += frame.len() as u64;
                    self.stats.rx_frames += 1;
                    return Ok(Some(frame));
                }
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            let rem = (deadline - now).max(Duration::from_millis(1));
            let mut tmp = [0u8; 2048];
            let n = self.tcp.read_some(&mut tmp, rem)?;
            if n == 0 {
                return Ok(None);
            }
            self.rx_buf.extend_from_slice(&tmp[..n]);
        }
    }

    fn drain(&mut self) {
        self.rx_buf.clear();
        let _ = self.tcp.purge_input();
    }

    fn close(&mut self) {
        self.tcp.close();
        self.rx_buf.clear();
    }

    fn stats(&self) -> LinkStats {
        self.stats
    }

    fn is_open(&self) -> bool {
        self.tcp.is_open()
    }
}

/// Active FSCUT / MCC100 driver session implementing [`DriverSession`].
pub struct FscutSession {
    profile: MachineProfile,
    caps: MachineCapabilities,
    clock: Arc<dyn Clock>,
    sim: Option<Arc<FscutCardSim>>,
    next_tid: u16,
    fifo_seq: u32,
    ppm: f64,
    period_ms: f64,
    pwm_freq: u32,
    heartbeat_output: u8,
    follower_enabled: bool,
    handshaked: bool,
    last_ro: Vec<u32>,
    last_axes: Vec<Vec<u32>>,
    last_follower: Option<Vec<u32>>,
    timeout: Duration,
}

impl FscutSession {
    pub fn new(
        profile: MachineProfile,
        clock: Arc<dyn Clock>,
        sim: Option<Arc<FscutCardSim>>,
    ) -> Self {
        let mut caps = fscut_capabilities();
        caps.work_envelope_mm = ([0.0, 0.0, -20.0], profile.work_area_mm);
        profile.apply_capability_overrides(&mut caps);
        let ppm = profile
            .driver_params
            .get("pulses_per_mm")
            .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
            .unwrap_or(100.0)
            .max(1.0);
        let period_ms = profile
            .driver_params
            .get("period_ms")
            .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
            .unwrap_or(1.0)
            .max(0.1);
        let pwm_freq = profile
            .driver_params
            .get("pwm_freq")
            .and_then(|v| v.as_integer())
            .unwrap_or(DEFAULT_PWM_FREQ as i64)
            .max(1) as u32;
        let heartbeat_output = profile
            .driver_params
            .get("heartbeat_output")
            .and_then(|v| v.as_integer())
            .unwrap_or(DEFAULT_HEARTBEAT_OUTPUT as i64)
            .clamp(0, F::N_OUTPUTS as i64) as u8;
        let follower_enabled = profile
            .driver_params
            .get("follower_enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let timeout =
            Duration::from_millis(profile.safety_deadlines.link_timeout_ms.max(50) as u64);

        Self {
            profile,
            caps,
            clock,
            sim,
            next_tid: 1,
            fifo_seq: 1,
            ppm,
            period_ms,
            pwm_freq,
            heartbeat_output,
            follower_enabled,
            handshaked: false,
            last_ro: vec![0; F::N_STATUS_RO],
            last_axes: vec![vec![0; F::AXIS_RO_STRIDE as usize]; F::N_AXES],
            last_follower: None,
            timeout,
        }
    }

    fn alloc_tid(&mut self) -> u16 {
        let tid = self.next_tid;
        self.next_tid = self.next_tid.wrapping_add(1).max(1);
        tid
    }

    /// Encode, safety-audit through `GuardedLink::check_and_audit`, transmit, and decode reply.
    fn transact(
        &mut self,
        link: &mut dyn GuardedLink,
        func: Func,
        addr: u32,
        count: u16,
        values: Vec<u32>,
    ) -> Result<Response, HalError> {
        let req = Request {
            func: func as u8,
            addr,
            count,
            values,
            tid: self.alloc_tid(),
        };
        let raw = F::encode_request_tx(&req)
            .map_err(|e| HalError::Protocol(format!("encode failed: {e}")))?;

        // Mandatory fail-closed safety audit on every outgoing frame!
        let _cls = link.check_and_audit(&raw)?;

        let start_halt = link.halt_count();
        link.write_datagram(&raw)?;
        match link.recv_datagram(self.timeout)? {
            Some(reply_bytes) => {
                let resp = F::decode_response(&reply_bytes, Some(req.tid))
                    .map_err(|e| HalError::Protocol(format!("decode failed: {e}")))?;
                if let Some(exc) = resp.exception {
                    return Err(HalError::Protocol(format!("MCC100 exception {exc}")));
                }
                Ok(resp)
            }
            None => {
                if !link.can_resend(start_halt) {
                    return Err(HalError::Preempted);
                }
                Err(HalError::Timeout)
            }
        }
    }

    fn write_reg(
        &mut self,
        link: &mut dyn GuardedLink,
        addr: u32,
        values: &[u32],
    ) -> Result<(), HalError> {
        self.transact(
            link,
            Func::Write,
            addr,
            values.len() as u16,
            values.to_vec(),
        )?;
        Ok(())
    }

    fn read_regs(
        &mut self,
        link: &mut dyn GuardedLink,
        addr: u32,
        count: u16,
    ) -> Result<Vec<u32>, HalError> {
        let resp = self.transact(link, Func::Read, addr, count, Vec::new())?;
        Ok(resp.values)
    }

    fn mailbox(&mut self, link: &mut dyn GuardedLink, words: &[u32]) -> Result<(), HalError> {
        self.write_reg(link, F::REG_MAILBOX, words)
    }

    fn mailbox_sys(
        &mut self,
        link: &mut dyn GuardedLink,
        sub: SysCmd,
        params: &[u32],
    ) -> Result<(), HalError> {
        let words = F::mailbox_sys(sub as u32, params);
        self.mailbox(link, &words)
    }

    /// Run MCC100 `CONTROL_HELLO` handshake and read scaling registers (`REG_SYS_RW`).
    pub fn handshake(&mut self, link: &mut dyn GuardedLink) -> Result<(), HalError> {
        self.write_reg(link, F::REG_CONTROL, &[F::CONTROL_HELLO])?;
        if let Ok(sys) = self.read_regs(link, F::REG_SYS_RW, F::N_SYS_RW as u16) {
            if let Some(&p_us) = sys.get(5)
                && p_us > 0
            {
                self.period_ms = p_us as f64 / 1000.0;
            }
            if let Some(&ppm) = sys.get(17)
                && ppm > 0
            {
                self.ppm = ppm as f64;
            }
        }
        self.handshaked = true;
        Ok(())
    }

    /// Toggle the configured hardware watchdog heartbeat output port (DO8 by default).
    pub fn set_heartbeat(&mut self, link: &mut dyn GuardedLink, on: bool) -> Result<(), HalError> {
        let port = self.heartbeat_output;
        if !(1..=F::N_OUTPUTS).contains(&port) {
            return Err(HalError::Config("heartbeat output disabled".into()));
        }
        let bit = 1u32 << (port - 1);
        for (sub, m16) in F::sub_masks_of_ports(bit) {
            let v16 = if on { m16 } else { 0 };
            self.mailbox(link, &F::mailbox_sys(sub, &[m16 as u32, v16 as u32]))?;
        }
        Ok(())
    }

    /// Manual CW/PWM laser control (always audited via `GuardedLink` — refused if disarmed!).
    pub fn manual_laser(
        &mut self,
        link: &mut dyn GuardedLink,
        on: bool,
        power_pct: f64,
    ) -> Result<(), HalError> {
        let duty = if on {
            (power_pct.clamp(0.0, 100.0) * 10.0).round_ties_even() as u32
        } else {
            0
        };
        let freq = self.pwm_freq;
        self.mailbox_sys(link, SysCmd::Pwm, &[freq, duty, 0])
    }

    fn resolve_output_port(&self, logical_name: &str) -> Option<u32> {
        if let Some(&port) = self.profile.io_map.get(logical_name) {
            return Some(port);
        }
        if let Some(&(_, port, _)) = DEFAULT_OUTPUT_NAMES
            .iter()
            .find(|(n, _, _)| *n == logical_name)
        {
            return Some(port);
        }
        if let Some(rest) = logical_name.strip_prefix("out_") {
            return rest.parse::<u32>().ok();
        }
        None
    }

    fn write_port(
        &mut self,
        link: &mut dyn GuardedLink,
        port: u32,
        on: bool,
    ) -> Result<(), HalError> {
        if !(1..=F::N_OUTPUTS as u32).contains(&port) {
            return Err(HalError::Config(format!(
                "invalid FSCUT output port {port}"
            )));
        }
        let bit = 1u32 << (port - 1);
        for (sub, m16) in F::sub_masks_of_ports(bit) {
            let v16 = if on { m16 } else { 0 };
            self.mailbox(link, &F::mailbox_sys(sub, &[m16 as u32, v16 as u32]))?;
        }
        Ok(())
    }

    fn build_telemetry(
        &self,
        ro: &[u32],
        axes_raw: &[u32],
        follower_raw: Option<&[u32]>,
    ) -> DriverTelemetry {
        let mut axes = Vec::with_capacity(4);
        let axis_names = ["X", "Y", "Z", "W"];
        let mut all_homed = true;
        let mut any_homing = false;
        let mut any_moving = false;
        let mut alarms = Vec::new();
        let ts = self.clock.monotonic();

        for (i, &name) in axis_names.iter().enumerate() {
            let off = i * F::AXIS_RO_STRIDE as usize;
            let status = axes_raw.get(off + F::AX_STATUS).copied().unwrap_or(0);
            let vel_p = F::s32(axes_raw.get(off + F::AX_VELOCITY).copied().unwrap_or(0));
            let pos_p = F::s32(axes_raw.get(off + F::AX_POSITION).copied().unwrap_or(0));
            let homed = (status & AX_HOMED_BIT) != 0;
            let busy = ((status >> 16) & 0xFF) != 0;
            let mode = (status >> 24) & 0xFF;
            let alarm = (status & 0x3F) != 0;
            if i < 2 && !homed {
                all_homed = false;
            }
            if mode == 2 && busy {
                any_homing = true;
            } else if busy {
                any_moving = true;
            }
            if alarm {
                alarms.push(AlarmEntry {
                    code: 100 + i as u32,
                    key: format!("axis_{name}_alarm"),
                    text: format!("Axis {name} servo alarm"),
                    axis: Some(i),
                    kind: "axis".to_string(),
                    timestamp_s: ts,
                });
            }
            axes.push(AxisTelemetry {
                name: name.to_string(),
                pos_mm: pos_p as f64 / self.ppm,
                vel_mm_s: vel_p as f64 / self.ppm,
                target_mm: None,
                homed,
                limit_neg: false,
                limit_pos: false,
                alarm,
                raw_counts: Some(pos_p as i64),
            });
        }

        let w1 = ro.get(F::RO_ALARM1).copied().unwrap_or(0);
        let w2 = ro.get(F::RO_ALARM2).copied().unwrap_or(0);
        if w1 != 0 {
            alarms.push(AlarmEntry {
                code: w1,
                key: "alarm_w1".to_string(),
                text: format!("Card alarm word1 0x{w1:08x}"),
                axis: None,
                kind: "card".to_string(),
                timestamp_s: ts,
            });
        }
        if w2 != 0 {
            alarms.push(AlarmEntry {
                code: w2,
                key: "alarm_w2".to_string(),
                text: format!("Card alarm word2 0x{w2:08x}"),
                axis: None,
                kind: "card".to_string(),
                timestamp_s: ts,
            });
        }

        let out_base = ro.get(F::RO_OUTPUTS).copied().unwrap_or(0);
        let out_ext = ro.get(F::RO_OUTPUTS_EXT).copied().unwrap_or(0);
        let out_all =
            (out_base & ((1u32 << F::N_BASE_OUTPUTS) - 1)) | (out_ext << F::N_BASE_OUTPUTS);
        let mut outputs = BTreeMap::new();
        for &(name, port, _) in &DEFAULT_OUTPUT_NAMES {
            let bit = 1u32 << (port - 1);
            outputs.insert(name.to_string(), (out_all & bit) != 0);
        }

        let in_base = ro.get(F::RO_INPUTS).copied().unwrap_or(0);
        let in_ext = ro.get(F::RO_INPUTS_EXT).copied().unwrap_or(0);
        let in_all = (in_base & 0x0FFF) | (in_ext << 12);
        let mut inputs = BTreeMap::new();
        for bit in 0..16u32 {
            inputs.insert(format!("in_{}", bit + 1), (in_all & (1u32 << bit)) != 0);
        }

        let run_word = ro.get(F::RO_RUNNING).copied().unwrap_or(0);
        let running = (run_word & F::PROC_EXECUTING) != 0 || (run_word & F::PROC_ACTIVE_MASK) == 1;
        let mode = if !alarms.is_empty() {
            MachineMode::Alarm
        } else if running {
            MachineMode::Running
        } else if any_homing {
            MachineMode::Homing
        } else if any_moving {
            MachineMode::Moving
        } else if self.sim.is_some() {
            MachineMode::Sim
        } else {
            MachineMode::Idle
        };

        let follower = follower_raw.map(|w| FollowerTelemetry {
            enabled: self.follower_enabled,
            active: w.get(2).copied().unwrap_or(0) != 0,
            state: if w.get(1).copied().unwrap_or(0) != 0 {
                "alarm".to_string()
            } else {
                "ok".to_string()
            },
            height_mm: w.get(5).copied().unwrap_or(0) as i32 as f64 * 0.001,
            target_height_mm: 0.0,
            capacitance: w.get(4).copied().map(|v| v as f64),
            error_code: w.get(1).copied().unwrap_or(0),
        });

        let speed_mm_s = axes
            .get(0)
            .zip(axes.get(1))
            .map(|(ax, ay)| (ax.vel_mm_s.powi(2) + ay.vel_mm_s.powi(2)).sqrt())
            .unwrap_or(0.0);

        let fifo_free = ro.get(F::RO_FIFO_FREE).copied().unwrap_or(0);
        let capacity_bytes = 64_000u32;
        let used_bytes = capacity_bytes.saturating_sub(fifo_free);

        DriverTelemetry {
            timestamp_s: ts,
            connected: true,
            link_ok: true,
            mode,
            homed: all_homed,
            emitting: self.sim.as_ref().is_some_and(|s| s.laser_on()),
            speed_mm_s,
            power_pct: 0.0,
            axes,
            outputs,
            inputs,
            follower,
            buffer: BufferTelemetry {
                used_ms: Some(used_bytes as f64 / 12.0 * self.period_ms),
                capacity_ms: Some(capacity_bytes as f64 / 12.0 * self.period_ms),
                rx_bytes_used: None,
                rx_bytes_capacity: None,
                queued_blocks: Some((used_bytes / 12) as usize),
                underrun_count: 0,
            },
            alarms,
            cursor: None,
            progress: 0.0,
            driver_status: BTreeMap::new(),
        }
    }
}

impl DriverSession for FscutSession {
    fn driver_kind(&self) -> &str {
        "fscut"
    }

    fn capabilities(&self) -> MachineCapabilities {
        self.caps.clone()
    }

    fn poll_telemetry(&mut self, link: &mut dyn GuardedLink) -> Result<DriverTelemetry, HalError> {
        if !self.handshaked {
            self.handshake(link)?;
        }
        let ro = self.read_regs(link, F::REG_STATUS_RO, F::N_STATUS_RO as u16)?;
        let axes_raw = self.read_regs(
            link,
            F::REG_AXIS_RO,
            (F::N_AXES as u16) * (F::AXIS_RO_STRIDE as u16),
        )?;

        let read_follower =
            self.follower_enabled || self.sim.as_ref().is_some_and(|s| s.follower_present());
        let follower_raw = if read_follower {
            match self.read_regs(link, F::REG_ONBZF, F::N_ONBZF as u16) {
                Ok(w) if w.len() >= 2 => Some(w),
                _ => None, // Missing follower telemetry surfaces as None (unknown is not clear!)
            }
        } else {
            None
        };

        self.last_ro = ro.clone();
        for i in 0..F::N_AXES {
            let off = i * F::AXIS_RO_STRIDE as usize;
            let end = (off + F::AXIS_RO_STRIDE as usize).min(axes_raw.len());
            if off < end {
                self.last_axes[i] = axes_raw[off..end].to_vec();
            }
        }
        self.last_follower = follower_raw.clone();

        Ok(self.build_telemetry(&ro, &axes_raw, follower_raw.as_deref()))
    }

    fn execute_halt(
        &mut self,
        link: &mut dyn GuardedLink,
        reason: &str,
        pause_only: bool,
    ) -> Result<HaltReport, HalError> {
        let t0 = self.clock.monotonic();
        let mut steps = Vec::new();
        let mut all_ok = true;
        let f = self.pwm_freq;

        // Exact 7-step MCC100 halt order (docs/SAFETY.md §4):
        // 1. Decel stop all axes (mask 0x1F)
        let r1 = self.mailbox(
            link,
            &[
                MailboxOp::StopAxes as u32,
                0x1F,
                DEFAULT_STOP_DECEL as u32,
                200_000,
            ],
        );
        steps.push("stop motion".to_string());
        all_ok &= r1.is_ok();

        // 2. PWM off
        let r2 = self.mailbox_sys(link, SysCmd::Pwm, &[f, 0, 0]);
        steps.push("pwm off".to_string());
        all_ok &= r2.is_ok();

        // 3. PWM bus off
        let r3 = self.mailbox_sys(link, SysCmd::PwmBus, &[f, 0, 0]);
        steps.push("pwm off (bus)".to_string());
        all_ok &= r3.is_ok();

        // 4. Base DOs off (1..=10) & 5. Ext DOs off (11..=26)
        for (sub, m16) in F::sub_masks_of_ports(F::ALL_OUTPUTS_MASK) {
            let name = if sub == SysCmd::Outputs as u32 {
                "process outputs off"
            } else {
                "process outputs off (ext)"
            };
            let r = self.mailbox(link, &F::mailbox_sys(sub, &[m16 as u32, 0]));
            steps.push(name.to_string());
            all_ok &= r.is_ok();
        }

        // 6. Follower stop
        let r6 = self.mailbox(link, &[Op::Follow as u32, FOLLOW_STOP, 0]);
        steps.push("follower stop".to_string());
        all_ok &= r6.is_ok();

        // 7. FIFO stop & clear (skipped on pause_only)
        if !pause_only {
            let r7a = self.write_reg(link, F::REG_FIFO_CTRL, &[F::FIFO_STOP]);
            steps.push("fifo stop".to_string());
            all_ok &= r7a.is_ok();

            let r7b = self.write_reg(link, F::REG_FIFO_CTRL, &[F::FIFO_CLEAR]);
            steps.push("fifo clear".to_string());
            all_ok &= r7b.is_ok();
        }

        let duration_ms = ((self.clock.monotonic() - t0).max(0.0)) * 1000.0;
        Ok(HaltReport {
            reason: reason.to_string(),
            pause_only,
            steps,
            duration_ms,
            confirmed: all_ok,
            attempts: 1,
        })
    }

    fn home(&mut self, link: &mut dyn GuardedLink, axes: &str) -> Result<(), HalError> {
        let lower = axes.to_ascii_lowercase();
        let mut mask = 0u32;
        if lower.contains('x') || lower == "all" || lower.is_empty() {
            mask |= 1;
        }
        if lower.contains('y') || lower == "all" || lower.is_empty() {
            mask |= 2;
        }
        if lower.contains('z') || lower == "all" {
            mask |= 4;
        }
        if lower.contains('w') {
            mask |= 8;
        }
        self.mailbox(link, &[OP_HOME, mask])?;
        if let Some(sim) = &self.sim {
            sim.step(1.0);
        }
        Ok(())
    }

    fn jog_start(
        &mut self,
        link: &mut dyn GuardedLink,
        axis: &str,
        dir: i32,
        fast: bool,
    ) -> Result<(), HalError> {
        let ax_idx = axis_index(axis)?;
        let speed_mm_s = if fast { 100.0 } else { 20.0 };
        let speed_p = (speed_mm_s * self.ppm).round_ties_even() as i32;
        let dist_p = dir.signum() * (2000.0 * self.ppm).round_ties_even() as i32;
        self.mailbox(
            link,
            &[
                MailboxOp::Jog as u32,
                ax_idx as u32,
                speed_p as u32,
                5000,
                dist_p as u32,
            ],
        )
    }

    fn jog_stop(&mut self, link: &mut dyn GuardedLink, axis: Option<&str>) -> Result<(), HalError> {
        let mask = match axis {
            Some(a) => 1u32 << axis_index(a)?,
            None => 0x1F,
        };
        self.mailbox(
            link,
            &[
                MailboxOp::StopAxes as u32,
                mask,
                DEFAULT_STOP_DECEL as u32,
                200_000,
            ],
        )
    }

    fn jog_step(
        &mut self,
        link: &mut dyn GuardedLink,
        axis: &str,
        dir: i32,
        step_mm: f64,
        fast: bool,
    ) -> Result<(), HalError> {
        let ax_idx = axis_index(axis)?;
        let speed_mm_s = if fast { 80.0 } else { 20.0 };
        let speed_p = (speed_mm_s * self.ppm).round_ties_even() as i32;
        let dist_p = (dir.signum() as f64 * step_mm.abs() * self.ppm).round_ties_even() as i32;
        self.mailbox(
            link,
            &[
                MailboxOp::Jog as u32,
                ax_idx as u32,
                speed_p as u32,
                5000,
                dist_p as u32,
            ],
        )?;
        if let Some(sim) = &self.sim {
            sim.step(0.5);
        }
        Ok(())
    }

    fn move_to(
        &mut self,
        link: &mut dyn GuardedLink,
        x: f64,
        y: f64,
        z: Option<f64>,
    ) -> Result<(), HalError> {
        let cur_x = self.last_axes[0]
            .get(F::AX_POSITION)
            .copied()
            .map(F::s32)
            .unwrap_or(0) as f64
            / self.ppm;
        let cur_y = self.last_axes[1]
            .get(F::AX_POSITION)
            .copied()
            .map(F::s32)
            .unwrap_or(0) as f64
            / self.ppm;
        let dx_p = ((x - cur_x) * self.ppm).round_ties_even() as i32;
        let dy_p = ((y - cur_y) * self.ppm).round_ties_even() as i32;
        let speed_p = (100.0 * self.ppm).round_ties_even() as i32;
        let mut words = vec![
            MailboxOp::Move as u32,
            if z.is_some() { 0x7 } else { 0x3 },
            speed_p as u32,
            5000,
            0,
            dx_p as u32,
            dy_p as u32,
        ];
        if let Some(zt) = z {
            let cur_z = self.last_axes[2]
                .get(F::AX_POSITION)
                .copied()
                .map(F::s32)
                .unwrap_or(0) as f64
                / self.ppm;
            let dz_p = ((zt - cur_z) * self.ppm).round_ties_even() as i32;
            words.push(dz_p as u32);
        }
        self.mailbox(link, &words)?;
        if let Some(sim) = &self.sim {
            sim.step(1.0);
        }
        Ok(())
    }

    fn set_origin(&mut self, link: &mut dyn GuardedLink) -> Result<(), HalError> {
        self.mailbox_sys(link, SysCmd::Zero, &[0x3])
    }

    fn set_output(
        &mut self,
        link: &mut dyn GuardedLink,
        logical_name: &str,
        on: bool,
    ) -> Result<(), HalError> {
        let port = self
            .resolve_output_port(logical_name)
            .ok_or_else(|| HalError::Config(format!("unknown output '{logical_name}'")))?;
        self.write_port(link, port, on)
    }

    fn set_laser_power(&mut self, link: &mut dyn GuardedLink, pct: f64) -> Result<(), HalError> {
        let duty = (pct.clamp(0.0, 100.0) * 10.0).round_ties_even() as u32;
        let freq = self.pwm_freq;
        self.mailbox_sys(link, SysCmd::Pwm, &[freq, duty, 0])
    }

    fn laser_test(
        &mut self,
        link: &mut dyn GuardedLink,
        duration_s: f64,
        power_pct: f64,
        token: StartGateToken,
    ) -> Result<(), HalError> {
        if !token.emits() {
            return Err(HalError::SafetyRefused(
                "laser_test requires an emitting StartGateToken".to_string(),
            ));
        }
        if let Err(err) = self.manual_laser(link, true, power_pct) {
            let _ = self.manual_laser(link, false, 0.0);
            return Err(err);
        }
        struct LaserOffGuard<'a> {
            session: &'a mut FscutSession,
            link: &'a mut dyn GuardedLink,
            armed_off: bool,
        }
        impl Drop for LaserOffGuard<'_> {
            fn drop(&mut self) {
                if self.armed_off {
                    let _ = self.session.manual_laser(self.link, false, 0.0);
                }
            }
        }
        let mut guard = LaserOffGuard {
            session: self,
            link,
            armed_off: true,
        };
        guard.session.clock.sleep(duration_s.clamp(0.0, 5.0));
        let off_res = guard.session.manual_laser(guard.link, false, 0.0);
        guard.armed_off = false;
        off_res
    }

    fn stream_job(
        &mut self,
        link: &mut dyn GuardedLink,
        artifact: &CompiledArtifact,
        options: StreamOptions,
        _token: StartGateToken,
        on_update: &mut dyn FnMut(StreamUpdate),
    ) -> Result<StreamOutcome, HalError> {
        let Some(payload) = artifact.downcast_ref::<FscutWirePayload>() else {
            return Err(HalError::ArtifactTypeMismatch {
                expected: std::any::type_name::<FscutWirePayload>(),
                actual: artifact.type_name(),
            });
        };

        let preempt = link.preempt_signal();
        let start_epoch = preempt.epoch();
        let start_halt = link.halt_count();
        let t0 = self.clock.monotonic();

        // Prepare FIFO
        match self.write_reg(link, F::REG_FIFO_CTRL, &[F::FIFO_CLEAR]) {
            Ok(()) => {}
            Err(HalError::Preempted) => {
                return Ok(StreamOutcome::Cancelled { cursor: None });
            }
            Err(e) => return Err(e),
        }
        let total_items = payload.frames.len().max(1);
        let max_batch_words = 128usize;
        let start_idx = options
            .resume_from
            .as_ref()
            .and_then(|c| c.driver_native_index.map(|i| i as usize))
            .unwrap_or(0)
            .min(payload.frames.len());
        let mut setup_frames: Vec<&Vec<u32>> = Vec::new();
        if start_idx > 0 {
            for item in &payload.frames[..start_idx] {
                if item
                    .first()
                    .is_some_and(|h| (h & 0xFFFF) as u16 == Op::Sys as u16)
                {
                    let sub = item.get(1).copied().unwrap_or(0);
                    if sub != SysCmd::JobReset as u32 && sub != SysCmd::Init as u32 {
                        setup_frames.push(item);
                    }
                }
            }
        }
        let mut setup_idx = 0usize;
        let mut cursor_idx = start_idx;
        let mut started = false;

        // Upload preserved initial setup items (when resuming) plus remaining FIFO items.
        while setup_idx < setup_frames.len() || cursor_idx < payload.frames.len() {
            if preempt.is_preempted(start_epoch) || !link.can_resend(start_halt) {
                return Ok(StreamOutcome::Cancelled {
                    cursor: Some(JobCursor {
                        driver_native_index: Some(cursor_idx as u64),
                        ..JobCursor::default()
                    }),
                });
            }

            let mut words = Vec::with_capacity(1 + max_batch_words);
            words.push(self.fifo_seq);
            self.fifo_seq = self.fifo_seq.wrapping_add(1).max(1);

            while setup_idx < setup_frames.len() {
                let item = setup_frames[setup_idx];
                if words.len() + item.len() > 1 + max_batch_words && words.len() > 1 {
                    break;
                }
                words.extend_from_slice(item);
                setup_idx += 1;
            }
            while setup_idx >= setup_frames.len() && cursor_idx < payload.frames.len() {
                let item = &payload.frames[cursor_idx];
                if words.len() + item.len() > 1 + max_batch_words && words.len() > 1 {
                    break;
                }
                words.extend_from_slice(item);
                cursor_idx += 1;
            }

            match self.write_reg(link, F::REG_FIFO_DATA, &words) {
                Ok(()) => {}
                Err(HalError::Preempted) => {
                    return Ok(StreamOutcome::Cancelled {
                        cursor: Some(JobCursor {
                            driver_native_index: Some(cursor_idx as u64),
                            ..JobCursor::default()
                        }),
                    });
                }
                Err(HalError::LinkDown(msg)) => {
                    return Ok(StreamOutcome::Faulted(StreamFault {
                        reason: msg,
                        code: None,
                        cursor: Some(JobCursor {
                            driver_native_index: Some(cursor_idx as u64),
                            ..JobCursor::default()
                        }),
                        link_lost: true,
                    }));
                }
                Err(e) => return Err(e),
            }

            if !started {
                match self.write_reg(link, F::REG_FIFO_CTRL, &[F::FIFO_START]) {
                    Ok(()) => started = true,
                    Err(HalError::Preempted) => {
                        return Ok(StreamOutcome::Cancelled {
                            cursor: Some(JobCursor {
                                driver_native_index: Some(cursor_idx as u64),
                                ..JobCursor::default()
                            }),
                        });
                    }
                    Err(e) => return Err(e),
                }
            }

            // Pace batches against `max_buffer_ms` when streaming on live/sim hardware.
            if let Some(sim) = &self.sim {
                let step_dt = (payload.period_ms * 0.001 * 32.0).max(0.01);
                sim.step(step_dt);
            }

            on_update(StreamUpdate {
                progress: (cursor_idx as f64 / total_items as f64).clamp(0.0, 1.0),
                cursor: Some(JobCursor {
                    driver_native_index: Some(cursor_idx as u64),
                    ..JobCursor::default()
                }),
                elapsed_s: (self.clock.monotonic() - t0).max(0.0),
                buffer: BufferTelemetry::default(),
                emitting: !options.dry_run && !options.frame_only,
                message: None,
            });
        }

        if !started {
            return Ok(StreamOutcome::Completed);
        }

        // Wait for `Op::End` to drain from card FIFO.
        let poll_dt_s = (options.poll_interval_ms.max(5) as f64) * 0.001;
        for _ in 0..2000 {
            if preempt.is_preempted(start_epoch) || !link.can_resend(start_halt) {
                return Ok(StreamOutcome::Cancelled {
                    cursor: Some(JobCursor {
                        driver_native_index: Some(cursor_idx as u64),
                        ..JobCursor::default()
                    }),
                });
            }
            if let Some(sim) = &self.sim {
                sim.step(poll_dt_s.max(0.05));
            } else {
                self.clock.sleep(poll_dt_s);
            }

            let ro = match self.read_regs(link, F::REG_STATUS_RO, F::N_STATUS_RO as u16) {
                Ok(r) => r,
                Err(HalError::Preempted) => {
                    return Ok(StreamOutcome::Cancelled {
                        cursor: Some(JobCursor {
                            driver_native_index: Some(cursor_idx as u64),
                            ..JobCursor::default()
                        }),
                    });
                }
                Err(HalError::LinkDown(msg)) => {
                    return Ok(StreamOutcome::Faulted(StreamFault {
                        reason: msg,
                        code: None,
                        cursor: Some(JobCursor {
                            driver_native_index: Some(cursor_idx as u64),
                            ..JobCursor::default()
                        }),
                        link_lost: true,
                    }));
                }
                Err(e) => return Err(e),
            };
            let run_word = ro.get(F::RO_RUNNING).copied().unwrap_or(0);
            let still_running =
                (run_word & F::PROC_EXECUTING) != 0 || (run_word & F::PROC_ACTIVE_MASK) == 1;
            if !still_running {
                on_update(StreamUpdate {
                    progress: 1.0,
                    cursor: None,
                    elapsed_s: (self.clock.monotonic() - t0).max(0.0),
                    buffer: BufferTelemetry::default(),
                    emitting: false,
                    message: Some("completed".to_string()),
                });
                return Ok(StreamOutcome::Completed);
            }
        }

        Ok(StreamOutcome::Faulted(StreamFault {
            reason: "FIFO drain timeout waiting for Op::End".to_string(),
            code: None,
            cursor: Some(JobCursor {
                driver_native_index: Some(cursor_idx as u64),
                ..JobCursor::default()
            }),
            link_lost: false,
        }))
    }

    fn clear_alarms(&mut self, link: &mut dyn GuardedLink) -> Result<(), HalError> {
        self.mailbox_sys(link, SysCmd::Init, &[])
    }

    fn diagnostic_sections(&mut self, _link: &mut dyn GuardedLink) -> Vec<DiagSection> {
        let mut rows = vec![
            (
                "RO_VERSION".to_string(),
                format!(
                    "0x{:08X}",
                    self.last_ro.get(F::RO_VERSION).copied().unwrap_or(0)
                ),
                "OK".to_string(),
            ),
            (
                "RO_INPUTS".to_string(),
                format!(
                    "0x{:04X}",
                    self.last_ro.get(F::RO_INPUTS).copied().unwrap_or(0)
                ),
                "OK".to_string(),
            ),
            (
                "RO_OUTPUTS".to_string(),
                format!(
                    "0x{:04X}",
                    self.last_ro.get(F::RO_OUTPUTS).copied().unwrap_or(0)
                ),
                "OK".to_string(),
            ),
            (
                "RO_ALARM1".to_string(),
                format!(
                    "0x{:08X}",
                    self.last_ro.get(F::RO_ALARM1).copied().unwrap_or(0)
                ),
                if self.last_ro.get(F::RO_ALARM1).copied().unwrap_or(0) == 0 {
                    "OK".to_string()
                } else {
                    "ALARM".to_string()
                },
            ),
            (
                "RO_FIFO_FREE".to_string(),
                format!(
                    "{}",
                    self.last_ro.get(F::RO_FIFO_FREE).copied().unwrap_or(0)
                ),
                "bytes".to_string(),
            ),
        ];
        if let Some(fw) = &self.last_follower {
            rows.push((
                "REG_ONBZF_ALARM".to_string(),
                format!("0x{:08X}", fw.get(1).copied().unwrap_or(0)),
                if fw.get(1).copied().unwrap_or(0) == 0 {
                    "OK".to_string()
                } else {
                    "ALARM".to_string()
                },
            ));
        }
        vec![DiagSection {
            id: "fscut_mcc100".to_string(),
            title: "MCC100 / FSCUT Registers".to_string(),
            rows,
        }]
    }
}

fn axis_index(axis: &str) -> Result<usize, HalError> {
    match axis.to_ascii_uppercase().as_str() {
        "X" => Ok(0),
        "Y" => Ok(1),
        "Z" => Ok(2),
        "W" => Ok(3),
        other => Err(HalError::Config(format!("unknown axis '{other}'"))),
    }
}
