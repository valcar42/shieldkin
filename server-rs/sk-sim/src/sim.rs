//! The tick: inputs in seq order, then every entity in ascending id order, then the hash.
//!
//! Fixed 54 Hz (the training sim's 18 Hz decisions x 3 physics substeps, timing.py): AI decides on every third tick.
//! Nothing here reads a clock, a thread, a HashMap or the platform libm (tests/lint.rs enforces it).

use crate::dmath;
use crate::feature::{Cx, Out};
use crate::features::FEATURES;
use crate::input::{Event, EventKind, Input, InputKind, Why, SERVER};
use crate::state::{flag, Entity, EntityId, Kind, State, Tick, Vec3};
use crate::world::World;

pub const TICK_HZ: u32 = 54;
pub const DT: f32 = 1.0 / TICK_HZ as f32;
/// AI decisions run on ticks where tick % AI_EVERY == 0 (18 Hz).
pub const AI_EVERY: Tick = 3;

/// body.py (measured against the game with body_parity.py): game units per second
pub const WALK: f32 = 220.0;
pub const RUN: f32 = 340.0;
/// An NPC driven by the combat runtime (mode FIGHT) moves at its movement type's speed: NPC_Default_MT forward run 370 and
/// walk 80.1 (Skyrim.esm MOVT 0003580D, tools/re/movement_export.py); the runtime scales its stick for other speeds.
pub const NPC_RUN: f32 = 370.0;
pub const NPC_WALK: f32 = 80.1;
/// (bosgame irileth-walk-end) An NPC's jog and fast walk: 0.65 and 0.15 of the way from its walk to its run (fJogInterpolationBetweenWalkAndRun,
/// fFastWalkInterpolationBetweenWalkAndRun, Skyrim.esm; docs/re/AI.md 7, sk-papyrus scenes.rs `package_pace`: the same numbers).
pub const NPC_JOG: f32 = NPC_WALK + 0.65 * (NPC_RUN - NPC_WALK);
pub const NPC_FAST_WALK: f32 = NPC_WALK + 0.15 * (NPC_RUN - NPC_WALK);
/// Activation reach. The game's fActivatePickLength is 180; the decompiled pick (INTERACTION.md, interact_rules.py)
/// replaces this distance test when it is ported.
pub const ACTIVATE_REACH: f32 = 180.0;
/// A door is busy for its open/close animation (about one second): a second activation inside that window loses the
/// race and is refused, so a contested door has exactly one winner whatever the arrival order.
pub const DOOR_BUSY_TICKS: Tick = 54;
/// (r964) `Entity::ai.mode` of a door whose panel, once fully open, blocks no character (the server's `SK_SERVER_DOORS` regions set it).
pub const DOOR_OPEN_PASSES: u8 = 0xD0;
/// Whether `door` stands fully open and lets characters through its panel, as a door with no swing data does. NOT the engine's rule (not
/// decompiled): a walker has no way round a panel that opened toward him (the jail's 000A7616 swings onto the guards' side, across
/// their marker 000A5788), and stood behind it for good.
pub fn open_passes(door: &crate::state::Entity, tick: Tick) -> bool {
    door.ai.mode == DOOR_OPEN_PASSES && door.has(flag::OPEN) && tick >= door.ai.until
}

/// AI modes (state.Ai.mode).
pub mod mode {
    pub const IDLE: u8 = 0;
    /// The determinism exerciser for tests and the bench: random strolls around home on the AI stream. It is NOT
    /// Skyrim behaviour; server NPCs run only the packages and rules decompiled from the game (ai.rs).
    pub const TEST_WANDER: u8 = 1;
    // 2 and 3 were the old melee swing's (now combat.rs, in the state's combat section); not reused
    /// on a package whose procedure isn't decompiled yet (packages.rs): the NPC holds its placed position and heading.
    /// ai.target = the package. Static on purpose; never invented behaviour.
    pub const PACKAGE_HOLD: u8 = 4;
    /// carrying out a sandbox activity the server's AI chose (ai::sandbox): walking to ai.goal, then in its furniture
    /// (flag SEATED) or standing at its point. ai.target = the activity's reference.
    pub const ACTIVITY: u8 = 5;
    /// an NPC the server's combat runtime drives with a player's inputs (Move, Attack, Block, Cast: ai::fight): it moves
    /// by its intent, as a player does. A Package or Activity input takes it back.
    pub const FIGHT: u8 = 6;
}

