//! Lockpicking: the engine's lock-picking minigame as deterministic sim state, so the server decides it (a client sends the
//! pick's angle and the turn it holds; it never says "it opened"). SkyrimVR.exe 1.4.15, `LockpickingMenu` (vtable 0x141739F90,
//! docs/re/INTERACTION.md section 12). Everything here is the decompiled arithmetic; what is not ported is listed at the end.
//!
//! **Setup** (`FUN_1408C5500`, SE of the menu's message 1), once when the menu opens:
//! - the lock's level picks one of five difficulty indexes (`FUN_140145520`: iLockLevelMaxVeryEasy .. VeryHard; 0..4; above the
//!   last threshold the lock needs a key and cannot be picked);
//! - the sweet spot's size S = `FUN_1403D0460`: `(fLockpickSkillSweetSpotMult x skill + fLockpickSkillSweetSpotBase) x perk`
//!   times the index's `fSweetSpot<Level>`, plus the broken picks x `fLockpickBrokenPicksMult`;
//! - the partial-pick range Q = `FUN_1403D0510`: `(fLockpickSkillPartialPickMult x skill + Base) x fPartialPick<Level>`;
//! - the pick's durability = `FUN_1403D0590`: `(0.005 x skill + 1.0) x` the index's 2.0, 1.0, 0.75, 0.5, 0.25;
//! - the sweet spot's centre C is uniform in [S/2 - 90, 90 - S/2] degrees (the engine's Mersenne draw, here the sim's stream).
//!
//! **Turning the lock** (`FUN_1408C6DD0` -> `FUN_1408C69F0`), once per frame while the turn input is held: at the first frame of a
//! turn the lock's limit M is fixed from the pick's angle P (`FUN_1408C5FF0`): d = |P - C|; M = 90 when d <= S/2, M = (1 -
//! (d - S/2) / Q) x 90 when d <= S/2 + Q, else 0. The lock angle L grows by |turn| x 80 degrees per second (DAT_141EB3168), kept
//! in [0, M]. Not turning, L falls at 160 degrees per second. L reaching 90 (DAT_141EB3180) unlocks the lock. L equal to M
//! (the pick is forcing a stuck lock) damages the pick (`FUN_1408C6080`): health (100 at the start) falls by
//! 100 / durability per second; at 0 the pick breaks: the pick count and the broken count go up, health is 100 again and the
//! pick angle is 0.
//!
//! Not ported (the host or a later step): the player's lockpicking skill (a perk-modified actor value the server does not know yet:
//! `Skill` sets it, default 15, the player record's base), the perk entry points (0x3B sweet spot multiplier, 0x3F starting hint, 0x41
//! unbreakable picks, 0x56, 0x5A: no perk data reaches the sim, so they are at their neutral values 1, 0, 0), the lockpick
//! inventory (the host takes the item on a `Broken` event), skill experience (fSkillUsageLockPick*), the owner's alarm when a
//! pick breaks or the lock opens (`FUN_1408C6EA0`, not traced), the half second the menu stays open after it unlocks.
//! The engine draws its random numbers with a 32-bit Mersenne draw; the sim draws 24-bit uniform floats from its own stream.

use crate::codec::{DecodeError, R, W};
use crate::state::{flag, EntityId, State};
use std::collections::BTreeMap;

/// Seconds per tick (54 Hz).
pub const DT: f32 = 1.0 / 54.0;
/// The lock opens at this angle (DAT_141EB3180), and the pick moves within +-this (DAT_141EB3150).
pub const OPEN_ANGLE: f32 = 90.0;
/// Degrees per second a full turn input rotates the lock (DAT_141EB3168); letting go returns it at twice this.
pub const TURN_RATE: f32 = 80.0;
/// Default skill: the player record's base Lockpicking (NPC 00000007's NS line).
pub const DEFAULT_SKILL: u16 = 15;

