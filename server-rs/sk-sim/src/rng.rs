//! The counter-based generator (docs/design/replication.md, "Random numbers").
//!
//! Every roll is a pure function of `(world seed, entity, stream, tick, n)`: no generator state is carried between
//! ticks, so an entity's rolls never depend on another entity's, on iteration order, or on how many rolls anything
//! else made. `n` counts the rolls an entity has made on one stream within the tick (the counters live in the sim
//! state and are part of the hash).

/// The splitmix64 finalizer: a full-avalanche 64-bit mix.
#[inline]
pub fn mix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// One roll: the generator's single definition.
#[inline]
pub fn roll(seed: u64, entity: u32, stream: u32, tick: u64, n: u32) -> u64 {
    let mut h = mix64(seed ^ 0x9e37_79b9_7f4a_7c15);
    h = mix64(h ^ (((entity as u64) << 32) | stream as u64));
    h = mix64(h ^ tick);
    mix64(h ^ ((n as u64) << 1 | 1))
}

/// Named streams, so a new kind of roll never shifts an old one's numbers.
pub mod stream {
    pub const AI: u32 = 1; // package and idle picks
    pub const COMBAT: u32 = 2; // attack, block, bash, crit and stagger chances
    pub const LOOT: u32 = 3; // leveled lists
    pub const PAPYRUS: u32 = 4; // Utility.RandomInt / RandomFloat
    pub const BRAIN: u32 = 5; // the brain's and roam's own rolls (brain::BRAIN_STREAM; r896: registered here, it was undeclared)
    pub const FIGHT: u32 = 6; // the fight runtime's own rolls (ai::fight::FIGHT_STREAM; r896: registered here, it was undeclared)
    pub const CRIME: u32 = 7; // the server's crime rolls: the pickpocket's AttemptPickpocket roll (r894 took 5, BRAIN's: r896 moved it to 7)
    pub const SCENARIO: u32 = 0xffff_0001; // test scenario generation (never the sim's own rules)
    /// the core's streams (and those not yet moved to their features); a feature declares its own in `Feature::streams`
    pub const CORE: &[(u32, &str)] = &[(AI, "AI"), (COMBAT, "COMBAT"), (LOOT, "LOOT"), (PAPYRUS, "PAPYRUS"), (BRAIN, "BRAIN"), (FIGHT, "FIGHT"), (CRIME, "CRIME"), (SCENARIO, "SCENARIO")];
}

/// A cursor over one entity's stream for one tick. Obtained from `State::rng`, which advances the stored counter.
#[derive(Clone, Copy, Debug)]
pub struct Rolls {
    pub seed: u64,
    pub entity: u32,
    pub stream: u32,
    pub tick: u64,
    pub n: u32,
}

impl Rolls {
    pub fn next_u64(&mut self) -> u64 {
        let r = roll(self.seed, self.entity, self.stream, self.tick, self.n);
        self.n = self.n.wrapping_add(1);
        r
    }
    /// Uniform in [0, 1): 24 bits, exactly representable in f32.
    pub fn next_f32(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 * (1.0 / 16_777_216.0)
    }
    /// Uniform integer in [lo, hi] inclusive (Utility.RandomInt's contract). Unbiased by rejection.
    pub fn range_i32(&mut self, lo: i32, hi: i32) -> i32 {
        if hi <= lo {
            return lo;
        }
        let span = (hi as i64 - lo as i64 + 1) as u64;
        let zone = u64::MAX - (u64::MAX % span);
        loop {
            let r = self.next_u64();
            if r < zone {
                return (lo as i64 + (r % span) as i64) as i32;
            }
        }
    }
    /// Uniform float in [lo, hi).
    pub fn range_f32(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.next_f32()
    }
    /// True with probability p (p in [0, 1]); Skyrim's percent chances are p = percent / 100.
    pub fn chance(&mut self, p: f32) -> bool {
        self.next_f32() < p
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_and_pinned() {
        // the cross-machine pin is the golden rng digest (golden.rs, tests/golden/core.txt)
        assert_eq!(roll(1, 2, 3, 4, 0), roll(1, 2, 3, 4, 0));
        assert_ne!(roll(1, 2, 3, 4, 0), roll(1, 2, 3, 4, 1));
        assert_ne!(roll(1, 2, 3, 4, 0), roll(1, 3, 3, 4, 0));
        let mut r = Rolls { seed: 7, entity: 1, stream: stream::AI, tick: 0, n: 0 };
        let mut hist = [0u32; 6];
        for _ in 0..60_000 {
            hist[(r.range_i32(1, 6) - 1) as usize] += 1;
        }
        for h in hist {
            assert!((9_500..10_500).contains(&h), "{hist:?}");
        }
    }
}
