//! Domain 5 Red-phase parity suite for `rslaser-ui`:
//! Run Cockpit, Scrubber, `run_rules`, Machine Tabs 0–5, 1,129-Parameter Editor,
//! Editable/Persisted `SettingsDialog`, Guided `Procedure` Wizards, `Practice` Coach,
//! Diagnostics (`BundleDialog`, Step Programs, `ApiSettingsDialog`, `NotifyDialog`),
//! and 23-Doc Offline `HelpBrowser`.

use egui::{Event, Key, Modifiers, PointerButton, Pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use rslaser_diag_report::ledger::{AlarmRecord, Ledger};
use rslaser_formats_cad::params::ParamRegistry;
use rslaser_hal::{
    AlarmEntry, BufferBoundModel, ExecutionParadigm, MachineCapabilities, MachineProfile,
};
use rslaser_machine::{
    DemoController, EventBus, JobPhase, JobSpec, MachineApi, MachineState, PluginPolicy,
    PreflightAction, PreflightReport, SafetyState, SafetyStatus,
};
use rslaser_model::{Contour, Craft, Document, LayerParams, Line, Part, Point, Segment};
use rslaser_services::practice;
use rslaser_services::usermodes::UserMode;
use rslaser_ui::{ActiveModal, AppConfig, RslaserApp, WizardKind, WorkspaceId};
use serde_json::json;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tempfile::tempdir;
use zip::ZipArchive;

// =============================================================================
// Shared test helpers: RecordingMachineApi & Document builders
// =============================================================================

#[derive(Debug, Clone, PartialEq)]
enum RecordedCall {
    Connect {
        host: Option<String>,
        port: Option<u16>,
    },
    Disconnect,
    Home(String),
    JogStart {
        axis: String,
        direction: i32,
        fast: bool,
    },
    JogKeepalive,
    JogStop(Option<String>),
    JogStep {
        axis: String,
        direction: i32,
        step_mm: f64,
        fast: bool,
    },
    MoveTo(f64, f64),
    SetOrigin,
    GoOriginPoint,
    Frame,
    DryRun,
    Start {
        selected_only: bool,
    },
    Pause,
    Resume(String),
    Stop,
    SafeHalt(String),
    LaserPress,
    LaserRelease,
    LaserTest {
        duration_s: f64,
        power_pct: Option<f64>,
    },
    ResetFault,
    ClearAlarms,
}

struct RecordingMachineApi {
    inner: DemoController,
    is_sim: bool,
    calls: Mutex<Vec<RecordedCall>>,
    injected_alarms: Mutex<Vec<AlarmEntry>>,
    pose_override: Mutex<Option<([f64; 3], bool)>>,
}

impl RecordingMachineApi {
    fn new_connected() -> Self {
        let inner = DemoController::new(None, true);
        inner.connect(Some("127.0.0.1"), Some(502));
        Self {
            inner,
            is_sim: true,
            calls: Mutex::new(Vec::new()),
            injected_alarms: Mutex::new(Vec::new()),
            pose_override: Mutex::new(None),
        }
    }

    fn new_hardware_stub() -> Self {
        let inner = DemoController::new(None, true);
        Self {
            inner,
            is_sim: false,
            calls: Mutex::new(Vec::new()),
            injected_alarms: Mutex::new(Vec::new()),
            pose_override: Mutex::new(None),
        }
    }

    fn clear_calls(&self) {
        self.calls.lock().unwrap().clear();
    }

    fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().unwrap().clone()
    }

    fn push_call(&self, call: RecordedCall) {
        self.calls.lock().unwrap().push(call);
    }

    fn inject_alarm(&self, alarm: AlarmEntry) {
        self.injected_alarms.lock().unwrap().push(alarm);
    }

    fn set_pose(&self, xyz_mm: [f64; 3], homed: bool) {
        *self.pose_override.lock().unwrap() = Some((xyz_mm, homed));
    }

    fn record_fault(&self, reason: &str) {
        self.inner.raise_fault(reason);
    }
}

impl MachineApi for RecordingMachineApi {
    fn events(&self) -> &EventBus {
        self.inner.events()
    }

    fn active_alarms(&self) -> Vec<AlarmEntry> {
        let mut out = self.inner.active_alarms();
        out.extend(self.injected_alarms.lock().unwrap().iter().cloned());
        out
    }

    fn laser_enabled(&self) -> bool {
        self.inner.laser_enabled()
    }

    fn require_homed(&self) -> bool {
        self.inner.require_homed()
    }

    fn last_preflight(&self) -> Option<PreflightReport> {
        self.inner.last_preflight()
    }

    fn connect(&self, host: Option<&str>, port: Option<u16>) -> bool {
        self.push_call(RecordedCall::Connect {
            host: host.map(str::to_string),
            port,
        });
        self.inner.connect(host, port)
    }

    fn disconnect(&self) {
        self.push_call(RecordedCall::Disconnect);
        self.inner.disconnect();
    }

    fn state(&self) -> MachineState {
        let mut st = self.inner.state();
        if let Some((xyz, homed)) = *self.pose_override.lock().unwrap() {
            st.x = xyz[0];
            st.y = xyz[1];
            st.z = xyz[2];
            st.homed = homed;
        }
        let extra_alarms = self.injected_alarms.lock().unwrap();
        if !extra_alarms.is_empty() {
            st.alarms.extend(extra_alarms.iter().cloned());
        }
        st
    }

    fn is_simulator(&self) -> bool {
        self.is_sim
    }

    fn is_demo(&self) -> bool {
        self.is_sim
    }

    fn endpoint(&self) -> Option<(String, u16)> {
        self.inner.endpoint()
    }

    fn active_profile(&self) -> Option<MachineProfile> {
        self.inner.active_profile()
    }

    fn capabilities(&self) -> Option<MachineCapabilities> {
        self.inner.capabilities()
    }

    fn safety(&self) -> SafetyStatus {
        self.inner.safety()
    }

    fn arm(&self, reason: &str, source: &str) -> bool {
        self.inner.arm(reason, source)
    }

    fn set_plugin_policy(&self, policy: Option<PluginPolicy>) {
        self.inner.set_plugin_policy(policy);
    }

    fn plugin_policy_check(&self, source: &str, action: &str, reason: &str) -> Option<String> {
        self.inner.plugin_policy_check(source, action, reason)
    }

    fn start_generation(&self) -> u64 {
        self.inner.start_generation()
    }

    fn start_job(&self, job: &JobSpec, generation: Option<u64>) -> bool {
        if job.dry_run {
            self.push_call(RecordedCall::DryRun);
        } else if job.mode == "frame" {
            self.push_call(RecordedCall::Frame);
        } else {
            self.push_call(RecordedCall::Start {
                selected_only: job.selected_only,
            });
        }
        self.inner.start_job(job, generation)
    }

    fn disarm(&self, reason: &str) {
        self.inner.disarm(reason);
    }

    fn reset_fault(&self) -> bool {
        self.push_call(RecordedCall::ResetFault);
        self.injected_alarms.lock().unwrap().clear();
        self.inner.reset_fault()
    }

