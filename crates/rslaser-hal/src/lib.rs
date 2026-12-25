//! Pure-Rust Hardware & Communication Layer Abstraction (`rslaser-hal`) for multi-machine support.

pub mod aux_bus;
pub mod capabilities;
pub mod clock;
pub mod driver;
pub mod endpoint;
pub mod ir;
pub mod profile;
pub mod transport;

pub use aux_bus::{
    AuxDeviceBinding, AuxDeviceKind, AuxHealth, AuxRegisterBridge, AuxiliaryDevice,
    AuxiliaryDeviceBus, EmissionGuardFn, InterlockRole,
};
pub use capabilities::{
    AxisDescriptor, AxisKind, BufferBoundModel, ExecutionParadigm, HeartbeatCapability,
    IoDescriptor, KinematicModel, MachineCapabilities,
};
pub use clock::{Clock, ClockListener, ManualClock, SimStepper, SystemClock};
pub use driver::{
    AlarmEntry, AxisTelemetry, BufferTelemetry, Cmd, DiagSection, DriverCommandClassifier,
    DriverSession, DriverTelemetry, FollowerTelemetry, GuardedLink, HaltReport, MachineDriver,
    MachineMode, SimBackend, StartGateToken, StreamFault, StreamOptions, StreamOutcome,
    StreamUpdate,
};
pub use endpoint::{EndpointLockGuard, EndpointUri, SerialFlow, SerialParity};
pub use ir::{
    ArtifactMetadata, CanonicalJobIr, CompiledArtifact, EmissionAudit, GalvoJobParams,
    JobBackendCompiler, JobCursor, JobRunMode, PreviewPoint,
};
pub use profile::{
    InterlockBinding, LaserSourceKind, MachineProfile, SafetyDeadlines, galvo_static_capabilities,
    ruida_static_capabilities,
};
pub use transport::{
    DatagramTransport, DuplexKind, FieldbusTransport, HalError, HidApiTransport, LinkStats,
    PreemptSignal, SealedTransport, SimDatagramTransport, SimStreamPair, SimStreamTransport,
    StreamTransport, TcpStreamTransport, TxChunkHook, UdpDatagramTransport, UsbBulkTransport,
    UsbHidTransport,
};
