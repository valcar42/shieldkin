//! Story NPCs and physical play (docs/design/ragdoll.md "Story NPCs: grabbed, never lost", round 5).
//!
//! The rule: a protected story NPC (the Story Guardian's: a running quest's alias holds it, or the game marks it
//! essential) may be grabbed, dragged, knocked down and thrown like anyone: it is physical comedy, not harm. It must never
//! die or be lost because of it. The sim cannot tell such an NPC apart (sk-sim has no story); the server can, so the
//! guard lives here, outside the sim, and acts through the sim's own inputs (every game is a puppet of the result):
//! - **Never lost.** The guard remembers where each protected NPC last stood (on its feet, supported, not a ragdoll).
//!   When it is up again after a knock-down, a grab or a drag, and it either stands more than `LOST_DROP` below that spot
//!   (thrown or dragged off a ledge, into a pit) or has no support under it (`GROUND_SECS` after the get-up: the void, deep
//!   water; a hazard volume counts as no support once the sim has hazards), the server puts it back on that spot (a server
//!   `Place`, relayed like any input, so every game shows the same).
//! - **Never dies of it.** While it is down, held, or within `KEEP_SECS` of its get-up, a death reported for it is a
//!   physical one and is refused (`keeps_death`): the Story Guardian's `story_keeps` (statepipe.rs, branch gym/mq-run-7)
//!   ORs this in. The sim itself has no fall or impact damage (a physical blow moves a body, combat alone takes health),
//!   so no physical death comes from the server; this closes the path for a game's own engine (a puppet's fall damage).
//! - Grabs are not refused: the sim validates reach and strength as for any NPC; avatars stay ungrabbable (the sim's rule).

use std::collections::{BTreeMap, BTreeSet};

/// Game units per metre (the sim's).
pub const UNITS_PER_M: f32 = 69.991_24;
/// A drop below its last standing spot that counts as lost (metres): more than a flight of stairs or a table; a story
/// NPC thrown or dragged over a ledge cannot be trusted to walk back to its quest (its package may have no path).
pub const LOST_DROP: f32 = 2.0;
/// After its get-up, an NPC with no support for this long is lost (seconds).
pub const GROUND_SECS: f32 = 1.0;
/// A death reported this long after its get-up still counts as the physical play's (seconds).
pub const KEEP_SECS: f32 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub pos: [f32; 3],
    pub yaw: f32,
}

/// What the guard sees of one protected NPC this tick.
#[derive(Clone, Copy, Debug)]
pub struct Seen {
    pub pos: [f32; 3],
    pub yaw: f32,
    /// a ragdoll now (down, dead or held)
    pub ragdoll: bool,
    /// the sim's support flag (GROUNDED)
    pub grounded: bool,
}

#[derive(Default, Debug)]
pub struct Guard {
    protected: BTreeSet<u32>,
    safe: BTreeMap<u32, Spot>,
    /// down since (seconds), while a ragdoll
    down: BTreeMap<u32, f64>,
    /// up since (seconds), after a get-up, until it is grounded and judged
    up: BTreeMap<u32, f64>,
    /// the last get-up's time: deaths within KEEP_SECS are the play's
    got_up: BTreeMap<u32, f64>,
}

/// The Story Guardian's protection, as `statepipe::story_keeps` reads it: a running quest's alias holds it, or the
/// game's essential flag. (A crime faction or a killer do not matter here: no physical play is a quest's kill.)
pub fn protected(story_holds: bool, essential: bool) -> bool {
    story_holds || essential
}

impl Guard {
    /// The protected NPCs, by entity id (the sim's: a reference's form). Ones no longer protected are forgotten.
    pub fn set_protected(&mut self, ids: impl IntoIterator<Item = u32>) {
        self.protected = ids.into_iter().collect();
        let p = self.protected.clone();
        self.safe.retain(|id, _| p.contains(id));
        self.down.retain(|id, _| p.contains(id));
        self.up.retain(|id, _| p.contains(id));
        self.got_up.retain(|id, _| p.contains(id));
    }

    pub fn is_protected(&self, id: u32) -> bool {
        self.protected.contains(&id)
    }

    pub fn protected_ids(&self) -> Vec<u32> {
        self.protected.iter().copied().collect()
    }