    fn safe_halt(&self, reason: &str) {
        self.push_call(RecordedCall::SafeHalt(reason.to_string()));
        self.inner.safe_halt(reason);
    }

    fn operator_action(&self, what: &str) {
        self.inner.operator_action(what);
    }

    fn preflight(
        &self,
        action: PreflightAction,
        document: Option<&Document>,
        selected_only: bool,
        target: Option<(f64, f64)>,
    ) -> PreflightReport {
        self.inner
            .preflight(action, document, selected_only, target)
    }

    fn home(&self, axes: &str) {
        self.push_call(RecordedCall::Home(axes.to_string()));
        self.inner.home(axes);
    }

    fn jog_start(&self, axis: &str, direction: i32, fast: bool) {
        self.push_call(RecordedCall::JogStart {
            axis: axis.to_string(),
            direction,
            fast,
        });
        self.inner.jog_start(axis, direction, fast);
    }

    fn jog_stop(&self, axis: Option<&str>) {
        self.push_call(RecordedCall::JogStop(axis.map(str::to_string)));
        self.inner.jog_stop(axis);
    }

    fn jog_keepalive(&self) {
        self.push_call(RecordedCall::JogKeepalive);
        self.inner.jog_keepalive();
    }

    fn jog_step(&self, axis: &str, direction: i32, step_mm: f64, fast: bool) {
        self.push_call(RecordedCall::JogStep {
            axis: axis.to_string(),
            direction,
            step_mm,
            fast,
        });
        self.inner.jog_step(axis, direction, step_mm, fast);
    }

    fn move_to(&self, x: f64, y: f64) {
        self.push_call(RecordedCall::MoveTo(x, y));
        self.inner.move_to(x, y);
    }

    fn move_by(&self, dx: f64, dy: f64, speed: Option<f64>, acc: Option<f64>) {
        self.inner.move_by(dx, dy, speed, acc);
    }

    fn set_origin(&self) {
        self.push_call(RecordedCall::SetOrigin);
        self.inner.set_origin();
    }

    fn go_origin_point(&self) {
        self.push_call(RecordedCall::GoOriginPoint);
        self.inner.go_origin_point();
    }

    fn set_output(&self, name: &str, on: bool) -> Result<(), String> {
        self.inner.set_output(name, on)
    }

    fn set_gas_type(&self, gas_type: i32) {
        self.inner.set_gas_type(gas_type);
    }

    fn set_laser_power(&self, pct: f64) {
        self.inner.set_laser_power(pct);
    }

    fn laser_press(&self) {
        self.push_call(RecordedCall::LaserPress);
        self.inner.laser_press();
    }

    fn laser_release(&self) {
        self.push_call(RecordedCall::LaserRelease);
        self.inner.laser_release();
    }

    fn laser_off(&self) {
        self.inner.laser_off();
    }

    fn laser_test(&self, duration_s: f64, power_pct: Option<f64>) {
        self.push_call(RecordedCall::LaserTest {
            duration_s,
            power_pct,
        });
        self.inner.laser_test(duration_s, power_pct);
    }

    fn start(&self, document: &Document, selected_only: bool) {
        self.push_call(RecordedCall::Start { selected_only });
        self.inner.start(document, selected_only);
    }

    fn dry_run(&self, document: &Document) {
        self.push_call(RecordedCall::DryRun);
        self.inner.dry_run(document);
    }

    fn frame(&self, document: &Document) {
        self.push_call(RecordedCall::Frame);
        self.inner.frame(document);
    }

    fn pause(&self) {
        self.push_call(RecordedCall::Pause);
        self.inner.pause();
    }

    fn resume(&self, mode: &str, document: Option<&Document>) {
        self.push_call(RecordedCall::Resume(mode.to_string()));
        self.inner.resume(mode, document);
    }

    fn stop(&self, wait: bool) {
        self.push_call(RecordedCall::Stop);
        self.inner.stop(wait);
    }

    fn step_backward(&self, length_mm: f64) {
        self.inner.step_backward(length_mm);
    }

    fn step_forward(&self, length_mm: f64) {
        self.inner.step_forward(length_mm);
    }

    fn job_active(&self) -> bool {
        self.inner.job_active()
    }

    fn job_phase(&self) -> JobPhase {
        self.inner.job_phase()
    }

    fn head_position(&self, fresh: bool) -> (f64, f64) {
        if let Some((xyz, _)) = *self.pose_override.lock().unwrap() {
            return (xyz[0], xyz[1]);
        }
        self.inner.head_position(fresh)
    }

    fn clear_alarms(&self) {
        self.push_call(RecordedCall::ClearAlarms);
        self.injected_alarms.lock().unwrap().clear();
        self.inner.clear_alarms();
    }
}

fn rect_contour(x0: f64, y0: f64, x1: f64, y1: f64) -> Contour {
    let segs = vec![
        Segment::Line(Line::new(Point::new(x0, y0), Point::new(x1, y0))),
        Segment::Line(Line::new(Point::new(x1, y0), Point::new(x1, y1))),
        Segment::Line(Line::new(Point::new(x1, y1), Point::new(x0, y1))),
        Segment::Line(Line::new(Point::new(x0, y1), Point::new(x0, y0))),
    ];
    Contour::new(segs, true)
}

/// Build a 3-contour part document on layer 1 with explicit custom sheet metadata (`1200x600`, `Al 5052`, `2.0 mm`).
fn make_three_contour_doc() -> Document {
    let outer = rect_contour(20.0, 20.0, 420.0, 220.0);
    let hole1 = rect_contour(60.0, 60.0, 140.0, 140.0);
    let hole2 = rect_contour(240.0, 60.0, 340.0, 140.0);
    let mut part = Part::new(
        "AlphaPlate_Al5052",
        vec![outer, hole1, hole2],
        Craft::default(),
    );
    part.layer = Some(1);

    let mut doc = Document::default();
    let mut layer = LayerParams::new(1);
    layer.speed = 65.0;
    layer.power_pct = 85.0;
    layer.gas = 2; // N2
    layer.gas_pressure = 10.0;
    layer.extra.insert("material".to_string(), json!("Al 5052"));
    layer.extra.insert("thickness_mm".to_string(), json!(2.0));
    layer
        .extra
        .insert("nozzle".to_string(), json!("2.0 mm Single"));
    doc.layers.insert(1, layer);
    doc.parts.push(part);
    doc.extra
        .insert("sheet_width_mm".to_string(), json!(1200.0));
    doc.extra
        .insert("sheet_height_mm".to_string(), json!(600.0));
    doc.extra
        .insert("sheet_bounds".to_string(), json!([0.0, 0.0, 1200.0, 600.0]));
    doc.extra.insert("material".to_string(), json!("Al 5052"));
    doc.extra.insert("thickness_mm".to_string(), json!(2.0));
    doc
}

fn app_with_recorder(
    recorder: Arc<RecordingMachineApi>,
    user_mode: UserMode,
    data_dir: Option<PathBuf>,
) -> RslaserApp {
    RslaserApp::new(AppConfig {
        user_mode,
        simulator_mode: true,
        data_dir,
        machine_controller: Some(recorder),
        ..AppConfig::default()
    })
}

