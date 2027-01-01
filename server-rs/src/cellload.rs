//! The cells the party's games have loaded, as the server reckons them from the players' poses (mq-run round 23): each game loads the
//! exterior grid cells within `GRID_RADIUS` of its player's cell (uGridsToLoad 5, the engine's default: a 5 x 5 block), or the whole
//! interior cell its player is in. A cell that no game had loaded and one now has is *loaded*: its references hear `OnCellLoad` on
//! the server (story.rs `cell_loaded`, sk-papyrus host.rs `cell_load`), once, the first player's arrival being the party's, as the
//! trigger volumes count any player as the story's player. When the last game holding a cell leaves it, it unloads, and loads again
//! (with its event again) the next time one comes: the engine's own rule for a reference's OnCellLoad.
//!
//! What it sets on the path: MQ101 12 (MQ101StartingCellLoadRegisterScript on the lead horses' aliases 114 and 115 counts the cells
//! in: `RegisterStartingCellLoad`), which ends MQ101Scene1 000BECD4's "Wait for cell to load" phase. Before, the host's engine sent 12
//! and the server, refusing it (--story-server-only), held the cart scene for good.
//!
//! **The race with the story (round 24, batch-1123-1946 leg 0).** A game's pose can reach the server before its stage report: in the
//! new game the cells around the cart loaded on the server (`cell 0000003C (3,-23) loaded (#1 first)`) before `MQ101 0 first reached
//! by #1's report`, so the lead horses' aliases were empty when the load was heard and MQ101 12 never came; in the game's own engine the
//! quest had started first (a new game starts MQ101, then loads the world). So each load is remembered for `RACE_S` with the references
//! that heard it (`heard`), and a reference that comes into a running quest's hearing within that time, its cell still held, hears that
//! same load then (`recent`; main.rs `tick_story`): once per reference per load, never a second time.
use std::collections::{BTreeMap, BTreeSet};

/// (r888, docs/design/object-scripts.md section 4) The `shieldkin.setup runs <0|1>` message (client Quests.cpp, SetupRules.h): whether this
/// server runs every placed reference's cell setup (OnLoad, OnCellAttach, OnCellLoad: sk-papyrus host.rs `cell_load_except`) for the party.
pub const SETUP_NS: &str = "shieldkin.setup";
pub const SETUP_RUNS: &str = "runs";

/// (r888) `SK_SETUP_SERVER_RUN` (default on; `0`: off, every game runs its own copy as before): the server tells each game it runs the cell
/// setup, so a game drops its own copy (client [Experimental] OwnSetupScriptsStop).
pub fn setup_server_run_on() -> bool {
    std::env::var("SK_SETUP_SERVER_RUN").map_or(true, |v| v.trim() != "0")
}

/// (r888) What a game is told at its join: the server runs the cell setup only with the story loaded, its cell loads on (`--no-cell-loads`
/// off), a reference's own OnLoad/OnCellAttach sent (`SK_REF_ONLOAD`) and the switch on.
pub fn setup_runs(story: bool, cell_loads: bool) -> bool {
    story && cell_loads && sk_papyrus::host::ref_onload_on() && setup_server_run_on()
}

/// How long after a cell's load a reference that came into a quest's hearing still hears it (s): the gap between a game's pose and
/// its stage report (the report waits up to 3 s for the server's own rule, then the network).
pub const RACE_S: f64 = 10.0;

/// uGridsToLoad 5 (Skyrim.ini's default, SkyrimVR's too): the cells within 2 of the player's on each axis are loaded.
pub const GRID_RADIUS: i32 = 2;
/// An exterior grid cell's side in units (sk-papyrus host.rs GRID).
pub const GRID: f32 = sk_papyrus::host::GRID;

/// A loaded cell: (worldspace, Some(grid x, y)) for an exterior, (interior cell, None) for an interior.
pub type Cell = (u32, Option<(i32, i32)>);

#[derive(Default, Clone, Debug)]
pub struct Loaded {
    by_player: BTreeMap<u32, BTreeSet<Cell>>,
    /// each player's last centre: (space, grid) -- a pose in the same cell changes nothing
    centre: BTreeMap<u32, Cell>,
    /// the loads of the last `RACE_S`: when, and the references that heard each
    recent: BTreeMap<Cell, (f64, BTreeSet<sk_papyrus::vm::Handle>)>,
    /// the loads older than `RACE_S` whose cell a game still holds, with the references that heard each (`rearm` hears them again)
    past: BTreeMap<Cell, BTreeSet<sk_papyrus::vm::Handle>>,
    /// cells the last game holding them left, not yet taken (`take_unloaded`: their aliases hear the unload, host.rs `cell_unload`)
    unloaded: Vec<Cell>,
    /// (r661) the last recent load `due` handed out: the next pass's slice starts after it (the recent loads' order, wrapping)
    cursor: Option<Cell>,
}

