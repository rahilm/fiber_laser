//! Compile-time sealed MCC100 transport, `SafetySupervisor`, 7-step `run_halt()`,
//! 50ms link-loss/heartbeat monitor, and sealed `CardHandle`.
//!
//! Raw `DatagramLink`, `UdpSocket`, and `TcpStream` live strictly `pub(crate)` inside
//! [`MotionController`](client::MotionController). Downstream crates can ONLY hold a
//! sealed [`CardHandle`].

pub mod client;
pub mod clock;
pub mod hal_supervisor;
pub mod link;
pub mod machine_host;
pub mod registry;
pub mod startup;
pub mod supervisor;

pub use client::{
    AX_HOMED_BIT, AX_W_ACC, AX_W_ACC_TIME, AX_W_BRAKE_OUT, AX_W_HOME_FAST, AX_W_HOME_RETURN,
    AX_W_HOME_SLOW, AX_W_INPUTS, AX_W_LEAD, AX_W_LIMITS, AX_W_PPR, AX_W_SOFT_A, AX_W_SOFT_B,
    AxisScaling, AxisStatus, CardScaling, ControllerError, DRAIN_MAX, FRAME_RING, FrameEntry,
    HOME_X, HOME_XY, HOME_XY_W, HOME_XY_ZF, HOME_Y, HOME_ZF, HOME_ZF_BIT, LinkStats, McStatus,
    OP_HOME, STEP_MAX, SYS_RESET, SYS_W_BRAKE, SYS_W_DUAL, SYS_W_DUAL_TIME, SYS_W_DUAL_TOL,
    SYS_W_PERIOD_US, SYS_W_PPM, SYS_W_ZF_TYPE, TransportConfig, TransportKind, UNANSWERED_RING,
    UnansweredEntry, axis_param_addr, home_mask, link_lost_detail, read_retry_ms, stop_decel,
    sys_param_addr,
};
pub use clock::{Clock, ManualClock, SimStepper, SystemClock};
pub use hal_supervisor::{
    HalGuardedLink, HalInterlockMonitor, HalInterlockTrip, HalStartGate, HalStartGateRefusal,
    HalStartGateRequest, HalSupervisor, HalSupervisorConfig,
};
pub use link::{DatagramLink, LinkError, LinkFactory};
pub use machine_host::MachineHost;
pub use registry::MachineRegistry;
pub use startup::{
    AxisDownload, CardParameters, FAST_LEN_MAX, FAST_MAP_REG, FIFO_CAPACITY_DEFAULT,
    FIFO_CAPACITY_REG, SERVO_INFO_COUNT, default_fast_map, download_requests, pack_fast_map,
    unpack_fast_map,
};
pub use supervisor::{
    CardHandle, ChildPolicy, CommandRefused, HOST_STALL_S, HaltParams, HaltResult, HaltStepResult,
    HeartbeatStatus, LATE_HALF_LIFE_S, LATE_MAX_S, LINK_QUALITY_EVERY_S, MONITOR_SLICE_S,
    REFUSED_CODE, SafetySupervisor, SupervisorConfig, halt_step_names,
};
