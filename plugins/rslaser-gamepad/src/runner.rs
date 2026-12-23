//! Dedicated OS-thread polling runner and zero-lock `ArcSwap` HUD snapshot.

use crate::backend::{
    BatteryStatus, DeviceId, GamepadBackend, GamepadDeviceInfo, NativeGamepadBackend,
    RawGamepadState,
};
use crate::config::{DriverPreference, GamepadButton, GamepadMpgConfig};
use crate::mapping::{MpgAxis, MpgJogMode};
use crate::safety_mpg::{
    ActiveJogState, GamepadControlSink, MpgCommand, MpgInterlockState, MpgSafetyEngine,
};
use arc_swap::ArcSwap;
use crossbeam_channel::{Receiver, Sender, unbounded};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Poll cadence for the dedicated synchronous gamepad thread (~125 Hz).
const POLL_INTERVAL_MS: u64 = 8;

/// Zero-lock HUD snapshot published to `rslaser-ui` on every poll cycle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GamepadHudSnapshot {
    pub enabled: bool,
    pub connected: bool,
    pub device_name: String,
    pub driver_label: String,
    pub devices: Vec<GamepadDeviceInfo>,
    pub active_device_id: Option<DeviceId>,
    pub battery: BatteryStatus,
    pub interlock: MpgInterlockState,
    pub deadman_held: bool,
    pub fast_enable_held: bool,
    pub active_axis: MpgAxis,
    pub jog_mode: MpgJogMode,
    pub step_mm: f64,
    pub active_jog: Option<ActiveJogState>,
    pub active_jogs: Vec<ActiveJogState>,
    pub left_stick: (f32, f32),
    pub right_stick: (f32, f32),
    pub triggers: (f32, f32),
    pub dpad: (i8, i8),
    pub curved_output: f32,
    pub pressed_buttons: Vec<GamepadButton>,
    pub home_chord_progress: f32,
    pub last_action: String,
    pub last_error: Option<String>,
    pub commands_dispatched: u64,
}

impl GamepadHudSnapshot {
    pub fn initial(cfg: &GamepadMpgConfig) -> Self {
        Self {
            enabled: cfg.enabled,
            connected: false,
            device_name: "None".to_string(),
            driver_label: String::new(),
            devices: Vec::new(),
            active_device_id: None,
            battery: BatteryStatus::Unknown,
            interlock: if cfg.enabled {
                MpgInterlockState::NoController
            } else {
                MpgInterlockState::Disabled
            },
            deadman_held: false,
            fast_enable_held: false,
            active_axis: MpgAxis::Off,
            jog_mode: MpgJogMode::Continuous,
            step_mm: cfg.default_step_mm(),
            active_jog: None,
            active_jogs: Vec::new(),
            left_stick: (0.0, 0.0),
            right_stick: (0.0, 0.0),
            triggers: (0.0, 0.0),
            dpad: (0, 0),
            curved_output: 0.0,
            pressed_buttons: Vec::new(),
            home_chord_progress: 0.0,
            last_action: "Idle".to_string(),
            last_error: None,
            commands_dispatched: 0,
        }
    }
}

enum ServiceMsg {
    SetConfig(GamepadMpgConfig),
    SetEnabled(bool),
    SetActiveDevice(Option<DeviceId>),
    SetDriverPreference(DriverPreference),
    SelectAxis(MpgAxis),
    SetMode(MpgJogMode),
    SetStepMm(f64),
    TriggerEStop(String),
}

struct ManualCore {
    backend: Box<dyn GamepadBackend>,
    sink: Arc<dyn GamepadControlSink>,
    engine: MpgSafetyEngine,
    last_raw: Option<RawGamepadState>,
    last_action: String,
    last_error: Option<String>,
    commands_dispatched: u64,
    snapshot: Arc<ArcSwap<GamepadHudSnapshot>>,
    config_cache: Arc<Mutex<GamepadMpgConfig>>,
}

impl ManualCore {
    fn new(
        backend: Box<dyn GamepadBackend>,
        sink: Arc<dyn GamepadControlSink>,
        config: GamepadMpgConfig,
        snapshot: Arc<ArcSwap<GamepadHudSnapshot>>,
        config_cache: Arc<Mutex<GamepadMpgConfig>>,
    ) -> Self {
        let clamped = config.validate_and_clamp();
        *config_cache.lock() = clamped.clone();
        snapshot.store(Arc::new(GamepadHudSnapshot::initial(&clamped)));
        Self {
            backend,
            sink,
            engine: MpgSafetyEngine::new(clamped),
            last_raw: None,
            last_action: "Idle".to_string(),
            last_error: None,
            commands_dispatched: 0,
            snapshot,
            config_cache,
        }
    }

