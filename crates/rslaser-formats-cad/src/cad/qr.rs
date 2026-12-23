//! QR matrix and vector contour generation backed by pure-Rust `qrcode` (with `segno`-compatible
//! ECC boosting and ISO/IEC 18004 mask scoring).

use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::single::SingleFloatOverlay;
use qrcode::canvas::{Canvas, MaskPattern};
use qrcode::{Color, EcLevel, Version, bits, ec};
use rslaser_model::{Contour, Line, Point, Segment};
use serde_json::Value;

const ALL_MASKS: [MaskPattern; 8] = [
    MaskPattern::Checkerboard,
    MaskPattern::HorizontalLines,
    MaskPattern::VerticalLines,
    MaskPattern::DiagonalLines,
    MaskPattern::LargeCheckerboard,
    MaskPattern::Fields,
    MaskPattern::Diamonds,
    MaskPattern::Meadow,
];

fn n3_pattern_score(seq: &[u8]) -> i32 {
    const PAT: [u8; 7] = [1, 0, 1, 1, 1, 0, 1];
    let n = seq.len();
    if n < 7 {
        return 0;
    }
    let mut score = 0;
    let mut search_from = 0usize;
    while search_from + 7 <= n {
        let Some(rel) = seq[search_from..].windows(7).position(|w| w == PAT) else {
            break;
        };
        let idx = search_from + rel;
        let end = idx + 7;
        let left_clear = idx == 0 || seq[idx.saturating_sub(4)..idx].iter().all(|&b| b == 0);
        let right_clear = idx == n - 7 || seq[end..(end + 4).min(n)].iter().all(|&b| b == 0);
        if left_clear || right_clear {
            score += 40;
            search_from = end;
        } else {
            search_from = idx + 4;
        }
    }
    score
}

/// Exact `segno.encoder.mask_scores` ISO/IEC 18004 penalty evaluator.
fn segno_mask_penalty(matrix: &[u8], size: usize) -> i32 {
    let mut score_n1 = 0i32;
    let mut score_n2 = 0i32;
    let mut score_n3 = 0i32;
    let mut dark_count = 0usize;
    let mut col_buf = vec![0u8; size];

    for i in 0..size {
        let row = &matrix[i * size..(i + 1) * size];
        let mut row_prev = 2u8;
        let mut col_prev = 2u8;
        let mut n1_row = 0i32;
        let mut n1_col = 0i32;

        for j in 0..size {
            let rb = row[j];
            let cb = matrix[j * size + i];
            col_buf[j] = cb;
            dark_count += rb as usize;

            if rb == row_prev {
                n1_row += 1;
            } else {
                if n1_row >= 5 {
                    score_n1 += n1_row - 2;
                }
                n1_row = 1;
            }
            if cb == col_prev {
                n1_col += 1;
            } else {
                if n1_col >= 5 {
                    score_n1 += n1_col - 2;
                }
                n1_col = 1;
            }
            if i > 0 && j > 0 {
                let prev_row = &matrix[(i - 1) * size..i * size];
                if rb == row_prev && rb == prev_row[j] && rb == prev_row[j - 1] {
                    score_n2 += 3;
                }
            }
            row_prev = rb;
            col_prev = cb;
        }

        score_n3 += n3_pattern_score(row);
        score_n3 += n3_pattern_score(&col_buf);
        if n1_row >= 5 {
            score_n1 += n1_row - 2;
        }
        if n1_col >= 5 {
            score_n1 += n1_col - 2;
        }
    }

    let pct = (dark_count as f64) / ((size * size) as f64);
    let score_n4 = 10 * (((pct * 100.0 - 50.0).abs() / 5.0) as i32);
    score_n1 + score_n2 + score_n3 + score_n4
}

fn is_qr_alphanumeric(b: u8) -> bool {
    matches!(
        b,
        b'0'..=b'9' | b'A'..=b'Z' | b' ' | b'$' | b'%' | b'*' | b'+' | b'-' | b'.' | b'/' | b':'
    )
}

/// Single-mode encoding matching `segno`'s default mode selection (numeric / alphanumeric / byte)
/// and `segno.encoder.write_padding_bits` (`8 - (length % 8)` zero bits).
fn encode_segno_single_mode(data: &[u8], ec_level: EcLevel) -> Result<(Version, Vec<u8>), String> {
    let all_num = !data.is_empty() && data.iter().all(|b| b.is_ascii_digit());
    let all_alpha = !data.is_empty() && data.iter().all(|&b| is_qr_alphanumeric(b));
    for v in 1..=40 {
        let ver = Version::Normal(v);
        let mut b = bits::Bits::new(ver);
        let res = if all_num {
            b.push_numeric_data(data)
        } else if all_alpha {
            b.push_alphanumeric_data(data)
        } else {
            b.push_byte_data(data)
        };
        if res.is_err() {
            continue;
        }
        let bit_len = b.len();
        if b.push_terminator(ec_level).is_err() {
            continue;
        }
        let mut raw = b.into_bytes();
        let cap_bytes = raw.len();
        let cap_bits = cap_bytes * 8;
        let term = cap_bits.saturating_sub(bit_len).min(4);
        let after_term = bit_len + term;
        // `segno.encoder.write_padding_bits` unconditionally appends `8 - (length % 8)` zeros,
        // so when `after_term % 8 == 0` and room remains it writes an extra `0x00` pad byte.
        if after_term % 8 == 0 && after_term + 8 <= cap_bits {
            let pad_idx = after_term / 8;
            raw[pad_idx] = 0x00;
            for (k, slot) in raw[pad_idx + 1..].iter_mut().enumerate() {
                *slot = if k % 2 == 0 { 0xEC } else { 0x11 };
            }
        }
        return Ok((ver, raw));
    }
    Err("data too large for QR code".to_string())
}

