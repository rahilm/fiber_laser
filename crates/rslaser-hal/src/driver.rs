//! Driver contracts, command classification (`Cmd`), move-only [`StartGateToken`],
//! telemetry snapshots, guarded link interface, and simulator backend hooks.

use crate::aux_bus::AuxRegisterBridge;
use crate::capabilities::MachineCapabilities;
use crate::clock::Clock;
use crate::ir::{CompiledArtifact, JobBackendCompiler, JobCursor};
use crate::profile::MachineProfile;
use crate::transport::{HalError, PreemptSignal, SealedTransport};
use bitflags::bitflags;
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

bitflags! {
    /// Outgoing command classes enforced by the safety supervisor guard.
    ///
    /// Bit assignments match `rslaser-machine::safety::Cmd` exactly so downstream crates
    /// can re-export `rslaser_hal::Cmd` directly.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct Cmd: u32 {
        const NONE     = 0;
        const READ     = 1;
        const HALT     = 2;
        const IO       = 4;
        const MOTION   = 8;
        const EMISSION = 16;
        const CONFIG   = 32;
    }
}

impl Cmd {
    pub fn label(self) -> String {
        let mut parts = Vec::new();
        if self.contains(Self::READ) {
            parts.push("READ");
        }
        if self.contains(Self::HALT) {
            parts.push("HALT");
        }
        if self.contains(Self::IO) {
            parts.push("IO");
        }
        if self.contains(Self::MOTION) {
            parts.push("MOTION");
        }
        if self.contains(Self::EMISSION) {
            parts.push("EMISSION");
        }
        if self.contains(Self::CONFIG) {
            parts.push("CONFIG");
        }
        if parts.is_empty() {
            "NONE".to_string()
        } else {
            parts.join("|")
        }
    }

    /// Fail-closed default classification for unknown or malformed outgoing commands.
    pub const fn fail_closed() -> Self {
        Self::EMISSION.union(Self::MOTION)
    }

    /// Convert a fallible classification result into a fail-closed [`Cmd`].
    pub fn or_fail_closed<E>(res: Result<Self, E>) -> Self {
        res.unwrap_or_else(|_| Self::fail_closed())
    }
}

/// Active alarm entry shared across HAL telemetry, `MachineApi`, and UI snapshots.
///
/// Exact field match with `rslaser-machine::api::AlarmEntry`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlarmEntry {
    pub code: u32,
    pub key: String,
    pub text: String,
    pub axis: Option<usize>,
    pub kind: String,
    pub timestamp_s: f64,
}

/// Move-only, unforgeable token required to call `DriverSession::stream_job` or `laser_test`.
///
/// Intentionally omits `Clone`, `Copy`, `Default`, and `Deserialize`.
#[derive(Debug)]
pub struct StartGateToken {
    generation: u64,
    emits: bool,
}

impl StartGateToken {
    /// Mint a token after `StartGate::verify(...)` approves a job start.
    pub fn mint_for_gate(generation: u64, emits: bool) -> Self {
        Self { generation, emits }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn emits(&self) -> bool {
        self.emits
    }
}

/// Protocol-specific fail-closed outgoing-command classifier checked by [`GuardedLink`].
pub trait DriverCommandClassifier: Send + Sync {
    fn driver_kind(&self) -> &str;

    /// Classify a raw outgoing frame or line. Unknown or malformed inputs MUST return
    /// at least `Cmd::EMISSION | Cmd::MOTION` (fail-closed).
    fn classify_raw(&self, raw_cmd: &[u8], guarded_outputs: &[u32]) -> Cmd;

    fn describe_raw(&self, raw_cmd: &[u8]) -> String {
        let preview_len = raw_cmd.len().min(16);
        let mut hex = String::with_capacity(preview_len * 3);
        for (i, b) in raw_cmd[..preview_len].iter().enumerate() {
            use std::fmt::Write as _;
            if i > 0 {
                hex.push(' ');
            }
            let _ = write!(hex, "{b:02X}");
        }
        if raw_cmd.len() > preview_len {
            format!("{} bytes [{hex} ...]", raw_cmd.len())
        } else {
            format!("{} bytes [{hex}]", raw_cmd.len())
        }
    }
}

/// High-level machine operating state reported in [`DriverTelemetry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineMode {
    #[default]
    Offline,
    Idle,
    Homing,
    Jogging,
    Moving,
    Running,
    Paused,
    Stopping,
    Alarm,
    Sim,
}