/// (r661) How many recent loads one pass hears again (`Loaded::due`): the late hearing's work per pass is bounded by this, whatever the
/// number of loaded cells. Gym batch-1212-0208 leg 14's start: the party split over two worldspaces held ~50 recent loads, every pass
/// heard all of them again (`story_cell_loads` 2.9-4.6 s a pass, six passes back to back) and every game timed the server out (ENet's
/// 3 s minimum) and came back on a new connection. Over 59 gym runs `story_cell_loads` was the largest part of 121 of the 124 passes
/// over 3 s. `SK_REHEAR_CELLS=N` sets it; `0` hears every recent load every pass (the old rule, exactly).
pub const REHEAR_PER_PASS: usize = 2;

/// `REHEAR_PER_PASS`, or `SK_REHEAR_CELLS` (0: no bound, the old rule). Read once per process.
pub fn rehear_per_pass() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("SK_REHEAR_CELLS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(REHEAR_PER_PASS))
}

/// The cells a game holds with its player at `pos` in `space` (`interior`: `space` is an interior cell).
pub fn around(space: u32, pos: [f32; 3], interior: bool) -> Vec<Cell> {
    if interior {
        return vec![(space, None)];
    }
    let (gx, gy) = ((pos[0] / GRID).floor() as i32, (pos[1] / GRID).floor() as i32);
    let mut v = Vec::new();
    for dx in -GRID_RADIUS..=GRID_RADIUS {
        for dy in -GRID_RADIUS..=GRID_RADIUS {
            v.push((space, Some((gx + dx, gy + dy))));
        }
    }
    v
}

impl Loaded {
    /// Player `who` is at `pos` in `space`: the cells that this made loaded (no other game held them), in grid order.
    pub fn update(&mut self, who: u32, space: u32, pos: [f32; 3], interior: bool) -> Vec<Cell> {
        let centre = if interior { (space, None) } else { (space, Some(((pos[0] / GRID).floor() as i32, (pos[1] / GRID).floor() as i32))) };
        if self.centre.get(&who) == Some(&centre) {
            return Vec::new();
        }
        self.centre.insert(who, centre);
        let now: BTreeSet<Cell> = around(space, pos, interior).into_iter().collect();
        let held_by_others = |c: &Cell, me: u32, m: &BTreeMap<u32, BTreeSet<Cell>>| m.iter().any(|(&p, s)| p != me && s.contains(c));
        let was = self.by_player.get(&who).cloned().unwrap_or_default();
        let new: Vec<Cell> = now.iter().filter(|c| !was.contains(c) && !held_by_others(c, who, &self.by_player)).copied().collect();
        let gone: Vec<Cell> = was.iter().filter(|c| !now.contains(c) && !held_by_others(c, who, &self.by_player)).copied().collect();
        self.unloaded.extend(gone);
        self.by_player.insert(who, now);
        new
    }

    /// Player `who` left (its game is gone): the cells only it held unload.
    pub fn remove(&mut self, who: u32) {
        if let Some(was) = self.by_player.remove(&who) {
            let gone: Vec<Cell> = was.into_iter().filter(|c| !self.is_loaded(c)).collect();
            self.unloaded.extend(gone);
        }
        self.centre.remove(&who);
    }

    /// The cells that unloaded since the last call (no game holds them now), in the order they went.
    pub fn take_unloaded(&mut self) -> Vec<Cell> {
        let v = std::mem::take(&mut self.unloaded);
        v.into_iter().filter(|c| !self.is_loaded(c)).collect()
    }

    /// Whether any game holds `c`.
    pub fn is_loaded(&self, c: &Cell) -> bool {
        self.by_player.values().any(|s| s.contains(c))
    }

    /// The listeners (a reference's scripts, its aliases) that heard `c`'s load (a new load at `now` starts an empty list).
    pub fn heard(&mut self, c: Cell, now: f64, fresh: bool) -> &mut BTreeSet<sk_papyrus::vm::Handle> {
        if fresh {
            self.past.remove(&c);
        }
        let e = self.recent.entry(c).or_insert((now, BTreeSet::new()));
        if fresh {
            *e = (now, BTreeSet::new());
        }
        &mut e.1
    }

