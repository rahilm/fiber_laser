//! Capacitive edge seek (3/4/7-point & disc search).
//! Mirrors `rebuild/rslaser/controller/edgeseek.py`.

use rslaser_protocol::frames as F;
use rslaser_supervisor::CardHandle;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use thiserror::Error;

pub const ZF_BASE: u32 = F::REG_ONBZF;
pub const ZF_RUN_STATUS: usize = 2;
pub const ZF_RUN_COMMAND: usize = 3;
pub const ZF_EDGE_SAMPLES: usize = 14;
pub const ZF_EDGE_POINT: usize = 15;
pub const ZF_EDGE_FOUND: u32 = 0x8000_0006;
pub const ZF_EDGE_ARMED_STATE: u32 = 3;
pub const CMD_EDGE_SEEK: u32 = 117;
pub const CMD_CANCEL: u32 = 101;
pub const SAMPLE_S: f64 = 0.00025;
pub const SEEK_TRAVEL_MM: f64 = 5000.0;
pub const DISC_TRAVEL_MM: f64 = 2000.0;
pub const SECOND_LEFT_FACTOR: f64 = 1.5;
pub const ANGLE_MIN_DELTA_MM: f64 = 0.1;
pub const PERP_TOL_DEG: f64 = 0.02;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("{0}")]
pub struct EdgeSeekError(pub String);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EdgeSeekParams {
    pub sensitivity: i32,
    pub follow_height: f64,
    pub up_height: f64,
    pub step_height: f64,
    pub slow_speed: f64,
    pub out_speed: f64,
    pub board_x: f64,
    pub board_y: f64,
    pub auto_board_size: bool,
    pub x_percent: f64,
    pub y_percent: f64,
    pub offset_x: f64,
    pub offset_y: f64,
    pub mode: i32,
    pub current_start: bool,
    pub start: (f64, f64),
    pub dock_type: i32,
    pub zf_follow_speed: f64,
    pub move_speed: f64,
    pub move_acc: f64,
    pub timeout_s: f64,
}

impl Default for EdgeSeekParams {
    fn default() -> Self {
        Self {
            sensitivity: 20,
            follow_height: 2.0,
            up_height: 30.0,
            step_height: 0.4,
            slow_speed: 50.0,
            out_speed: 50.0,
            board_x: 5.0,
            board_y: 5.0,
            auto_board_size: false,
            x_percent: 0.5,
            y_percent: 0.5,
            offset_x: 5.0,
            offset_y: 5.0,
            mode: 3,
            current_start: false,
            start: (0.0, 0.0),
            dock_type: 7,
            zf_follow_speed: 200.0,
            move_speed: 100.0,
            move_acc: 4000.0,
            timeout_s: 120.0,
        }
    }
}