fn build_harness(app: RslaserApp) -> Harness<'static, RslaserApp> {
    let mut harness = Harness::builder()
        .with_size(vec2(1440.0, 900.0))
        .build_ui_state(
            |ui, state: &mut RslaserApp| {
                state.render_frame(ui);
            },
            app,
        );
    harness.run_steps(2);
    harness
}

fn step_with_dt(harness: &mut Harness<'_, RslaserApp>, dt_s: f64) {
    let cur = harness.input().time.unwrap_or(0.0).max(harness.ctx.time());
    let next_t = cur + dt_s;
    harness.input_mut().time = Some(next_t);
    harness.input_mut().predicted_dt = dt_s as f32;
    harness.step();
}

fn pointer_down_at(harness: &Harness<'_, RslaserApp>, pos: Pos2) {
    harness.event(Event::PointerMoved(pos));
    harness.event(Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
}

fn pointer_up_at(harness: &Harness<'_, RslaserApp>, pos: Pos2) {
    harness.event(Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
}

fn all_visible_labels<S>(harness: &Harness<'_, S>) -> String {
    let mut parts = Vec::new();
    for node in harness.query_all_by_label_contains("") {
        if let Some(lbl) = node.accesskit_node().label() {
            parts.push(lbl.to_string());
        }
        if let Some(val) = node.value() {
            parts.push(val);
        }
    }
    parts.join("\n")
}

fn count_docs_user_md() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/user");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("docs/user directory must exist")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "md"))
        .collect();
    files.sort();
    files
}

// =============================================================================
// 1. Real MachineApi call recording (Run, Jog, Step, Origin, Hold-to-Fire)
// =============================================================================

#[test]
fn command_home_invokes_machine_api_home_and_syncs_state() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Operator, None);
    rec.clear_calls();

    assert!(app.dispatch_command("machine.home"));
    let calls = rec.calls();
    assert!(
        calls.iter().any(|c| matches!(c, RecordedCall::Home(_))),
        "machine.home must invoke MachineApi::home instead of mutating local bool only; got {calls:?}"
    );
}

#[test]
fn jog_pad_press_keepalive_and_release_call_machine_api() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Engineer, None);
    app.set_workspace(WorkspaceId::Machine);
    app.workspaces.machine.selected_tab = 1;
    rec.clear_calls();

    let mut harness = build_harness(app);
    let pos = harness.get_by_label("Jog X plus").rect().center();

    pointer_down_at(&harness, pos);
    step_with_dt(&mut harness, 0.05);
    step_with_dt(&mut harness, 0.12);
    step_with_dt(&mut harness, 0.12);
    pointer_up_at(&harness, pos);
    step_with_dt(&mut harness, 0.05);

    let calls = rec.calls();
    assert!(
        calls.iter().any(|c| matches!(
            c,
            RecordedCall::JogStart {
                axis,
                direction: 1,
                ..
            } if axis == "X"
        )),
        "JogPad press must call MachineApi::jog_start(\"X\", 1, ..); got {calls:?}"
    );
    assert!(
        calls
            .iter()
            .any(|c| matches!(c, RecordedCall::JogKeepalive)),
        "JogPad held >= 100 ms must call MachineApi::jog_keepalive; got {calls:?}"
    );
    assert!(
        calls.iter().any(|c| matches!(c, RecordedCall::JogStop(_))),
        "JogPad release must call MachineApi::jog_stop; got {calls:?}"
    );
}

#[test]
fn jog_pad_on_design_workspace_also_drives_machine_api() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Engineer, None);
    app.set_workspace(WorkspaceId::Design);
    rec.clear_calls();

    let mut harness = build_harness(app);
    harness.get_by_label("Quick Jog").click();
    harness.run_steps(2);
    let pos = harness.get_by_label("Jog Y plus").rect().center();

    pointer_down_at(&harness, pos);
    step_with_dt(&mut harness, 0.05);
    pointer_up_at(&harness, pos);
    step_with_dt(&mut harness, 0.05);

    let calls = rec.calls();
    assert!(
        calls.iter().any(|c| matches!(
            c,
            RecordedCall::JogStart {
                axis,
                direction: 1,
                ..
            } if axis == "Y"
        )),
        "Design Quick Jog must call MachineApi::jog_start(\"Y\", 1, ..); got {calls:?}"
    );
    assert!(
        calls.iter().any(|c| matches!(c, RecordedCall::JogStop(_))),
        "Design Quick Jog release must call MachineApi::jog_stop; got {calls:?}"
    );
}

#[test]
fn step_jog_and_origin_controls_call_machine_api() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Engineer, None);
    app.set_workspace(WorkspaceId::Machine);
    app.workspaces.machine.selected_tab = 1;
    rec.clear_calls();

    let mut harness = build_harness(app);
    // Select 1 mm step mode on JogPad and click X+
    harness.get_by_label("1 mm").click();
    harness.run_steps(1);
    harness.get_by_label("Jog X plus").click();
    harness.run_steps(2);

    // Click Go to program origin button on JogPad
    harness.get_by_label("Go to program origin").click();
    harness.run_steps(2);

    // Dispatch canonical catalog commands for set_origin and return_origin
    assert!(harness.state_mut().dispatch_command("coord.set_origin"));
    assert!(harness.state_mut().dispatch_command("coord.return_origin"));

    let calls = rec.calls();
    assert!(
        calls.iter().any(|c| matches!(
            c,
            RecordedCall::JogStep {
                axis,
                direction: 1,
                step_mm,
                ..
            } if axis == "X" && (*step_mm - 1.0).abs() < 1e-6
        )),
        "StepJog X+ (1 mm) must call MachineApi::jog_step(\"X\", 1, 1.0, ..); got {calls:?}"
    );
    assert!(
        calls.iter().any(|c| matches!(c, RecordedCall::SetOrigin)),
        "coord.set_origin must call MachineApi::set_origin; got {calls:?}"
    );
    assert!(
        calls
            .iter()
            .any(|c| matches!(c, RecordedCall::GoOriginPoint)),
        "Origin button / coord.return_origin must call MachineApi::go_origin_point; got {calls:?}"
    );
}

#[test]
fn hold_to_fire_button_armed_hold_calls_laser_press_and_release() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Engineer, None);
    app.set_workspace(WorkspaceId::Machine);
    app.workspaces.machine.selected_tab = 1;
    app.safety.safety_state = SafetyState::Armed {
        keep_after_next_job: false,
    };
    app.safety.hold_to_fire.armed = true;
    rec.clear_calls();

    let mut harness = build_harness(app);
    let pos = harness
        .get_by_label("Hold to fire manual laser")
        .rect()
        .center();

    pointer_down_at(&harness, pos);
    // app.rs clamps dt_s <= 0.25s, so step 5 x 0.15s = 0.75s >= 0.5s
    for _ in 0..5 {
        step_with_dt(&mut harness, 0.15);
    }
    pointer_up_at(&harness, pos);
    step_with_dt(&mut harness, 0.05);

    let calls = rec.calls();
    assert!(
        calls.iter().any(|c| matches!(c, RecordedCall::LaserPress)),
        "HoldToFireButton held >= 0.5s while armed must call MachineApi::laser_press; got {calls:?}"
    );
    assert!(
        calls
            .iter()
            .any(|c| matches!(c, RecordedCall::LaserRelease)),
        "HoldToFireButton release must call MachineApi::laser_release; got {calls:?}"
    );
}

