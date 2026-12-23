//! Two-stage `JobService`: fast toolpath preview followed by Rayon NC compilation
//! with a bounded `256 MiB` / `6`-plan LRU cache.

use crate::costing::{CostCard, CostInput, CostRates, estimate_cost};
use crate::preview::{Timeline, TimelineSample, build_timeline};
use rslaser_cam_nc::cam::{CamParams, build_toolpath};
use rslaser_cam_nc::nc::{CompiledJob, Machine, ProcessConfig, compile_job_parallel};
use rslaser_model::{Document, Point, py312_fsum};
use rslaser_toolpath::MotionItem;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::Arc;
use thiserror::Error;

pub const DEFAULT_CACHE_BYTES: usize = 256 * 1024 * 1024;
pub const DEFAULT_CACHE_PLANS: usize = 6;
const DEFAULT_TIMELINE_SAMPLES: usize = 4096;

#[derive(Debug, Error)]
pub enum JobError {
    #[error("compile error: {0}")]
    Compile(String),
    #[error("empty document")]
    EmptyDocument,
}

#[derive(Debug, Clone)]
pub struct JobCompileRequest {
    pub cache_key: String,
    pub doc: Arc<Document>,
    pub cam: CamParams,
    pub machine: Machine,
    pub process: ProcessConfig,
    pub dry_run: bool,
    pub cost_rates: Option<CostRates>,
}

#[derive(Debug, Clone)]
pub struct PreviewResult {
    pub cache_key: String,
    pub items: Vec<MotionItem>,
    pub est_time_s: f64,
    pub cut_length_m: f64,
    pub rapid_length_m: f64,
    pub pierces: u32,
}

