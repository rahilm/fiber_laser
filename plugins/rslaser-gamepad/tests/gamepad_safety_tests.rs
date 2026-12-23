use parking_lot::Mutex;
use proptest::prelude::*;
use rslaser_plugin_gamepad::{
    BackendPoll, BatteryStatus, ButtonMask, ControllerPreset, DeviceId, DriverPreference,
    GamepadBackend, GamepadButton, GamepadControlSink, GamepadDeviceInfo, GamepadDriverKind,
    GamepadMachineSnapshot, GamepadMpgConfig, GamepadPendantService, GilrsBackend, JOY_POVCENTERED,
    JOY_RETURNALL, JogAxisPolicy, JoyCapsRange, MpgAxis, MpgCommand, MpgInterlockState, MpgJogMode,
    MpgSafetyEngine, NativeGamepadBackend, NeutralLatchReason, RawGamepadState, RawJoyInfoEx,
    VirtualGamepadBackend, apply_expo_curve, button_label, decode_pov_hat, decode_winmm_buttons,
    decode_winmm_joyinfoex, normalize_axis_u32, pressed_button_numbers,
};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Default)]
struct RecordingState {
    machine: GamepadMachineSnapshot,
    head_x: f64,
    head_y: f64,
    head_z: f64,
    head_w: f64,
    halts: Vec<String>,
    jog_stops: Vec<Option<MpgAxis>>,
    keepalives: u64,
    pauses: u64,
    homes: u64,
}

struct RecordingControlSink {
    inner: Mutex<RecordingState>,
}

impl RecordingControlSink {
    fn connected_idle() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(RecordingState {
                machine: idle_machine(),
                ..RecordingState::default()
            }),
        })
    }

    fn halts(&self) -> Vec<String> {
        self.inner.lock().halts.clone()
    }

    fn jog_stops(&self) -> Vec<Option<MpgAxis>> {
        self.inner.lock().jog_stops.clone()
    }

    fn head_x(&self) -> f64 {
        self.inner.lock().head_x
    }

    fn red_light_on(&self) -> bool {
        self.inner.lock().machine.red_light_on
    }
}

impl GamepadControlSink for RecordingControlSink {
    fn machine_snapshot(&self) -> GamepadMachineSnapshot {
        self.inner.lock().machine
    }

    fn emergency_stop(&self, reason: &str) {
        self.inner.lock().halts.push(reason.to_string());
    }

    fn pause_job(&self) {
        self.inner.lock().pauses += 1;
    }

    fn jog_start(&self, _axis: MpgAxis, _direction: i32, _fast: bool) {}

    fn jog_stop(&self, axis: Option<MpgAxis>) {
        self.inner.lock().jog_stops.push(axis);
    }

    fn jog_keepalive(&self) {
        self.inner.lock().keepalives += 1;
    }

    fn jog_step(&self, axis: MpgAxis, direction: i32, step_mm: f64, _fast: bool) {
        let delta = if direction > 0 { step_mm } else { -step_mm };
        let mut st = self.inner.lock();
        match axis {
            MpgAxis::X => st.head_x += delta,
            MpgAxis::Y => st.head_y += delta,
            MpgAxis::Z => st.head_z += delta,
            MpgAxis::W => st.head_w += delta,
            MpgAxis::Off => {}
        }
    }

    fn set_red_light(&self, on: bool) -> Result<(), String> {
        self.inner.lock().machine.red_light_on = on;
        Ok(())
    }

    fn home_xy(&self) {
        let mut st = self.inner.lock();
        st.homes += 1;
        st.head_x = 0.0;
        st.head_y = 0.0;
    }
}

fn idle_machine() -> GamepadMachineSnapshot {
    GamepadMachineSnapshot {
        connected: true,
        faulted: false,
        armed: false,
        homed: true,
        require_homed: false,
        job_busy: false,
        red_light_on: false,
    }
}

fn make_poll(
    state: RawGamepadState,
    device_changed: bool,
    disconnected_event: bool,
) -> BackendPoll {
    let info = GamepadDeviceInfo {
        id: DeviceId(1),
        name: "Test Xbox Controller".to_string(),
        vendor_id: Some(0x045E),
        product_id: Some(0x02EA),
        driver: GamepadDriverKind::Virtual,
        driver_label: "Virtual".to_string(),
        battery: BatteryStatus::Wired,
    };
    BackendPoll {
        devices: vec![info],
        active_device_id: Some(DeviceId(1)),
        connected: true,
        state: Some(state),
        disconnected_event,
        device_changed,
    }
}

fn disconnected_poll(disconnected_event: bool) -> BackendPoll {
    BackendPoll {
        devices: Vec::new(),
        active_device_id: None,
        connected: false,
        state: None,
        disconnected_event,
        device_changed: disconnected_event,
    }
}

fn state_with(seq: u64, buttons: &[GamepadButton], lx: f32, ly: f32) -> RawGamepadState {
    let mut pressed = ButtonMask::EMPTY;
    for &b in buttons {
        pressed.insert(b);
    }
    RawGamepadState {
        left_x: lx,
        left_y: ly,
        pressed,
        report_seq: seq,
        timestamp_ms: seq * 10,
        ..RawGamepadState::default()
    }
}

fn select_axis(
    engine: &mut MpgSafetyEngine,
    machine: &GamepadMachineSnapshot,
    seq: &mut u64,
    now_ms: u64,
    shift: bool,
    btn: GamepadButton,
) {
    let mut btns = vec![btn];
    if shift {
        btns.push(GamepadButton::RightTrigger2);
    }
    *seq += 1;
    let _ = engine.tick(
        &make_poll(state_with(*seq, &btns, 0.0, 0.0), false, false),
        machine,
        now_ms,
    );
    *seq += 1;
    let _ = engine.tick(
        &make_poll(state_with(*seq, &[], 0.0, 0.0), false, false),
        machine,
        now_ms + 10,
    );
}

#[test]
fn deadman_required_and_single_tick_release_halt() {
    let mut engine = MpgSafetyEngine::new(GamepadMpgConfig::default());
    let machine = idle_machine();
    let mut seq = 0u64;

    // Connect neutral & select X.
    seq += 1;
    let out = engine.tick(
        &make_poll(state_with(seq, &[], 0.0, 0.0), true, false),
        &machine,
        0,
    );
    assert_eq!(out.active_axis, MpgAxis::Off);
    assert_eq!(out.interlock, MpgInterlockState::AxisOff);

    select_axis(
        &mut engine,
        &machine,
        &mut seq,
        10,
        false,
        GamepadButton::West,
    );
    assert_eq!(engine.active_axis(), MpgAxis::X);

    // Push stick without deadman -> NO motion.
    seq += 1;
    let out = engine.tick(
        &make_poll(state_with(seq, &[], 1.0, 0.0), false, false),
        &machine,
        30,
    );
    assert!(out.commands.is_empty());
    assert_eq!(out.interlock, MpgInterlockState::DeadmanReleased);

    // Return to neutral, hold deadman, then deflect -> starts SLOW jog.
    seq += 1;
    let _ = engine.tick(
        &make_poll(state_with(seq, &[], 0.0, 0.0), false, false),
        &machine,
        40,
    );
    seq += 1;
    let out = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 0.0, 0.0),
            false,
            false,
        ),
        &machine,
        50,
    );
    assert!(out.commands.is_empty());
    assert!(matches!(
        out.interlock,
        MpgInterlockState::Ready {
            axis: MpgAxis::X,
            ..
        }
    ));

    seq += 1;
    let out = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 0.9, 0.0),
            false,
            false,
        ),
        &machine,
        60,
    );
    assert_eq!(
        out.commands,
        vec![MpgCommand::JogStart {
            axis: MpgAxis::X,
            direction: 1,
            fast: false
        }]
    );

    // Release deadman while stick is STILL deflected -> halts in 1 tick!
    seq += 1;
    let out = engine.tick(
        &make_poll(state_with(seq, &[], 0.9, 0.0), false, false),
        &machine,
        70,
    );
    assert_eq!(out.commands, vec![MpgCommand::JogStop { axis: None }]);
    assert!(!engine.is_jogging());
    assert_eq!(out.interlock, MpgInterlockState::DeadmanReleased);
}

