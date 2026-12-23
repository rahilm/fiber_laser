//! Serpentine raster G-code generator, `.NET F3` formatter, and `RasterEngravingData` builder.

use crate::engrave::image_ops::{self, GrayImage};
use rslaser_model::RasterEngravingData;
use serde::{Deserialize, Serialize};

pub const OVERSCAN_MM: f32 = 5.0;
pub const POWER_THRESHOLD: u8 = 125;
pub const HEADER: &str = "(BitmapRaster)\n(V1.06)\n(2025-11-26)\n\nG90\nM4\n";
pub const FOOTER: &str = "G0 X0 Y0 S0\nM5\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RasterMode {
    None = 0,
    Dither = 1,
    Halftone = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RasterParams {
    pub mode: RasterMode,
    pub width_mm: f64,
    pub height_mm: f64,
    pub rho: i32,
    pub power: i32,
}

impl Default for RasterParams {
    fn default() -> Self {
        Self {
            mode: RasterMode::None,
            width_mm: 10.0,
            height_mm: 10.0,
            rho: 2,
            power: 50,
        }
    }
}

/// Format an exact unsigned integer multiplied by `2^shift` as decimal digits (`shift >= 0`).
fn format_scaled_pow2_decimal(mut init: u128, shift: u32) -> String {
    let mut digits = Vec::<u8>::new();
    if init == 0 {
        return "0".to_string();
    }
    while init > 0 {
        digits.push((init % 10) as u8);
        init /= 10;
    }
    for _ in 0..shift {
        let mut carry = 0u16;
        for d in &mut digits {
            let v = (*d as u16) * 2 + carry;
            *d = (v % 10) as u8;
            carry = v / 10;
        }
        while carry > 0 {
            digits.push((carry % 10) as u8);
            carry /= 10;
        }
    }
    digits.iter().rev().map(|&d| (b'0' + d) as char).collect()
}

/// `.NET F3` fixed-point formatter (round-half-away-from-zero to 3 decimals on exact IEEE `f32`,
/// preserving `-0.000` rules).
pub fn format_f3(value: f64) -> String {
    let f = value as f32;
    let bits = f.to_bits();
    let neg = (bits >> 31) != 0;
    let exp_bits = (bits >> 23) & 0xFF;
    let frac = bits & 0x7F_FFFF;

    if exp_bits == 0xFF {
        return if frac != 0 {
            "NaN".to_string()
        } else if neg {
            "-Infinity".to_string()
        } else {
            "Infinity".to_string()
        };
    }

    let prefix = if neg { "-" } else { "" };
    if exp_bits == 0 && frac == 0 {
        return format!("{prefix}0.000");
    }

    let (sig, exp2): (u128, i32) = if exp_bits == 0 {
        (frac as u128, -149)
    } else {
        ((0x80_0000 | frac) as u128, (exp_bits as i32) - 150)
    };

    if exp2 >= 0 {
        let scaled = sig * 1000u128;
        let s = if exp2 <= 90 {
            (scaled << (exp2 as u32)).to_string()
        } else {
            format_scaled_pow2_decimal(scaled, exp2 as u32)
        };
        let split = s.len() - 3;
        return format!("{prefix}{}.{}", &s[..split], &s[split..]);
    }

    let shift = (-exp2) as u32;
    // sig * 1000 < 2^24 * 1000 < 2^34, so for shift >= 35 the quotient is strictly < 0.5.
    let rounded = if shift >= 35 {
        0u128
    } else {
        let num = sig * 1000u128;
        let den = 1u128 << shift;
        let q = num / den;
        let rem = num % den;
        if rem * 2 >= den { q + 1 } else { q }
    };
    format!("{prefix}{}.{:03}", rounded / 1000, rounded % 1000)
}

fn format_r(v: f32) -> String {
    let f = v as f64;
    if f.is_finite() && f == f.trunc() && f.abs() < 1e7 {
        let neg_zero = f == 0.0 && v.to_bits() >> 31 != 0;
        let i = f as i64;
        if neg_zero {
            "-0".to_string()
        } else {
            i.to_string()
        }
    } else {
        format!("{v}")
    }
}

/// Map grayscale pixel value `[0..=255]` and max `power` to burn power.
pub fn pixel_power(pixel: u8, power: i32) -> i32 {
    if pixel > POWER_THRESHOLD { 0 } else { power }
}

fn process_bitmap(img: &GrayImage, params: &RasterParams) -> GrayImage {
    let rho = params.rho.max(1) as f64;
    let cols = (params.width_mm * rho).round_ties_even().max(1.0) as usize;
    let rows = (params.height_mm * rho).round_ties_even().max(1.0) as usize;
    let resized = image_ops::resize_nearest(img, cols, rows);
    match params.mode {
        RasterMode::None => resized,
        RasterMode::Dither => image_ops::floyd_steinberg(&resized, image_ops::DITHER_THRESHOLD),
        RasterMode::Halftone => image_ops::halftone(&resized),
    }
}

fn row_runs(row: &[u8], power: i32) -> Vec<(usize, i32)> {
    let mut segs = Vec::new();
    let Some(&first) = row.first() else {
        return segs;
    };
    let mut cur_pwr = pixel_power(first, power);
    let mut run_len = 1usize;
    for &px in &row[1..] {
        let p = pixel_power(px, power);
        if p == cur_pwr {
            run_len += 1;
        } else {
            segs.push((run_len, cur_pwr));
            cur_pwr = p;
            run_len = 1;
        }
    }
    segs.push((run_len, cur_pwr));
    segs
}

