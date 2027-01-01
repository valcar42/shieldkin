//! (r1138, 12-29, `SK_DOOR_ONE_USE`, default on; 0: as before) One use of a door the server's sim drives is one change.
//!
//! **What went wrong** (whole leg 06, g12c, batch-1229-2151, door 000E3A79, 22:01:42.70). A player's use of such a door reaches the server
//! twice: as the sim's Activate (a toggle, stamped a few ticks ahead: `Region::input`) and, a frame later, as the state its game now shows
//! (`shieldkin.state chg door ... p`). The once-a-second pass that puts the ledger's doors on the sim (`follow_door_facts`) ran in the
//! 67 ms between the claim's arrival and the Activate's tick: it shut the sim's door from the claim, and the Activate, a toggle, opened it
//! again. Both went to every game, each with a second of panel swing: game #2 was wrong for 2.04 s.
//!
//! **The rule** (docs/re/INTERACTION.md 3.1 and 5, decompiled: `FUN_140198ad0` toggles, and does nothing while the door's Open or Close
//! sequence plays; sk-sim's Activate has it as `DOOR_BUSY_TICKS`, 54 ticks = 0.9 s, its stand-in for each door's own clip length):
//! 1. a ledger change waits while a player's use of that door is still to run: the use carries it out (`Region::follow_door_facts`);
//! 2. a use made before the door's last move was over is nothing, also when that move was the ledger's (which starts no busy time in the
//!    sim, whose source every game's build shares) or the use comes late: the user sees the door finish the move it is in;
//! 3. a game's word that repeats a use already carried out, after someone else has moved the door since, is that game's own panel coming
//!    to rest and no new use: refused, the game put back to the server's value (`echo`).
use sk_sim::sim::DOOR_BUSY_TICKS;
use sk_sim::state::Tick;
use std::collections::BTreeMap;

/// How long after a use its game can still tell the panel coming to rest: NOT from the engine. Measured in the run above: 1.0-1.1 s after
/// the use (22:01:42.704 -> 43.809); three times the busy time leaves room for a slow game.
const ECHO_TICKS: Tick = 3 * DOOR_BUSY_TICKS;

/// `SK_DOOR_ONE_USE` (default on; 0: off).
pub fn on() -> bool {
    // (r1138, 12-29) batch-1229-2151, door 000E3A79: a use counted twice; 0: as before
    std::env::var("SK_DOOR_ONE_USE").map_or(true, |v| v != "0")
}

/// What the region remembers of its driven doors' moves (by form).
pub struct DoorPress {
    pub on: bool,
    /// the ledger's last change of each: when
    ledger: BTreeMap<u32, Tick>,
    /// (player, door): what that player's last use made it, and when
    done: BTreeMap<(u16, u32), (bool, Tick)>,
}

impl Default for DoorPress {
    fn default() -> Self {
        DoorPress { on: on(), ledger: BTreeMap::new(), done: BTreeMap::new() }
    }
}

impl DoorPress {
    /// `door` was moved by the ledger at `now`.
    pub fn by_ledger(&mut self, door: u32, now: Tick) {
        self.ledger.insert(door, now);
    }

    /// `player`'s use of `door` left it `open` at `now`.
    pub fn by_player(&mut self, player: u16, door: u32, open: bool, now: Tick) {
        self.done.insert((player, door), (open, now));
    }

    /// Whether a use of `door` that `player` made at `pressed` (its game's tick) and that would run at `runs` is dropped. `until`: the end
    /// of the door's last use in the sim, which refuses (Busy) what runs before it itself.
    pub fn drops(&mut self, player: u16, door: u32, pressed: Tick, runs: Tick, until: Tick) -> bool {
        if !self.on {
            return false;
        }
        let ledger = self.ledger.get(&door).map_or(0, |t| t + DOOR_BUSY_TICKS);
        let drop = pressed < ledger || (pressed < until && runs >= until);
        if !drop {
            self.done.remove(&(player, door)); // (a new use: what its game says next is about this one)
        }
        drop
    }

    /// Whether `player`'s game saying `door` is `open` at `now`, while the server has it `have`, only repeats its last use (rule 3).
    pub fn echo(&self, player: u16, door: u32, open: bool, have: bool, now: Tick) -> bool {
        self.on && open != have && self.done.get(&(player, door)).is_some_and(|&(o, t)| o == open && now <= t + ECHO_TICKS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_use_before_the_last_move_was_over_is_dropped_and_one_after_it_runs() {
        let mut d = DoorPress { on: true, ledger: BTreeMap::new(), done: BTreeMap::new() };
        d.by_ledger(7, 100);
        assert!(d.drops(1, 7, 104, 104, 0), "4 ticks into the ledger's move (the run's 25285 and 25289)");
        assert!(!d.drops(1, 7, 100 + DOOR_BUSY_TICKS, 154, 0), "the move over");
        assert!(d.drops(1, 7, 210, 300, 254), "pressed during another's use, come late");
        assert!(!d.drops(1, 7, 210, 220, 254), "in time: the sim refuses it (Busy) in every game alike");
        assert!(!d.drops(1, 8, 104, 104, 0), "another door");
        d.on = false;
        assert!(!d.drops(1, 7, 104, 104, 0));
    }

    #[test]
    fn a_games_word_that_repeats_its_done_use_is_an_echo_until_it_uses_the_door_again() {
        let mut d = DoorPress { on: true, ledger: BTreeMap::new(), done: BTreeMap::new() };
        d.by_player(1, 7, false, 100);
        assert!(d.echo(1, 7, false, true, 160), "its panel at rest after someone opened the door");
        assert!(!d.echo(1, 7, false, false, 160), "the server has it so: no difference");
        assert!(!d.echo(2, 7, false, true, 160), "another player's word is its own");
        assert!(!d.echo(1, 7, false, true, 101 + ECHO_TICKS), "too late to be that use's");
        assert!(!d.drops(1, 7, 170, 170, 154));
        assert!(!d.echo(1, 7, false, true, 171), "a new use since");
    }
}