/// Arrival at an activity's target (game units): within this the NPC stops and, for furniture, takes it. The engine's
/// mover arrival test is not decompiled (docs/re/AI.md, Travel: medium); half a body's width.
pub const ARRIVE: f32 = 24.0;
/// Activity kind: enter the target furniture now, from its entry point (the engine's entry animation moves the actor onto
/// the marker): the NPC is put on `pos` and seated. Server only (the brain sends it on arriving at the entry point).
pub const ENTER_FURNITURE: u8 = 252;

/// Hooks the NPC behaviour modules plug into (packages for the inn slice). Called on AI ticks, in id order.
pub trait Brain {
    fn decide(&mut self, state: &mut State, world: &mut dyn World, id: EntityId);
}

pub struct NoBrain;
impl Brain for NoBrain {
    fn decide(&mut self, _: &mut State, _: &mut dyn World, _: EntityId) {}
}

fn finite_unit(v: f32) -> Option<f32> {
    if v.is_finite() {
        Some(v.clamp(-1.0, 1.0))
    } else {
        None
    }
}

fn apply_input(state: &mut State, world: &mut dyn World, inp: &Input, out: &mut Out) {
    apply(&mut Cx { state, world, out, client: inp.client, seq: inp.seq }, inp)
}

/// One input: a feature's is its own (features/); the core's are here. The server checks every input (a client is never
/// the only check): a client may only drive its own player (`Cx::own`, `Cx::drive`).
fn apply(cx: &mut Cx, inp: &Input) {
    match &inp.kind {
        InputKind::Feature(op) => op.apply(cx),
        InputKind::Spawn { entity, kind, form, pos, yaw, flags } => {
            if inp.client != SERVER {
                return cx.refuse(Why::NotYours);
            }
            if cx.state.entities.contains_key(entity) {
                return cx.refuse(Why::Exists);
            }
            let mut e = Entity::new(*entity, *kind, *form, *pos, *yaw);
            e.flags = *flags;
            cx.state.insert(e);
        }
        InputKind::Join { entity, form, pos, yaw } => {
            if cx.state.entities.contains_key(entity) {
                return cx.refuse(Why::Exists);
            }
            if !(pos.x.is_finite() && pos.y.is_finite() && pos.z.is_finite() && yaw.is_finite()) {
                return cx.refuse(Why::BadValue);
            }
            let mut e = Entity::new(*entity, Kind::Player, *form, *pos, dmath::wrap_pi(*yaw));
            e.client = inp.client;
            // not GROUNDED yet: the world's controller settles the body on its first tick (the standing-still
            // shortcut in locomote() only applies to a body the controller has already put on the ground)
            cx.state.insert(e);
            cx.out.emit(EventKind::Joined { client: inp.client, entity: *entity });
        }
        InputKind::Leave { entity } => match cx.state.entities.get(entity) {
            Some(e) if e.kind == Kind::Player && (e.client == inp.client || inp.client == SERVER) => {
                let client = e.client;
                cx.state.entities.remove(entity);
                for f in FEATURES {
                    if let Some(h) = f.on_leave {
                        h(cx.state, *entity);
                    }
                }
                cx.out.emit(EventKind::Left { client, entity: *entity });
            }
            Some(_) => cx.refuse(Why::NotYours),
            None => cx.refuse(Why::NoSuchEntity),
        },
        InputKind::Move { entity, fwd, strafe, yaw, run } => {
            if let Err(w) = cx.drive(*entity) {
                return cx.refuse(w);
            }
            let (Some(f), Some(s)) = (finite_unit(*fwd), finite_unit(*strafe)) else { return cx.refuse(Why::BadValue) };
            if !yaw.is_finite() {
                return cx.refuse(Why::BadValue);
            }
            let e = cx.state.entities.get_mut(entity).unwrap();
            e.intent.fwd = f;
            e.intent.strafe = s;
            e.intent.yaw = dmath::wrap_pi(*yaw);
            e.set(flag::RUN, *run);
            if e.kind == Kind::Npc {
                e.ai.mode = mode::FIGHT;
                e.set(flag::SEATED, false);
            }
        }
        InputKind::Activate { entity, target } => {
            if let Err(w) = cx.own(*entity) {
                return cx.refuse(w);
            }
            let tick = cx.state.tick;
            let Some(t) = cx.state.entities.get(target) else { return cx.refuse(Why::NoSuchEntity) };
            let (kind, disabled, locked) = (t.kind, t.has(flag::DISABLED), t.has(flag::LOCKED));
            if !matches!(kind, Kind::Door | Kind::Activator) {
                return cx.refuse(Why::NoSuchEntity);
            }
            // TESObjectDOOR::Activate (docs/re/INTERACTION.md 5): "if disabled: no"; a disabled reference is no target
            if disabled {
                return cx.refuse(Why::Disabled);
            }
            if !in_reach(cx.state, &*cx.world, *entity, *target) {
                return cx.refuse(Why::OutOfReach);
            }
            if kind == Kind::Activator {
                // ActivateRef: OnActivate is sent to the reference's scripts, then the base form's Activate. The sim only
                // orders the event; what the scripts do (their own state machines decide a race) is the host's.
                return cx.out.emit(EventKind::Activated { target: *target, by: *entity });
            }
            if locked {
                // a player holding the lock's key unlocks it and activates again (a feature's `unlock`: items); without it
                // the lock is a lockpick's (the Lockpick input) or stays shut
                if !FEATURES.iter().any(|f| f.unlock.is_some_and(|h| h(cx.state, *entity, *target))) {
                    return cx.refuse(Why::Locked);
                }
                cx.state.entities.get_mut(target).unwrap().set(flag::LOCKED, false);
            }
            for f in FEATURES {
                if let Some(h) = f.on_activate {
                    if h(cx, *entity, *target) {
                        return;
                    }
                }
            }
            let t = cx.state.entities.get_mut(target).unwrap();
            if tick < t.ai.until {
                return cx.refuse(Why::Busy);
            }
            let open = !t.has(flag::OPEN);
            t.set(flag::OPEN, open);
            t.ai.until = tick + DOOR_BUSY_TICKS;
            cx.out.emit(EventKind::Door { door: *target, open, by: *entity });
        }
        InputKind::Flag { entity, flag: f, on } => {
            if inp.client != SERVER {
                return cx.refuse(Why::NotYours);
            }
            if *f & !(flag::OPEN | flag::LOCKED | flag::DISABLED) != 0 || f.count_ones() != 1 {
                return cx.refuse(Why::BadValue);
            }
            let Some(e) = cx.state.entities.get_mut(entity) else { return cx.refuse(Why::NoSuchEntity) };
            let was = e.has(*f);
            e.set(*f, *on);
            if *f == flag::OPEN && was != *on && e.kind == Kind::Door {
                cx.out.emit(EventKind::Door { door: *entity, open: *on, by: 0 });
            }
        }
        InputKind::Place { entity, pos, yaw } => {
            if inp.client != SERVER {
                return cx.refuse(Why::NotYours);
            }
            if !(pos.x.is_finite() && pos.y.is_finite() && pos.z.is_finite() && yaw.is_finite()) {
                return;
            }
            // a player (its game's report), or an NPC on its feet (the server's story guard puts a story NPC lost to
            // physical play back where it stood: server/storyragdoll.rs); never a ragdoll (its bones are the physics')
            if let Some(e) = cx.state.entities.get_mut(entity).filter(|e| e.kind == Kind::Player || (e.kind == Kind::Npc && !e.has(flag::RAGDOLL))) {
                e.pos = *pos;
                e.yaw = dmath::wrap_pi(*yaw);
                e.intent = crate::state::Intent { fwd: 0.0, strafe: 0.0, yaw: e.yaw };
                e.vel = Vec3::ZERO;
                // the support is found again where it was put (else one placed in the air stands there, "on the ground")
                e.set(flag::GROUNDED, false);
            }
        }
        InputKind::Activity { entity, kind, target, pos, furniture } => {
            if inp.client != SERVER {
                return cx.refuse(Why::NotYours);
            }
            if let Some(e) = cx.state.entities.get_mut(entity).filter(|e| e.kind == Kind::Npc) {
                if *kind == ENTER_FURNITURE && pos.x.is_finite() && pos.y.is_finite() && pos.z.is_finite() {
                    // at the furniture's entry point: the engine's entry animation carries the actor onto the marker
                    // (no walking through the furniture's collision)
                    e.ai.mode = mode::ACTIVITY;
                    e.ai.target = *target;
                    e.ai.goal = *pos;
                    e.pos = *pos;
                    e.vel = Vec3::ZERO;
                    e.set(flag::FURN_TARGET, true);
                    e.set(flag::SEATED, true);
                } else if *kind == 255 {
                    e.set(flag::SEATED, false);
                    e.set(flag::RUN, false); // (r850)
                    pace_flags(e, *kind);
                    e.ai.mode = mode::PACKAGE_HOLD;
                } else if pos.x.is_finite() && pos.y.is_finite() && pos.z.is_finite() {
                    if e.ai.target != *target {
                        e.set(flag::SEATED, false); // a new target: out of the old furniture first
                    }
                    e.ai.mode = mode::ACTIVITY;
                    e.ai.target = *target;
                    e.ai.goal = *pos;
                    e.set(flag::FURN_TARGET, *furniture);
                    e.set(flag::RUN, matches!(*kind, crate::brain::KIND_TRAVEL_RUN | crate::brain::KIND_TRAVEL_OWN_RUN)); // (r850)
                    pace_flags(e, *kind);
                }
            }
        }
        InputKind::Package { entity, package } => {
            if inp.client != SERVER {
                return cx.refuse(Why::NotYours);
            }
            if let Some(e) = cx.state.entities.get_mut(entity).filter(|e| e.kind == Kind::Npc) {
                e.ai.mode = mode::PACKAGE_HOLD;
                e.ai.target = *package;
                e.vel = Vec3::ZERO;
            }
        }
    }
}

