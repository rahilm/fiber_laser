//! `rslaser-parity-ports`: fenced algorithmic parity ports mirroring Rslaser v0.0.1.51_SP1
//! (`crtmath`, `cpython_math`, `msvc_rand`, `curvetable`, `smooth`, `spline`, `profile`,
//! `interp`, `planner`, `sampling`, `layer`, `manu`, `ordering`, `circlefit`, `dxf_rules`,
//! `chf`, `modern_motion`, and the [`ParityProfile`] registry), with bounded untrusted-input
//! guards preserving 100% golden and Wine parity.

pub mod chf;
pub mod circlefit;
pub mod cpython_math;
pub mod crtmath;
pub mod curvetable;
pub mod dxf_rules;
pub mod interp;
pub mod layer;
pub mod manu;
pub mod modern_motion;
pub mod msvc_rand;
pub mod ordering;
pub mod planner;
pub mod profile;
pub mod registry;
pub mod sampling;
pub mod smooth;
pub mod spline;

pub use registry::{
    MODERN_DXF_PROFILE, MODERN_ORTOOLS_PROFILE, MODERN_RUCKIG_PROFILE, ORIGINAL_PROFILE,
    ParityError, ParityProfile, ProfileChoice, SlotKind, active_profile, get_profile,
    list_profiles, register_profile, with_profile,
};
