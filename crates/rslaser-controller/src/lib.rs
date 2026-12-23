//! `rslaser-controller`: pessimistic `CardSimulator`, `MemoryLink`, `InterlockMonitor`,
//! move-only `StartGateToken` & `StartGate`, `JobStreamer` & pipe-EOF `ProcessStreamer`,
//! `CommandExecutor`, `EdgeSeeker`, `CoordSystems`, `FirmwareUpgrade`, `UiController`,
//! and `PluginControllerView`.

pub mod alarms;
pub mod cardlock;
pub mod commands;
pub mod coords;
pub mod edgeseek;
pub mod gate;
pub mod interlocks;
pub mod memlink;
pub mod plugin_view;
pub mod simulator;
pub mod stream;
pub mod ui_adapter;
pub mod upgrade;

// Re-export clock, supervisor handle, HAL host/registry, and multi-machine drivers
pub use rslaser_driver_fscut::FscutDriver;
pub use rslaser_driver_grblhal::GrblHalDriver;
pub use rslaser_supervisor::{
    CardHandle, Clock, HalGuardedLink, HalInterlockMonitor, HalStartGate, HalSupervisor,
    MachineHost, MachineRegistry, ManualClock, SimStepper, SystemClock, TransportConfig,
    TransportKind,
};

/// Construct a [`MachineRegistry`] pre-populated with all built-in HAL drivers
/// (`fscut` UDP/TCP Step-FIFO and `grblhal` Serial/TCP Stream G-Code).
pub fn default_machine_registry(clock: std::sync::Arc<dyn Clock>) -> MachineRegistry {
    let mut reg = MachineRegistry::new(clock);
    reg.register_driver(std::sync::Arc::new(FscutDriver::new()));
    reg.register_driver(std::sync::Arc::new(GrblHalDriver::new()));
    reg
}

pub use alarms::{
    Alarm, CODE_AXIS, CODE_WORD1, CODE_WORD2, DEFAULT_AXIS_NAMES, DISARM_KINDS, blocks_arming,
    decode as decode_alarms, diff as diff_alarms, from_status as alarms_from_status,
};
pub use cardlock::{
    CardBusy, acquire as acquire_card_lock, acquire_endpoint as acquire_endpoint_lock, card_key,
    enabled as card_lock_enabled, lock_path,
};
pub use commands::{CommandExecutor, CommandTicket};
pub use coords::{
    CoordSystems, FLOAT as COORD_FLOAT, MANUAL as COORD_MANUAL, N_TOOLS, dock_anchor,
    format_points, parse_points,
};
pub use edgeseek::{
    CMD_CANCEL as EDGE_CMD_CANCEL, CMD_EDGE_SEEK, EdgeSeekError, EdgeSeekParams, EdgeSeekResult,
    EdgeSeeker, SeekPoint, ZF_EDGE_ARMED_STATE, ZF_EDGE_FOUND, circle_centre, corner_point,
    corner_point_7, edge_angle, edge_seek_command, fit_line, line_intersection, origin_from_corner,
    plan_points, project_on_line, two_point_angle,
};
pub use gate::{StartGate, StartGateRefusal, StartGateRequest, StartGateToken};
pub use interlocks::{FOLLOWER_ALARM_WORD, InterlockConfig, InterlockMonitor, Trip};
pub use memlink::MemoryLink;
pub use plugin_view::PluginControllerView;
pub use simulator::{
    CaptureCallback, CaptureFrame, CardSimulator, CardSimulatorConfig, DupFifoModel, SimAxis,
    SimFaults, SimSheet, SimState, make_follower_card_simulator,
};
pub use stream::{
    BufferStats, ChildEvent, DEFAULT_MAX_BUFFER_MS, FAULT_CODE, JobStreamer, ProcessStreamer,
    STREAM_PROTO, StreamChildPolicy, StreamFault, StreamStats, WireJob, run_stream_worker_stdio,
    wire_timing,
};
pub use ui_adapter::{
    DEFAULT_OUTPUT_MAP, SIM_LINK_DEADLINE_MS, SafetyConfigUpdate, UiController, UiControllerOptions,
};
pub use upgrade::{
    DEV_CHUNK, DEV_ENTER_UPDATE, DEV_FINISH, EXTENSIONS, FirmwareFile, MC_CHUNK,
    MC_UPDATE_TIMEOUT_MS, MIN_FILE_SIZE, REBOOT_MC, UpgradeError, bundled_firmware_name,
    check_file, needs_upgrade, restart_card, upload_device, upload_mc,
};
