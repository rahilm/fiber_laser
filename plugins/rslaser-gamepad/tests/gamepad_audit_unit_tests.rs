//! Focused tests for Wave 2 Gamepad version bump, E-Stop disconnect latch, and MPG tick liveness.

use rslaser_plugin_gamepad::{
    BackendPoll, GamepadMpgConfig, MpgInterlockState, MpgSafetyEngine, PLUGIN_VERSION,
    VirtualGamepadBackend, describe_metadata,
};

#[test]
fn gamepad_version_is_bumped_to_0_2_0() {
    assert_eq!(PLUGIN_VERSION, "0.2.0");
    assert_eq!(describe_metadata()["version"], "0.2.0");
}

#[test]
fn estop_latched_persists_while_controller_disconnected() {
    let mut engine = MpgSafetyEngine::new(GamepadMpgConfig::default());
    let _ = engine.trigger_estop_from_ui("test e-stop");
    assert_eq!(engine.interlock(), MpgInterlockState::EStopLatched);

    let disconnected = BackendPoll {
        devices: Vec::new(),
        active_device_id: None,
        connected: false,
        state: None,
        disconnected_event: true,
        device_changed: true,
    };
    let machine = rslaser_plugin_gamepad::GamepadMachineSnapshot::default();
    let out = engine.tick(&disconnected, &machine, 10);
    assert_eq!(out.interlock, MpgInterlockState::EStopLatched);
}

#[test]
fn mpg_tick_age_tracks_manual_step_progress() {
    let (backend, _handle) = VirtualGamepadBackend::pair();
    let sink = std::sync::Arc::new(rslaser_plugin_gamepad::IpcControlSink::new(
        rslaser_plugin_gamepad::IpcWriter::new(Box::new(std::io::sink())),
    ));
    let svc = rslaser_plugin_gamepad::GamepadPendantService::new_manual(
        Box::new(backend),
        sink,
        GamepadMpgConfig::default(),
    );
    svc.step_once(0);
    assert!(svc.mpg_tick_age_ms() < 500);
}
