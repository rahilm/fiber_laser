//! Musl/fdlibm-compatible double-evaluation math matching MSVCR100 (`rslaser.parity_ports.crtmath`).
//!
//! Ported operation-for-operation from `rebuild/rslaser/_native/_geom.c` and
//! `rebuild/rslaser/parity_ports/crtmath.py`. No `f64::mul_add` / FMA contraction is permitted.

#[inline]
fn hi_word(x: f64) -> u32 {
    (x.to_bits() >> 32) as u32
}

#[inline]
fn lo_word(x: f64) -> u32 {
    (x.to_bits() & 0xFFFF_FFFF) as u32
}

#[inline]
fn clear_low_word(x: f64) -> f64 {
    f64::from_bits(x.to_bits() & 0xFFFF_FFFF_0000_0000)
}

const PIO2_HI: f64 = 1.57079632679489655800e+00;
const PIO2_LO: f64 = 6.12323399573676603587e-17;
const PS: [f64; 6] = [
    1.66666666666666657415e-01,
    -3.25565818622400915405e-01,
    2.01212532134862925881e-01,
    -4.00555345006794114027e-02,
    7.91534994289814532176e-04,
    3.47933107596021167570e-05,
];
const QS: [f64; 4] = [
    -2.40339491173441421878e+00,
    2.02094576023350569471e+00,
    -6.88283971605453293030e-01,
    7.70381505559019352791e-02,
];

#[inline]
fn crt_r(z: f64) -> f64 {
    let p = z * (PS[0] + z * (PS[1] + z * (PS[2] + z * (PS[3] + z * (PS[4] + z * PS[5])))));
    let q = 1.0 + z * (QS[0] + z * (QS[1] + z * (QS[2] + z * QS[3])));
    p / q
}

/// Arc cosine matching `crtmath.acos` bit-for-bit (musl `src/math/acos.c`).
pub fn acos(x: f64) -> f64 {
    let hx = hi_word(x);
    let lx = lo_word(x);
    let ix = hx & 0x7FFF_FFFF;
    if ix >= 0x3FF0_0000 {
        if ((ix - 0x3FF0_0000) | lx) == 0 {
            return if (hx >> 31) != 0 { 2.0 * PIO2_HI } else { 0.0 };
        }
        return f64::NAN;
    }
    if ix < 0x3FE0_0000 {
        if ix <= 0x3C60_0000 {
            return PIO2_HI;
        }
        return PIO2_HI - (x - (PIO2_LO - x * crt_r(x * x)));
    }
    if (hx >> 31) != 0 {
        let z = (1.0 + x) * 0.5;
        let s = z.sqrt();
        let w = crt_r(z) * s - PIO2_LO;
        return 2.0 * (PIO2_HI - (s + w));
    }
    let z = (1.0 - x) * 0.5;
    let s = z.sqrt();
    let df = clear_low_word(s);
    let c = (z - df * df) / (s + df);
    let w = crt_r(z) * s + c;
    2.0 * (df + w)
}

const ATANHI: [f64; 4] = [
    4.63647609000806093515e-01,
    7.85398163397448278999e-01,
    9.82793723247329054082e-01,
    1.57079632679489655800e+00,
];
const ATANLO: [f64; 4] = [
    2.26987774529616870924e-17,
    3.06161699786838301793e-17,
    1.39033110312309984516e-17,
    6.12323399573676603587e-17,
];
const AT: [f64; 11] = [
    3.33333333333329318027e-01,
    -1.99999999998764832476e-01,
    1.42857142725034663711e-01,
    -1.11111104054623557880e-01,
    9.09088713343650656196e-02,
    -7.69187620504482999495e-02,
    6.66107313738753120669e-02,
    -5.83357013379057348645e-02,
    4.97687799461593236017e-02,
    -3.65315727442169155270e-02,
    1.62858201153657823623e-02,
];

/// Arc tangent matching `crtmath.atan` bit-for-bit (musl `src/math/atan.c`).
pub fn atan(mut x: f64) -> f64 {
    let mut ix = hi_word(x);
    let sign = ix >> 31;
    ix &= 0x7FFF_FFFF;
    if ix >= 0x4410_0000 {
        if x != x {
            return x;
        }
        return if sign != 0 { -ATANHI[3] } else { ATANHI[3] };
    }
    let k: i32;
    if ix < 0x3FDC_0000 {
        if ix < 0x3E40_0000 {
            return x;
        }
        k = -1;
    } else {
        x = x.abs();
        if ix < 0x3FF3_0000 {
            if ix < 0x3FE6_0000 {
                k = 0;
                x = (2.0 * x - 1.0) / (2.0 + x);
            } else {
                k = 1;
                x = (x - 1.0) / (x + 1.0);
            }
        } else if ix < 0x4003_8000 {
            k = 2;
            x = (x - 1.5) / (1.0 + 1.5 * x);
        } else {
            k = 3;
            x = -1.0 / x;
        }
    }
    let z = x * x;
    let w = z * z;
    let s1 = z * (AT[0] + w * (AT[2] + w * (AT[4] + w * (AT[6] + w * (AT[8] + w * AT[10])))));
    let s2 = w * (AT[1] + w * (AT[3] + w * (AT[5] + w * (AT[7] + w * AT[9]))));
    if k < 0 {
        return x - x * (s1 + s2);
    }
    let ku = k as usize;
    let z2 = ATANHI[ku] - (x * (s1 + s2) - ATANLO[ku] - x);
    if sign != 0 { -z2 } else { z2 }
}

