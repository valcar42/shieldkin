//! (r971, the decision on 5.2) A player's arrow or spell strike is that player's INPUT: it says what was cast or shot and what it
//! struck, and nothing about what it did. This is the server's check that it could have happened: a spell strike needs that
//! player's own cast of that spell (`shieldkin.player cast`), recent, one strike on a target for each cast, or, for a stream
//! (concentration), a cast no older than the caster's magicka can hold; an arrow is held to the bow's shortest draw. The damage
//! is then main.rs `server_damage`'s alone.
//!
//! An arrow's release (r979): the client tells it (`shieldkin.player shot <WEAP> <AMMO> <power>`, the engine's TESPlayerBowShotEvent;
//! ShieldKin.ini ArrowShotTold). main.rs `arrow_release_on` decides whether a strike needs one: off until a game has been seen to tell
//! them, and until then a strike without one is said, not refused.

use sk_sim::combat::magic::Stream;
use std::collections::{BTreeMap, VecDeque};

/// The shortest time between two arrows of one bow: fArrowBowMinTime 0.8 s (docs/re/COMBAT.md 6), less the network's jitter.
pub const ARROW_GAP: f64 = 0.6;
/// How much later than its cast and flight a bolt's strike may be told (the network, the client's 0.6 s wait for the health it took).
pub const SLACK: f64 = 1.5;
/// The longest an arrow is taken to fly (s): a stand-in (no engine figure for an arrow's life is read yet).
pub const ARROW_FLIGHT: f64 = 4.0;
/// The casts of one spell kept in flight.
const KEEP: usize = 8;

struct Cast {
    at: f64,
    struck: Vec<u32>,
}

#[derive(Default)]
pub struct Strikes {
    casts: BTreeMap<(u16, u32), VecDeque<Cast>>,
    streams: BTreeMap<(u16, u32, u32), Stream>,
    arrows: BTreeMap<u16, f64>,
    /// the arrows released and not yet struck with: when, the draw's power (0..1)
    shots: BTreeMap<u16, VecDeque<(f64, f32)>>,
    pub refused: BTreeMap<&'static str, u64>,
}

impl Strikes {
    pub fn cast(&mut self, player: u16, spell: u32, now: f64) {
        let q = self.casts.entry((player, spell)).or_default();
        q.push_back(Cast { at: now, struck: Vec::new() });
        while q.len() > KEEP {
            q.pop_front();
        }
        self.streams.retain(|k, _| k.0 != player || k.1 != spell);
    }

    fn no(&mut self, why: &'static str) -> Result<f32, &'static str> {
        *self.refused.entry(why).or_default() += 1;
        Err(why)
    }

    /// A refusal decided outside (an unknown spell, one the server has no rule for), counted with the others.
    pub fn refuse(&mut self, why: &'static str) {
        let _ = self.no(why);
    }

    /// A stream's strike: the seconds of its magnitude it brings. `hold`: how long the caster's magicka can hold it.
    pub fn stream(&mut self, player: u16, spell: u32, target: u32, relaunch: f32, hold: f64, now: f64) -> Result<f32, &'static str> {
        match self.casts.get(&(player, spell)).and_then(|q| q.back()) {
            None => return self.no("no cast"),
            Some(c) if now > c.at + hold + SLACK => return self.no("the stream outlasted its magicka"),
            _ => {}
        }
        Ok(self.streams.entry((player, spell, target)).or_default().strike(now, relaunch))
    }

    /// A bolt's strike: one for each cast on each target, within its flight.
    pub fn bolt(&mut self, player: u16, spell: u32, target: u32, flight: f64, now: f64) -> Result<f32, &'static str> {
        let Some(q) = self.casts.get_mut(&(player, spell)) else { return self.no("no cast") };
        match q.iter_mut().find(|c| now <= c.at + flight + SLACK && !c.struck.contains(&target)) {
            Some(c) => {
                c.struck.push(target);
                Ok(1.0)
            }
            None => self.no("no cast left for it"),
        }
    }

    pub fn arrow(&mut self, player: u16, now: f64) -> Result<f32, &'static str> {
        if self.arrows.get(&player).is_some_and(|&t| now < t + ARROW_GAP) {
            return self.no("faster than a bow draws");
        }
        self.arrows.insert(player, now);
        Ok(1.0)
    }

    /// The player's game let an arrow go. No faster than a bow draws: a flood of releases buys nothing.
    pub fn shot(&mut self, player: u16, power: f32, now: f64) -> bool {
        let q = self.shots.entry(player).or_default();
        if q.back().is_some_and(|s| now < s.0 + ARROW_GAP) {
            return false;
        }
        q.push_back((now, power));
        while q.len() > KEEP {
            q.pop_front();
        }
        true
    }

    /// An arrow strike's own release: the oldest still in flight, used up. -> the draw's power.
    pub fn release(&mut self, player: u16, now: f64) -> Option<f32> {
        let q = self.shots.get_mut(&player)?;
        while q.front().is_some_and(|s| now > s.0 + ARROW_FLIGHT + SLACK) {
            q.pop_front();
        }
        q.pop_front().map(|s| s.1)
    }

    pub fn forget(&mut self, player: u16) {
        self.shots.remove(&player);
        self.casts.retain(|k, _| k.0 != player);
        self.streams.retain(|k, _| k.0 != player);
        self.arrows.remove(&player);
    }
}

