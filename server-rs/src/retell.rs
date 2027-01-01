//! (r670) A game that loads a save after it joined is told again what a load loses (SK_RETELL_ON_LOAD, default on).
//!
//! The join (main.rs `on_hello`) tells a game the server's state. Most of it the game keeps in its own memory across a load (the
//! puppets, the fights, the vote, the clock, the state pipe's facts: the client re-applies those itself after a load). What it
//! applies to the ENGINE once and does not keep is lost when the game then loads a save: the save's own quest stages, objectives,
//! spells and world states win. Build 422 (batch-1212-0726 leg 14): Freya joined at 07:48:03, was told MQ303 at 5, loaded the seed
//! save at 07:48:07 (MQ303 not started there) and showed MQ303 at 0 for 181 s; the game conforms only quests that run in it
//! (client/src/Quests.cpp: `!Runs(quest)` skipped), so nothing started the quest again. Until build 422 a server freeze made every
//! game reconnect shortly after its load, and the resume's join replay repaired it by accident.
//!
//! The rule: on a game's `loaded` (econ namespace) the server tells that game again, with the join's own messages and order, the
//! kinds a load loses (`LOST_BY_A_LOAD`). Nothing that grants anything once (items, souls) is among them: those come only through
//! the grants ledger's catch-up, which the same `loaded` drives (econ.rs / grants.rs) and which this module does not touch. A
//! modified game that sends `loaded` in a loop gets at most one re-tell per `GAP` seconds (later ones coalesce into one).

use std::collections::BTreeMap;

/// SK_RETELL_ON_LOAD: default on; `0` = before r670 (a `loaded` tells only the player locks).
pub fn on() -> bool {
    std::env::var("SK_RETELL_ON_LOAD").map_or(true, |v| v.trim() != "0")
}

/// (r1125, 12-29) `SK_ALIAS_FILLS_TOLD` (default on; 0: off, as before): a game that joins, resumes or loads a save is told who the story's
/// scripts put in the aliases of the quests that show an objective (story.rs `alias_fill_calls`), so its compass has the marker.
pub fn alias_fills_on() -> bool {
    std::env::var("SK_ALIAS_FILLS_TOLD").map_or(true, |v| v.trim() != "0") // (r1125, 12-29)
}

/// The fewest seconds between two re-tells to one player: a `loaded` inside it is coalesced into one re-tell at its end.
pub const GAP: f64 = 3.0;

/// Why a game is told the server's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    Joined,
    Resumed,
    Loaded,
}

impl Why {
    pub fn word(self) -> &'static str {
        match self {
            Why::Joined => "joined",
            Why::Resumed => "resumed",
            Why::Loaded => "loaded a save",
        }
    }
}

/// The kinds a join tells that a save load in the game loses, in the join's order (the notes' table, out/reports/r670/notes.md).
pub const LOST_BY_A_LOAD: [&str; 6] = ["player locks", "story holds", "quest stages", "objectives", "idempotent grants", "shared world"];

/// What one tell sent, counted for its log line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Told {
    pub holds: usize,
    pub stages: usize,
    pub held_stopped: usize,
    pub objectives: usize,
    pub grants: usize,
    pub shared: usize,
    pub record: usize,
}

impl Told {
    /// The one line per re-tell: `story: #3 loaded a save: told again 212 quest stages, ...`.
    pub fn line(&self, id: u16) -> String {
        format!(
            "story: #{id} loaded a save: told again {} quest stages ({} held stopped not told), {} objectives, {} story holds, {} idempotent grants, {} shared world states, {} story world states (SK_RETELL_ON_LOAD)",
            self.stages, self.held_stopped, self.objectives, self.holds, self.grants, self.shared, self.record
        )
    }
}

/// Per player: when it was last told again, and whether a `loaded` waits for the gap to end.
#[derive(Default)]
pub struct Retell {
    last: BTreeMap<u16, f64>,
    pending: BTreeMap<u16, ()>,
    /// re-tells sent, and `loaded`s coalesced into another one (the stats)
    pub sent: u64,
    pub coalesced: u64,
}

impl Retell {
    /// A game said `loaded` at `now`.
    pub fn ask(&mut self, id: u16) {
        if self.pending.insert(id, ()).is_some() {
            self.coalesced += 1;
        }
    }

    /// The players to tell again now (each at most once per `GAP`), in id order.
    pub fn due(&mut self, now: f64) -> Vec<u16> {
        let ids: Vec<u16> = self.pending.keys().copied().filter(|id| self.last.get(id).is_none_or(|&t| now - t >= GAP)).collect();
        for &id in &ids {
            self.pending.remove(&id);
            self.last.insert(id, now);
        }
        self.sent += ids.len() as u64;
        ids
    }

    /// A player gone for good (not a resume): nothing more is owed to it.
    pub fn forget(&mut self, id: u16) {
        self.pending.remove(&id);
        self.last.remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loaded_is_told_again_in_the_same_pass() {
        let mut r = Retell::default();
        r.ask(3);
        assert_eq!(r.due(100.0), vec![3], "the first load of a player is told again at once");
        assert!(r.due(100.1).is_empty(), "once");
    }

    #[test]
    fn a_loaded_loop_is_bounded_to_one_retell_per_gap() {
        // a modified client sending `loaded` every pass for 10 s (100 passes): at most one re-tell per GAP, the last one still told
        let mut r = Retell::default();
        let mut told = Vec::new();
        for k in 0..100 {
            let t = 50.0 + k as f64 * 0.1;
            r.ask(2);
            told.extend(r.due(t).into_iter().map(|id| (id, t)));
        }
        assert!(told.len() <= (10.0 / GAP) as usize + 1, "bounded: {told:?}");
        for w in told.windows(2) {
            assert!(w[1].1 - w[0].1 >= GAP - 1e-9, "never two inside the gap: {told:?}");
        }
        assert!(r.coalesced > 90, "the rest coalesced: {}", r.coalesced);
    }

    #[test]
    fn a_load_inside_the_gap_is_told_at_its_end_not_dropped() {
        let mut r = Retell::default();
        r.ask(1);
        assert_eq!(r.due(10.0), vec![1]);
        r.ask(1); // a second load 1 s later (a load, then the game's own reload): owed, not lost
        assert!(r.due(11.0).is_empty());
        assert_eq!(r.due(13.0), vec![1], "told at the gap's end");
    }

    #[test]
    fn players_are_independent() {
        let mut r = Retell::default();
        r.ask(1);
        r.ask(3);
        assert_eq!(r.due(0.0), vec![1, 3]);
        r.ask(1);
        r.forget(1);
        assert!(r.due(1.0).is_empty(), "a player gone is owed nothing");
    }

    #[test]
    fn the_gate_reads_zero_as_off() {
        // (read only: no env change in a parallel test run) the default is on
        if std::env::var("SK_RETELL_ON_LOAD").is_err() {
            assert!(on());
        }
    }

    #[test]
    fn the_line_names_every_count() {
        let t = Told { holds: 1, stages: 212, held_stopped: 2, objectives: 30, grants: 4, shared: 5, record: 6 };
        let l = t.line(3);
        assert!(l.starts_with("story: #3 loaded a save: told again 212 quest stages"), "{l}");
        assert_eq!(Why::Loaded.word(), "loaded a save");
    }
}
