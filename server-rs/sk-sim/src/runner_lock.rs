//! The LockDoors / UnlockDoors leaf (docs/re/AI.md 17.2, `ai/lockdoors.rs`): the actor's own doors of the interior its Location is in are
//! locked or unlocked. The runner only decides: each door goes out as (door, locked) in `Brain::take_locks`, and the server makes it the
//! state pipeline's `lock` fact, so the door is the same on every screen, for a late joiner and after a reload.
//!
//! - The doors: the cell's locked-as-placed doors (XLOC: the engine's `has a lock`) the actor is an owner of: itself, or its base
//!   (NPC ownership), and by faction when the door teleports (IsAnOwner's by-faction argument). The teleport's other door goes with it.
//! - Warning: the engine looks for another actor the locker has detected. Here every party member standing in the cell counts (the engine
//!   has one player); then the doors are unlocked this update and the leaf ends on the next, as the engine's does once the cell warns its
//!   occupants to leave (TESObjectCELL 0x200): no one is locked in, and the sleeper goes to bed. The "you should leave" line is not said.
//! - Not known here: the cell's public flag (read as not public: with a player inside a public cell the engine would lock at once) and
//!   the locker's detection of the other NPCs (they do not hold the lock back).
use super::{Ctx, RefId};
use crate::ai::lockdoors::{self, Cell, LockState, LockStep, Occupant};
use crate::ai::tree::Report;
use crate::state::{flag, Kind};

/// A door of the region's cell that has a lock: its owner (XOWN; 0: none) and, for a load door, the door on the other side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OwnDoor {
    pub id: RefId,
    pub owner: RefId,
    pub teleport: Option<RefId>,
    /// (r898) where it is placed (the package-start unlock's 5000; None: not known, not unlocked by it)
    pub pos: Option<[f32; 3]>,
}

/// (r898) 0x1405E38D0: the doors within 5000 (0x459C4000) of the actor
pub const UNLOCK_AT_START_RADIUS: f32 = 5000.0;

#[derive(Clone, Debug)]
pub(super) struct LockRun {
    st: LockState,
    warned: bool,
}

impl LockRun {
    pub(super) fn start(lock: bool, warn: Option<bool>) -> LockRun {
        LockRun { st: if lock { lockdoors::start_lock(warn) } else { lockdoors::start_unlock() }, warned: false }
    }
}

/// `owners` = the actor's base then its factions (PackageSpec).
fn owns(door: &OwnDoor, form: RefId, owners: &[u32]) -> bool {
    door.owner != 0 && (door.owner == form || owners.first() == Some(&door.owner) || (door.teleport.is_some() && owners[1.min(owners.len())..].contains(&door.owner)))
}

