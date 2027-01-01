//! Locks and the lock-picking menu (lockpick.rs has the rules: LockpickingMenu, docs/re/INTERACTION.md section 12):
//! input 21 Lockpick, event 16 Lock, state section 7, rng stream LOCK. A picker's own inputs are the pick and the turn;
//! the lock's level and the picker's skill are the server's. A lock only opens by the menu's own rules (a client never
//! says it opened).

use crate::codec::{DecodeError, R, W};
use crate::feature::{event, input, Cx, Ev, EventType, Feature, Flat, InputType, Op, Section, View};
use crate::input::{EventKind, Why, SERVER};
use crate::lockpick::{LockOp, Locks};
use crate::state::{flag, EntityId, Kind, State};

/// the lock-picking menu's sweet spot ('LOCK')
pub const LOCK_STREAM: u32 = 0x4C4F_434B;

pub const FEATURE: Feature = Feature {
    name: "locks",
    inputs: &[input::<op::Lockpick>()],
    events: &[event::<ev::Lock>()],
    streams: &[(LOCK_STREAM, "LOCK")],
    on_leave: Some(on_leave),
    tick_end: Some(tick_end),
    ..Feature::NONE
};

pub mod op {
    use super::*;

    /// The lock-picking menu (lockpick.rs): a player opens a pick on a lock, moves the pick, holds the turn; the server
    /// sets a lock's level and a picker's skill.
    #[derive(Clone, PartialEq, Debug)]
    pub struct Lockpick {
        pub entity: EntityId,
        pub op: LockOp,
    }

    impl InputType for Lockpick {
        const CODE: u8 = 21;
        fn decode(r: &mut R) -> Result<Self, DecodeError> {
            Ok(Lockpick { entity: r.u32()?, op: LockOp::decode(r)? })
        }
    }

    impl Op for Lockpick {
        fn entity(&self) -> EntityId {
            self.entity
        }
        fn encode(&self, w: &mut W) {
            w.u32(self.entity);
            self.op.encode(w);
        }
        fn apply(&self, cx: &mut Cx<'_, '_>) {
            apply(cx, self.entity, self.op)
        }
    }
}

pub mod ev {
    use super::*;

    /// the lock-picking menu: `what` is lockpick::what (started, a pick broke, unlocked, closed)
    #[derive(Clone, PartialEq, Debug)]
    pub struct Lock {
        pub lock: EntityId,
        pub by: EntityId,
        pub what: u8,
    }

    impl EventType for Lock {
        const CODE: u32 = 16;
    }

    impl Ev for Lock {
        fn flat(&self) -> Flat {
            Flat { a: self.lock, b: self.by, c: self.what as u64, ..Flat::default() }
        }
        fn view(&self) -> View {
            View { target: Some(self.lock), num: Some(("what", self.what as i64)), ..View::default() }
        }
    }
}

impl Section for Locks {
    const TAG: u8 = 7;
    fn is_empty(&self) -> bool {
        Locks::is_empty(self)
    }
    fn encode(&self, w: &mut W) {
        Locks::encode(self, w)
    }
    fn decode(r: &mut R) -> Result<Self, DecodeError> {
        Locks::decode(r)
    }
    fn diff(&self, o: &Self) -> Option<(u32, String)> {
        (self != o).then(|| (u32::MAX, "locks (lock levels, lock-picking menus)".into()))
    }
}

fn on_leave(state: &mut State, id: EntityId) {
    state.ext.locks.forget(id);
}

/// The open menus' turns (lockpick::update): a pick breaks, a lock opens.
fn tick_end(cx: &mut Cx<'_, '_>) {
    for (by, lock, what) in crate::lockpick::update(cx.state) {
        cx.emit(ev::Lock { lock, by, what });
    }
}

