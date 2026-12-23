//! Machine capability descriptors, execution paradigms, buffer models, and kinematics.

use crate::transport::DuplexKind;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

/// High-level motion execution semantics exposed to `StartGate`, `Preflight`, and UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionParadigm {
    /// Mode A: host-planned micro-step FIFO (e.g., FSCUT/MCC100).
    HostPlannedStepFifo,
    /// Mode B: controller-planned G-code lookahead (e.g., grblHAL, FluidNC).
    ControllerPlannedGcode,
    /// Mode C: binary framed job spool with OOB control channel (e.g., Ruida, Trocen).
    FramedJobSpool,
    /// Mode D: F-theta corrected 2D/3D galvo DAC scan list.
    GalvoScanList,
}

/// How queued motion is bounded on link loss.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "model", rename_all = "snake_case")]
pub enum BufferBoundModel {
    BoundedFifoMs {
        default_ms: u32,
        min_ms: u32,
        max_ms: u32,
    },
    PlannerLookaheadCap {
        default_ms: u32,
        rx_bytes: usize,
    },
    AutonomousSpool {
        warning: Cow<'static, str>,
    },
    ScanListChunk {
        max_vectors_per_chunk: usize,
        max_chunk_ms: u32,
    },
}

/// Physical axis classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AxisKind {
    Linear,
    Rotary,
    ZFocus,
    GalvoMirror,
    Conveyor,
}

/// Descriptor for a single logical machine axis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AxisDescriptor {
    pub name: String,
    pub kind: AxisKind,
    pub unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_limit: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_limit: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_speed: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_accel: Option<f64>,
    pub can_home: bool,
    pub can_jog: bool,
}

/// Descriptor for a logical input or output mapped to a hardware channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IoDescriptor {
    pub logical_name: String,
    pub hardware_id: u32,
    pub label: String,
    pub is_output: bool,
    pub guarded_emission: bool,
    pub default_on: bool,
}

/// Kinematic layout of the machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum KinematicModel {
    CartesianXy,
    CartesianXyz,
    CartesianXyzw,
    RotaryChuck {
        chuck_axis: String,
        diameter_mm: f64,
    },
    Galvo2d {
        field_mm: (f64, f64),
        focal_length_mm: f64,
    },
    Galvo3d {
        field_mm: (f64, f64),
        z_range_mm: f64,
        focal_length_mm: f64,
    },
}

/// Watchdog / heartbeat mechanism supported by a machine or external relay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HeartbeatCapability {
    None,
    HardwareWatchdogOutput {
        output_id: u32,
        period_ms: u32,
        timeout_ms: u32,
    },
    ProtocolKeepalive {
        interval_ms: u32,
        timeout_ms: u32,
    },
    ExternalRelay {
        binding_id: String,
        timeout_ms: u32,
    },
}

/// Full capability snapshot reported by a [`crate::driver::MachineDriver`] or live session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MachineCapabilities {
    pub driver_kind: String,
    pub display_name: String,
    pub paradigm: ExecutionParadigm,
    pub buffer_bound: BufferBoundModel,
    pub duplex: DuplexKind,
    pub kinematics: KinematicModel,
    pub axes: Vec<AxisDescriptor>,
    pub io_points: Vec<IoDescriptor>,
    pub heartbeat: HeartbeatCapability,
    pub supports_homing: bool,
    pub supports_height_follower: bool,
    pub supports_autofocus: bool,
    pub supports_edge_seek: bool,
    pub supports_framing: bool,
    pub supports_dry_run: bool,
    pub supports_resume: bool,
    pub supports_pause: bool,
    pub supports_jog: bool,
    pub supports_laser_test: bool,
    pub supports_realtime_feed_override: bool,
    pub supports_realtime_power_override: bool,
    pub supports_firmware_upgrade: bool,
    pub requires_external_interlock_for_spool: bool,
    pub work_envelope_mm: ([f64; 3], [f64; 3]),
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_max_buffer_ms: Option<u32>,
}

impl MachineCapabilities {
    pub fn is_autonomous_spool(&self) -> bool {
        matches!(self.buffer_bound, BufferBoundModel::AutonomousSpool { .. })
    }

    pub fn axis(&self, name: &str) -> Option<&AxisDescriptor> {
        self.axes.iter().find(|a| a.name.eq_ignore_ascii_case(name))
    }

    pub fn output(&self, logical_name: &str) -> Option<&IoDescriptor> {
        self.io_points
            .iter()
            .find(|io| io.is_output && io.logical_name == logical_name)
    }
}
