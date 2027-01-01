//! (r554) The new game's opening: MQ101 stage 0's commands, sent to every game when the server runs MQ101's start itself.
//!
//! r444 (dc9ca478) made the server start the Start Game Enabled quests and MQ101's stage 0 at the first join of a `--new-game`
//! campaign, and threw every engine command of that run away ("each game's new game ran them"). With HostPuppet on (really on since
//! r516, 862149d0) no game runs MQ101's stage fragments any more: a guest drops every stage fragment and the host a server quest's
//! (client PuppetRules.h `DropFragment`). So QF_MQ101_0003372B.Fragment_2, whose player move opens the loading screen, ran nowhere
//! and every new game stayed at the main menu (r553, build 408, 6 of 6 launches).
//!
//! The rule, by the command's VM thread root (sk-papyrus model.rs `Root`), over the two parts of `Story::start_new_game_parts`:
//! - the Start Game Enabled quests' starts: none sent. Every game's engine starts those quests at its own new game, puppets
//!   included, and their event handlers are not idempotent (OnInit's `LeveledItem.AddForm` would add each entry twice). (Their
//!   stage fragments' commands are dropped too, as since r444: out of this change's scope; see the r554 notes.)
//! - MQ101's start and its stage 0: sent, but for the calls rooted in a script's event (RootKind::Script: an alias's OnInit, run by
//!   every game's engine when its new game starts MQ101). Kept: the stage fragments' (QF_, which the puppets drop) and the server's
//!   own (ShieldKin.SetVar mirrors, idempotent).
//!
//! When: at each game's join. A game still at the main menu holds the server's commands until its own new game starts (client
//! Quests.cpp `OnCommand` queues them unconditionally; `Update` returns at once while `!g_inGame`, set by `OnGameStarted` from the
//! main menu's New Game handler, Plugin.cpp `newgame::Thunk`), which is the 379cc960 guests' "command backlog: 726 queued". There is
//! no "game started" message on the wire to wait for. Exactly once per game (its player id: a resume keeps it, a relaunched game is
//! a new id and a new new game), and only while the campaign is still at the opening's stages (the ledger's MQ101 stage is one the
//! opening reached): a game that joins later loads into a story that has moved on, and the opening would put it back in the cart.
//!
//! Every game gets them, the world host included whatever its puppet mode: a puppet host has dropped Fragment_2; an engine host ran
//! it and gets its commands too, as every game did in the working reference (379cc960: "MQ101 0 ran: 20 commands" to all).
//! Switch: SK_NEW_GAME_OPENING=0 (the commands thrown away, as r444..r553).

use crate::papyrus::model::RootKind;
use crate::story::{Call, Outcome};
use std::collections::BTreeSet;

/// SK_NEW_GAME_OPENING (default on): the server sends MQ101 stage 0's commands to every game of a new game.
pub fn on() -> bool {
    std::env::var("SK_NEW_GAME_OPENING").map_or(true, |v| v != "0")
}

/// Is one of MQ101's start's calls sent to the games? (its root is not a script's event every engine runs itself)
pub fn sent(c: &Call) -> bool {
    c.root.kind() != RootKind::Script
}

#[derive(Default, Clone)]
pub struct Opening {
    /// the calls sent, in order
    pub calls: Vec<Call>,
    /// MQ101's stages the opening reached (0 and what its fragment set)
    pub stages: BTreeSet<u16>,
    /// the games (player ids) sent them
    pub got: BTreeSet<u16>,
    /// how many of the start's calls were not sent (the Start Game Enabled quests' and MQ101's script events)
    pub dropped: usize,
}

