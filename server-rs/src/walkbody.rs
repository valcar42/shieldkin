//! (bench irileth-walk-end, 12-27) One driver's body decides where a walking character is and when it has arrived.
//!
//! The story walks its aliases' characters by a clock (simhost `alias_walks`: the way's length over the package's pace), and a region
//! (interiors.rs) that has the same character walks its body on the navmesh. Build 472, region-ext-mq104-irileth-walk: Irileth's clock
//! ended after 54 s while her body, slower and going round what stands in the way, was 6,132 units from the fort. The story put her at the
//! fort, MQ104 48's scene took her there, and every game was sent the jump.
//!
//! A character whose body a region has on the walk's own package is that body's: the story's place for it follows the body each pass, and
//! the walk ends where and when the body arrives. The clock is for the characters no region has. When the region lets go on the way, the
//! story walks on from where the body was left.
//!
//! This file has the switches and the judgement; simhost.rs (`alias_walks`, `sync_walk_bodies`) applies it to the story.
use std::cell::Cell;

/// Seconds a body may stand on its way before the story stops waiting for it. STAND-IN: the engine's Travel asks for its path again for as long
/// as it takes (docs/re/AI.md 7); the time is the region's own stall note's (sk-sim brain.rs, half a minute).
pub const STANDS: f64 = 30.0;
/// A body that has come this far since it was last looked at is under way.
pub const PROGRESS: f32 = 64.0;
/// Seconds the region may be on another package than the walk's (each looks once a second) before the walk is the story's clock's again.
pub const OTHER_PACKAGE: f64 = 3.0;

thread_local! {
    static BY_BODY: Cell<Option<bool>> = const { Cell::new(None) };
}

/// `SK_WALK_BY_BODY` (default on; 0: off, the story's clock ends the walk wherever the body is, as before)
pub fn on() -> bool {
    BY_BODY.get().unwrap_or_else(|| std::env::var("SK_WALK_BY_BODY").map_or(true, |v| v.trim() != "0")) // (bench irileth-walk-end, 12-27) default on; 0: off
}

/// Tests: `SK_WALK_BY_BODY` for this thread alone, as its tests run beside others (None: the environment's).
pub fn set_walk_by_body(v: Option<bool>) {
    BY_BODY.set(v);
}

/// `SK_PACKAGE_PACE` (default on; 0: off, a region walks every Travel at sk-sim's WALK, 220 units a second, as before): a region's character walks
/// at its package's own speed where that has one (PKDT flag 0x2000, byte 6: docs/re/AI.md 7 "The speed"), as the story's clock always reckoned.
/// STAND-IN: a package that names no speed still goes at 220, a player's measured walk; the engine walks it at 80.1. So does one with a Patrol,
/// whatever speed it names (simhost.rs `travel_speed`).
pub fn package_pace_on() -> bool {
    std::env::var("SK_PACKAGE_PACE").map_or(true, |v| v.trim() != "0") // (bench irileth-walk-end, 12-27) default on; 0: off
}

/// (r1137, 12-30) `SK_ESCORT_ALONE_PACE` (default on; 0: off, as before): an escorter whose party is out of reach (the template's Travel branch,
/// docs/re/AI.md 25.1) goes at its package's own speed in a region too, as the story's walk of it always did. Origin: kynesgrove_wire.py at
/// 3bb0b675: Tamriel's region took Delphine at her MoveTo before the story actors did, walked her at 220 for the story's 370, and scene
/// 000C65BA's line 000C7030 (GetInCurrentLoc 00018A4E on her) began with her 1700 units short of Kynesgrove: ended at once, never said.
/// STAND-IN: beside the party a region still walks an Escort at 220, whatever speed the package names.
pub fn escort_alone_pace_on() -> bool {
    std::env::var("SK_ESCORT_ALONE_PACE").map_or(true, |v| v.trim() != "0")
}

/// (r1137, 12-30) `SK_ESCORT_BY_BODY` (default on; 0: off, as before): an alias Escort whose body a region runs is that body's: the story's walk
/// of it follows the body and walks nobody itself (one writer), and ends where and when the body is inside the Destination. Before, both
/// moved her: r757's rule for it was lost to r478's (`alias_walks`' `live` is never an alias's actor). Origin: as `SK_ESCORT_ALONE_PACE`.
pub fn escort_by_body_on() -> bool {
    std::env::var("SK_ESCORT_BY_BODY").map_or(true, |v| v.trim() != "0")
}

