//! Auxiliary peripheral abstractions (laser sources, chillers, height followers, watchdog relays).

use crate::clock::Clock;
use crate::driver::AlarmEntry;
use crate::endpoint::EndpointUri;
use crate::transport::HalError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Callback invoked by auxiliary devices before performing any emission-affecting operation.
pub type EmissionGuardFn = Arc<dyn Fn() -> Result<(), HalError> + Send + Sync>;

/// Narrow register/op bridge decoupling `rslaser-devices` (e.g., follower/autofocus) from `CardHandle`.
pub trait AuxRegisterBridge: Send {
    fn read_regs(&mut self, addr: u32, count: u16) -> Result<Vec<u32>, HalError>;
    fn write_regs(&mut self, addr: u32, values: &[u32]) -> Result<(), HalError>;
    fn send_aux_op(&mut self, op: u32, params: &[u32]) -> Result<Vec<u32>, HalError>;
}

/// Category of auxiliary peripheral attached to a machine profile.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuxDeviceKind {
    LaserSource,
    Chiller,
    HeightFollower,
    Autofocus,
    WatchdogRelay,
    FumeExtractor,
    GasController,
    RotarySensor,
    Custom(String),
}

/// Safety interlock role fulfilled by an auxiliary peripheral.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterlockRole {
    #[default]
    None,
    Estop,
    DoorOpen,
    ChillerOk,
    GasPressureOk,
    LaserReady,
    FumeOk,
    ExternalWatchdog,
    Custom(String),
}

/// Persistent binding describing one auxiliary device in a [`crate::profile::MachineProfile`].
///
/// Scalar fields precede table fields so TOML `[[aux_devices]]` serializes cleanly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuxDeviceBinding {
    pub id: String,
    pub name: String,
    pub kind: AuxDeviceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_id: Option<u8>,
    #[serde(default)]
    pub interlock_role: InterlockRole,
    pub required: bool,
    pub poll_interval_ms: u32,
    pub timeout_ms: u32,
    pub endpoint: EndpointUri,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, toml::Value>,
}

/// Health and interlock snapshot produced by polling an [`AuxiliaryDevice`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct AuxHealth {
    pub id: String,
    pub kind: AuxDeviceKind,
    pub connected: bool,
    pub healthy: bool,
    pub interlock_ok: bool,
    pub last_poll_s: f64,
    pub summary: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub readings: BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alarms: Vec<AlarmEntry>,
}

impl Default for AuxDeviceKind {
    fn default() -> Self {
        Self::Custom("unknown".to_string())
    }
}

/// Trait implemented by any auxiliary peripheral managed by [`AuxiliaryDeviceBus`].
pub trait AuxiliaryDevice: Send {
    fn binding(&self) -> &AuxDeviceBinding;
    fn connect(&mut self) -> Result<(), HalError>;
    fn disconnect(&mut self);
    fn poll(&mut self, clock: &dyn Clock) -> Result<AuxHealth, HalError>;
    fn safe_shutdown(&mut self) -> Result<(), HalError>;

    fn set_emission_guard(&mut self, _guard: Option<EmissionGuardFn>) {}
    fn attach_register_bridge(&mut self, _bridge: Option<Box<dyn AuxRegisterBridge>>) {}
}

/// Deterministic ordered bus managing auxiliary peripherals attached to one machine session.
#[derive(Default)]
pub struct AuxiliaryDeviceBus {
    devices: Vec<Box<dyn AuxiliaryDevice>>,
    emission_guard: Option<EmissionGuardFn>,
}

impl AuxiliaryDeviceBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, mut device: Box<dyn AuxiliaryDevice>) {
        if let Some(guard) = &self.emission_guard {
            device.set_emission_guard(Some(Arc::clone(guard)));
        }
        self.devices.push(device);
    }

    pub fn set_emission_guard(&mut self, guard: Option<EmissionGuardFn>) {
        self.emission_guard = guard.clone();
        for dev in &mut self.devices {
            dev.set_emission_guard(guard.clone());
        }
    }

    pub fn len(&self) -> usize {
        self.devices.len()
    }

    pub fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    pub fn connect_all(&mut self) -> Vec<(String, Result<(), HalError>)> {
        self.devices
            .iter_mut()
            .map(|d| {
                let id = d.binding().id.clone();
                (id, d.connect())
            })
            .collect()
    }

    pub fn poll_all(&mut self, clock: &dyn Clock) -> Vec<AuxHealth> {
        let now = clock.monotonic();
        self.devices
            .iter_mut()
            .map(|d| match d.poll(clock) {
                Ok(h) => h,
                Err(err) => {
                    let b = d.binding();
                    AuxHealth {
                        id: b.id.clone(),
                        kind: b.kind.clone(),
                        connected: false,
                        healthy: false,
                        interlock_ok: !b.required,
                        last_poll_s: now,
                        summary: err.to_string(),
                        readings: BTreeMap::new(),
                        alarms: Vec::new(),
                    }
                }
            })
            .collect()
    }

    /// Return `Err(reasons)` if any required auxiliary device reports unhealthy or tripped interlock.
    pub fn check_interlocks(&self, health: &[AuxHealth]) -> Result<(), Vec<String>> {
        let mut failures = Vec::new();
        for dev in &self.devices {
            let b = dev.binding();
            if !b.required {
                continue;
            }
            match health.iter().find(|h| h.id == b.id) {
                None => failures.push(format!("required aux device '{}' has no telemetry", b.id)),
                Some(h) if !h.connected => {
                    failures.push(format!("required aux device '{}' disconnected", b.id))
                }
                Some(h) if !h.interlock_ok => failures.push(format!(
                    "required aux device '{}' interlock tripped: {}",
                    b.id, h.summary
                )),
                Some(h) if !h.healthy => failures.push(format!(
                    "required aux device '{}' unhealthy: {}",
                    b.id, h.summary
                )),
                Some(_) => {}
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures)
        }
    }

    pub fn safe_shutdown_all(&mut self) -> Vec<(String, Result<(), HalError>)> {
        self.devices
            .iter_mut()
            .map(|d| {
                let id = d.binding().id.clone();
                (id, d.safe_shutdown())
            })
            .collect()
    }

    pub fn disconnect_all(&mut self) {
        for dev in &mut self.devices {
            dev.disconnect();
        }
    }
}