impl Opening {
    /// From `Story::start_new_game_parts`'s two outcomes; the outcomes keep their stages and events, their calls are taken.
    pub fn new(starts: &mut Outcome, mq101: &mut Outcome, quest: u32) -> Opening {
        let mut o = Opening { dropped: starts.calls.len(), ..Default::default() };
        starts.calls.clear();
        for c in std::mem::take(&mut mq101.calls) {
            if sent(&c) {
                o.calls.push(c);
            } else {
                o.dropped += 1;
            }
        }
        o.stages.insert(0);
        o.stages.extend(mq101.stages.iter().filter(|&&(q, _)| q == quest).map(|&(_, s)| s));
        o
    }

    /// Is game `id` due the opening now? Not sent it yet, and MQ101's ledger stage (None: not in the ledger) is still one of the
    /// opening's. Marks it sent when due.
    pub fn take(&mut self, id: u16, mq101_stage: Option<u16>) -> bool {
        if self.calls.is_empty() || self.got.contains(&id) || mq101_stage.is_some_and(|s| !self.stages.contains(&s)) {
            return false;
        }
        self.got.insert(id);
        true
    }
}

/// (r1121, 12-29) `SK_RIDE_WAITS_CREATION` (default off until played; =1 on): MQ101's cart ride does not start while a player of the new
/// game is still making a character (`RideWait`). Probe-r891-idle-marker (458, 459, 460b) and leg 00 (454): MQ101 15 came 4 s after the
/// first game was in the world, before ANY player's race menu had closed; a person takes minutes there and missed the ride.
pub fn ride_waits_on() -> bool {
    std::env::var("SK_RIDE_WAITS_CREATION").is_ok_and(|v| v.trim() == "1")
}

/// MQ101Scene1, whose phases carry the opening, and its "Wait for cell to load" phase (it ends on MQ101 12; 2 s later comes 15, on which
/// the carts set off). The ride is held there, where the scene waits anyway: everyone is seated, nobody has spoken, the horses stand.
pub const RIDE_SCENE: u32 = 0x000B_ECD4;
pub const RIDE_PHASE: i32 = 1;
/// Where the ride is: Tamriel. A game at the main menu reports none, or the menu's own cell.
pub const RIDE_SPACE: u32 = 0x0000_003C;
/// Once one player is ready, the others have this long (seconds).
pub const RIDE_WAIT_S: f64 = 300.0;
/// With nobody ready, the ride is held at most this long from the first player in the world: a game that never says how its character
/// looks (it was not connected when New Game was pressed: no race menu before the story) is not held for good.
pub const RIDE_WAIT_NOBODY_S: f64 = 900.0;

/// One player of the new game, as the server knows them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rider {
    pub id: u16,
    /// its pose is in a world, not the main menu's
    pub in_world: bool,
    /// its game said how its character looks (kAppearance: sent when character creation closes, client Plugin.cpp)
    pub made: bool,
}

/// The party's one wait before the ride. One story and one ride clock drive every private cart (owncarts.rs), so the rides start together.
/// Over for good once the ride is let go: a player who comes later is treated as before.
#[derive(Default, Clone, Debug)]
pub struct RideWait {
    over: bool,
    world_at: Option<f64>,
    ready_at: Option<f64>,
    said: Vec<u16>,
}

impl RideWait {
    /// `party`: the joined players that were sent the opening. -> (is the ride held, a line for the log when something changed)
    pub fn step(&mut self, now: f64, party: &[Rider]) -> (bool, Option<String>) {
        if self.over || party.is_empty() {
            return (false, None);
        }
        if party.iter().any(|r| r.in_world || r.made) {
            self.world_at.get_or_insert(now);
        }
        let ready = party.iter().filter(|r| r.made).count();
        if ready == 0 {
            self.ready_at = None; // (the one who was ready left: nobody waits for the others now)
        } else {
            self.ready_at.get_or_insert(now);
        }
        let waiting: Vec<u16> = party.iter().filter(|r| !r.made).map(|r| r.id).collect();
        let names = |v: &[u16]| v.iter().map(|i| format!("#{i}")).collect::<Vec<_>>().join(" ");
        if waiting.is_empty() {
            self.over = true;
            return (false, Some(format!("ride: every player's character is made ({ready}): the ride may start (SK_RIDE_WAITS_CREATION)")));
        }
        let late = |at: Option<f64>, most: f64| at.is_some_and(|t| now - t >= most);
        if late(self.ready_at, RIDE_WAIT_S) || late(self.world_at, RIDE_WAIT_NOBODY_S) {
            self.over = true;
            return (false, Some(format!("ride: the wait reached its bound: the ride may start without {} (SK_RIDE_WAITS_CREATION)", names(&waiting))));
        }
        if waiting == self.said {
            return (true, None);
        }
        let line = format!("ride: held, {} still making a character ({ready} ready; SK_RIDE_WAITS_CREATION)", names(&waiting));
        self.said = waiting;
        (true, Some(line))
    }
}

