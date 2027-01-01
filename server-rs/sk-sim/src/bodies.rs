//! The body stream (replication.md §2 "Body stream"): the server's ragdolls and moving loose items, as every game
//! renders them. Model physics (phys.rs) decides where every bone and item is; this module turns that state into what
//! goes down the wire and back into a pose a game can show, the same code on the server (simhost.rs), the headless
//! bot games (shieldkin-simbot) and the plugin (ffi.rs, client/src/BrawlBodies.cpp).
//!
//! It rides its own message type, kBody (43, net/include/sk/net/Protocol.h): `u16 43, u8 kind, payload` with the kinds
//! below (KIND_POSE..KIND_SKEL) and the frame's own bytes as the payload (`message`, `View::on_message`). The ModEvent
//! form (`shieldkin.body <name> <hex>`, `View::on_event`) is kept for tools and tests.
//!
//! Delivery kinds (docs/design/delivery.md):
//! - `pose <frame hex>`: a **stream**, unreliable, latest wins: every awake ragdoll and moving item, every
//!   STREAM_EVERY ticks (18 Hz). A frame carries its tick; a game interpolates between the frames it got, DELAY_TICKS
//!   behind the newest server tick it has seen, and holds the newest when frames are lost.
//! - `rest <frame hex>`: a **fact**, reliable: the bodies that came to rest this tick, with their final pose (a corpse
//!   lies there from now on). It is the state's own: a game that joins or comes back gets it in `sync`.
//! - `sync <frame hex>`: reliable, to one game on hello and on entering the region: every ragdoll and loose item as
//!   it is now (the snapshot of this stream); the game replaces what it had.
//! - `end <entity>`: an **event**, reliable: a ragdoll ended (a knocked-down actor stood up) or a body left the
//!   region; the game hands the actor back to its engine and the stream (an end for a body it never had is a no-op).
//! - `skel <id> <name>|<name>|..`: reliable, on hello: the node names of a skeleton's bones in the frames' order, so a
//!   game needs no skeleton files of its own to drive a ragdoll.
//!
//! A frame holds, per body, its **nodes**' world poses in game units (the skeleton's bone nodes, not the rigid bodies:
//! the renderer drives the game's own skeleton; node = body x the import's node frame, ragdoll.rs `BodyDef::node`).
//! Positions are quantized to 1/16 unit relative to the body's first node, rotations to i16 per component: 14 bytes a
//! node, about 270 bytes for a human ragdoll (hex in a ModEvent: twice that; a binary message type would halve it).

use crate::codec::{DecodeError, R, W};
use crate::phys::UNITS_PER_M;
use crate::ragdoll::{Skeleton, Skeletons};
use crate::state::{flag, Entity, EntityId, RagdollState, State, Tick};
use std::collections::{BTreeMap, VecDeque};

pub const NS: &str = "shieldkin.body";
/// The body stream's message type (Protocol.h MsgType::kBody) and its kinds.
pub const MSG_BODY: u16 = 43;
pub const MSG_POSE: u8 = 1;
pub const MSG_REST: u8 = 2;
pub const MSG_SYNC: u8 = 3;
pub const MSG_END: u8 = 4;
pub const MSG_SKEL: u8 = 5;

/// A kBody message: the type, the kind, the payload (a frame's bytes, `end`'s entity ids as u32s, `skel`'s text).
pub fn message(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(3 + payload.len());
    v.extend_from_slice(&MSG_BODY.to_le_bytes());
    v.push(kind);
    v.extend_from_slice(payload);
    v
}

/// `end`'s payload: the tick it happened at (a stream frame from before it, still in flight, must not bring the body
/// back), then the entity ids.
pub fn end_payload(tick: Tick, ids: &[EntityId]) -> Vec<u8> {
    let mut v = tick.to_le_bytes().to_vec();
    v.extend(ids.iter().flat_map(|i| i.to_le_bytes()));
    v
}

/// The `end` message's get-up field: after the ids, END_GETUP and then one u32 per id, the server ticks that id's get-up
/// clip plays from the end's tick (0: not a get-up: a death, a body that left). ragdoll.md "Blend and sync, round 12": the
/// hand-back hold ends at the server's get-up end in every game, not at an engine knock state (which stayed 5 for
/// seconds). A reader without the field takes the marker and the lengths as ids it has no track of (a no-op).
pub const END_GETUP: u32 = u32::MAX;

