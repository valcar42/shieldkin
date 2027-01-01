//! Deterministic math: the same bits on every machine (docs/design/replication.md, "Math").
//!
//! The sim may use only operations IEEE 754 requires to be correctly rounded: + - * / and sqrt, plus the exact
//! operations (floor, round, trunc, abs, copysign, conversions). Transcendentals never come from the platform libm,
//! which differs between macOS, glibc and the MSVC CRT: they are fixed polynomials here, evaluated in f64 with only
//! + - * / and rounded once to f32. Rust never contracts a*b+c into an FMA unless asked (`mul_add`, banned by the lint
//! test in tests/lint.rs), so the same source gives the same bits on arm64 and x86_64.
//!
//! These are not correctly rounded (a few f32 ulps at worst, checked against std in the tests), but they are
//! identical everywhere, which is what the sim needs.

pub const PI: f32 = core::f32::consts::PI;
pub const TAU: f32 = core::f32::consts::TAU;
const PI64: f64 = core::f64::consts::PI;
const FRAC_PI_2_64: f64 = core::f64::consts::FRAC_PI_2;
const FRAC_PI_4_64: f64 = core::f64::consts::FRAC_PI_4;
// pi/2 split in three for Cody-Waite reduction: hi and mid have trailing zero bits, so k*hi and k*mid are exact for
// |k| < 2^20 (angles up to ~1.6e6 radians; game angles are tiny by comparison).
const PIO2_HI: f64 = 1.570_796_326_734_125_6; // 0x3FF921FB54400000
const PIO2_MID: f64 = 6.077_100_506_303_966e-11; // 0x3DD0B4611A600000
const PIO2_LO: f64 = 2.022_266_248_795_950_7e-21; // 0x3BA3198A2E037073
const LN2_HI: f64 = 6.931_471_803_691_238_2e-1; // 0x3FE62E42FEE00000
const LN2_LO: f64 = 1.908_214_929_270_587_7e-10; // 0x3DEA39EF35793C76

/// Reduce x to r in [-pi/4, pi/4] with x = k*pi/2 + r. Returns (r, k mod 4).
fn reduce_pio2(x: f64) -> (f64, i64) {
    let k = (x * (2.0 / PI64)).round();
    let r = ((x - k * PIO2_HI) - k * PIO2_MID) - k * PIO2_LO;
    (r, (k as i64) & 3)
}

/// sin on |r| <= pi/4 (Taylor to r^19; the next term is below 1e-19).
fn sin_kernel(r: f64) -> f64 {
    let z = r * r;
    // Horner over 1/(2n+1)! with alternating signs.
    let p = -2.505_210_838_544_172e-8 + z * (1.605_904_383_682_161_3e-10 + z * (-7.647_163_731_819_816e-13 + z * 2.811_457_254_345_520_6e-15));
    let p = 2.755_731_922_398_589e-6 + z * p;
    let p = -1.984_126_984_126_984e-4 + z * p;
    let p = 8.333_333_333_333_333e-3 + z * p;
    let p = -1.666_666_666_666_666_6e-1 + z * p;
    r + r * z * p
}

/// cos on |r| <= pi/4 (Taylor to r^20).
fn cos_kernel(r: f64) -> f64 {
    let z = r * r;
    let p = 2.087_675_698_786_809_7e-9 + z * (-1.147_074_559_772_972_5e-11 + z * (4.779_477_332_387_385e-14 + z * -1.561_920_696_858_622_6e-16));
    let p = -2.755_731_922_398_589e-7 + z * p;
    let p = 2.480_158_730_158_730_2e-5 + z * p;
    let p = -1.388_888_888_888_888_9e-3 + z * p;
    let p = 4.166_666_666_666_666_4e-2 + z * p;
    let p = -0.5 + z * p;
    1.0 + z * p
}

pub fn sin64(x: f64) -> f64 {
    if !x.is_finite() {
        return f64::NAN;
    }
    let (r, q) = reduce_pio2(x);
    match q {
        0 => sin_kernel(r),
        1 => cos_kernel(r),
        2 => -sin_kernel(r),
        _ => -cos_kernel(r),
    }
}

pub fn cos64(x: f64) -> f64 {
    if !x.is_finite() {
        return f64::NAN;
    }
    let (r, q) = reduce_pio2(x);
    match q {
        0 => cos_kernel(r),
        1 => -sin_kernel(r),
        2 => -cos_kernel(r),
        _ => sin_kernel(r),
    }
}

pub fn sin(x: f32) -> f32 {
    sin64(x as f64) as f32
}
pub fn cos(x: f32) -> f32 {
    cos64(x as f64) as f32
}
pub fn sin_cos(x: f32) -> (f32, f32) {
    (sin(x), cos(x))
}
pub fn tan(x: f32) -> f32 {
    (sin64(x as f64) / cos64(x as f64)) as f32
}