fn test_wander(state: &mut State, id: EntityId) {
    let tick = state.tick;
    let (home, until) = {
        let e = &state.entities[&id];
        (e.ai.home, e.ai.until)
    };
    if tick >= until {
        let mut r = state.rng(id, crate::rng::stream::AI);
        let a = r.range_f32(-dmath::PI, dmath::PI);
        let rad = r.range_f32(0.0, 300.0);
        let dur = r.range_i32(54, 270) as Tick;
        drop(r);
        let e = state.entities.get_mut(&id).unwrap();
        e.ai.goal = Vec3::new(home.x + rad * dmath::sin(a), home.y + rad * dmath::cos(a), home.z);
        e.ai.until = tick + dur;
    }
}

/// Every tick: the desired velocity from intent or AI, then the world moves the body.
fn locomote(state: &mut State, world: &mut dyn World, id: EntityId) {
    let e = state.entities.get_mut(&id).unwrap();
    if e.has(flag::DEAD) || e.has(flag::RAGDOLL) {
        e.vel = Vec3::ZERO; // (a ragdoll's place follows its bones: phys.rs)
        return;
    }
    let want = match e.kind {
        Kind::Player | Kind::Npc if e.kind == Kind::Player || e.ai.mode == mode::FIGHT => {
            let speed = match (e.kind, e.has(flag::RUN)) {
                (Kind::Player, true) => RUN,
                (Kind::Player, false) => WALK,
                (_, true) => NPC_RUN,
                (_, false) => NPC_WALK,
            };
            let (s, c) = dmath::sin_cos(e.intent.yaw);
            let (f, st) = (e.intent.fwd, e.intent.strafe);
            let m = dmath::sqrt(f * f + st * st);
            let k = if m > 1.0 { speed / m } else { speed };
            e.yaw = e.intent.yaw;
            // Skyrim heading: forward is (sin yaw, cos yaw), right is (cos yaw, -sin yaw)
            Vec3::new((f * s + st * c) * k, (f * c - st * s) * k, 0.0)
        }
        Kind::Npc if e.ai.mode == mode::TEST_WANDER => {
            let d = e.ai.goal.sub(e.pos);
            let dist = d.len_xy();
            if dist > 8.0 {
                e.yaw = dmath::atan2(d.x, d.y);
                let k = WALK.min(dist / DT) / dist;
                Vec3::new(d.x * k, d.y * k, 0.0)
            } else {
                Vec3::ZERO
            }
        }
        Kind::Npc if e.ai.mode == mode::PACKAGE_HOLD => return, // holds its placed pose (the procedure isn't decompiled)
        Kind::Npc if e.ai.mode == mode::ACTIVITY => {
            if e.has(flag::SEATED) {
                e.vel = Vec3::ZERO;
                return; // in its furniture: the engine in each game plays it
            }
            let d = e.ai.goal.sub(e.pos);
            let dist = d.len_xy();
            if dist <= ARRIVE && e.has(flag::FURN_TARGET) {
                // taking the furniture puts the actor on it (the engine's sit moves it to the marker): the NPC's
                // place is the furniture's, so every game drives its puppet onto the seat, not short of it
                e.vel = Vec3::ZERO;
                e.set(flag::SEATED, true);
                e.pos = e.ai.goal;
                return;
            }
            if dist <= ARRIVE {
                if e.has(flag::GROUNDED) || !walker_settles_on() {
                    e.vel = Vec3::ZERO;
                    return;
                }
                Vec3::ZERO // (r945) not on the ground yet: the controller is run for it as for every body (it falls)
            } else {
                e.yaw = dmath::atan2(d.x, d.y);
                let k = activity_pace(e).min(dist / DT) / dist;
                Vec3::new(d.x * k, d.y * k, 0.0)
            }
        }
        Kind::Npc => e.vel, // set by a brain this tick (or zero)
        _ => return,
    };
    if want == Vec3::ZERO && e.has(flag::GROUNDED) && e.vel == Vec3::ZERO && !world.wakes(e.pos) {
        e.vel = Vec3::ZERO; // standing still on the ground: nothing for the controller to do, unless a collider next to it changed this tick (World::wakes) or it is still moving
        return;
    }
    // the controller gets the desired horizontal velocity and the body's own vertical speed (it falls, or the ground's
    // plane holds it: charproxy.rs); before the engine's controller the vertical restarted at 0 every tick
    let want = Vec3::new(want.x, want.y, e.vel.z);
    let (pos, vel, grounded) = world.move_character(id, e.pos, want, e.has(flag::GROUNDED), DT);
    let e = state.entities.get_mut(&id).unwrap();
    e.pos = pos;
    e.vel = vel;
    e.set(flag::GROUNDED, grounded);
}

