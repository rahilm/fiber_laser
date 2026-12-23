//! Coordinate systems: Float, Tool (work) origins 1..6, and Manual.
//! Mirrors `rebuild/rslaser/controller/coords.py`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const FLOAT: i32 = 0;
pub const MANUAL: i32 = 7;
pub const N_TOOLS: usize = 6;

pub fn parse_points(text: &str, n: usize) -> Vec<(f64, f64)> {
    let nums: Vec<f64> = text
        .split([',', ';', ' ', '\t'])
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<f64>().ok())
        .collect();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let x = nums.get(2 * i).copied().unwrap_or(0.0);
        let y = nums.get(2 * i + 1).copied().unwrap_or(0.0);
        out.push((x, y));
    }
    out
}

pub fn format_points(pts: &[(f64, f64)]) -> String {
    let mut parts = Vec::with_capacity(pts.len() * 2);
    for &(x, y) in pts {
        parts.push(format!("{x:.6}"));
        parts.push(format!("{y:.6}"));
    }
    parts.join(",")
}

pub fn dock_anchor(bbox: (f64, f64, f64, f64), dock_type: i32) -> Option<(f64, f64)> {
    let (x0, y0, x1, y1) = bbox;
    let xm = 0.5 * (x0 + x1);
    let ym = 0.5 * (y0 + y1);
    match dock_type {
        1 => Some((x0, y1)),
        2 => Some((xm, y1)),
        3 => Some((x1, y1)),
        4 => Some((x0, ym)),
        5 => Some((xm, ym)),
        6 => Some((x1, ym)),
        7 => Some((x0, y0)),
        8 => Some((xm, y0)),
        9 => Some((x1, y0)),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoordSystems {
    pub kind: i32,
    pub tools: Vec<(f64, f64)>,
    pub marks: Vec<(f64, f64)>,
    pub dock_type: i32,
    pub move_speed: f64,
    pub move_acc: f64,
}

impl Default for CoordSystems {
    fn default() -> Self {
        Self {
            kind: FLOAT,
            tools: vec![(0.0, 0.0); N_TOOLS],
            marks: vec![(0.0, 0.0); N_TOOLS],
            dock_type: 7,
            move_speed: 100.0,
            move_acc: 4000.0,
        }
    }
}

impl CoordSystems {
    pub fn to_values(&self) -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        m.insert("MSC.CoordSysType".to_string(), self.kind.to_string());
        m.insert("MSC.ToolCoordPtStr".to_string(), format_points(&self.tools));
        m.insert("MSC.MarkPtStr".to_string(), format_points(&self.marks));
        m.insert("MSC.DockPtType".to_string(), self.dock_type.to_string());
        m
    }

    pub fn select(&mut self, kind: i32) -> Result<(), String> {
        if !(0..=7).contains(&kind) {
            return Err(format!("invalid coord system kind {kind}"));
        }
        self.kind = kind;
        Ok(())
    }

    pub const fn can_set_or_return(&self) -> bool {
        self.kind >= 1 && self.kind <= 7
    }

    pub fn set_tool_origin(&mut self, pos: (f64, f64)) -> Result<i32, String> {
        if !(1..=N_TOOLS as i32).contains(&self.kind) {
            return Err("set tool origin needs a tool coordinate system (1..6)".to_string());
        }
        self.tools[(self.kind - 1) as usize] = pos;
        Ok(self.kind)
    }

    pub fn return_target(&self) -> Result<((f64, f64), f64), String> {
        if self.kind == MANUAL {
            return Ok(((0.0, 0.0), self.move_speed.min(100.0)));
        }
        if (1..=N_TOOLS as i32).contains(&self.kind) {
            let t = self.tools[(self.kind - 1) as usize];
            let sp = if t.0.abs() <= 0.001 && t.1.abs() <= 0.001 {
                100.0
            } else {
                self.move_speed
            };
            return Ok((t, sp));
        }
        Err("return to origin is disabled for the float coordinate system".to_string())
    }

    pub fn job_origin(&self, head: (f64, f64)) -> (f64, f64) {
        if (1..=N_TOOLS as i32).contains(&self.kind) {
            self.tools[(self.kind - 1) as usize]
        } else {
            head
        }
    }

    pub fn job_offset(&self, bbox: (f64, f64, f64, f64), head: (f64, f64)) -> (f64, f64) {
        match dock_anchor(bbox, self.dock_type) {
            Some(a) => {
                let o = self.job_origin(head);
                (o.0 - a.0, o.1 - a.1)
            }
            None => (0.0, 0.0),
        }
    }
}