    /// One tick's look at a protected NPC at `now` seconds. Returns the spot to put it back on when it is lost.
    pub fn observe(&mut self, id: u32, s: Seen, now: f64) -> Option<Spot> {
        if !self.protected.contains(&id) {
            return None;
        }
        if s.ragdoll {
            self.down.entry(id).or_insert(now);
            self.up.remove(&id);
            return None;
        }
        if self.down.remove(&id).is_some() {
            self.up.insert(id, now);
            self.got_up.insert(id, now);
        }
        if let Some(&since) = self.up.get(&id) {
            let safe = self.safe.get(&id).copied();
            let dropped = safe.is_some_and(|sp| sp.pos[2] - s.pos[2] > LOST_DROP * UNITS_PER_M);
            let unsupported = !s.grounded && now - since >= GROUND_SECS as f64;
            if dropped || unsupported {
                self.up.remove(&id);
                return safe;
            }
            if s.grounded {
                self.up.remove(&id);
            } else {
                return None;
            }
        }
        if s.grounded {
            self.safe.insert(id, Spot { pos: s.pos, yaw: s.yaw });
        }
        None
    }

    /// A death reported for `id` at `now`: true when the guard refuses it (a protected NPC down, held, or just up).
    pub fn keeps_death(&self, id: u32, now: f64) -> bool {
        self.protected.contains(&id) && (self.down.contains_key(&id) || self.got_up.get(&id).is_some_and(|&t| now - t <= KEEP_SECS as f64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(z: f32, ragdoll: bool, grounded: bool) -> Seen {
        Seen { pos: [100.0, 50.0, z], yaw: 0.5, ragdoll, grounded }
    }

    #[test]
    fn a_protected_npc_knocked_off_a_ledge_is_put_back_where_it_stood_and_never_dies_of_it() {
        let mut g = Guard::default();
        g.set_protected([7]);
        assert_eq!(g.observe(7, seen(500.0, false, true), 0.0), None, "standing: remembered");
        // knocked and thrown off a 3 m ledge
        assert_eq!(g.observe(7, seen(300.0, true, false), 1.0), None);
        assert!(g.keeps_death(7, 1.5), "a death while down is the play's: refused");
        assert_eq!(g.observe(7, seen(290.0, true, false), 3.0), None);
        // up again 3 m below: put back on its spot
        let back = g.observe(7, seen(290.0, false, true), 4.0).expect("lost below the ledge: put back");
        assert_eq!(back, Spot { pos: [100.0, 50.0, 500.0], yaw: 0.5 });
        assert!(g.keeps_death(7, 6.0), "just up: still the play's");
        assert!(!g.keeps_death(7, 8.0), "later: the Story Guardian's ordinary rule");
    }

    #[test]
    fn a_knock_down_on_the_same_floor_or_down_the_stairs_is_left_alone() {
        let mut g = Guard::default();
        g.set_protected([7]);
        g.observe(7, seen(500.0, false, true), 0.0);
        g.observe(7, seen(480.0, true, false), 1.0);
        assert_eq!(g.observe(7, seen(420.0, false, true), 4.0), None, "1.1 m lower (stairs): not lost");
        // and its new spot is the safe one from now on
        g.observe(7, seen(420.0, true, false), 5.0);
        assert_eq!(g.observe(7, seen(250.0, false, true), 8.0), Some(Spot { pos: [100.0, 50.0, 420.0], yaw: 0.5 }), "2.4 m lower: lost");
    }

    #[test]
    fn up_with_nothing_under_it_is_lost_after_a_second() {
        let mut g = Guard::default();
        g.set_protected([7]);
        g.observe(7, seen(500.0, false, true), 0.0);
        g.observe(7, seen(480.0, true, false), 1.0);
        assert_eq!(g.observe(7, seen(470.0, false, false), 2.0), None, "just up, settling");
        assert_eq!(g.observe(7, seen(470.0, false, false), 2.5), None);
        assert!(g.observe(7, seen(470.0, false, false), 3.0).is_some(), "a second with no support: lost");
    }

    #[test]
    fn an_unprotected_npc_is_not_guarded() {
        let mut g = Guard::default();
        g.set_protected([7]);
        g.observe(8, seen(500.0, false, true), 0.0);
        g.observe(8, seen(100.0, true, false), 1.0);
        assert_eq!(g.observe(8, seen(100.0, false, true), 4.0), None);
        assert!(!g.keeps_death(8, 1.0));
        assert!(protected(true, false) && protected(false, true) && !protected(false, false));
    }
}
