//! The sim's state: entities in a BTreeMap (ascending id order, never a HashMap), the tick, the world seed and the
//! generator counters. Everything here is model; nothing is presentation. Its canonical encoding is the snapshot
//! (join, reset, rewind) and the input to the per-tick hash.

use crate::codec::{DecodeError, R, W};
use crate::rng::Rolls;
use std::collections::BTreeMap;

pub type EntityId = u32;
pub type Tick = u64;

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Vec3 = Vec3 { x: 0.0, y: 0.0, z: 0.0 };
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Vec3 { x, y, z }
    }
    pub fn add(self, o: Vec3) -> Vec3 {
        Vec3::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
    pub fn sub(self, o: Vec3) -> Vec3 {
        Vec3::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
    pub fn scale(self, s: f32) -> Vec3 {
        Vec3::new(self.x * s, self.y * s, self.z * s)
    }
    pub fn dot(self, o: Vec3) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }
    pub fn len(self) -> f32 {
        crate::dmath::sqrt(self.dot(self))
    }
    pub fn len_xy(self) -> f32 {
        crate::dmath::sqrt(self.x * self.x + self.y * self.y)
    }
    fn put(self, w: &mut W) {
        w.f32(self.x);
        w.f32(self.y);
        w.f32(self.z);
    }
    fn get(r: &mut R) -> Result<Vec3, DecodeError> {
        Ok(Vec3::new(r.f32()?, r.f32()?, r.f32()?))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Kind {
    Player = 1,
    Npc = 2,
    Door = 3,
    Prop = 4,
    /// a trigger volume (zones.rs): reports who is inside it
    Trigger = 5,
    /// a placed activator (a lever, a chain, a pedestal, a word wall): an Activate on it is an event for its scripts
    Activator = 6,
}

impl Kind {
    fn from_u8(v: u8) -> Result<Kind, DecodeError> {
        Ok(match v {
            1 => Kind::Player,
            2 => Kind::Npc,
            3 => Kind::Door,
            4 => Kind::Prop,
            5 => Kind::Trigger,
            6 => Kind::Activator,
            _ => return Err(DecodeError("bad kind")),
        })
    }
}

pub mod flag {
    pub const OPEN: u32 = 1; // a door's two-state: absolute, never a toggle on the wire
    pub const DEAD: u32 = 2;
    pub const LOCKED: u32 = 4;
    pub const GROUNDED: u32 = 8;
    pub const RUN: u32 = 16;
    /// a loose item, knocked clutter or debris: a dynamic rigid body in the model physics (phys.rs)
    pub const DYNAMIC: u32 = 32;
    /// an NPC in its activity's furniture (sit state 3; every game's engine plays the furniture's own animation)
    pub const SEATED: u32 = 64;
    /// the NPC's activity target (ai.target) is furniture: it takes it on arrival
    pub const FURN_TARGET: u32 = 128;
    /// a reference a script disabled (ObjectReference.Disable): it cannot be activated and a disabled trigger reports nothing
    pub const DISABLED: u32 = 256;
    /// (bosgame irileth-walk-end) an NPC's activity walk goes at its package's own speed: JOG, FAST_WALK, both: a walk (sim.rs `pace_flags`)
    pub const PACE_JOG: u32 = 16384;
    pub const PACE_FAST_WALK: u32 = 8192;
    /// the features' bits, declared with them: a ragdoll (features/ragdoll.rs); a player sneaking, its state reported
    /// (features/players.rs)
    pub use crate::features::players::{SNEAKING, STATE_KNOWN};
    pub use crate::features::ragdoll::RAGDOLL;
    /// the core's bits; a feature declares its own in `Feature::flags`
    pub const CORE: &[(u32, &str)] = &[(OPEN, "OPEN"), (DEAD, "DEAD"), (LOCKED, "LOCKED"), (GROUNDED, "GROUNDED"), (RUN, "RUN"), (DYNAMIC, "DYNAMIC"), (SEATED, "SEATED"), (FURN_TARGET, "FURN_TARGET"), (DISABLED, "DISABLED"), (PACE_JOG, "PACE_JOG"), (PACE_FAST_WALK, "PACE_FAST_WALK")];
}

pub use crate::features::ragdoll::{Bone, Held, RagdollState};

/// What drives an NPC this tick. Mode values are owned by the behaviour modules (ai.rs).
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Ai {
    pub mode: u8,
    /// a tick deadline: the current procedure's end, a door's animation end, an attack's hit frame
    pub until: Tick,
    pub target: EntityId,
    pub goal: Vec3,
    pub home: Vec3,
}

/// A player's latest locomotion input (latest wins; it persists until the next `Move`).
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Intent {
    pub fwd: f32,
    pub strafe: f32,
    pub yaw: f32,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Entity {
    pub id: EntityId,
    pub kind: Kind,
    /// the game form id this entity is (a placed reference for NPCs and doors; 0 for none)
    pub form: u32,
    /// the client that drives it (players only; 0 = none)
    pub client: u32,
    pub pos: Vec3,
    pub yaw: f32,
    pub vel: Vec3,
    /// a rigid body's orientation (x, y, z, w) and angular velocity; identity and zero for characters
    pub rot: [f32; 4],
    pub angvel: Vec3,
    pub health: f32,
    pub flags: u32,
    pub intent: Intent,
    pub ai: Ai,
}

impl Entity {
    pub fn new(id: EntityId, kind: Kind, form: u32, pos: Vec3, yaw: f32) -> Self {
        Entity { id, kind, form, client: 0, pos, yaw, vel: Vec3::ZERO, rot: [0.0, 0.0, 0.0, 1.0], angvel: Vec3::ZERO, health: 100.0, flags: 0, intent: Intent::default(), ai: Ai { home: pos, goal: pos, ..Ai::default() } }
    }
    pub fn has(&self, f: u32) -> bool {
        self.flags & f != 0
    }
    pub fn set(&mut self, f: u32, on: bool) {
        if on {
            self.flags |= f
        } else {
            self.flags &= !f
        }
    }

    /// Every field by name and bits, in encoding order: the divergence report names the first that differs.
    pub fn fields(&self) -> Vec<(&'static str, u64)> {
        let f = |v: f32| v.to_bits() as u64;
        vec![
            ("kind", self.kind as u64),
            ("form", self.form as u64),
            ("client", self.client as u64),
            ("pos.x", f(self.pos.x)),
            ("pos.y", f(self.pos.y)),
            ("pos.z", f(self.pos.z)),
            ("yaw", f(self.yaw)),
            ("vel.x", f(self.vel.x)),
            ("vel.y", f(self.vel.y)),
            ("vel.z", f(self.vel.z)),
            ("rot.x", f(self.rot[0])),
            ("rot.y", f(self.rot[1])),
            ("rot.z", f(self.rot[2])),
            ("rot.w", f(self.rot[3])),
            ("angvel.x", f(self.angvel.x)),
            ("angvel.y", f(self.angvel.y)),
            ("angvel.z", f(self.angvel.z)),
            ("health", f(self.health)),
            ("flags", self.flags as u64),
            ("intent.fwd", f(self.intent.fwd)),
            ("intent.strafe", f(self.intent.strafe)),
            ("intent.yaw", f(self.intent.yaw)),
            ("ai.mode", self.ai.mode as u64),
            ("ai.until", self.ai.until),
            ("ai.target", self.ai.target as u64),
            ("ai.goal.x", f(self.ai.goal.x)),
            ("ai.goal.y", f(self.ai.goal.y)),
            ("ai.goal.z", f(self.ai.goal.z)),
            ("ai.home.x", f(self.ai.home.x)),
            ("ai.home.y", f(self.ai.home.y)),
            ("ai.home.z", f(self.ai.home.z)),
        ]
    }

    pub fn encode(&self, w: &mut W) {
        w.u32(self.id);
        w.u8(self.kind as u8);
        w.u32(self.form);
        w.u32(self.client);
        self.pos.put(w);
        w.f32(self.yaw);
        self.vel.put(w);
        for q in self.rot {
            w.f32(q);
        }
        self.angvel.put(w);
        w.f32(self.health);
        w.u32(self.flags);
        w.f32(self.intent.fwd);
        w.f32(self.intent.strafe);
        w.f32(self.intent.yaw);
        w.u8(self.ai.mode);
        w.u64(self.ai.until);
        w.u32(self.ai.target);
        self.ai.goal.put(w);
        self.ai.home.put(w);
    }

    pub fn decode(r: &mut R) -> Result<Entity, DecodeError> {
        Ok(Entity {
            id: r.u32()?,
            kind: Kind::from_u8(r.u8()?)?,
            form: r.u32()?,
            client: r.u32()?,
            pos: Vec3::get(r)?,
            yaw: r.f32()?,
            vel: Vec3::get(r)?,
            rot: [r.f32()?, r.f32()?, r.f32()?, r.f32()?],
            angvel: Vec3::get(r)?,
            health: r.f32()?,
            flags: r.u32()?,
            intent: Intent { fwd: r.f32()?, strafe: r.f32()?, yaw: r.f32()? },
            ai: Ai { mode: r.u8()?, until: r.u64()?, target: r.u32()?, goal: Vec3::get(r)?, home: Vec3::get(r)? },
        })
    }
}

const STATE_MAGIC: u32 = 0x5353_4b53; // "SKSS"
const STATE_VERSION: u16 = 3;
/// The core's own trailing sections: none (the features declare theirs with `Section::TAG`, features/mod.rs).
pub const CORE_SECTIONS: &[(u8, &str)] = &[];

#[derive(Clone, PartialEq, Debug, Default)]
pub struct State {
    /// the next tick to simulate (the state is "at the start of tick `tick`")
    pub tick: Tick,
    pub seed: u64,
    pub entities: BTreeMap<EntityId, Entity>,
    /// per (entity, stream) rolls made this tick; cleared at the start of each tick
    pub rng_n: BTreeMap<(EntityId, u32), u32>,
    /// the features' state sections (features/mod.rs `sections!`), each encoded only when used
    pub ext: crate::features::Ext,
}

impl State {
    pub fn new(seed: u64) -> Self {
        State { tick: 0, seed, entities: BTreeMap::new(), rng_n: BTreeMap::new(), ext: Default::default() }
    }

    /// The generator for one entity's stream at this tick; the counter advances by the rolls actually made.
    pub fn rng(&mut self, entity: EntityId, stream: u32) -> RngGuard<'_> {
        let n = *self.rng_n.get(&(entity, stream)).unwrap_or(&0);
        RngGuard { rolls: Rolls { seed: self.seed, entity, stream, tick: self.tick, n }, counters: &mut self.rng_n }
    }

    pub fn insert(&mut self, e: Entity) {
        self.entities.insert(e.id, e);
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::default();
        w.u32(STATE_MAGIC);
        w.u16(STATE_VERSION);
        w.u64(self.tick);
        w.u64(self.seed);
        w.u32(self.entities.len() as u32);
        for e in self.entities.values() {
            e.encode(&mut w);
        }
        w.u32(self.rng_n.len() as u32);
        for ((e, s), n) in &self.rng_n {
            w.u32(*e);
            w.u32(*s);
            w.u32(*n);
        }
        // the features' trailing sections (features/mod.rs), each a tag byte in ascending order, written only when used: a
        // state that doesn't use a feature encodes (and hashes) exactly as before the feature existed (the golden trails)
        self.ext.encode(&mut w);
        w.b
    }

    pub fn decode(b: &[u8]) -> Result<State, DecodeError> {
        let mut r = R::new(b);
        if r.u32()? != STATE_MAGIC {
            return Err(DecodeError("not a state"));
        }
        if r.u16()? != STATE_VERSION {
            return Err(DecodeError("state version"));
        }
        let mut s = State::new(0);
        s.tick = r.u64()?;
        s.seed = r.u64()?;
        for _ in 0..r.u32()? {
            let e = Entity::decode(&mut r)?;
            s.entities.insert(e.id, e);
        }
        for _ in 0..r.u32()? {
            let (e, st, n) = (r.u32()?, r.u32()?, r.u32()?);
            s.rng_n.insert((e, st), n);
        }
        let mut last = 0u8;
        while !r.done() {
            let tag = r.u8()?;
            if tag <= last {
                return Err(DecodeError("trailing sections out of order"));
            }
            last = tag;
            match tag {
                t => s.ext.decode_section(t, &mut r)?,
            }
        }
        if !r.done() {
            return Err(DecodeError("trailing bytes"));
        }
        Ok(s)
    }

    /// xxh3 over the canonical encoding.
    pub fn hash(&self) -> u64 {
        xxhash_rust::xxh3::xxh3_64(&self.encode())
    }

    /// The first difference between two states: (entity id or u32::MAX for the header, field). None if equal.
    pub fn first_difference(&self, o: &State) -> Option<(u32, String)> {
        if self.tick != o.tick {
            return Some((u32::MAX, format!("tick {} vs {}", self.tick, o.tick)));
        }
        if self.seed != o.seed {
            return Some((u32::MAX, "seed".into()));
        }
        let ids: std::collections::BTreeSet<_> = self.entities.keys().chain(o.entities.keys()).copied().collect();
        for id in ids {
            match (self.entities.get(&id), o.entities.get(&id)) {
                (Some(a), Some(b)) => {
                    for ((name, va), (_, vb)) in a.fields().iter().zip(b.fields().iter()) {
                        if va != vb {
                            return Some((id, format!("{name}: {va:#x} vs {vb:#x}")));
                        }
                    }
                }
                (a, _) => return Some((id, if a.is_some() { "only in the first".into() } else { "only in the second".into() })),
            }
        }
        if self.rng_n != o.rng_n {
            return Some((u32::MAX, "rng counters".into()));
        }
        self.ext.first_difference(&o.ext)
    }
}

/// Rolls that write their counter back when dropped, so two uses in one tick never repeat a number.
pub struct RngGuard<'a> {
    pub rolls: Rolls,
    counters: &'a mut BTreeMap<(EntityId, u32), u32>,
}

impl std::ops::Deref for RngGuard<'_> {
    type Target = Rolls;
    fn deref(&self) -> &Rolls {
        &self.rolls
    }
}
impl std::ops::DerefMut for RngGuard<'_> {
    fn deref_mut(&mut self) -> &mut Rolls {
        &mut self.rolls
    }
}
impl Drop for RngGuard<'_> {
    fn drop(&mut self) {
        if self.rolls.n != 0 {
            self.counters.insert((self.rolls.entity, self.rolls.stream), self.rolls.n);
        }
    }
}