    fn dispatch(&mut self, cmds: Vec<MpgCommand>) {
        for cmd in cmds {
            self.last_action = cmd.summary();
            self.commands_dispatched = self.commands_dispatched.saturating_add(1);
            match cmd {
                MpgCommand::EmergencyStop { reason } => {
                    self.sink.emergency_stop(&reason);
                }
                MpgCommand::PauseJob => {
                    self.sink.pause_job();
                }
                MpgCommand::JogStart {
                    axis,
                    direction,
                    fast,
                } => {
                    self.sink.jog_start(axis, direction, fast);
                }
                MpgCommand::JogStop { axis } => {
                    self.sink.jog_stop(axis);
                }
                MpgCommand::JogKeepalive => {
                    self.sink.jog_keepalive();
                }
                MpgCommand::JogStep {
                    axis,
                    direction,
                    step_mm,
                    fast,
                } => {
                    self.sink.jog_step(axis, direction, step_mm, fast);
                }
                MpgCommand::SetRedLight { on } => {
                    if let Err(err) = self.sink.set_red_light(on) {
                        self.last_error = Some(err);
                    }
                }
                MpgCommand::HomeXY => {
                    self.sink.home_xy();
                }
            }
        }
    }

    fn apply_message(&mut self, msg: ServiceMsg) {
        match msg {
            ServiceMsg::SetConfig(cfg) => {
                let clamped = cfg.validate_and_clamp();
                self.backend
                    .set_driver_preference(clamped.driver_preference);
                let cmds = self.engine.set_config(clamped.clone());
                *self.config_cache.lock() = clamped;
                self.dispatch(cmds);
            }
            ServiceMsg::SetEnabled(enabled) => {
                let mut cfg = self.engine.config().clone();
                cfg.enabled = enabled;
                let cmds = self.engine.set_config(cfg.clone());
                *self.config_cache.lock() = cfg;
                self.dispatch(cmds);
            }
            ServiceMsg::SetActiveDevice(id) => {
                self.backend.set_active_device(id);
            }
            ServiceMsg::SetDriverPreference(pref) => {
                self.backend.set_driver_preference(pref);
                let mut cfg = self.engine.config().clone();
                cfg.driver_preference = pref;
                let cmds = self.engine.set_config(cfg.clone());
                *self.config_cache.lock() = cfg;
                self.dispatch(cmds);
            }
            ServiceMsg::SelectAxis(axis) => {
                let cmds = self
                    .engine
                    .select_axis_from_ui(axis, self.last_raw.as_ref());
                self.dispatch(cmds);
            }
            ServiceMsg::SetMode(mode) => {
                let cmds = self.engine.set_mode_from_ui(mode, self.last_raw.as_ref());
                self.dispatch(cmds);
            }
            ServiceMsg::SetStepMm(step_mm) => {
                self.engine.set_step_mm_from_ui(step_mm);
            }
            ServiceMsg::TriggerEStop(reason) => {
                let cmds = self.engine.trigger_estop_from_ui(&reason);
                self.dispatch(cmds);
            }
        }
        self.publish_minimal_snapshot();
    }

    fn step_once(&mut self, now_ms: u64) -> Arc<GamepadHudSnapshot> {
        let machine = self.sink.machine_snapshot();
        let poll = match self.backend.poll(now_ms) {
            Ok(p) => {
                self.last_error = None;
                p
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
                let stop_cmds = self.engine.force_stop_all();
                self.dispatch(stop_cmds);
                crate::backend::BackendPoll {
                    devices: self.backend.devices().to_vec(),
                    active_device_id: None,
                    connected: false,
                    state: None,
                    disconnected_event: true,
                    device_changed: true,
                }
            }
        };

        self.last_raw = poll.state;
        let out = self.engine.tick(&poll, &machine, now_ms);
        self.dispatch(out.commands);
        if let Some(pulse) = out.rumble {
            self.backend
                .rumble(pulse.strong, pulse.weak, pulse.duration_ms);
        }

        let active_info = self.backend.active_device();
        let (device_name, driver_label, battery) = match active_info {
            Some(info) => (info.name.clone(), info.driver_label.clone(), info.battery),
            None => ("None".to_string(), String::new(), BatteryStatus::Unknown),
        };
        let (left_stick, right_stick, triggers, dpad, pressed_buttons) = match poll.state {
            Some(s) => {
                let s = s.sanitized();
                (
                    (s.left_x, s.left_y),
                    (s.right_x, s.right_y),
                    (s.left_trigger, s.right_trigger),
                    s.effective_dpad(),
                    s.pressed.to_vec(),
                )
            }
            None => ((0.0, 0.0), (0.0, 0.0), (0.0, 0.0), (0, 0), Vec::new()),
        };

        let snap = Arc::new(GamepadHudSnapshot {
            enabled: self.engine.config().enabled,
            connected: poll.connected,
            device_name,
            driver_label,
            devices: poll.devices,
            active_device_id: poll.active_device_id,
            battery,
            interlock: out.interlock,
            deadman_held: out.deadman_held,
            fast_enable_held: out.fast_enable_held,
            active_axis: out.active_axis,
            jog_mode: out.jog_mode,
            step_mm: out.step_mm,
            active_jog: out.active_jog,
            active_jogs: out.active_jogs,
            left_stick,
            right_stick,
            triggers,
            dpad,
            curved_output: out.curved_output,
            pressed_buttons,
            home_chord_progress: out.home_chord_progress,
            last_action: self.last_action.clone(),
            last_error: self.last_error.clone(),
            commands_dispatched: self.commands_dispatched,
        });
        self.snapshot.store(Arc::clone(&snap));
        snap
    }