/// Generate serpentine raster engraving G-code matching `rslaser.engrave.raster.generate_gcode`.
pub fn generate_gcode(img: &GrayImage, params: &RasterParams) -> String {
    let bmp = process_bitmap(img, params);
    let rho = params.rho.max(1);
    let rho_f64 = rho as f64;
    let dy = 1.0_f64 / rho_f64;
    let over = OVERSCAN_MM;

    let mut out = String::from(HEADER);
    let mut pos_x: f32 = 0.0_f32 - over;
    let mut pos_y: f32 = 0.0_f32;
    out.push_str(&format!("G0 X{} Y{}\n", format_r(pos_x), format_r(pos_y)));

    let mut reverse = false;
    for r in (0..bmp.height).rev() {
        let row = &bmp.data[r * bmp.width..(r + 1) * bmp.width];
        let segs = row_runs(row, params.power);
        if !reverse {
            pos_x = pos_x + over;
            out.push_str(&format!(
                "G0 X{} Y{} S0\n",
                format_f3(pos_x as f64),
                format_f3(pos_y as f64)
            ));
            for (pixels, pwr) in segs {
                let step: f32 = ((pixels as f64) / rho_f64) as f32;
                pos_x = pos_x + step;
                if pwr > 0 {
                    out.push_str(&format!(
                        "G1 X{} Y{} S{pwr}\n",
                        format_f3(pos_x as f64),
                        format_f3(pos_y as f64)
                    ));
                } else {
                    out.push_str(&format!(
                        "G0 X{} Y{} S0\n",
                        format_f3(pos_x as f64),
                        format_f3(pos_y as f64)
                    ));
                }
            }
            pos_x = pos_x + over;
        } else {
            pos_x = pos_x - over;
            out.push_str(&format!(
                "G0 X{} Y{} S0\n",
                format_f3(pos_x as f64),
                format_f3(pos_y as f64)
            ));
            for (pixels, pwr) in segs.into_iter().rev() {
                let step: f32 = ((pixels as f64) / rho_f64) as f32;
                pos_x = pos_x - step;
                if pwr > 0 {
                    out.push_str(&format!(
                        "G1 X{} Y{} S{pwr}\n",
                        format_f3(pos_x as f64),
                        format_f3(pos_y as f64)
                    ));
                } else {
                    out.push_str(&format!(
                        "G0 X{} Y{} S0\n",
                        format_f3(pos_x as f64),
                        format_f3(pos_y as f64)
                    ));
                }
            }
            pos_x = pos_x - over;
        }
        pos_y = ((pos_y as f64) + dy) as f32;
        out.push_str(&format!(
            "G0 X{} Y{} S0\n",
            format_f3(pos_x as f64),
            format_f3(pos_y as f64)
        ));
        reverse = !reverse;
    }
    out.push_str(FOOTER);
    out
}

fn f3_val(v: f32) -> f64 {
    format_f3(v as f64).parse::<f64>().unwrap_or(v as f64)
}

/// Convert a grayscale image into compact immutable [`RasterEngravingData`].
pub fn to_raster_engraving_data(img: &GrayImage, params: &RasterParams) -> RasterEngravingData {
    let bmp = process_bitmap(img, params);
    let rho = params.rho.max(1);
    let rho_f64 = rho as f64;
    let pw = params.power;
    let dy = 1.0_f64 / rho_f64;
    let over = OVERSCAN_MM;

    let mut x: f32 = 0.0_f32 - over;
    let mut y: f32 = 0.0_f32;
    let mut x0 = Vec::new();
    let mut x1 = Vec::new();
    let mut row_idx = Vec::new();
    let mut row_y = Vec::new();
    let mut power_out = Vec::new();

    let mut reverse = false;
    let mut nrow = 0i32;

    for r in (0..bmp.height).rev() {
        let row = &bmp.data[r * bmp.width..(r + 1) * bmp.width];
        let segs = row_runs(row, if pw > 0 { pw } else { 0 });
        let mut any_burn = false;

        if !reverse {
            x = x + over;
            for (pixels, pwr) in segs {
                let start = x;
                let step: f32 = ((pixels as f64) / rho_f64) as f32;
                x = x + step;
                if pwr > 0 {
                    let b0 = f3_val(start);
                    let b1 = f3_val(x);
                    if b0 != b1 {
                        x0.push(b0);
                        x1.push(b1);
                        row_idx.push(nrow);
                        power_out.push(pw);
                        any_burn = true;
                    }
                }
            }
            x = x + over;
        } else {
            x = x - over;
            for (pixels, pwr) in segs.into_iter().rev() {
                let start = x;
                let step: f32 = ((pixels as f64) / rho_f64) as f32;
                x = x - step;
                if pwr > 0 {
                    let b0 = f3_val(start);
                    let b1 = f3_val(x);
                    if b0 != b1 {
                        x0.push(b0);
                        x1.push(b1);
                        row_idx.push(nrow);
                        power_out.push(pw);
                        any_burn = true;
                    }
                }
            }
            x = x - over;
        }
        if any_burn {
            row_y.push(f3_val(y));
            nrow += 1;
        }
        y = ((y as f64) + dy) as f32;
        reverse = !reverse;
    }

    let mut data = RasterEngravingData::new(x0, x1, row_idx, row_y, power_out)
        .expect("constructed matching raster arrays");
    data.rho = Some(rho);
    data.overscan = over as f64;
    data
}