/// Round 35 (ragdoll.md "Round 35"): the get-up word carries the server's choice of clip with its length: GETUP_SIDE_KNOWN set and
/// GETUP_FROM_BACK set for the clip from his back, clear for the one from his front; the length in the low GETUP_TICKS bits. Every game
/// reads the same choice at the same `end` tick (an event, part of the `end` message: delivered once, reliably, with it).
pub const GETUP_SIDE_KNOWN: u32 = 1 << 31;
pub const GETUP_FROM_BACK: u32 = 1 << 30;
pub const GETUP_TICKS: u32 = (1 << 30) - 1;

/// A get-up word: its length (server ticks) and the server's side (true: from his back).
pub fn getup_word(ticks: u32, back: bool) -> u32 {
    if ticks == 0 {
        return 0;
    }
    ticks.min(GETUP_TICKS) | GETUP_SIDE_KNOWN | if back { GETUP_FROM_BACK } else { 0 }
}

/// `end`'s payload with each id's get-up length (server ticks; 0 none). The field only when some id gets up.
pub fn end_payload_getup(tick: Tick, ids: &[(EntityId, u32)]) -> Vec<u8> {
    let mut v = end_payload(tick, &ids.iter().map(|x| x.0).collect::<Vec<_>>());
    if ids.iter().any(|x| x.1 > 0) {
        v.extend(END_GETUP.to_le_bytes());
        v.extend(ids.iter().flat_map(|x| x.1.to_le_bytes()));
    }
    v
}