    /// The loads of the last `RACE_S` whose cell a game still holds (older ones and unloaded cells forgotten): heard again each story
    /// tick, by the references that came into a quest's hearing since.
    pub fn recent(&mut self, now: f64) -> Vec<Cell> {
        let held: Vec<Cell> = self.recent.keys().chain(self.past.keys()).copied().filter(|c| self.is_loaded(c)).collect();
        let old: Vec<Cell> = self.recent.iter().filter(|(c, (t, _))| now - *t > RACE_S && held.contains(c)).map(|(c, _)| *c).collect();
        for c in old {
            if let Some((_, h)) = self.recent.remove(&c) {
                self.past.insert(c, h);
            }
        }
        self.recent.retain(|c, _| held.contains(c));
        self.past.retain(|c, _| held.contains(c));
        self.recent.keys().copied().collect()
    }

    /// (r661) The recent loads this pass hears again: `recent(now)`'s, at most `per_pass` of them (0: all, the old rule), taking turns
    /// in the loads' order from after the last one handed out, so every recent load is heard again within ceil(n / per_pass) passes.
    /// A function of the loads and the passes alone (no clock reading of its own): a replay hears the same loads at the same passes.
    pub fn due(&mut self, now: f64, per_pass: usize) -> Vec<Cell> {
        let all = self.recent(now);
        if per_pass == 0 || all.len() <= per_pass {
            self.cursor = all.last().copied();
            return all;
        }
        let start = self.cursor.map_or(0, |c| all.iter().position(|x| *x > c).unwrap_or(0));
        let out: Vec<Cell> = (0..per_pass).map(|i| all[(start + i) % all.len()]).collect();
        self.cursor = out.last().copied();
        out
    }