/// `FUN_140145520`: iLockLevelMaxVeryEasy (the esm's 1), Easy 25, Average 50, Hard 75, VeryHard 100 (the exe's); above it the lock
/// requires a key.
pub const LEVEL_MAX: [u32; 5] = [1, 25, 50, 75, 100];
/// The esm's fSweetSpot VeryEasy .. VeryHard (the exe's 35, 17, 8, 5, 3 are overridden), degrees.
pub const SWEET: [f32; 5] = [30.0, 15.0, 7.5, 3.75, 1.875];
/// The esm's fPartialPick VeryEasy .. VeryHard.
pub const PARTIAL: [f32; 5] = [22.0, 18.0, 14.0, 10.0, 6.0];
/// The exe's pick durability factor by difficulty (DAT_141EA1498, 14B0, 14C8, 14E0, 14F8).
pub const DURABILITY: [f32; 5] = [2.0, 1.0, 0.75, 0.5, 0.25];
const SWEET_SKILL_MULT: f32 = 0.006; // esm fLockpickSkillSweetSpotMult
const SWEET_BASE: f32 = 0.82; // exe fLockpickSkillSweetSpotBase
const BROKEN_MULT: f32 = 0.0; // esm fLockpickBrokenPicksMult
const PARTIAL_SKILL_MULT: f32 = 0.015; // esm
const PARTIAL_BASE: f32 = 0.775; // esm
const DURABILITY_SKILL_MULT: f32 = 0.005; // exe DAT_141EA1480
const DURABILITY_BASE: f32 = 1.0; // exe DAT_141EA1468

/// What `Lockpick` inputs do (the `InputKind::Lockpick` payload). Setup ones are the server's.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum LockOp {
    /// a lock's level (ExtraLock): above 100 it needs a key. Server only.
    Level { level: u32 },
    /// the picker's Lockpicking skill. Server only.
    Skill { skill: u16 },
    /// open the pick menu on `lock`
    Start { lock: EntityId },
    /// the pick's angle in degrees (-90..90, clamped)
    Pick { angle: f32 },
    /// the turn input (0 none, 1 full), held until changed
    Turn { amount: f32 },
    /// put the pick away
    Cancel,
}

impl LockOp {
    pub fn encode(&self, w: &mut W) {
        match self {
            LockOp::Level { level } => {
                w.u8(1);
                w.u32(*level);
            }
            LockOp::Skill { skill } => {
                w.u8(2);
                w.u16(*skill);
            }
            LockOp::Start { lock } => {
                w.u8(3);
                w.u32(*lock);
            }
            LockOp::Pick { angle } => {
                w.u8(4);
                w.f32(*angle);
            }
            LockOp::Turn { amount } => {
                w.u8(5);
                w.f32(*amount);
            }
            LockOp::Cancel => w.u8(6),
        }
    }

    pub fn decode(r: &mut R) -> Result<LockOp, DecodeError> {
        Ok(match r.u8()? {
            1 => LockOp::Level { level: r.u32()? },
            2 => LockOp::Skill { skill: r.u16()? },
            3 => LockOp::Start { lock: r.u32()? },
            4 => LockOp::Pick { angle: r.f32()? },
            5 => LockOp::Turn { amount: r.f32()? },
            6 => LockOp::Cancel,
            _ => return Err(DecodeError("bad lockpick op")),
        })
    }
}

/// `Lock` event kinds.
pub mod what {
    pub const STARTED: u8 = 1;
    pub const BROKEN: u8 = 2;
    pub const UNLOCKED: u8 = 3;
    pub const CANCELLED: u8 = 4;
}

/// The difficulty index of a lock level (`FUN_140145520`), None when it needs a key.
pub fn index_of(level: u32) -> Option<usize> {
    LEVEL_MAX.iter().position(|&m| level <= m)
}

/// `FUN_1403D0460` with the perk multiplier (entry point 0x3B, 1.0 without perks).
pub fn sweet_size(skill: f32, idx: usize, broken: u32, perk: f32) -> f32 {
    (SWEET_SKILL_MULT * skill + SWEET_BASE) * perk * SWEET[idx] + broken as f32 * BROKEN_MULT
}

/// `FUN_1403D0510`.
pub fn partial_size(skill: f32, idx: usize) -> f32 {
    (PARTIAL_SKILL_MULT * skill + PARTIAL_BASE) * PARTIAL[idx]
}

/// `FUN_1403D0590` with its last argument 1.0.
pub fn durability(skill: f32, idx: usize) -> f32 {
    (DURABILITY_SKILL_MULT * skill + DURABILITY_BASE) * DURABILITY[idx]
}