#[cfg(test)]
mod ride_wait_tests {
    use super::*;

    fn r(id: u16, in_world: bool, made: bool) -> Rider {
        Rider { id, in_world, made }
    }

    #[test]
    fn r1121_the_ride_waits_for_every_character_and_starts_once() {
        let mut w = RideWait::default();
        let (held, line) = w.step(0.0, &[r(1, true, false), r(2, false, false)]);
        assert!(held && line.unwrap().contains("#1 #2"));
        assert_eq!(w.step(1.0, &[r(1, true, false), r(2, false, false)]), (true, None), "said once");
        assert!(w.step(10.0, &[r(1, true, true), r(2, true, false)]).0, "one is ready, the other is not");
        assert!(w.step(200.0, &[r(1, true, true), r(2, true, false), r(3, true, false)]).0, "minutes in the menu; a third came meanwhile");
        let (held, line) = w.step(250.0, &[r(1, true, true), r(2, true, true), r(3, true, true)]);
        assert!(!held && line.unwrap().contains("every player's character is made (3)"));
        assert_eq!(w.step(251.0, &[r(1, true, true), r(4, true, false)]), (false, None), "a later player holds nothing");
    }

    #[test]
    fn r1121_the_ride_never_waits_past_its_bounds() {
        // one ready, one that never is: 300 s from the first ready, not from the join
        let mut w = RideWait::default();
        assert!(w.step(0.0, &[r(1, true, false), r(2, true, false)]).0);
        assert!(w.step(400.0, &[r(1, true, true), r(2, true, false)]).0);
        assert!(w.step(699.0, &[r(1, true, true), r(2, true, false)]).0);
        let (held, line) = w.step(700.0, &[r(1, true, true), r(2, true, false)]);
        assert!(!held && line.unwrap().contains("without #2"));
        // nobody ever says a character: 900 s from the first in the world; time at the main menu is not counted
        let mut w = RideWait::default();
        assert!(w.step(0.0, &[r(1, false, false)]).0);
        assert!(w.step(2000.0, &[r(1, true, false)]).0);
        assert!(w.step(2899.0, &[r(1, true, false)]).0);
        assert!(!w.step(2900.0, &[r(1, true, false)]).0);
    }

    #[test]
    fn r1121_one_who_leaves_is_not_waited_for() {
        let mut w = RideWait::default();
        assert!(w.step(0.0, &[r(1, true, true), r(2, true, false)]).0);
        assert!(!w.step(5.0, &[r(1, true, true)]).0, "#2 left: the ride starts");
        // the ready one left: the bound runs again from the next ready
        let mut w = RideWait::default();
        assert!(w.step(0.0, &[r(1, true, true), r(2, true, false)]).0);
        assert!(w.step(290.0, &[r(2, true, false)]).0);
        assert!(w.step(301.0, &[r(2, true, false)]).0);
        assert_eq!(w.step(302.0, &[]), (false, None), "nobody: nothing to hold, and the wait is not over");
        assert!(w.step(303.0, &[r(3, true, false)]).0);
    }
}
