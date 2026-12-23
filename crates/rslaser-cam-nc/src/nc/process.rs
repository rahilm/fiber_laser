//! Process sequencing (`ProcessConfig`, `ProcessSequencer`) producing `ManuItem` streams.

use rslaser_model::LayerParams;
use rslaser_parity_ports::manu::ManuProcessConfig;
use rslaser_protocol::{
    ManuItem, SysSub,
    manu::{CLS_FINAL_LIFT, CLS_LIFT, CLS_PIERCE_END, CLS_PIERCE_START},
    sys_cmd,
};
use serde::{Deserialize, Serialize};

pub type ProcessConfig = ManuProcessConfig;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProcessSequencer {
    pub cfg: ProcessConfig,
    pub dry_run: bool,
}

impl ProcessSequencer {
    pub fn new(cfg: ProcessConfig, dry_run: bool) -> Self {
        Self { cfg, dry_run }
    }

    pub fn pierce_start(&self, layer: &LayerParams) -> Vec<ManuItem> {
        if !self.cfg.enabled || !self.cfg.has_follower() || self.dry_run {
            return Vec::new();
        }
        let mut out = Vec::new();
        let idx = (layer.index & 0xF) as i32;
        out.push(ManuItem {
            cls: CLS_PIERCE_START,
            value: idx | 0x100,
            ..ManuItem::default()
        });
        let freq = (layer.frequency_hz.round_ties_even() as i32).clamp(1, 65535) as u16;
        let duty = (layer.duty_pct.round_ties_even() as i32).clamp(0, 100) as u8;
        if self.cfg.do_laser > 0 {
            out.push(sys_cmd(SysSub::Do, self.cfg.do_laser - 1, 1, 0, 0));
        }
        out.push(sys_cmd(SysSub::Laser, 0, 0, duty, freq));
        let delay_ms = layer
            .pierce
            .get("time_s")
            .and_then(|v| v.as_f64())
            .map(|s| (s * 1000.0).round_ties_even() as i32)
            .unwrap_or(0)
            .max(0);
        if delay_ms > 0 {
            out.push(sys_cmd(SysSub::Delay, 0, delay_ms, 0, 0));
        }
        out
    }

    pub fn pierce_end(&self, layer: &LayerParams) -> Vec<ManuItem> {
        if !self.cfg.enabled || !self.cfg.has_follower() || self.dry_run {
            return Vec::new();
        }
        let mut out = Vec::new();
        let idx = (layer.index & 0xF) as i32;
        out.push(ManuItem {
            cls: CLS_PIERCE_END,
            value: idx,
            ..ManuItem::default()
        });
        if self.cfg.do_laser > 0 {
            out.push(sys_cmd(SysSub::Do, self.cfg.do_laser - 1, 0, 0, 0));
        }
        let freq = (layer.frequency_hz.round_ties_even() as i32).clamp(0, 65535) as u16;
        out.push(sys_cmd(SysSub::Laser, 0, 0, 0, freq));
        out
    }

    pub fn lift(&self, height_mm: f64) -> Vec<ManuItem> {
        if !self.cfg.enabled || !self.cfg.has_follower() {
            return Vec::new();
        }
        let cls = if height_mm <= 0.0 {
            CLS_FINAL_LIFT
        } else {
            CLS_LIFT
        };
        let units = (height_mm * 1000.0).round_ties_even() as i32;
        vec![ManuItem {
            cls,
            a: units,
            ..ManuItem::default()
        }]
    }
}