/// -> (tick, [(id, get-up ticks)]) from an `end` payload (with or without the get-up field)
pub fn parse_end(p: &[u8]) -> Option<(Tick, Vec<(EntityId, u32)>)> {
    if p.len() < 8 {
        return None;
    }
    let tick = u64::from_le_bytes(p[..8].try_into().ok()?);
    let words: Vec<u32> = p[8..].chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    let (ids, ups) = match words.iter().position(|w| *w == END_GETUP) {
        Some(at) => (&words[..at], &words[at + 1..]),
        None => (&words[..], &[][..]),
    };
    Some((tick, ids.iter().enumerate().map(|(i, id)| (*id, ups.get(i).copied().unwrap_or(0))).collect()))
}
/// Stream cadence: every third tick (18 Hz, the AI cadence).
pub const STREAM_EVERY: Tick = 3;
/// How far behind the newest server tick a game shows bodies: two stream frames plus two ticks of jitter (148 ms).
pub const DELAY_TICKS: f64 = 8.0;
pub const KIND_RAGDOLL: u8 = 1;
pub const KIND_ITEM: u8 = 2;
pub const F_REST: u8 = 1;
pub const F_KNOCKED: u8 = 2;
/// A recovering body (round 25, recover.rs): a blow he keeps his feet through. The game does not hand the actor to its ragdoll: it
/// lays these bones over his animation (client KnockHoldRules.h RecoverWeight). When set, the body's `recover` (u16, the server
/// ticks left until the hand-back) follows the flags byte.
pub const F_RECOVER: u8 = 4;
/// A loose item is moving (streamed) above these speeds (game units per second, radians per second).
pub const ITEM_MOVING: f32 = 1.0;
pub const ITEM_SPINNING: f32 = 0.05;
const VERSION: u8 = 1;
const POS_Q: f32 = 16.0;
/// samples kept per body: about 5.3 s at 18 Hz (round 17: a game whose engine takes the body late replays the fall from the
/// stream's first tick, client KnockHoldRules.h ReplayLag; 16, 0.9 s, dropped it for a link 1 s late)
const KEEP: usize = 96;

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Node {
    /// game units
    pub pos: [f32; 3],
    /// (x, y, z, w)
    pub rot: [f32; 4],
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Body {
    pub kind: u8,
    pub entity: EntityId,
    /// the game form (an NPC's or an item's reference, as the server knows it; 0 = none)
    pub form: u32,
    pub skel: u32,
    pub flags: u8,
    /// a recovering body's server ticks left until its hand-back (F_RECOVER; 0 otherwise)
    pub recover: u16,
    pub nodes: Vec<Node>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Frame {
    pub tick: Tick,
    pub bodies: Vec<Body>,
}

fn q16(x: f32) -> i16 {
    let v = x * 32767.0;
    (if v >= 0.0 { v + 0.5 } else { v - 0.5 }).clamp(-32767.0, 32767.0) as i16
}

impl Frame {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::default();
        w.u8(VERSION);
        w.u64(self.tick);
        w.u16(self.bodies.len() as u16);
        for b in &self.bodies {
            w.u8(b.kind);
            w.u32(b.entity);
            w.u32(b.form);
            w.u32(b.skel);
            w.u8(b.flags);
            if b.flags & F_RECOVER != 0 {
                w.u16(b.recover);
            }
            w.u8(b.nodes.len() as u8);
            let o = b.nodes.first().map_or([0.0; 3], |n| n.pos);
            for x in o {
                w.f32(x);
            }
            for n in &b.nodes {
                for k in 0..3 {
                    let d = (n.pos[k] - o[k]) * POS_Q;
                    let d = if d >= 0.0 { d + 0.5 } else { d - 0.5 };
                    w.u16(d.clamp(-32767.0, 32767.0) as i16 as u16);
                }
                // the quaternion with w >= 0 (q and -q are the same rotation): one canonical encoding
                let s = if n.rot[3] < 0.0 { -1.0 } else { 1.0 };
                for k in 0..4 {
                    w.u16(q16(n.rot[k] * s) as u16);
                }
            }
        }
        w.b
    }

    pub fn decode(bytes: &[u8]) -> Result<Frame, DecodeError> {
        let mut r = R::new(bytes);
        if r.u8()? != VERSION {
            return Err(DecodeError("body frame version"));
        }
        let tick = r.u64()?;
        let n = r.u16()? as usize;
        let mut bodies = Vec::with_capacity(n);
        for _ in 0..n {
            let (kind, entity, form, skel, flags) = (r.u8()?, r.u32()?, r.u32()?, r.u32()?, r.u8()?);
            let recover = if flags & F_RECOVER != 0 { r.u16()? } else { 0 };
            let nn = r.u8()? as usize;
            let o = [r.f32()?, r.f32()?, r.f32()?];
            let mut nodes = Vec::with_capacity(nn);
            for _ in 0..nn {
                let mut pos = [0f32; 3];
                for (k, p) in pos.iter_mut().enumerate() {
                    *p = o[k] + (r.u16()? as i16) as f32 / POS_Q;
                }
                let mut rot = [0f32; 4];
                for x in rot.iter_mut() {
                    *x = (r.u16()? as i16) as f32 / 32767.0;
                }
                // (not normalised here: a decoded frame re-encodes to the very bytes sent; `View::sample` normalises)
                nodes.push(Node { pos, rot });
            }
            bodies.push(Body { kind, entity, form, skel, flags, recover, nodes });
        }
        if !r.done() {
            return Err(DecodeError("trailing bytes"));
        }
        Ok(Frame { tick, bodies })
    }

    pub fn hex(&self) -> String {
        self.encode().iter().map(|x| format!("{x:02x}")).collect()
    }

    pub fn from_hex(s: &str) -> Option<Frame> {
        let s = s.trim();
        if s.len() % 2 != 0 {
            return None;
        }
        let b: Option<Vec<u8>> = (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect();
        Frame::decode(&b?).ok()
    }
}

/// A body's poses as a game receives them (after quantization), hashed: the identity of what every game was shown.
pub fn digest(b: &Body) -> u64 {
    let f = Frame { tick: 0, bodies: vec![b.clone()] };
    xxhash_rust::xxh3::xxh3_64(&f.encode())
}

fn mul_quat(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let (x1, y1, z1, w1) = (a[0], a[1], a[2], a[3]);
    let (x2, y2, z2, w2) = (b[0], b[1], b[2], b[3]);
    [w1 * x2 + x1 * w2 + y1 * z2 - z1 * y2, w1 * y2 - x1 * z2 + y1 * w2 + z1 * x2, w1 * z2 + x1 * y2 - y1 * x2 + z1 * w2, w1 * w2 - x1 * x2 - y1 * y2 - z1 * z2]
}

fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let p = mul_quat(mul_quat(q, [v[0], v[1], v[2], 0.0]), [-q[0], -q[1], -q[2], q[3]]);
    [p[0], p[1], p[2]]
}

/// A ragdoll's nodes in game units: each body's pose times its node frame.
pub fn ragdoll_body(entity: EntityId, form: u32, r: &RagdollState, sk: &Skeleton, tick: Tick) -> Body {
    let nodes = r
        .bones
        .iter()
        .zip(&sk.def.bodies)
        .map(|(b, d)| {
            // the node frame's offset grows with the actor's scale (RagdollDef::scaled)
            let k = r.scale() as f64;
            let (np, nq) = ([d.node.pos[0] * k, d.node.pos[1] * k, d.node.pos[2] * k], d.node.rot);
            let off = rotate(b.rot, [np[0] as f32, np[1] as f32, np[2] as f32]);
            let rot = mul_quat(b.rot, [nq[0] as f32, nq[1] as f32, nq[2] as f32, nq[3] as f32]);
            Node { pos: [(b.pos[0] + off[0]) * UNITS_PER_M, (b.pos[1] + off[1]) * UNITS_PER_M, (b.pos[2] + off[2]) * UNITS_PER_M], rot }
        })
        .collect();
    let flags = if r.rest { F_REST } else { 0 } | if r.knocked { F_KNOCKED } else { 0 };
    // (round 31: a try, the knock-down's failed recovery, is a knock-down on every screen from its first tick: the engine's ragdoll
    // drawn from the stream, no F_RECOVER)
    let (flags, recover) = match r.recover.as_ref().filter(|rc| !rc.tries) {
        Some(rc) =>(flags | F_RECOVER, rc.until.saturating_sub(tick).min(u16::MAX as u64) as u16),
        None => (flags, 0),
    };
    Body { kind: KIND_RAGDOLL, entity, form, skel: r.skel, flags, recover, nodes }
}

/// A loose item: one node, its pose.
pub fn item_body(e: &Entity, rest: bool) -> Body {
    Body { kind: KIND_ITEM, entity: e.id, form: e.form, skel: 0, flags: if rest { F_REST } else { 0 }, recover: 0, nodes: vec![Node { pos: [e.pos.x, e.pos.y, e.pos.z], rot: e.rot }] }
}

fn item_moving(e: &Entity) -> bool {
    e.vel.len() > ITEM_MOVING || e.angvel.len() > ITEM_SPINNING
}

/// `skel` payload: `<id> <name>|<name>|..` (the bone nodes in frame order).
pub fn skel_payload(sk: &Skeleton) -> String {
    format!("{} {}", sk.id, sk.def.bodies.iter().map(|b| b.name.as_str()).collect::<Vec<_>>().join("|"))
}

// ---------------------------------------------------------------- the server's half

/// What the server tells the region after a tick.
#[derive(Debug, Default)]
pub struct Tell {
    /// the stream frame (awake ragdolls, moving items), on stream ticks
    pub pose: Option<Frame>,
    /// bodies that came to rest this tick (a fact)
    pub rest: Option<Frame>,
    /// ragdolls that ended and bodies that left (events)
    pub end: Vec<EntityId>,
}

/// Follows the state from tick to tick: what moved, what came to rest, what ended.
#[derive(Default)]
pub struct Streamer {
    /// every body last tick: (kind, at rest)
    last: BTreeMap<EntityId, (u8, bool)>,
    /// the rest pose last told for each still item: the item physics keeps a resting item creeping by fractions of a
    /// unit, so a still item is told again only when it has crept ITEM_RETELL away, and `sync` sends what was told
    told: BTreeMap<EntityId, Body>,
}

/// A resting item is told again when it has crept this far from its told pose (game units).
pub const ITEM_RETELL: f32 = 0.5;

fn crept(a: &Body, e: &Entity) -> bool {
    let p = a.nodes[0].pos;
    let d = [e.pos.x - p[0], e.pos.y - p[1], e.pos.z - p[2]];
    let q = a.nodes[0].rot;
    let dot = (q[0] * e.rot[0] + q[1] * e.rot[1] + q[2] * e.rot[2] + q[3] * e.rot[3]).abs();
    crate::dmath::sqrt(d[0] * d[0] + d[1] * d[1] + d[2] * d[2]) > ITEM_RETELL || dot < 0.99995
}

impl Streamer {
    /// Call after every tick (`state.tick` is the next tick: the bodies are as of `state.tick - 1`'s end).
    pub fn tick(&mut self, state: &State, skels: &Skeletons) -> Tell {
        let t = state.tick;
        let mut now: BTreeMap<EntityId, (u8, bool)> = BTreeMap::new();
        let (mut pose, mut rest) = (Vec::new(), Vec::new());
        let stream = t % STREAM_EVERY == 0;
        for (&id, r) in &state.ext.ragdolls {
            let Some(sk) = skels.get(r.skel) else { continue };
            if r.getup_until > 0 {
                continue; // getting up: each game's engine plays its get-up (an `end` hands the actor back)
            }
            now.insert(id, (KIND_RAGDOLL, r.rest));
            let form = state.entities.get(&id).map_or(0, |e| e.form);
            let was = self.last.get(&id);
            if r.rest {
                if was != Some(&(KIND_RAGDOLL, true)) {
                    rest.push(ragdoll_body(id, form, r, sk, t));
                }
            } else if stream || was.is_none() {
                pose.push(ragdoll_body(id, form, r, sk, t));
            }
        }
        for e in state.entities.values().filter(|e| e.has(flag::DYNAMIC)) {
            let moving = item_moving(e);
            now.insert(e.id, (KIND_ITEM, !moving));
            let was = self.last.get(&e.id);
            if moving {
                if stream || was.is_none() {
                    pose.push(item_body(e, false));
                }
            } else if was == Some(&(KIND_ITEM, false)) || self.told.get(&e.id).is_none_or(|b| crept(b, e)) {
                let b = item_body(e, true);
                self.told.insert(e.id, b.clone());
                rest.push(b);
            }
            if moving {
                self.told.remove(&e.id);
            }
        }
        let end: Vec<EntityId> = self.last.iter().filter(|(id, (k, _))| now.get(id).map(|n| n.0) != Some(*k)).map(|(id, _)| *id).collect();
        self.told.retain(|id, _| now.contains_key(id));
        self.last = now;
        Tell { pose: (!pose.is_empty()).then(|| Frame { tick: t, bodies: pose }), rest: (!rest.is_empty()).then(|| Frame { tick: t, bodies: rest }), end }
    }
}

impl Streamer {
    /// Every ragdoll and loose item as the games were told it (the `sync` a joining game gets): ragdolls from the
    /// state, moving items as they are, still items in the pose last told.
    pub fn sync(&self, state: &State, skels: &Skeletons) -> Frame {
        let mut bodies = Vec::new();
        for (&id, r) in &state.ext.ragdolls {
            if r.getup_until > 0 {
                continue;
            }
            if let Some(sk) = skels.get(r.skel) {
                bodies.push(ragdoll_body(id, state.entities.get(&id).map_or(0, |e| e.form), r, sk, state.tick));
            }
        }
        for e in state.entities.values().filter(|e| e.has(flag::DYNAMIC)) {
            let still = !item_moving(e);
            bodies.push(if still { self.told.get(&e.id).cloned().unwrap_or_else(|| item_body(e, true)) } else { item_body(e, false) });
        }
        Frame { tick: state.tick, bodies }
    }
}

/// Every ragdoll and loose item as the state has it now (a stream that has told nothing yet).
pub fn sync_frame(state: &State, skels: &Skeletons) -> Frame {
    Streamer::default().sync(state, skels)
}

// ---------------------------------------------------------------- a game's half

fn normalised(nodes: &[Node]) -> Vec<Node> {
    nodes
        .iter()
        .map(|n| {
            let q = n.rot;
            let l = crate::dmath::sqrt(q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]);
            let l = if l > 0.0 { l } else { 1.0 };
            Node { pos: n.pos, rot: [q[0] / l, q[1] / l, q[2] / l, q[3] / l] }
        })
        .collect()
}

