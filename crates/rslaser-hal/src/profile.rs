//! Persistent multi-machine profile configuration with TOML and JSON round-trip helpers.

use crate::aux_bus::AuxDeviceBinding;
use crate::capabilities::KinematicModel;
use crate::endpoint::EndpointUri;
use crate::transport::HalError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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

        Self {
            id: id.into(),
            name: name.into(),
            driver_kind: "fscut".to_string(),
            work_area_mm: [1500.0, 3000.0, 120.0],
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