/// (r1137, 12-30) `SK_AWAY_FACTS_NOW` (default on; 0: off, as before): the once-a-second look that picks each away actor's package reads the
/// story's facts as they are at that look. Before, GetStageDone and the script variables were handed over once a second on a clock of their
/// own, so the look could judge with facts a second old. Origin: irileth_walk_wire.py, 2 runs of 5 at c3f57e325: MQ104 45 and 46 set and
/// Irileth put at Whiterun's gate between the two clocks; the look had 45 as not done, walked her on 0005A6D4 back towards Dragonsreach, and
/// a second later cut that walk short inside the city (0001A26F), where no player was: she was next seen halfway to the fort.
pub fn away_facts_now_on() -> bool {
    std::env::var("SK_AWAY_FACTS_NOW").map_or(true, |v| v.trim() != "0")
}

/// A character's body as the region that has it has it now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Body {
    pub at: (u32, [f32; 3]),
    /// the package the region has it on (0: none yet)
    pub pkg: u32,
    /// the region's word for that package: completed or not; None: one that never completes by itself (a Sandbox, a Patrol)
    pub done: Option<bool>,
    /// held standing by the region (no ground under it): it will not walk
    pub held: bool,
}

/// A story walk that is its body's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ByBody {
    pub pkg: u32,
    /// where it was when it last came on by PROGRESS, and when that was
    mark: (u32, [f32; 3]),
    since: f64,
    /// since when the region is on another package
    other: Option<f64>,
    /// the place the story was last given
    pub synced: Option<(u32, [f32; 3])>,
    /// the story stopped waiting for this body: the walk is the clock's to its end, and no region is offered the character
    pub gave_up: bool,
    /// a party trip's seconds this walk is still to be moved on by
    pub trip: f64,
}

/// What the story does with a walk whose body a region has.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Say {
    /// it goes on
    Walks,
    /// the body is there: the walk ends here
    Arrived,
    /// a package that never completes, its body standing for STANDS short of the Location: the walk ends here too (STAND-IN)
    Settled,
    /// the region runs another package: the clock's again
    Other,
    /// the body stands and will not come: the clock's from here
    Stuck,
}