#[test]
fn neutral_return_anti_jump_latches_and_recovers() {
    let machine = idle_machine();

    // Case A: pre-deflected stick when pressing deadman.
    {
        let mut engine = MpgSafetyEngine::new(GamepadMpgConfig::default());
        let mut seq = 0u64;
        select_axis(
            &mut engine,
            &machine,
            &mut seq,
            0,
            false,
            GamepadButton::West,
        );

        seq += 1;
        let _ = engine.tick(
            &make_poll(state_with(seq, &[], 0.85, 0.0), false, false),
            &machine,
            30,
        );
        seq += 1;
        let out = engine.tick(
            &make_poll(
                state_with(seq, &[GamepadButton::LeftBumper], 0.85, 0.0),
                false,
                false,
            ),
            &machine,
            40,
        );
        assert!(out.commands.is_empty());
        assert_eq!(
            out.interlock,
            MpgInterlockState::NeutralReturnRequired(
                NeutralLatchReason::DeadmanEngagedWhileDeflected
            )
        );

        // Still deflected -> stays latched.
        seq += 1;
        let out = engine.tick(
            &make_poll(
                state_with(seq, &[GamepadButton::LeftBumper], 0.85, 0.0),
                false,
                false,
            ),
            &machine,
            50,
        );
        assert!(out.commands.is_empty());
        assert!(matches!(
            out.interlock,
            MpgInterlockState::NeutralReturnRequired(_)
        ));

        // Return to center for 1 tick -> clears latch.
        seq += 1;
        let out = engine.tick(
            &make_poll(
                state_with(seq, &[GamepadButton::LeftBumper], 0.0, 0.0),
                false,
                false,
            ),
            &machine,
            60,
        );
        assert!(out.commands.is_empty());

        // Next tick deflect -> jog starts cleanly!
        seq += 1;
        let out = engine.tick(
            &make_poll(
                state_with(seq, &[GamepadButton::LeftBumper], 0.85, 0.0),
                false,
                false,
            ),
            &machine,
            70,
        );
        assert_eq!(
            out.commands,
            vec![MpgCommand::JogStart {
                axis: MpgAxis::X,
                direction: 1,
                fast: false
            }]
        );
    }

    // Case B: pre-held D-Pad when pressing deadman.
    {
        let mut engine = MpgSafetyEngine::new(GamepadMpgConfig::default());
        let mut seq = 0u64;
        select_axis(
            &mut engine,
            &machine,
            &mut seq,
            0,
            false,
            GamepadButton::West,
        );
        seq += 1;
        let _ = engine.tick(
            &make_poll(
                state_with(seq, &[GamepadButton::DPadRight], 0.0, 0.0),
                false,
                false,
            ),
            &machine,
            30,
        );
        seq += 1;
        let out = engine.tick(
            &make_poll(
                state_with(
                    seq,
                    &[GamepadButton::LeftBumper, GamepadButton::DPadRight],
                    0.0,
                    0.0,
                ),
                false,
                false,
            ),
            &machine,
            40,
        );
        assert!(out.commands.is_empty());
        assert_eq!(
            out.interlock,
            MpgInterlockState::NeutralReturnRequired(
                NeutralLatchReason::DeadmanEngagedWhileDeflected
            )
        );
    }

    // Case C: controller hot-plug with stick deflected.
    {
        let mut engine = MpgSafetyEngine::new(GamepadMpgConfig::default());
        let out = engine.tick(
            &make_poll(
                state_with(1, &[GamepadButton::LeftBumper], 0.0, 1.0),
                true,
                false,
            ),
            &machine,
            0,
        );
        assert!(out.commands.is_empty());
        assert_eq!(
            out.interlock,
            MpgInterlockState::NeutralReturnRequired(
                NeutralLatchReason::ControllerConnectedWhileDeflected
            )
        );
    }

    // Case D: axis switch attempt while stick deflected refuses switch and latches.
    {
        let mut engine = MpgSafetyEngine::new(GamepadMpgConfig::default());
        let mut seq = 0u64;
        select_axis(
            &mut engine,
            &machine,
            &mut seq,
            0,
            false,
            GamepadButton::West,
        );
        seq += 1;
        let out = engine.tick(
            &make_poll(
                state_with(
                    seq,
                    &[
                        GamepadButton::LeftBumper,
                        GamepadButton::RightTrigger2,
                        GamepadButton::North,
                    ],
                    0.7,
                    0.0,
                ),
                false,
                false,
            ),
            &machine,
            40,
        );
        assert!(out.commands.is_empty());
        assert_eq!(engine.active_axis(), MpgAxis::X);
        assert_eq!(
            out.interlock,
            MpgInterlockState::NeutralReturnRequired(NeutralLatchReason::AxisChangedWhileDeflected)
        );
    }

    // Case E: plugin disabled -> enabled while deflected latches.
    {
        let mut engine = MpgSafetyEngine::new(GamepadMpgConfig::default());
        let mut cfg = engine.config().clone();
        cfg.enabled = false;
        let _ = engine.set_config(cfg.clone());
        let _ = engine.tick(
            &make_poll(state_with(1, &[], 0.9, 0.0), false, false),
            &machine,
            0,
        );
        cfg.enabled = true;
        let _ = engine.set_config(cfg);
        let out = engine.tick(
            &make_poll(state_with(2, &[], 0.9, 0.0), false, false),
            &machine,
            10,
        );
        assert_eq!(
            out.interlock,
            MpgInterlockState::NeutralReturnRequired(
                NeutralLatchReason::PluginEnabledWhileDeflected
            )
        );
    }

    // Case F: active device switched while deflected.
    {
        let mut engine = MpgSafetyEngine::new(GamepadMpgConfig::default());
        let _ = engine.tick(
            &make_poll(state_with(1, &[], 0.0, 0.0), true, false),
            &machine,
            0,
        );
        let out = engine.tick(
            &make_poll(state_with(2, &[], 0.0, -0.8), true, false),
            &machine,
            10,
        );
        assert_eq!(
            out.interlock,
            MpgInterlockState::NeutralReturnRequired(
                NeutralLatchReason::DeviceSwitchedWhileDeflected
            )
        );
    }

    // Case G: mode switch while deflected.
    {
        let mut engine = MpgSafetyEngine::new(GamepadMpgConfig::default());
        let mut seq = 0u64;
        select_axis(
            &mut engine,
            &machine,
            &mut seq,
            0,
            false,
            GamepadButton::West,
        );
        seq += 1;
        let out = engine.tick(
            &make_poll(
                state_with(seq, &[GamepadButton::LeftThumb], 0.6, 0.0),
                false,
                false,
            ),
            &machine,
            40,
        );
        assert_eq!(out.jog_mode, MpgJogMode::Step);
        assert_eq!(
            out.interlock,
            MpgInterlockState::NeutralReturnRequired(NeutralLatchReason::ModeChangedWhileDeflected)
        );
    }
}

