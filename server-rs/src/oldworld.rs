//! (r839, 12-18) A game still in the world it had before this server started: nothing of it feeds the story.
//!
//! A server started from a checkpoint's saves (or from an empty new game) is not yet the world of a game that was running before it: the
//! game reconnects by itself, in the old world, and loads the save seconds later. batch-1218-1250/064698a9: fresh server 12:55:57 at
//! MQ101DragonAttack 22; the games rejoined 12:56:07.8 in the last scene's world, the server took Hadvar's place from the host's body,
//! he stood in 0010D966, MQ101DragonAttack 192 was set at 12:56:08.2, and the games loaded the save at 12:56:11. The stage stayed.
//!
//! The server knows both halves by itself:
//! - **its own start** (`start`): from a seed or a new game, with no sign in the campaign that a server ever ran it with a game in its
//!   world (sim.bin, or our mark `MARK`). A restart of the same campaign has one: nothing is held there, whatever its command line says.
//!   A campaign folder put back to an older copy of itself looks the same as a restart; whoever does that says so (`--games-load`).
//! - **the game** (`presented`): a game that reconnects shows the session it had (Hello.resume). One this server never gave is another
//!   server's: that game did not start over since, so its world is older than this server. A game without one was just launched, or left
//!   on purpose: never held.
//!
//! Held until the game says `loaded` (the economy's event: Coop.cpp OnGameLoaded, once in the world after a save's load or a new game),
//! at most `max_s`: then it is taken as it is, with a line. While held, its streams (poses, NPC batches) and its world's reports are
//! dropped, not kept: they tell of a world that is gone, and the loaded world's streams say everything again. One exception: the reports
//! of the last `TAIL_S` before `loaded`. A game is silent through its loading screen for longer than that, so those are the loaded
//! world's own first words (its quest items' census goes out a moment before `loaded`), and they are applied, in order, after it.

use std::collections::{BTreeMap, VecDeque};

/// The campaign's file that says a server has had a game in its world (written once, when the rule is on): a later start is a restart.
pub const MARK: &str = "world_live.txt";
/// The reports this close before `loaded` are the loaded world's (no loading screen is this short).
pub const TAIL_S: f64 = 1.0;
/// At most this many are kept for it (a flood keeps the newest).
const TAIL_MAX: usize = 256;

/// The switch `SK_OLD_WORLD_HELD` (r839, 12-18; on since batch 452, =0 off: a rejoined game's old world is read as before). Proven in
/// game: batch-1218-1439/91c0f5d1, nav-helgen-party-gate then nav-helgen-shut-exits in one launch, both PASS, all three games held.
pub fn on() -> bool {
    std::env::var("SK_OLD_WORLD_HELD").map_or(true, |v| v.trim() != "0")
}

/// How long a game is held at most, in seconds (r839, 12-18: `SK_OLD_WORLD_MAX_S`, default 120: the gym asks for a load up to three times, 30 s apart).
pub fn max_s() -> f64 {
    std::env::var("SK_OLD_WORLD_MAX_S").ok().and_then(|v| v.parse().ok()).filter(|v: &f64| *v > 0.0).unwrap_or(120.0)
}

/// Is this server's start one whose world no running game has yet? `lived`: the campaign shows a server had a game in its world.
pub fn fresh_start(seeded: bool, new_game: bool, lived: bool, told: bool) -> bool {
    told || ((seeded || new_game) && !lived)
}

/// Is this mod event a report of the game's world (held), rather than its connection's, its player's own records' or a vote's?
pub fn of_the_world(ns: &str, name: &str) -> bool {
    match ns {
        "shieldkin.state" => matches!(name, "chg" | "reset"),
        "shieldkin.coop" => matches!(name, "hit" | "kill" | "down" | "hold"),
        "shieldkin.sim" => name == "in",
        "shieldkin.npc" => name == "release",
        "shieldkin.delivery" => name == "ran",
        "shieldkin.world" | "shieldkin.death" | "shieldkin.seat" | "shieldkin.fight" | "shieldkin.foe" | "shieldkin.gift" | "shieldkin.claim" | "shieldkin.arb" | "shieldkin.dlg"
        | "shieldkin.objectives" | "shieldkin.use" | "shieldkin.player" | "shieldkin.qitem" | "shieldkin.voice" => true,
        _ => false,
    }
}