impl EdgeSeekParams {
    pub fn directions(&self) -> Result<(i32, i32), EdgeSeekError> {
        let (dx, dy) = match self.dock_type {
            1 => (1, 0),
            3 => (0, 0),
            7 => (1, 1),
            9 => (0, 1),
            other => {
                return Err(EdgeSeekError(format!(
                    "edge seek needs a corner dock point (1, 3, 7, 9), not {other}"
                )));
            }
        };
        Ok((if dx != 0 { 1 } else { -1 }, if dy != 0 { 1 } else { -1 }))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeekPoint {
    pub start: (f64, f64),
    pub axis: usize,
    pub sign: i32,
}

pub fn plan_points(
    start: (f64, f64),
    n: i32,
    p: &EdgeSeekParams,
) -> Result<Vec<SeekPoint>, EdgeSeekError> {
    let (sx, sy) = p.directions()?;
    let (x0, y0) = start;
    let dx = p.board_x * p.x_percent * sx as f64;
    let dy = p.board_y * p.y_percent * sy as f64;
    let pts: Vec<(f64, f64)> = match n {
        7 => vec![
            (x0, y0),
            (x0 + 0.5 * dx, y0),
            (x0 + dx, y0),
            (x0, y0),
            (x0, y0 + 0.5 * dy),
            (x0, y0 + dy),
            (x0, y0 + SECOND_LEFT_FACTOR * dy),
        ],
        3 | 4 => {
            let mut v = vec![(x0, y0), (x0 + dx, y0), (x0, y0), (x0, y0 + dy)];
            v.truncate(n as usize);
            v
        }
        other => return Err(EdgeSeekError(format!("unsupported point count {other}"))),
    };
    let n_y = if n == 7 { 3 } else { 2 };
    Ok(pts
        .into_iter()
        .enumerate()
        .map(|(i, q)| {
            let sign = if i < 2 { sy } else { sx };
            SeekPoint {
                start: q,
                axis: usize::from(i < n_y),
                sign: -sign,
            }
        })
        .collect())
}

pub fn line_intersection(
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    p3: (f64, f64),
) -> Option<(f64, f64)> {
    let a = p0.0 * p1.1 - p1.0 * p0.1;
    let b = p2.0 * p3.1 - p3.0 * p2.1;
    let d = (p1.1 - p0.1) * (p2.0 - p3.0) - (p3.1 - p2.1) * (p0.0 - p1.0);
    if d == 0.0 {
        return None;
    }
    Some((
        (a * (p2.0 - p3.0) - b * (p0.0 - p1.0)) / d,
        ((p1.1 - p0.1) * b - (p3.1 - p2.1) * a) / d,
    ))
}

pub fn project_on_line(p0: (f64, f64), p1: (f64, f64), q: (f64, f64)) -> Option<(f64, f64)> {
    let ux = p1.0 - p0.0;
    let uy = p1.1 - p0.1;
    let n = ux * ux + uy * uy;
    if n == 0.0 {
        return None;
    }
    let t = (uy * (q.1 - p0.1) + ux * (q.0 - p0.0)) / n;
    Some((t * ux + p0.0, t * uy + p0.1))
}

pub fn fit_line(pts: &[(f64, f64)]) -> Option<(f64, f64)> {
    let n = pts.len() as f64;
    if pts.len() < 2 {
        return None;
    }
    let sx: f64 = pts.iter().map(|p| p.0).sum();
    let sy: f64 = pts.iter().map(|p| p.1).sum();
    let sxx: f64 = pts.iter().map(|p| p.0 * p.0).sum();
    let sxy: f64 = pts.iter().map(|p| p.0 * p.1).sum();
    let d = n * sxx - sx * sx;
    if d.abs() < 1e-5 {
        return None;
    }
    Some(((n * sxy - sx * sy) / d, (sxx * sy - sx * sxy) / d))
}

fn angle_to(v: (f64, f64)) -> f64 {
    if v.0.hypot(v.1) < 1e-8 {
        0.0
    } else {
        v.1.atan2(v.0)
    }
}

pub fn edge_angle(points: &[(f64, f64)], mode: i32) -> f64 {
    if points.len() < 2 {
        return 0.0;
    }
    let mut v = (points[1].0 - points[0].0, points[1].1 - points[0].1);
    if v.0 < 0.0 {
        v = (-v.0, -v.1);
    }
    let mut a = if v.0.abs() > ANGLE_MIN_DELTA_MM {
        angle_to(v)
    } else {
        0.0
    };
    if mode == 4 && points.len() >= 4 {
        let mut w = (points[3].0 - points[2].0, points[3].1 - points[2].1);
        if w.1 < 0.0 {
            w = (-w.0, -w.1);
        }
        let b = if w.1.abs() > ANGLE_MIN_DELTA_MM {
            angle_to(w)
        } else {
            std::f64::consts::FRAC_PI_2
        };
        let err = (b - a) - std::f64::consts::FRAC_PI_2;
        if err.abs().to_degrees() > PERP_TOL_DEG {
            a += err * 0.5;
        }
    }
    a
}

pub fn corner_point(points: &[(f64, f64)], mode: i32) -> Option<(f64, f64)> {
    match mode {
        4 if points.len() >= 4 => line_intersection(points[0], points[1], points[2], points[3]),
        3 if points.len() >= 3 => project_on_line(points[0], points[1], points[2]),
        7 => corner_point_7(points),
        _ => None,
    }
}

fn fit_any(pts: &[(f64, f64)]) -> Option<((f64, f64), (f64, f64))> {
    let n = pts.len() as f64;
    if pts.len() < 2 {
        return None;
    }
    let cx = pts.iter().map(|p| p.0).sum::<f64>() / n;
    let cy = pts.iter().map(|p| p.1).sum::<f64>() / n;
    let sxx: f64 = pts.iter().map(|p| (p.0 - cx).powi(2)).sum();
    let syy: f64 = pts.iter().map(|p| (p.1 - cy).powi(2)).sum();
    let sxy: f64 = pts.iter().map(|p| (p.0 - cx) * (p.1 - cy)).sum();
    if sxx + syy < 1e-12 {
        return None;
    }
    let theta = 0.5 * (2.0 * sxy).atan2(sxx - syy);
    let (dx, dy) = (theta.cos(), theta.sin());
    Some(((cx, cy), (cx + dx, cy + dy)))
}

fn dist_line(line: ((f64, f64), (f64, f64)), q: (f64, f64)) -> f64 {
    let (a, b) = line;
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = dx.hypot(dy);
    if len == 0.0 {
        return (q.0 - a.0).hypot(q.1 - a.1);
    }
    ((q.0 - a.0) * dy - (q.1 - a.1) * dx).abs() / len
}

pub fn corner_point_7(points: &[(f64, f64)]) -> Option<(f64, f64)> {
    if points.len() < 7 {
        return None;
    }
    let best_line = |pts: &[(f64, f64)]| -> Option<((f64, f64), (f64, f64))> {
        let mut best: Option<(f64, ((f64, f64), (f64, f64)))> = None;
        for skip in 0..pts.len() {
            let sub: Vec<(f64, f64)> = pts
                .iter()
                .enumerate()
                .filter(|&(i, _)| i != skip)
                .map(|(_, &p)| p)
                .collect();
            let Some(fit) = fit_any(&sub) else { continue };
            let res: f64 = sub.iter().map(|&q| dist_line(fit, q)).sum();
            if best.is_none_or(|(b, _)| res < b) {
                best = Some((res, fit));
            }
        }
        best.map(|(_, f)| f)
    };
    let lb = best_line(&points[0..3])?;
    let ll = best_line(&points[3..7])?;
    line_intersection(lb.0, lb.1, ll.0, ll.1)
}

pub fn circle_centre(p1: (f64, f64), p2: (f64, f64), p3: (f64, f64)) -> Option<(f64, f64)> {
    let d = 2.0 * (p1.0 * (p2.1 - p3.1) + p2.0 * (p3.1 - p1.1) + p3.0 * (p1.1 - p2.1));
    if d.abs() < 1e-12 {
        return None;
    }
    let r1 = p1.0 * p1.0 + p1.1 * p1.1;
    let r2 = p2.0 * p2.0 + p2.1 * p2.1;
    let r3 = p3.0 * p3.0 + p3.1 * p3.1;
    let cx = (r1 * (p2.1 - p3.1) + r2 * (p3.1 - p1.1) + r3 * (p1.1 - p2.1)) / d;
    let cy = (r1 * (p3.0 - p2.0) + r2 * (p1.0 - p3.0) + r3 * (p2.0 - p1.0)) / d;
    Some((cx, cy))
}

pub fn two_point_angle(p1: (f64, f64), p2: (f64, f64)) -> f64 {
    edge_angle(&[p1, p2], 0)
}

pub fn origin_from_corner(
    corner: (f64, f64),
    p: &EdgeSeekParams,
) -> Result<(f64, f64), EdgeSeekError> {
    let (sx, sy) = p.directions()?;
    Ok((
        corner.0 + sx as f64 * p.offset_x,
        corner.1 + sy as f64 * p.offset_y,
    ))
}

pub fn edge_seek_command(p: &EdgeSeekParams) -> Vec<u32> {
    vec![
        CMD_EDGE_SEEK,
        F::ftol(F::ftol(p.zf_follow_speed) as f64 * 10.0) as u32,
        F::ftol(p.follow_height * 1000.0) as u32,
        F::ftol(p.up_height * 1000.0) as u32,
        p.sensitivity as u32,
        F::ftol(p.step_height * 1000.0) as u32,
        0,
        F::ftol(p.out_speed * 10.0) as u32,
        1,
    ]
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EdgeSeekResult {
    pub mode: i32,
    pub points: Vec<(f64, f64)>,
    pub corner: Option<(f64, f64)>,
    pub origin: Option<(f64, f64)>,
    pub angle: f64,
    pub centre: Option<(f64, f64)>,
}

impl EdgeSeekResult {
    pub fn angle_deg(&self) -> f64 {
        self.angle.to_degrees()
    }
}

pub struct EdgeSeeker {
    pub card: CardHandle,
    pub params: EdgeSeekParams,
    pub ppm: f64,
    pub ax: usize,
    pub ay: usize,
    pub poll_s: f64,
    pub cancel: Arc<AtomicBool>,
}

impl EdgeSeeker {
    pub fn new(card: CardHandle, params: EdgeSeekParams, ppm: f64) -> Self {
        Self {
            card,
            params,
            ppm,
            ax: 0,
            ay: 1,
            poll_s: 0.03,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    fn wait_idle(&self) -> Result<(), EdgeSeekError> {
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_secs_f64(self.params.timeout_s);
        while std::time::Instant::now() < deadline {
            if self.cancel.load(std::sync::atomic::Ordering::SeqCst) {
                let _ = self.card.stop_axes(0x1F);
                return Err(EdgeSeekError("edge seek cancelled".into()));
            }
            let st = self
                .card
                .read_status()
                .map_err(|e| EdgeSeekError(e.to_string()))?;
            if st.machine_state() == 0 {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_secs_f64(self.poll_s));
        }
        Err(EdgeSeekError("edge seek timed out waiting for idle".into()))
    }

    fn move_to_abs(&self, target: (f64, f64)) -> Result<(), EdgeSeekError> {
        let st = self
            .card
            .read_status()
            .map_err(|e| EdgeSeekError(e.to_string()))?;
        let dx = ((target.0 - st.position_mm(self.ax)) * self.ppm).round_ties_even() as i32;
        let dy = ((target.1 - st.position_mm(self.ay)) * self.ppm).round_ties_even() as i32;
        let mask = (1u32 << self.ax) | (1u32 << self.ay);
        let spd = (self.params.move_speed * self.ppm).round_ties_even() as i32;
        let acc = self.params.move_acc.round_ties_even() as i32;
        self.card
            .move_rel(mask, spd, acc, &[dx, dy], false)
            .map_err(|e| EdgeSeekError(e.to_string()))?;
        self.wait_idle()
    }

    fn probe_one(&self, sp: SeekPoint, travel_mm: f64) -> Result<(f64, f64), EdgeSeekError> {
        self.move_to_abs(sp.start)?;
        self.card
            .write_reg(F::REG_MAILBOX, CMD_CANCEL)
            .map_err(|e| EdgeSeekError(e.to_string()))?;
        self.card
            .command(&edge_seek_command(&self.params))
            .map_err(|e| EdgeSeekError(e.to_string()))?;
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_secs_f64(self.params.timeout_s);
        loop {
            if self.cancel.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(EdgeSeekError("edge seek cancelled".into()));
            }
            if std::time::Instant::now() >= deadline {
                return Err(EdgeSeekError("follower did not arm edge seek".into()));
            }
            let zf = self
                .card
                .read_regs(ZF_BASE, 4)
                .map_err(|e| EdgeSeekError(e.to_string()))?;
            if (zf[ZF_RUN_STATUS] & 0xFF) == ZF_EDGE_ARMED_STATE
                && zf[ZF_RUN_COMMAND] == CMD_EDGE_SEEK
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_secs_f64(self.poll_s));
        }
        let d = (sp.sign as f64 * travel_mm * self.ppm).round_ties_even() as i32;
        let (dx, dy) = if sp.axis == 0 { (d, 0) } else { (0, d) };
        let mask = (1u32 << self.ax) | (1u32 << self.ay);
        let spd = (self.params.out_speed * self.ppm).round_ties_even() as i32;
        let acc = self.params.move_acc.round_ties_even() as i32;
        self.card
            .move_rel(mask, spd, acc, &[dx, dy], false)
            .map_err(|e| EdgeSeekError(e.to_string()))?;
        loop {
            if self.cancel.load(std::sync::atomic::Ordering::SeqCst) {
                let _ = self.card.stop_axes(0x1F);
                return Err(EdgeSeekError("edge seek cancelled".into()));
            }
            if std::time::Instant::now() >= deadline {
                let _ = self.card.stop_axes(0x1F);
                return Err(EdgeSeekError("edge not found before timeout".into()));
            }
            let zf = self
                .card
                .read_regs(ZF_BASE, 16)
                .map_err(|e| EdgeSeekError(e.to_string()))?;
            if zf[ZF_RUN_STATUS] == ZF_EDGE_FOUND {
                let _ = self.card.stop_axes(0x1F);
                let _ = self.wait_idle();
                let samples = zf[ZF_EDGE_POINT] as f64;
                let dist_mm = self.params.slow_speed * SAMPLE_S * samples;
                let pt = if sp.axis == 0 {
                    (sp.start.0 + sp.sign as f64 * dist_mm, sp.start.1)
                } else {
                    (sp.start.0, sp.start.1 + sp.sign as f64 * dist_mm)
                };
                return Ok(pt);
            }
            std::thread::sleep(std::time::Duration::from_secs_f64(self.poll_s));
        }
    }

    pub fn run_capacitive(
        &self,
        n: Option<i32>,
        start: Option<(f64, f64)>,
        go_to_origin: bool,
    ) -> Result<EdgeSeekResult, EdgeSeekError> {
        let mode = n.unwrap_or(self.params.mode);
        let s0 = start.unwrap_or(self.params.start);
        let plan = plan_points(s0, mode, &self.params)?;
        let mut points = Vec::with_capacity(plan.len());
        for sp in plan {
            points.push(self.probe_one(sp, SEEK_TRAVEL_MM)?);
        }
        let corner = corner_point(&points, mode);
        let angle = edge_angle(&points, mode);
        let origin = match corner {
            Some(c) => Some(origin_from_corner(c, &self.params)?),
            None => None,
        };
        if go_to_origin && let Some(o) = origin {
            self.move_to_abs(o)?;
        }
        Ok(EdgeSeekResult {
            mode,
            points,
            corner,
            origin,
            angle,
            centre: None,
        })
    }

    pub fn run_disc(
        &self,
        centre_guess: Option<(f64, f64)>,
        go_to_centre: bool,
    ) -> Result<EdgeSeekResult, EdgeSeekError> {
        let s0 = centre_guess.unwrap_or(self.params.start);
        let probes = [
            SeekPoint {
                start: s0,
                axis: 0,
                sign: 1,
            },
            SeekPoint {
                start: s0,
                axis: 0,
                sign: -1,
            },
            SeekPoint {
                start: s0,
                axis: 1,
                sign: 1,
            },
        ];
        let mut points = Vec::with_capacity(3);
        for sp in probes {
            points.push(self.probe_one(sp, DISC_TRAVEL_MM)?);
        }
        let centre = circle_centre(points[0], points[1], points[2]);
        if go_to_centre && let Some(c) = centre {
            self.move_to_abs(c)?;
        }
        Ok(EdgeSeekResult {
            mode: 3,
            points,
            corner: None,
            origin: centre,
            angle: 0.0,
            centre,
        })
    }
}