#[test]
fn unconditional_estop_works_without_deadman_in_all_states() {
    for estop_btn in [GamepadButton::East, GamepadButton::Select] {
        // 1. Idle & AxisOff (no deadman)
        let mut engine = MpgSafetyEngine::new(GamepadMpgConfig::default());
        let machine = idle_machine();
        let out = engine.tick(
            &make_poll(state_with(1, &[estop_btn], 0.0, 0.0), true, false),
            &machine,
            0,
        );
        assert_eq!(
            out.commands,
            vec![MpgCommand::EmergencyStop {
                reason: "gamepad MPG E-Stop".to_string()
            }]
        );
        assert_eq!(out.active_axis, MpgAxis::Off);
        assert_eq!(out.interlock, MpgInterlockState::EStopLatched);

        // Stays latched while E-Stop or Deadman or stick is held.
        let out = engine.tick(
            &make_poll(
                state_with(2, &[GamepadButton::LeftBumper], 0.0, 0.0),
                false,
                false,
            ),
            &machine,
            10,
        );
        assert_eq!(out.interlock, MpgInterlockState::EStopLatched);

        // Clears once all released & centered.
        let out = engine.tick(
            &make_poll(state_with(3, &[], 0.0, 0.0), false, false),
            &machine,
            20,
        );
        assert_eq!(out.interlock, MpgInterlockState::AxisOff);
        let out = engine.tick(
            &make_poll(state_with(4, &[], 0.0, 0.0), false, false),
            &machine,
            30,
        );
        assert_eq!(out.interlock, MpgInterlockState::AxisOff);

        // 2. While actively jogging -> stops jog AND emits E-Stop, resets axis to Off.
        let mut seq = 10u64;
        select_axis(
            &mut engine,
            &machine,
            &mut seq,
            40,
            false,
            GamepadButton::North,
        );
        seq += 1;
        let _ = engine.tick(
            &make_poll(
                state_with(seq, &[GamepadButton::LeftBumper], 0.0, 0.0),
                false,
                false,
            ),
            &machine,
            70,
        );
        seq += 1;
        let _ = engine.tick(
            &make_poll(
                state_with(seq, &[GamepadButton::LeftBumper], 0.0, 0.8),
                false,
                false,
            ),
            &machine,
            80,
        );
        assert!(engine.is_jogging());
        seq += 1;
        let out = engine.tick(
            &make_poll(state_with(seq, &[estop_btn], 0.0, 0.8), false, false),
            &machine,
            90,
        );
        assert_eq!(
            out.commands,
            vec![
                MpgCommand::JogStop { axis: None },
                MpgCommand::EmergencyStop {
                    reason: "gamepad MPG E-Stop".to_string()
                }
            ]
        );
        assert_eq!(out.active_axis, MpgAxis::Off);

        // 3. While job_busy (no deadman) -> still fires E-Stop!
        let busy = GamepadMachineSnapshot {
            job_busy: true,
            ..idle_machine()
        };
        seq += 1;
        let _ = engine.tick(
            &make_poll(state_with(seq, &[], 0.0, 0.0), false, false),
            &busy,
            100,
        );
        seq += 1;
        let out = engine.tick(
            &make_poll(state_with(seq, &[estop_btn], 0.0, 0.0), false, false),
            &busy,
            110,
        );
        assert_eq!(
            out.commands,
            vec![MpgCommand::EmergencyStop {
                reason: "gamepad MPG E-Stop".to_string()
            }]
        );
    }

    // Verify RecordingControlSink receives emergency_stop via GamepadControlSink.
    let rec = RecordingControlSink::connected_idle();
    let (backend, handle) = VirtualGamepadBackend::pair();
    let id = handle.connect_default("Virtual Pad");
    let svc = GamepadPendantService::new_manual(
        Box::new(backend),
        rec.clone(),
        GamepadMpgConfig::default(),
    );
    svc.step_once(0);
    handle.update_state(id, |s| s.pressed.insert(GamepadButton::East));
    let snap = svc.step_once(10);
    assert_eq!(snap.interlock, MpgInterlockState::EStopLatched);
    assert_eq!(snap.active_axis, MpgAxis::Off);
    assert!(!rec.halts().is_empty());
    assert!(rec.halts()[0].contains("E-Stop"));
}

#[test]
fn disconnect_and_stale_report_watchdog_auto_halt() {
    let mut cfg = GamepadMpgConfig::default();
    cfg.watchdog_timeout_ms = 150;
    cfg.keepalive_interval_ms = 50;
    let machine = idle_machine();

    // 1. Cable yank disconnect auto-halt.
    {
        let mut engine = MpgSafetyEngine::new(cfg.clone());
        let mut seq = 0u64;
        select_axis(
            &mut engine,
            &machine,
            &mut seq,
            0,
            false,
            GamepadButton::West,
        );
        seq += 1;
        let _ = engine.tick(
            &make_poll(
                state_with(seq, &[GamepadButton::LeftBumper], 0.0, 0.0),
                false,
                false,
            ),
            &machine,
            30,
        );
        seq += 1;
        let out = engine.tick(
            &make_poll(
                state_with(seq, &[GamepadButton::LeftBumper], 0.8, 0.0),
                false,
                false,
            ),
            &machine,
            40,
        );
        assert!(matches!(
            out.commands.as_slice(),
            [MpgCommand::JogStart { .. }]
        ));

        let out = engine.tick(&disconnected_poll(true), &machine, 50);
        assert_eq!(out.commands, vec![MpgCommand::JogStop { axis: None }]);
        assert_eq!(out.active_axis, MpgAxis::Off);
        assert_eq!(out.interlock, MpgInterlockState::NoController);
    }

    // 2. Stale/frozen report watchdog timeout (> 150 ms) halts jog & stops keepalives.
    {
        let mut engine = MpgSafetyEngine::new(cfg);
        let mut seq = 0u64;
        select_axis(
            &mut engine,
            &machine,
            &mut seq,
            0,
            false,
            GamepadButton::West,
        );
        seq += 1;
        let _ = engine.tick(
            &make_poll(
                state_with(seq, &[GamepadButton::LeftBumper], 0.0, 0.0),
                false,
                false,
            ),
            &machine,
            30,
        );
        seq += 1;
        let frozen_state = state_with(seq, &[GamepadButton::LeftBumper], 0.8, 0.0);
        let out = engine.tick(&make_poll(frozen_state, false, false), &machine, 100);
        assert!(matches!(
            out.commands.as_slice(),
            [MpgCommand::JogStart { .. }]
        ));

        // Frozen report at +60 ms (age 60 <= 150) emits keepalive.
        let out = engine.tick(&make_poll(frozen_state, false, false), &machine, 160);
        assert_eq!(out.commands, vec![MpgCommand::JogKeepalive]);

        // Frozen report at +140 ms (age 140 <= 150) still within timeout.
        let out = engine.tick(&make_poll(frozen_state, false, false), &machine, 240);
        assert_eq!(out.commands, vec![MpgCommand::JogKeepalive]);

        // Frozen report at +160 ms (age 160 > 150) TRIPS watchdog -> JogStop, NO keepalive, axis Off!
        let out = engine.tick(&make_poll(frozen_state, false, false), &machine, 260);
        assert_eq!(out.commands, vec![MpgCommand::JogStop { axis: None }]);
        assert_eq!(out.active_axis, MpgAxis::Off);
        assert_eq!(
            out.interlock,
            MpgInterlockState::WatchdogTripped { age_ms: 160 }
        );

        // Subsequent stale ticks emit zero keepalives or motion.
        let out = engine.tick(&make_poll(frozen_state, false, false), &machine, 400);
        assert!(out.commands.is_empty());
    }
}