#[derive(Clone, Debug, Default)]
pub struct Track {
    pub kind: u8,
    pub form: u32,
    pub skel: u32,
    pub flags: u8,
    /// a recovering body's hand-back (server tick; 0: not a recovery): F_RECOVER's ticks left from the frame's tick
    pub recover_until: Tick,
    /// (tick, nodes), ascending, the last KEEP
    samples: VecDeque<(Tick, Vec<Node>)>,
    /// the fact: at rest from this tick, in this pose
    pub rest: Option<(Tick, Vec<Node>)>,
    /// the first server tick this game got for the body (the sync report: the server's knock tick as each game saw it)
    pub first: Option<Tick>,
}

/// A body's recovery end (server tick) from a frame at `tick`; 0 when it is not recovering.
pub fn recover_until(tick: Tick, b: &Body) -> Tick {
    if b.flags & F_RECOVER != 0 {
        tick + b.recover as Tick
    } else {
        0
    }
}

#[derive(Clone, Debug, Default)]
pub struct ViewStats {
    pub frames: u64,
    pub rests: u64,
    pub syncs: u64,
    pub ends: u64,
    /// stream samples older than a body's rest (arrived after it) or already held
    pub stale: u64,
    pub bad: u64,
    /// a new server's stream began (its clock far behind the old one's: View::clock)
    pub restarts: u64,
}