/// atan on |x| <= tan(pi/16) ~ 0.199 (series to x^29; the next term is below 1e-21).
fn atan_kernel(x: f64) -> f64 {
    let z = x * x;
    let mut p = 0.0f64;
    // sum_{n=14..0} (-1)^n z^n / (2n+1), Horner from the top
    let mut n = 14i32;
    while n >= 0 {
        let c = 1.0 / (2 * n + 1) as f64;
        p = if n % 2 == 0 { c } else { -c } + z * p;
        n -= 1;
    }
    x * p
}

pub fn atan64(x: f64) -> f64 {
    if x.is_nan() {
        return f64::NAN;
    }
    let neg = x < 0.0;
    let mut a = x.abs();
    let mut base = 0.0;
    if a > 1.0 {
        // atan(a) = pi/2 - atan(1/a); 1/inf = 0 gives pi/2
        a = 1.0 / a;
        base = FRAC_PI_2_64;
    }
    // a in [0, 1]; for a > tan(pi/8), atan(a) = pi/4 + atan((a-1)/(a+1))
    let (t, off) = if a > 0.414_213_562_373_095_03 { ((a - 1.0) / (a + 1.0), FRAC_PI_4_64) } else { (a, 0.0) };
    // half-angle: atan(t) = 2 atan(t / (1 + sqrt(1 + t^2))), |t| <= tan(pi/8) -> |u| <= tan(pi/16)
    let u = t / (1.0 + (1.0 + t * t).sqrt());
    let r = off + 2.0 * atan_kernel(u);
    let r = if base != 0.0 { base - r } else { r };
    if neg {
        -r
    } else {
        r
    }
}

pub fn atan2_64(y: f64, x: f64) -> f64 {
    if y.is_nan() || x.is_nan() {
        return f64::NAN;
    }
    if x == 0.0 {
        if y == 0.0 {
            // IEEE: atan2(+-0, +0) = +-0; atan2(+-0, -0) = +-pi
            return if x.is_sign_negative() { PI64.copysign(y) } else { 0.0f64.copysign(y) };
        }
        return FRAC_PI_2_64.copysign(y);
    }
    let a = atan64(y / x);
    if x > 0.0 {
        a
    } else if y >= 0.0 && !y.is_sign_negative() {
        a + PI64
    } else {
        a - PI64
    }
}

pub fn atan(x: f32) -> f32 {
    atan64(x as f64) as f32
}
pub fn atan2(y: f32, x: f32) -> f32 {
    atan2_64(y as f64, x as f64) as f32
}
pub fn asin(x: f32) -> f32 {
    let x = x as f64;
    if !(-1.0..=1.0).contains(&x) {
        return f32::NAN;
    }
    atan2_64(x, (1.0 - x * x).sqrt()) as f32
}
pub fn acos(x: f32) -> f32 {
    let x = x as f64;
    if !(-1.0..=1.0).contains(&x) {
        return f32::NAN;
    }
    atan2_64((1.0 - x * x).sqrt(), x) as f32
}

/// 2^k as an f64 for k in the normal range (exact: built from the exponent bits).
fn pow2i(k: i64) -> f64 {
    if k > 1023 {
        f64::INFINITY
    } else if k < -1022 {
        // subnormal: two exact steps
        pow2i(k + 1022) * f64::from_bits(1u64 << 52) // 2^(k+1022) * 2^-1022, one exact rounding
    } else {
        f64::from_bits(((k + 1023) as u64) << 52)
    }
}

pub fn exp64(x: f64) -> f64 {
    if x.is_nan() {
        return f64::NAN;
    }
    if x > 709.0 {
        return f64::INFINITY;
    }
    if x < -745.0 {
        return 0.0;
    }
    let k = (x * core::f64::consts::LOG2_E).round();
    let r = (x - k * LN2_HI) - k * LN2_LO; // |r| <= ~0.347
    // Taylor to r^14 (the next term is below 1e-18)
    let mut p = 0.0f64;
    let mut n = 14i32;
    let mut fact = [1.0f64; 15];
    for i in 1..15 {
        fact[i] = fact[i - 1] * i as f64;
    }
    while n >= 0 {
        p = 1.0 / fact[n as usize] + r * p;
        n -= 1;
    }
    let k = k as i64;
    // split the scale so 2^k never overflows on the way to a finite result
    if k > 1000 {
        p * pow2i(1000) * pow2i(k - 1000)
    } else if k < -1000 {
        p * pow2i(-1000) * pow2i(k + 1000)
    } else {
        p * pow2i(k)
    }
}

