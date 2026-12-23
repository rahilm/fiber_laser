//! [`ParityProfile`] registry selecting `"original"` vs modern algorithm slots.

use indexmap::IndexMap;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};

pub const ORIGINAL_PROFILE: &str = "original";
pub const MODERN_DXF_PROFILE: &str = "modern-dxf";
pub const MODERN_ORTOOLS_PROFILE: &str = "modern-ortools";
pub const MODERN_RUCKIG_PROFILE: &str = "modern-ruckig";

/// Errors returned by [`ParityProfile`] registry operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParityError {
    UnknownProfile(String),
    DuplicateProfile(String),
}

impl std::fmt::Display for ParityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownProfile(n) => write!(f, "unknown parity profile: {n}"),
            Self::DuplicateProfile(n) => write!(f, "parity profile already registered: {n}"),
        }
    }
}

impl std::error::Error for ParityError {}

/// Algorithm slots governed by a [`ParityProfile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SlotKind {
    Motion,
    Smoother,
    SplineCurves,
    Sampler,
    ProcessEncoder,
    Orderer,
    ArcFitter,
    DxfRules,
    ChfCodec,
}

/// Implementation identifier bound to one [`SlotKind`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProfileChoice {
    Original,
    ModernDxf,
    ModernOrTools,
    ModernRuckig,
    Custom(String),
}

/// Immutable bundle naming the implementation bound to every fenced parity slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParityProfile {
    pub name: String,
    pub description: String,
    pub slots: IndexMap<SlotKind, ProfileChoice>,
}

impl ParityProfile {
    /// Return the default bit-exact `"original"` profile.
    pub fn original() -> Self {
        let mut slots = IndexMap::new();
        for kind in [
            SlotKind::Motion,
            SlotKind::Smoother,
            SlotKind::SplineCurves,
            SlotKind::Sampler,
            SlotKind::ProcessEncoder,
            SlotKind::Orderer,
            SlotKind::ArcFitter,
            SlotKind::DxfRules,
            SlotKind::ChfCodec,
        ] {
            slots.insert(kind, ProfileChoice::Original);
        }
        Self {
            name: ORIGINAL_PROFILE.to_string(),
            description: "Bit-exact Rslaser v0.0.1.51_SP1 parity".to_string(),
            slots,
        }
    }

    /// Derive a new profile overriding one or more slots.
    pub fn derive(
        &self,
        name: impl Into<String>,
        description: impl Into<String>,
        overrides: impl IntoIterator<Item = (SlotKind, ProfileChoice)>,
    ) -> Self {
        let mut next = self.clone();
        next.name = name.into();
        next.description = description.into();
        for (k, v) in overrides {
            next.slots.insert(k, v);
        }
        next
    }

    pub fn slot(&self, kind: SlotKind) -> ProfileChoice {
        self.slots
            .get(&kind)
            .cloned()
            .unwrap_or(ProfileChoice::Original)
    }
}

struct Registry {
    profiles: IndexMap<String, Arc<ParityProfile>>,
    active: Arc<ParityProfile>,
}

fn registry() -> &'static RwLock<Registry> {
    static REG: OnceLock<RwLock<Registry>> = OnceLock::new();
    REG.get_or_init(|| {
        let orig = Arc::new(ParityProfile::original());
        let mod_dxf = Arc::new(orig.derive(
            MODERN_DXF_PROFILE,
            "Modern DXF import rules",
            [(SlotKind::DxfRules, ProfileChoice::ModernDxf)],
        ));
        let mod_ort = Arc::new(orig.derive(
            MODERN_ORTOOLS_PROFILE,
            "Modern PCATSP ordering",
            [(SlotKind::Orderer, ProfileChoice::ModernOrTools)],
        ));
        let mod_ruck = Arc::new(orig.derive(
            MODERN_RUCKIG_PROFILE,
            "Modern rsruckig 1-DOF motion planner",
            [(SlotKind::Motion, ProfileChoice::ModernRuckig)],
        ));
        let mut profiles = IndexMap::new();
        for p in [&orig, &mod_dxf, &mod_ort, &mod_ruck] {
            profiles.insert(p.name.clone(), Arc::clone(p));
        }
        RwLock::new(Registry {
            profiles,
            active: orig,
        })
    })
}

/// Return the currently active [`ParityProfile`].
pub fn active_profile() -> Arc<ParityProfile> {
    Arc::clone(&registry().read().active)
}

/// Look up a registered profile by name.
pub fn get_profile(name: &str) -> Option<Arc<ParityProfile>> {
    registry().read().profiles.get(name).map(Arc::clone)
}

/// List all registered profile names in insertion order.
pub fn list_profiles() -> Vec<String> {
    registry().read().profiles.keys().cloned().collect()
}

/// Register a custom [`ParityProfile`].
pub fn register_profile(profile: ParityProfile) -> Result<(), ParityError> {
    let mut reg = registry().write();
    if reg.profiles.contains_key(&profile.name) {
        return Err(ParityError::DuplicateProfile(profile.name));
    }
    reg.profiles.insert(profile.name.clone(), Arc::new(profile));
    Ok(())
}

/// Execute `f` with `name` temporarily active, restoring the previous profile even on unwind.
pub fn with_profile<R>(name: &str, f: impl FnOnce() -> R) -> Result<R, ParityError> {
    let prev = {
        let mut reg = registry().write();
        let next = reg
            .profiles
            .get(name)
            .cloned()
            .ok_or_else(|| ParityError::UnknownProfile(name.to_string()))?;
        std::mem::replace(&mut reg.active, next)
    };
    struct Restore(Arc<ParityProfile>);
    impl Drop for Restore {
        fn drop(&mut self) {
            registry().write().active = Arc::clone(&self.0);
        }
    }
    let _guard = Restore(prev);
    Ok(f())
}
