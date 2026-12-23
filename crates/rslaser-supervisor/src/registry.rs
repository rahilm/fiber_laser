//! Multi-machine driver and profile registry with fault-latch persistence and safe switching.

use crate::clock::Clock;
use crate::machine_host::MachineHost;
use rslaser_hal::{MachineDriver, MachineProfile};
use rslaser_machine::{FaultRecord, MachineApi, SafetyState};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Registers pluggable [`MachineDriver`]s and named [`MachineProfile`]s, manages the active
/// [`MachineHost`], persists per-profile latched faults across switches, and enforces
/// safety lockout against switching while armed, running, or paused.
pub struct MachineRegistry {
    drivers: BTreeMap<String, Arc<dyn MachineDriver>>,
    profiles: BTreeMap<String, MachineProfile>,
    latched_faults: BTreeMap<String, FaultRecord>,
    active_id: Option<String>,
    active_host: Option<Arc<MachineHost>>,
    clock: Arc<dyn Clock>,
}

impl MachineRegistry {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            drivers: BTreeMap::new(),
            profiles: BTreeMap::new(),
            latched_faults: BTreeMap::new(),
            active_id: None,
            active_host: None,
            clock,
        }
    }

    pub fn register_driver(&mut self, driver: Arc<dyn MachineDriver>) {
        self.drivers.insert(driver.kind().to_string(), driver);
    }

    pub fn driver(&self, kind: &str) -> Option<Arc<dyn MachineDriver>> {
        self.drivers.get(kind).cloned()
    }

    pub fn add_profile(&mut self, profile: MachineProfile) {
        self.profiles.insert(profile.id.clone(), profile);
    }

    pub fn profiles(&self) -> Vec<MachineProfile> {
        self.profiles.values().cloned().collect()
    }

    pub fn profile(&self, id: &str) -> Option<&MachineProfile> {
        self.profiles.get(id)
    }

    pub fn active_profile_id(&self) -> Option<&str> {
        self.active_id.as_deref()
    }

    pub fn active_host(&self) -> Option<Arc<MachineHost>> {
        self.active_host.clone()
    }

    pub fn latched_fault(&self, profile_id: &str) -> Option<&FaultRecord> {
        self.latched_faults.get(profile_id)
    }

    /// Record or clear a fault explicitly (used for testing or operator reset persistence).
    pub fn record_fault(&mut self, profile_id: impl Into<String>, fault: FaultRecord) {
        let id = profile_id.into();
        if self.active_id.as_deref() == Some(id.as_str())
            && let Some(host) = &self.active_host
        {
            host.restore_latched_fault(fault.clone());
        }
        self.latched_faults.insert(id, fault);
    }

    /// Switch the active machine profile.
    ///
    /// - Strictly refuses switching whenever the currently active machine is `Armed`, `Running`,
    ///   `Paused`, or `job_active()`.
    /// - Saves any latched `FaultRecord` on the outgoing host so switching back NEVER clears it.
    /// - Executes `safe_halt("profile switch")` and `disconnect()` on the outgoing host
    ///   (releasing its `EndpointLockGuard`).
    /// - Restores any previously latched `FaultRecord` onto the newly activated host.
    pub fn switch_active(&mut self, profile_id: &str) -> Result<Arc<MachineHost>, String> {
        let target_profile = self
            .profiles
            .get(profile_id)
            .cloned()
            .ok_or_else(|| format!("unknown machine profile '{profile_id}'"))?;
        let driver = self
            .drivers
            .get(&target_profile.driver_kind)
            .cloned()
            .ok_or_else(|| {
                format!(
                    "no driver registered for kind '{}' (profile '{profile_id}')",
                    target_profile.driver_kind
                )
            })?;

        if let Some(current) = &self.active_host {
            let safety = current.safety();
            let busy = matches!(
                safety.state,
                SafetyState::Armed { .. }
                    | SafetyState::Running { .. }
                    | SafetyState::Paused { .. }
            ) || current.job_active();
            if busy {
                return Err(format!(
                    "Profile switch refused while machine is armed or running (state {})",
                    safety.state.as_str()
                ));
            }

            if let Some(old_id) = self.active_id.clone() {
                if let Some(fault) = current.latched_fault() {
                    self.latched_faults.insert(old_id, fault);
                } else {
                    self.latched_faults.remove(&old_id);
                }
            }

            MachineApi::safe_halt(current.as_ref(), "profile switch");
            current.disconnect();
        }

        let host = Arc::new(MachineHost::new(
            driver,
            target_profile,
            Arc::clone(&self.clock),
            None,
        ));
        if let Some(fault) = self.latched_faults.get(profile_id).cloned() {
            host.restore_latched_fault(fault);
        }

        self.active_id = Some(profile_id.to_string());
        self.active_host = Some(Arc::clone(&host));
        Ok(host)
    }

    /// Read-only machine-agnostic fleet summary DTOs suitable for `rslaser-web-api`.
    /// Exposes zero control methods.
    pub fn fleet_status_snapshots(&self) -> Vec<serde_json::Value> {
        let mut out = Vec::with_capacity(self.profiles.len());
        for profile in self.profiles.values() {
            let is_active = self.active_id.as_deref() == Some(profile.id.as_str());
            let driver_caps = self
                .drivers
                .get(&profile.driver_kind)
                .map(|d| d.static_capabilities());

            if is_active && let Some(host) = &self.active_host {
                let st = host.state();
                let safety = host.safety();
                out.push(json!({
                    "id": profile.id,
                    "name": profile.name,
                    "driver_kind": profile.driver_kind,
                    "endpoint": profile.endpoint.display_uri(),
                    "active": true,
                    "connected": st.connected,
                    "safety_state": safety.state.as_str(),
                    "armed": safety.armed,
                    "faulted": safety.state.is_faulted(),
                    "fault_reason": safety.fault,
                    "mode": st.mode,
                    "homed": st.homed,
                    "progress": st.progress,
                    "alarm_count": st.alarms.len(),
                    "paradigm": driver_caps.as_ref().map(|c| c.paradigm),
                    "autonomous_spool": driver_caps.as_ref().is_some_and(|c| c.is_autonomous_spool()),
                }));
            } else {
                let latched = self.latched_faults.get(&profile.id);
                out.push(json!({
                    "id": profile.id,
                    "name": profile.name,
                    "driver_kind": profile.driver_kind,
                    "endpoint": profile.endpoint.display_uri(),
                    "active": false,
                    "connected": false,
                    "safety_state": if latched.is_some() { "fault" } else { "offline" },
                    "armed": false,
                    "faulted": latched.is_some(),
                    "fault_reason": latched.map(|f| f.reason.as_str()).unwrap_or(""),
                    "mode": "offline",
                    "homed": false,
                    "progress": 0.0,
                    "alarm_count": 0,
                    "paradigm": driver_caps.as_ref().map(|c| c.paradigm),
                    "autonomous_spool": driver_caps.as_ref().is_some_and(|c| c.is_autonomous_spool()),
                }));
            }
        }
        out
    }
}