/// How far behind the newest server clock seen a frame may be before it is a new server's, not a late frame: 5 s.
pub const RESTART_TICKS: f64 = 5.0 * crate::sim::TICK_HZ as f64;

/// What a game shows: per body, the frames it got, and the pose for now.
#[derive(Default)]
pub struct View {
    pub tracks: BTreeMap<EntityId, Track>,
    /// the server's tick minus the local clock in ticks, the largest seen (the frame that arrived soonest)
    base: Option<f64>,
    /// the newest server tick seen (a frame far older is a new server's: `clock`)
    newest: Option<Tick>,
    /// bone node names per skeleton (`skel`)
    pub names: BTreeMap<u32, Vec<String>>,
    pub stats: ViewStats,
    /// (entity, tick) -> the digest of the pose received (headless bots: the "same pose sequence" check)
    pub record: Option<BTreeMap<(EntityId, Tick), u64>>,
    /// bodies that ended, and the tick: a frame from before it (late, unreliable) is stale, not a new body
    ended: BTreeMap<EntityId, Tick>,
    /// bodies whose `end` was a get-up: the server tick its clip ends at (the server stands him then; the hand-back hold's end)
    getups: BTreeMap<EntityId, Tick>,
    /// (round 35) the server's get-up side from the same `end` (true: from his back)
    getup_sides: BTreeMap<EntityId, bool>,
}

