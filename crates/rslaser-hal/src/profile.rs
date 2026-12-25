//! Persistent multi-machine profile configuration with TOML and JSON round-trip helpers.

use crate::aux_bus::AuxDeviceBinding;
use crate::capabilities::{
    AxisDescriptor, AxisKind, BufferBoundModel, ExecutionParadigm, HeartbeatCapability,
    IoDescriptor, KinematicModel, MachineCapabilities,
};
use crate::endpoint::EndpointUri;
use crate::transport::{DuplexKind, HalError};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::BTreeMap;

/// Physical laser source classification associated with a [`MachineProfile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LaserSourceKind {
    #[default]
    Fiber,
    Co2,
    Diode,
    UvMopa,
}

impl LaserSourceKind {
    pub const ALL: [Self; 4] = [Self::Fiber, Self::Co2, Self::Diode, Self::UvMopa];

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Fiber => "fiber",
            Self::Co2 => "co2",
            Self::Diode => "diode",
            Self::UvMopa => "uv_mopa",
        }
    }

    pub const fn label(&self) -> &'static str {
        match self {
            Self::Fiber => "Fiber",
            Self::Co2 => "CO2",
            Self::Diode => "Diode",
            Self::UvMopa => "UV / MOPA",
        }
    }

    pub fn parse(s: &str) -> Self {
        let norm = s.trim().to_ascii_lowercase();
        match norm.as_str() {
            "fiber" => Self::Fiber,
            "co2" | "co₂" => Self::Co2,
            "diode" | "blue_diode" => Self::Diode,
            "uv_mopa" | "uvmopa" | "uv" | "mopa" | "uv / mopa" | "uv/mopa" => Self::UvMopa,
            _ if norm.contains("co2") => Self::Co2,
            _ if norm.contains("diode") => Self::Diode,
            _ if norm.contains("uv") || norm.contains("mopa") => Self::UvMopa,
            _ => Self::Fiber,
        }
    }
}

/// Timing and safety policy deadlines bound to a [`MachineProfile`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafetyDeadlines {
    pub poll_interval_ms: u32,
    pub link_timeout_ms: u32,
    pub halt_step_timeout_ms: u32,
    pub halt_retry_interval_ms: u32,
    pub heartbeat_interval_ms: u32,
    pub heartbeat_timeout_ms: u32,
    pub max_buffer_ms: u32,
    pub interlock_debounce_ms: u32,
    pub require_homed: bool,
    pub require_hardware_watchdog: bool,
}

impl Default for SafetyDeadlines {
    fn default() -> Self {
        Self {
            poll_interval_ms: 50,
            link_timeout_ms: 500,
            halt_step_timeout_ms: 40,
            halt_retry_interval_ms: 500,
            heartbeat_interval_ms: 100,
            heartbeat_timeout_ms: 500,
            max_buffer_ms: 1200,
            interlock_debounce_ms: 50,
            require_homed: true,
            require_hardware_watchdog: false,
        }
    }
}

/// Logical-to-hardware interlock signal binding persisted inside a [`MachineProfile`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct InterlockBinding {
    pub name: String,
    pub source: String,
    pub active_low: bool,
    pub latching: bool,
    #[serde(default)]
    pub description: String,
}

/// Complete persistent machine definition consumed by `MachineRegistry`, drivers, and `StartGate`.
///
/// Field ordering keeps scalars before sub-tables and arrays-of-tables so TOML output is always
/// valid without requiring wrapper sections.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MachineProfile {
    pub id: String,
    pub name: String,
    pub driver_kind: String,
    pub work_area_mm: [f64; 3],
    #[serde(default)]
    pub guarded_outputs: Vec<u32>,
    pub endpoint: EndpointUri,
    pub kinematics: KinematicModel,
    #[serde(default)]
    pub safety_deadlines: SafetyDeadlines,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub io_map: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "toml::map::Map::is_empty")]
    pub driver_params: toml::map::Map<String, toml::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interlock_bindings: Vec<InterlockBinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aux_devices: Vec<AuxDeviceBinding>,
}