/// `FUN_1408C5FF0`: how far the lock can turn with the pick at `pick`.
pub fn max_turn(pick: f32, centre: f32, size: f32, partial: f32) -> f32 {
    let d = (pick - centre).abs();
    let half = size * 0.5;
    if d <= half {
        OPEN_ANGLE
    } else if d <= partial + half {
        (1.0 - (d - half) / partial) * OPEN_ANGLE
    } else {
        0.0
    }
}

/// One picker's open menu.
#[derive(Clone, PartialEq, Debug)]
pub struct Session {
    pub lock: EntityId,
    pub index: u8,
    pub skill: f32,
    pub centre: f32,
    pub size: f32,
    pub partial: f32,
    pub durability: f32,
    /// the pick's angle (+0xEC)
    pub pick: f32,
    /// the lock's angle (+0xF0) and its limit for this turn (+0xF4)
    pub angle: f32,
    pub limit: f32,
    /// the pick's health, 100 down to 0 (DAT_141EB30F8)
    pub health: f32,
    pub broken: u32,
    /// the held turn input, and whether the previous frame had a turn (+0x11A)
    pub turn: f32,
    pub turning: bool,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Locks {
    pub levels: BTreeMap<EntityId, u32>,
    pub skills: BTreeMap<EntityId, u16>,
    pub sessions: BTreeMap<EntityId, Session>,
}

impl Locks {
    pub fn is_empty(&self) -> bool {
        self.levels.is_empty() && self.skills.is_empty() && self.sessions.is_empty()
    }

    /// A body leaves the world: its menu closes and its skill is forgotten.
    pub fn forget(&mut self, e: EntityId) {
        self.sessions.remove(&e);
        self.skills.remove(&e);
    }

    pub fn encode(&self, w: &mut W) {
        w.u32(self.levels.len() as u32);
        for (e, l) in &self.levels {
            w.u32(*e);
            w.u32(*l);
        }
        w.u32(self.skills.len() as u32);
        for (e, s) in &self.skills {
            w.u32(*e);
            w.u16(*s);
        }
        w.u32(self.sessions.len() as u32);
        for (e, s) in &self.sessions {
            w.u32(*e);
            w.u32(s.lock);
            w.u8(s.index);
            for f in [s.skill, s.centre, s.size, s.partial, s.durability, s.pick, s.angle, s.limit, s.health, s.turn] {
                w.f32(f);
            }
            w.u32(s.broken);
            w.u8(s.turning as u8);
        }
    }