impl View {
    pub fn recording() -> View {
        View { record: Some(BTreeMap::new()), ..Default::default() }
    }

    fn clock(&mut self, tick: Tick, now_s: f64) {
        let b = tick as f64 - now_s * crate::sim::TICK_HZ as f64;
        // a frame RESTART_TICKS or more older than the newest tick this game has seen is not a late frame (the unreliable
        // channel is late by a fraction of a second; a game that stalls or loads gets the frames it missed with their own
        // ticks): it is a new server (a restart, a fresh campaign, the gym's fresh start), whose ticks start again from 0.
        // What the old server said (its bodies, their ends and rests, its clock) is forgotten, or every frame of the new
        // one is stale against the old one's ends (batch-1120-1115: sim-ragdoll-knock-scaled, "stale 31", no game drew it)
        if self.newest.is_some_and(|n| (tick as f64) + RESTART_TICKS <= n as f64) {
            self.tracks.clear();
            self.ended.clear();
            self.getups.clear();
            self.getup_sides.clear();
            self.base = None;
            self.newest = None;
            self.stats.restarts += 1;
        }
        self.newest = Some(self.newest.map_or(tick, |n| n.max(tick)));
        self.base = Some(self.base.map_or(b, |x| x.max(b)));
    }

    fn note(&mut self, tick: Tick, b: &Body) {
        if let Some(r) = self.record.as_mut() {
            r.insert((b.entity, tick), digest(b));
        }
    }

