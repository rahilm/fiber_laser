//! Typed `MachineApi` interface and `ArcSwap`-friendly `MachineState` snapshot.
//! Mirrors `rebuild/rslaser/machine/api.py`.

use crate::events::EventBus;
use crate::jobphase::JobPhase;
use crate::preflight::{Action as PreflightAction, PreflightReport};
use crate::safety::SafetyStatus;
use rslaser_model::Document;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

pub const OUTPUTS: [&str; 7] = [
    "follow",
    "gas",
    "shutter",
    "red_light",
    "laser",
    "dedust",
    "lube",
];

pub const START_POSITION_TOL_MM: f64 = 0.05;

pub const PLUGIN_PRIVILEGED: [&str; 5] = [
    "arm",
    "reset_fault",
    "operator_action",
    "configure_safety",
    "heartbeat_hold",
];

/// Callback deciding whether a plugin source (`"plugin:<name>"`) may run a privileged action.
pub type PluginPolicy = Arc<dyn Fn(&str, &str, &str) -> Option<String> + Send + Sync>;

pub use rslaser_hal::{
    AlarmEntry, EndpointUri, KinematicModel, LaserSourceKind, MachineCapabilities, MachineProfile,
};

/// `ArcSwap`-friendly machine state snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MachineState {
    pub connected: bool,
    pub homed: bool,
    pub mode: String,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: f64,
    pub speed: f64,
    pub ftc: String,
    pub laser: String,
    pub outputs: BTreeMap<String, bool>,
    pub gas_type: i32,
    pub laser_power_pct: f64,
    pub alarms: Vec<AlarmEntry>,
    pub progress: f64,
    pub job_index: i64,
    pub safety: String,
    pub armed: bool,
    pub fault: String,
    pub link_ok: bool,
    #[serde(default)]
    pub elapsed_s: f64,
    #[serde(default)]
    pub eta_s: f64,
    #[serde(default)]
    pub total_time_s: f64,
    #[serde(default)]
    pub current_contour: usize,
    #[serde(default)]
    pub total_contours: usize,
    #[serde(default)]
    pub is_rapid: bool,
}

impl Default for MachineState {
    fn default() -> Self {
        let mut outputs = BTreeMap::new();
        for name in OUTPUTS {
            outputs.insert(name.to_string(), false);
        }
        Self {
            connected: false,
            homed: false,
            mode: "offline".to_string(),
            x: 0.0,
            y: 0.0,
            z: 0.0,
            w: 0.0,
            speed: 0.0,
            ftc: "offline".to_string(),
            laser: "offline".to_string(),
            outputs,
            gas_type: 0,
            laser_power_pct: 10.0,
            alarms: Vec::new(),
            progress: 0.0,
            job_index: -1,
            safety: "offline".to_string(),
            armed: false,
            fault: String::new(),
            link_ok: false,
            elapsed_s: 0.0,
            eta_s: 0.0,
            total_time_s: 0.0,
            current_contour: 0,
            total_contours: 0,
            is_rapid: false,
        }
    }
}

/// Specification passed to [`MachineApi::start_job`].
#[derive(Debug, Clone)]
pub struct JobSpec {
    pub mode: String,
    pub dry_run: bool,
    pub selected_only: bool,
    pub bounds: Option<(f64, f64, f64, f64)>,
    pub cut_bounds: Option<(f64, f64, f64, f64)>,
    pub start_mm: (f64, f64),
    pub points: Vec<(f64, f64)>,
    pub speed_mm_s: f64,
    pub document: Option<Document>,
}

/// Shared metadata/hooks helper type alias.
pub type ControllerShared = Arc<dyn MachineApi>;

/// Complete machine-control interface implemented by `UiController`, `DemoController`,
/// and `PluginControllerView`.
pub trait MachineApi: Send + Sync {
    fn events(&self) -> &EventBus;
    fn active_alarms(&self) -> Vec<AlarmEntry>;
    fn laser_enabled(&self) -> bool;
    fn require_homed(&self) -> bool;
    fn last_preflight(&self) -> Option<PreflightReport>;
    fn start_position_tol_mm(&self) -> f64 {
        START_POSITION_TOL_MM
    }