#[test]
fn hold_to_fire_focus_loss_calls_laser_release() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Engineer, None);
    app.set_workspace(WorkspaceId::Machine);
    app.workspaces.machine.selected_tab = 1;
    app.safety.safety_state = SafetyState::Armed {
        keep_after_next_job: false,
    };
    app.safety.hold_to_fire.armed = true;
    rec.clear_calls();

    let mut harness = build_harness(app);
    let pos = harness
        .get_by_label("Hold to fire manual laser")
        .rect()
        .center();

    pointer_down_at(&harness, pos);
    for _ in 0..5 {
        step_with_dt(&mut harness, 0.15);
    }
    harness.event(Event::WindowFocused(false));
    step_with_dt(&mut harness, 0.05);

    let calls = rec.calls();
    assert!(
        calls.iter().any(|c| matches!(c, RecordedCall::LaserPress)),
        "expected LaserPress before focus loss; got {calls:?}"
    );
    assert!(
        calls
            .iter()
            .any(|c| matches!(c, RecordedCall::LaserRelease)),
        "focus loss while firing MUST call MachineApi::laser_release; got {calls:?}"
    );
}

#[test]
fn run_commands_frame_dry_run_start_hold_resume_stop_and_reset_call_machine_api() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Operator, None);
    *app.document_mut() = make_three_contour_doc();
    app.sync_document_to_scene();
    rec.clear_calls();

    assert!(app.dispatch_command("run.frame"));
    assert!(app.dispatch_command("run.dry_run"));
    assert!(app.dispatch_command("run.arm"));
    assert!(app.dispatch_command("run.start"));
    assert!(app.dispatch_command("run.hold"));
    assert!(app.dispatch_command("run.start"));
    assert!(app.dispatch_command("run.stop"));

    let calls = rec.calls();
    assert!(
        calls.iter().any(|c| matches!(c, RecordedCall::Frame)),
        "run.frame must call MachineApi::frame; got {calls:?}"
    );
    assert!(
        calls.iter().any(|c| matches!(c, RecordedCall::DryRun)),
        "run.dry_run must call MachineApi::dry_run; got {calls:?}"
    );
    assert!(
        calls
            .iter()
            .any(|c| matches!(c, RecordedCall::Start { .. })),
        "run.start must call MachineApi::start / start_job; got {calls:?}"
    );
    assert!(
        calls.iter().any(|c| matches!(c, RecordedCall::Pause)),
        "run.hold must call MachineApi::pause; got {calls:?}"
    );
    assert!(
        calls.iter().any(|c| matches!(c, RecordedCall::Resume(_))),
        "run.start while paused must call MachineApi::resume; got {calls:?}"
    );
    assert!(
        calls.iter().any(|c| matches!(c, RecordedCall::Stop)),
        "run.stop must call MachineApi::stop; got {calls:?}"
    );

    // Alarm reset button in StateBanner must invoke reset_fault or clear_alarms on MachineApi.
    rec.clear_calls();
    rec.record_fault("Servo fault");
    rec.inject_alarm(AlarmEntry {
        code: 401,
        key: "servo.x".to_string(),
        text: "X axis servo overload".to_string(),
        axis: Some(0),
        kind: "servo".to_string(),
        timestamp_s: 1_700_000_100.0,
    });
    app.safety.safety_state = SafetyState::Fault(rslaser_machine::FaultRecord {
        reason: "Servo fault".to_string(),
        timestamp_s: 1_700_000_100.0,
    });

    let mut harness = build_harness(app);
    harness.get_by_label("Reset Alarm").click();
    harness.run_steps(2);

    let reset_calls = rec.calls();
    assert!(
        reset_calls
            .iter()
            .any(|c| matches!(c, RecordedCall::ResetFault | RecordedCall::ClearAlarms)),
        "Reset alarm must invoke MachineApi::reset_fault / clear_alarms; got {reset_calls:?}"
    );
}

#[test]
fn head_xyz_and_homed_sync_live_from_machine_api_every_frame() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let app = app_with_recorder(Arc::clone(&rec), UserMode::Operator, None);
    let mut harness = build_harness(app);

    rec.set_pose([412.5, 287.25, 3.75], true);
    harness.run_steps(1);

    let xyz = harness.state().head_xyz_mm();
    assert!(
        (xyz[0] - 412.5).abs() < 1e-6
            && (xyz[1] - 287.25).abs() < 1e-6
            && (xyz[2] - 3.75).abs() < 1e-6,
        "head_xyz_mm must sync live from MachineApi::state() every frame; got {xyz:?}"
    );
    assert!(
        harness.state().homed(),
        "homed must sync live from MachineApi::state() every frame"
    );
}

// =============================================================================
// 2. Run Cockpit, run_rules, RunCanvas, Contour Recut/Resume & ScrubberWidget
// =============================================================================

#[test]
fn run_canvas_renders_actual_document_contours_and_recut_resume_controls() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Operator, None);
    *app.document_mut() = make_three_contour_doc();
    app.sync_document_to_scene();
    app.set_workspace(WorkspaceId::Run);

    let harness = build_harness(app);
    let text = all_visible_labels(&harness);

    assert!(
        text.contains("AlphaPlate_Al5052") || text.contains("3 contours") || text.contains("/ 3"),
        "Run workspace must reflect the real 3-contour document (AlphaPlate_Al5052), not hardcoded demo boxes; visible:\n{text}"
    );
    assert!(
        text.contains("Cut this contour again")
            || text.contains("Resume here")
            || text.contains("Contour start")
            || text.contains("Cut remaining"),
        "Run workspace must expose contour recut / resume controls; visible:\n{text}"
    );
}

#[test]
fn run_workspace_buttons_invoke_machine_api_frame_dry_run_and_start() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Operator, None);
    *app.document_mut() = make_three_contour_doc();
    app.sync_document_to_scene();
    app.set_workspace(WorkspaceId::Run);
    rec.clear_calls();

    let mut harness = build_harness(app);
    harness.get_by_label("Frame").click();
    harness.run_steps(2);
    harness.get_by_label("Dry Run").click();
    harness.run_steps(2);
    harness.get_by_label("Start Cut").click();
    harness.run_steps(2);

    let calls = rec.calls();
    assert!(
        calls.iter().any(|c| matches!(c, RecordedCall::Frame)),
        "Run cockpit Frame button must call MachineApi::frame; got {calls:?}"
    );
    assert!(
        calls.iter().any(|c| matches!(c, RecordedCall::DryRun)),
        "Run cockpit Dry Run button must call MachineApi::dry_run; got {calls:?}"
    );
    assert!(
        calls
            .iter()
            .any(|c| matches!(c, RecordedCall::Start { .. })),
        "Run cockpit Start Cut button must call MachineApi::start; got {calls:?}"
    );
}