#[test]
fn single_axis_mpg_lockout_and_z_axis_guard() {
    let machine = idle_machine();
    let mut engine = MpgSafetyEngine::new(GamepadMpgConfig::default());
    let mut seq = 0u64;

    // Startup default is Axis::Off.
    seq += 1;
    let out = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 0.0, 0.0),
            true,
            false,
        ),
        &machine,
        0,
    );
    assert_eq!(out.active_axis, MpgAxis::Off);
    assert_eq!(out.interlock, MpgInterlockState::AxisOff);

    // Select X: orthogonal Y deflection is ignored and locked out.
    select_axis(
        &mut engine,
        &machine,
        &mut seq,
        10,
        false,
        GamepadButton::West,
    );
    seq += 1;
    let _ = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 0.0, 0.0),
            false,
            false,
        ),
        &machine,
        30,
    );
    seq += 1;
    let out = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 0.0, 0.95),
            false,
            false,
        ),
        &machine,
        40,
    );
    assert!(out.commands.is_empty());

    // Strong diagonal slip (ortho > 0.65 and ortho > primary) is locked out.
    seq += 1;
    let out = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 0.25, 0.90),
            false,
            false,
        ),
        &machine,
        50,
    );
    assert!(out.commands.is_empty());

    // D-Pad Up on X emits zero motion (only Left/Right step X).
    seq += 1;
    let out = engine.tick(
        &make_poll(
            state_with(
                seq,
                &[GamepadButton::LeftBumper, GamepadButton::DPadUp],
                0.0,
                0.0,
            ),
            false,
            false,
        ),
        &machine,
        60,
    );
    assert!(out.commands.is_empty());

    // Return to neutral, select Z requires RT + Y chord!
    seq += 1;
    let _ = engine.tick(
        &make_poll(state_with(seq, &[], 0.0, 0.0), false, false),
        &machine,
        70,
    );
    select_axis(
        &mut engine,
        &machine,
        &mut seq,
        80,
        false,
        GamepadButton::North,
    );
    assert_eq!(engine.active_axis(), MpgAxis::Y); // Single button Y selects Y, never Z!

    select_axis(
        &mut engine,
        &machine,
        &mut seq,
        110,
        true,
        GamepadButton::North,
    );
    assert_eq!(engine.active_axis(), MpgAxis::Z);

    // Move Z with left_y up (+Z).
    seq += 1;
    let _ = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 0.0, 0.0),
            false,
            false,
        ),
        &machine,
        140,
    );
    seq += 1;
    let out = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 0.0, 0.85),
            false,
            false,
        ),
        &machine,
        150,
    );
    assert_eq!(
        out.commands,
        vec![MpgCommand::JogStart {
            axis: MpgAxis::Z,
            direction: 1,
            fast: false
        }]
    );

    // Return neutral, RT + X selects W.
    seq += 1;
    let _ = engine.tick(
        &make_poll(state_with(seq, &[], 0.0, 0.0), false, false),
        &machine,
        160,
    );
    select_axis(
        &mut engine,
        &machine,
        &mut seq,
        170,
        true,
        GamepadButton::West,
    );
    assert_eq!(engine.active_axis(), MpgAxis::W);

    // Verify DualAxisXY keeps Z strictly isolated!
    let mut dual_cfg = GamepadMpgConfig::default();
    dual_cfg.axis_policy = JogAxisPolicy::DualAxisXY;
    let _ = engine.set_config(dual_cfg);
    seq += 1;
    let _ = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 0.0, 0.0),
            false,
            false,
        ),
        &machine,
        200,
    );
    seq += 1;
    let out = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 1.0, 0.0),
            false,
            false,
        ),
        &machine,
        210,
    );
    assert!(out.commands.is_empty()); // X input locked out while W selected even in DualAxisXY!
}

#[test]
fn dpad_rising_edge_step_and_two_handed_fast_jog_and_reversal() {
    let machine = idle_machine();
    let mut engine = MpgSafetyEngine::new(GamepadMpgConfig::default());
    let mut seq = 0u64;

    select_axis(
        &mut engine,
        &machine,
        &mut seq,
        0,
        false,
        GamepadButton::West,
    );
    seq += 1;
    let _ = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 0.0, 0.0),
            false,
            false,
        ),
        &machine,
        20,
    );

    // Hold D-Pad Right for 50 ticks -> emits EXACTLY 1 JogStep!
    let mut steps = 0usize;
    for i in 0..50u64 {
        seq += 1;
        let out = engine.tick(
            &make_poll(
                state_with(
                    seq,
                    &[GamepadButton::LeftBumper, GamepadButton::DPadRight],
                    0.0,
                    0.0,
                ),
                false,
                false,
            ),
            &machine,
            30 + i * 10,
        );
        for c in out.commands {
            if matches!(
                c,
                MpgCommand::JogStep {
                    axis: MpgAxis::X,
                    direction: 1,
                    step_mm,
                    fast: false
                } if (step_mm - 1.0).abs() < 1e-9
            ) {
                steps += 1;
            }
        }
    }
    assert_eq!(steps, 1);

    // Release D-Pad, then push stick 100% with LB ONLY -> fast MUST remain false!
    seq += 1;
    let _ = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 0.0, 0.0),
            false,
            false,
        ),
        &machine,
        600,
    );
    seq += 1;
    let out = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 1.0, 0.0),
            false,
            false,
        ),
        &machine,
        610,
    );
    assert_eq!(
        out.commands,
        vec![MpgCommand::JogStart {
            axis: MpgAxis::X,
            direction: 1,
            fast: false
        }]
    );

    // Hold BOTH LB + RB at 100% deflection -> upgrades to fast = true!
    seq += 1;
    let out = engine.tick(
        &make_poll(
            state_with(
                seq,
                &[GamepadButton::LeftBumper, GamepadButton::RightBumper],
                1.0,
                0.0,
            ),
            false,
            false,
        ),
        &machine,
        620,
    );
    assert_eq!(
        out.commands,
        vec![MpgCommand::JogStart {
            axis: MpgAxis::X,
            direction: 1,
            fast: true
        }]
    );

    // Direction reversal (+1 -> -1) always emits JogStop before JogStart!
    seq += 1;
    let out = engine.tick(
        &make_poll(
            state_with(
                seq,
                &[GamepadButton::LeftBumper, GamepadButton::RightBumper],
                -1.0,
                0.0,
            ),
            false,
            false,
        ),
        &machine,
        630,
    );
    assert_eq!(
        out.commands,
        vec![
            MpgCommand::JogStop {
                axis: Some(MpgAxis::X)
            },
            MpgCommand::JogStart {
                axis: MpgAxis::X,
                direction: -1,
                fast: true
            }
        ]
    );

    // Toggle to Step mode -> analog stick locked out.
    seq += 1;
    let _ = engine.tick(
        &make_poll(state_with(seq, &[], 0.0, 0.0), false, false),
        &machine,
        640,
    );
    seq += 1;
    let _ = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftThumb], 0.0, 0.0),
            false,
            false,
        ),
        &machine,
        650,
    );
    assert_eq!(engine.jog_mode(), MpgJogMode::Step);
    // Hold deadman while neutral, then deflect stick -> Step mode locks out continuous jog!
    seq += 1;
    let _ = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 0.0, 0.0),
            false,
            false,
        ),
        &machine,
        655,
    );
    seq += 1;
    let out = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 1.0, 0.0),
            false,
            false,
        ),
        &machine,
        660,
    );
    assert!(out.commands.is_empty());
}

