//! 6 simulator-only operator training lessons backed by [`Procedure`].
//! Lessons refuse to start unless `is_simulator == true`, and tag runs as `practice`.

use crate::procedures::{HaltCallback, Procedure, ProcedureState, ProcedureStep, StepKind};
use indexmap::IndexMap;
use rslaser_model::{Arc, Contour, Craft, Document, LayerParams, Line, Part, Point, Segment};
use serde::{Deserialize, Serialize};
use serde_json::json;
use thiserror::Error;

pub const LESSON_COUNT: usize = 6;
pub const TASK_TIMEOUT_S: f64 = 900.0;
pub const PRACTICE_SPEED_MM_S: f64 = 40.0;

#[derive(Debug, Error)]
pub enum PracticeError {
    #[error("practice lessons may only run on the simulator")]
    SimulatorRequired,
    #[error("unknown practice lesson: {0}")]
    UnknownLesson(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PracticeLessonId {
    LoadSheet,
    Frame,
    FirstCut,
    Hold,
    Alarm,
    Resume,
}

impl PracticeLessonId {
    pub const ALL: [Self; LESSON_COUNT] = [
        Self::LoadSheet,
        Self::Frame,
        Self::FirstCut,
        Self::Hold,
        Self::Alarm,
        Self::Resume,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LoadSheet => "load_sheet",
            Self::Frame => "frame",
            Self::FirstCut => "first_cut",
            Self::Hold => "hold",
            Self::Alarm => "alarm",
            Self::Resume => "resume",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PracticeLesson {
    pub id: PracticeLessonId,
    pub title: String,
    pub summary: String,
    pub procedure: Procedure,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LessonProgress {
    pub passed: bool,
    pub attempts: u32,
    pub best_time_s: Option<f64>,
    pub last_time_s: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct PracticeService {
    lessons: Vec<PracticeLesson>,
    active: Option<PracticeLessonId>,
    progress: IndexMap<String, LessonProgress>,
}

impl Default for PracticeService {
    fn default() -> Self {
        Self::new()
    }
}

impl PracticeService {
    pub fn new() -> Self {
        Self {
            lessons: default_lessons(),
            active: None,
            progress: IndexMap::new(),
        }
    }

    pub fn lessons(&self) -> &[PracticeLesson] {
        &self.lessons
    }

    pub fn active(&self) -> Option<PracticeLessonId> {
        self.active
    }

    pub fn progress(&self) -> &IndexMap<String, LessonProgress> {
        &self.progress
    }

    pub fn start_lesson(
        &mut self,
        id: PracticeLessonId,
        is_simulator: bool,
    ) -> Result<&PracticeLesson, PracticeError> {
        if !is_simulator {
            return Err(PracticeError::SimulatorRequired);
        }
        let pos = self
            .lessons
            .iter()
            .position(|l| l.id == id)
            .ok_or_else(|| PracticeError::UnknownLesson(id.as_str().to_string()))?;
        self.lessons[pos].procedure.state = crate::procedures::ProcedureState::Idle;
        let _ = self.lessons[pos].procedure.start();
        self.active = Some(id);
        let prog = self.progress.entry(id.as_str().to_string()).or_default();
        prog.attempts = prog.attempts.saturating_add(1);
        Ok(&self.lessons[pos])
    }

    pub fn abort_active(&mut self, halter: &mut dyn HaltCallback) {
        if let Some(id) = self.active.take()
            && let Some(lesson) = self.lessons.iter_mut().find(|l| l.id == id)
        {
            lesson.procedure.abort("practice aborted", halter);
        }
    }

    pub fn active_lesson_mut(&mut self) -> Option<&mut PracticeLesson> {
        let id = self.active?;
        self.lessons.iter_mut().find(|l| l.id == id)
    }

    /// Mark the active lesson complete, updating passed flag and best/last duration.
    pub fn complete_active(&mut self, elapsed_s: f64) -> Option<PracticeLessonId> {
        let id = self.active.take()?;
        if let Some(lesson) = self.lessons.iter_mut().find(|l| l.id == id) {
            lesson.procedure.state = ProcedureState::Done;
            lesson.procedure.current_index = lesson.procedure.steps.len();
        }
        let dur = elapsed_s.max(0.0);
        let prog = self.progress.entry(id.as_str().to_string()).or_default();
        prog.passed = true;
        prog.last_time_s = Some(dur);
        prog.best_time_s = Some(match prog.best_time_s {
            Some(prev) => prev.min(dur),
            None => dur,
        });
        Some(id)
    }
}

fn practice_rect(x0: f64, y0: f64, w: f64, h: f64) -> Contour {
    let pts = [
        Point::new(x0, y0),
        Point::new(x0 + w, y0),
        Point::new(x0 + w, y0 + h),
        Point::new(x0, y0 + h),
    ];
    Contour::new(
        (0..4)
            .map(|i| Segment::Line(Line::new(pts[i], pts[(i + 1) % 4])))
            .collect(),
        true,
    )
}

fn practice_circle(cx: f64, cy: f64, r: f64) -> Contour {
    let p_pos = Point::new(cx + r, cy);
    let p_neg = Point::new(cx - r, cy);
    let c = Point::new(cx, cy);
    Contour::new(
        vec![
            Segment::Arc(Arc {
                start: p_pos,
                end: p_neg,
                center: c,
                ccw: true,
            }),
            Segment::Arc(Arc {
                start: p_neg,
                end: p_pos,
                center: c,
                ccw: true,
            }),
        ],
        true,
    )
}

/// Build the canonical 300 × 200 mm simulator practice sheet (`plate`, `bracket`, `washer`)
/// matching Python `services/practice.py::practice_document`.
pub fn practice_document() -> Document {
    let plate = Part::new(
        "practice plate",
        vec![
            practice_circle(60.0, 60.0, 12.0),
            practice_circle(140.0, 60.0, 12.0),
            practice_rect(20.0, 20.0, 160.0, 80.0),
        ],
        Craft {
            layer: 1,
            ..Craft::default()
        },
    );
    let bracket = Part::new(
        "practice bracket",
        vec![practice_rect(200.0, 20.0, 80.0, 60.0)],
        Craft {
            layer: 1,
            ..Craft::default()
        },
    );
    let washer = Part::new(
        "practice washer",
        vec![
            practice_circle(240.0, 140.0, 10.0),
            practice_circle(240.0, 140.0, 30.0),
        ],
        Craft {
            layer: 1,
            ..Craft::default()
        },
    );
    let mut layer = LayerParams::new(1);
    layer.speed = PRACTICE_SPEED_MM_S;
    layer.power_pct = 30.0;
    let mut layers = IndexMap::new();
    layers.insert(1, layer);
    let mut doc = Document::new(vec![plate, bracket, washer], layers);
    doc.extra.insert("practice".to_string(), json!(true));
    doc.extra.insert("sheet_width_mm".to_string(), json!(300.0));
    doc.extra
        .insert("sheet_height_mm".to_string(), json!(200.0));
    doc.extra
        .insert("sheet_bounds".to_string(), json!([0.0, 0.0, 300.0, 200.0]));
    doc
}

/// Check whether `doc` is a simulator practice sheet created by [`practice_document`].
pub fn is_practice_document(doc: &Document) -> bool {
    doc.extra
        .get("practice")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        && !doc.parts.is_empty()
}

fn lesson(
    id: PracticeLessonId,
    title: &str,
    summary: &str,
    steps: Vec<(&str, &str, &str, StepKind)>,
) -> PracticeLesson {
    let p_steps = steps
        .into_iter()
        .map(|(sid, stitle, stext, kind)| ProcedureStep {
            id: sid.to_string(),
            title: stitle.to_string(),
            text: stext.to_string(),
            kind,
            auto_advance: false,
            requires_armed: false,
        })
        .collect();
    PracticeLesson {
        id,
        title: title.to_string(),
        summary: summary.to_string(),
        procedure: Procedure::new(format!("practice:{}", id.as_str()), title, p_steps),
    }
}

pub fn default_lessons() -> Vec<PracticeLesson> {
    vec![
        lesson(
            PracticeLessonId::LoadSheet,
            "Load Sheet",
            "Practice verifying sheet material, thickness, and loading a recipe.",
            vec![
                (
                    "select",
                    "Select Sheet",
                    "Enter material and thickness.",
                    StepKind::Action,
                ),
                (
                    "verify",
                    "Verify Recipe",
                    "Confirm MaterialGate matches.",
                    StepKind::Confirm,
                ),
            ],
        ),
        lesson(
            PracticeLessonId::Frame,
            "Frame Workpiece",
            "Practice dry-run bounding-box framing before starting a cut.",
            vec![
                (
                    "arm",
                    "Arm Simulator",
                    "Arm the simulated machine.",
                    StepKind::Action,
                ),
                (
                    "frame",
                    "Run Frame",
                    "Trace the job bounding box without beam emission.",
                    StepKind::Action,
                ),
            ],
        ),
        lesson(
            PracticeLessonId::FirstCut,
            "First Cut",
            "Complete an end-to-end simulated cutting job safely.",
            vec![
                (
                    "home",
                    "Home Machine",
                    "Home X/Y/Zf in the simulator.",
                    StepKind::Action,
                ),
                (
                    "start",
                    "Start Job",
                    "Launch the practice cut job.",
                    StepKind::Action,
                ),
                (
                    "done",
                    "Confirm Completion",
                    "Inspect simulated cut summary.",
                    StepKind::Confirm,
                ),
            ],
        ),
        lesson(
            PracticeLessonId::Hold,
            "Feed Hold",
            "Practice pausing mid-cut and resuming cleanly.",
            vec![
                (
                    "pause",
                    "Press Hold",
                    "Trigger feed hold during cutting.",
                    StepKind::Action,
                ),
                (
                    "resume",
                    "Resume Cut",
                    "Resume after verifying the head.",
                    StepKind::Action,
                ),
            ],
        ),
        lesson(
            PracticeLessonId::Alarm,
            "Alarm Recovery",
            "Practice diagnosing and clearing an injected simulator alarm.",
            vec![
                (
                    "inspect",
                    "Read Alarm",
                    "Inspect active alarm code and message.",
                    StepKind::Info,
                ),
                (
                    "clear",
                    "Clear Alarm",
                    "Reset the fault after resolving the condition.",
                    StepKind::Action,
                ),
            ],
        ),
        lesson(
            PracticeLessonId::Resume,
            "Breakpoint Resume",
            "Practice resuming an interrupted job from a saved breakpoint.",
            vec![
                (
                    "locate",
                    "Select Breakpoint",
                    "Load the saved resume point.",
                    StepKind::Action,
                ),
                (
                    "continue",
                    "Resume Job",
                    "Continue cutting from the verified segment.",
                    StepKind::Action,
                ),
            ],
        ),
    ]
}