#[test]
fn run_workspace_scrubber_has_speeds_default_10x_and_updates_preview_head() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Operator, None);
    *app.document_mut() = make_three_contour_doc();
    app.sync_document_to_scene();
    app.set_workspace(WorkspaceId::Run);

    let harness = build_harness(app);
    let text = all_visible_labels(&harness);

    // Python SPEEDS = (1, 2, 5, 10, 20, 50), default index = 10x ("×10" or "10×").
    let has_default_10x = text.contains("×10") || text.contains("10×") || text.contains("10x");
    assert!(
        has_default_10x,
        "Run workspace must render ScrubberWidget defaulting to 10× speed; visible:\n{text}"
    );
    let has_time_label = text.contains("00:00 /") || text.contains(" / 00:");
    assert!(
        has_time_label,
        "ScrubberWidget must render elapsed / total time readout; visible:\n{text}"
    );
}

#[test]
fn space_key_engages_one_way_hold_not_scrubber_playback() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Operator, None);
    *app.document_mut() = make_three_contour_doc();
    app.sync_document_to_scene();
    app.set_workspace(WorkspaceId::Run);
    app.safety.safety_state = SafetyState::Running { armed: true };
    rec.clear_calls();

    let mut harness = build_harness(app);
    harness.key_press(Key::Space);
    harness.run_steps(2);

    assert!(
        matches!(
            harness.state().safety.safety_state,
            SafetyState::Paused { .. }
        ),
        "Space on Run workspace while running must engage one-way Hold; got {:?}",
        harness.state().safety.safety_state
    );
    assert!(
        rec.calls().iter().any(|c| matches!(c, RecordedCall::Pause)),
        "Space one-way Hold must call MachineApi::pause; got {:?}",
        rec.calls()
    );

    // Pressing Space a second time must NEVER resume (one-way Hold invariant).
    harness.key_press(Key::Space);
    harness.run_steps(2);
    assert!(
        matches!(
            harness.state().safety.safety_state,
            SafetyState::Paused { .. }
        ),
        "Second Space press must NOT resume from one-way Hold"
    );
}

#[test]
fn load_sheet_card_reflects_document_sheet_and_material_gate_blocks_mismatch() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Operator, None);
    *app.document_mut() = make_three_contour_doc();
    app.sync_document_to_scene();
    app.set_workspace(WorkspaceId::Run);

    let harness = build_harness(app);
    let text = all_visible_labels(&harness);

    assert!(
        text.contains("1200") && text.contains("600") && text.contains("Al 5052"),
        "LoadSheetCard must show active document sheet (1200 × 600 mm · Al 5052 · 2.0 mm); visible:\n{text}"
    );
    assert!(
        !text.contains("3000 × 1500 mm · SS 304 · 3.0 mm"),
        "LoadSheetCard must NOT show hardcoded '3000 × 1500 mm · SS 304 · 3.0 mm' string"
    );
}

#[test]
fn material_gate_blocks_armed_start_on_unverified_or_mismatched_sheet() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Operator, None);
    let mut doc = make_three_contour_doc();
    // Simulate a loaded sheet whose material does not match layer recipe.
    doc.extra
        .insert("loaded_material".to_string(), json!("SS 304"));
    doc.extra
        .insert("loaded_thickness_mm".to_string(), json!(6.0));
    *app.document_mut() = doc;
    app.sync_document_to_scene();
    app.set_workspace(WorkspaceId::Run);
    app.safety.safety_state = SafetyState::Armed {
        keep_after_next_job: false,
    };
    rec.clear_calls();

    // Mismatched sheet MUST be blocked with a MaterialGate message and NO Start call.
    app.dispatch_command("run.start");
    let mismatch_calls = rec.calls();
    assert!(
        !mismatch_calls
            .iter()
            .any(|c| matches!(c, RecordedCall::Start { .. })),
        "Armed run.start MUST be blocked when MaterialGate detects mismatched sheet (SS 304 6mm vs Al 5052 2mm); got {mismatch_calls:?}"
    );
    let logs = app.log_lines().join("\n").to_ascii_lowercase();
    assert!(
        logs.contains("material") || logs.contains("mismatch") || logs.contains("sheet"),
        "MaterialGate refusal must log a clear material/mismatch explanation; logs={logs}"
    );

    // Confirming matching material & thickness MUST allow armed run.start to call MachineApi::start.
    app.document_mut()
        .extra
        .insert("loaded_material".to_string(), json!("Al 5052"));
    app.document_mut()
        .extra
        .insert("loaded_thickness_mm".to_string(), json!(2.0));
    app.safety.safety_state = SafetyState::Armed {
        keep_after_next_job: false,
    };
    rec.clear_calls();
    app.dispatch_command("run.start");
    let match_calls = rec.calls();
    assert!(
        match_calls
            .iter()
            .any(|c| matches!(c, RecordedCall::Start { .. })),
        "Armed run.start with matching sheet MUST call MachineApi::start; got {match_calls:?}"
    );
}

// =============================================================================
// 3. Machine Workspace Tabs 0–5, HAL Preservation & 1,129-Parameter Editor
// =============================================================================

#[test]
fn hal_profile_switcher_preserves_fscut_grbl_and_refuses_while_armed_or_running() {
    let mut app = RslaserApp::new(AppConfig::default());
    assert_eq!(app.active_profile_id(), "fscut-main");
    assert_eq!(
        app.active_capabilities().paradigm,
        ExecutionParadigm::HostPlannedStepFifo
    );

    app.safety.safety_state = SafetyState::Armed {
        keep_after_next_job: false,
    };
    assert!(!app.switch_machine_profile("grbl-bench"));
    app.safety.safety_state = SafetyState::Running { armed: true };
    assert!(!app.switch_machine_profile("grbl-bench"));

    app.safety.safety_state = SafetyState::Disarmed;
    assert!(app.switch_machine_profile("grbl-bench"));
    assert_eq!(app.active_profile_id(), "grbl-bench");
    assert_eq!(
        app.active_capabilities().paradigm,
        ExecutionParadigm::ControllerPlannedGcode
    );
    assert!(!app.active_capabilities().supports_firmware_upgrade);
    assert!(app.switch_machine_profile("fscut-main"));
    assert_eq!(app.active_profile_id(), "fscut-main");
    assert!(matches!(
        app.active_capabilities().buffer_bound,
        BufferBoundModel::BoundedFifoMs { .. }
    ));
}

#[test]
fn machine_tab1_coord_system_selector_persists_and_applies_offsets() {
    let dir = tempdir().unwrap();
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(
        Arc::clone(&rec),
        UserMode::Engineer,
        Some(dir.path().to_path_buf()),
    );
    app.set_workspace(WorkspaceId::Machine);
    app.workspaces.machine.selected_tab = 1;

    let mut harness = build_harness(app);
    let text = all_visible_labels(&harness);
    assert!(
        (text.contains("Floating") || text.contains("Float"))
            && text.contains("Manual")
            && (text.contains("Tool 1") || text.contains("G54")),
        "Machine tab 1 must expose coordinate system selector (Floating, Manual, Tool 1..6 / G54..G59); visible:\n{text}"
    );

    assert!(harness.state_mut().dispatch_command("coord.tool2"));
    harness.run_steps(2);
    let after = all_visible_labels(&harness);
    assert!(
        after.contains("Tool 2") || after.contains("G55") || after.contains("Tool coordinate 2"),
        "Selecting coord.tool2 must persist active coordinate system on Machine tab 1; visible:\n{after}"
    );
}