fn dist(a: &[f32; 3], b: &[f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

impl ByBody {
    pub fn new(b: &Body, pkg: u32, now: f64) -> ByBody {
        ByBody { pkg, mark: b.at, since: now, other: None, synced: None, gave_up: false, trip: 0.0 }
    }

    /// `to`: where the walk ends; `within`: how near is there.
    pub fn look(&mut self, b: &Body, to: (u32, [f32; 3]), within: f32, now: f64) -> Say {
        if b.pkg != self.pkg {
            let since = *self.other.get_or_insert(now);
            return if now - since >= OTHER_PACKAGE { Say::Other } else { Say::Walks };
        }
        self.other = None;
        if b.done != Some(false) && b.at.0 == to.0 && dist(&b.at.1, &to.1) <= within {
            return Say::Arrived;
        }
        if b.held {
            return Say::Stuck;
        }
        if b.at.0 != self.mark.0 || dist(&b.at.1, &self.mark.1) > PROGRESS {
            (self.mark, self.since) = (b.at, now);
        }
        match (now - self.since >= STANDS, b.done) {
            (false, _) => Say::Walks,
            (true, None) => Say::Settled,
            (true, _) => Say::Stuck,
        }
    }

    /// Is the story's place `story` a move of its own (a script's MoveTo) since the body's place was last given to it? `body`: where the body is.
    pub fn moved_by_story(&self, story: Option<(u32, [f32; 3])>, body: (u32, [f32; 3])) -> bool {
        let far = |a: (u32, [f32; 3]), b: (u32, [f32; 3])| a.0 != b.0 || dist(&a.1, &b.1) > PROGRESS;
        match (self.synced, story) {
            (Some(s), Some(p)) => far(p, s) && far(p, body),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const TO: (u32, [f32; 3]) = (0x3C, [1000.0, 0.0, 0.0]);
    fn at(x: f32, done: Option<bool>) -> Body {
        Body { at: (0x3C, [x, 0.0, 0.0]), pkg: 7, done, held: false }
    }

    #[test]
    fn a_walk_ends_when_the_body_is_there_and_not_before() {
        let mut w = ByBody::new(&at(0.0, Some(false)), 7, 0.0);
        for s in 0..9 {
            assert_eq!(w.look(&at(100.0 * s as f32, Some(false)), TO, 150.0, 10.0 * s as f64), Say::Walks, "however long it takes");
        }
        assert_eq!(w.look(&at(900.0, Some(false)), TO, 150.0, 91.0), Say::Walks, "near, and its region still walks it");
        assert_eq!(w.look(&at(960.0, Some(true)), TO, 150.0, 92.0), Say::Arrived);
        assert_eq!(w.look(&at(960.0, None), TO, 150.0, 92.0), Say::Arrived, "a Sandbox never completes: its place decides");
        assert_ne!(w.look(&at(500.0, Some(true)), TO, 150.0, 92.0), Say::Arrived, "a Travel that ended elsewhere (a load door) is not there");
    }

    #[test]
    fn a_body_that_stands_is_not_waited_for_for_ever() {
        let mut w = ByBody::new(&at(0.0, Some(false)), 7, 0.0);
        assert_eq!(w.look(&at(0.0, Some(false)), TO, 150.0, STANDS - 1.0), Say::Walks);
        assert_eq!(w.look(&at(0.0, Some(false)), TO, 150.0, STANDS), Say::Stuck);
        assert_eq!(ByBody::new(&at(0.0, None), 7, 0.0).look(&at(0.0, None), TO, 150.0, STANDS), Say::Settled, "a sandboxer in its seat");
        assert_eq!(ByBody::new(&at(0.0, None), 7, 0.0).look(&Body { held: true, ..at(0.0, None) }, TO, 150.0, 0.0), Say::Stuck, "held standing");
    }

    #[test]
    fn a_short_look_at_another_package_changes_nothing() {
        let mut w = ByBody::new(&at(0.0, Some(false)), 7, 0.0);
        let other = Body { pkg: 8, ..at(300.0, Some(false)) };
        assert_eq!(w.look(&other, TO, 150.0, 1.0), Say::Walks);
        assert_eq!(w.look(&at(300.0, Some(false)), TO, 150.0, 2.0), Say::Walks);
        assert_eq!(w.look(&other, TO, 150.0, 3.5), Say::Walks, "counted afresh");
        assert_eq!(w.look(&other, TO, 150.0, 6.5), Say::Other);
    }

    #[test]
    fn a_scripts_move_is_told_from_the_bodys_own_steps() {
        let mut w = ByBody::new(&at(0.0, Some(false)), 7, 0.0);
        let body = (0x3C, [400.0, 0.0, 0.0]);
        assert!(!w.moved_by_story(Some((0x3C, [0.0; 3])), body), "nothing was given to the story yet");
        w.synced = Some((0x3C, [396.0, 0.0, 0.0]));
        assert!(!w.moved_by_story(w.synced, body));
        assert!(w.moved_by_story(Some((0x3C, [9000.0, 0.0, 0.0])), body));
        assert!(w.moved_by_story(Some((0x165A3, [396.0, 0.0, 0.0])), body), "another space");
        assert!(!w.moved_by_story(Some((0x165A3, [0.0; 3])), (0x165A3, [4.0, 0.0, 0.0])), "its region took it through a load door, and the story was told");
    }

    /// The region's paces are the story clock's (scenes.rs `package_pace`), byte for byte, and no other activity's kind is touched.
    #[test]
    fn a_regions_pace_is_the_story_clocks() {
        use sk_sim::brain::{travel_kind_at, KIND_TRAVEL, KIND_TRAVEL_FAST_WALK, KIND_TRAVEL_JOG, KIND_TRAVEL_OWN_RUN, KIND_TRAVEL_RUN, KIND_TRAVEL_WALK};
        use sk_sim::sim::{NPC_FAST_WALK, NPC_JOG, NPC_RUN, NPC_WALK};
        for (byte, kind, pace) in [(0, KIND_TRAVEL_WALK, NPC_WALK), (1, KIND_TRAVEL_JOG, NPC_JOG), (2, KIND_TRAVEL_OWN_RUN, NPC_RUN), (3, KIND_TRAVEL_FAST_WALK, NPC_FAST_WALK)] {
            assert_eq!(travel_kind_at(KIND_TRAVEL, byte), kind);
            assert!((pace - crate::papyrus::scenes::package_pace(byte)).abs() < 0.01, "speed byte {byte}: {pace}");
            assert_eq!(travel_kind_at(KIND_TRAVEL_RUN, byte), KIND_TRAVEL_RUN, "a run stays a run");
            assert_eq!(travel_kind_at(3, byte), 3);
            assert_ne!(kind, sk_sim::sim::ENTER_FURNITURE);
        }
    }
}
