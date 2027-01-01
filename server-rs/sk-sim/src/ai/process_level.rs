//! Process levels (docs/re/AI.md section 19): the engine's decision of which level an actor runs at, `FUN_1405ECA20`, as a pure function of its inputs.
//! Level 0 high, 1 middle-high, 2 middle-low, 3 low. An actor in a cell outside the loaded grid is low process: evaluated on the engine's schedule (the hour
//! change; a throttled catch-up that advances its package by the elapsed game time), not stepped every tick. Not wired into the sim yet: the sim holds such
//! actors at the loaded border (`CellWorld::hold`) until the packages' low-process catch-up (`vfunc +0x40`) is ported.

/// The cell's load state byte (`cell+0x44`) as the decision uses it: only these two predicates matter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellState(pub u8);

impl CellState {
    /// `FUN_140164340(.., cell, 0)`: loaded (states 3..=7).
    pub fn loaded(self) -> bool {
        (3..8).contains(&self.0)
    }
    /// `FUN_140164340(.., cell, 1)`: attached, in the player's grid (states 6..=7).
    pub fn attached(self) -> bool {
        (6..8).contains(&self.0)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct LevelIn {
    /// the actor's cell, if it has one
    pub cell: Option<CellState>,
    /// the cell's form flag bit 13 (`cell+0x10`)
    pub cell_flag13: bool,
    /// the cell's extra-data list holds type 9 (`FUN_140273BA0`)
    pub cell_extra9: bool,
    /// the player is in a state that freezes levels (`P+0xFE0 != 0`, or the `FUN_14060E050` test with `P+0x12D4 & 1` / `P+0x12D0 & 2`): keep the current level
    pub freeze: bool,
    /// the actor's current level (None: no process)
    pub current: Option<u8>,
    /// the second test: main-flags bit 1, or `FUN_1402A2EC0(actor) != 0`, or `actor+0x92 == 1`
    pub near_gate: bool,
    /// `FUN_1405DB080`: farther than the far-actor distance from the player and not its mount
    pub far_from_player: bool,
}

/// The level the engine wants the actor at; None only when the level is frozen and the actor has no process.
pub fn desired_level(i: &LevelIn) -> Option<u8> {
    if i.freeze {
        return i.current;
    }
    let loaded = i.cell.map_or(false, |c| c.loaded());
    let attached = i.cell.map_or(false, |c| c.attached());
    if i.near_gate {
        if i.cell.is_some() && i.cell_flag13 && i.far_from_player {
            return Some(2);
        }
        if attached {
            return Some(0);
        }
        if loaded {
            return Some(1);
        }
    }
    if i.cell.is_some() && i.cell_extra9 && !i.cell_flag13 {
        return Some(2);
    }
    if loaded {
        return Some(2);
    }
    Some(3)
}

/// How often a non-high actor is brought up to date, as a game-time fraction of a real second divided by the timescale: low every 0.3, middle-low every 0.15
/// (`FUN_1406FB720`, `FUN_1406FBA20`: updated when `now - stamp >= x / timescale`).
pub fn update_interval(level: u8) -> Option<f32> {
    match level {
        3 => Some(0.3),
        2 => Some(0.15),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unloaded_cell_is_low_process_and_the_grid_is_high() {
        let base = LevelIn { near_gate: true, ..Default::default() };
        assert_eq!(desired_level(&LevelIn { cell: Some(CellState(0)), ..base }), Some(3));
        assert_eq!(desired_level(&LevelIn { cell: None, ..base }), Some(3));
        assert_eq!(desired_level(&LevelIn { cell: Some(CellState(7)), ..base }), Some(0));
        assert_eq!(desired_level(&LevelIn { cell: Some(CellState(4)), ..base }), Some(1));
        // loaded but the gate is closed: middle-low
        assert_eq!(desired_level(&LevelIn { cell: Some(CellState(4)), near_gate: false, ..Default::default() }), Some(2));
        // far from the player in a flagged cell: middle-low even in the grid
        assert_eq!(desired_level(&LevelIn { cell: Some(CellState(7)), cell_flag13: true, far_from_player: true, ..base }), Some(2));
    }

    #[test]
    fn a_frozen_level_stays() {
        assert_eq!(desired_level(&LevelIn { freeze: true, current: Some(1), cell: Some(CellState(0)), ..Default::default() }), Some(1));
        assert_eq!(desired_level(&LevelIn { freeze: true, current: None, ..Default::default() }), None);
    }

    #[test]
    fn only_the_lower_levels_are_throttled() {
        assert_eq!(update_interval(3), Some(0.3));
        assert_eq!(update_interval(2), Some(0.15));
        assert_eq!(update_interval(0), None);
    }
}