#[test]
fn red_light_and_home_xy_hold_chord() {
    let machine = idle_machine();
    let mut engine = MpgSafetyEngine::new(GamepadMpgConfig::default());
    let mut seq = 0u64;

    // Red light toggle requires Idle + Deadman + !LT + neutral.
    seq += 1;
    let out = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::Start], 0.0, 0.0),
            true,
            false,
        ),
        &machine,
        0,
    );
    assert!(out.commands.is_empty());

    // Release Start before pressing the Deadman + Start rising edge.
    seq += 1;
    let _ = engine.tick(
        &make_poll(state_with(seq, &[], 0.0, 0.0), false, false),
        &machine,
        5,
    );

    seq += 1;
    let out = engine.tick(
        &make_poll(
            state_with(
                seq,
                &[GamepadButton::LeftBumper, GamepadButton::Start],
                0.0,
                0.0,
            ),
            false,
            false,
        ),
        &machine,
        10,
    );
    assert_eq!(out.commands, vec![MpgCommand::SetRedLight { on: true }]);

    // Release Start, then hold LB + LT + Start for 600 ms -> emits HomeXY exactly once!
    seq += 1;
    let _ = engine.tick(
        &make_poll(state_with(seq, &[], 0.0, 0.0), false, false),
        &machine,
        20,
    );
    let chord = [
        GamepadButton::LeftBumper,
        GamepadButton::LeftTrigger2,
        GamepadButton::Start,
    ];
    for t in [100u64, 300, 500, 650] {
        seq += 1;
        let out = engine.tick(
            &make_poll(state_with(seq, &chord, 0.0, 0.0), false, false),
            &machine,
            t,
        );
        assert!(out.commands.is_empty(), "premature home at t={t}");
        assert!(out.home_chord_progress < 1.0);
    }
    seq += 1;
    let out = engine.tick(
        &make_poll(state_with(seq, &chord, 0.0, 0.0), false, false),
        &machine,
        700,
    );
    assert_eq!(out.commands, vec![MpgCommand::HomeXY]);
    assert!((out.home_chord_progress - 1.0).abs() < 1e-6);

    // Holding longer does NOT fire HomeXY a second time.
    seq += 1;
    let out = engine.tick(
        &make_poll(state_with(seq, &chord, 0.0, 0.0), false, false),
        &machine,
        900,
    );
    assert!(out.commands.is_empty());
}

#[test]
fn machine_state_lockouts_halt_jog_and_allow_pause_or_estop() {
    let mut engine = MpgSafetyEngine::new(GamepadMpgConfig::default());
    let idle = idle_machine();
    let mut seq = 0u64;

    // Start jogging X.
    select_axis(&mut engine, &idle, &mut seq, 0, false, GamepadButton::West);
    seq += 1;
    let _ = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 0.0, 0.0),
            false,
            false,
        ),
        &idle,
        20,
    );
    seq += 1;
    let _ = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 0.8, 0.0),
            false,
            false,
        ),
        &idle,
        30,
    );
    assert!(engine.is_jogging());

    // Machine transitions to job_busy -> immediate JogStop + JobBusyLockout!
    let busy = GamepadMachineSnapshot {
        job_busy: true,
        ..idle
    };
    seq += 1;
    let out = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 0.8, 0.0),
            false,
            false,
        ),
        &busy,
        40,
    );
    assert_eq!(out.commands, vec![MpgCommand::JogStop { axis: None }]);
    assert_eq!(out.interlock, MpgInterlockState::JobBusyLockout);

    // Start button while job_busy emits PauseJob.
    seq += 1;
    let out = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::Start], 0.0, 0.0),
            false,
            false,
        ),
        &busy,
        50,
    );
    assert_eq!(out.commands, vec![MpgCommand::PauseJob]);

    // Faulted blocks motion.
    let faulted = GamepadMachineSnapshot {
        faulted: true,
        ..idle
    };
    seq += 1;
    let out = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 0.8, 0.0),
            false,
            false,
        ),
        &faulted,
        60,
    );
    assert!(out.commands.is_empty());
    assert_eq!(out.interlock, MpgInterlockState::MachineFaulted);

    // Offline blocks motion.
    let offline = GamepadMachineSnapshot {
        connected: false,
        ..idle
    };
    seq += 1;
    let out = engine.tick(
        &make_poll(
            state_with(seq, &[GamepadButton::LeftBumper], 0.8, 0.0),
            false,
            false,
        ),
        &offline,
        70,
    );
    assert!(out.commands.is_empty());
    assert_eq!(out.interlock, MpgInterlockState::MachineOffline);
}

#[test]
fn winmm_directinput_joyinfoex_normalization_pov_and_buttons() {
    // Default 0..65535 center snaps cleanly to 0.0.
    let caps = JoyCapsRange::default();
    let centered = RawJoyInfoEx::default();
    let st = decode_winmm_joyinfoex(&centered, &caps, 7, 123);
    assert_eq!(st.left_x, 0.0);
    assert_eq!(st.left_y, 0.0);
    assert_eq!(st.right_x, 0.0);
    assert_eq!(st.right_y, 0.0);
    assert_eq!(st.left_trigger, 0.0);
    assert_eq!(st.right_trigger, 0.0);
    assert_eq!((st.dpad_x, st.dpad_y), (0, 0));
    assert!(st.pressed.is_empty());
    assert_eq!(st.report_seq, 7);
    assert_eq!(st.timestamp_ms, 123);

    // Min/max extremes + Y inversion (0 = top = +1.0, 65535 = bottom = -1.0).
    assert_eq!(normalize_axis_u32(0, 0, 65_535, false), -1.0);
    assert_eq!(normalize_axis_u32(65_535, 0, 65_535, false), 1.0);
    assert_eq!(normalize_axis_u32(0, 0, 65_535, true), 1.0);
    assert_eq!(normalize_axis_u32(65_535, 0, 65_535, true), -1.0);
    assert_eq!(normalize_axis_u32(32_768, 0, 65_535, false), 0.0);
    assert_eq!(normalize_axis_u32(100, 500, 500, false), 0.0); // degenerate range

    // Custom calibration range (1000..=3000).
    assert!((normalize_axis_u32(2000, 1000, 3000, false) - 0.0).abs() < 1e-6);
    assert!((normalize_axis_u32(2500, 1000, 3000, false) - 0.5).abs() < 1e-6);
    assert!((normalize_axis_u32(1000, 1000, 3000, true) - 1.0).abs() < 1e-6);

    // All 8 POV hat angles + centered + out-of-range sentinel.
    assert_eq!(decode_pov_hat(JOY_POVCENTERED), (0, 0));
    assert_eq!(decode_pov_hat(40_000), (0, 0));
    assert_eq!(decode_pov_hat(0), (0, 1));
    assert_eq!(decode_pov_hat(4_500), (1, 1));
    assert_eq!(decode_pov_hat(9_000), (1, 0));
    assert_eq!(decode_pov_hat(13_500), (1, -1));
    assert_eq!(decode_pov_hat(18_000), (0, -1));
    assert_eq!(decode_pov_hat(22_500), (-1, -1));
    assert_eq!(decode_pov_hat(27_000), (-1, 0));
    assert_eq!(decode_pov_hat(31_500), (-1, 1));
    assert_eq!(decode_pov_hat(35_900), (0, 1));

    // Full 32-bit button decoding.
    let all_bits = 0x8000_1FFF;
    let mask = decode_winmm_buttons(all_bits);
    for btn in [
        GamepadButton::South,
        GamepadButton::East,
        GamepadButton::West,
        GamepadButton::North,
        GamepadButton::LeftBumper,
        GamepadButton::RightBumper,
        GamepadButton::LeftTrigger2,
        GamepadButton::RightTrigger2,
        GamepadButton::Select,
        GamepadButton::Start,
        GamepadButton::LeftThumb,
        GamepadButton::RightThumb,
        GamepadButton::Mode,
    ] {
        assert!(mask.contains(btn), "missing {btn:?}");
    }
    let nums = pressed_button_numbers(0b101 | (1u32 << 31));
    assert_eq!(nums, vec![1, 3, 32]);

    // Combined JOYINFOEX sample with NE POV hat + split trigger Z + custom buttons.
    let sample = RawJoyInfoEx {
        dw_size: 52,
        dw_flags: JOY_RETURNALL,
        dw_xpos: 65_535,
        dw_ypos: 0,
        dw_zpos: 65_535,
        dw_rpos: 65_535,
        dw_upos: 0,
        dw_vpos: 32_767,
        dw_buttons: (1 << 4) | (1 << 1), // LB + East (E-Stop)
        dw_button_number: 2,
        dw_pov: 4_500, // NE
        dw_reserved1: 0,
        dw_reserved2: 0,
    };
    let decoded = decode_winmm_joyinfoex(&sample, &caps, 99, 500);
    assert_eq!(decoded.left_x, 1.0);
    assert_eq!(decoded.left_y, 1.0);
    assert_eq!(decoded.right_x, -1.0);
    assert_eq!(decoded.right_y, -1.0);
    assert_eq!(decoded.left_trigger, 1.0);
    assert_eq!(decoded.right_trigger, 0.0);
    assert_eq!((decoded.dpad_x, decoded.dpad_y), (1, 1));
    assert!(decoded.pressed.contains(GamepadButton::LeftBumper));
    assert!(decoded.pressed.contains(GamepadButton::East));
    assert!(decoded.pressed.contains(GamepadButton::DPadUp));
    assert!(decoded.pressed.contains(GamepadButton::DPadRight));
}