    fn publish_minimal_snapshot(&self) {
        let mut snap = self.snapshot.load_full().as_ref().clone();
        snap.enabled = self.engine.config().enabled;
        snap.active_axis = self.engine.active_axis();
        snap.jog_mode = self.engine.jog_mode();
        snap.step_mm = self.engine.current_step_mm();
        snap.interlock = self.engine.interlock();
        snap.last_action = self.last_action.clone();
        snap.last_error = self.last_error.clone();
        snap.commands_dispatched = self.commands_dispatched;
        self.snapshot.store(Arc::new(snap));
    }

    fn shutdown(&mut self) {
        let _ = self.engine.force_stop_all();
        self.sink.jog_stop(None);
        self.last_action = "JogStop ALL (shutdown)".to_string();
        self.commands_dispatched = self.commands_dispatched.saturating_add(1);
        self.publish_minimal_snapshot();
    }
}

/// Service managing the dedicated synchronous OS polling thread or deterministic manual stepping.
pub struct GamepadPendantService {
    snapshot: Arc<ArcSwap<GamepadHudSnapshot>>,
    config_cache: Arc<Mutex<GamepadMpgConfig>>,
    tx: Option<Sender<ServiceMsg>>,
    manual: Option<Mutex<ManualCore>>,
    stop_flag: Arc<AtomicBool>,
    epoch: Instant,
    last_mpg_tick_ms: Arc<AtomicU64>,
    thread: Mutex<Option<JoinHandle<()>>>,
    stopped: AtomicBool,
}

impl GamepadPendantService {
    /// Start using native OS drivers (`gilrs` + Windows WinMM/DirectInput fallback).
    pub fn start_native(sink: Arc<dyn GamepadControlSink>, config: GamepadMpgConfig) -> Arc<Self> {
        let backend = Box::new(NativeGamepadBackend::new(config.driver_preference));
        Self::start_with_backend(backend, sink, config)
    }

    /// Start on a dedicated synchronous OS thread with an injected backend.
    pub fn start_with_backend(
        backend: Box<dyn GamepadBackend>,
        sink: Arc<dyn GamepadControlSink>,
        config: GamepadMpgConfig,
    ) -> Arc<Self> {
        let clamped = config.validate_and_clamp();
        let snapshot = Arc::new(ArcSwap::from_pointee(GamepadHudSnapshot::initial(&clamped)));
        let config_cache = Arc::new(Mutex::new(clamped.clone()));
        let (tx, rx): (Sender<ServiceMsg>, Receiver<ServiceMsg>) = unbounded();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let epoch = Instant::now();
        let last_mpg_tick_ms = Arc::new(AtomicU64::new(0));

        let mut core = ManualCore::new(
            backend,
            sink,
            clamped,
            Arc::clone(&snapshot),
            Arc::clone(&config_cache),
        );
        let thread_stop = Arc::clone(&stop_flag);
        let thread_tick_ms = Arc::clone(&last_mpg_tick_ms);
        let handle = std::thread::Builder::new()
            .name("gamepad-mpg".to_string())
            .spawn(move || {
                while !thread_stop.load(Ordering::SeqCst) {
                    while let Ok(msg) = rx.try_recv() {
                        core.apply_message(msg);
                    }
                    let now_ms = epoch.elapsed().as_millis() as u64;
                    let _ = core.step_once(now_ms);
                    thread_tick_ms.store(now_ms, Ordering::Release);
                    std::thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
                }
                while let Ok(msg) = rx.try_recv() {
                    core.apply_message(msg);
                }
                core.shutdown();
            })
            .expect("spawn gamepad-mpg thread");

        Arc::new(Self {
            snapshot,
            config_cache,
            tx: Some(tx),
            manual: None,
            stop_flag,
            epoch,
            last_mpg_tick_ms,
            thread: Mutex::new(Some(handle)),
            stopped: AtomicBool::new(false),
        })
    }

