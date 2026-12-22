//! Rendering backend abstractions and shared CAD/CAM drawing helpers.

pub mod immediate;
pub mod tinyskia_cached;
pub mod wgpu_instanced;

use crate::camera::Camera2D;
use crate::colors::ResolvedTheme;
use crate::scene::{CanvasScene, ToolpathRole};
use serde::{Deserialize, Serialize};

/// Available 2D CAD canvas rendering backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum BackendKind {
    Immediate,
    WgpuInstanced,
    TinySkiaCached,
    #[default]
    Auto,
}

/// Telemetry counters returned/tracked by every rendering backend.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RenderStats {
    pub full_renders: u64,
    pub cached_composites: u64,
    pub static_rebuilds: u64,
    pub under_rebuilds: u64,
    pub last_frame_ms: f64,
    pub instances_uploaded: usize,
    pub segments_drawn: usize,
    pub dots_lod_degraded: usize,
    pub shapes_emitted: usize,
}

/// Raw RGBA8 pixel buffer (top-left origin, row-major, 4 bytes per pixel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderTargetRgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl RenderTargetRgba {
    pub fn diff_pixels(&self, other: &Self) -> usize {
        if self.width != other.width || self.height != other.height {
            return usize::MAX;
        }
        let mut diffs = 0_usize;
        for (a, b) in self
            .pixels
            .chunks_exact(4)
            .zip(other.pixels.chunks_exact(4))
        {
            if a != b {
                diffs += 1;
            }
        }
        diffs
    }

    pub fn max_channel_diff(&self, other: &Self) -> u8 {
        if self.width != other.width || self.height != other.height {
            return 255;
        }
        let mut m = 0_u8;
        for (&a, &b) in self.pixels.iter().zip(other.pixels.iter()) {
            m = m.max(a.abs_diff(b));
        }
        m
    }
}

/// Common interface implemented by offscreen/cached CAD rendering backends.
pub trait CanvasBackend {
    fn kind(&self) -> BackendKind;
    fn stats(&self) -> RenderStats;
    fn reset_stats(&mut self);
    fn invalidate_static(&mut self);
    fn render_frame(
        &mut self,
        cam: &Camera2D,
        scene: &CanvasScene,
        theme: &ResolvedTheme,
    ) -> Result<RenderTargetRgba, String>;
}

/// Check whether a contour's bounding box should degrade to a single 1px point.
#[inline]
pub fn is_tiny_contour(bbox: [f64; 4], scale: f64, lod_active: bool) -> bool {
    if !lod_active {
        return false;
    }
    let w = (bbox[2] - bbox[0]).abs();
    let h = (bbox[3] - bbox[1]).abs();
    w.max(h) * scale < crate::scene::LOD_TINY_PX
}

/// Chevron arrow line segments in logical screen pixels around `pos` along world unit `dir`.
pub fn arrow_chevron_segments(
    screen_start: [f64; 2],
    world_dir: [f64; 2],
    arm_len_px: f64,
    offset_px: f64,
    with_tail: bool,
) -> Vec<[[f64; 2]; 2]> {
    let n = world_dir[0].hypot(world_dir[1]);
    let (dx, dy) = if n > 1e-12 {
        (world_dir[0] / n, -world_dir[1] / n) // Y-down on screen
    } else {
        (1.0, 0.0)
    };
    let ang = dy.atan2(dx);
    let tip = [
        screen_start[0] + dx * offset_px,
        screen_start[1] + dy * offset_px,
    ];
    let spread = if with_tail { 0.45 } else { 0.4 };
    let a1 = ang + std::f64::consts::PI - spread;
    let a2 = ang + std::f64::consts::PI + spread;
    let w1 = [
        tip[0] + arm_len_px * a1.cos(),
        tip[1] + arm_len_px * a1.sin(),
    ];
    let w2 = [
        tip[0] + arm_len_px * a2.cos(),
        tip[1] + arm_len_px * a2.sin(),
    ];
    let mut out = vec![[tip, w1], [tip, w2]];
    if with_tail {
        let tail = [
            tip[0] - dx * 1.6 * arm_len_px,
            tip[1] - dy * 1.6 * arm_len_px,
        ];
        out.push([tip, tail]);
    }
    out
}

/// World-space kerf band width is `2 * kerf_mm` when `kerf_mm * scale >= KERF_BAND_MIN_PX`.
#[inline]
pub fn should_draw_kerf_band(kerf_mm: f64, scale: f64) -> bool {
    kerf_mm > 0.0 && kerf_mm * scale >= crate::scene::KERF_BAND_MIN_PX
}

/// Toolpath stacking order (rapid -> cut -> kerf -> gap -> lead_out -> lead_in -> bad).
#[inline]
pub fn role_draw_order() -> [ToolpathRole; 7] {
    ToolpathRole::ALL_ORDERED
}