impl MachineMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Offline => "offline",
            Self::Idle => "idle",
            Self::Homing => "homing",
            Self::Jogging => "jogging",
            Self::Moving => "moving",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Stopping => "stopping",
            Self::Alarm => "alarm",
            Self::Sim => "sim",
        }
    }
}

/// Per-axis telemetry snapshot.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct AxisTelemetry {
    pub name: String,
    pub pos_mm: f64,
    pub vel_mm_s: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_mm: Option<f64>,
    pub homed: bool,
    pub limit_neg: bool,
    pub limit_pos: bool,
    pub alarm: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_counts: Option<i64>,
}

/// Capacitive or optical height-follower telemetry snapshot.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct FollowerTelemetry {
    pub enabled: bool,
    pub active: bool,
    pub state: String,
    pub height_mm: f64,
    pub target_height_mm: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacitance: Option<f64>,
    pub error_code: u32,
}

/// Motion queue / planner buffer occupancy snapshot.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct BufferTelemetry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rx_bytes_used: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rx_bytes_capacity: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_blocks: Option<usize>,
    pub underrun_count: u64,
}

/// Protocol-agnostic telemetry snapshot polled by the safety supervisor.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct DriverTelemetry {
    pub timestamp_s: f64,
    pub connected: bool,
    pub link_ok: bool,
    pub mode: MachineMode,
    pub homed: bool,
    pub emitting: bool,
    pub speed_mm_s: f64,
    pub power_pct: f64,
    pub axes: Vec<AxisTelemetry>,
    pub outputs: BTreeMap<String, bool>,
    pub inputs: BTreeMap<String, bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follower: Option<FollowerTelemetry>,
    pub buffer: BufferTelemetry,
    pub alarms: Vec<AlarmEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<JobCursor>,
    pub progress: f64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub driver_status: BTreeMap<String, serde_json::Value>,
}

/// Summary returned by `DriverSession::execute_halt`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct HaltReport {
    pub reason: String,
    pub pause_only: bool,
    pub steps: Vec<String>,
    pub duration_ms: f64,
    pub confirmed: bool,
    pub attempts: u32,
}

/// Generic diagnostic table section exported by drivers for reports and the UI.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DiagSection {
    pub id: String,
    pub title: String,
    /// `(label, value, status_or_note)` rows.
    pub rows: Vec<(String, String, String)>,
}

/// Safety-checked communication interface passed to [`DriverSession`] methods.
pub trait GuardedLink: Send {
    fn check_and_audit(&mut self, raw_cmd: &[u8]) -> Result<Cmd, HalError>;
    fn can_resend(&self, start_halt_count: u64) -> bool;
    fn halt_count(&self) -> u64;
    fn preempt_signal(&self) -> Arc<PreemptSignal>;

    fn write_datagram(&mut self, _data: &[u8]) -> Result<(), HalError> {
        Err(HalError::Unsupported("datagram write not supported".into()))
    }

    fn recv_datagram(&mut self, _timeout: Duration) -> Result<Option<Vec<u8>>, HalError> {
        Err(HalError::Unsupported("datagram recv not supported".into()))
    }

    fn write_stream_preemptible(
        &mut self,
        _data: &[u8],
        _max_chunk: usize,
    ) -> Result<usize, HalError> {
        Err(HalError::Unsupported("stream write not supported".into()))
    }

    fn read_stream_line(
        &mut self,
        _max_bytes: usize,
        _timeout: Duration,
    ) -> Result<Option<Vec<u8>>, HalError> {
        Err(HalError::Unsupported("stream read not supported".into()))
    }

    fn write_priority_halt(&mut self, _data: &[u8]) -> Result<(), HalError> {
        Err(HalError::Unsupported("priority halt not supported".into()))
    }
}

/// Options governing `DriverSession::stream_job`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamOptions {
    pub max_buffer_ms: u32,
    pub underrun_timeout_ms: u32,
    pub chunk_size_bytes: usize,
    pub dry_run: bool,
    pub frame_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_from: Option<JobCursor>,
    pub speed_override_pct: f64,
    pub power_override_pct: f64,
    pub poll_interval_ms: u64,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self {
            max_buffer_ms: 1200,
            underrun_timeout_ms: 40,
            chunk_size_bytes: 16,
            dry_run: false,
            frame_only: false,
            resume_from: None,
            speed_override_pct: 100.0,
            power_override_pct: 100.0,
            poll_interval_ms: 20,
        }
    }
}

