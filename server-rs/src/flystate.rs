//! (mq-run round 303) The flight state of every dragon the server flies, told to every game: `shieldkin.npc fly`.
//!
//! Round 299 made the server fly a story-held dragon and stream its pose (the NPC batch), but the batch's flags byte is full and has no
//! flight state, so each game's copy played whatever its own graph was in, and its own flight AI could fight the written pose. Now each
//! game is told, per flyer the server flies (flyers.rs `fly_states`, the one state source for all its flight writers):
//!
//!   `shieldkin.npc fly` payload `<FORM> <state> [<x> <y> <z>]`
//!
//! state GetFlyingState's: 0 ground, 2 cruising, 3 hovering, 4 landing (the target: where the flight is headed, absent on the ground);
//! `<FORM> -1`: the server no longer flies it (its copy is the game's again). One line per flyer, sent reliable.
//!
//! **Delivery (docs/design/delivery.md): a fact stream.** Latest wins (a newer line replaces the older); sent on each change and to
//! every game every FLY_STATE_EVERY (2 s), so a lost or reordered line is mended in 2 s; the current set is replayed to a game when it
//! joins or resumes (`snapshot`); the client holds a line until its actor is loaded (Npcs.cpp `g_fly`). An older client ignores the
//! unknown `fly` name (Npcs.cpp OnModEvent: an unknown shieldkin.npc name returns). `SK_FLY_STATE=0`: off, nothing sent.

use std::collections::BTreeMap;

use crate::flyers::FlyState;

/// Every flyer's state again this often (seconds), changed or not.
pub const FLY_STATE_EVERY: f64 = 2.0;

/// `SK_FLY_STATE` (default on; 0: no `shieldkin.npc fly` line is sent).
pub fn on() -> bool {
    std::env::var("SK_FLY_STATE").map_or(true, |v| v != "0")
}

/// One flyer's line (the payload of `shieldkin.npc fly`); `None`: released (`<FORM> -1`).
pub fn line(actor: u32, s: Option<&FlyState>) -> String {
    match s {
        None => format!("{actor:08X} -1"),
        Some(FlyState { state, target: Some(t) }) => format!("{actor:08X} {state} {:.0} {:.0} {:.0}", t[0], t[1], t[2]),
        Some(FlyState { state, target: None }) => format!("{actor:08X} {state}"),
    }
}

/// The same state on the wire (a target to the unit).
fn same(a: &FlyState, b: &FlyState) -> bool {
    let r = |t: Option<[f32; 3]>| t.map(|t| t.map(|v| v.round() as i64));
    a.state == b.state && r(a.target) == r(b.target)
}

/// What every game was last told.
#[derive(Default)]
pub struct FlyStream {
    cur: BTreeMap<u32, FlyState>,
    all_at: Option<f64>,
    /// the last step's changed and released lines (not the 2 s repeats): for the server's log
    pub changed: Vec<String>,
}

impl FlyStream {
    /// The lines to send every joined game at `now` for the server's flyers `states`: each changed one (and each released one) at
    /// once, every one every FLY_STATE_EVERY. `on` false: nothing, and nothing remembered.
    pub fn step(&mut self, on: bool, now: f64, states: BTreeMap<u32, FlyState>) -> Vec<String> {
        if !on {
            self.cur.clear();
            self.changed.clear();
            self.all_at = None;
            return Vec::new();
        }
        let due = self.all_at.is_none_or(|t| now - t >= FLY_STATE_EVERY);
        self.changed = states.iter().filter(|(a, s)| !self.cur.get(a).is_some_and(|c| same(c, s))).map(|(&a, s)| line(a, Some(s))).collect();
        self.changed.extend(self.cur.keys().filter(|a| !states.contains_key(a)).map(|&a| line(a, None)));
        let mut out: Vec<String> =
            states.iter().filter(|(a, s)| due || !self.cur.get(a).is_some_and(|c| same(c, s))).map(|(&a, s)| line(a, Some(s))).collect();
        out.extend(self.cur.keys().filter(|a| !states.contains_key(a)).map(|&a| line(a, None)));
        if due {
            self.all_at = Some(now);
        }
        self.cur = states;
        out
    }

    /// The current set, for a game that joins or resumes (released flyers are not told: it never had them).
    pub fn snapshot(&self) -> Vec<String> {
        self.cur.iter().map(|(&a, s)| line(a, Some(s))).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALDUIN: u32 = 0x4424B;
    const SUMMIT: [f32; 3] = [56043.6, -47759.6, 36166.1];

    fn one(state: i32, target: Option<[f32; 3]>) -> BTreeMap<u32, FlyState> {
        BTreeMap::from([(ALDUIN, FlyState { state, target })])
    }

    #[test]
    fn a_change_is_sent_once_and_again_every_two_seconds() {
        let mut s = FlyStream::default();
        assert_eq!(s.step(true, 0.0, one(3, Some(SUMMIT))), vec!["0004424B 3 56044 -47760 36166"]);
        // unchanged: nothing until the 2 s repeat (15 Hz ticks)
        for k in 1..30 {
            assert!(s.step(true, k as f64 / 15.0, one(3, Some(SUMMIT))).is_empty(), "tick {k}");
        }
        assert_eq!(s.step(true, 2.0, one(3, Some(SUMMIT))), vec!["0004424B 3 56044 -47760 36166"]);
        // a change: at once, once
        assert_eq!(s.step(true, 2.5, one(2, Some(SUMMIT))), vec!["0004424B 2 56044 -47760 36166"]);
        assert!(s.step(true, 2.6, one(2, Some(SUMMIT))).is_empty());
        assert_eq!(s.step(true, 2.7, one(4, Some([1.0, 2.0, 3.0]))), vec!["0004424B 4 1 2 3"]);
        assert_eq!(s.step(true, 2.8, one(0, None)), vec!["0004424B 0"]);
        assert!(s.step(true, 3.9, one(0, None)).is_empty());
        assert_eq!(s.step(true, 4.0, one(0, None)), vec!["0004424B 0"]);
        // let go: released once, then nothing
        assert_eq!(s.step(true, 4.1, BTreeMap::new()), vec!["0004424B -1"]);
        assert!(s.step(true, 6.5, BTreeMap::new()).is_empty());
    }

    #[test]
    fn a_late_joiner_gets_the_current_state() {
        let mut s = FlyStream::default();
        assert!(s.snapshot().is_empty());
        s.step(true, 0.0, one(3, Some(SUMMIT)));
        s.step(true, 0.5, one(2, Some(SUMMIT)));
        assert_eq!(s.snapshot(), vec!["0004424B 2 56044 -47760 36166"]);
        s.step(true, 1.0, BTreeMap::new());
        assert!(s.snapshot().is_empty(), "a released flyer is not told to a joiner");
    }

    #[test]
    fn off_sends_nothing() {
        let mut s = FlyStream::default();
        for k in 0..60 {
            assert!(s.step(false, k as f64 * 0.5, one(2, Some(SUMMIT))).is_empty());
        }
        assert!(s.snapshot().is_empty());
        // on again: the state is told at once
        assert_eq!(s.step(true, 31.0, one(2, None)), vec!["0004424B 2"]);
    }
}