/// `shot <WEAP> <AMMO> <power>` (forms in the server's load order, the power 0..1): None when malformed.
pub fn parse_shot(payload: &str) -> Option<(u32, u32, f32)> {
    let mut it = payload.split_whitespace();
    let mut form = || u32::from_str_radix(it.next()?, 16).ok();
    let (weapon, ammo) = (form()?, form()?);
    let power: f32 = it.next()?.parse().ok()?;
    (weapon != 0 && (0.0..=1.0).contains(&power)).then_some((weapon, ammo, power))
}

#[cfg(test)]
mod tests {
    use super::*;
    const FLAMES: u32 = 0x12FCD;
    const FIREBOLT: u32 = 0x12FD0;

    #[test]
    fn a_strike_with_no_cast_does_nothing() {
        let mut s = Strikes::default();
        assert_eq!(s.stream(1, FLAMES, 9, 0.175, 8.0, 1.0), Err("no cast"));
        assert_eq!(s.bolt(1, FIREBOLT, 9, 1.0, 1.0), Err("no cast"));
        s.cast(2, FLAMES, 1.0); // (another player's cast is not this one's)
        assert_eq!(s.stream(1, FLAMES, 9, 0.175, 8.0, 1.1), Err("no cast"));
        assert_eq!(s.refused["no cast"], 3);
    }

    #[test]
    fn one_bolt_strikes_a_target_once_and_a_stream_ends_with_its_magicka() {
        let mut s = Strikes::default();
        s.cast(1, FIREBOLT, 1.0);
        assert_eq!(s.bolt(1, FIREBOLT, 9, 1.0, 1.5), Ok(1.0));
        assert!(s.bolt(1, FIREBOLT, 9, 1.0, 1.6).is_err());
        assert_eq!(s.bolt(1, FIREBOLT, 8, 1.0, 1.6), Ok(1.0), "an area spell's second target");
        assert!(s.bolt(1, FIREBOLT, 7, 1.0, 4.0).is_err(), "long after its flight");
        s.cast(1, FLAMES, 10.0);
        assert!(s.stream(1, FLAMES, 9, 0.175, 8.0, 17.0).is_ok());
        assert!(s.stream(1, FLAMES, 9, 0.175, 8.0, 19.6).is_err());
        s.cast(1, FLAMES, 20.0);
        assert!(s.stream(1, FLAMES, 9, 0.175, 8.0, 20.1).is_ok());
    }

    #[test]
    fn arrows_come_no_faster_than_the_bow_draws() {
        let mut s = Strikes::default();
        assert_eq!((0..100).filter(|k| s.arrow(1, *k as f64 * 0.01).is_ok()).count(), 2);
    }

    #[test]
    fn an_arrow_strikes_once_for_each_release() {
        let mut s = Strikes::default();
        assert_eq!(s.release(1, 1.0), None);
        assert!(s.shot(1, 0.5, 1.0) && !s.shot(1, 1.0, 1.1), "a second release inside one draw");
        assert_eq!(s.release(2, 1.2), None, "another player's release is not this one's");
        assert_eq!((s.release(1, 1.5), s.release(1, 1.6)), (Some(0.5), None));
        assert!(s.shot(1, 1.0, 10.0));
        assert_eq!(s.release(1, 20.0), None, "long after its flight");
        assert_eq!(parse_shot("00013985 0001397D 0.75"), Some((0x13985, 0x1397D, 0.75)));
        for bad in ["", "00013985", "00013985 0001397D", "00013985 0001397D 7", "00013985 0001397D NaN", "0 0 1"] {
            assert_eq!(parse_shot(bad), None, "{bad}");
        }
    }
}
