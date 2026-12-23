//! Pluggable `rslaser-hal` driver for `grblHAL` / `FluidNC` / G-code laser controllers.
//!
//! Supports `serial://` (RS-232 / USB-CDC), `tcp://`, and deterministic `sim://`
//! byte-stream transports with fail-closed command classification, `$32=1` laser-mode
//! handshake verification, 128-byte character-counting + `PlannerLookaheadCap` streaming,
//! and half-duplex preemptive emergency halt (`0x18` + `M5 S0`).

pub mod classifier;
pub mod compiler;
pub mod protocol;
pub mod session;
pub mod simulator;

pub use classifier::GrblHalClassifier;
pub use compiler::{GrblCompiledLine, GrblCompiledProgram, GrblHalCompiler};
pub use protocol::{
    GRBL_DEFAULT_MAX_S, GRBL_DEFAULT_PLANNER_BLOCKS, GRBL_DEFAULT_RX_BYTES,
    GRBL_PREEMPT_CHUNK_BYTES, GrblResponse, GrblState, GrblStatusReport, RT_CYCLE_START,
    RT_FEED_HOLD, RT_JOG_CANCEL, RT_SOFT_RESET, RT_STATUS_QUERY, alarm_entry_from_code,
    arc_extent_2d, arc_sweep_rad, error_description, parse_gcode_words, parse_response_line,
    parse_status_report, sanitize_gcode_line_bytes, sha256_hex, strip_gcode_comments,
};
pub use session::GrblHalSession;
pub use simulator::{GrblHalSimulator, GrblSimSnapshot};

use parking_lot::Mutex;
use rslaser_hal::transport::SerialStreamTransport;
use rslaser_hal::{
    AxisDescriptor, AxisKind, BufferBoundModel, Clock, DriverCommandClassifier, DriverSession,
    DuplexKind, EndpointUri, ExecutionParadigm, HalError, HeartbeatCapability, IoDescriptor,
    JobBackendCompiler, KinematicModel, MachineCapabilities, MachineDriver, MachineProfile,
    SealedTransport, SimBackend, SimStreamPair, TcpStreamTransport,
};
use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

/// Pluggable [`MachineDriver`] factory for `grblHAL` / `FluidNC` G-code laser controllers.
#[derive(Debug, Default, Clone, Copy)]
pub struct GrblHalDriver;

impl GrblHalDriver {
    pub const fn new() -> Self {
        Self
    }
}

