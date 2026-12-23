//! Tests verifying `RslaserApp` and `Machine -> Connection` HAL profile display,
//! capability-driven adaptation, `AutonomousSpool` amber warning banner, and armed/running
//! profile switch refusal.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use rslaser_hal::{BufferBoundModel, ExecutionParadigm};
use rslaser_machine::SafetyState;
use rslaser_ui::{AppConfig, RslaserApp, WorkspaceId};
use std::borrow::Cow;

#[test]
fn machine_profile_switch_refused_while_armed_running_or_paused() {
    let mut app = RslaserApp::new(AppConfig::default());
    assert_eq!(app.active_profile_id(), "fscut-main");
    assert_eq!(
        app.active_capabilities().paradigm,
        ExecutionParadigm::HostPlannedStepFifo
    );

    for locked_state in [
        SafetyState::Armed {
            keep_after_next_job: false,
        },
        SafetyState::Running { armed: true },
        SafetyState::Paused {
            armed: false,
            has_breakpoint: true,
        },
    ] {
        app.safety.safety_state = locked_state;
        assert!(!app.switch_machine_profile("grbl-bench"));
        assert_eq!(app.active_profile_id(), "fscut-main");
        assert!(
            app.log_lines()
                .iter()
                .any(|l| l == "Profile switch refused while machine is armed or running")
        );
    }

    // Disarmed allows switching cleanly and updates capabilities.
    app.safety.safety_state = SafetyState::Disarmed;
    assert!(app.switch_machine_profile("grbl-bench"));
    assert_eq!(app.active_profile_id(), "grbl-bench");
    assert_eq!(
        app.active_capabilities().paradigm,
        ExecutionParadigm::ControllerPlannedGcode
    );
    assert_eq!(
        app.workspaces.machine.connection.endpoint_display,
        "serial:///dev/ttyUSB0?baud=115200&data_bits=8&parity=none&stop_bits=1&flow_control=none"
    );
}

#[test]
fn connection_tab_displays_profile_and_autonomous_spool_warning() {
    let mut app = RslaserApp::new(AppConfig::default());
    app.set_workspace(WorkspaceId::Machine);
    app.workspaces.machine.selected_tab = 0;
    app.workspaces.machine.connection.buffer_bound = BufferBoundModel::AutonomousSpool {
        warning: Cow::Borrowed("external relay required"),
    };

    let mut harness = Harness::new_ui(move |ui| {
        app.render_frame(ui);
    });
    harness.run();

    assert!(
        harness
            .query_by_label_contains("udp://10.1.1.168:502")
            .is_some()
    );
    assert!(
        harness
            .query_by_label_contains("HostPlannedStepFifo")
            .is_some()
    );
    assert!(
        harness
            .query_by_label_contains("WARNING (AutonomousSpool)")
            .is_some()
    );
    assert!(
        harness
            .query_by_label_contains("external relay required")
            .is_some()
    );
}