/// `Lockpick` inputs. Its refusals go back even for the server's own (unlike the core's).
fn apply(cx: &mut Cx<'_, '_>, entity: EntityId, op: LockOp) {
    let (client, seq) = (cx.client, cx.seq);
    let refuse = |cx: &mut Cx<'_, '_>, why: Why| cx.out.emit(EventKind::Refused { client, input_seq: seq, why });
    let state = &mut *cx.state;
    match op {
        LockOp::Level { level } => {
            if client != SERVER {
                return refuse(cx, Why::NotYours);
            }
            if !state.entities.contains_key(&entity) {
                return refuse(cx, Why::NoSuchEntity);
            }
            state.ext.locks.levels.insert(entity, level);
        }
        LockOp::Skill { skill } => {
            if client != SERVER {
                return refuse(cx, Why::NotYours);
            }
            if !state.entities.contains_key(&entity) {
                return refuse(cx, Why::NoSuchEntity);
            }
            state.ext.locks.skills.insert(entity, skill);
        }
        LockOp::Start { lock } => {
            match state.entities.get(&entity) {
                None => return refuse(cx, Why::NoSuchEntity),
                Some(e) if e.kind != Kind::Player || e.client != client => return refuse(cx, Why::NotYours),
                Some(e) if e.has(flag::DEAD) => return refuse(cx, Why::Dead),
                Some(_) => {}
            }
            if state.ext.locks.sessions.contains_key(&entity) {
                return refuse(cx, Why::Busy);
            }
            let Some(t) = state.entities.get(&lock).filter(|t| t.kind == Kind::Door) else { return refuse(cx, Why::NoSuchEntity) };
            if t.has(flag::DISABLED) {
                return refuse(cx, Why::Disabled);
            }
            if !crate::sim::in_reach(state, &*cx.world, entity, lock) {
                return refuse(cx, Why::OutOfReach);
            }
            let t = &state.entities[&lock];
            // only a locked lock with a level that is not a key's can be picked
            let Some(level) = state.ext.locks.levels.get(&lock).copied().filter(|_| t.has(flag::LOCKED)) else { return refuse(cx, Why::BadValue) };
            let skill = state.ext.locks.skills.get(&entity).copied().unwrap_or(crate::lockpick::DEFAULT_SKILL);
            let u = state.rng(entity, LOCK_STREAM).next_f32();
            let Some(session) = crate::lockpick::open(lock, level, skill, u) else { return refuse(cx, Why::Locked) };
            state.ext.locks.sessions.insert(entity, session);
            cx.emit(ev::Lock { lock, by: entity, what: crate::lockpick::what::STARTED });
        }
        LockOp::Pick { angle } => {
            if !angle.is_finite() {
                return refuse(cx, Why::BadValue);
            }
            let mine = state.entities.get(&entity).is_some_and(|e| e.client == client);
            match state.ext.locks.sessions.get_mut(&entity) {
                Some(s) if mine => s.pick = angle.clamp(-crate::lockpick::OPEN_ANGLE, crate::lockpick::OPEN_ANGLE),
                Some(_) => refuse(cx, Why::NotYours),
                None => refuse(cx, Why::NoSuchEntity),
            }
        }
        LockOp::Turn { amount } => {
            if !amount.is_finite() {
                return refuse(cx, Why::BadValue);
            }
            let mine = state.entities.get(&entity).is_some_and(|e| e.client == client);
            match state.ext.locks.sessions.get_mut(&entity) {
                Some(s) if mine => s.turn = amount.clamp(-1.0, 1.0),
                Some(_) => refuse(cx, Why::NotYours),
                None => refuse(cx, Why::NoSuchEntity),
            }
        }
        LockOp::Cancel => {
            let mine = state.entities.get(&entity).is_some_and(|e| e.client == client);
            match state.ext.locks.sessions.get(&entity) {
                Some(s) if mine => {
                    let lock = s.lock;
                    state.ext.locks.sessions.remove(&entity);
                    cx.emit(ev::Lock { lock, by: entity, what: crate::lockpick::what::CANCELLED });
                }
                Some(_) => refuse(cx, Why::NotYours),
                None => {}
            }
        }
    }
}
