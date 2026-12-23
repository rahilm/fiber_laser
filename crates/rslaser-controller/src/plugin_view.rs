//! Read-only, audited controller view for plugins (`docs/SAFETY.md` §3a).
//! Mirrors `rebuild/rslaser/controller/plugin_view.py`.

use crate::ui_adapter::{SafetyConfigUpdate, UiController};
use rslaser_machine::{
    AlarmEntry, EventBus, JobPhase, JobSpec, MachineApi, MachineState, PluginPolicy,
    PreflightAction, PreflightReport, SafetyStatus,
};
use rslaser_model::Document;
use std::sync::Arc;

/// Exposes `MachineApi` and bounded `configure_safety` to a plugin under `source = "plugin:<name>"`.
/// Exposes zero access to `SafetySupervisor`, `SafetyFsm`, raw sockets, or `set_plugin_policy`.
pub struct PluginControllerView {
    ctl: Arc<UiController>,
    source: String,
}

impl PluginControllerView {
    pub fn new(ctl: Arc<UiController>, plugin: impl Into<String>) -> Self {
        Self {
            ctl,
            source: format!("plugin:{}", plugin.into()),
        }
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn configure_safety(&self, mut update: SafetyConfigUpdate) -> Result<(), String> {
        if let Some(reason) =
            self.ctl
                .plugin_policy_check(&self.source, "configure_safety", "bounded update")
        {
            return Err(reason);
        }
        update.source = self.source.clone();
        self.ctl.configure_safety(update)
    }
}

impl MachineApi for PluginControllerView {
    fn events(&self) -> &EventBus {
        self.ctl.events()
    }
    fn active_alarms(&self) -> Vec<AlarmEntry> {
        self.ctl.active_alarms()
    }
    fn laser_enabled(&self) -> bool {
        self.ctl.laser_enabled()
    }
    fn require_homed(&self) -> bool {
        self.ctl.require_homed()
    }
    fn last_preflight(&self) -> Option<PreflightReport> {
        self.ctl.last_preflight()
    }
    fn connect(&self, host: Option<&str>, port: Option<u16>) -> bool {
        self.ctl.connect(host, port)
    }
    fn disconnect(&self) {
        self.ctl.disconnect();
    }
    fn state(&self) -> MachineState {
        self.ctl.state()
    }
    fn is_simulator(&self) -> bool {
        self.ctl.is_simulator()
    }
    fn is_demo(&self) -> bool {
        self.ctl.is_demo()
    }
    fn endpoint(&self) -> Option<(String, u16)> {
        self.ctl.endpoint()
    }
    fn safety(&self) -> SafetyStatus {
        self.ctl.safety()
    }
    fn arm(&self, reason: &str, _source: &str) -> bool {
        self.ctl.arm(reason, &self.source)
    }
    fn set_plugin_policy(&self, _policy: Option<PluginPolicy>) {
        // Refused for plugins: a plugin can never change or clear the plugin policy.
        let _ = self
            .ctl
            .plugin_policy_check(&self.source, "set_plugin_policy", "refused");
    }
    fn plugin_policy_check(&self, source: &str, action: &str, reason: &str) -> Option<String> {
        self.ctl.plugin_policy_check(source, action, reason)
    }
    fn start_generation(&self) -> u64 {
        self.ctl.start_generation()
    }
    fn start_job(&self, job: &JobSpec, generation: Option<u64>) -> bool {
        self.ctl.start_job(job, generation)
    }
    fn disarm(&self, reason: &str) {
        self.ctl.disarm(reason);
    }
    fn reset_fault(&self) -> bool {
        if self
            .ctl
            .plugin_policy_check(&self.source, "reset_fault", "")
            .is_some()
        {
            return false;
        }
        self.ctl.reset_fault()
    }
    fn safe_halt(&self, reason: &str) {
        self.ctl.safe_halt(reason);
    }
    fn operator_action(&self, what: &str) {
        if self
            .ctl
            .plugin_policy_check(&self.source, "operator_action", what)
            .is_some()
        {
            return;
        }
        let msg = if what.is_empty() { &self.source } else { what };
        self.ctl.operator_action(msg);
    }
    fn heartbeat_held(&self) -> bool {
        self.ctl.heartbeat_held()
    }
    fn heartbeat_hold(&self, hold: bool) {
        let what = if hold { "hold" } else { "release" };
        if self
            .ctl
            .plugin_policy_check(&self.source, "heartbeat_hold", what)
            .is_some()
        {
            return;
        }
        self.ctl.heartbeat_hold(hold);
    }
    fn preflight(
        &self,
        action: PreflightAction,
        document: Option<&Document>,
        selected_only: bool,
        target: Option<(f64, f64)>,
    ) -> PreflightReport {
        self.ctl.preflight(action, document, selected_only, target)
    }
    fn home(&self, axes: &str) {
        self.ctl.home(axes);
    }
    fn jog_start(&self, axis: &str, direction: i32, fast: bool) {
        self.ctl.jog_start(axis, direction, fast);
    }
    fn jog_stop(&self, axis: Option<&str>) {
        self.ctl.jog_stop(axis);
    }
    fn jog_keepalive(&self) {
        self.ctl.jog_keepalive();
    }
    fn jog_step(&self, axis: &str, direction: i32, step_mm: f64, fast: bool) {
        self.ctl.jog_step(axis, direction, step_mm, fast);
    }
    fn move_to(&self, x: f64, y: f64) {
        self.ctl.move_to(x, y);
    }
    fn move_by(&self, dx: f64, dy: f64, speed: Option<f64>, acc: Option<f64>) {
        self.ctl.move_by(dx, dy, speed, acc);
    }
    fn set_origin(&self) {
        self.ctl.set_origin();
    }
    fn go_origin_point(&self) {
        self.ctl.go_origin_point();
    }
    fn set_output(&self, name: &str, on: bool) -> Result<(), String> {
        self.ctl.set_output(name, on)
    }
    fn set_gas_type(&self, gas_type: i32) {
        self.ctl.set_gas_type(gas_type);
    }
    fn set_laser_power(&self, pct: f64) {
        self.ctl.set_laser_power(pct);
    }
    fn laser_press(&self) {
        self.ctl.laser_press();
    }
    fn laser_release(&self) {
        self.ctl.laser_release();
    }
    fn laser_off(&self) {
        self.ctl.laser_off();
    }
    fn laser_test(&self, duration_s: f64, power_pct: Option<f64>) {
        self.ctl.laser_test(duration_s, power_pct);
    }
    fn start(&self, document: &Document, selected_only: bool) {
        self.ctl.start(document, selected_only);
    }
    fn dry_run(&self, document: &Document) {
        self.ctl.dry_run(document);
    }
    fn frame(&self, document: &Document) {
        self.ctl.frame(document);
    }
    fn pause(&self) {
        self.ctl.pause();
    }
    fn resume(&self, mode: &str, document: Option<&Document>) {
        self.ctl.resume(mode, document);
    }
    fn stop(&self, wait: bool) {
        self.ctl.stop(wait);
    }
    fn step_backward(&self, length_mm: f64) {
        self.ctl.step_backward(length_mm);
    }
    fn step_forward(&self, length_mm: f64) {
        self.ctl.step_forward(length_mm);
    }
    fn job_active(&self) -> bool {
        self.ctl.job_active()
    }
    fn job_phase(&self) -> JobPhase {
        self.ctl.job_phase()
    }
    fn head_position(&self, fresh: bool) -> (f64, f64) {
        self.ctl.head_position(fresh)
    }
    fn clear_alarms(&self) {
        self.ctl.clear_alarms();
    }
    fn commands_pending(&self) -> usize {
        self.ctl.commands_pending()
    }
    fn wait_commands(&self, timeout_s: f64) -> bool {
        self.ctl.wait_commands(timeout_s)
    }
}