struct Held {
    since: f64,
    token: u64,
    poses: u64,
    batches: u64,
    reports: BTreeMap<String, u64>,
    tail: VecDeque<(f64, String, Vec<u8>)>,
}

impl Held {
    fn dropped(&self) -> String {
        let r: Vec<String> = self.reports.iter().filter(|(_, n)| **n > 0).map(|(k, n)| format!("{k} {n}")).collect();
        format!("dropped {} poses, {} NPC batches, reports: {}", self.poses, self.batches, if r.is_empty() { "none".into() } else { r.join(", ") })
    }
}

pub struct OldWorld {
    start: bool,
    max_s: f64,
    /// the sessions this server gave, and whether the game's world was still an old one
    given: BTreeMap<u64, bool>,
    held: BTreeMap<u16, Held>,
}

impl OldWorld {
    pub fn new(start: bool, max_s: f64) -> Self {
        OldWorld { start, max_s, given: BTreeMap::new(), held: BTreeMap::new() }
    }

    /// A game joined as a new player (not a resume: that keeps its id, and what is held). `presented`: the session it showed (0: none).
    pub fn joined(&mut self, id: u16, name: &str, presented: u64, token: u64, now: f64) -> Option<String> {
        if !self.start {
            return None;
        }
        let old = presented != 0 && self.given.get(&presented).copied().unwrap_or(true);
        self.given.insert(token, old);
        if !old {
            return None;
        }
        self.held.insert(id, Held { since: now, token, poses: 0, batches: 0, reports: BTreeMap::new(), tail: VecDeque::new() });
        Some(format!(
            "old world: {name} (#{id}) came back with a session this server never gave: its world is older than this start. Nothing of it feeds the story until it says loaded (at most {:.0} s; SK_OLD_WORLD_HELD)",
            self.max_s
        ))
    }

    pub fn holds(&self, id: u16) -> bool {
        self.held.contains_key(&id)
    }

    /// A pose (`batch` false) or an NPC batch of game `id`: true when dropped.
    pub fn drop_stream(&mut self, id: u16, batch: bool) -> bool {
        let Some(h) = self.held.get_mut(&id) else { return false };
        *if batch { &mut h.batches } else { &mut h.poses } += 1;
        true
    }

    /// A report of game `id`'s world, the message as it came: true when held back.
    pub fn hold_report(&mut self, id: u16, what: &str, bytes: &[u8], now: f64) -> bool {
        let Some(h) = self.held.get_mut(&id) else { return false };
        *h.reports.entry(what.to_string()).or_default() += 1;
        while h.tail.len() >= TAIL_MAX || h.tail.front().is_some_and(|t| now - t.0 > TAIL_S) {
            h.tail.pop_front();
        }
        h.tail.push_back((now, what.to_string(), bytes.to_vec()));
        true
    }

    /// Game `id` said `loaded`: the line, and the loaded world's own first reports, to be applied now in order.
    pub fn loaded(&mut self, id: u16, now: f64) -> Option<(String, Vec<Vec<u8>>)> {
        let mut h = self.held.remove(&id)?;
        self.given.insert(h.token, false);
        let mut apply = Vec::new();
        for (t, what, bytes) in std::mem::take(&mut h.tail) {
            if now - t <= TAIL_S {
                if let Some(n) = h.reports.get_mut(&what) {
                    *n -= 1;
                }
                apply.push(bytes);
            }
        }
        Some((format!("old world: #{id} has loaded its save after {:.1} s: taken from now ({}; its last {TAIL_S:.0} s of reports applied: {})", now - h.since, h.dropped(), apply.len()), apply))
    }

