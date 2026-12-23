//! Pluggable `rslaser-hal` driver for FSCUT / MCC100 Step-FIFO fiber laser controllers,
//! preserving 0-ULP compiler parity with `rslaser-cam-nc` and full `rslaser-machine` safety semantics.

pub mod classifier;
pub mod compiler;
pub mod driver;
pub mod session;
pub mod sim;

pub use classifier::{FscutClassifier, guarded_mask_from_slice};
pub use compiler::{FscutCompiler, FscutWirePayload};
pub use driver::FscutDriver;
pub use session::{
    DEFAULT_HEARTBEAT_OUTPUT, DEFAULT_OUTPUT_NAMES, DEFAULT_PWM_FREQ, DEFAULT_STOP_DECEL,
    FscutSession, Mcc100TcpFrameTransport, fscut_capabilities,
};
pub use sim::{FscutCardSim, FscutSimLink};