#[test]
fn config_validation_clamps_malformed_json_and_labels_work() {
    let bad = r#"{
        "enabled": true,
        "preset": "DualSensePlayStation",
        "driver_preference": "Auto",
        "axis_policy": "SingleAxisMpg",
        "inner_deadzone": -5.0,
        "release_deadzone": 0.9,
        "outer_saturation": 0.01,
        "expo": 99.0,
        "cross_axis_lockout": 0.0,
        "fast_jog_threshold": -1.0,
        "watchdog_timeout_ms": 99999,
        "keepalive_interval_ms": 99999,
        "home_hold_confirm_ms": 1,
        "step_increments_mm": [-1.0, 0.0],
        "default_step_index": 99,
        "invert_x": false,
        "invert_y": false,
        "invert_z": false,
        "invert_w": false,
        "rumble_feedback": true,
        "mapping": {
            "deadman": "LeftBumper",
            "fast_enable": "RightBumper",
            "estop_primary": "East",
            "estop_secondary": "Select",
            "select_x": "West",
            "select_y": "North",
            "axis_shift": "RightTrigger2",
            "axis_off": "RightThumb",
            "cycle_step": "South",
            "toggle_mode": "LeftThumb",
            "red_light_toggle": "Start",
            "home_modifier": "LeftTrigger2",
            "toggle_axis_off_on_repress": true
        }
    }"#;
    let cfg = GamepadMpgConfig::from_json_str(bad).expect("valid json shape");
    assert!(cfg.inner_deadzone >= GamepadMpgConfig::MIN_INNER_DEADZONE);
    assert!(cfg.release_deadzone <= cfg.inner_deadzone);
    assert!(cfg.watchdog_timeout_ms <= GamepadMpgConfig::MAX_WATCHDOG_TIMEOUT_MS);
    assert!(cfg.keepalive_interval_ms <= cfg.watchdog_timeout_ms / 2);
    assert!(cfg.home_hold_confirm_ms >= GamepadMpgConfig::MIN_HOME_HOLD_MS);
    assert!(!cfg.step_increments_mm.is_empty());
    assert_eq!(cfg.default_step_index, 0);

    // Preset labels check.
    assert_eq!(
        button_label(GamepadButton::LeftBumper, ControllerPreset::XboxXInput),
        "LB"
    );
    assert_eq!(
        button_label(
            GamepadButton::LeftBumper,
            ControllerPreset::DualSensePlayStation
        ),
        "L1"
    );
    assert_eq!(
        button_label(GamepadButton::South, ControllerPreset::DirectInputGeneric),
        "Btn 1"
    );

    // Expo curve handles NaN and deadzone.
    assert_eq!(apply_expo_curve(f32::NAN, 0.18, 0.95, 0.55), 0.0);
    assert_eq!(apply_expo_curve(0.10, 0.18, 0.95, 0.55), 0.0);
    assert!((apply_expo_curve(1.0, 0.18, 0.95, 0.55) - 1.0).abs() < 1e-6);
    assert!((apply_expo_curve(-1.0, 0.18, 0.95, 0.55) + 1.0).abs() < 1e-6);

    // Headless GilrsBackend / NativeGamepadBackend smoke test (never panics without /dev/input).
    let mut gilrs = GilrsBackend::new();
    let _ = gilrs.poll(0);
    let mut native = NativeGamepadBackend::new(DriverPreference::Auto);
    let _ = native.poll(0);
}

#[test]
fn end_to_end_service_manual_and_threaded() {
    // 1. Deterministic manual stepping with RecordingControlSink + VirtualGamepadHandle.
    let rec = RecordingControlSink::connected_idle();
    let (backend, handle) = VirtualGamepadBackend::pair();
    let id = handle.connect_default("Mock MPG Gamepad");
    let svc = GamepadPendantService::new_manual(
        Box::new(backend),
        rec.clone(),
        GamepadMpgConfig::default(),
    );

    let snap = svc.step_once(0);
    assert!(snap.connected);
    assert_eq!(snap.active_axis, MpgAxis::Off);

    // Select X, hold LB, step right 1.0 mm.
    handle.update_state(id, |s| s.pressed.insert(GamepadButton::West));
    svc.step_once(10);
    handle.update_state(id, |s| s.pressed.remove(GamepadButton::West));
    svc.step_once(20);
    assert_eq!(svc.snapshot().active_axis, MpgAxis::X);

    // Hold LB while neutral first (anti-jump interlock), then press D-Pad Right to step 1.0 mm.
    handle.update_state(id, |s| s.pressed.insert(GamepadButton::LeftBumper));
    svc.step_once(25);
    handle.update_state(id, |s| s.pressed.insert(GamepadButton::DPadRight));
    svc.step_once(30);
    assert!((rec.head_x() - 1.0).abs() < 1e-6);

    // Freeze reports -> watchdog trips after >150 ms.
    handle.set_frozen(true);
    let snap = svc.step_once(250);
    assert_eq!(
        snap.interlock,
        MpgInterlockState::WatchdogTripped { age_ms: 220 }
    );
    assert_eq!(snap.active_axis, MpgAxis::Off);

    // Unfreeze, verify red light toggle, disable stops cleanly.
    handle.set_frozen(false);
    handle.set_state(id, RawGamepadState::default());
    svc.step_once(260);
    handle.update_state(id, |s| {
        s.pressed.insert(GamepadButton::LeftBumper);
        s.pressed.insert(GamepadButton::Start);
    });
    svc.step_once(270);
    assert!(rec.red_light_on());

    // Toggle disabled -> stops cleanly and reports Disabled.
    svc.set_enabled(false);
    assert_eq!(svc.snapshot().interlock, MpgInterlockState::Disabled);
    assert!(!handle.rumbles().is_empty());

    // 2. Real background OS thread start + clean shutdown guarantees final jog_stop(None).
    let rec2 = RecordingControlSink::connected_idle();
    let (backend2, handle2) = VirtualGamepadBackend::pair();
    let id2 = handle2.connect_default("Threaded Pad");
    let threaded = GamepadPendantService::start_with_backend(
        Box::new(backend2),
        rec2.clone(),
        GamepadMpgConfig::default(),
    );

    let deadline = Instant::now() + Duration::from_secs(2);
    while !threaded.snapshot().connected && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(threaded.snapshot().connected);

    handle2.update_state(id2, |s| s.pressed.insert(GamepadButton::East));
    let deadline = Instant::now() + Duration::from_secs(2);
    while rec2.halts().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!rec2.halts().is_empty());
    threaded.stop();
    assert!(rec2.jog_stops().contains(&None));
}