    pub fn decode(r: &mut R) -> Result<Locks, DecodeError> {
        let mut l = Locks::default();
        for _ in 0..r.u32()? {
            l.levels.insert(r.u32()?, r.u32()?);
        }
        for _ in 0..r.u32()? {
            l.skills.insert(r.u32()?, r.u16()?);
        }
        for _ in 0..r.u32()? {
            let e = r.u32()?;
            let (lock, index) = (r.u32()?, r.u8()?);
            let f: Vec<f32> = (0..10).map(|_| r.f32()).collect::<Result<_, _>>()?;
            let (broken, turning) = (r.u32()?, r.u8()? != 0);
            l.sessions.insert(e, Session { lock, index, skill: f[0], centre: f[1], size: f[2], partial: f[3], durability: f[4], pick: f[5], angle: f[6], limit: f[7], health: f[8], broken, turn: f[9], turning });
        }
        Ok(l)
    }
}

/// What a frame of the menus produced, for the sim's events: (picker, lock, what).
pub type Outcome = (EntityId, EntityId, u8);

/// The menu's per-frame update for every open session, in ascending picker id: the turn input, the release, the damage
/// (`FUN_1408C3E10` message 0 with `FUN_1408C6DD0`, `FUN_1408C69F0`, `FUN_1408C6080`).
pub fn update(state: &mut State) -> Vec<Outcome> {
    let mut out = Vec::new();
    if state.ext.locks.sessions.is_empty() {
        return out;
    }
    let pickers: Vec<EntityId> = state.ext.locks.sessions.keys().copied().collect();
    let mut unlocked: Vec<(EntityId, EntityId)> = Vec::new();
    for p in pickers {
        let s = state.ext.locks.sessions.get_mut(&p).unwrap();
        if s.turn != 0.0 {
            if !s.turning {
                s.limit = max_turn(s.pick, s.centre, s.size, s.partial);
            }
            s.turning = true;
            let amount = s.turn.abs() * TURN_RATE * DT;
            if rotate(s, amount, &mut out, p) {
                unlocked.push((p, s.lock));
            }
        } else {
            s.turning = false;
            if s.angle != 0.0 && rotate(s, -2.0 * TURN_RATE * DT, &mut out, p) {
                unlocked.push((p, s.lock));
            }
        }
    }
    for (by, lock) in unlocked {
        if !state.ext.locks.sessions.contains_key(&by) {
            continue;
        }
        // the lock is shared state: it opens for everyone, and any other picker's menu on it closes
        if let Some(e) = state.entities.get_mut(&lock) {
            e.set(flag::LOCKED, false);
        }
        state.ext.locks.levels.remove(&lock);
        let others: Vec<EntityId> = state.ext.locks.sessions.iter().filter(|(_, s)| s.lock == lock).map(|(&k, _)| k).collect();
        for k in others {
            state.ext.locks.sessions.remove(&k);
            out.push((k, lock, if k == by { what::UNLOCKED } else { what::CANCELLED }));
        }
    }
    out
}

/// `FUN_1408C69F0`: turn the lock by `d` degrees (negative: it falls back). True when it reached the open angle.
fn rotate(s: &mut Session, d: f32, out: &mut Vec<Outcome>, picker: EntityId) -> bool {
    let a = s.angle + d;
    s.angle = if a <= s.limit {
        if a < 0.0 {
            0.0
        } else {
            a
        }
    } else {
        s.limit
    };
    if s.angle == OPEN_ANGLE {
        return true;
    }
    if s.angle == s.limit {
        damage(s, out, picker);
    }
    false
}

/// `FUN_1408C6080` with the unbreakable-picks perk at 0: the pick takes 100 / durability per second; broken, a new one.
fn damage(s: &mut Session, out: &mut Vec<Outcome>, picker: EntityId) {
    if s.durability != 0.0 {
        s.health += (-100.0 / s.durability) * DT;
        s.health = s.health.clamp(0.0, 100.0);
    } else {
        s.health = 0.0;
    }
    if s.health == 0.0 {
        s.broken += 1;
        s.health = 100.0;
        s.pick = 0.0;
        out.push((picker, s.lock, what::BROKEN));
    }
}

/// Opens the menu: the setup of `FUN_1408C5500`. `u` is the sweet spot's uniform draw in [0, 1).
pub fn open(lock: EntityId, level: u32, skill: u16, u: f32) -> Option<Session> {
    let index = index_of(level)?;
    let skill = skill as f32;
    let size = sweet_size(skill, index, 0, 1.0);
    let (lo, hi) = (size * 0.5 - OPEN_ANGLE, OPEN_ANGLE - size * 0.5);
    Some(Session {
        lock,
        index: index as u8,
        skill,
        centre: (hi - lo) * u + lo,
        size,
        partial: partial_size(skill, index),
        durability: durability(skill, index),
        pick: 0.0,
        angle: 0.0,
        limit: 0.0,
        health: 100.0,
        broken: 0,
        turn: 0.0,
        turning: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn difficulty_indexes_follow_the_lock_level() {
        assert_eq!(index_of(1), Some(0));
        assert_eq!(index_of(25), Some(1));
        assert_eq!(index_of(26), Some(2));
        assert_eq!(index_of(50), Some(2));
        assert_eq!(index_of(75), Some(3));
        assert_eq!(index_of(100), Some(4));
        assert_eq!(index_of(101), None, "requires a key");
        assert_eq!(index_of(255), None);
    }

    #[test]
    fn sizes_by_skill_and_level() {
        // an average lock (level 50) at skill 15: (0.006 x 15 + 0.82) x 7.5 = 6.825 degrees; partial (0.015 x 15 + 0.775) x 14 = 14
        assert!((sweet_size(15.0, 2, 0, 1.0) - 6.825).abs() < 1e-4);
        assert!((partial_size(15.0, 2) - 14.0).abs() < 1e-4);
        // durability (0.005 x 15 + 1) x 0.75
        assert!((durability(15.0, 2) - 0.80625).abs() < 1e-5);
        // more skill, a wider sweet spot
        assert!(sweet_size(100.0, 2, 0, 1.0) > sweet_size(15.0, 2, 0, 1.0));
    }

    #[test]
    fn the_limit_is_open_inside_the_sweet_spot_and_falls_across_the_partial_range() {
        let (c, s, q) = (10.0, 6.0, 14.0);
        assert_eq!(max_turn(10.0, c, s, q), 90.0);
        assert_eq!(max_turn(13.0, c, s, q), 90.0, "the edge of the sweet spot");
        assert!((max_turn(20.0, c, s, q) - (1.0 - (10.0 - 3.0) / 14.0) * 90.0).abs() < 1e-4);
        assert_eq!(max_turn(40.0, c, s, q), 0.0);
    }

    fn with_session(s: Session) -> State {
        let mut st = State::new(1);
        st.insert(crate::state::Entity::new(7, crate::state::Kind::Door, 0x100, crate::state::Vec3::ZERO, 0.0));
        st.entities.get_mut(&7).unwrap().set(flag::LOCKED, true);
        st.ext.locks.levels.insert(7, 50);
        st.ext.locks.sessions.insert(1, s);
        st
    }

    #[test]
    fn a_pick_in_the_sweet_spot_opens_the_lock_in_about_a_second_of_turning() {
        let mut s = open(7, 50, 15, 0.5).unwrap();
        s.pick = s.centre;
        let mut st = with_session(s);
        st.ext.locks.sessions.get_mut(&1).unwrap().turn = 1.0;
        let mut ticks = 0;
        let mut ev = Vec::new();
        while ev.is_empty() && ticks < 200 {
            ev = update(&mut st);
            ticks += 1;
        }
        assert_eq!(ev, vec![(1, 7, what::UNLOCKED)]);
        assert!((ticks as f32 * DT - 90.0 / 80.0).abs() < 0.05, "{ticks} ticks");
        assert!(!st.entities[&7].has(flag::LOCKED));
        assert!(st.ext.locks.sessions.is_empty() && st.ext.locks.levels.is_empty());
    }

    #[test]
    fn a_pick_far_from_the_sweet_spot_breaks_after_its_durability_runs_out() {
        let mut s = open(7, 50, 15, 0.0).unwrap();
        s.pick = 90.0; // the centre is near -86: nowhere close
        let dur = s.durability;
        let mut st = with_session(s);
        st.ext.locks.sessions.get_mut(&1).unwrap().turn = 1.0;
        let mut broke_at = None;
        for t in 0..400 {
            if update(&mut st).contains(&(1, 7, what::BROKEN)) {
                broke_at = Some(t);
                break;
            }
        }
        let t = broke_at.expect("the pick broke");
        // health falls 100 / durability a second from the first forced frame: 'durability' seconds
        assert!(((t + 1) as f32 * DT - dur).abs() < 0.05, "{t} {dur}");
        let s = &st.ext.locks.sessions[&1];
        assert_eq!((s.broken, s.health, s.pick), (1, 100.0, 0.0));
        assert!(st.entities[&7].has(flag::LOCKED));
    }

    #[test]
    fn letting_go_returns_the_lock_at_twice_the_rate() {
        let mut s = open(7, 50, 15, 0.5).unwrap();
        s.pick = s.centre;
        let mut st = with_session(s);
        st.ext.locks.sessions.get_mut(&1).unwrap().turn = 1.0;
        for _ in 0..27 {
            update(&mut st);
        }
        let up = st.ext.locks.sessions[&1].angle;
        assert!((up - 40.0).abs() < 0.5, "{up}");
        st.ext.locks.sessions.get_mut(&1).unwrap().turn = 0.0;
        for _ in 0..13 {
            update(&mut st);
        }
        let down = st.ext.locks.sessions[&1].angle;
        assert!((up - down - 13.0 * 160.0 / 54.0).abs() < 0.01, "{up} {down}");
    }

    #[test]
    fn the_state_round_trips() {
        let mut s = open(7, 50, 15, 0.3).unwrap();
        s.pick = 12.5;
        let st = with_session(s);
        let mut w = W::default();
        st.ext.locks.encode(&mut w);
        let back = Locks::decode(&mut R::new(&w.b)).unwrap();
        assert_eq!(back, st.ext.locks);
    }
}
