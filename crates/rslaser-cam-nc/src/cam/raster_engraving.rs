//! Raster engraving toolpath compilation from `RasterEngravingData`.

use rslaser_model::{Point, RasterEngravingData};
use rslaser_toolpath::{CutMove, Follow, LaserOn, LayerChange, Marker, MotionItem, Pierce, Rapid};

pub fn compile_raster_engraving(data: &RasterEngravingData, speed: f64) -> Vec<MotionItem> {
    let n = data.len();
    if n == 0 {
        return Vec::new();
    }
    let feed = if speed > 0.0 { speed } else { 100.0 };
    let layer = 1;
    let mut items = Vec::with_capacity(n * 8);
    let mut pos: Option<Point> = None;
    let mut layer_set = false;

    for i in 0..n {
        let r = data.row[i] as usize;
        if r >= data.row_y.len() {
            continue;
        }
        let y = data.row_y[r];
        let s = Point::new(data.x0[i], y);
        let e = Point::new(data.x1[i], y);
        if s.dist_to(e) < 1e-6 {
            continue;
        }
        items.push(MotionItem::Marker(Marker {
            kind: "contour".to_string(),
            part: 0,
            contour: i as i32,
            info: None,
        }));
        if let Some(prev) = pos {
            if prev.dist_to(s) > 1e-9 {
                items.push(MotionItem::Rapid(Rapid::new(prev, s, true)));
            }
        } else if s.dist_to(Point::origin()) > 1e-9 {
            items.push(MotionItem::Rapid(Rapid::new(Point::origin(), s, true)));
        }
        if !layer_set {
            items.push(MotionItem::LayerChange(LayerChange { layer }));
            layer_set = true;
        }
        items.push(MotionItem::Follow(Follow { enable: true }));
        items.push(MotionItem::Pierce(Pierce {
            point: s,
            layer,
            time_s: 0.0,
            stages: Vec::new(),
        }));
        items.push(MotionItem::LaserOn(LaserOn { layer }));
        let laser_on = data.power[i] > 0;
        items.push(MotionItem::CutMove(CutMove::new(
            s, e, feed, layer, laser_on,
        )));
        items.push(MotionItem::LaserOff);
        items.push(MotionItem::Follow(Follow { enable: false }));
        pos = Some(e);
    }

    items
}