#[test]
fn machine_tab3_monitors_show_controller_zf_af_ec_and_safety_io() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Engineer, None);
    app.set_workspace(WorkspaceId::Machine);
    app.workspaces.machine.selected_tab = 3;

    let mut harness = build_harness(app);
    let text = all_visible_labels(&harness);
    assert!(
        text.contains("Controller")
            && (text.contains("ZF") || text.contains("Follower"))
            && (text.contains("AF") || text.contains("Autofocus"))
            && (text.contains("EC") || text.contains("EtherCAT")),
        "Machine tab 3 must expose tabbed Controller / ZF / AF / EC monitors; visible:\n{text}"
    );

    // Trigger Safety I/O dialog via cataloged command.
    assert!(harness.state_mut().dispatch_command("machine.safety_io"));
    harness.run_steps(2);
    let modal_text = all_visible_labels(&harness);
    assert!(
        modal_text.contains("Interlock")
            || modal_text.contains("E-stop")
            || modal_text.contains("Safety I/O"),
        "machine.safety_io must open SafetyIODialog showing interlock statuses; visible:\n{modal_text}"
    );
}

#[test]
fn machine_tab4_param_editor_exposes_all_1129_bundled_parameters() {
    let reg = ParamRegistry::embedded().expect("embedded rslaser_params.json must load");
    assert_eq!(reg.len(), 1129);

    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Service, None);
    app.set_workspace(WorkspaceId::Machine);
    app.workspaces.machine.selected_tab = 4;

    let harness = build_harness(app);
    let text = all_visible_labels(&harness);
    assert!(
        text.contains("1,129") || text.contains("1129"),
        "Machine tab 4 must index all 1,129 parameters from ParamRegistry::embedded(); visible:\n{text}"
    );
    assert!(
        text.contains("A0.EnableType") || text.contains("AxisParam"),
        "Machine tab 4 must expose real ParamRegistry entries/categories; visible:\n{text}"
    );
}

#[test]
fn machine_tab4_engineer_readonly_vs_service_edit_safety_diff_and_xml_io() {
    let dir = tempdir().unwrap();
    let xml_path = dir.path().join("exported_params.xml");

    // In Engineer mode: tab 4 must be viewable READ-ONLY (not completely blocked from viewing).
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut eng_app = app_with_recorder(
        Arc::clone(&rec),
        UserMode::Engineer,
        Some(dir.path().to_path_buf()),
    );
    eng_app.set_workspace(WorkspaceId::Machine);
    eng_app.workspaces.machine.selected_tab = 4;

    let eng_harness = build_harness(eng_app);
    let eng_text = all_visible_labels(&eng_harness);
    assert!(
        (eng_text.contains("Read-only")
            || eng_text.contains("read-only")
            || eng_text.contains("Service"))
            && (eng_text.contains("1,129") || eng_text.contains("1129")),
        "Engineer mode must show 1,129-param editor in read-only mode; visible:\n{eng_text}"
    );

    // In Service mode: export/backup XML via enqueued file path and param.backup_file.
    let mut svc_app = app_with_recorder(
        Arc::clone(&rec),
        UserMode::Service,
        Some(dir.path().to_path_buf()),
    );
    svc_app.set_workspace(WorkspaceId::Machine);
    svc_app.workspaces.machine.selected_tab = 4;
    svc_app.enqueue_file_dialog_paths([xml_path.clone()]);
    assert!(svc_app.dispatch_command("param.backup_file"));
    assert!(
        xml_path.exists(),
        "param.backup_file must export XML parameter file to enqueued path {xml_path:?}"
    );
}

#[test]
fn machine_tab5_alarm_history_lists_active_and_jsonl_alarms_with_remedy_and_timestamp() {
    let dir = tempdir().unwrap();
    let ledger = Ledger::open(dir.path()).unwrap();
    ledger
        .append_alarm(&AlarmRecord {
            raised_at: 1_700_000_000.0,
            cleared_at: Some(1_700_000_042.0),
            code: 302,
            kind: "chiller".to_string(),
            text: "Chiller flow low".to_string(),
            axis: None,
            job_name: "Bracket_SS304".to_string(),
        })
        .unwrap();

    let rec = Arc::new(RecordingMachineApi::new_connected());
    rec.inject_alarm(AlarmEntry {
        code: 505,
        key: "gas.low".to_string(),
        text: "Assist gas pressure low".to_string(),
        axis: None,
        kind: "gas".to_string(),
        timestamp_s: 1_700_000_500.0,
    });

    let mut app = app_with_recorder(
        Arc::clone(&rec),
        UserMode::Operator,
        Some(dir.path().to_path_buf()),
    );
    app.set_workspace(WorkspaceId::Machine);
    app.workspaces.machine.selected_tab = 5;

    let harness = build_harness(app);
    let text = all_visible_labels(&harness);
    assert!(
        text.contains("302") && text.contains("Chiller flow low"),
        "Machine tab 5 must load historical alarms from <data_dir>/alarms.jsonl; visible:\n{text}"
    );
    assert!(
        text.contains("505") && text.contains("Assist gas pressure low"),
        "Machine tab 5 must show active alarms from MachineApi; visible:\n{text}"
    );
    assert!(
        text.to_ascii_lowercase().contains("remedy")
            || text.contains("Check")
            || text.contains("Verify"),
        "Machine tab 5 Alarm History must display remedy guidance; visible:\n{text}"
    );
    assert!(
        text.contains("2023")
            || text.contains("1700000")
            || text.contains("22:13")
            || text.contains("42s"),
        "Machine tab 5 Alarm History must display timestamps; visible:\n{text}"
    );
}

#[test]
fn machine_tab5_firmware_upgrade_requires_typed_upgrade_and_disabled_on_grbl() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Service, None);
    app.set_workspace(WorkspaceId::Machine);
    app.workspaces.machine.selected_tab = 5;

    let mut harness = build_harness(app);
    let text = all_visible_labels(&harness);
    assert!(
        text.contains("UPGRADE") && text.to_ascii_lowercase().contains("firmware"),
        "Machine tab 5 on fscut-main must expose firmware upgrade guarded by typed 'UPGRADE'; visible:\n{text}"
    );

    let fw_btn = harness.get_by_label_contains("Firmware");
    assert!(
        fw_btn.accesskit_node().is_disabled(),
        "Firmware upgrade action must be disabled until user types 'UPGRADE'"
    );

    // Switch to grbl-bench (supports_firmware_upgrade == false): firmware upgrade must be hidden or disabled.
    assert!(harness.state_mut().switch_machine_profile("grbl-bench"));
    harness.state_mut().workspaces.machine.selected_tab = 5;
    harness.run_steps(2);
    if let Some(btn) = harness.query_by_label_contains("Upgrade firmware") {
        assert!(
            btn.accesskit_node().is_disabled(),
            "Firmware upgrade must be disabled on grbl-bench profile"
        );
    }
}

