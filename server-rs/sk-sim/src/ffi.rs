//! The narrow C ABI the SKSE plugin calls (replication.md §1e: step, apply, state_at, rewind, hash). Header:
//! client/src/sim/sk_sim.h. Everything crosses as plain integers, floats and canonical byte buffers (codec.rs), so the
//! C++ side never sees a Rust type. Every function is safe to call with a null handle (it returns 0 / false).

use crate::codec::{R, W};
use crate::input::Input;
use crate::predict::Predictor;
use crate::replay::{replay, Log};
use crate::sim::NoBrain;
use crate::state::State;
use crate::world::Open;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::slice;

/// Never let a panic cross into the game: it would abort the process. A panic returns `fallback` instead.
fn guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

pub struct SkSim {
    p: Predictor,
}

unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if ptr.is_null() || len == 0 {
        &[]
    } else {
        slice::from_raw_parts(ptr, len)
    }
}

/// Copy `src` into the caller's buffer; returns the size needed (the caller retries with a bigger buffer if
/// that's more than `cap`).
unsafe fn give(src: &[u8], out: *mut u8, cap: usize) -> usize {
    if !out.is_null() && cap >= src.len() {
        std::ptr::copy_nonoverlapping(src.as_ptr(), out, src.len());
    }
    src.len()
}

#[no_mangle]
pub extern "C" fn sk_sim_hash() -> u64 {
    crate::SIM_HASH
}

#[no_mangle]
pub extern "C" fn sk_sim_tick_hz() -> u32 {
    crate::sim::TICK_HZ
}

/// A new sim at tick 0 with an empty Open world.
#[no_mangle]
pub extern "C" fn sk_sim_new(seed: u64) -> *mut SkSim {
    Box::into_raw(Box::new(SkSim { p: Predictor::new(State::new(seed)) }))
}