    /// Construct a synchronous manually-stepped service for `egui_kittest` and unit tests.
    pub fn new_manual(
        backend: Box<dyn GamepadBackend>,
        sink: Arc<dyn GamepadControlSink>,
        config: GamepadMpgConfig,
    ) -> Self {
        let clamped = config.validate_and_clamp();
        let snapshot = Arc::new(ArcSwap::from_pointee(GamepadHudSnapshot::initial(&clamped)));
        let config_cache = Arc::new(Mutex::new(clamped.clone()));
        let core = ManualCore::new(
            backend,
            sink,
            clamped,
            Arc::clone(&snapshot),
            Arc::clone(&config_cache),
        );
        Self {
            snapshot,
            config_cache,
            tx: None,
            manual: Some(Mutex::new(core)),
            stop_flag: Arc::new(AtomicBool::new(false)),
            epoch: Instant::now(),
            last_mpg_tick_ms: Arc::new(AtomicU64::new(0)),
            thread: Mutex::new(None),
            stopped: AtomicBool::new(false),
        }
    }

    /// Age (ms) since the `gamepad-mpg` polling thread last completed a tick.
    pub fn mpg_tick_age_ms(&self) -> u64 {
        let now_ms = self.epoch.elapsed().as_millis() as u64;
        let last_ms = self.last_mpg_tick_ms.load(Ordering::Acquire);
        now_ms.saturating_sub(last_ms)
    }

    /// Advance a manually-stepped service by one deterministic poll cycle.
    pub fn step_once(&self, now_ms: u64) -> Arc<GamepadHudSnapshot> {
        if let Some(core) = &self.manual {
            let snap = core.lock().step_once(now_ms);
            self.last_mpg_tick_ms
                .store(self.epoch.elapsed().as_millis() as u64, Ordering::Release);
            snap
        } else {
            self.snapshot()
        }
    }

    /// Zero-lock snapshot read suitable for every `egui` frame.
    #[inline]
    pub fn snapshot(&self) -> Arc<GamepadHudSnapshot> {
        self.snapshot.load_full()
    }

    /// Return the currently configured settings.
    pub fn config(&self) -> GamepadMpgConfig {
        self.config_cache.lock().clone()
    }

    /// Replace configuration (clamped defensively; disabling immediately emits `JogStop(None)`).
    pub fn set_config(&self, cfg: GamepadMpgConfig) {
        let clamped = cfg.validate_and_clamp();
        *self.config_cache.lock() = clamped.clone();
        self.send_or_apply(ServiceMsg::SetConfig(clamped));
    }

    /// Enable or disable the gamepad pendant. Disabling immediately halts any active jog.
    pub fn set_enabled(&self, enabled: bool) {
        self.config_cache.lock().enabled = enabled;
        self.send_or_apply(ServiceMsg::SetEnabled(enabled));
    }

    /// Switch preferred active controller device.
    pub fn set_active_device(&self, id: Option<DeviceId>) {
        self.send_or_apply(ServiceMsg::SetActiveDevice(id));
    }

    /// Update driver preference setting.
    pub fn set_driver_preference(&self, pref: DriverPreference) {
        self.config_cache.lock().driver_preference = pref;
        self.send_or_apply(ServiceMsg::SetDriverPreference(pref));
    }

    /// Select active axis from UI controls (respects neutral-return interlock!).
    pub fn select_axis_from_ui(&self, axis: MpgAxis) {
        self.send_or_apply(ServiceMsg::SelectAxis(axis));
    }

    /// Set jog mode (`Continuous` or `Step`) from UI controls.
    pub fn set_mode_from_ui(&self, mode: MpgJogMode) {
        self.send_or_apply(ServiceMsg::SetMode(mode));
    }

    /// Set active step increment (mm) from UI controls.
    pub fn set_step_mm_from_ui(&self, step_mm: f64) {
        self.send_or_apply(ServiceMsg::SetStepMm(step_mm));
    }

    /// Trigger an unconditional emergency stop from the UI HUD.
    pub fn trigger_estop_from_ui(&self) {
        self.send_or_apply(ServiceMsg::TriggerEStop("gamepad UI E-Stop".to_string()));
    }

    /// Cleanly stop the worker thread and guarantee a final `jog_stop(None)`.
    pub fn stop(&self) {
        if self.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(handle) = self.thread.lock().take() {
            let _ = handle.join();
        } else if let Some(core) = &self.manual {
            core.lock().shutdown();
        }
    }

    fn send_or_apply(&self, msg: ServiceMsg) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(msg);
        } else if let Some(core) = &self.manual {
            core.lock().apply_message(msg);
        }
    }
}

impl Drop for GamepadPendantService {
    fn drop(&mut self) {
        self.stop();
    }
}
