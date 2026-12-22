//! Bit-exact raster image ops (15-bit `BGR2GRAY`, 7×7 fixed-point Gaussian, strict `f32`
//! Floyd-Steinberg dithering & halftone).

use std::path::Path;

pub const BINARIZE_THRESHOLD: u8 = 170;
pub const BLUR_KERNEL: [i64; 7] = [8, 28, 56, 72, 56, 28, 8];
pub const DITHER_THRESHOLD: f32 = 128.0;
pub const HALFTONE_CELL: f64 = 6.0;
pub const HALFTONE_MIN_DOT: f64 = 0.23;
pub const HALFTONE_GAMMA: f64 = 0.7;
pub const HALFTONE_ANGLE: f64 = 0.523_598_775_598_298_8;
const CROP_MIN_SIZE: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrayImage {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

impl GrayImage {
    pub fn from_rows(rows: Vec<Vec<u8>>) -> Self {
        let height = rows.len();
        let width = rows.first().map_or(0, Vec::len);
        let mut data = Vec::with_capacity(width * height);
        for r in rows {
            data.extend(r);
        }
        Self {
            width,
            height,
            data,
        }
    }

    pub fn to_rows(&self) -> Vec<Vec<u8>> {
        if self.height == 0 || self.width == 0 {
            return Vec::new();
        }
        self.data.chunks(self.width).map(|c| c.to_vec()).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbImage {
    pub width: usize,
    pub height: usize,
    /// Interleaved RGB bytes (`len == width * height * 3`).
    pub data: Vec<u8>,
}

pub fn load_image(path: &Path) -> Result<RgbImage, String> {
    let dyn_img = image::ImageReader::open(path)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .decode()
        .map_err(|e| e.to_string())?;
    let width = dyn_img.width() as usize;
    let height = dyn_img.height() as usize;
    let data = match dyn_img {
        image::DynamicImage::ImageLuma8(l) => {
            let mut out = Vec::with_capacity(width * height * 3);
            for p in l.pixels() {
                let v = p[0];
                out.extend_from_slice(&[v, v, v]);
            }
            out
        }
        image::DynamicImage::ImageLumaA8(la) => {
            let mut out = Vec::with_capacity(width * height * 3);
            for p in la.pixels() {
                if p[1] == 0 {
                    out.extend_from_slice(&[255, 255, 255]);
                } else {
                    let v = p[0];
                    out.extend_from_slice(&[v, v, v]);
                }
            }
            out
        }
        image::DynamicImage::ImageRgba8(rgba) => {
            let mut out = Vec::with_capacity(width * height * 3);
            for p in rgba.pixels() {
                if p[3] == 0 {
                    out.extend_from_slice(&[255, 255, 255]);
                } else {
                    out.extend_from_slice(&[p[0], p[1], p[2]]);
                }
            }
            out
        }
        image::DynamicImage::ImageLuma16(l16) => {
            let mut out = Vec::with_capacity(width * height * 3);
            for p in l16.pixels() {
                let v = (p[0] >> 8) as u8;
                out.extend_from_slice(&[v, v, v]);
            }
            out
        }
        image::DynamicImage::ImageLumaA16(la16) => {
            let mut out = Vec::with_capacity(width * height * 3);
            for p in la16.pixels() {
                if p[1] == 0 {
                    out.extend_from_slice(&[255, 255, 255]);
                } else {
                    let v = (p[0] >> 8) as u8;
                    out.extend_from_slice(&[v, v, v]);
                }
            }
            out
        }
        image::DynamicImage::ImageRgb16(rgb16) => {
            let mut out = Vec::with_capacity(width * height * 3);
            for p in rgb16.pixels() {
                out.extend_from_slice(&[(p[0] >> 8) as u8, (p[1] >> 8) as u8, (p[2] >> 8) as u8]);
            }
            out
        }
        image::DynamicImage::ImageRgba16(rgba16) => {
            let mut out = Vec::with_capacity(width * height * 3);
            for p in rgba16.pixels() {
                if p[3] == 0 {
                    out.extend_from_slice(&[255, 255, 255]);
                } else {
                    out.extend_from_slice(&[
                        (p[0] >> 8) as u8,
                        (p[1] >> 8) as u8,
                        (p[2] >> 8) as u8,
                    ]);
                }
            }
            out
        }
        other => other.to_rgb8().into_raw(),
    };
    Ok(RgbImage {
        width,
        height,
        data,
    })
}

/// Bit-exact OpenCV 15-bit fixed-point `BGR2GRAY` conversion on `img`.
pub fn to_gray_15bit(img: &RgbImage) -> GrayImage {
    let n = img.width * img.height;
    let mut data = Vec::with_capacity(n);
    for px in img.data.chunks_exact(3) {
        let r = px[0] as u32;
        let g = px[1] as u32;
        let b = px[2] as u32;
        let y = (b * 3735 + g * 19235 + r * 9798 + (1u32 << 14)) >> 15;
        data.push(y.min(255) as u8);
    }
    GrayImage {
        width: img.width,
        height: img.height,
        data,
    }
}

pub fn brightness_contrast(img: &GrayImage, brightness: i32, contrast: i32) -> GrayImage {
    let c: f32 = (contrast as f32) / 100.0_f32;
    let b: f32 = (brightness as f32) / 100.0_f32;
    let b_off: f32 = (b - 1.0_f32) * 255.0_f32;
    let data = img
        .data
        .iter()
        .map(|&p| {
            let v1: f32 = ((p as f32) - 128.0_f32) * c + 128.0_f32;
            let v2: f32 = v1 + b_off;
            let clamped = v2.max(0.0_f32).min(255.0_f32);
            clamped as u8
        })
        .collect();
    GrayImage {
        width: img.width,
        height: img.height,
        data,
    }
}

pub fn binarize(img: &GrayImage, threshold: u8) -> GrayImage {
    let data = img
        .data
        .iter()
        .map(|&p| if p > threshold { 255 } else { 0 })
        .collect();
    GrayImage {
        width: img.width,
        height: img.height,
        data,
    }
}

pub fn invert(img: &GrayImage) -> GrayImage {
    let data = img.data.iter().map(|&p| 255 - p).collect();
    GrayImage {
        width: img.width,
        height: img.height,
        data,
    }
}

fn reflect101_indices(n: usize, pad: usize) -> Vec<usize> {
    let len = n + 2 * pad;
    let mut out = Vec::with_capacity(len);
    if n == 0 {
        return out;
    }
    if n == 1 {
        out.resize(len, 0);
        return out;
    }
    let period = (2 * (n - 1)) as isize;
    let ni = n as isize;
    for i in -(pad as isize)..(ni + pad as isize) {
        let mut idx = i.abs() % period;
        if idx >= ni {
            idx = period - idx;
        }
        out.push(idx as usize);
    }
    out
}

/// 7×7 fixed-point Gaussian blur matching `image_ops.gaussian_blur`.
pub fn gaussian_blur_7x7(img: &GrayImage) -> GrayImage {
    let rows = img.height;
    let cols = img.width;
    if rows == 0 || cols == 0 {
        return img.clone();
    }
    let pad = 3usize;
    let xi = reflect101_indices(cols, pad);
    let yi = reflect101_indices(rows, pad);

    let mut horiz = vec![0i64; rows * cols];
    for y in 0..rows {
        let src_row = &img.data[y * cols..(y + 1) * cols];
        let dst_row = &mut horiz[y * cols..(y + 1) * cols];
        for x in 0..cols {
            let mut acc = 0i64;
            for t in 0..7 {
                acc += BLUR_KERNEL[t] * (src_row[xi[x + t]] as i64);
            }
            dst_row[x] = acc;
        }
    }

    let mut data = vec![0u8; rows * cols];
    for y in 0..rows {
        let dst_row = &mut data[y * cols..(y + 1) * cols];
        for x in 0..cols {
            let mut acc = 0i64;
            for t in 0..7 {
                acc += BLUR_KERNEL[t] * horiz[yi[y + t] * cols + x];
            }
            let val = (acc + (1i64 << 15)) >> 16;
            dst_row[x] = val.min(255) as u8;
        }
    }
    GrayImage {
        width: cols,
        height: rows,
        data,
    }
}

pub fn flip_h(img: &GrayImage) -> GrayImage {
    let mut data = Vec::with_capacity(img.data.len());
    for y in 0..img.height {
        let row = &img.data[y * img.width..(y + 1) * img.width];
        data.extend(row.iter().rev().copied());
    }
    GrayImage {
        width: img.width,
        height: img.height,
        data,
    }
}

pub fn flip_v(img: &GrayImage) -> GrayImage {
    let mut data = Vec::with_capacity(img.data.len());
    for y in (0..img.height).rev() {
        let row = &img.data[y * img.width..(y + 1) * img.width];
        data.extend_from_slice(row);
    }
    GrayImage {
        width: img.width,
        height: img.height,
        data,
    }
}

pub fn crop(img: &GrayImage, x: usize, y: usize, w: usize, h: usize) -> GrayImage {
    if w < CROP_MIN_SIZE || h < CROP_MIN_SIZE {
        return img.clone();
    }
    let mut data = vec![0u8; w * h];
    let sx0 = x.min(img.width);
    let sy0 = y.min(img.height);
    let sx1 = x.saturating_add(w).min(img.width);
    let sy1 = y.saturating_add(h).min(img.height);
    for sy in sy0..sy1 {
        let dy = sy - y;
        let len = sx1 - sx0;
        let src_start = sy * img.width + sx0;
        let dst_start = dy * w + (sx0 - x);
        data[dst_start..dst_start + len].copy_from_slice(&img.data[src_start..src_start + len]);
    }
    GrayImage {
        width: w,
        height: h,
        data,
    }
}

pub fn resize_nearest(img: &GrayImage, w: usize, h: usize) -> GrayImage {
    if w == 0 || h == 0 || img.width == 0 || img.height == 0 {
        return GrayImage {
            width: w,
            height: h,
            data: vec![0u8; w * h],
        };
    }
    let sw = img.width;
    let sh = img.height;
    let ifx = 1.0_f64 / ((w as f64) / (sw as f64));
    let ify = 1.0_f64 / ((h as f64) / (sh as f64));
    let sx: Vec<usize> = (0..w)
        .map(|x| ((x as f64) * ifx).floor().max(0.0) as usize)
        .map(|v| v.min(sw - 1))
        .collect();
    let sy: Vec<usize> = (0..h)
        .map(|y| ((y as f64) * ify).floor().max(0.0) as usize)
        .map(|v| v.min(sh - 1))
        .collect();
    let mut data = Vec::with_capacity(w * h);
    for &src_y in &sy {
        let row = &img.data[src_y * sw..(src_y + 1) * sw];
        for &src_x in &sx {
            data.push(row[src_x]);
        }
    }
    GrayImage {
        width: w,
        height: h,
        data,
    }
}

/// Strict `f32` Floyd-Steinberg error-diffusion dithering (left-to-right, non-serpentine).
pub fn floyd_steinberg(img: &GrayImage, threshold: f32) -> GrayImage {
    let rows = img.height;
    let cols = img.width;
    let mut f: Vec<f32> = img.data.iter().map(|&p| p as f32).collect();
    let mut out = vec![0u8; rows * cols];
    let k7: f32 = 0.4375;
    let k3: f32 = 0.1875;
    let k5: f32 = 0.3125;
    let k1: f32 = 0.0625;
    let zero: f32 = 0.0;
    let full: f32 = 255.0;

    let mut err = vec![0.0_f32; cols];
    for y in 0..rows {
        let row_off = y * cols;
        let mut carry: Option<f32> = None;
        for x in 0..cols {
            let v = f[row_off + x];
            let old = match carry {
                None => v,
                Some(c) => v + c,
            };
            let new = if old < threshold { zero } else { full };
            let e = old - new;
            err[x] = e;
            if new != 0.0 {
                out[row_off + x] = 255;
            }
            carry = Some(e * k7);
        }
        if y + 1 < rows && cols > 0 {
            let nxt_off = (y + 1) * cols;
            // Exact order: x-1 (1/16), x (5/16), x+1 (3/16).
            for x in 1..cols {
                f[nxt_off + x] = f[nxt_off + x] + err[x - 1] * k1;
            }
            for x in 0..cols {
                f[nxt_off + x] = f[nxt_off + x] + err[x] * k5;
            }
            for x in 0..(cols - 1) {
                f[nxt_off + x] = f[nxt_off + x] + err[x + 1] * k3;
            }
        }
    }
    GrayImage {
        width: cols,
        height: rows,
        data: out,
    }
}

/// Strict `f32` halftone screening (30°-rotated 6 px grid, min dot 0.23, gamma 0.7).
pub fn halftone(img: &GrayImage) -> GrayImage {
    let rows = img.height;
    let cols = img.width;
    if rows == 0 || cols == 0 {
        return img.clone();
    }
    let cell = HALFTONE_CELL;
    let half = cell / 2.0;
    let cs = HALFTONE_ANGLE.cos();
    let sn = HALFTONE_ANGLE.sin();
    let cx = (cols as f64) / 2.0;
    let cy = (rows as f64) / 2.0;

    let mut min_u = f64::INFINITY;
    let mut max_u = f64::NEG_INFINITY;
    let mut min_v = f64::INFINITY;
    let mut max_v = f64::NEG_INFINITY;
    for (px, py) in [
        (0.0, 0.0),
        (cols as f64, 0.0),
        (0.0, rows as f64),
        (cols as f64, rows as f64),
    ] {
        let dx = px - cx;
        let dy = py - cy;
        let u = dx * cs - dy * sn;
        let v = dx * sn + dy * cs;
        min_u = min_u.min(u);
        max_u = max_u.max(u);
        min_v = min_v.min(v);
        max_v = max_v.max(v);
    }
    let off_u = -min_u;
    let off_v = -min_v;
    let grid_cols = ((max_u - min_u) / cell).ceil().max(1.0) as usize;
    let grid_rows = ((max_v - min_v) / cell).ceil().max(1.0) as usize;
    let n = grid_cols * grid_rows;

    let mut cell_idx = vec![0usize; rows * cols];
    let mut uu_arr = vec![0.0_f64; rows * cols];
    let mut vv_arr = vec![0.0_f64; rows * cols];
    let mut sums = vec![0.0_f32; n];
    let mut counts = vec![0usize; n];

    for y in 0..rows {
        let dy = (y as f64) - cy;
        for x in 0..cols {
            let dx = (x as f64) - cx;
            let u = dx * cs - dy * sn;
            let v = dx * sn + dy * cs;
            let uu = u + off_u;
            let vv = v + off_v;
            let gi = ((uu / cell).floor() as isize).clamp(0, (grid_cols - 1) as isize) as usize;
            let gj = ((vv / cell).floor() as isize).clamp(0, (grid_rows - 1) as isize) as usize;
            let idx = gj * grid_cols + gi;
            let p = y * cols + x;
            cell_idx[p] = idx;
            uu_arr[p] = uu;
            vv_arr[p] = vv;
            sums[idx] = sums[idx] + (img.data[p] as f32);
            counts[idx] += 1;
        }
    }

    let min_r = half * HALFTONE_MIN_DOT.clamp(0.0, 1.0);
    let mut radius = vec![0.0_f32; n];
    let gamma_on = (HALFTONE_GAMMA - 1.0).abs() > 1e-9;
    for i in 0..n {
        let c = counts[i];
        if c == 0 {
            radius[i] = 0.0;
            continue;
        }
        let mean: f32 = sums[i] / (c as f32);
        if !(mean > 0.0) {
            radius[i] = half as f32;
        } else if !(mean < 255.0) {
            radius[i] = (min_r * 0.5) as f32;
        } else {
            let mut t = 1.0 - (mean as f64) / 255.0;
            if gamma_on {
                t = t.powf(HALFTONE_GAMMA);
            }
            radius[i] = (half * t).max(min_r) as f32;
        }
    }

    let mut out = vec![255u8; rows * cols];
    for p in 0..(rows * cols) {
        let idx = cell_idx[p];
        let gj = idx / grid_cols;
        let gi = idx % grid_cols;
        let cu = (gi as f64) * cell + half;
        let cv = (gj as f64) * cell + half;
        let du = uu_arr[p] - cu;
        let dv = vv_arr[p] - cv;
        let d2 = du * du + dv * dv;
        let r = radius[idx] as f64;
        if d2 <= r * r {
            out[p] = 0;
        }
    }
    GrayImage {
        width: cols,
        height: rows,
        data: out,
    }
}