const CRT_PI: f64 = 3.1415926535897931160e+00;
const CRT_PI_LO: f64 = 1.2246467991473531772e-16;

/// Two-argument arc tangent matching `crtmath.atan2(y, x)` bit-for-bit (musl `src/math/atan2.c`).
pub fn atan2(y: f64, x: f64) -> f64 {
    if x != x || y != y {
        return x + y;
    }
    let mut ix = hi_word(x);
    let lx = lo_word(x);
    let mut iy = hi_word(y);
    let ly = lo_word(y);
    if ((ix.wrapping_sub(0x3FF0_0000)) | lx) == 0 {
        return atan(y);
    }
    let m = (((iy >> 31) & 1) | ((ix >> 30) & 2)) as usize;
    ix &= 0x7FFF_FFFF;
    iy &= 0x7FFF_FFFF;
    if (iy | ly) == 0 {
        return if m < 2 {
            y
        } else if m == 2 {
            CRT_PI
        } else {
            -CRT_PI
        };
    }
    if (ix | lx) == 0 {
        return if (m & 1) != 0 {
            -CRT_PI / 2.0
        } else {
            CRT_PI / 2.0
        };
    }
    if ix == 0x7FF0_0000 {
        if iy == 0x7FF0_0000 {
            const T: [f64; 4] = [
                CRT_PI / 4.0,
                -CRT_PI / 4.0,
                3.0 * CRT_PI / 4.0,
                -3.0 * CRT_PI / 4.0,
            ];
            return T[m];
        }
        const U: [f64; 4] = [0.0, -0.0, CRT_PI, -CRT_PI];
        return U[m];
    }
    if (ix as u64) + (64u64 << 20) < (iy as u64) || iy == 0x7FF0_0000 {
        return if (m & 1) != 0 {
            -CRT_PI / 2.0
        } else {
            CRT_PI / 2.0
        };
    }
    let z = if (m & 2) != 0 && (iy as u64) + (64u64 << 20) < (ix as u64) {
        0.0
    } else {
        atan((y / x).abs())
    };
    match m {
        0 => z,
        1 => -z,
        2 => CRT_PI - (z - CRT_PI_LO),
        _ => (z - CRT_PI_LO) - CRT_PI,
    }
}

const SPLIT: f64 = 134_217_729.0; // 2^27 + 1

#[inline]
fn crt_sq(x: f64) -> (f64, f64) {
    let xc = x * SPLIT;
    let xh = x - xc + xc;
    let xl = x - xh;
    let hi = x * x;
    let lo = xh * xh - hi + 2.0 * xh * xl + xl * xl;
    (hi, lo)
}

/// Exact power of two `2^exp` for `-1022 <= exp <= 1023`.
#[inline]
fn pow2(exp: i32) -> f64 {
    f64::from_bits(((exp + 1023) as u64) << 52)
}

/// Euclidean hypotenuse matching `crtmath.hypot(x, y)` (MSVCR100 `_hypot` / musl `hypot.c`) bit-for-bit.
pub fn hypot(mut x: f64, mut y: f64) -> f64 {
    x = x.abs();
    y = y.abs();
    if x < y {
        std::mem::swap(&mut x, &mut y);
    }
    if x.is_infinite() || y.is_infinite() {
        return f64::INFINITY;
    }
    if x != x || y != y {
        return x + y;
    }
    if y == 0.0 {
        return x;
    }
    let ex = ((hi_word(x) >> 20) & 0x7FF) as i32;
    let ey = ((hi_word(y) >> 20) & 0x7FF) as i32;
    if ex - ey > 64 {
        return x + y;
    }
    let mut z = 1.0;
    let up = pow2(700);
    let down = pow2(-700);
    if ex > 0x3FF + 510 {
        z = up;
        x *= down;
        y *= down;
    } else if ey < 0x3FF - 450 {
        z = down;
        x *= up;
        y *= up;
    }
    let (hx, lx) = crt_sq(x);
    let (hy, ly) = crt_sq(y);
    z * (ly + lx + hy + hx).sqrt()
}