    /// A ModEvent in `shieldkin.body`.
    pub fn on_event(&mut self, name: &str, payload: &str, now_s: f64) {
        match name {
            "skel" => {
                let mut it = payload.splitn(2, ' ');
                if let (Some(id), Some(names)) = (it.next().and_then(|v| v.parse().ok()), it.next()) {
                    self.names.insert(id, names.split('|').map(String::from).collect());
                }
            }
            "end" => {
                // "@<tick> <id>..." (the tick optional)
                let mut tick = None;
                for w in payload.split_whitespace() {
                    if let Some(t) = w.strip_prefix('@') {
                        tick = t.parse::<Tick>().ok();
                    } else if let Ok(id) = w.parse::<EntityId>() {
                        if self.tracks.remove(&id).is_some() {
                            self.stats.ends += 1;
                        }
                        if let Some(t) = tick {
                            self.ended.insert(id, t);
                        }
                    }
                }
            }
            "pose" | "rest" | "sync" => match Frame::from_hex(payload) {
                Some(f) => self.on_frame(name, f, now_s),
                None => self.stats.bad += 1,
            },
            _ => {}
        }
    }

    /// A kBody message (the whole message, its type included).
    pub fn on_message(&mut self, msg: &[u8], now_s: f64) {
        if msg.len() < 3 || u16::from_le_bytes([msg[0], msg[1]]) != MSG_BODY {
            self.stats.bad += 1;
            return;
        }
        let p = &msg[3..];
        match msg[2] {
            MSG_POSE | MSG_REST | MSG_SYNC => match Frame::decode(p) {
                Ok(f) => self.on_frame(["", "pose", "rest", "sync"][msg[2] as usize], f, now_s),
                Err(_) => self.stats.bad += 1,
            },
            MSG_END if p.len() >= 8 => {
                let Some((tick, ids)) = parse_end(p) else { return };
                let words: Vec<String> = ids.iter().map(|(id, _)| id.to_string()).collect();
                self.on_event("end", &format!("@{tick} {}", words.join(" ")), now_s);
                for (id, up) in ids {
                    if up > 0 {
                        self.getups.insert(id, tick + (up & GETUP_TICKS) as Tick);
                        if up & GETUP_SIDE_KNOWN != 0 {
                            self.getup_sides.insert(id, up & GETUP_FROM_BACK != 0);
                        } else {
                            self.getup_sides.remove(&id);
                        }
                    } else {
                        self.getups.remove(&id);
                        self.getup_sides.remove(&id);
                    }
                }
            }
            MSG_SKEL => self.on_event("skel", &String::from_utf8_lossy(p), now_s),
            _ => self.stats.bad += 1,
        }
    }

    fn on_frame(&mut self, name: &str, f: Frame, now_s: f64) {
        {
            {
                self.clock(f.tick, now_s);
                match name {
                    "pose" => {
                        self.stats.frames += 1;
                        for b in &f.bodies {
                            if self.ended.get(&b.entity).is_some_and(|e| f.tick <= *e) {
                                self.stats.stale += 1;
                                continue;
                            }
                            self.note(f.tick, b);
                            let t = self.tracks.entry(b.entity).or_default();
                            if t.rest.as_ref().is_some_and(|(rt, _)| f.tick <= *rt) || t.samples.iter().any(|(st, _)| *st == f.tick) {
                                self.stats.stale += 1;
                                continue;
                            }
                            t.rest = None;
                            t.first = Some(t.first.map_or(f.tick, |x| x.min(f.tick)));
                            (t.kind, t.form, t.skel, t.flags, t.recover_until) = (b.kind, b.form, b.skel, b.flags, recover_until(f.tick, b));
                            let at = t.samples.iter().position(|(st, _)| *st > f.tick).unwrap_or(t.samples.len());
                            t.samples.insert(at, (f.tick, b.nodes.clone()));
                            while t.samples.len() > KEEP {
                                t.samples.pop_front();
                            }
                        }
                    }
                    "rest" => {
                        self.stats.rests += 1;
                        for b in &f.bodies {
                            if self.ended.get(&b.entity).is_some_and(|e| f.tick <= *e) {
                                continue;
                            }
                            self.note(f.tick, b);
                            let t = self.tracks.entry(b.entity).or_default();
                            (t.kind, t.form, t.skel, t.flags, t.recover_until) = (b.kind, b.form, b.skel, b.flags, recover_until(f.tick, b));
                            t.first = Some(t.first.map_or(f.tick, |x| x.min(f.tick)));
                            t.samples.retain(|(st, _)| *st < f.tick);
                            t.samples.push_back((f.tick, b.nodes.clone()));
                            t.rest = Some((f.tick, b.nodes.clone()));
                        }
                    }
                    _ => {
                        // the whole set as it is: what this game had and the server no longer has is gone
                        self.stats.syncs += 1;
                        self.ended.retain(|_, t| *t > f.tick);
                        let mut tracks = BTreeMap::new();
                        for b in &f.bodies {
                            self.note(f.tick, b);
                            let rest = b.flags & F_REST != 0;
                            let mut t = Track { kind: b.kind, form: b.form, skel: b.skel, flags: b.flags, recover_until: recover_until(f.tick, b), first: Some(f.tick), ..Default::default() };
                            t.samples.push_back((f.tick, b.nodes.clone()));
                            if rest {
                                t.rest = Some((f.tick, b.nodes.clone()));
                            }
                            tracks.insert(b.entity, t);
                        }
                        self.tracks = tracks;
                    }
                }
            }
        }
    }