/// (r959, 22 Dec 2026, `SK_LEAVES_SEAT`, default on; 0: as before, it stands on the marker for good) An NPC that got up on a furniture's
/// marker with no path from there goes out at the furniture's entry point (`nav::furniture::entry_point`, the way it went in: the engine's
/// exit animation carries it off the marker as the entry one carries it on). Origin: Kynesgrove's 0006AF4B, whose seat 0006AF4C is a stone's
/// middle, off the navmesh. A stand-in: which side the engine's exit takes is not decompiled, and it is asked for only where the path fails.
pub fn leaves_seat_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    LEAVES_SEAT.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_LEAVES_SEAT").map_or(true, |v| v != "0")))
}
thread_local! {
    static LEAVES_SEAT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r959) Tests: `SK_LEAVES_SEAT` for this thread alone (None: the environment's).
pub fn set_leaves_seat(v: Option<bool>) {
    LEAVES_SEAT.set(v);
}
/// (r945, `SK_WALKER_SETTLES`, default on; 0: as before, it hangs there) A walker placed over the ground falls to it before it can have a
/// path: the engine steps every loaded actor's controller each frame (docs/re/CHARCTL.md, "at rest": there is no test that skips one),
/// where the sim holds an NPC with no walk yet at its placed pose. Origin: Whiterun's 00037070, placed 308 units over the street: no path
/// from there, so no walk, so he was never let down.
pub fn walker_settles_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    WALKER_SETTLES.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_WALKER_SETTLES").map_or(true, |v| v != "0")))
}
thread_local! {
    static WALKER_SETTLES: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (r945) Tests: `SK_WALKER_SETTLES` for this thread alone, as its tests run beside others (None: the environment's).
pub fn set_walker_settles(v: Option<bool>) {
    WALKER_SETTLES.set(v);
}

/// (bosgame irileth-walk-end) The pace flags of an activity of `kind` (none: no package speed of its own).
fn pace_flags(e: &mut Entity, kind: u8) {
    use crate::brain::{KIND_TRAVEL_FAST_WALK, KIND_TRAVEL_JOG, KIND_TRAVEL_WALK};
    e.set(flag::PACE_JOG, matches!(kind, KIND_TRAVEL_JOG | KIND_TRAVEL_WALK));
    e.set(flag::PACE_FAST_WALK, matches!(kind, KIND_TRAVEL_FAST_WALK | KIND_TRAVEL_WALK));
}

/// (r850) An NPC's pace on an activity's walk: NPC_RUN while its procedure has it run (KIND_TRAVEL_RUN), its package's own speed where that
/// has one (KIND_TRAVEL_JOG and the two beside it), else WALK: a STAND-IN, a player's measured walk. The engine walks an NPC whose
/// package names no speed at NPC_WALK (docs/re/AI.md 7, "The speed").
fn activity_pace(e: &Entity) -> f32 {
    match (e.has(flag::RUN), e.has(flag::PACE_JOG), e.has(flag::PACE_FAST_WALK)) {
        (true, _, _) => NPC_RUN,
        (_, true, true) => NPC_WALK,
        (_, true, false) => NPC_JOG,
        (_, false, true) => NPC_FAST_WALK,
        _ => WALK,
    }
}

/// The controller move `locomote` will ask for this entity if nothing changes it first: `(id, pos, want, DT)`. It only
/// predicts (a wrong guess costs a recomputation, never a different result), so it may be simpler than `locomote`, but it
/// mirrors it so the guesses hit.
fn move_request(e: &Entity) -> Option<crate::world::MoveReq> {
    if e.has(flag::DEAD) {
        return None;
    }
    let want = match e.kind {
        Kind::Player => {
            let speed = if e.has(flag::RUN) { RUN } else { WALK };
            let (s, c) = dmath::sin_cos(e.intent.yaw);
            let (f, st) = (e.intent.fwd, e.intent.strafe);
            let m = dmath::sqrt(f * f + st * st);
            let k = if m > 1.0 { speed / m } else { speed };
            Vec3::new((f * s + st * c) * k, (f * c - st * s) * k, 0.0)
        }
        Kind::Npc if e.ai.mode == mode::TEST_WANDER => {
            let d = e.ai.goal.sub(e.pos);
            let dist = d.len_xy();
            if dist > 8.0 {
                let k = WALK.min(dist / DT) / dist;
                Vec3::new(d.x * k, d.y * k, 0.0)
            } else {
                Vec3::ZERO
            }
        }
        Kind::Npc if e.ai.mode == mode::PACKAGE_HOLD => return None,
        Kind::Npc if e.ai.mode == mode::ACTIVITY => {
            if e.has(flag::SEATED) {
                return None;
            }
            let d = e.ai.goal.sub(e.pos);
            let dist = d.len_xy();
            if dist <= ARRIVE {
                return None;
            }
            let k = activity_pace(e).min(dist / DT) / dist;
            Vec3::new(d.x * k, d.y * k, 0.0)
        }
        Kind::Npc => e.vel,
        _ => return None,
    };
    if want == Vec3::ZERO && e.has(flag::GROUNDED) && e.vel.z == 0.0 {
        return None;
    }
    Some((e.id, e.pos, Vec3::new(want.x, want.y, e.vel.z), e.has(flag::GROUNDED), DT))
}

/// Simulate one tick. `inputs` are this tick's stamped inputs (any order; applied by seq). Events are appended.
pub fn step(state: &mut State, world: &mut dyn World, brain: &mut dyn Brain, inputs: &[Input], events: &mut Vec<Event>) {
    let _w = crate::worklog::span("sim step", String::new); // (bosgame tick-cost: a measure)
    let tick = state.tick;
    state.rng_n.clear();
    let mut out = Out::new(tick, events);
    let mut ordered: Vec<&Input> = inputs.iter().collect();
    ordered.sort_by_key(|i| i.seq);
    for inp in ordered {
        debug_assert_eq!(inp.tick, tick, "input stamped for another tick");
        apply_input(state, world, inp, &mut out);
    }
    world.sync(state);
    // The moves phase: every character's controller move as the loop below will ask for it, handed to the world ahead so it
    // can compute them in parallel against the static world (phys.rs `set_move_threads`). The loop still steps each entity
    // in id order (swing, AI, move); a move whose inputs a swing or an AI decision changed meanwhile is computed again
    // there. So the results are the single-threaded ones by construction (tests/par_moves.rs).
    if crate::phys::move_threads() > 1 {
        let reqs: Vec<crate::world::MoveReq> = state.entities.values().filter_map(move_request).collect();
        world.prefetch_moves(&reqs);
    }
    let ids: Vec<EntityId> = state.entities.keys().copied().collect();
    for &id in &ids {
        if !state.entities.contains_key(&id) {
            continue;
        }
        for f in FEATURES {
            if let Some(h) = f.tick_entity {
                h(&mut Cx { state, world, out: &mut out, client: SERVER, seq: 0 }, id);
            }
        }
        if tick % AI_EVERY == 0 && state.entities[&id].kind == Kind::Npc {
            if state.entities[&id].ai.mode == mode::TEST_WANDER {
                test_wander(state, id);
            } else {
                brain.decide(state, world, id);
            }
        }
        if state.entities.contains_key(&id) {
            locomote(state, world, id);
        }
    }
    for f in FEATURES {
        if let Some(h) = f.tick_moved {
            h(&mut Cx { state, world, out: &mut out, client: SERVER, seq: 0 });
        }
    }
    world.post_step(state);
    for f in FEATURES {
        if let Some(h) = f.tick_end {
            h(&mut Cx { state, world, out: &mut out, client: SERVER, seq: 0 });
        }
    }
    state.tick = tick + 1;
}

/// How far ahead of the feet the hand that presses Activate is (docs/re/INTERACTION.md 12: measured, 27.8).
const HAND_AHEAD: f32 = 27.8;
/// The player's height the reach is measured over (the hull's top, 128: the human controller).
const REACH_HEIGHT: f32 = 128.0;

/// Whether `entity` can activate `target`: the engine's activation is a sphere cast from the hand along the view with length
/// `fActivatePickLength` (180) against the target's COLLISION (`CrossHairPickData::Pick`, INTERACTION.md 12), not to its
/// reference origin. So for a door the world's panels decide: the nearest point of the door's collision to the reaching body (the
/// segment feet to head, shifted `HAND_AHEAD` forward) within 180. Without collision for the door (the Open world, a loose
/// placement) the origin stands in, as before. Anything but a door is measured to its origin.
pub fn in_reach(state: &State, world: &dyn World, entity: EntityId, target: EntityId) -> bool {
    let (Some(a), Some(t)) = (state.entities.get(&entity), state.entities.get(&target)) else { return false };
    if t.kind == Kind::Door {
        let ahead = Vec3::new(dmath::sin(a.yaw) * HAND_AHEAD, dmath::cos(a.yaw) * HAND_AHEAD, 0.0);
        let (lo, hi) = (a.pos.add(ahead), a.pos.add(ahead).add(Vec3::new(0.0, 0.0, REACH_HEIGHT)));
        if let Some(d) = world.door_distance(lo, hi, t.form) {
            return d <= ACTIVATE_REACH;
        }
    }
    t.pos.sub(a.pos).len() <= ACTIVATE_REACH
}
