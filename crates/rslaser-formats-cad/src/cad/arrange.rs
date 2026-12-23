//! Part alignment and distribution helpers.

use rslaser_model::{Arc, BBox, Line, Part, Point, Segment};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlignMode {
    Left,
    Right,
    CenterX,
    Top,
    Bottom,
    CenterY,
    Center,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DistributeMode {
    HorizontalGap,
    VerticalGap,
    HorizontalCenter,
    VerticalCenter,
}

fn translate_part(part: &mut Part, dx: f64, dy: f64) {
    if dx.abs() <= 1e-12 && dy.abs() <= 1e-12 {
        return;
    }
    let tr = |p: Point| Point::new(p.x + dx, p.y + dy);
    for c in &mut part.contours {
        for s in &mut c.segments {
            *s = match *s {
                Segment::Line(l) => Segment::Line(Line::new(tr(l.start), tr(l.end))),
                Segment::Arc(a) => {
                    Segment::Arc(Arc::new(tr(a.start), tr(a.end), tr(a.center), a.ccw))
                }
            };
        }
    }
}

fn combined_bbox(boxes: &[BBox]) -> Option<BBox> {
    let first = *boxes.first()?;
    Some(boxes[1..].iter().copied().fold(first, BBox::union))
}

pub fn align_parts(parts: &mut [Part], mode: AlignMode) {
    let indices: Vec<usize> = parts
        .iter()
        .enumerate()
        .filter(|(_, p)| !p.contours.is_empty())
        .map(|(i, _)| i)
        .collect();
    if indices.len() < 2 {
        return;
    }
    let boxes: Vec<BBox> = indices.iter().map(|&i| parts[i].bbox()).collect();
    let Some(ref_box) = combined_bbox(&boxes) else {
        return;
    };
    let rx0 = ref_box.min.x;
    let ry0 = ref_box.min.y;
    let rx1 = ref_box.max.x;
    let ry1 = ref_box.max.y;
    let rcx = 0.5 * (rx0 + rx1);
    let rcy = 0.5 * (ry0 + ry1);

    for (&i, b) in indices.iter().zip(boxes.iter()) {
        let mut dx = 0.0;
        let mut dy = 0.0;
        match mode {
            AlignMode::Left => dx = rx0 - b.min.x,
            AlignMode::Right => dx = rx1 - b.max.x,
            AlignMode::CenterX => dx = rcx - 0.5 * (b.min.x + b.max.x),
            AlignMode::Top => dy = ry1 - b.max.y,
            AlignMode::Bottom => dy = ry0 - b.min.y,
            AlignMode::CenterY => dy = rcy - 0.5 * (b.min.y + b.max.y),
            AlignMode::Center => {
                dx = rcx - 0.5 * (b.min.x + b.max.x);
                dy = rcy - 0.5 * (b.min.y + b.max.y);
            }
        }
        translate_part(&mut parts[i], dx, dy);
    }
}

pub fn distribute_parts(parts: &mut [Part], mode: DistributeMode) {
    let mut items: Vec<(usize, BBox)> = parts
        .iter()
        .enumerate()
        .filter(|(_, p)| !p.contours.is_empty())
        .map(|(i, p)| (i, p.bbox()))
        .collect();
    if items.len() < 3 {
        return;
    }
    let n = items.len();
    match mode {
        DistributeMode::HorizontalGap => {
            items.sort_by(|a, b| a.1.min.x.total_cmp(&b.1.min.x).then_with(|| a.0.cmp(&b.0)));
            let span = items[n - 1].1.max.x - items[0].1.min.x;
            let total_w: f64 = items.iter().map(|(_, b)| b.width()).sum();
            let gap = (span - total_w) / ((n - 1) as f64);
            let mut cursor = items[0].1.max.x;
            for &(idx, b) in &items[1..n - 1] {
                let target_min = cursor + gap;
                translate_part(&mut parts[idx], target_min - b.min.x, 0.0);
                cursor = target_min + b.width();
            }
        }
        DistributeMode::VerticalGap => {
            items.sort_by(|a, b| a.1.min.y.total_cmp(&b.1.min.y).then_with(|| a.0.cmp(&b.0)));
            let span = items[n - 1].1.max.y - items[0].1.min.y;
            let total_h: f64 = items.iter().map(|(_, b)| b.height()).sum();
            let gap = (span - total_h) / ((n - 1) as f64);
            let mut cursor = items[0].1.max.y;
            for &(idx, b) in &items[1..n - 1] {
                let target_min = cursor + gap;
                translate_part(&mut parts[idx], 0.0, target_min - b.min.y);
                cursor = target_min + b.height();
            }
        }
        DistributeMode::HorizontalCenter => {
            items.sort_by(|a, b| {
                a.1.center()
                    .x
                    .total_cmp(&b.1.center().x)
                    .then_with(|| a.0.cmp(&b.0))
            });
            let c0 = items[0].1.center().x;
            let c1 = items[n - 1].1.center().x;
            let step = (c1 - c0) / ((n - 1) as f64);
            for (k, &(idx, b)) in items.iter().enumerate().skip(1).take(n - 2) {
                let target = c0 + (k as f64) * step;
                translate_part(&mut parts[idx], target - b.center().x, 0.0);
            }
        }
        DistributeMode::VerticalCenter => {
            items.sort_by(|a, b| {
                a.1.center()
                    .y
                    .total_cmp(&b.1.center().y)
                    .then_with(|| a.0.cmp(&b.0))
            });
            let c0 = items[0].1.center().y;
            let c1 = items[n - 1].1.center().y;
            let step = (c1 - c0) / ((n - 1) as f64);
            for (k, &(idx, b)) in items.iter().enumerate().skip(1).take(n - 2) {
                let target = c0 + (k as f64) * step;
                translate_part(&mut parts[idx], 0.0, target - b.center().y);
            }
        }
    }
}