    /// The server tick this game shows bodies at now (fractional), DELAY_TICKS behind the newest it has seen.
    pub fn render_tick(&self, now_s: f64) -> Option<f64> {
        self.base.map(|b| now_s * crate::sim::TICK_HZ as f64 + b - DELAY_TICKS)
    }

    /// The server tick a body ended at here (its `end`), if this game got one.
    pub fn ended_at(&self, entity: EntityId) -> Option<Tick> {
        self.ended.get(&entity).copied()
    }

    /// The server tick a body's get-up ends at (its last `end`'s get-up field), if that `end` was a get-up.
    pub fn getup_end(&self, entity: EntityId) -> Option<Tick> {
        self.getups.get(&entity).copied()
    }

    /// The server's get-up side for a body's last `end` (true: the clip from his back), if it sent one.
    pub fn getup_side(&self, entity: EntityId) -> Option<bool> {
        self.getup_sides.get(&entity).copied()
    }

    pub fn subjects(&self) -> Vec<EntityId> {
        self.tracks.keys().copied().collect()
    }

    /// A body's pose to show now: its rest pose once the render time reaches the rest, else interpolated between the
    /// two frames around the render time (positions linearly, rotations by normalised lerp), the newest held when
    /// frames are missing ahead (no extrapolation), the oldest before it.
    pub fn sample(&self, entity: EntityId, now_s: f64) -> Option<(&Track, Vec<Node>)> {
        let t = self.tracks.get(&entity)?;
        let rt = self.render_tick(now_s)?;
        if let Some((tick, nodes)) = &t.rest {
            if rt >= *tick as f64 || t.samples.is_empty() {
                return Some((t, normalised(nodes)));
            }
        }
        let (first, last) = (t.samples.front()?, t.samples.back()?);
        if rt <= first.0 as f64 {
            return Some((t, normalised(&first.1)));
        }
        if rt >= last.0 as f64 {
            return Some((t, normalised(&last.1)));
        }
        let k = t.samples.iter().position(|(st, _)| *st as f64 > rt)?;
        let (a, b) = (&t.samples[k - 1], &t.samples[k]);
        let u = ((rt - a.0 as f64) / (b.0 - a.0) as f64) as f32;
        let nodes = a
            .1
            .iter()
            .zip(&b.1)
            .map(|(x, y)| {
                let d = x.rot[0] * y.rot[0] + x.rot[1] * y.rot[1] + x.rot[2] * y.rot[2] + x.rot[3] * y.rot[3];
                let s = if d < 0.0 { -1.0 } else { 1.0 };
                let mut q = [0f32; 4];
                for i in 0..4 {
                    q[i] = x.rot[i] + (y.rot[i] * s - x.rot[i]) * u;
                }
                let l = crate::dmath::sqrt(q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).max(1e-12);
                Node { pos: [x.pos[0] + (y.pos[0] - x.pos[0]) * u, x.pos[1] + (y.pos[1] - x.pos[1]) * u, x.pos[2] + (y.pos[2] - x.pos[2]) * u], rot: [q[0] / l, q[1] / l, q[2] / l, q[3] / l] }
            })
            .collect();
        Some((t, nodes))
    }
}