    // Connection & state
    fn connect(&self, host: Option<&str>, port: Option<u16>) -> bool;
    fn connect_profile(&self, profile: &MachineProfile) -> bool {
        match &profile.endpoint {
            EndpointUri::Udp { host, port, .. } | EndpointUri::Tcp { host, port } => {
                self.connect(Some(host.as_str()), Some(*port))
            }
            _ => false,
        }
    }
    fn disconnect(&self);
    fn state(&self) -> MachineState;
    fn snapshot(&self) -> Arc<MachineState> {
        Arc::new(self.state())
    }
    fn is_simulator(&self) -> bool;
    fn is_demo(&self) -> bool;
    fn endpoint(&self) -> Option<(String, u16)>;
    fn endpoint_uri(&self) -> Option<EndpointUri> {
        self.endpoint().map(|(host, port)| EndpointUri::Udp {
            host,
            port,
            local_port: None,
        })
    }
    fn active_profile(&self) -> Option<MachineProfile> {
        None
    }
    fn capabilities(&self) -> Option<MachineCapabilities> {
        None
    }

    // Safety
    fn safety(&self) -> SafetyStatus;
    fn arm(&self, reason: &str, source: &str) -> bool;
    fn set_plugin_policy(&self, policy: Option<PluginPolicy>);
    fn plugin_policy_check(&self, source: &str, action: &str, reason: &str) -> Option<String>;
    fn start_generation(&self) -> u64;
    fn start_job(&self, job: &JobSpec, generation: Option<u64>) -> bool;
    fn disarm(&self, reason: &str);
    fn reset_fault(&self) -> bool;
    fn safe_halt(&self, reason: &str);
    fn operator_action(&self, what: &str);
    fn heartbeat_held(&self) -> bool {
        false
    }
    fn heartbeat_hold(&self, _hold: bool) {}
    fn preflight(
        &self,
        action: PreflightAction,
        document: Option<&Document>,
        selected_only: bool,
        target: Option<(f64, f64)>,
    ) -> PreflightReport;

    // Motion
    fn home(&self, axes: &str);
    fn jog_start(&self, axis: &str, direction: i32, fast: bool);
    fn jog_stop(&self, axis: Option<&str>);
    fn jog_keepalive(&self);
    fn jog_step(&self, axis: &str, direction: i32, step_mm: f64, fast: bool);
    fn move_to(&self, x: f64, y: f64);
    fn move_by(&self, dx: f64, dy: f64, speed: Option<f64>, acc: Option<f64>);
    fn set_origin(&self);
    fn go_origin_point(&self);

    // IO & laser
    fn set_output(&self, name: &str, on: bool) -> Result<(), String>;
    fn set_gas_type(&self, gas_type: i32);
    fn set_laser_power(&self, pct: f64);
    fn laser_press(&self);
    fn laser_release(&self);
    fn laser_off(&self);
    fn laser_test(&self, duration_s: f64, power_pct: Option<f64>);

    // Jobs
    fn start(&self, document: &Document, selected_only: bool);
    fn dry_run(&self, document: &Document);
    fn frame(&self, document: &Document);
    fn pause(&self);
    fn resume(&self, mode: &str, document: Option<&Document>);
    fn has_stopped_checkpoint(&self) -> bool {
        false
    }
    fn resume_at_contour(
        &self,
        mode: &str,
        document: &Document,
        part_index: usize,
        contour_index: usize,
    ) -> bool {
        let _ = (part_index, contour_index);
        self.resume(mode, Some(document));
        self.job_active()
    }
    fn recut_single_contour(
        &self,
        document: &Document,
        part_index: usize,
        contour_index: usize,
    ) -> bool {
        let Some(part) = document.parts.get(part_index) else {
            return false;
        };
        let Some(contour) = part.contours.get(contour_index) else {
            return false;
        };
        let mut single_part = part.clone();
        single_part.contours = vec![contour.clone()];
        single_part.selected = true;
        let mut single_doc = document.clone();
        single_doc.parts = vec![single_part];
        if self.safety().armed && self.laser_enabled() {
            self.start(&single_doc, false);
        } else {
            self.dry_run(&single_doc);
        }
        self.job_active()
    }
    fn stop(&self, wait: bool);
    fn step_backward(&self, length_mm: f64);
    fn step_forward(&self, length_mm: f64);
    fn job_active(&self) -> bool;
    fn job_phase(&self) -> JobPhase;
    fn head_position(&self, fresh: bool) -> (f64, f64);
    fn clear_alarms(&self);
    fn commands_pending(&self) -> usize {
        0
    }
    fn wait_commands(&self, _timeout_s: f64) -> bool {
        true
    }
}
