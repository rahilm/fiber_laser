//! Interlock monitor: follower reg `10001`, gas-low DI, laser-alarm DI, door DI (50ms).
//! Mirrors `rebuild/rslaser/controller/interlocks.py` (`docs/SAFETY.md` §8).

use parking_lot::Mutex;
use rslaser_supervisor::McStatus;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const FOLLOWER_ALARM_WORD: usize = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InterlockConfig {
    pub follower: bool,
    pub gas_low_input: usize,
    pub gas_low_active: bool,
    pub laser_alarm_input: usize,
    pub laser_alarm_active: bool,
    pub door_input: usize,
    pub door_open_active: bool,
    pub period_s: f64,
}

impl Default for InterlockConfig {
    fn default() -> Self {
        Self {
            follower: true,
            gas_low_input: 0,
            gas_low_active: true,
            laser_alarm_input: 0,
            laser_alarm_active: true,
            door_input: 0,
            door_open_active: true,
            period_s: 0.05,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trip {
    pub source: String,
    pub message: String,
}

struct MonInner {
    cfg: InterlockConfig,
    active: BTreeMap<String, String>,
    tripped: BTreeSet<String>,
    trips: Vec<(f64, Trip)>,
    last: f64,
}

pub struct InterlockMonitor {
    inner: Mutex<MonInner>,
}

impl Default for InterlockMonitor {
    fn default() -> Self {
        Self::new(InterlockConfig::default())
    }
}

impl InterlockMonitor {
    pub fn new(cfg: InterlockConfig) -> Self {
        Self {
            inner: Mutex::new(MonInner {
                cfg,
                active: BTreeMap::new(),
                tripped: BTreeSet::new(),
                trips: Vec::new(),
                last: 0.0,
            }),
        }
    }

    pub fn cfg(&self) -> InterlockConfig {
        self.inner.lock().cfg.clone()
    }

    pub fn configure(&self, cfg: InterlockConfig) {
        let mut inner = self.inner.lock();
        inner.cfg = cfg;
        inner.active.clear();
        inner.tripped.clear();
        inner.last = 0.0;
    }

    pub fn active(&self) -> BTreeMap<String, String> {
        self.inner.lock().active.clone()
    }

    pub fn trips(&self) -> Vec<(f64, Trip)> {
        self.inner.lock().trips.clone()
    }

    pub fn conditions(
        &self,
        st: &McStatus,
        zf_words: Option<&[u32]>,
        follower_present: bool,
    ) -> BTreeMap<String, String> {
        let cfg = self.inner.lock().cfg.clone();
        let mut out = BTreeMap::new();
        if cfg.follower
            && follower_present
            && let Some(words) = zf_words
            && let Some(&w) = words.get(FOLLOWER_ALARM_WORD)
            && w != 0
        {
            out.insert(
                "follower".to_string(),
                format!("follower alarm 0x{w:08x} (collision / overrange / signal)"),
            );
        }
        if cfg.gas_low_input > 0
            && let Ok(v) = st.input(cfg.gas_low_input)
            && v == cfg.gas_low_active
        {
            out.insert(
                "gas".to_string(),
                format!("gas pressure low (input {})", cfg.gas_low_input),
            );
        }
        if cfg.laser_alarm_input > 0
            && let Ok(v) = st.input(cfg.laser_alarm_input)
            && v == cfg.laser_alarm_active
        {
            out.insert(
                "laser".to_string(),
                format!("laser source alarm (input {})", cfg.laser_alarm_input),
            );
        }
        if cfg.door_input > 0
            && let Ok(v) = st.input(cfg.door_input)
            && v == cfg.door_open_active
        {
            out.insert(
                "door".to_string(),
                format!("door / guard open (input {})", cfg.door_input),
            );
        }
        out
    }

    pub fn gated(source: &str, job_active: bool, emitting: bool, armed: bool) -> bool {
        match source {
            "follower" => job_active || armed,
            "gas" | "door" => job_active && emitting,
            "laser" => job_active || armed,
            _ => true,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn evaluate(
        &self,
        st: &McStatus,
        zf_words: Option<&[u32]>,
        follower_present: bool,
        job_active: bool,
        emitting: bool,
        armed: bool,
        force: bool,
    ) -> Vec<Trip> {
        let now_mono = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let cfg = {
            let mut inner = self.inner.lock();
            if !force && inner.last > 0.0 && now_mono - inner.last < inner.cfg.period_s {
                return Vec::new();
            }
            inner.last = now_mono;
            inner.cfg.clone()
        };
        let mut cond = self.conditions(st, zf_words, follower_present);
        let mut inner = self.inner.lock();
        if zf_words.is_none()
            && follower_present
            && cfg.follower
            && let Some(prev) = inner.active.get("follower")
            && !cond.contains_key("follower")
        {
            // Unknown is not clear: keep holding follower alarm until read shows 0.
            cond.insert("follower".to_string(), prev.clone());
        }
        let mut trips = Vec::new();
        for (src, msg) in &cond {
            if !inner.tripped.contains(src) && Self::gated(src, job_active, emitting, armed) {
                let t = Trip {
                    source: src.clone(),
                    message: msg.clone(),
                };
                trips.push(t.clone());
                inner.tripped.insert(src.clone());
                inner.trips.push((now_mono, t));
                if inner.trips.len() > 100 {
                    let extra = inner.trips.len() - 100;
                    inner.trips.drain(0..extra);
                }
            }
        }
        inner.tripped.retain(|s| cond.contains_key(s));
        inner.active = cond;
        trips
    }

    pub fn blocking_arm(&self) -> Option<String> {
        let active = self.inner.lock().active.clone();
        if active.is_empty() {
            None
        } else {
            Some(active.into_values().collect::<Vec<_>>().join("; "))
        }
    }
}
