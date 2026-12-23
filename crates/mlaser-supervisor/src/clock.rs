//! Injectable time sources re-exported from `mlaser-hal::clock` so
//! `mlaser_supervisor::Clock` / `ManualClock` and `mlaser_hal::Clock` / `ManualClock`
//! are the exact same types everywhere.

pub use mlaser_hal::clock::{Clock, ClockListener, ManualClock, SimStepper, SystemClock};