#[test]
fn native_ipc_addon_binary_end_to_end_via_virtual_tcp() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind virtual tcp");
    let tcp_addr = listener.local_addr().expect("local addr").to_string();

    let exe = env!("CARGO_BIN_EXE_rslaser-gamepad-addon");
    let mut child = Command::new(exe)
        .env("RSLASER_GAMEPAD_VIRTUAL_TCP", &tcp_addr)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn rslaser-gamepad-addon");

    let (mut tcp_stream, _) = listener.accept().expect("accept virtual tcp");
    tcp_stream.set_nodelay(true).expect("nodelay");

    let mut stdin = child.stdin.take().expect("child stdin");
    let stdout = child.stdout.take().expect("child stdout");
    let (tx, rx) = mpsc::channel::<Value>();
    let reader_thread = thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if let Ok(val) = serde_json::from_str::<Value>(&line) {
                let _ = tx.send(val);
            }
        }
    });

    let send_ipc = |stdin: &mut std::process::ChildStdin, val: Value| {
        let s = serde_json::to_string(&val).expect("serialize");
        writeln!(stdin, "{s}").expect("write stdin");
        stdin.flush().expect("flush stdin");
    };
    let send_tcp = |stream: &mut std::net::TcpStream, val: Value| {
        let s = serde_json::to_string(&val).expect("serialize");
        writeln!(stream, "{s}").expect("write tcp");
        stream.flush().expect("flush tcp");
    };
    let recv_matching = |rx: &mpsc::Receiver<Value>, pred: &dyn Fn(&Value) -> bool| -> Value {
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            if let Ok(msg) = rx.recv_timeout(Duration::from_millis(50))
                && pred(&msg)
            {
                return msg;
            }
        }
        panic!("timed out waiting for expected IPC message");
    };

    // 1. Init & describe.
    send_ipc(
        &mut stdin,
        json!({"op": "init", "plugin_id": "gamepad", "settings": {}}),
    );
    send_ipc(&mut stdin, json!({"op": "describe", "req_id": 1}));
    let desc = recv_matching(&rx, &|m| {
        m.get("op").and_then(|v| v.as_str()) == Some("response")
            && m.get("req_id").and_then(|v| v.as_u64()) == Some(1)
    });
    assert_eq!(desc["ok"], json!(true));
    assert_eq!(desc["metadata"]["id"], json!("gamepad"));
    assert_eq!(
        desc["metadata"]["workspaces"][0]["slot"],
        json!("machine.pendant")
    );
    assert_eq!(
        desc["metadata"]["commands"][0]["id"],
        json!("plugin.gamepad.estop")
    );

    // 2. Heartbeat emitted over stdout.
    let _hb = recv_matching(&rx, &|m| {
        m.get("op").and_then(|v| v.as_str()) == Some("heartbeat")
    });

    // 3. Activate + render_workspace schema check.
    send_ipc(&mut stdin, json!({"op": "activate", "req_id": 2}));
    let _act = recv_matching(&rx, &|m| {
        m.get("req_id").and_then(|v| v.as_u64()) == Some(2)
    });
    send_ipc(
        &mut stdin,
        json!({"op": "render_workspace", "req_id": 3, "workspace_id": "ws_gamepad", "state_json": "{}"}),
    );
    let render = recv_matching(&rx, &|m| {
        m.get("req_id").and_then(|v| v.as_u64()) == Some(3)
    });
    let panel: Value = serde_json::from_str(render["result_json"].as_str().expect("result_json"))
        .expect("parse panel json");
    assert_eq!(panel["title"], json!("Gamepad MPG Pendant"));
    assert!(panel["status_pill"].as_str().is_some());
    assert!(
        panel["left_elements"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    );
    assert!(panel["elements"].as_array().is_some_and(|a| !a.is_empty()));
    assert!(
        panel["left_elements"]
            .as_array()
            .unwrap()
            .iter()
            .any(|el| el.get("xy_pad_gauge").is_some())
    );

    // 4. UI preset change emits save_setting and updates labels dynamically.
    let ev_json = serde_json::to_string(&json!({
        "type": "change",
        "field": "preset",
        "value": "DualSense / PlayStation",
        "values": {}
    }))
    .unwrap();
    send_ipc(
        &mut stdin,
        json!({"op": "ui_event", "req_id": 4, "workspace_id": "ws_gamepad", "event_json": ev_json}),
    );
    let saved = recv_matching(&rx, &|m| {
        m.get("op").and_then(|v| v.as_str()) == Some("save_setting")
            && m.get("key").and_then(|v| v.as_str()) == Some("plugin.gamepad.config")
    });
    assert_eq!(saved["value"]["preset"], json!("DualSensePlayStation"));
    let ui_resp = recv_matching(&rx, &|m| {
        m.get("req_id").and_then(|v| v.as_u64()) == Some(4)
    });
    let updated_panel: Value =
        serde_json::from_str(ui_resp["result_json"].as_str().unwrap()).unwrap();
    let table_json = updated_panel.to_string();
    assert!(table_json.contains("\"L1\""));

    // 5. Push connected idle machine status, connect virtual gamepad, select X, hold LB, step right!
    send_ipc(
        &mut stdin,
        json!({
            "op": "machine_status",
            "connected": true,
            "faulted": false,
            "armed": false,
            "homed": true,
            "require_homed": false,
            "job_busy": false,
            "red_light_on": false
        }),
    );
    send_tcp(&mut tcp_stream, json!({"connect": "Virtual Xbox MPG"}));
    thread::sleep(Duration::from_millis(40));
    send_tcp(&mut tcp_stream, json!({"state": {"buttons": ["West"]}}));
    thread::sleep(Duration::from_millis(40));
    send_tcp(&mut tcp_stream, json!({"state": {"buttons": []}}));
    thread::sleep(Duration::from_millis(40));
    send_tcp(
        &mut tcp_stream,
        json!({"state": {"buttons": ["LeftBumper"]}}),
    );
    thread::sleep(Duration::from_millis(40));
    send_tcp(
        &mut tcp_stream,
        json!({"state": {"buttons": ["LeftBumper"], "dpad_x": 1, "dpad_y": 0}}),
    );
    let step_cmd = recv_matching(&rx, &|m| {
        m.get("op").and_then(|v| v.as_str()) == Some("pendant_cmd")
            && m["cmd"]["kind"] == json!("jog_step")
    });
    assert_eq!(step_cmd["cmd"]["axis"], json!("X"));
    assert_eq!(step_cmd["cmd"]["direction"], json!(1));
    assert_eq!(step_cmd["cmd"]["step_mm"], json!(1.0));
    assert_eq!(step_cmd["cmd"]["fast"], json!(false));

    // 6. Unconditional E-Stop (East / Circle without Deadman) fires emergency_stop immediately.
    send_tcp(&mut tcp_stream, json!({"state": {"buttons": ["East"]}}));
    let estop_cmd = recv_matching(&rx, &|m| {
        m.get("op").and_then(|v| v.as_str()) == Some("pendant_cmd")
            && m["cmd"]["kind"] == json!("emergency_stop")
    });
    assert!(estop_cmd["cmd"]["reason"].as_str().is_some());

    // Live panel_push reflects E-Stop latched.
    let estop_panel = recv_matching(&rx, &|m| {
        m.get("op").and_then(|v| v.as_str()) == Some("panel_push")
            && m["panel"]["status_pill"] == json!("MPG: E-STOP LATCHED")
    });
    assert_eq!(estop_panel["workspace_id"], json!("ws_gamepad"));

    // 7. Shutdown emits final jog_stop(null) and exits cleanly with 0.
    send_ipc(&mut stdin, json!({"op": "shutdown"}));
    let final_stop = recv_matching(&rx, &|m| {
        m.get("op").and_then(|v| v.as_str()) == Some("pendant_cmd")
            && m["cmd"]["kind"] == json!("jog_stop")
            && m["cmd"]["axis"].is_null()
    });
    assert!(final_stop["cmd"]["axis"].is_null());

    let status = child.wait().expect("wait child");
    assert!(status.success(), "child exited with {status}");
    drop(tcp_stream);
    let _ = reader_thread.join();
}