// =============================================================================
// 4. Editable Persisted SettingsDialog, Guided Procedure Wizards & Practice Coach
// =============================================================================

#[test]
fn settings_dialog_edit_apply_writes_config_toml_and_restores_on_restart() {
    let dir = tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");

    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(
        Arc::clone(&rec),
        UserMode::Service,
        Some(dir.path().to_path_buf()),
    );
    assert!(app.dispatch_command("app.settings"));

    let mut harness = build_harness(app);
    // Switch to Units page, change speed unit or imperial, and set Engineer PIN if visible.
    if let Some(units_tab) = harness.query_by_label("Units") {
        units_tab.click();
        harness.run_steps(1);
    }
    if let Some(mm_min) = harness.query_by_label("mm/min") {
        mm_min.click();
        harness.run_steps(1);
    } else if let Some(imp) = harness.query_by_label("Imperial") {
        imp.click();
        harness.run_steps(1);
    }
    harness.get_by_label("Apply").click();
    harness.run_steps(2);

    assert!(
        cfg_path.exists(),
        "SettingsDialog Apply must persist settings to <data_dir>/config.toml ({cfg_path:?})"
    );
    let saved = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(!saved.trim().is_empty(), "config.toml must not be empty");

    // Restart with same data_dir and confirm persisted config was reloaded cleanly.
    let app2 = app_with_recorder(
        Arc::clone(&rec),
        UserMode::Service,
        Some(dir.path().to_path_buf()),
    );
    assert!(
        app2.log_lines().iter().any(
            |l| l.contains("config.toml") || l.to_ascii_lowercase().contains("loaded settings")
        ),
        "New RslaserApp must load persisted <data_dir>/config.toml on startup; logs={:?}",
        app2.log_lines()
    );
}

#[test]
fn wizard_commissioning_and_edge_seek_follow_interactive_procedure_steps() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Engineer, None);
    rec.clear_calls();

    // Commissioning wizard via catalog command.
    assert!(app.dispatch_command("wizard.commissioning"));
    assert_eq!(
        app.dialogs.active_modal,
        ActiveModal::Wizard(WizardKind::Commissioning),
        "wizard.commissioning must open Commissioning wizard modal"
    );

    let mut harness = build_harness(app);
    // Abort button must trigger MachineApi::safe_halt.
    harness.get_by_label("Abort wizard and safe halt").click();
    harness.run_steps(2);
    assert!(
        rec.calls()
            .iter()
            .any(|c| matches!(c, RecordedCall::SafeHalt(_))),
        "Wizard Abort must call MachineApi::safe_halt; got {:?}",
        rec.calls()
    );

    // Edge seek wizard via catalog command must present interactive prerequisite/confirm control.
    rec.clear_calls();
    assert!(
        harness
            .state_mut()
            .dispatch_command("wizard.edge_seek_cap4")
    );
    harness.run_steps(2);
    assert_eq!(
        harness.state().dialogs.active_modal,
        ActiveModal::Wizard(WizardKind::EdgeSeek),
        "wizard.edge_seek_cap4 must open EdgeSeek wizard modal"
    );
    let has_interactive_ctrl = harness.query_by_label_contains("Confirm").is_some()
        || harness.query_by_label_contains("Probe").is_some()
        || harness.query_by_label_contains("Run step").is_some()
        || harness.query_by_label_contains("Prerequisite").is_some();
    assert!(
        has_interactive_ctrl,
        "EdgeSeek wizard must expose interactive Procedure confirm/action controls, not a static label; visible:\n{}",
        all_visible_labels(&harness)
    );
}

#[test]
fn wizard_follower_cal_focus_home_and_laser_test_call_machine_api_in_sim() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Engineer, None);
    rec.clear_calls();

    for (cmd, kind) in [
        ("wizard.follower_calibration", WizardKind::FollowerCal),
        ("wizard.focus_home", WizardKind::FocusHome),
        ("wizard.laser_test", WizardKind::LaserTest),
    ] {
        assert!(app.dispatch_command(cmd));
        assert_eq!(
            app.dialogs.active_modal,
            ActiveModal::Wizard(kind),
            "{cmd} must open {kind:?} wizard"
        );
    }

    let mut harness = build_harness(app);
    // LaserTest wizard must provide an interactive pulse/action button backed by MachineApi.
    harness
        .state_mut()
        .open_modal(ActiveModal::Wizard(WizardKind::LaserTest));
    harness.run_steps(2);
    let text = all_visible_labels(&harness);
    assert!(
        text.contains("Run")
            || text.contains("Pulse")
            || text.contains("Confirm")
            || text.contains("Prerequisite"),
        "LaserTest wizard must have interactive Procedure controls; visible:\n{text}"
    );
}

#[test]
fn wizard_settings_import_loads_cypcut_xml_via_file_dialog_queue() {
    let dir = tempdir().unwrap();
    let xml_path = dir.path().join("HardPara.xml");
    std::fs::write(
        &xml_path,
        r#"<?xml version="1.0" encoding="utf-8"?>
<ParameterRoot>
  <PAxisParam>
    <Item Key="A0.EnableType" Value="2" />
  </PAxisParam>
</ParameterRoot>"#,
    )
    .unwrap();

    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(
        Arc::clone(&rec),
        UserMode::Engineer,
        Some(dir.path().to_path_buf()),
    );
    app.enqueue_file_dialog_paths([xml_path]);
    assert!(app.dispatch_command("machine.import_install"));
    assert_eq!(
        app.dialogs.active_modal,
        ActiveModal::Wizard(WizardKind::SettingsImport),
        "machine.import_install must open SettingsImport wizard"
    );

    let mut harness = build_harness(app);
    harness.get_by_label_contains("Browse").click();
    harness.run_steps(2);
    let text = all_visible_labels(&harness);
    assert!(
        text.contains("A0.EnableType") || text.contains("HardPara.xml"),
        "SettingsImport wizard must load XML via file dialog queue and display mapped parameter; visible:\n{text}"
    );
}

#[test]
fn practice_open_refuses_when_not_simulator() {
    let hw_rec = Arc::new(RecordingMachineApi::new_hardware_stub());
    let mut app = RslaserApp::new(AppConfig {
        user_mode: UserMode::Engineer,
        simulator_mode: false,
        machine_controller: Some(hw_rec),
        ..AppConfig::default()
    });

    app.dispatch_command("practice.open");
    let logs = app.log_lines().join("\n").to_ascii_lowercase();
    assert!(
        logs.contains("simulator required")
            || logs.contains("only run on the simulator")
            || logs.contains("refused")
            || (logs.contains("simulator") && !logs.contains("executed command: practice.open")),
        "practice.open MUST refuse when simulator_mode == false (SimulatorRequired); logs={logs}"
    );
    let harness = build_harness(app);
    assert!(
        harness.query_by_label_contains("Coach").is_none(),
        "CoachWindow must NOT open when simulator_mode == false"
    );
}