    /// Every load whose cell a game still holds is heard again from `now` for `RACE_S` by the references that did not hear it (each
    /// keeps its list: never twice for one). The leg replay's new game (legreplay.rs): its poses start at the recording's 0, the run's
    /// MQ101 start comes later as a report, so the join's load was heard before MQ101 10 filled the lead horses' aliases; in the
    /// engine the new game starts MQ101 before the world loads. -> how many loads were re-armed.
    pub fn rearm(&mut self, now: f64) -> usize {
        let held: Vec<Cell> = self.past.keys().chain(self.recent.keys()).copied().filter(|c| self.is_loaded(c)).collect();
        for c in &held {
            let h = self.past.remove(c).or_else(|| self.recent.remove(c).map(|(_, h)| h)).unwrap_or_default();
            self.recent.insert(*c, (now, h));
        }
        held.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (r888) A game is told the server runs the cell setup only when it does: the story loaded and its cell loads on (the switches'
    /// env reads are the process's; with neither set both are on).
    #[test]
    fn r888_a_game_is_told_the_server_runs_the_cell_setup_only_with_the_story_and_its_cell_loads() {
        if std::env::var("SK_SETUP_SERVER_RUN").is_ok() || std::env::var("SK_REF_ONLOAD").is_ok() {
            return;
        }
        assert!(setup_runs(true, true));
        assert!(!setup_runs(false, true), "no story: each game its own");
        assert!(!setup_runs(true, false), "--no-cell-loads: the server hears no load");
        assert_eq!((SETUP_NS, SETUP_RUNS), ("shieldkin.setup", "runs"), "client Quests.cpp OnWorldEvent reads these");
    }

    /// (r661) Leg 14's start (gym batch-1212-0208): the party split over two worldspaces, 50 recent loads. One pass hears at most
    /// `rehear_per_pass()` of them again (`SK_REHEAR_CELLS=0`, the old rule: all 50, and this fails), every one within its turns, each
    /// once a round, the same slices for the same passes (a replay's), and the old rule's when it is asked for.
    #[test]
    fn a_pass_hears_again_at_most_its_bound_of_the_recent_loads_and_every_one_takes_its_turn() {
        let mut runs: Vec<Vec<Vec<Cell>>> = Vec::new();
        for _ in 0..2 {
            let mut l = Loaded::default();
            for (who, space) in [(1, 0x0004_6033u32), (2, 0x3C), (3, 0x0004_6033)] {
                for c in l.update(who, space, [29184.0, 2672.0, -16.0], false) {
                    l.heard(c, 0.0, true);
                }
            }
            let all = l.recent(0.1);
            assert_eq!(all.len(), 50, "two spaces' 5 x 5 blocks");
            let k = rehear_per_pass();
            let mut passes = Vec::new();
            let mut seen: BTreeMap<Cell, usize> = BTreeMap::new();
            for i in 0..all.len().div_ceil(k.max(1)) {
                let due = l.due(0.1 + i as f64 * 0.02, k);
                assert!(!due.is_empty() && due.len() <= REHEAR_PER_PASS, "pass {i}: {} recent loads heard again (bound {REHEAR_PER_PASS})", due.len());
                for c in &due {
                    *seen.entry(*c).or_default() += 1;
                }
                passes.push(due);
            }
            assert_eq!(seen.len(), 50, "every recent load took its turn");
            assert!(seen.values().all(|&n| n == 1), "each once a round: {seen:?}");
            assert_eq!(l.due(1.5, 0).len(), 50, "0: the old rule, every recent load every pass");
            assert!(l.due(RACE_S + 1.0, k).is_empty(), "past the window: none");
            runs.push(passes);
        }
        assert_eq!(runs[0], runs[1], "the same passes hear the same loads");
    }

    #[test]
    fn a_rearmed_load_is_heard_again_after_its_window_by_whom_did_not_hear_it() {
        let mut l = Loaded::default();
        let all = l.update(1, 0x3C, [100.0, 100.0, 0.0], false);
        for &x in &all {
            l.heard(x, 0.0, true); // (as the server and the replay do for each new load)
        }
        let c = all[0];
        l.heard(c, 0.0, false).insert(sk_papyrus::vm::Handle::form(7));
        assert!(l.recent(5.0).contains(&c));
        assert!(l.recent(RACE_S + 1.0).is_empty(), "past its window: no longer heard late (the old rule, and the new without a rearm)");
        assert_eq!(l.rearm(60.0), 25, "the 25 held cells' loads are heard again from 60 s");
        assert!(l.recent(61.0).contains(&c));
        assert!(l.heard(c, 61.0, false).contains(&sk_papyrus::vm::Handle::form(7)), "who heard it keeps that: never twice for one reference");
        assert!(l.recent(60.0 + RACE_S + 1.0).is_empty(), "the re-armed window ends as a load's");
        l.remove(1);
        assert_eq!(l.rearm(200.0), 0, "a cell no game holds is not re-armed");
    }

    #[test]
    fn a_cell_loads_once_for_the_party_and_again_after_every_game_left_it() {
        let mut l = Loaded::default();
        let a = l.update(1, 0x3C, [100.0, 100.0, 0.0], false);
        assert_eq!(a.len(), 25, "the first player loads its 5 x 5 block");
        assert!(a.contains(&(0x3C, Some((0, 0)))) && a.contains(&(0x3C, Some((-2, 2)))));
        assert!(l.update(1, 0x3C, [200.0, 300.0, 0.0], false).is_empty(), "a pose in the same cell: nothing new");
        assert!(l.update(2, 0x3C, [500.0, 100.0, 0.0], false).is_empty(), "a second player in the same block: loaded already");
        let east = l.update(1, 0x3C, [4096.0 + 10.0, 100.0, 0.0], false);
        assert_eq!(east, (-2..=2).map(|y| (0x3C, Some((3, y)))).collect::<Vec<_>>(), "one cell east: the new column");
        // player 1 goes far; player 2 still holds the old block, so coming back loads nothing new for it
        l.update(1, 0x3C, [40960.0, 0.0, 0.0], false);
        assert!(l.is_loaded(&(0x3C, Some((-2, 0)))));
        let _ = l.take_unloaded();
        l.remove(2);
        assert!(!l.is_loaded(&(0x3C, Some((-2, 0)))), "the last game left: unloaded");
        let gone = l.take_unloaded();
        assert_eq!(gone.len(), 25, "the block only player 2 held: {gone:?}");
        assert!(gone.contains(&(0x3C, Some((-2, 0)))));
        assert!(l.take_unloaded().is_empty(), "taken once");
        let back = l.update(1, 0x3C, [100.0, 100.0, 0.0], false);
        assert_eq!(back.len(), 25, "loaded again, its event again");
        assert_eq!(l.update(3, 0x1234, [0.0, 0.0, 0.0], true), vec![(0x1234, None)], "an interior is one cell");
    }
}