// Property-based fuzzing strategy generating arbitrary inputs, disconnects, clock steps, and machine states.
#[derive(Debug, Clone)]
struct FuzzStep {
    connected: bool,
    device_changed: bool,
    advance_seq: bool,
    dt_ms: u64,
    lx: f32,
    ly: f32,
    rx: f32,
    ry: f32,
    lt: f32,
    rt: f32,
    btn_bits: u32,
    machine_connected: bool,
    machine_faulted: bool,
    job_busy: bool,
}

fn arb_fuzz_step() -> impl Strategy<Value = FuzzStep> {
    let conn = (
        prop::bool::weighted(0.88),
        prop::bool::weighted(0.08),
        prop::bool::weighted(0.80),
        0u64..=220,
    );
    let axes = (
        -1.2f32..=1.2f32,
        -1.2f32..=1.2f32,
        -1.0f32..=1.0f32,
        -1.0f32..=1.0f32,
        0.0f32..=1.0f32,
        0.0f32..=1.0f32,
    );
    let inputs = (
        0u32..(1u32 << 17),
        prop::bool::weighted(0.90),
        prop::bool::weighted(0.08),
        prop::bool::weighted(0.12),
    );
    (conn, axes, inputs).prop_map(
        |(
            (connected, device_changed, advance_seq, dt_ms),
            (lx, ly, rx, ry, lt, rt),
            (btn_bits, machine_connected, machine_faulted, job_busy),
        )| FuzzStep {
            connected,
            device_changed,
            advance_seq,
            dt_ms,
            lx,
            ly,
            rx,
            ry,
            lt,
            rt,
            btn_bits,
            machine_connected,
            machine_faulted,
            job_busy,
        },
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]
    #[test]
    fn proptest_hard_safety_invariants_never_violate(steps in prop::collection::vec(arb_fuzz_step(), 1..60)) {
        let cfg = GamepadMpgConfig::default();
        let mut engine = MpgSafetyEngine::new(cfg.clone());
        let mut now_ms = 0u64;
        let mut seq = 1u64;
        let mut last_estop_held = false;
        let mut last_connected = false;

        for step in steps {
            now_ms = now_ms.saturating_add(step.dt_ms);
            if step.advance_seq {
                seq = seq.wrapping_add(1);
            }
            let machine = GamepadMachineSnapshot {
                connected: step.machine_connected,
                faulted: step.machine_faulted,
                armed: false,
                homed: true,
                require_homed: false,
                job_busy: step.job_busy,
                red_light_on: false,
            };
            let poll = if step.connected {
                let raw = RawGamepadState {
                    left_x: step.lx,
                    left_y: step.ly,
                    right_x: step.rx,
                    right_y: step.ry,
                    left_trigger: step.lt,
                    right_trigger: step.rt,
                    dpad_x: 0,
                    dpad_y: 0,
                    pressed: ButtonMask::from_bits(step.btn_bits),
                    report_seq: seq,
                    timestamp_ms: now_ms,
                };
                make_poll(raw, step.device_changed, false)
            } else {
                disconnected_poll(last_connected)
            };

            let out = engine.tick(&poll, &machine, now_ms);
            prop_assert!(out.curved_output.is_finite() && out.curved_output.abs() <= 1.0);

            let deadman = poll
                .state
                .map(|s| s.sanitized().is_button_active(GamepadButton::LeftBumper))
                .unwrap_or(false);
            let fast_en = poll
                .state
                .map(|s| s.sanitized().is_button_active(GamepadButton::RightBumper))
                .unwrap_or(false);
            let estop_now = poll
                .state
                .map(|s| {
                    let s = s.sanitized();
                    s.is_button_active(GamepadButton::East)
                        || s.is_button_active(GamepadButton::Select)
                })
                .unwrap_or(false);

            // Invariant 1: E-Stop rising edge while connected ALWAYS fires EmergencyStop.
            if step.connected && estop_now && !last_estop_held {
                let has_estop = out
                    .commands
                    .iter()
                    .any(|c| matches!(c, MpgCommand::EmergencyStop { .. }));
                prop_assert!(has_estop);
                prop_assert_eq!(out.active_axis, MpgAxis::Off);
            }

            // Invariant 2: No motion command may ever violate deadman, machine state, watchdog, or Axis::Off.
            for cmd in &out.commands {
                match cmd {
                    MpgCommand::JogStart { axis, direction, fast } => {
                        prop_assert!(step.connected);
                        prop_assert!(machine.connected && !machine.faulted && !machine.job_busy);
                        prop_assert!(deadman);
                        prop_assert!(*axis != MpgAxis::Off);
                        prop_assert!(*axis == out.active_axis);
                        prop_assert!(*direction == 1 || *direction == -1);
                        if *fast {
                            prop_assert!(deadman && fast_en);
                        }
                    }
                    MpgCommand::JogStep { axis, direction, step_mm, fast } => {
                        prop_assert!(step.connected);
                        prop_assert!(machine.connected && !machine.faulted && !machine.job_busy);
                        prop_assert!(deadman);
                        prop_assert!(*axis != MpgAxis::Off);
                        prop_assert!(*axis == out.active_axis);
                        prop_assert!(*direction == 1 || *direction == -1);
                        prop_assert!(step_mm.is_finite() && *step_mm > 0.0);
                        if *fast {
                            prop_assert!(deadman && fast_en);
                        }
                    }
                    MpgCommand::JogKeepalive => {
                        prop_assert!(step.connected);
                        prop_assert!(machine.connected && !machine.faulted && !machine.job_busy);
                        prop_assert!(deadman);
                        let wd_tripped =
                            matches!(out.interlock, MpgInterlockState::WatchdogTripped { .. });
                        prop_assert!(!wd_tripped);
                    }
                    MpgCommand::HomeXY => {
                        prop_assert!(step.connected);
                        prop_assert!(machine.connected && !machine.faulted && !machine.job_busy);
                        prop_assert!(deadman);
                    }
                    MpgCommand::SetRedLight { .. } => {
                        prop_assert!(step.connected);
                        prop_assert!(machine.connected && !machine.faulted && !machine.job_busy);
                        prop_assert!(deadman);
                    }
                    MpgCommand::PauseJob => {
                        prop_assert!(step.connected && machine.job_busy);
                    }
                    MpgCommand::EmergencyStop { .. } | MpgCommand::JogStop { .. } => {}
                }
            }

            // Invariant 3: Whenever deadman is released or watchdog tripped, engine is never jogging.
            if !deadman || !step.connected || matches!(out.interlock, MpgInterlockState::WatchdogTripped { .. }) {
                prop_assert!(out.active_jog.is_none());
            }

            last_estop_held = step.connected && estop_now;
            last_connected = step.connected;
        }
    }
}
