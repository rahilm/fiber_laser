//! Injectable time sources re-exported from `rslaser-hal::clock` so
//! `rslaser_supervisor::Clock` / `ManualClock` and `rslaser_hal::Clock` / `ManualClock`
//! are the exact same types everywhere.

pub use rslaser_hal::clock::{Clock, ClockListener, ManualClock, SimStepper, SystemClock};
