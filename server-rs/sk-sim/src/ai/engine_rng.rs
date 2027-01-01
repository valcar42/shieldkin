//! The engine's two random sources, mapped onto sk-sim's counter generator (rng.rs) so every roll is deterministic.
//!
//! SkyrimVR.exe 1.4.15 (docs/re/AI.md 1.9):
//! - the C runtime `rand()` (import 0x1415800E0): an int in 0..=32767, used as `rand() % total` for the sandbox roll
//!   (0x14042E490) and the idle-marker idle choice. The engine seeds it from `time()`.
//! - the game's Mersenne-style generator (0x1401766A0 gets it, 0x140C43030 draws a u32), used as
//!   `(float)u32 * 2.3283064e-10` (2^-32) for every uniform draw of the sandbox (rescan timer, durations, slots).
//!
//! Neither seed is reproducible in the game (wall-clock), so the server draws the same *distributions* from the counter
//! generator: 15 bits for `rand()` (so the engine's `% total` bias above 32768 is kept), 32 bits for the MT draw (so the
//! engine's u32 -> f32 rounding, including the reachable 1.0, is kept).
use crate::rng::Rolls;

/// 2^-32 exactly: the constant the exe multiplies by (0x2F800000).
pub const INV_2_32: f32 = f32::from_bits(0x2F80_0000);

/// CRT `rand()`: 0..=32767.
pub fn crt_rand(r: &mut Rolls) -> i32 {
    (r.next_u64() >> 49) as i32
}

/// One raw MT draw (SE 67018 with a bound of 0xFFFFFFFF: the u32 itself). `% n` of it is the engine's bounded draw for
/// every n except 0x7FFF and 0xFFFFFFFF, which it masks instead.
pub fn mt_u32(r: &mut Rolls) -> u32 {
    (r.next_u64() >> 32) as u32
}

/// SE 67018 with a bound: `u32 % n` (n + 1 & 0xFFFF7FFF != 0), `u32 & n` for n = 0x7FFF or 0xFFFFFFFF, 0 for n = 0
/// (no draw).
pub fn mt_below(r: &mut Rolls, n: u32) -> u32 {
    if n == 0 {
        return 0;
    }
    let u = mt_u32(r);
    if n.wrapping_add(1) & 0xFFFF_7FFF != 0 {
        u % n
    } else {
        u & n
    }
}

/// SE 25867: a uniform float in [min(a, b), max(a, b)]: `(float)u32 * 2^-32 * (hi - lo) + lo`, no draw when they are equal.
pub fn mt_range(r: &mut Rolls, a: f32, b: f32) -> f32 {
    let (lo, hi) = if a < b { (a, b) } else { (b, a) };
    if lo == hi {
        return lo;
    }
    mt_u32(r) as f32 * INV_2_32 * (hi - lo) + lo
}

/// One MT draw as the sandbox uses it: `(float)u32 * 2^-32`, in [0, 1] (1.0 by rounding of u32 values near 2^32).
pub fn mt_unit(r: &mut Rolls) -> f32 {
    ((r.next_u64() >> 32) as u32) as f32 * INV_2_32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rolls() -> Rolls {
        Rolls { seed: 7, entity: 0x13479, stream: crate::rng::stream::AI, tick: 100, n: 0 }
    }

    #[test]
    fn crt_rand_is_15_bits_and_covers_the_range() {
        let mut r = rolls();
        let (mut lo, mut hi) = (i32::MAX, i32::MIN);
        for _ in 0..200_000 {
            let v = crt_rand(&mut r);
            assert!((0..=32767).contains(&v));
            lo = lo.min(v);
            hi = hi.max(v);
        }
        assert!(lo < 10 && hi > 32757, "range {lo}..{hi}");
    }

    #[test]
    fn mt_unit_is_in_0_1_and_deterministic() {
        let (mut a, mut b) = (rolls(), rolls());
        for _ in 0..10_000 {
            let x = mt_unit(&mut a);
            assert!((0.0..=1.0).contains(&x));
            assert_eq!(x.to_bits(), mt_unit(&mut b).to_bits());
        }
        assert_eq!(INV_2_32, 1.0 / 4_294_967_296.0);
    }
}
