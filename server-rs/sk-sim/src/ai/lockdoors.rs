//! LockDoors and UnlockDoors: `BGSProcedureLock` / `BGSProcedureUnlock` and `BGSProcedureLockUnlockExecState`
//! (docs/re/AI.md 17.2), SkyrimVR.exe 1.4.15.
//!
//! - Lock Func9 0x1404247F0: the Location from parameter 0, lock = true, +0x12 = parameter 1 "Warn Before Locking?"
//!   (true without it). Unlock Func9 0x140424B00: lock = false, no warning. Both updates (0x140424870 / 0x140424B30)
//!   re-start when the Location is no longer valid, then run 0x140424EA0 (SE 28106), once.
//! - The doors: `TESObjectCELL::sub_1402689E0` visits every reference of the Location's cell with
//!   `TESObjectREFR::sub_140641280` (lock) or `sub_1406411D0` (unlock): a DOOR (form type 0x1D) the actor owns
//!   (`TESObjectREFR::IsAnOwner(door, actor, by faction when the door teleports, owner required)`) and that has a lock is
//!   locked / unlocked, and its teleport's other door with it (SE 12849). A dead actor does nothing.
use super::sandbox::RefId;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LockState {
    /// +0x10
    pub lock: bool,
    /// +0x12: warn the cell's occupants first
    pub warn: bool,
    /// +0x11: done (the leaf succeeds)
    pub done: bool,
}

pub fn start_lock(warn: Option<bool>) -> LockState {
    LockState { lock: true, warn: warn.unwrap_or(true), done: false }
}

pub fn start_unlock() -> LockState {
    LockState { lock: false, warn: false, done: false }
}

/// The Location's cell as the update reads it (TESObjectCELL +0x40 flags).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cell {
    pub interior: bool,
    /// kPublicArea (0x20): never warned
    pub public: bool,
    /// kWarnToLeave (0x200): occupants are already being warned (locking waits)
    pub warn_to_leave: bool,
}

/// Who is in the cell, as the occupant check (SE 28111 over the actors the locker's process tracks, SE 28115) finds
/// them: another actor in the locker's cell, alive and conscious, that the locker has detected (the first such).
/// `Unknown` = an actor whose detection is not known yet (the engine retries the next update).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Occupant {
    Nobody,
    Found(RefId),
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockStep {
    /// Lock (true) or unlock the actor's doors in the cell (see `door_applies`), and the leaf succeeds.
    Doors { lock: bool },
    /// Someone is inside: unlock nothing yet, give the locker a temporary package (procedure 0x31, its target the
    /// occupant: `Actor::sub_1405DCDB0`) and stop it; the doors are unlocked meanwhile and the lock tried again next update.
    Warn { occupant: RefId },
    /// Try again next update.
    Retry,
    /// Nothing to do (not an interior cell, or the cell is already warning): the leaf succeeds.
    Done,
    /// Already done.
    Idle,
}

/// 0x140424EA0. `high_process` = the locker's process level is 0 (only then are occupants checked).
pub fn update(st: &mut LockState, cell: Option<Cell>, high_process: bool, occupant: Occupant) -> LockStep {
    if st.done {
        return LockStep::Idle;
    }
    st.done = true;
    let Some(cell) = cell.filter(|c| c.interior) else { return LockStep::Done };
    let lock = st.lock;
    if lock {
        if cell.warn_to_leave {
            return LockStep::Done;
        }
        if !cell.public && st.warn && high_process {
            match occupant {
                Occupant::Unknown => {
                    st.done = false;
                    return LockStep::Retry;
                }
                Occupant::Found(o) => {
                    // (the engine runs the unlock callback over the doors this update, then warns)
                    st.done = false;
                    return LockStep::Warn { occupant: o };
                }
                Occupant::Nobody => {}
            }
        }
    }
    LockStep::Doors { lock }
}

/// Whether the door callback acts on a door: a DOOR with a lock that the (living) actor owns.
pub fn door_applies(is_door: bool, has_lock: bool, actor_owns: bool, actor_dead: bool) -> bool {
    is_door && has_lock && actor_owns && !actor_dead
}

#[cfg(test)]
mod tests {
    use super::*;

    const INN: Cell = Cell { interior: true, public: false, warn_to_leave: false };

    #[test]
    fn lock_unlock_and_warn() {
        let mut s = start_unlock();
        assert_eq!(update(&mut s, Some(INN), true, Occupant::Found(0x14)), LockStep::Doors { lock: false }, "unlocking never warns");
        assert_eq!(update(&mut s, Some(INN), true, Occupant::Nobody), LockStep::Idle, "once");
        let mut s = start_lock(None);
        assert!(s.warn);
        assert_eq!(update(&mut s, Some(INN), true, Occupant::Found(0x14)), LockStep::Warn { occupant: 0x14 });
        assert_eq!(update(&mut s, Some(INN), true, Occupant::Unknown), LockStep::Retry);
        assert_eq!(update(&mut s, Some(INN), true, Occupant::Nobody), LockStep::Doors { lock: true });
        let mut s = start_lock(Some(true));
        assert_eq!(update(&mut s, Some(Cell { public: true, ..INN }), true, Occupant::Found(0x14)), LockStep::Doors { lock: true }, "a public cell locks at once");
        let mut s = start_lock(Some(true));
        assert_eq!(update(&mut s, Some(Cell { warn_to_leave: true, ..INN }), true, Occupant::Nobody), LockStep::Done);
        let mut s = start_lock(Some(true));
        assert_eq!(update(&mut s, Some(Cell { interior: false, ..INN }), true, Occupant::Nobody), LockStep::Done, "exteriors: nothing");
        assert!(door_applies(true, true, true, false) && !door_applies(true, false, true, false) && !door_applies(true, true, true, true));
    }
}