/// A sim from a snapshot (State::encode); null if it doesn't decode.
#[no_mangle]
pub unsafe extern "C" fn sk_sim_from_snapshot(snap: *const u8, len: usize) -> *mut SkSim {
    guard(std::ptr::null_mut(), || {
        match State::decode(bytes(snap, len)) {
            Ok(s) => Box::into_raw(Box::new(SkSim { p: Predictor::new(s) })),
            Err(_) => std::ptr::null_mut(),
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn sk_sim_free(sim: *mut SkSim) {
    if !sim.is_null() {
        drop(Box::from_raw(sim));
    }
}

/// Queue one encoded input (Input::encode). Returns false if it doesn't decode or lies before the history.
#[no_mangle]
pub unsafe extern "C" fn sk_sim_apply(sim: *mut SkSim, input: *const u8, len: usize) -> bool {
    guard(false, || {
        let Some(s) = sim.as_mut() else { return false };
        let mut r = R::new(bytes(input, len));
        match Input::decode(&mut r) {
            Ok(i) if r.done() => s.p.apply(i),
            _ => false,
        }
    })
}

/// Simulate n ticks.
#[no_mangle]
pub unsafe extern "C" fn sk_sim_step(sim: *mut SkSim, n: u32) {
    guard((), || {
        if let Some(s) = sim.as_mut() {
            s.p.step(n)
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn sk_sim_tick(sim: *const SkSim) -> u64 {
    sim.as_ref().map_or(0, |s| s.p.state.tick)
}

/// The hash of the state at the start of `tick` (now or within the 2 s history); 0 if unknown.
#[no_mangle]
pub unsafe extern "C" fn sk_sim_state_at(sim: *const SkSim, tick: u64) -> u64 {
    sim.as_ref().and_then(|s| s.p.hash_at(tick)).unwrap_or(0)
}

/// The current state's canonical bytes; returns the size needed.
#[no_mangle]
pub unsafe extern "C" fn sk_sim_snapshot(sim: *const SkSim, out: *mut u8, cap: usize) -> usize {
    guard(0, || {
        match sim.as_ref() {
            Some(s) => give(&s.p.state.encode(), out, cap),
            None => 0,
        }
    })
}

/// Rewind to the server's state (a snapshot at its tick T) and replay the local inputs to now. Returns 1 if a
/// correction was taken, 0 if the local run already agreed, -1 if the snapshot doesn't decode.
#[no_mangle]
pub unsafe extern "C" fn sk_sim_rewind(sim: *mut SkSim, snap: *const u8, len: usize) -> i32 {
    guard(-1, || {
        let Some(s) = sim.as_mut() else { return -1 };
        match State::decode(bytes(snap, len)) {
            Ok(st) => s.p.rewind(st) as i32,
            Err(_) => -1,
        }
    })
}

/// One entity's view for the renderer.
#[repr(C)]
#[derive(Default)]
pub struct SkEntityView {
    pub kind: u8,
    pub form: u32,
    pub pos: [f32; 3],
    pub yaw: f32,
    pub vel: [f32; 3],
    pub health: f32,
    pub flags: u32,
    pub ai_mode: u8,
}

#[no_mangle]
pub unsafe extern "C" fn sk_sim_entity(sim: *const SkSim, id: u32, out: *mut SkEntityView) -> bool {
    let (Some(s), Some(o)) = (sim.as_ref(), out.as_mut()) else { return false };
    let Some(e) = s.p.state.entities.get(&id) else { return false };
    *o = SkEntityView { kind: e.kind as u8, form: e.form, pos: [e.pos.x, e.pos.y, e.pos.z], yaw: e.yaw, vel: [e.vel.x, e.vel.y, e.vel.z], health: e.health, flags: e.flags, ai_mode: e.ai.mode };
    true
}

/// A flat event for C: `kind` is the event's code (1 joined, 2 left, 3 door, 4 refused, 5 swing, 6 hit, 7 miss, 8 cell,
/// 9 trigger, 10 activated, 11 ragdoll, 12 stagger, 13 recoil, 14 death, 15 block, 16 lock; each declared with its type,
/// features/mod.rs the registry), the fields each event's `Ev::flat`. Hit: `c` = kind | blocked << 8, `f` damage, `g`
/// health; the stagger magnitude arrives as its own Stagger event.
#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct SkEvent {
    pub tick: u64,
    pub seq: u32,
    pub kind: u8,
    pub a: u32,
    pub b: u32,
    pub c: u64,
    pub f: f32,
    pub g: f32,
}

/// One event as the plugin sees it (`SkEvent`).
pub fn flat(e: &crate::input::Event) -> SkEvent {
    let f = e.kind.flat();
    SkEvent { tick: e.tick, seq: e.seq, kind: e.kind.code() as u8, a: f.a, b: f.b, c: f.c, f: f.f, g: f.g }
}

/// Drain up to `cap` events into `out`; returns how many were written (the rest stay queued).
#[no_mangle]
pub unsafe extern "C" fn sk_sim_events(sim: *mut SkSim, out: *mut SkEvent, cap: usize) -> usize {
    guard(0, || {
        let Some(s) = sim.as_mut() else { return 0 };
        if out.is_null() {
            return s.p.events.len();
        }
        let n = cap.min(s.p.events.len());
        let taken: Vec<_> = s.p.events.drain(..n).collect();
        for (k, e) in taken.into_iter().enumerate() {
            *out.add(k) = flat(&e);
        }
        n
    })
}

#[no_mangle]
pub unsafe extern "C" fn sk_sim_corrections(sim: *const SkSim) -> u64 {
    sim.as_ref().map_or(0, |s| s.p.corrections)
}

/// Replay a whole log (Log::encode) in the Open world and write its per-tick hash trail; returns the number of
/// ticks (the trail's length), or 0 if the log doesn't decode. The DLL-against-Linux test calls this on both builds.
#[no_mangle]
pub unsafe extern "C" fn sk_sim_replay_log(log: *const u8, len: usize, trail: *mut u64, cap: usize) -> usize {
    guard(0, || {
        let Ok(log) = Log::decode(bytes(log, len)) else { return 0 };
        if log.world_id != 0 {
            return 0;
        }
        let t = replay(&log, &mut Open, &mut NoBrain);
        if !trail.is_null() {
            for (i, h) in t.iter().take(cap).enumerate() {
                *trail.add(i) = *h;
            }
        }
        t.len()
    })
}

/// Encode a Move input (so the plugin needn't know the codec): returns the size needed.
#[no_mangle]
pub unsafe extern "C" fn sk_sim_encode_move(tick: u64, seq: u64, client: u32, entity: u32, fwd: f32, strafe: f32, yaw: f32, run: bool, out: *mut u8, cap: usize) -> usize {
    let mut w = W::default();
    Input { tick, seq, client, kind: crate::input::InputKind::Move { entity, fwd, strafe, yaw, run } }.encode(&mut w);
    give(&w.b, out, cap)
}

/// Encode an Activate input.
#[no_mangle]
pub unsafe extern "C" fn sk_sim_encode_activate(tick: u64, seq: u64, client: u32, entity: u32, target: u32, out: *mut u8, cap: usize) -> usize {
    let mut w = W::default();
    Input { tick, seq, client, kind: crate::input::InputKind::Activate { entity, target } }.encode(&mut w);
    give(&w.b, out, cap)
}

/// Encode a Swing input.
#[no_mangle]
pub unsafe extern "C" fn sk_sim_encode_swing(tick: u64, seq: u64, client: u32, entity: u32, target: u32, out: *mut u8, cap: usize) -> usize {
    let mut w = W::default();
    Input { tick, seq, client, kind: crate::features::combat::op::Swing { entity, target }.into() }.encode(&mut w);
    give(&w.b, out, cap)
}

unsafe fn cstr<'a>(p: *const std::os::raw::c_char) -> Option<&'a str> {
    if p.is_null() {
        None
    } else {
        std::ffi::CStr::from_ptr(p).to_str().ok()
    }
}

/// Give the predictor its region's collision (a `<site>-col.npz`). False if it doesn't load.
#[no_mangle]
pub unsafe extern "C" fn sk_sim_set_cell(sim: *mut SkSim, npz_path: *const std::os::raw::c_char) -> bool {
    guard(false, || {
        let (Some(s), Some(path)) = (sim.as_mut(), cstr(npz_path)) else { return false };
        match crate::npz::CellCollision::load(std::path::Path::new(path)) {
            Ok(c) => {
                s.p.world = Box::new(crate::phys::CellWorld::new(&c));
                true
            }
            Err(_) => false,
        }
    })
}

/// Replay a log in a cell's collision (the DLL-against-Linux test with physics).
#[no_mangle]
pub unsafe extern "C" fn sk_sim_replay_log_cell(log: *const u8, len: usize, npz_path: *const std::os::raw::c_char, trail: *mut u64, cap: usize) -> usize {
    guard(0, || {
        let Ok(log) = Log::decode(bytes(log, len)) else { return 0 };
        let Some(path) = cstr(npz_path) else { return 0 };
        let Ok(cell) = crate::npz::CellCollision::load(std::path::Path::new(path)) else { return 0 };
        let mut world = crate::phys::CellWorld::new(&cell);
        if crate::world::World::identity(&world) != log.world_id {
            return 0;
        }
        let t = replay(&log, &mut world, &mut NoBrain);
        if !trail.is_null() {
            for (i, h) in t.iter().take(cap).enumerate() {
                *trail.add(i) = *h;
            }
        }
        t.len()
    })
}

// ---- the game's half of the sim protocol (client.rs) ---------------------------------------------------------------

pub struct SkClient {
    c: crate::client::SimClient,
    outgoing: std::collections::VecDeque<(String, String)>,
    effects: std::collections::VecDeque<crate::client::Effect>,
}

impl SkClient {
    fn pump(&mut self) {
        self.outgoing.extend(self.c.take_outgoing());
        self.effects.extend(self.c.take_effects());
    }
}

/// A new protocol client; `npz_path` is the region's collision cache (null: the Open world).
#[no_mangle]
pub unsafe extern "C" fn sk_client_new(npz_path: *const std::os::raw::c_char) -> *mut SkClient {
    guard(std::ptr::null_mut(), || {
        let world: Option<Box<dyn crate::world::World>> = cstr(npz_path)
            .and_then(|p| crate::npz::CellCollision::load(std::path::Path::new(p)).ok())
            .map(|c| Box::new(crate::phys::CellWorld::new(&c)) as Box<dyn crate::world::World>);
        Box::into_raw(Box::new(SkClient { c: crate::client::SimClient::new(world), outgoing: Default::default(), effects: Default::default() }))
    })
}

#[no_mangle]
pub unsafe extern "C" fn sk_client_free(c: *mut SkClient) {
    if !c.is_null() {
        drop(Box::from_raw(c));
    }
}

/// The `hello` payload (SIM_HASH) into `out`; returns its length (the size needed).
#[no_mangle]
pub unsafe extern "C" fn sk_client_hello(c: *mut SkClient, now_s: f64, out: *mut u8, cap: usize) -> usize {
    guard(0, || match c.as_mut() {
        Some(c) => give(c.c.hello(now_s).as_bytes(), out, cap),
        None => 0,
    })
}

/// A `shieldkin.sim` ModEvent from the server.
#[no_mangle]
pub unsafe extern "C" fn sk_client_on_event(c: *mut SkClient, name: *const std::os::raw::c_char, payload: *const std::os::raw::c_char, now_s: f64) {
    guard((), || {
        if let (Some(c), Some(n), Some(p)) = (c.as_mut(), cstr(name), cstr(payload)) {
            c.c.on_event(n, p, now_s);
            c.pump();
        }
    })
}

/// Every frame.
#[no_mangle]
pub unsafe extern "C" fn sk_client_update(c: *mut SkClient, now_s: f64) {
    guard((), || {
        if let Some(c) = c.as_mut() {
            c.c.update(now_s);
            c.pump();
        }
    })
}

/// The local player activated a door (server/load-order form id): true when the sim predicted it (a server-driven door).
#[no_mangle]
pub unsafe extern "C" fn sk_client_activate(c: *mut SkClient, door_form: u32, now_s: f64) -> bool {
    guard(false, || match c.as_mut() {
        Some(c) => {
            let ok = c.c.activate(door_form, now_s);
            c.pump();
            ok
        }
        None => false,
    })
}

/// The local player swung at an actor (form id): true when the sim predicted it (a server-driven actor).
#[no_mangle]
pub unsafe extern "C" fn sk_client_swing(c: *mut SkClient, target_form: u32, now_s: f64) -> bool {
    guard(false, || match c.as_mut() {
        Some(c) => {
            let ok = c.c.swing(target_form, now_s);
            c.pump();
            ok
        }
        None => false,
    })
}

/// The words of `shout` the server gave this game's player (0: none; the game shouts as vanilla).
#[no_mangle]
pub unsafe extern "C" fn sk_client_shout_words(c: *const SkClient, shout: u32) -> u8 {
    c.as_ref().map_or(0, |c| c.c.shout_words(shout))
}

/// The local player's shout fired (SimClient::shout). True: sent.
#[no_mangle]
pub unsafe extern "C" fn sk_client_shout(c: *mut SkClient, shout: u32, held_ms: u32, yaw: f32, pitch: f32, now_s: f64) -> bool {
    guard(false, || match c.as_mut() {
        Some(c) => {
            let ok = c.c.shout(shout, held_ms, yaw, pitch, now_s);
            c.pump();
            ok
        }
        None => false,
    })
}

/// The local player attacked an actor (form id): Attack (input 16), `kind` 0 light 1 power 2 bash 3 power bash, `left`
/// the left hand. True: sent (and predicted when this game predicts).
#[no_mangle]
pub unsafe extern "C" fn sk_client_attack(c: *mut SkClient, target_form: u32, kind: u8, left: bool, now_s: f64) -> bool {
    guard(false, || match c.as_mut() {
        Some(c) => {
            let ok = c.c.attack(target_form, kind, left, now_s);
            c.pump();
            ok
        }
        None => false,
    })
}

/// The local player raised (`on`) or lowered its guard: Block (input 17). Sent, and predicted when this game predicts:
/// its Block effect (14) shows at once on the player (0x14), and is undone with the fighter's own state when the server
/// refuses it (busy swinging, staggered). True: sent.
#[no_mangle]
pub unsafe extern "C" fn sk_client_block(c: *mut SkClient, on: bool, now_s: f64) -> bool {
    guard(false, || match c.as_mut() {
        Some(c) => {
            let ok = c.c.block(on, now_s);
            c.pump();
            ok
        }
        None => false,
    })
}

#[no_mangle]
pub unsafe extern "C" fn sk_client_is_driven(c: *const SkClient, form: u32) -> bool {
    c.as_ref().is_some_and(|c| c.c.driven.contains(&form))
}

/// The next message to send to the server as a `shieldkin.sim` ModEvent: 1 written, 0 none, -1 a buffer too small
/// (the message stays queued).
#[no_mangle]
pub unsafe extern "C" fn sk_client_next_outgoing(c: *mut SkClient, name: *mut u8, name_cap: usize, payload: *mut u8, payload_cap: usize) -> i32 {
    guard(0, || {
        let Some(c) = c.as_mut() else { return 0 };
        let Some((n, p)) = c.outgoing.front() else { return 0 };
        if n.len() + 1 > name_cap || p.len() + 1 > payload_cap || name.is_null() || payload.is_null() {
            return -1;
        }
        std::ptr::copy_nonoverlapping(n.as_ptr(), name, n.len());
        *name.add(n.len()) = 0;
        std::ptr::copy_nonoverlapping(p.as_ptr(), payload, p.len());
        *payload.add(p.len()) = 0;
        c.outgoing.pop_front();
        1
    })
}

/// What to show: kind 1 door (form, open, rollback), 2 swing (form = target), 3 hit (by, form = target, health),
/// 4 miss (by, form = target), predicted; and the settled combat outcomes, the server's (client.rs `Combat`): 10 hit (by,
/// form = target, damage, health, hit_kind 0 light 1 power 2 bash 3 power bash 4 spell, blocked, magnitude = the hit's
/// stagger), 11 miss (by, form), 12 stagger (form, by, magnitude), 13 recoil (form, flag = large), 14 block (form,
/// flag = on), 15 death (form, by), 16 undo (form, health: a predicted hit of ours the server didn't confirm).
#[repr(C)]
#[derive(Default)]
pub struct SkEffect {
    pub kind: u8,
    pub form: u32,
    pub by: u32,
    pub open: u8,
    pub rollback: u8,
    pub health: f32,
    pub damage: f32,
    pub magnitude: f32,
    pub hit_kind: u8,
    pub blocked: u8,
    pub flag: u8,
}

#[no_mangle]
pub unsafe extern "C" fn sk_client_next_effect(c: *mut SkClient, out: *mut SkEffect) -> bool {
    guard(false, || {
        let (Some(c), Some(o)) = (c.as_mut(), out.as_mut()) else { return false };
        let Some(e) = c.effects.pop_front() else { return false };
        use crate::client::Effect;
        *o = match e {
            Effect::Door { form, open, rollback } => SkEffect { kind: 1, form, open: open as u8, rollback: rollback as u8, ..Default::default() },
            Effect::Swing { target } => SkEffect { kind: 2, form: target, ..Default::default() },
            Effect::Hit { by, target, health } => SkEffect { kind: 3, form: target, by, health, ..Default::default() },
            Effect::Miss { by, target } => SkEffect { kind: 4, form: target, by, ..Default::default() },
            Effect::Shout { by, shout, level, recovery_s, mine } => SkEffect { kind: 5, form: shout, by, open: level, rollback: mine as u8, health: recovery_s, ..Default::default() },
            Effect::Struck { by, target } => SkEffect { kind: 7, form: target, by, ..Default::default() },
            // our own blow's outcome: `rollback` 1 shown from the prediction (played), 2 the server's settled numbers for
            // a blow the prediction played (said and taken, not played again); 0 the server's settled outcome (played)
            Effect::Own(c, own) => {
                let mut o = combat_effect(c);
                o.rollback = match own {
                    crate::client::Own::Predicted => 1,
                    crate::client::Own::Settled => 2,
                };
                o
            }
            Effect::Combat(c) => combat_effect(c),
        };
        true
    })
}

fn combat_effect(c: crate::client::Combat) -> SkEffect {
                use crate::client::Combat;
                match c {
                    Combat::Hit { by, target, damage, health, kind, blocked, stagger } => {
                        SkEffect { kind: 10, form: target, by, damage, health, hit_kind: kind, blocked: blocked as u8, magnitude: stagger, ..Default::default() }
                    }
                    Combat::Miss { by, target } => SkEffect { kind: 11, form: target, by, ..Default::default() },
                    Combat::Stagger { entity, by, magnitude } => SkEffect { kind: 12, form: entity, by, magnitude, ..Default::default() },
                    Combat::Recoil { entity, large } => SkEffect { kind: 13, form: entity, flag: large as u8, ..Default::default() },
                    Combat::Block { entity, on } => SkEffect { kind: 14, form: entity, flag: on as u8, ..Default::default() },
                    Combat::Death { entity, by } => SkEffect { kind: 15, form: entity, by, ..Default::default() },
                    Combat::Undo { target, health } => SkEffect { kind: 16, form: target, health, ..Default::default() },
                    // the Rock (17): `magnitude` point_dv, `damage` dv, `health` the bearing (radians), `flag` the struck
                    // body, `open` the step in cm, `rollback` secs in hundredths (the struct's layout unchanged)
                    Combat::Rock { entity, by, body, dv, point_dv, bearing, step, secs } => SkEffect {
                        kind: 17,
                        form: entity,
                        by,
                        magnitude: point_dv,
                        damage: dv,
                        health: bearing,
                        flag: body,
                        open: (step * 100.0).round().clamp(0.0, 255.0) as u8,
                        rollback: (secs * 100.0).round().clamp(0.0, 255.0) as u8,
                        ..Default::default()
                    },
                }
}

#[repr(C)]
#[derive(Default)]
pub struct SkClientStats {
    /// predicting (connected, and the local world is the server's)
    pub ready: u8,
    /// connected to the server's sim (following it, predicting or not)
    pub connected: u8,
    pub refused: u8,
    pub rtt_ms: f32,
    pub relays: u64,
    pub hash_checks: u64,
    pub hash_mismatches: u64,
    pub corrections: u64,
    pub predicting_s: f64,
    pub following_s: f64,
}

#[no_mangle]
pub unsafe extern "C" fn sk_client_stats(c: *const SkClient, out: *mut SkClientStats) -> bool {
    let (Some(c), Some(o)) = (c.as_ref(), out.as_mut()) else { return false };
    let s = &c.c.stats;
    *o = SkClientStats { ready: c.c.ready() as u8, connected: c.c.connected() as u8, refused: c.c.refused.is_some() as u8, rtt_ms: (s.rtt_s * 1000.0) as f32, relays: s.relays, hash_checks: s.hash_checks, hash_mismatches: s.hash_mismatches, corrections: s.corrections, predicting_s: s.predicting_s, following_s: s.following_s };
    true
}

// ---------------------------------------------------------------- the body view (bodies.rs; header client/src/sim/sk_body.h)

pub struct SkBodyView {
    v: crate::bodies::View,
}

#[repr(C)]
#[derive(Default)]
pub struct SkBodyInfo {
    pub entity: u32,
    pub kind: u8,
    pub form: u32,
    pub skel: u32,
    pub flags: u8,
    pub nodes: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct SkNode {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
}

#[repr(C)]
#[derive(Default)]
pub struct SkBodyStats {
    pub frames: u64,
    pub rests: u64,
    pub syncs: u64,
    pub ends: u64,
    pub stale: u64,
    pub bad: u64,
}

#[no_mangle]
pub extern "C" fn sk_body_view_new() -> *mut SkBodyView {
    guard(std::ptr::null_mut(), || Box::into_raw(Box::new(SkBodyView { v: crate::bodies::View::default() })))
}

#[no_mangle]
pub unsafe extern "C" fn sk_body_view_free(v: *mut SkBodyView) {
    if !v.is_null() {
        guard((), || drop(Box::from_raw(v)));
    }
}

#[no_mangle]
pub unsafe extern "C" fn sk_body_view_on_event(v: *mut SkBodyView, name: *const std::os::raw::c_char, payload: *const std::os::raw::c_char, now_s: f64) {
    guard((), || {
        let (Some(v), Some(n), Some(p)) = (v.as_mut(), cstr(name), cstr(payload)) else { return };
        v.v.on_event(n, p, now_s);
    })
}

#[no_mangle]
pub unsafe extern "C" fn sk_body_view_on_message(v: *mut SkBodyView, msg: *const u8, len: usize, now_s: f64) {
    guard((), || {
        let Some(v) = v.as_mut() else { return };
        v.v.on_message(bytes(msg, len), now_s);
    })
}

#[no_mangle]
pub unsafe extern "C" fn sk_body_view_count(v: *const SkBodyView) -> usize {
    guard(0, || v.as_ref().map_or(0, |v| v.v.tracks.len()))
}

#[no_mangle]
pub unsafe extern "C" fn sk_body_view_info(v: *const SkBodyView, i: usize, out: *mut SkBodyInfo) -> bool {
    guard(false, || {
        let (Some(v), false) = (v.as_ref(), out.is_null()) else { return false };
        let Some((id, t)) = v.v.tracks.iter().nth(i) else { return false };
        let nodes = t.rest.as_ref().map(|r| r.1.len()).or_else(|| v.v.sample(*id, 0.0).map(|s| s.1.len())).unwrap_or(0);
        *out = SkBodyInfo { entity: *id, kind: t.kind, form: t.form, skel: t.skel, flags: t.flags, nodes: nodes as u32 };
        true
    })
}

#[no_mangle]
pub unsafe extern "C" fn sk_body_view_sample(v: *const SkBodyView, entity: u32, now_s: f64, out: *mut SkNode, cap: usize) -> usize {
    guard(0, || {
        let (Some(v), false) = (v.as_ref(), out.is_null()) else { return 0 };
        let Some((_, nodes)) = v.v.sample(entity, now_s) else { return 0 };
        let n = nodes.len().min(cap);
        for (k, nd) in nodes.iter().take(n).enumerate() {
            *out.add(k) = SkNode { pos: nd.pos, rot: nd.rot };
        }
        n
    })
}

/// The sync report's clock (tools/linux/gym/ragdoll_sync.py): the server tick this game shows bodies at for `now_s`
/// (-1: no frame yet), the first server tick it got for `entity` and the tick its `end` came at (0: none).
#[no_mangle]
pub unsafe extern "C" fn sk_body_view_ticks(v: *const SkBodyView, entity: u32, now_s: f64, out_render: *mut f64, out_first: *mut u64, out_end: *mut u64) -> bool {
    guard(false, || {
        let Some(v) = v.as_ref() else { return false };
        if !out_render.is_null() {
            *out_render = v.v.render_tick(now_s).unwrap_or(-1.0);
        }
        if !out_first.is_null() {
            *out_first = v.v.tracks.get(&entity).and_then(|t| t.first).unwrap_or(0);
        }
        if !out_end.is_null() {
            *out_end = v.v.ended_at(entity).unwrap_or(0);
        }
        true
    })
}

/// A recovering body's hand-back tick (bodies.rs F_RECOVER; 0: not recovering): KnockHoldRules.h RecoverWeight's end (round 25).
#[no_mangle]
pub unsafe extern "C" fn sk_body_view_recover_until(v: *const SkBodyView, entity: u32) -> u64 {
    guard(0, || v.as_ref().and_then(|v| v.v.tracks.get(&entity)).map_or(0, |t| t.recover_until))
}

/// (round 35) The server's get-up side from a body's last `end`: 1 the clip from his back, 0 from his front, -1 not sent.
#[no_mangle]
pub unsafe extern "C" fn sk_body_view_getup_side(v: *const SkBodyView, entity: u32) -> i32 {
    guard(-1, || v.as_ref().and_then(|v| v.v.getup_side(entity)).map_or(-1, |b| b as i32))
}

/// The server tick a body's get-up ends at (its last `end`'s get-up field; 0: none): the hand-back hold's end in every
/// game (BrawlBodies, KnockHoldRules.h HoldDone; ragdoll.md "Blend and sync, round 12").
#[no_mangle]
pub unsafe extern "C" fn sk_body_view_getup_end(v: *const SkBodyView, entity: u32) -> u64 {
    guard(0, || v.as_ref().and_then(|v| v.v.getup_end(entity)).unwrap_or(0))
}

#[no_mangle]
pub unsafe extern "C" fn sk_body_view_name(v: *const SkBodyView, skel: u32, bone: usize, out: *mut u8, cap: usize) -> usize {
    guard(0, || {
        let (Some(v), false) = (v.as_ref(), out.is_null() || cap == 0) else { return 0 };
        let Some(name) = v.v.names.get(&skel).and_then(|n| n.get(bone)) else { return 0 };
        let b = name.as_bytes();
        let n = b.len().min(cap - 1);
        std::ptr::copy_nonoverlapping(b.as_ptr(), out, n);
        *out.add(n) = 0;
        n
    })
}

#[no_mangle]
pub unsafe extern "C" fn sk_body_view_stats(v: *const SkBodyView, out: *mut SkBodyStats) -> bool {
    guard(false, || {
        let (Some(v), false) = (v.as_ref(), out.is_null()) else { return false };
        let s = &v.v.stats;
        *out = SkBodyStats { frames: s.frames, rests: s.rests, syncs: s.syncs, ends: s.ends, stale: s.stale, bad: s.bad };
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{flag, Entity, Kind, State};

    fn effects(c: *mut SkClient) -> Vec<SkEffect> {
        let mut v = Vec::new();
        let mut e = SkEffect::default();
        while unsafe { sk_client_next_effect(c, &mut e) } {
            v.push(std::mem::take(&mut e));
        }
        v
    }

    #[test]
    fn the_block_goes_out_through_the_c_abi_and_shows_on_our_player() {
        let mut st = State::new(1);
        let mut p = Entity::new(1, Kind::Player, 0x14, crate::Vec3::new(0.0, 0.0, 0.0), 0.0);
        p.set(flag::GROUNDED, true);
        p.client = 1;
        p.health = 100.0;
        st.insert(p);
        st.ext.combat.fighters.insert(1, crate::combat::Fighter::new(crate::combat::presets::preset("player-iron-sword").unwrap()));
        let c = unsafe { sk_client_new(std::ptr::null()) };
        let ev = |n: &str, p: &str, t: f64| {
            let (n, p) = (std::ffi::CString::new(n).unwrap(), std::ffi::CString::new(p).unwrap());
            unsafe { sk_client_on_event(c, n.as_ptr(), p.as_ptr(), t) }
        };
        ev("ok", "1 0 0 1", 0.0);
        ev("snap", &st.encode().iter().map(|b| format!("{b:02x}")).collect::<String>(), 0.0);
        for k in 0..10 {
            unsafe { sk_client_update(c, k as f64 / 54.0) };
        }
        let _ = effects(c);
        let out = |c: *mut SkClient| -> Vec<String> {
            let (mut n, mut pl) = (vec![0u8; 64], vec![0u8; 4096]);
            let mut v = Vec::new();
            while unsafe { sk_client_next_outgoing(c, n.as_mut_ptr(), n.len(), pl.as_mut_ptr(), pl.len()) } > 0 {
                v.push(String::from_utf8_lossy(&n[..n.iter().position(|&b| b == 0).unwrap()]).to_string());
            }
            v
        };
        let _ = out(c);
        assert!(unsafe { sk_client_block(c, true, 10.0 / 54.0) }, "the block is sent");
        assert!(out(c).iter().any(|n| n == "in"), "an input message went out");
        for k in 10..20 {
            unsafe { sk_client_update(c, k as f64 / 54.0) };
        }
        let e = effects(c);
        assert!(e.iter().any(|e| e.kind == 14 && e.form == 0x14 && e.flag == 1), "our block shows at once: {:?}", e.iter().map(|e| (e.kind, e.form, e.flag)).collect::<Vec<_>>());
        assert!(unsafe { sk_client_block(c, false, 20.0 / 54.0) });
        for k in 20..30 {
            unsafe { sk_client_update(c, k as f64 / 54.0) };
        }
        assert!(effects(c).iter().any(|e| e.kind == 14 && e.form == 0x14 && e.flag == 0), "and lowered");
        assert!(!unsafe { sk_client_block(std::ptr::null_mut(), true, 0.0) }, "no client: false, no crash");
        unsafe { sk_client_free(c) };
    }
}