pub fn ln64(x: f64) -> f64 {
    if x.is_nan() || x < 0.0 {
        return f64::NAN;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x.is_infinite() {
        return f64::INFINITY;
    }
    // x = m * 2^e, m in [sqrt(1/2), sqrt(2))
    let mut bits = x.to_bits();
    let mut e: i64 = 0;
    if bits >> 52 == 0 {
        // subnormal: normalize exactly
        let y = x * f64::from_bits(0x4350000000000000); // 2^54
        bits = y.to_bits();
        e -= 54;
    }
    e += ((bits >> 52) & 0x7ff) as i64 - 1023;
    let mut m = f64::from_bits((bits & 0x000f_ffff_ffff_ffff) | 0x3ff0_0000_0000_0000);
    if m > core::f64::consts::SQRT_2 {
        m *= 0.5;
        e += 1;
    }
    // ln m = 2 atanh(s), s = (m-1)/(m+1), |s| <= 0.1716; series to s^33
    let s = (m - 1.0) / (m + 1.0);
    let z = s * s;
    let mut p = 0.0f64;
    let mut n = 16i32;
    while n >= 0 {
        p = 1.0 / (2 * n + 1) as f64 + z * p;
        n -= 1;
    }
    let lnm = 2.0 * s * p;
    let ef = e as f64;
    (ef * LN2_HI + lnm) + ef * LN2_LO
}

pub fn exp(x: f32) -> f32 {
    exp64(x as f64) as f32
}
pub fn ln(x: f32) -> f32 {
    ln64(x as f64) as f32
}
pub fn log10(x: f32) -> f32 {
    (ln64(x as f64) / core::f64::consts::LN_10) as f32
}

/// x^y with the sign rules for a negative base and an integer exponent.
pub fn pow(x: f32, y: f32) -> f32 {
    let (x, y) = (x as f64, y as f64);
    if y == 0.0 {
        return 1.0;
    }
    if x.is_nan() || y.is_nan() {
        return f32::NAN;
    }
    if x == 0.0 {
        return if y > 0.0 { 0.0 } else { f32::INFINITY };
    }
    if x < 0.0 {
        if y.trunc() != y {
            return f32::NAN;
        }
        let r = exp64(y * ln64(-x));
        let odd = (y.abs() % 2.0) == 1.0;
        return (if odd { -r } else { r }) as f32;
    }
    exp64(y * ln64(x)) as f32
}

pub fn sqrt(x: f32) -> f32 {
    x.sqrt() // IEEE 754 requires sqrt to be correctly rounded: identical everywhere
}

/// Wrap an angle to (-pi, pi].
pub fn wrap_pi(a: f32) -> f32 {
    let a64 = a as f64;
    let k = (a64 / (2.0 * PI64)).round();
    let mut r = a64 - k * (2.0 * PI64);
    if r <= -PI64 {
        r += 2.0 * PI64;
    } else if r > PI64 {
        r -= 2.0 * PI64;
    }
    r as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ulps(a: f32, b: f32) -> u32 {
        if a == b {
            return 0;
        }
        let (ia, ib) = (a.to_bits() as i32, b.to_bits() as i32);
        (ia.wrapping_sub(ib)).unsigned_abs()
    }

    #[test]
    fn close_to_std() {
        // The polynomials must be accurate (a few ulps of the platform libm), and are then the same everywhere.
        let mut x = -50.0f32;
        while x < 50.0 {
            assert!(ulps(sin(x), x.sin()) <= 2 || (sin(x) - x.sin()).abs() < 1e-7, "sin {x}: {} vs {}", sin(x), x.sin());
            assert!(ulps(cos(x), x.cos()) <= 2 || (cos(x) - x.cos()).abs() < 1e-7, "cos {x}: {} vs {}", cos(x), x.cos());
            assert!(ulps(atan(x), x.atan()) <= 1, "atan {x}");
            assert!(ulps(atan2(x, 3.7), x.atan2(3.7)) <= 1, "atan2 {x}");
            assert!(ulps(atan2(-1.3, x), (-1.3f32).atan2(x)) <= 1, "atan2 b {x}");
            assert!(ulps(exp(x * 0.5), (x * 0.5).exp()) <= 1, "exp {x}");
            if x > 0.0 {
                assert!(ulps(ln(x), x.ln()) <= 1, "ln {x}");
                assert!(ulps(pow(x, 1.7), x.powf(1.7)) <= 2, "pow {x}");
            }
            x += 0.0137;
        }
        assert_eq!(ln(1.0), 0.0);
        assert_eq!(exp(0.0), 1.0);
        assert_eq!(pow(-2.0, 3.0), -8.0);
        assert_eq!(atan2(0.0, -1.0), PI);
        assert!(ulps(ln(1e-40), 1e-40f32.ln()) <= 1);
    }
}