/// Progress update emitted during `DriverSession::stream_job`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct StreamUpdate {
    pub progress: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<JobCursor>,
    pub elapsed_s: f64,
    pub buffer: BufferTelemetry,
    pub emitting: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Fault payload returned inside [`StreamOutcome::Faulted`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamFault {
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<JobCursor>,
    pub link_lost: bool,
}

/// Terminal outcome of `DriverSession::stream_job`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum StreamOutcome {
    Completed,
    Paused { cursor: JobCursor },
    Cancelled { cursor: Option<JobCursor> },
    Faulted(StreamFault),
}

/// Protocol-agnostic handle for an in-process deterministic machine simulator.
pub trait SimBackend: Send + Sync {
    fn as_any(&self) -> &dyn Any;
    fn step(&self, dt_s: f64);
    fn stop(&self);
}

/// Active driver session operating strictly through a supervisor-provided [`GuardedLink`].
pub trait DriverSession: Send {
    fn driver_kind(&self) -> &str;
    fn capabilities(&self) -> MachineCapabilities;

    fn poll_telemetry(&mut self, link: &mut dyn GuardedLink) -> Result<DriverTelemetry, HalError>;
    fn execute_halt(
        &mut self,
        link: &mut dyn GuardedLink,
        reason: &str,
        pause_only: bool,
    ) -> Result<HaltReport, HalError>;

    fn home(&mut self, link: &mut dyn GuardedLink, axes: &str) -> Result<(), HalError>;
    fn jog_start(
        &mut self,
        link: &mut dyn GuardedLink,
        axis: &str,
        dir: i32,
        fast: bool,
    ) -> Result<(), HalError>;
    fn jog_stop(&mut self, link: &mut dyn GuardedLink, axis: Option<&str>) -> Result<(), HalError>;
    fn jog_step(
        &mut self,
        link: &mut dyn GuardedLink,
        axis: &str,
        dir: i32,
        step_mm: f64,
        fast: bool,
    ) -> Result<(), HalError>;
    fn move_to(
        &mut self,
        link: &mut dyn GuardedLink,
        x: f64,
        y: f64,
        z: Option<f64>,
    ) -> Result<(), HalError>;
    fn set_origin(&mut self, link: &mut dyn GuardedLink) -> Result<(), HalError>;
    fn set_output(
        &mut self,
        link: &mut dyn GuardedLink,
        logical_name: &str,
        on: bool,
    ) -> Result<(), HalError>;
    fn set_laser_power(&mut self, link: &mut dyn GuardedLink, pct: f64) -> Result<(), HalError>;

    fn laser_test(
        &mut self,
        link: &mut dyn GuardedLink,
        duration_s: f64,
        power_pct: f64,
        token: StartGateToken,
    ) -> Result<(), HalError>;

    fn stream_job(
        &mut self,
        link: &mut dyn GuardedLink,
        artifact: &CompiledArtifact,
        options: StreamOptions,
        token: StartGateToken,
        on_update: &mut dyn FnMut(StreamUpdate),
    ) -> Result<StreamOutcome, HalError>;

    fn clear_alarms(&mut self, link: &mut dyn GuardedLink) -> Result<(), HalError>;

    fn diagnostic_sections(&mut self, _link: &mut dyn GuardedLink) -> Vec<DiagSection> {
        Vec::new()
    }

    fn aux_bridge(&mut self) -> Option<&mut dyn AuxRegisterBridge> {
        None
    }

    fn close(&mut self) {}
}

/// Top-level factory registered for each supported machine family (FSCUT, grblHAL, Ruida, Galvo, IPC).
pub trait MachineDriver: Send + Sync {
    fn kind(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    fn static_capabilities(&self) -> MachineCapabilities;
    fn compiler(&self) -> Arc<dyn JobBackendCompiler>;
    fn classifier(&self) -> Arc<dyn DriverCommandClassifier>;
    fn open(
        &self,
        profile: &MachineProfile,
        clock: Arc<dyn Clock>,
        sim: Option<Arc<dyn SimBackend>>,
    ) -> Result<(Box<dyn DriverSession>, SealedTransport), HalError>;
    fn create_simulator(&self, profile: &MachineProfile) -> Option<Arc<dyn SimBackend>>;
}
