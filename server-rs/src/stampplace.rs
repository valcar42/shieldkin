//! (r1086, 12-27) The place an NPC batch carries is the character's place AT THE BATCH'S STAMP.
//!
//! The server's ticks are 54 a second (tickclock.rs `TICK_HZ`), a batch's stamp counts 45 a second (Interp.h `kPoseHz`), and a stamp was
//! the tick's time rounded down with the tick's own place beside it. A region's batch goes out every third tick, 2.5 stamps apart, so the
//! stamps came 2, 3, 2, 3 apart for equal steps, and every game's interpolation (Interp.h `Velocity`: the step over its stamps) drew an
//! NPC that runs at 220 units a second at 275 and 183 in turn, nine times a second: its place surged, its graph Speed (the walk / run
//! blend) jumped, and three games looked at in one moment showed two gaits (region-ext-mq104-irileth-walk, build 472: anim 0.465, the
//! three Speeds at the start 183 = 220 x 5/6). A slow walk (80: 100 / 67) was within the gym's 40 units a second and passed.
//!
//! The stamp stays what it was; the place sent is the one between the last two ticks' at the stamp's own instant (at most 1/45 s back).
//! What the server holds (its sim, its hashes, its rules) is untouched: only what the stream says.
use std::collections::BTreeMap;

/// Stamps a second (net/include/sk/net/Interp.h `kPoseHz`)
pub const STAMP_HZ: f64 = 45.0;
/// An earlier place older than this says nothing of the way to this one (a character let go and taken again): the place as it is.
const PREV_MAX: f64 = 0.25;
/// A step no body makes on its way (a MoveTo, a load door): never a point between. Slack + the fastest flight (Interp.h `TeleportReach`).
const STEP_SLACK: f32 = 64.0;
const STEP_SPEED: f32 = 5000.0;
/// The batch's dead flag (Protocol.h; simhost `NPC_DEAD`, fights `F_DEAD`)
const DEAD: u8 = 1;

/// One entry of a batch: form, place, heading, flags, furniture (simhost `encode_npc_batch`)
pub type Entry = (u32, [f32; 3], f32, u8, u32);

/// `SK_PLACE_AT_STAMP` (default ON since its tests were built and run, 27 Dec; `=0` turns it off): each batch carries its characters'
/// places at its stamp's own instant. Off: its tick's place under a stamp up to 1/45 s older, as before.
pub fn on() -> bool {
    std::env::var("SK_PLACE_AT_STAMP").map_or(true, |v| v.trim() != "0") // (r1086, 12-27: an NPC batch's places are the stamp's own instant's)
}

/// The stamp of time `secs`, and how long before `secs` that stamp's own instant is. (The slack: 54ths of a second times 45 fall a
/// rounding error short of a whole stamp, which gave the stamp before.)
pub fn stamp_of(secs: f64) -> (u32, f64) {
    let x = secs.max(0.0) * STAMP_HZ;
    let s = (x + 1e-6).floor();
    (s as u32, ((x - s) / STAMP_HZ).max(0.0))
}

/// The places of a stream's characters a tick (or a pass) ago.
#[derive(Clone, Debug)]
pub struct AtStamp {
    pub on: bool,
    prev: BTreeMap<u32, (u32, f64, [f32; 3], f32)>, // form -> (space, seconds, place, heading)
}

impl Default for AtStamp {
    fn default() -> Self {
        AtStamp { on: on(), prev: BTreeMap::new() }
    }
}

impl AtStamp {
    /// Where each character is at `secs`, before the step the next batch follows. Only what is noted now is kept.
    pub fn note(&mut self, secs: f64, places: impl IntoIterator<Item = (u32, u32, [f32; 3], f32)>) {
        self.prev.clear();
        if self.on {
            self.prev.extend(places.into_iter().map(|(form, space, pos, yaw)| (form, (space, secs, pos, yaw))));
        }
    }