#[derive(Debug, Clone)]
pub struct PlannedJob {
    pub cache_key: String,
    pub compiled: Arc<CompiledJob>,
    pub timeline: Timeline,
    pub cost: CostCard,
    pub approx_bytes: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobCacheStats {
    pub entries: usize,
    pub used_bytes: usize,
    pub max_bytes: usize,
    pub max_plans: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

fn doc_has_geometry(doc: &Document) -> bool {
    doc.parts
        .iter()
        .any(|p| p.contours.iter().any(|c| !c.segments.is_empty()))
}

fn motion_item_len_and_time(
    item: &MotionItem,
    cur: &mut Point,
    rapid_speed: f64,
) -> (f64, f64, f64, u32) {
    // Returns (cut_mm, rapid_mm, time_s, pierce_inc)
    match item {
        MotionItem::CutMove(m) => {
            let len = m.start.dist_to(m.end);
            let feed = m.feed.max(1e-3);
            *cur = m.end;
            if m.laser {
                (len, 0.0, len / feed, 0)
            } else {
                (0.0, len, len / feed, 0)
            }
        }
        MotionItem::CutArc(a) => {
            let r = a.start.dist_to(a.center);
            let a0 = (a.start.y - a.center.y).atan2(a.start.x - a.center.x);
            let a1 = (a.end.y - a.center.y).atan2(a.end.x - a.center.x);
            let mut sweep = if a.ccw { a1 - a0 } else { a0 - a1 };
            if sweep <= 0.0 {
                sweep += std::f64::consts::TAU;
            }
            let len = if a.start.dist_to(a.end) <= 1e-9 && r > 0.0 {
                std::f64::consts::TAU * r
            } else {
                r * sweep
            };
            let feed = a.feed.max(1e-3);
            *cur = a.end;
            if a.laser {
                (len, 0.0, len / feed, 0)
            } else {
                (0.0, len, len / feed, 0)
            }
        }
        MotionItem::CutSpline(sp) => {
            let pts = if !sp.sampled.is_empty() {
                &sp.sampled
            } else {
                &sp.ctrl
            };
            let len = py312_fsum(pts.windows(2).map(|w| w[0].dist_to(w[1])));
            if let Some(&last) = pts.last() {
                *cur = last;
            }
            let feed = sp.feed.max(1e-3);
            if sp.laser {
                (len, 0.0, len / feed, 0)
            } else {
                (0.0, len, len / feed, 0)
            }
        }
        MotionItem::Rapid(r) => {
            let len = cur.dist_to(r.end);
            *cur = r.end;
            (0.0, len, len / rapid_speed.max(1e-3), 0)
        }
        MotionItem::Pierce(p) => (0.0, 0.0, p.time_s.max(0.0), 1),
        MotionItem::Delay(d) => (0.0, 0.0, d.seconds.max(0.0), 0),
        _ => (0.0, 0.0, 0.0, 0),
    }
}

fn approx_planned_bytes(compiled: &CompiledJob, timeline: &Timeline) -> usize {
    let wire_bytes: usize = compiled
        .wire
        .iter()
        .map(|f| std::mem::size_of::<Vec<u32>>() + f.len() * 4)
        .sum();
    let packed_bytes: usize = compiled
        .packed
        .items
        .iter()
        .map(|(_, f)| 8 + std::mem::size_of::<Vec<u32>>() + f.len() * 4)
        .sum();
    let starts_bytes = compiled.starts.len() * std::mem::size_of::<usize>();
    let timeline_bytes = timeline.samples.len() * std::mem::size_of::<TimelineSample>();
    wire_bytes
        .saturating_add(packed_bytes)
        .saturating_add(starts_bytes)
        .saturating_add(timeline_bytes)
        .max(1)
}

/// Two-stage preview + Rayon compile service with bounded byte & count LRU caching.
#[derive(Debug)]
pub struct JobService {
    max_bytes: usize,
    max_plans: usize,
    cache: VecDeque<(String, Arc<PlannedJob>)>,
    stats: JobCacheStats,
}

impl Default for JobService {
    fn default() -> Self {
        Self::new(DEFAULT_CACHE_BYTES, DEFAULT_CACHE_PLANS)
    }
}

impl JobService {
    pub fn new(max_bytes: usize, max_plans: usize) -> Self {
        Self {
            max_bytes,
            max_plans,
            cache: VecDeque::new(),
            stats: JobCacheStats {
                max_bytes,
                max_plans,
                ..Default::default()
            },
        }
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn max_plans(&self) -> usize {
        self.max_plans
    }

    pub fn stats(&self) -> JobCacheStats {
        self.stats
    }

    pub fn preview_toolpath(&self, req: &JobCompileRequest) -> Result<PreviewResult, JobError> {
        if !doc_has_geometry(&req.doc) {
            return Err(JobError::EmptyDocument);
        }
        let items = build_toolpath(&req.doc, &req.cam);
        let mut cur = Point::origin();
        let mut cut_mm = Vec::new();
        let mut rapid_mm = Vec::new();
        let mut times = Vec::new();
        let mut pierces = 0u32;

        for it in &items {
            let (c, r, t, p) = motion_item_len_and_time(it, &mut cur, 500.0);
            if c > 0.0 {
                cut_mm.push(c);
            }
            if r > 0.0 {
                rapid_mm.push(r);
            }
            if t > 0.0 {
                times.push(t);
            }
            pierces += p;
        }

        Ok(PreviewResult {
            cache_key: req.cache_key.clone(),
            items,
            est_time_s: py312_fsum(times.into_iter()),
            cut_length_m: py312_fsum(cut_mm.into_iter()) / 1000.0,
            rapid_length_m: py312_fsum(rapid_mm.into_iter()) / 1000.0,
            pierces,
        })
    }

    pub fn compile_rayon(&mut self, req: &JobCompileRequest) -> Result<Arc<PlannedJob>, JobError> {
        if let Some(hit) = self.get_cached(&req.cache_key) {
            return Ok(hit);
        }
        if !doc_has_geometry(&req.doc) {
            return Err(JobError::EmptyDocument);
        }

        let compiled =
            compile_job_parallel(&req.doc, &req.cam, &req.machine, &req.process, req.dry_run)
                .map_err(|e| JobError::Compile(e.to_string()))?;

        let items = build_toolpath(&req.doc, &req.cam);
        let pierces = items
            .iter()
            .filter(|it| matches!(it, MotionItem::Pierce(_)))
            .count() as u32;
        let bbox = req.doc.bbox();
        let sheet_area_m2 = if bbox.is_empty() {
            (req.machine.work_width_mm * req.machine.work_height_mm) / 1e6
        } else {
            ((bbox.max_x() - bbox.min_x()).max(0.0) * (bbox.max_y() - bbox.min_y()).max(0.0)) / 1e6
        };
        let cut_time_s = (compiled.estimate_total_s - compiled.process_time_s).max(0.0);
        let rates = req.cost_rates.clone().unwrap_or_default();
        let cost = estimate_cost(
            &CostInput {
                total_time_s: compiled.estimate_total_s,
                cut_time_s,
                cut_length_m: compiled.laser_on_length_mm / 1000.0,
                rapid_length_m: compiled.rapid_length_mm / 1000.0,
                pierces,
                sheet_area_m2,
            },
            &rates,
        );

        let timeline = build_timeline(&compiled, DEFAULT_TIMELINE_SAMPLES);
        let approx_bytes = approx_planned_bytes(&compiled, &timeline);
        let planned = Arc::new(PlannedJob {
            cache_key: req.cache_key.clone(),
            compiled: Arc::new(compiled),
            timeline,
            cost,
            approx_bytes,
        });

        self.insert_cached(req.cache_key.clone(), Arc::clone(&planned));
        Ok(planned)
    }

    fn insert_cached(&mut self, key: String, job: Arc<PlannedJob>) {
        if let Some(pos) = self.cache.iter().position(|(k, _)| k == &key)
            && let Some((_, old)) = self.cache.remove(pos)
        {
            self.stats.used_bytes = self.stats.used_bytes.saturating_sub(old.approx_bytes);
        }

        if self.max_plans == 0 || self.max_bytes == 0 {
            self.stats.entries = self.cache.len();
            return;
        }

        self.stats.used_bytes = self.stats.used_bytes.saturating_add(job.approx_bytes);
        self.cache.push_back((key, job));

        while self.cache.len() > self.max_plans
            || (self.cache.len() > 1 && self.stats.used_bytes > self.max_bytes)
        {
            if let Some((_, evicted)) = self.cache.pop_front() {
                self.stats.used_bytes = self.stats.used_bytes.saturating_sub(evicted.approx_bytes);
                self.stats.evictions = self.stats.evictions.saturating_add(1);
            }
        }
        self.stats.entries = self.cache.len();
    }

    pub fn get_cached(&mut self, cache_key: &str) -> Option<Arc<PlannedJob>> {
        if let Some(pos) = self.cache.iter().position(|(k, _)| k == cache_key) {
            let entry = self.cache.remove(pos)?;
            let ret = Arc::clone(&entry.1);
            self.cache.push_back(entry);
            self.stats.hits = self.stats.hits.saturating_add(1);
            return Some(ret);
        }
        self.stats.misses = self.stats.misses.saturating_add(1);
        None
    }

    pub fn clear_cache(&mut self) {
        self.cache.clear();
        self.stats.entries = 0;
        self.stats.used_bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::scrub_at_fraction;
    use indexmap::IndexMap;
    use rslaser_model::{Contour, Craft, Line, Part, Segment};

    fn square_doc(size: f64) -> Arc<Document> {
        let c = Contour::new(
            vec![
                Segment::Line(Line::new(Point::new(0.0, 0.0), Point::new(size, 0.0))),
                Segment::Line(Line::new(Point::new(size, 0.0), Point::new(size, size))),
                Segment::Line(Line::new(Point::new(size, size), Point::new(0.0, size))),
                Segment::Line(Line::new(Point::new(0.0, size), Point::new(0.0, 0.0))),
            ],
            true,
        );
        Arc::new(Document::new(
            vec![Part::new("sq", vec![c], Craft::default())],
            IndexMap::new(),
        ))
    }

    #[test]
    fn preview_compile_timeline_and_lru_cache_evict_properly() {
        let mut svc = JobService::new(DEFAULT_CACHE_BYTES, 2);
        let mk_req = |key: &str, sz: f64| JobCompileRequest {
            cache_key: key.to_string(),
            doc: square_doc(sz),
            cam: CamParams::default(),
            machine: Machine::default(),
            process: ProcessConfig::default(),
            dry_run: false,
            cost_rates: None,
        };

        let r1 = mk_req("k1", 20.0);
        let prev = svc.preview_toolpath(&r1).unwrap();
        assert!(prev.cut_length_m > 0.0);
        assert!(prev.est_time_s > 0.0);

        let p1 = svc.compile_rayon(&r1).unwrap();
        assert!(!p1.compiled.wire.is_empty());
        assert!(p1.cost.total > 0.0);
        let mid = scrub_at_fraction(&p1.timeline, 0.5).unwrap();
        assert!((mid.progress - 0.5).abs() <= 0.05);

        // Second compile hits cache.
        let p1_hit = svc.compile_rayon(&r1).unwrap();
        assert!(Arc::ptr_eq(&p1, &p1_hit));
        assert_eq!(svc.stats().hits, 1);

        // Pushing k2 and k3 with max_plans=2 evicts k1.
        svc.compile_rayon(&mk_req("k2", 25.0)).unwrap();
        svc.compile_rayon(&mk_req("k3", 30.0)).unwrap();
        assert_eq!(svc.stats().entries, 2);
        assert_eq!(svc.stats().evictions, 1);
        assert!(svc.get_cached("k1").is_none());
    }
}
