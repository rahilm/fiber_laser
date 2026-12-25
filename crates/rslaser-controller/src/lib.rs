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

/// Build accurate [`rslaser_hal::MachineCapabilities`] for any [`rslaser_hal::MachineProfile`],
/// sourcing static driver capabilities from [`FscutDriver`], [`GrblHalDriver`], Ruida
/// framed-spool, or Galvo scan-list descriptors and applying profile overrides uniformly.
pub fn capabilities_for_profile(
    profile: &rslaser_hal::MachineProfile,
) -> rslaser_hal::MachineCapabilities {
    use rslaser_hal::MachineDriver;
    let mut caps = match profile.driver_kind.trim().to_ascii_lowercase().as_str() {
        "fscut" => FscutDriver::new().static_capabilities(),
        "grblhal" => GrblHalDriver::new().static_capabilities(),
        "ruida" => rslaser_hal::ruida_static_capabilities(),
        "galvo" => rslaser_hal::galvo_static_capabilities(),
        _ => profile.default_capabilities(),
    };
    profile.apply_capability_overrides(&mut caps);
    caps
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

#[cfg(test)]
mod tests {
    use super::*;
    use rslaser_hal::{
        AxisKind, BufferBoundModel, DuplexKind, EndpointUri, ExecutionParadigm, KinematicModel,
        MachineProfile,
    };
    use rslaser_machine::MachineApi;
    use std::sync::Arc;

    #[test]
    fn capabilities_for_profile_covers_fscut_grblhal_ruida_galvo_and_overrides() {
        let fscut = MachineProfile::fscut_default("fscut-main", "Fiber 1.5kW", "10.1.1.168", 502);
        let fcaps = capabilities_for_profile(&fscut);
        assert_eq!(fcaps.driver_kind, "fscut");
        assert_eq!(fcaps.display_name, "Fiber 1.5kW");
        assert_eq!(fcaps.paradigm, ExecutionParadigm::HostPlannedStepFifo);
        assert_eq!(fcaps.work_envelope_mm.1, [3000.0, 1500.0, 120.0]);
        assert_eq!(fcaps.axis("X").unwrap().max_limit, Some(3000.0));
        assert_eq!(fcaps.axis("Y").unwrap().max_limit, Some(1500.0));
        assert_eq!(fcaps.axes.len(), 4);
        assert!(fcaps.supports_height_follower);
        assert!(fcaps.supports_autofocus);
        assert!(fcaps.supports_edge_seek);

        let mut grbl = MachineProfile::grblhal_default(
            "grbl-bench",
            "Bench G-Code Laser",
            EndpointUri::serial_8n1("/dev/ttyUSB0", 115_200),
        );
        let gcaps = capabilities_for_profile(&grbl);
        assert_eq!(gcaps.driver_kind, "grblhal");
        assert_eq!(gcaps.display_name, "Bench G-Code Laser");
        assert_eq!(gcaps.paradigm, ExecutionParadigm::ControllerPlannedGcode);
        assert_eq!(gcaps.duplex, DuplexKind::HalfDuplexSinglePort);
        assert_eq!(gcaps.work_envelope_mm.1, [600.0, 400.0, 80.0]);
        assert_eq!(gcaps.axes.len(), 3);
        assert!(gcaps.axis("W").is_none());
        assert_eq!(gcaps.io_points.len(), 4);
        assert!(!gcaps.supports_height_follower);
        assert!(!gcaps.supports_autofocus);
        assert!(!gcaps.supports_edge_seek);
        assert!(!gcaps.supports_firmware_upgrade);

        // 2-axis XY override strips Z/W axes.
        grbl.kinematics = KinematicModel::CartesianXy;
        grbl.work_area_mm = [450.0, 350.0, 0.0];
        let g2 = capabilities_for_profile(&grbl);
        assert_eq!(g2.axes.len(), 2);
        assert!(g2.axis("Z").is_none());
        assert_eq!(g2.axis("X").unwrap().max_limit, Some(450.0));
        assert_eq!(g2.axis("Y").unwrap().max_limit, Some(350.0));

        let ruida = MachineProfile::ruida_default("ruida-co2", "Ruida 100W", "192.168.1.90", 50200);
        let rcaps = capabilities_for_profile(&ruida);
        assert_eq!(rcaps.paradigm, ExecutionParadigm::FramedJobSpool);
        assert!(matches!(
            rcaps.buffer_bound,
            BufferBoundModel::AutonomousSpool { .. }
        ));
        assert_eq!(rcaps.axes.len(), 3);
        assert!(rcaps.requires_external_interlock_for_spool);
        assert!(!rcaps.supports_height_follower);
        assert!(!rcaps.supports_firmware_upgrade);

        let galvo = MachineProfile::galvo_default(
            "galvo-mopa",
            "Galvo MOPA 30W",
            EndpointUri::Sim {
                instance_id: "glv-1".into(),
            },
        );
        let vcaps = capabilities_for_profile(&galvo);
        assert_eq!(vcaps.paradigm, ExecutionParadigm::GalvoScanList);
        assert!(matches!(
            vcaps.buffer_bound,
            BufferBoundModel::ScanListChunk { .. }
        ));
        assert_eq!(vcaps.axes.len(), 2);
        assert!(
            vcaps
                .axes
                .iter()
                .all(|a| a.kind == AxisKind::GalvoMirror && !a.can_home)
        );
        assert!(!vcaps.supports_homing);
        assert!(!vcaps.supports_height_follower);
        assert!(!vcaps.supports_firmware_upgrade);
    }

    #[test]
    fn machine_host_grblhal_auto_handshakes_and_preserves_non_udp_endpoint_on_connect() {
        let mut prof = MachineProfile::grblhal_default(
            "grbl-sim",
            "Sim G-Code Laser",
            EndpointUri::Sim {
                instance_id: "grbl-host-test".into(),
            },
        );
        prof.work_area_mm = [520.0, 340.0, 65.0];
        let host = MachineHost::new(
            Arc::new(GrblHalDriver::new()),
            prof.clone(),
            Arc::new(SystemClock::new()),
            None,
        );
        assert_eq!(
            host.capabilities().unwrap().work_envelope_mm.1,
            [520.0, 340.0, 65.0]
        );
        // Passing default UDP host/port to connect() MUST preserve Sim/Serial endpoint!
        assert!(host.connect(Some("10.1.1.168"), Some(502)));
        assert_eq!(host.endpoint_uri(), Some(prof.endpoint));
        assert_eq!(
            host.capabilities().unwrap().work_envelope_mm.1,
            [520.0, 340.0, 65.0]
        );
        host.disconnect();
    }
}