impl MachineDriver for GrblHalDriver {
    fn kind(&self) -> &'static str {
        "grblhal"
    }

    fn display_name(&self) -> &'static str {
        "grblHAL / FluidNC G-code Laser Controller"
    }

    fn static_capabilities(&self) -> MachineCapabilities {
        MachineCapabilities {
            driver_kind: "grblhal".to_string(),
            display_name: self.display_name().to_string(),
            paradigm: ExecutionParadigm::ControllerPlannedGcode,
            buffer_bound: BufferBoundModel::PlannerLookaheadCap {
                default_ms: 250,
                rx_bytes: GRBL_DEFAULT_RX_BYTES,
            },
            duplex: DuplexKind::HalfDuplexSinglePort,
            kinematics: KinematicModel::CartesianXyz,
            axes: vec![
                AxisDescriptor {
                    name: "X".to_string(),
                    kind: AxisKind::Linear,
                    unit: "mm".to_string(),
                    min_limit: Some(0.0),
                    max_limit: Some(600.0),
                    max_speed: Some(100.0),
                    max_accel: Some(500.0),
                    can_home: true,
                    can_jog: true,
                },
                AxisDescriptor {
                    name: "Y".to_string(),
                    kind: AxisKind::Linear,
                    unit: "mm".to_string(),
                    min_limit: Some(0.0),
                    max_limit: Some(400.0),
                    max_speed: Some(100.0),
                    max_accel: Some(500.0),
                    can_home: true,
                    can_jog: true,
                },
                AxisDescriptor {
                    name: "Z".to_string(),
                    kind: AxisKind::Linear,
                    unit: "mm".to_string(),
                    min_limit: Some(0.0),
                    max_limit: Some(80.0),
                    max_speed: Some(16.67),
                    max_accel: Some(200.0),
                    can_home: true,
                    can_jog: true,
                },
            ],
            io_points: vec![
                IoDescriptor {
                    logical_name: "laser_gate".to_string(),
                    hardware_id: 1,
                    label: "Guarded Laser Gate (P1)".to_string(),
                    is_output: true,
                    guarded_emission: true,
                    default_on: false,
                },
                IoDescriptor {
                    logical_name: "aux_guarded".to_string(),
                    hardware_id: 2,
                    label: "Guarded Aux Output (P2)".to_string(),
                    is_output: true,
                    guarded_emission: true,
                    default_on: false,
                },
                IoDescriptor {
                    logical_name: "coolant".to_string(),
                    hardware_id: 7,
                    label: "Mist Coolant (M7/M9)".to_string(),
                    is_output: true,
                    guarded_emission: false,
                    default_on: false,
                },
                IoDescriptor {
                    logical_name: "air_assist".to_string(),
                    hardware_id: 8,
                    label: "Air Assist (M8/M9)".to_string(),
                    is_output: true,
                    guarded_emission: false,
                    default_on: false,
                },
            ],
            heartbeat: HeartbeatCapability::ProtocolKeepalive {
                interval_ms: 100,
                timeout_ms: 500,
            },
            supports_homing: true,
            supports_height_follower: false,
            supports_autofocus: false,
            supports_edge_seek: false,
            supports_framing: true,
            supports_dry_run: true,
            supports_resume: true,
            supports_pause: true,
            supports_jog: true,
            supports_laser_test: true,
            supports_realtime_feed_override: true,
            supports_realtime_power_override: true,
            supports_firmware_upgrade: false,
            requires_external_interlock_for_spool: false,
            work_envelope_mm: ([0.0, 0.0, 0.0], [600.0, 400.0, 80.0]),
            default_max_buffer_ms: Some(250),
        }
    }

    fn compiler(&self) -> Arc<dyn JobBackendCompiler> {
        Arc::new(GrblHalCompiler::new())
    }

    fn classifier(&self) -> Arc<dyn DriverCommandClassifier> {
        Arc::new(GrblHalClassifier::new())
    }

    fn open(
        &self,
        profile: &MachineProfile,
        clock: Arc<dyn Clock>,
        sim: Option<Arc<dyn SimBackend>>,
    ) -> Result<(Box<dyn DriverSession>, SealedTransport), HalError> {
        let timeout =
            Duration::from_millis(u64::from(profile.safety_deadlines.link_timeout_ms.max(100)));
        let mut caps = self.static_capabilities();

        match &profile.endpoint {
            EndpointUri::Serial { .. } => {
                let transport = SerialStreamTransport::open_endpoint(&profile.endpoint, timeout)?;
                let sealed =
                    SealedTransport::from_stream(profile.endpoint.clone(), Box::new(transport));
                caps.duplex = sealed.duplex_kind();
                let session = GrblHalSession::new(profile.clone(), caps, clock, None);
                Ok((Box::new(session), sealed))
            }
            EndpointUri::Tcp { host, port } => {
                let transport =
                    TcpStreamTransport::open_with_clock(host, *port, timeout, Arc::clone(&clock))?;
                let sealed =
                    SealedTransport::from_stream(profile.endpoint.clone(), Box::new(transport));
                caps.duplex = sealed.duplex_kind();
                let session = GrblHalSession::new(profile.clone(), caps, clock, None);
                Ok((Box::new(session), sealed))
            }
            EndpointUri::Sim { .. } => {
                let (host, dev) = SimStreamPair::new(Arc::clone(&clock));
                let inner_sim: Arc<dyn SimBackend> = if let Some(existing) = sim {
                    let typed = existing
                        .as_any()
                        .downcast_ref::<GrblHalSimulator>()
                        .ok_or_else(|| {
                            HalError::Config(
                                "provided SimBackend is not a GrblHalSimulator".to_string(),
                            )
                        })?;
                    typed.attach_transport(dev, Arc::clone(&clock));
                    existing
                } else {
                    GrblHalSimulator::new(dev, Arc::clone(&clock), profile)
                };
                let bg_sim: Arc<dyn SimBackend> = if !clock.is_virtual() {
                    BgTicker::spawn(inner_sim, Duration::from_millis(2))
                } else {
                    inner_sim
                };
                let sealed = SealedTransport::from_stream(profile.endpoint.clone(), Box::new(host));
                caps.duplex = sealed.duplex_kind();
                let session = GrblHalSession::new(profile.clone(), caps, clock, Some(bg_sim));
                Ok((Box::new(session), sealed))
            }
            other => Err(HalError::InvalidUri(format!(
                "grblhal driver supports serial://, tcp://, or sim:// endpoints, got '{other}'"
            ))),
        }
    }

    fn create_simulator(&self, profile: &MachineProfile) -> Option<Arc<dyn SimBackend>> {
        Some(Arc::new(GrblHalSimulator::new_detached(profile)))
    }
}

struct BgTicker {
    sim: Arc<dyn SimBackend>,
    stop: Arc<AtomicBool>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl BgTicker {
    fn spawn(sim: Arc<dyn SimBackend>, tick: Duration) -> Arc<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let sim_bg = Arc::clone(&sim);
        let stop_bg = Arc::clone(&stop);
        let dt_s = tick.as_secs_f64().max(0.001);
        let handle = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Acquire) {
                sim_bg.step(dt_s);
                std::thread::sleep(tick);
            }
        });
        Arc::new(Self {
            sim,
            stop,
            handle: Mutex::new(Some(handle)),
        })
    }
}

impl SimBackend for BgTicker {
    fn as_any(&self) -> &dyn Any {
        self.sim.as_any()
    }

    fn step(&self, dt_s: f64) {
        self.sim.step(dt_s);
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.lock().take() {
            let _ = h.join();
        }
        self.sim.stop();
    }
}

impl Drop for BgTicker {
    fn drop(&mut self) {
        self.stop();
    }
}