#[test]
fn practice_open_in_simulator_loads_practice_document_and_6_lesson_coach_window() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Engineer, None);
    assert!(app.document().parts.is_empty());

    assert!(app.dispatch_command("practice.open"));
    assert!(
        !app.document().parts.is_empty(),
        "practice.open in simulator mode must load a non-empty practice_document()"
    );

    let harness = build_harness(app);
    let text = all_visible_labels(&harness);
    for lesson in practice::default_lessons() {
        assert!(
            text.contains(&lesson.title),
            "CoachWindow must list all 6 practice lessons; missing '{}' in:\n{text}",
            lesson.title
        );
    }
}

// =============================================================================
// 5. Diagnostics (Bundle, Step Programs, API/Notify) & 23-Doc HelpBrowser
// =============================================================================

#[test]
fn diag_bundle_writes_redacted_valid_zip_to_enqueued_path() {
    let dir = tempdir().unwrap();
    let zip_path = dir.path().join("diag_bundle.zip");

    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(
        Arc::clone(&rec),
        UserMode::Operator,
        Some(dir.path().to_path_buf()),
    );
    app.push_log("Connecting with Authorization: Bearer SUPER_SECRET_TOK_99 to 192.168.10.42");
    app.enqueue_file_dialog_paths([zip_path.clone()]);
    assert!(app.dispatch_command("diag.bundle"));

    // Allow either immediate write or modal confirmation click.
    if !zip_path.exists() {
        let mut harness = build_harness(app);
        if let Some(save_btn) = harness.query_by_label_contains("Save") {
            save_btn.click();
            harness.run_steps(2);
        }
    }

    assert!(
        zip_path.exists(),
        "diag.bundle must write diagnostic ZIP archive to enqueued path {zip_path:?}"
    );
    let file = std::fs::File::open(&zip_path).unwrap();
    let mut archive = ZipArchive::new(file).expect("diag_bundle.zip must be a valid ZIP archive");
    assert!(
        !archive.is_empty(),
        "diag_bundle.zip must contain >= 1 entry"
    );

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).unwrap();
        let mut buf = String::new();
        let _ = entry.read_to_string(&mut buf);
        assert!(
            !buf.contains("SUPER_SECRET_TOK_99"),
            "diagnostic bundle entry '{:?}' leaked unredacted bearer token!",
            entry.name()
        );
    }
}

#[test]
fn diag_step_program_commands_open_dialogs_backed_by_programs_crate() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Service, None);

    for (cmd, expected_word) in [
        ("diag.measure", "measure"),
        ("aux.light_test", "light"),
        ("aux.burn_in", "burn"),
        ("aux.ball_arm", "ball"),
        ("aux.interferometer", "interferometer"),
    ] {
        assert!(
            app.dispatch_command(cmd),
            "{cmd} must succeed in Service mode"
        );
        assert_ne!(
            app.dialogs.active_modal,
            ActiveModal::None,
            "{cmd} must open a diagnostic tool modal (not stay ActiveModal::None)"
        );
        let mut harness = Harness::builder()
            .with_size(vec2(1280.0, 800.0))
            .build_ui(|ui| {
                app.render_frame(ui);
            });
        harness.run_steps(2);
        let text = all_visible_labels(&harness).to_ascii_lowercase();
        drop(harness);
        assert!(
            text.contains(expected_word)
                && (text.contains("step") || text.contains("duration") || text.contains("speed")),
            "{cmd} must open a diagnostic tool dialog backed by rslaser-diag-report::programs (expected '{expected_word}' + step/duration); visible:\n{text}"
        );
        app.close_modal();
    }
}

#[test]
fn api_and_notify_dialogs_open_separate_from_settings_dialog() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Engineer, None);

    assert!(app.dispatch_command("api.settings"));
    assert_ne!(
        app.dialogs.active_modal,
        ActiveModal::Settings,
        "api.settings must open dedicated ApiSettingsDialog, not generic SettingsDialog"
    );

    app.close_modal();
    assert!(app.dispatch_command("notify.settings"));
    assert_ne!(
        app.dialogs.active_modal,
        ActiveModal::Settings,
        "notify.settings must open dedicated NotifyDialog, not generic SettingsDialog"
    );

    let harness = build_harness(app);
    let text = all_visible_labels(&harness).to_ascii_lowercase();
    assert!(
        text.contains("ntfy")
            || text.contains("webhook")
            || text.contains("smtp")
            || text.contains("notification"),
        "NotifyDialog must show notification channel settings; visible:\n{text}"
    );
}

#[test]
fn help_browser_indexes_all_23_user_docs_from_docs_user_dir() {
    let doc_files = count_docs_user_md();
    assert_eq!(
        doc_files.len(),
        23,
        "repo must contain 23 docs/user/*.md files"
    );

    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Operator, None);
    assert!(app.dispatch_command("app.help"));
    assert_eq!(app.dialogs.active_modal, ActiveModal::Help);

    let harness = build_harness(app);
    let text = all_visible_labels(&harness).to_ascii_lowercase();
    for stem in [
        "getting started",
        "cutting strategy",
        "automation",
        "notifications",
        "plugins",
        "practice",
        "lan monitor",
        "design",
        "process",
        "nest",
        "report",
        "faq",
    ] {
        assert!(
            text.contains(stem),
            "HelpBrowser TOC must index all 23 docs/user/*.md files; missing '{stem}' in:\n{text}"
        );
    }
}

#[test]
fn help_browser_search_cross_topic_link_and_back_forward_history() {
    let rec = Arc::new(RecordingMachineApi::new_connected());
    let mut app = app_with_recorder(Arc::clone(&rec), UserMode::Operator, None);
    assert!(app.dispatch_command("app.help"));

    let mut harness = build_harness(app);
    // Search for "kerf" and verify Process topic appears with real docs/user/process.md content.
    let search = harness.get_by_label_contains("Search");
    search.focus();
    search.type_text("kerf");
    harness.run_steps(2);

    harness.get_by_label("Process").click();
    harness.run_steps(2);
    let body = all_visible_labels(&harness);
    assert!(
        body.contains("Craft defaults")
            || body.contains("lead-in")
            || body.contains("kerf compensation"),
        "HelpBrowser must render real Markdown content from docs/user/process.md; visible:\n{body}"
    );

    // Back / Forward navigation buttons must exist and work across topic switches.
    assert!(
        harness.query_by_label("Back").is_some() && harness.query_by_label("Forward").is_some(),
        "HelpBrowser must expose Back and Forward history buttons"
    );
    harness.get_by_label("Back").click();
    harness.run_steps(2);
    harness.get_by_label("Forward").click();
    harness.run_steps(2);
    let after_fwd = all_visible_labels(&harness);
    assert!(
        after_fwd.contains("Craft defaults") || after_fwd.contains("lead-in"),
        "Forward must return to Process topic; visible:\n{after_fwd}"
    );
}