    /// The games held for `max_s` without a load: taken as they are, said once each.
    pub fn expire(&mut self, now: f64) -> Vec<String> {
        let due: Vec<u16> = self.held.iter().filter(|(_, h)| now - h.since >= self.max_s).map(|(&id, _)| id).collect();
        due.into_iter()
            .map(|id| {
                let h = self.held.remove(&id).expect("due");
                self.given.insert(h.token, false);
                format!("old world: #{id} said no loaded in {:.0} s: its world is taken as it is ({}; SK_OLD_WORLD_MAX_S)", now - h.since, h.dropped())
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runs_window_is_held_and_the_loaded_world_is_taken() {
        // (batch-1218-1250: started 12:55:57; Clara rejoined +10.96 s as #2, his old session; loaded the save from +14 s)
        let mut w = OldWorld::new(fresh_start(true, false, false, false), 120.0);
        let l = w.joined(2, "Clara", 0xA11CE, 0xB0B, 10.96).expect("held");
        assert!(l.contains("Clara (#2)") && w.holds(2));
        assert!(w.drop_stream(2, false) && w.drop_stream(2, true), "Hadvar's place at +11.2 s is not taken");
        assert!(w.hold_report(2, "shieldkin.qitem inv", b"old census", 11.0));
        assert!(w.hold_report(2, "shieldkin.qitem inv", b"new census", 28.9));
        let (line, apply) = w.loaded(2, 29.0).unwrap();
        assert_eq!(apply, vec![b"new census".to_vec()], "the old world's census is dropped, the loaded world's applied");
        assert!(line.contains("1 poses, 1 NPC batches, reports: shieldkin.qitem inv 1;"), "{line}");
        assert!(!w.holds(2) && !w.drop_stream(2, false) && !w.hold_report(2, "x", b"", 30.0));
        assert!(w.loaded(2, 40.0).is_none(), "a later load: nothing to say");
    }

    #[test]
    fn a_restart_of_the_same_campaign_holds_no_one() {
        assert!(!fresh_start(true, false, true, false), "restart-server.sh passes --seed-saves too: the campaign has lived");
        assert!(!fresh_start(false, true, true, false) && !fresh_start(false, false, false, false));
        assert!(fresh_start(false, false, true, true), "--games-load: a campaign put back to an older copy");
        let mut w = OldWorld::new(false, 120.0);
        assert!(w.joined(1, "Clara", 0xA11CE, 7, 1.0).is_none() && !w.holds(1));
    }

    #[test]
    fn a_late_joiner_is_taken_at_once_and_a_held_mate_changes_nothing_for_it() {
        let mut w = OldWorld::new(true, 120.0);
        assert!(w.joined(1, "Bjorn", 99, 5, 1.0).is_some());
        assert!(w.joined(2, "Late", 0, 6, 2.0).is_none(), "just launched: no session to show");
        assert!(!w.drop_stream(2, false) && w.drop_stream(1, false));
        // a game this server had, back after its grace ran out: its world is this server's
        assert!(w.joined(3, "Late", 6, 7, 300.0).is_none());
        // ... and one that was still held then is held again
        assert!(w.joined(4, "Bjorn", 5, 8, 100.0).is_some());
        w.loaded(4, 101.0);
        assert!(w.joined(5, "Bjorn", 8, 9, 200.0).is_none(), "it has loaded since");
    }

    #[test]
    fn the_wait_is_bounded() {
        let mut w = OldWorld::new(true, 120.0);
        w.joined(1, "Bjorn", 99, 5, 1.0);
        assert!(w.expire(120.9).is_empty() && w.holds(1));
        let l = w.expire(121.0);
        assert!(l.len() == 1 && l[0].contains("taken as it is") && !w.holds(1));
        assert!(w.joined(2, "Bjorn", 5, 6, 130.0).is_none(), "not held a second time");
    }

    #[test]
    fn the_worlds_reports_and_not_the_connections_own() {
        for (ns, name) in [("shieldkin.state", "chg"), ("shieldkin.world", "SetOpen"), ("shieldkin.coop", "kill"), ("shieldkin.qitem", "inv"), ("shieldkin.dlg", "talk"), ("shieldkin.use", "press")] {
            assert!(of_the_world(ns, name), "{ns} {name}");
        }
        for (ns, name) in [("shieldkin.econ", "loaded"), ("shieldkin.coop", "hello"), ("shieldkin.coop", "up"), ("shieldkin.state", "ack"), ("shieldkin.sim", "hello"), ("shieldkin.grants", "ready"), ("shieldkin.vote", "ballot")] {
            assert!(!of_the_world(ns, name), "{ns} {name}");
        }
    }
}