fn build_segno_matrix(payload: &str, base_ec: EcLevel) -> Result<Vec<Vec<bool>>, String> {
    let data = payload.as_bytes();
    let (base_ver, mut raw) = encode_segno_single_mode(data, base_ec)?;
    let mut chosen_ec = base_ec;

    // `segno` defaults to `boost_error=True`: upgrade ECC if it fits in the same QR version.
    let candidates: &[EcLevel] = match base_ec {
        EcLevel::L => &[EcLevel::H, EcLevel::Q, EcLevel::M],
        EcLevel::M => &[EcLevel::H, EcLevel::Q],
        EcLevel::Q => &[EcLevel::H],
        EcLevel::H => &[],
    };
    for &ec_cand in candidates {
        if let Ok((v, r)) = encode_segno_single_mode(data, ec_cand)
            && v == base_ver
        {
            raw = r;
            chosen_ec = ec_cand;
            break;
        }
    }

    let ver = base_ver;
    let width = match ver {
        Version::Normal(v) => (v as usize) * 4 + 17,
        Version::Micro(v) => (v as usize) * 2 + 9,
    };
    let (encoded, ecc) =
        ec::construct_codewords(&raw, ver, chosen_ec).map_err(|e| e.to_string())?;

    let mut base_canvas = Canvas::new(ver, chosen_ec);
    base_canvas.draw_all_functional_patterns();
    base_canvas.draw_data(&encoded, &ecc);

    let mut best_score = i32::MAX;
    let mut best_flat = Vec::new();
    let v_num = match ver {
        Version::Normal(v) => v,
        Version::Micro(_) => 0,
    };
    for mask in ALL_MASKS {
        let mut c = base_canvas.clone();
        c.apply_mask(mask);
        let colors = c.into_colors();
        let flat: Vec<u8> = colors
            .into_iter()
            .map(|col| if matches!(col, Color::Dark) { 1 } else { 0 })
            .collect();
        // `segno` evaluates mask penalty BEFORE writing format/version info modules
        // (leaving those cells light, keeping only the fixed dark module at (size - 8, 8)).
        let mut eval_flat = flat.clone();
        for k in 0..9 {
            if k != 6 {
                eval_flat[8 * width + k] = 0;
                eval_flat[k * width + 8] = 0;
            }
        }
        for k in 0..8 {
            eval_flat[8 * width + (width - 8 + k)] = 0;
        }
        for k in 0..7 {
            eval_flat[(width - 7 + k) * width + 8] = 0;
        }
        if v_num >= 7 {
            for i in 0..6 {
                for j in 0..3 {
                    eval_flat[(width - 11 + j) * width + i] = 0;
                    eval_flat[i * width + (width - 11 + j)] = 0;
                }
            }
        }
        eval_flat[(width - 8) * width + 8] = 1;
        let score = segno_mask_penalty(&eval_flat, width);
        if score < best_score {
            best_score = score;
            best_flat = flat;
        }
    }

    let mut rows = Vec::with_capacity(width);
    for r in 0..width {
        rows.push(
            best_flat[r * width..(r + 1) * width]
                .iter()
                .map(|&b| b != 0)
                .collect(),
        );
    }
    Ok(rows)
}

pub fn qr_matrix(payload: &str) -> Result<Vec<Vec<bool>>, String> {
    build_segno_matrix(payload, EcLevel::M)
}

pub fn qr_to_contours(payload: &str, module_size_mm: f64) -> Result<Vec<Contour>, String> {
    if payload.is_empty() {
        return Ok(Vec::new());
    }
    let matrix = qr_matrix(payload)?;
    let n = matrix.len();
    if n == 0 {
        return Ok(Vec::new());
    }
    let cell = module_size_mm.max(1e-6);
    let mut boxes: Vec<Vec<[f64; 2]>> = Vec::new();
    for (r, row) in matrix.iter().enumerate() {
        for (c, &dark) in row.iter().enumerate() {
            if dark {
                let x0 = (c as f64) * cell;
                let x1 = ((c + 1) as f64) * cell;
                let y0 = ((n - 1 - r) as f64) * cell;
                let y1 = ((n - r) as f64) * cell;
                boxes.push(vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]);
            }
        }
    }
    if boxes.is_empty() {
        return Ok(Vec::new());
    }

    let empty: Vec<Vec<[f64; 2]>> = Vec::new();
    let shapes = boxes.overlay(&empty, OverlayRule::Union, FillRule::NonZero);
    let mut out = Vec::new();
    for shape in shapes {
        for ring in shape {
            if ring.len() < 3 {
                continue;
            }
            let k = ring.len();
            let segs = (0..k)
                .map(|i| {
                    Segment::Line(Line::new(
                        Point::new(ring[i][0], ring[i][1]),
                        Point::new(ring[(i + 1) % k][0], ring[(i + 1) % k][1]),
                    ))
                })
                .collect();
            let mut c = Contour::new(segs, true);
            c.extra.insert("qr".to_string(), Value::Bool(true));
            out.push(c);
        }
    }
    Ok(out)
}