    /// The batch's stamp at `secs`, its entries (the places at `secs`) moved to the stamp's own instant. One that is dead or in a
    /// furniture stands exactly where the server has it; so does one with no place noted just before, or that was put elsewhere.
    pub fn stamp(&self, secs: f64, space: u32, npcs: &mut [Entry]) -> u32 {
        if !self.on {
            return (secs * STAMP_HZ) as u32;
        }
        let (stamp, back) = stamp_of(secs);
        for (form, pos, yaw, flags, furniture) in npcs.iter_mut() {
            let Some(&(sp, at, from, from_yaw)) = self.prev.get(&*form) else { continue };
            let dt = secs - at;
            if sp != space || dt <= 0.0 || dt > PREV_MAX || *flags & DEAD != 0 || *furniture != 0 {
                continue;
            }
            let d: [f32; 3] = std::array::from_fn(|k| from[k] - pos[k]);
            if d.iter().map(|x| x * x).sum::<f32>().sqrt() > STEP_SLACK + STEP_SPEED * dt as f32 {
                continue;
            }
            let u = (back / dt).clamp(0.0, 1.0) as f32; // 0: the place now, 1: the place noted
            *pos = std::array::from_fn(|k| pos[k] + d[k] * u);
            let turn = (from_yaw - *yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
            *yaw += turn * u;
        }
        stamp
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const F: u32 = 0x0001_A67F;
    const W: u32 = 0x3C;

    /// The speeds a game reads (Interp.h `Velocity`) from a body at `v` units a second, a batch every `every` ticks from `start`.
    fn speeds(on: bool, v: f64, every: u64, start: u64) -> Vec<f64> {
        let mut a = AtStamp { on, prev: BTreeMap::new() };
        let at = |t: u64| [(v * t as f64 / 54.0) as f32, 0.0, 0.0];
        let mut sent = Vec::new();
        for t in start..start + 300 {
            let secs = t as f64 / 54.0;
            if (t - start) % every == 0 {
                let mut n = [(F, at(t), 0.0, 0, 0)];
                let s = a.stamp(secs, W, &mut n);
                sent.push((s, n[0].1[0] as f64));
            }
            a.note(secs, [(F, W, at(t), 0.0)]);
        }
        sent.windows(2).skip(1).map(|w| (w[1].1 - w[0].1) / ((w[1].0 - w[0].0) as f64 / STAMP_HZ)).collect()
    }
    fn range(v: &[f64]) -> (f64, f64) {
        v.iter().fold((f64::MAX, f64::MIN), |m, &x| (m.0.min(x), m.1.max(x)))
    }

    /// Build 472's Irileth: 220 units a second read as 275 and 183 in turn with the switch off; as 220 with it on, whatever the stream's
    /// cadence (a region's third tick, the story puppets' fourth, a slow pass's fifth) and wherever it starts.
    #[test]
    fn r1086_a_steady_run_is_read_at_one_speed() {
        let off = range(&speeds(false, 220.0, 3, 54 * 60));
        assert!(off.1 - off.0 > 0.25 * off.1 && (off.0 - 183.3).abs() < 1.0 && (off.1 - 275.0).abs() < 1.0, "the fault, off: {off:?}");
        for every in [2, 3, 4, 5] {
            for start in 54 * 60..54 * 60 + 6 {
                let r = range(&speeds(true, 220.0, every, start));
                assert!(r.0 > 218.0 && r.1 < 222.0, "every {every} ticks from {start}: {r:?}");
            }
        }
    }

    #[test]
    fn r1086_a_whole_stamps_tick_is_that_stamp() {
        for k in 0..20_000u64 {
            let (s, back) = stamp_of(6.0 * k as f64 / 54.0);
            assert!(s as u64 == 5 * k && back < 1e-6, "tick {}: stamp {s}, back {back}", 6 * k);
        }
    }

    /// No point between two places of a MoveTo, two spaces or a long gap; a seated or a dead one exactly where the server has it.
    #[test]
    fn r1086_a_put_a_seat_and_a_corpse_are_sent_as_they_are() {
        let secs = 3.0 / 54.0; // (half a stamp back)
        let one = |noted: (u32, f64, [f32; 3]), flags: u8, furniture: u32| {
            let mut a = AtStamp { on: true, prev: BTreeMap::new() };
            a.note(noted.1, [(F, noted.0, noted.2, 0.0)]);
            let mut n = [(F, [10.0, 0.0, 0.0], 0.0, flags, furniture)];
            a.stamp(secs, W, &mut n);
            n[0].1[0]
        };
        let before = 2.0 / 54.0;
        assert!((one((W, before, [5.0, 0.0, 0.0]), 0, 0) - 7.0).abs() < 1e-3, "on its way: 3/5 of a tick back");
        assert_eq!(one((W, before, [5.0, 0.0, 0.0]), DEAD, 0), 10.0);
        assert_eq!(one((W, before, [5.0, 0.0, 0.0]), 0, 0x99), 10.0);
        assert_eq!(one((0x3D, before, [5.0, 0.0, 0.0]), 0, 0), 10.0);
        assert_eq!(one((W, before, [5000.0, 0.0, 0.0]), 0, 0), 10.0);
        assert_eq!(one((W, before - 1.0, [5.0, 0.0, 0.0]), 0, 0), 10.0);
    }

    #[test]
    fn r1086_a_heading_goes_the_short_way_round() {
        let mut a = AtStamp { on: true, prev: BTreeMap::new() };
        a.note(2.0 / 54.0, [(F, W, [0.0; 3], 6.2)]);
        let mut n = [(F, [0.0; 3], 0.0, 0, 0)];
        a.stamp(3.0 / 54.0, W, &mut n);
        assert!(n[0].2 < 0.0 && n[0].2 > -0.09, "{}", n[0].2);
    }
}