impl Ctx<'_> {
    /// (r898) 0x1405E38D0, when a package with PKDT flag 0x40 ("unlock doors at package start") is set (0x14064B500): an actor
    /// alive, with a process and a cell, the package's type not one of 0x14..0x26 (0x1404496D0; every exported package is 18 or 19),
    /// visits the references within 5000 of itself (0x14017B630) with 0x14064A520: a door it owns (IsAnOwner, by faction when it
    /// teleports) that has a lock is unlocked, and its teleport's other door; 0x140155060 then opens their owned cells (trespass.rs).
    /// Not read: the global at 0x142FEB200 +0x510 bit 1 that skips it (taken as clear).
    pub(super) fn unlock_at_start(&mut self) {
        if self.me().has(flag::DEAD) {
            return;
        }
        let at = self.me().pos;
        let spec = self.run.spec.clone();
        for d in &self.region.own_doors {
            let near = d.pos.is_some_and(|p| crate::state::Vec3::new(p[0], p[1], p[2]).sub(at).len() <= UNLOCK_AT_START_RADIUS);
            if near && lockdoors::door_applies(true, true, owns(d, spec.form, &spec.door_owners), false) {
                self.locks.extend([Some(d.id), d.teleport].into_iter().flatten().map(|r| (r, false)));
            }
        }
    }

    pub(super) fn lock_step(&mut self, run: &mut LockRun) -> Report {
        let dead = self.me().has(flag::DEAD);
        let here = self.region.space;
        let inside = self.state.entities.values().any(|e| e.kind == Kind::Player && !e.has(flag::DEAD)) || self.region.party.iter().any(|p| p.0 == here);
        let occupant = if inside { Occupant::Found(0x14) } else { Occupant::Nobody };
        let cell = Cell { interior: self.run.spec.interior, public: false, warn_to_leave: run.warned };
        let lock = match lockdoors::update(&mut run.st, Some(cell), inside, occupant) {
            LockStep::Doors { lock } => Some(lock),
            LockStep::Warn { .. } => {
                run.warned = true;
                Some(false)
            }
            LockStep::Retry => return Report::Running,
            LockStep::Done | LockStep::Idle => None,
        };
        if let Some(lock) = lock {
            let spec = self.run.spec.clone();
            for d in &self.region.own_doors {
                if lockdoors::door_applies(true, true, owns(d, spec.form, &spec.door_owners), dead) {
                    self.locks.extend([Some(d.id), d.teleport].into_iter().flatten().map(|r| (r, lock)));
                }
            }
        }
        if run.st.done { Report::Succeeded } else { Report::Running }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r852_whose_door_it_is() {
        let load = OwnDoor { id: 1, owner: 0xFAC, teleport: Some(2), pos: None };
        let room = OwnDoor { id: 3, owner: 0xFAC, teleport: None, pos: None };
        assert!(owns(&load, 0x10, &[0xBA5E, 0xFAC]), "a load door: by faction");
        assert!(!owns(&room, 0x10, &[0xBA5E, 0xFAC]), "a room's door: never by faction");
        assert!(owns(&OwnDoor { owner: 0xBA5E, ..room }, 0x10, &[0xBA5E]), "its own");
        assert!(!owns(&OwnDoor { owner: 0, ..load }, 0x10, &[0xBA5E, 0]), "no owner: no one's");
    }

    /// One NPC on `tree`, the owner of a locked load door (1 <-> 2), a `player` in the cell or not: what its package locked in 3 seconds.
    fn run(tree: &str, leaves_on: bool, player: bool) -> (Vec<(RefId, bool)>, bool, Vec<String>) {
        use super::super::super::{inn_region, Brain, PackageSpec};
        use crate::state::{Entity, State, Vec3};
        let mut region = inn_region();
        region.own_doors = vec![OwnDoor { id: 1, owner: 0xFAC, teleport: Some(2), pos: None }, OwnDoor { id: 3, owner: 0xBAD, teleport: None, pos: None }];
        let mut state = State::default();
        state.entities.insert(5, Entity::new(5, Kind::Npc, 0x50, Vec3::ZERO, 0.0));
        if player {
            state.entities.insert(9, Entity::new(9, Kind::Player, 0x14, Vec3::ZERO, 0.0));
        }
        let spec = PackageSpec {
            package: 0x10, tree: crate::ai::tree::Tree::parse(0x10, tree).unwrap(), locations: Default::default(), selectors: Default::default(), floats: Default::default(),
            bools: Default::default(), wait: true, eat: true, patrol: Default::default(), guard: true, refs: Default::default(), location_refs: Default::default(), live: Default::default(), interior: true,
            escort: true, story_leaves: true, lock: leaves_on, hold: leaves_on, use_weapon: leaves_on, door_owners: vec![0xBA5E, 0xFAC], unlock_at_start: false, node_conditions: Default::default(), form: 0x50, owners: vec![], req: Default::default(), sandboxes: Default::default(), sandbox_ways: Default::default(),
        };
        let mut b = Brain::default();
        b.add_package(5, spec);
        let (mut locks, mut moved, mut notes) = (Vec::new(), false, Vec::new());
        for t in 0..3 * crate::sim::TICK_HZ as u64 {
            state.tick = t as _;
            moved |= !b.run_packages(&state, &region, None, None).is_empty();
            locks.extend(b.take_locks());
            notes.extend(b.take_notes().into_iter().map(|n| n.1));
        }
        (locks, moved, notes)
    }
    const LOCKS: &str = "T 00000010 0 -1 Sequence 2 0\nT 00000010 1 0 Procedure LockDoors 0 p=00,0D\nT 00000010 2 0 Procedure HoldPosition 0 p=00\n";

    #[test]
    fn r852_lock_doors_locks_his_door_and_its_other_side_once() {
        let (locks, moved, notes) = run(LOCKS, true, false);
        assert_eq!(locks, [(1, true), (2, true)], "his faction's load door and its other side, once; not the other owner's");
        assert!(!moved && notes.is_empty(), "then he holds his position: {notes:?}");
        let (locks, _, notes) = run(LOCKS, false, false);
        assert!(locks.is_empty() && notes.iter().any(|n| n.contains("LockDoors procedure isn't run")), "SK_LOCK_LEAF=0: he stands at it: {notes:?}");
    }

    /// (r898) 0x1405E38D0: a package with PKDT 0x40 set: its owner unlocks its own doors within 5000 (and their other sides) once,
    /// before its tree runs; a door of his 6000 away, another owner's door and a package without the flag: nothing.
    #[test]
    fn r898_unlock_at_package_start() {
        use super::super::super::{inn_region, Brain, PackageSpec};
        use crate::state::{Entity, State, Vec3};
        let go = |flag: bool| {
            let mut region = inn_region();
            region.own_doors = vec![
                OwnDoor { id: 1, owner: 0xFAC, teleport: Some(2), pos: Some([3000.0, 0.0, 0.0]) },
                OwnDoor { id: 3, owner: 0xBAD, teleport: Some(4), pos: Some([100.0, 0.0, 0.0]) },
                OwnDoor { id: 6, owner: 0xFAC, teleport: Some(7), pos: Some([0.0, 6000.0, 0.0]) },
            ];
            let mut state = State::default();
            state.entities.insert(5, Entity::new(5, Kind::Npc, 0x50, Vec3::ZERO, 0.0));
            let spec = PackageSpec {
                tree: crate::ai::tree::Tree::parse(0x10, "T 00000010 0 -1 Procedure HoldPosition 0 p=00\n").unwrap(),
                hold: true,
                door_owners: vec![0xBA5E, 0xFAC],
                unlock_at_start: flag,
                form: 0x50,
                ..Default::default()
            };
            let mut b = Brain::default();
            b.add_package(5, spec);
            let mut locks = Vec::new();
            for t in 0..2 * crate::sim::TICK_HZ as u64 {
                state.tick = t as _;
                b.run_packages(&state, &region, None, None);
                locks.extend(b.take_locks());
            }
            locks
        };
        assert_eq!(go(true), [(1, false), (2, false)], "his faction's door within 5000 and its other side, once");
        assert!(go(false).is_empty(), "no flag: nothing");
    }

    #[test]
    fn r852_no_player_is_locked_in() {
        let (locks, _, notes) = run(LOCKS, true, true);
        assert_eq!(locks, [(1, false), (2, false)], "someone inside: unlocked, and the sleeper goes on");
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn r852_unlock_doors_never_warns() {
        let (locks, ..) = run(&LOCKS.replace("LockDoors", "UnlockDoors"), true, true);
        assert_eq!(locks, [(1, false), (2, false)]);
    }
}