/// Static capability descriptor for a Ruida CO2 framed-spool laser controller.
pub fn ruida_static_capabilities() -> MachineCapabilities {
    MachineCapabilities {
        driver_kind: "ruida".to_string(),
        display_name: "Ruida CO2 Framed-Spool Laser".to_string(),
        paradigm: ExecutionParadigm::FramedJobSpool,
        buffer_bound: BufferBoundModel::AutonomousSpool {
            warning: Cow::Borrowed(
                "Autonomous spool continues running on link loss; external hardware interlock relay required.",
            ),
        },
        duplex: DuplexKind::FullDuplexDualChannel,
        kinematics: KinematicModel::CartesianXyz,
        axes: vec![
            AxisDescriptor {
                name: "X".to_string(),
                kind: AxisKind::Linear,
                unit: "mm".to_string(),
                min_limit: Some(0.0),
                max_limit: Some(900.0),
                max_speed: Some(500.0),
                max_accel: Some(8000.0),
                can_home: true,
                can_jog: true,
            },
            AxisDescriptor {
                name: "Y".to_string(),
                kind: AxisKind::Linear,
                unit: "mm".to_string(),
                min_limit: Some(0.0),
                max_limit: Some(600.0),
                max_speed: Some(500.0),
                max_accel: Some(8000.0),
                can_home: true,
                can_jog: true,
            },
            AxisDescriptor {
                name: "Z".to_string(),
                kind: AxisKind::Linear,
                unit: "mm".to_string(),
                min_limit: Some(0.0),
                max_limit: Some(200.0),
                max_speed: Some(50.0),
                max_accel: Some(1000.0),
                can_home: true,
                can_jog: true,
            },
        ],
        io_points: vec![
            IoDescriptor {
                logical_name: "air_assist".to_string(),
                hardware_id: 1,
                label: "Air Assist".to_string(),
                is_output: true,
                guarded_emission: false,
                default_on: false,
            },
            IoDescriptor {
                logical_name: "exhaust".to_string(),
                hardware_id: 2,
                label: "Exhaust Blower".to_string(),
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
        supports_realtime_feed_override: false,
        supports_realtime_power_override: false,
        supports_firmware_upgrade: false,
        requires_external_interlock_for_spool: true,
        work_envelope_mm: ([0.0, 0.0, 0.0], [900.0, 600.0, 200.0]),
        default_max_buffer_ms: None,
    }
}

/// Static capability descriptor for a 2D F-theta galvo scan-head laser controller.
pub fn galvo_static_capabilities() -> MachineCapabilities {
    MachineCapabilities {
        driver_kind: "galvo".to_string(),
        display_name: "2D Galvo Scan-Head Laser".to_string(),
        paradigm: ExecutionParadigm::GalvoScanList,
        buffer_bound: BufferBoundModel::ScanListChunk {
            max_vectors_per_chunk: 512,
            max_chunk_ms: 100,
        },
        duplex: DuplexKind::FullDuplexDualChannel,
        kinematics: KinematicModel::Galvo2d {
            field_mm: (110.0, 110.0),
            focal_length_mm: 163.0,
        },
        axes: vec![
            AxisDescriptor {
                name: "X".to_string(),
                kind: AxisKind::GalvoMirror,
                unit: "mm".to_string(),
                min_limit: Some(0.0),
                max_limit: Some(110.0),
                max_speed: Some(7000.0),
                max_accel: None,
                can_home: false,
                can_jog: false,
            },
            AxisDescriptor {
                name: "Y".to_string(),
                kind: AxisKind::GalvoMirror,
                unit: "mm".to_string(),
                min_limit: Some(0.0),
                max_limit: Some(110.0),
                max_speed: Some(7000.0),
                max_accel: None,
                can_home: false,
                can_jog: false,
            },
        ],
        io_points: vec![
            IoDescriptor {
                logical_name: "red_dot".to_string(),
                hardware_id: 1,
                label: "Red-Dot Framing Guide".to_string(),
                is_output: true,
                guarded_emission: false,
                default_on: false,
            },
            IoDescriptor {
                logical_name: "ir_gate".to_string(),
                hardware_id: 2,
                label: "IR Emission Gate".to_string(),
                is_output: true,
                guarded_emission: true,
                default_on: false,
            },
            IoDescriptor {
                logical_name: "mo_enable".to_string(),
                hardware_id: 3,
                label: "Master Oscillator Enable".to_string(),
                is_output: true,
                guarded_emission: true,
                default_on: false,
            },
            IoDescriptor {
                logical_name: "pa_enable".to_string(),
                hardware_id: 4,
                label: "Power Amplifier Enable".to_string(),
                is_output: true,
                guarded_emission: true,
                default_on: false,
            },
        ],
        heartbeat: HeartbeatCapability::ProtocolKeepalive {
            interval_ms: 100,
            timeout_ms: 500,
        },
        supports_homing: false,
        supports_height_follower: false,
        supports_autofocus: false,
        supports_edge_seek: false,
        supports_framing: true,
        supports_dry_run: true,
        supports_resume: true,
        supports_pause: true,
        supports_jog: false,
        supports_laser_test: true,
        supports_realtime_feed_override: false,
        supports_realtime_power_override: false,
        supports_firmware_upgrade: false,
        requires_external_interlock_for_spool: false,
        work_envelope_mm: ([0.0, 0.0, 0.0], [110.0, 110.0, 0.0]),
        default_max_buffer_ms: Some(100),
    }
}

impl MachineProfile {
    /// Default profile for a fiber-laser FSCUT / MCC100 sheet cutter over UDP.
    pub fn fscut_default(
        id: impl Into<String>,
        name: impl Into<String>,
        host: impl Into<String>,
        port: u16,
    ) -> Self {
        let mut io_map = BTreeMap::new();
        io_map.insert("follow".to_string(), 1);
        io_map.insert("gas".to_string(), 2);
        io_map.insert("shutter".to_string(), 3);
        io_map.insert("red_light".to_string(), 4);
        io_map.insert("laser".to_string(), 5);
        io_map.insert("dedust".to_string(), 6);
        io_map.insert("lube".to_string(), 7);

        let mut driver_params = toml::map::Map::new();
        driver_params.insert("heartbeat_output".to_string(), toml::Value::Integer(8));
        driver_params.insert("step_fifo_mode".to_string(), toml::Value::Boolean(true));
        driver_params.insert(
            "laser_source".to_string(),
            toml::Value::String("fiber".to_string()),
        );
        driver_params.insert("rated_power_w".to_string(), toml::Value::Float(1500.0));

        Self {
            id: id.into(),
            name: name.into(),
            driver_kind: "fscut".to_string(),
            work_area_mm: [3000.0, 1500.0, 120.0],
            guarded_outputs: (1..=26).filter(|&p| p != 8).collect(),
            endpoint: EndpointUri::Udp {
                host: host.into(),
                port,
                local_port: None,
            },
            kinematics: KinematicModel::CartesianXyzw,
            safety_deadlines: SafetyDeadlines {
                require_hardware_watchdog: true,
                ..SafetyDeadlines::default()
            },
            io_map,
            driver_params,
            interlock_bindings: vec![InterlockBinding {
                name: "estop".to_string(),
                source: "card:in:1".to_string(),
                active_low: true,
                latching: true,
                description: "Hardware emergency stop loop".to_string(),
            }],
            aux_devices: Vec::new(),
        }
    }

    /// Default profile for a grblHAL / FluidNC G-code gantry laser controller.
    pub fn grblhal_default(
        id: impl Into<String>,
        name: impl Into<String>,
        endpoint: EndpointUri,
    ) -> Self {
        let mut io_map = BTreeMap::new();
        io_map.insert("air_assist".to_string(), 8);
        io_map.insert("coolant".to_string(), 7);

        let mut driver_params = toml::map::Map::new();
        driver_params.insert("laser_mode_s32".to_string(), toml::Value::Boolean(true));
        driver_params.insert("rx_buffer_bytes".to_string(), toml::Value::Integer(128));
        driver_params.insert("max_s_value".to_string(), toml::Value::Float(1000.0));
        driver_params.insert(
            "laser_source".to_string(),
            toml::Value::String("diode".to_string()),
        );
        driver_params.insert("rated_power_w".to_string(), toml::Value::Float(20.0));

        Self {
            id: id.into(),
            name: name.into(),
            driver_kind: "grblhal".to_string(),
            work_area_mm: [600.0, 400.0, 80.0],
            guarded_outputs: vec![1, 2],
            endpoint,
            kinematics: KinematicModel::CartesianXyz,
            safety_deadlines: SafetyDeadlines {
                halt_step_timeout_ms: 20,
                max_buffer_ms: 250,
                ..SafetyDeadlines::default()
            },
            io_map,
            driver_params,
            interlock_bindings: vec![InterlockBinding {
                name: "door".to_string(),
                source: "grbl:pin:D".to_string(),
                active_low: false,
                latching: true,
                description: "Enclosure safety door switch".to_string(),
            }],
            aux_devices: Vec::new(),
        }
    }

    /// Default profile for a Ruida CO2 framed-spool laser controller over UDP.
    pub fn ruida_default(
        id: impl Into<String>,
        name: impl Into<String>,
        host: impl Into<String>,
        port: u16,
    ) -> Self {
        let mut io_map = BTreeMap::new();
        io_map.insert("air_assist".to_string(), 1);
        io_map.insert("exhaust".to_string(), 2);

        let mut driver_params = toml::map::Map::new();
        driver_params.insert("reply_port".to_string(), toml::Value::Integer(40200));
        driver_params.insert("autonomous_spool".to_string(), toml::Value::Boolean(true));
        driver_params.insert(
            "laser_source".to_string(),
            toml::Value::String("co2".to_string()),
        );
        driver_params.insert("rated_power_w".to_string(), toml::Value::Float(100.0));

        Self {
            id: id.into(),
            name: name.into(),
            driver_kind: "ruida".to_string(),
            work_area_mm: [900.0, 600.0, 200.0],
            guarded_outputs: vec![1, 2],
            endpoint: EndpointUri::Udp {
                host: host.into(),
                port,
                local_port: Some(40200),
            },
            kinematics: KinematicModel::CartesianXyz,
            safety_deadlines: SafetyDeadlines {
                require_hardware_watchdog: true,
                ..SafetyDeadlines::default()
            },
            io_map,
            driver_params,
            interlock_bindings: vec![InterlockBinding {
                name: "chiller_ok".to_string(),
                source: "ruida:wp1".to_string(),
                active_low: false,
                latching: true,
                description: "Water protection flow interlock".to_string(),
            }],
            aux_devices: Vec::new(),
        }
    }

    /// Default profile for a 2D fiber/MOPA galvo scan-head controller.
    pub fn galvo_default(
        id: impl Into<String>,
        name: impl Into<String>,
        endpoint: EndpointUri,
    ) -> Self {
        let mut io_map = BTreeMap::new();
        io_map.insert("red_dot".to_string(), 1);
        io_map.insert("ir_gate".to_string(), 2);
        io_map.insert("mo_enable".to_string(), 3);
        io_map.insert("pa_enable".to_string(), 4);

        let mut driver_params = toml::map::Map::new();
        driver_params.insert("q_switch_khz".to_string(), toml::Value::Float(30.0));
        driver_params.insert("dac_bits".to_string(), toml::Value::Integer(16));
        driver_params.insert(
            "laser_source".to_string(),
            toml::Value::String("uv_mopa".to_string()),
        );
        driver_params.insert("rated_power_w".to_string(), toml::Value::Float(30.0));

        Self {
            id: id.into(),
            name: name.into(),
            driver_kind: "galvo".to_string(),
            work_area_mm: [110.0, 110.0, 0.0],
            guarded_outputs: vec![2, 3, 4],
            endpoint,
            kinematics: KinematicModel::Galvo2d {
                field_mm: (110.0, 110.0),
                focal_length_mm: 163.0,
            },
            safety_deadlines: SafetyDeadlines {
                require_homed: false,
                max_buffer_ms: 100,
                ..SafetyDeadlines::default()
            },
            io_map,
            driver_params,
            interlock_bindings: vec![InterlockBinding {
                name: "laser_enclosure".to_string(),
                source: "galvo:in:0".to_string(),
                active_low: true,
                latching: true,
                description: "Class 1 enclosure interlock".to_string(),
            }],
            aux_devices: Vec::new(),
        }
    }

    fn param_bool(&self, key: &str) -> Option<bool> {
        match self.driver_params.get(key)? {
            toml::Value::Boolean(b) => Some(*b),
            toml::Value::Integer(i) => Some(*i != 0),
            toml::Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => Some(true),
                "0" | "false" | "no" | "off" => Some(false),
                _ => None,
            },
            _ => None,
        }
    }

    fn param_f64(&self, key: &str) -> Option<f64> {
        let v = match self.driver_params.get(key)? {
            toml::Value::Float(f) => *f,
            toml::Value::Integer(i) => *i as f64,
            toml::Value::String(s) => s.trim().parse::<f64>().ok()?,
            _ => return None,
        };
        v.is_finite().then_some(v)
    }

    pub fn laser_source(&self) -> LaserSourceKind {
        if let Some(raw) = self
            .driver_params
            .get("laser_source")
            .and_then(|v| v.as_str())
        {
            return LaserSourceKind::parse(raw);
        }
        match self.driver_kind.trim().to_ascii_lowercase().as_str() {
            "grblhal" => LaserSourceKind::Diode,
            "ruida" => LaserSourceKind::Co2,
            "galvo" => LaserSourceKind::UvMopa,
            _ => LaserSourceKind::Fiber,
        }
    }

    pub fn set_laser_source(&mut self, kind: LaserSourceKind) {
        self.driver_params.insert(
            "laser_source".to_string(),
            toml::Value::String(kind.as_str().to_string()),
        );
    }

    pub fn rated_power_w(&self) -> f64 {
        if let Some(w) = self.param_f64("rated_power_w").filter(|&w| w > 0.0) {
            return w;
        }
        match self.driver_kind.trim().to_ascii_lowercase().as_str() {
            "fscut" => 1500.0,
            "grblhal" => 20.0,
            "ruida" => 100.0,
            "galvo" => 30.0,
            _ => match self.laser_source() {
                LaserSourceKind::Fiber => 1500.0,
                LaserSourceKind::Co2 => 100.0,
                LaserSourceKind::Diode => 20.0,
                LaserSourceKind::UvMopa => 30.0,
            },
        }
    }

    pub fn set_rated_power_w(&mut self, watts: f64) {
        if watts.is_finite() && watts >= 0.0 {
            self.driver_params
                .insert("rated_power_w".to_string(), toml::Value::Float(watts));
        }
    }

    pub fn has_height_follower(&self) -> bool {
        self.param_bool("has_height_follower")
            .unwrap_or_else(|| self.driver_kind.eq_ignore_ascii_case("fscut"))
    }

    pub fn set_has_height_follower(&mut self, v: bool) {
        self.driver_params
            .insert("has_height_follower".to_string(), toml::Value::Boolean(v));
    }

    pub fn has_autofocus(&self) -> bool {
        self.param_bool("has_autofocus")
            .unwrap_or_else(|| self.driver_kind.eq_ignore_ascii_case("fscut"))
    }

    pub fn set_has_autofocus(&mut self, v: bool) {
        self.driver_params
            .insert("has_autofocus".to_string(), toml::Value::Boolean(v));
    }

    pub fn has_edge_seek(&self) -> bool {
        self.param_bool("has_edge_seek")
            .unwrap_or_else(|| self.driver_kind.eq_ignore_ascii_case("fscut"))
    }

    pub fn set_has_edge_seek(&mut self, v: bool) {
        self.driver_params
            .insert("has_edge_seek".to_string(), toml::Value::Boolean(v));
    }

    pub fn has_assist_gas(&self) -> bool {
        self.param_bool("has_assist_gas")
            .unwrap_or_else(|| !self.driver_kind.eq_ignore_ascii_case("galvo"))
    }

    pub fn set_has_assist_gas(&mut self, v: bool) {
        self.driver_params
            .insert("has_assist_gas".to_string(), toml::Value::Boolean(v));
    }

    pub fn has_z_axis(&self) -> bool {
        if matches!(
            self.kinematics,
            KinematicModel::CartesianXy | KinematicModel::Galvo2d { .. }
        ) {
            return false;
        }
        if self.param_bool("has_z_axis") == Some(false) {
            return false;
        }
        true
    }

    pub fn set_has_z_axis(&mut self, v: bool) {
        self.driver_params
            .insert("has_z_axis".to_string(), toml::Value::Boolean(v));
    }

    pub fn driver_badge(&self) -> &'static str {
        match self.driver_kind.trim().to_ascii_lowercase().as_str() {
            "fscut" => "FSCUT",
            "grblhal" => "grblHAL",
            "ruida" => "Ruida",
            "galvo" => "Galvo",
            _ => "Custom",
        }
    }

    /// Apply uniform [`MachineProfile`] overrides (`display_name`, `kinematics`, `work_envelope_mm`,
    /// per-axis `max_limit` and Z/W filtering, plus height-follower / autofocus / edge-seek flags)
    /// onto a driver [`MachineCapabilities`] descriptor.
    pub fn apply_capability_overrides(&self, caps: &mut MachineCapabilities) {
        if !self.name.trim().is_empty() {
            caps.display_name = self.name.clone();
        }
        caps.kinematics = self.kinematics.clone();
        caps.work_envelope_mm.1 = self.work_area_mm;

        let has_z = self.has_z_axis();
        if !has_z {
            caps.work_envelope_mm.0[2] = 0.0;
            caps.axes
                .retain(|a| !a.name.eq_ignore_ascii_case("Z") && !a.name.eq_ignore_ascii_case("W"));
        } else if matches!(self.kinematics, KinematicModel::CartesianXyz) {
            caps.axes.retain(|a| !a.name.eq_ignore_ascii_case("W"));
        }

        for (idx, name) in ["X", "Y", "Z"].iter().enumerate() {
            if let Some(axis) = caps
                .axes
                .iter_mut()
                .find(|a| a.name.eq_ignore_ascii_case(name))
            {
                axis.max_limit = Some(self.work_area_mm[idx]);
            }
        }
        if let Some(w_axis) = caps
            .axes
            .iter_mut()
            .find(|a| a.name.eq_ignore_ascii_case("W"))
        {
            w_axis.max_limit = Some(self.work_area_mm[0].max(self.work_area_mm[1]));
        }

        caps.supports_height_follower = self.has_height_follower();
        caps.supports_autofocus = self.has_autofocus();
        caps.supports_edge_seek = self.has_edge_seek();
    }

    /// Fallback capability synthesis directly from this [`MachineProfile`] (used by protocol-free
    /// `DemoController` and custom profile kinds).
    pub fn default_capabilities(&self) -> MachineCapabilities {
        let mut caps = match self.driver_kind.trim().to_ascii_lowercase().as_str() {
            "ruida" => ruida_static_capabilities(),
            "galvo" => galvo_static_capabilities(),
            "grblhal" => MachineCapabilities {
                driver_kind: "grblhal".to_string(),
                display_name: "grblHAL / FluidNC G-code Laser Controller".to_string(),
                paradigm: ExecutionParadigm::ControllerPlannedGcode,
                buffer_bound: BufferBoundModel::PlannerLookaheadCap {
                    default_ms: self.safety_deadlines.max_buffer_ms.max(20),
                    rx_bytes: 128,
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
            },
            other => {
                let is_fscut = other == "fscut";
                MachineCapabilities {
                    driver_kind: self.driver_kind.clone(),
                    display_name: self.name.clone(),
                    paradigm: ExecutionParadigm::HostPlannedStepFifo,
                    buffer_bound: BufferBoundModel::BoundedFifoMs {
                        default_ms: 1200,
                        min_ms: 50,
                        max_ms: 5000,
                    },
                    duplex: DuplexKind::FullDuplexDualChannel,
                    kinematics: self.kinematics.clone(),
                    axes: vec![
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
                    ],
                    io_points: self
                        .io_map
                        .iter()
                        .map(|(name, &port)| IoDescriptor {
                            logical_name: name.clone(),
                            hardware_id: port,
                            label: name.clone(),
                            is_output: true,
                            guarded_emission: self.guarded_outputs.contains(&port),
                            default_on: false,
                        })
                        .collect(),
                    heartbeat: if is_fscut {
                        HeartbeatCapability::HardwareWatchdogOutput {
                            output_id: 8,
                            period_ms: 200,
                            timeout_ms: 500,
                        }
                    } else {
                        HeartbeatCapability::None
                    },
                    supports_homing: true,
                    supports_height_follower: is_fscut,
                    supports_autofocus: is_fscut,
                    supports_edge_seek: is_fscut,
                    supports_framing: true,
                    supports_dry_run: true,
                    supports_resume: true,
                    supports_pause: true,
                    supports_jog: true,
                    supports_laser_test: true,
                    supports_realtime_feed_override: false,
                    supports_realtime_power_override: false,
                    supports_firmware_upgrade: is_fscut,
                    requires_external_interlock_for_spool: false,
                    work_envelope_mm: (
                        [0.0, 0.0, if is_fscut { -20.0 } else { 0.0 }],
                        self.work_area_mm,
                    ),
                    default_max_buffer_ms: Some(1200),
                }
            }
        };
        self.apply_capability_overrides(&mut caps);
        caps
    }

    pub fn to_toml_string(&self) -> Result<String, HalError> {
        toml::to_string_pretty(self)
            .map_err(|e| HalError::Config(format!("failed to serialize profile as TOML: {e}")))
    }

    pub fn from_toml_str(raw: &str) -> Result<Self, HalError> {
        toml::from_str(raw)
            .map_err(|e| HalError::Config(format!("failed to parse profile TOML: {e}")))
    }

    pub fn to_json_string(&self) -> Result<String, HalError> {
        serde_json::to_string_pretty(self)
            .map_err(|e| HalError::Config(format!("failed to serialize profile as JSON: {e}")))
    }

    pub fn from_json_str(raw: &str) -> Result<Self, HalError> {
        serde_json::from_str(raw)
            .map_err(|e| HalError::Config(format!("failed to parse profile JSON: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn laser_source_kind_helpers_and_profile_ergonomic_accessors() {
        assert_eq!(LaserSourceKind::ALL.len(), 4);
        assert_eq!(LaserSourceKind::Fiber.as_str(), "fiber");
        assert_eq!(LaserSourceKind::Fiber.label(), "Fiber");
        assert_eq!(LaserSourceKind::Co2.as_str(), "co2");
        assert_eq!(LaserSourceKind::Co2.label(), "CO2");
        assert_eq!(LaserSourceKind::Diode.as_str(), "diode");
        assert_eq!(LaserSourceKind::Diode.label(), "Diode");
        assert_eq!(LaserSourceKind::UvMopa.as_str(), "uv_mopa");
        assert_eq!(LaserSourceKind::UvMopa.label(), "UV / MOPA");
        assert_eq!(LaserSourceKind::parse("UV / MOPA"), LaserSourceKind::UvMopa);
        assert_eq!(LaserSourceKind::parse("co2"), LaserSourceKind::Co2);
        assert_eq!(LaserSourceKind::parse("diode"), LaserSourceKind::Diode);
        assert_eq!(LaserSourceKind::parse("fiber"), LaserSourceKind::Fiber);

        let fscut = MachineProfile::fscut_default("f", "Fiber", "10.1.1.168", 502);
        assert_eq!(fscut.work_area_mm, [3000.0, 1500.0, 120.0]);
        assert_eq!(fscut.laser_source(), LaserSourceKind::Fiber);
        assert_eq!(fscut.rated_power_w(), 1500.0);
        assert!(fscut.has_height_follower());
        assert!(fscut.has_autofocus());
        assert!(fscut.has_edge_seek());
        assert!(fscut.has_assist_gas());
        assert!(fscut.has_z_axis());
        assert_eq!(fscut.driver_badge(), "FSCUT");

        let mut grbl = MachineProfile::grblhal_default(
            "g",
            "Bench",
            EndpointUri::serial_8n1("/dev/ttyUSB0", 115_200),
        );
        assert_eq!(grbl.laser_source(), LaserSourceKind::Diode);
        assert_eq!(grbl.rated_power_w(), 20.0);
        assert!(!grbl.has_height_follower());
        assert!(!grbl.has_autofocus());
        assert!(!grbl.has_edge_seek());
        assert!(grbl.has_assist_gas());
        assert!(grbl.has_z_axis());
        assert_eq!(grbl.driver_badge(), "grblHAL");

        grbl.set_laser_source(LaserSourceKind::Co2);
        grbl.set_rated_power_w(60.0);
        grbl.set_has_assist_gas(false);
        grbl.set_has_z_axis(false);
        let round = MachineProfile::from_toml_str(&grbl.to_toml_string().unwrap()).unwrap();
        assert_eq!(round.laser_source(), LaserSourceKind::Co2);
        assert_eq!(round.rated_power_w(), 60.0);
        assert!(!round.has_assist_gas());
        assert!(!round.has_z_axis());

        let ruida = MachineProfile::ruida_default("r", "CO2", "192.168.1.50", 50200);
        assert_eq!(ruida.laser_source(), LaserSourceKind::Co2);
        assert_eq!(ruida.rated_power_w(), 100.0);
        assert_eq!(ruida.driver_badge(), "Ruida");

        let galvo = MachineProfile::galvo_default(
            "glv",
            "MOPA",
            EndpointUri::Sim {
                instance_id: "glv0".into(),
            },
        );
        assert_eq!(galvo.laser_source(), LaserSourceKind::UvMopa);
        assert_eq!(galvo.rated_power_w(), 30.0);
        assert!(!galvo.has_assist_gas());
        assert!(!galvo.has_z_axis());
        assert_eq!(galvo.driver_badge(), "Galvo");
    }
}
