//! Ragdolls, races, knock-downs and tossed items (the model physics: phys.rs steps them; ragdoll.rs and ragdoll_rules.rs
//! have the skeletons and the engine's pushes). Inputs 14 Knock, 15 Toss and 20 Race, event 11 Ragdoll, state sections
//! 2 ragdolls and 3 races.

use crate::codec::{DecodeError, R, W};
use crate::feature::{event, input, Cx, Ev, EventType, Feature, Flat, InputType, Op, Section, View};
use crate::input::Why;
use crate::state::{flag, Entity, EntityId, Kind, Tick, Vec3};
use std::collections::BTreeMap;

/// the actor is a ragdoll (`State::ext.ragdolls` has its bones): no locomotion, no character capsule; its `pos` follows
/// the ragdoll's root bone (a corpse's loot is where its ragdoll came to rest)
pub const RAGDOLL: u32 = 1024;

pub const FEATURE: Feature = Feature {
    name: "ragdoll",
    flags: &[(RAGDOLL, "RAGDOLL")],
    inputs: &[input::<op::Knock>(), input::<op::Toss>(), input::<op::Race>(), input::<op::Strike>(), input::<op::Grip>()],
    events: &[event::<ev::Ragdoll>(), event::<ev::Rock>()],
    tick_moved: Some(prop_strikes),
    tick_end: Some(tick_end),
    ..Feature::NONE
};

pub mod op {
    use super::*;

    /// Knock an NPC down: the engine's AIProcess::KnockExplosion (docs/re/RAGDOLL.md 2): every body pushed away from
    /// `from` (game units: the pusher's position) at `magnitude` metres per second times its part's multiplier; it gets
    /// up when still or after 15 s. Server only: Papyrus PushActorAway(akActor, afKnockbackForce) is exactly this, and a
    /// weapon hit whose attack data has a knock-down calls it with the attacker's position and that value.
    #[derive(Clone, PartialEq, Debug)]
    pub struct Knock {
        pub entity: EntityId,
        pub from: Vec3,
        pub magnitude: f32,
    }

    impl InputType for Knock {
        const CODE: u8 = 14;
        fn decode(r: &mut R) -> Result<Self, DecodeError> {
            Ok(Knock { entity: r.u32()?, from: Vec3::new(r.f32()?, r.f32()?, r.f32()?), magnitude: r.f32()? })
        }
    }

    impl Op for Knock {
        fn entity(&self) -> EntityId {
            self.entity
        }
        fn encode(&self, w: &mut W) {
            w.u32(self.entity);
            w.f32(self.from.x);
            w.f32(self.from.y);
            w.f32(self.from.z);
            w.f32(self.magnitude);
        }
        fn apply(&self, cx: &mut Cx<'_, '_>) {
            if !cx.server_only() {
                return;
            }
            let (from, magnitude) = (self.from, self.magnitude);
            if !(from.x.is_finite() && from.y.is_finite() && from.z.is_finite() && magnitude.is_finite()) {
                return;
            }
            // NPCs only: a player's body is its own game's (a player's ragdoll is a later step). The engine's gate (race
            // immobile or no knock-downs: none) is the world's; such a race's actor staggers in the engine instead
            // (not modelled: the sim has no stagger yet)
            let cause = crate::ragdoll_rules::Cause::Knock { from, magnitude };
            if cx.state.entities.get(&self.entity).is_some_and(|e| e.kind == Kind::Npc && !e.has(flag::DEAD)) && cx.world.start_ragdoll(cx.state, self.entity, &cause) {
                cx.emit(ev::Ragdoll { entity: self.entity, knocked: true });
            }
        }
    }

    /// A strike on an NPC (impact.rs, docs/design/ragdoll.md "Impacts"): impulse `j` (N s, world axes) at body `body`
    /// (255: the centre of mass), `local` of it kept on the struck body and its neighbours. The server decides it
    /// (who struck, how strong, the target's mass: impact::strike_impulse) and sends only the result. A standing target
    /// the impulse does not unbalance (impact::knocks_down) staggers: the Rock event and its recovery step. Server only.
    /// Input code 27 (assigned by the coordinator's number registry, 2026-11-21).
    #[derive(Clone, PartialEq, Debug)]
    pub struct Strike {
        pub entity: EntityId,
        pub j: Vec3,
        pub body: u8,
        pub local: f32,
    }

    impl InputType for Strike {
        const CODE: u8 = 27;
        fn decode(r: &mut R) -> Result<Self, DecodeError> {
            Ok(Strike { entity: r.u32()?, j: Vec3::new(r.f32()?, r.f32()?, r.f32()?), body: r.u8()?, local: r.f32()? })
        }
    }

    impl Op for Strike {
        fn entity(&self) -> EntityId {
            self.entity
        }
        fn encode(&self, w: &mut W) {
            w.u32(self.entity);
            w.f32(self.j.x);
            w.f32(self.j.y);
            w.f32(self.j.z);
            w.u8(self.body);
            w.f32(self.local);
        }
        fn apply(&self, cx: &mut Cx<'_, '_>) {
            if !cx.server_only() {
                return;
            }
            let (j, local) = (self.j, self.local);
            if !(j.x.is_finite() && j.y.is_finite() && j.z.is_finite() && local.is_finite()) || !(0.0..=1.0).contains(&local) || j.len() > 1.0e5 {
                return;
            }
            let body = (self.body != 255).then_some(self.body);
            if !cx.state.entities.get(&self.entity).is_some_and(|e| e.kind == Kind::Npc && !e.has(flag::DEAD)) {
                return;
            }
            // the world's strike (impact::knocks_down): it falls, or it stays up and staggers (the Rock event, the one
            // source of every game's flinch, and its recovery step); a world with no physics bodies: the ragdoll as told
            let contact = body.map_or(String::new(), |b| format!("#{b}"));
            match cx.world.strike_actor(cx.state, self.entity, j, &contact, local) {
                crate::world::Struck::Down => cx.emit(ev::Ragdoll { entity: self.entity, knocked: true }),
                crate::world::Struck::Rock(r, b) => cx.emit(ev::Rock { entity: self.entity, by: self.entity, body: b, dv: r.dv, point_dv: r.point_dv, bearing: r.bearing, step: r.step, secs: r.secs }),
                crate::world::Struck::None => {
                    let cause = crate::ragdoll_rules::Cause::Impact { j, body, local };
                    if cx.world.start_ragdoll(cx.state, self.entity, &cause) {
                        cx.emit(ev::Ragdoll { entity: self.entity, knocked: true });
                    }
                }
            }
        }
    }

    /// A VR hand's grip (docs/design/ragdoll.md "Grab, drag and lift by a VR hand"; impact.rs GRIP_*): player `entity`'s
    /// hand `hand` (0 left, 1 right). `kind` 0 grab: `target`'s body `body` (ragdoll body index) at `point` (metres, in
    /// that body's frame) with the hand at `pos` moving `vel` (game units, units/s); 1 hold (a stream, ~18 Hz, latest
    /// wins): the hand at `pos` moving `vel`; 2 release: let go, the hand's `vel` the throw. The server validates (the
    /// player drives `entity`, the hand within reach of its shoulder, the point on the body, an NPC: never an avatar);
    /// a standing target's limb is yanked (a strike: it falls or staggers), a ragdoll's is held by a spring capped by
    /// the holder's strength. Gated (impact::gate::GRIP, default off). Input code 28 (the coordinator's registry,
    /// 2026-11-21).
    #[derive(Clone, PartialEq, Debug)]
    pub struct Grip {
        pub entity: EntityId,
        pub hand: u8,
        pub kind: u8,
        pub target: EntityId,
        pub body: u8,
        pub point: Vec3,
        pub pos: Vec3,
        pub vel: Vec3,
    }

    pub const GRAB: u8 = 0;
    pub const HOLD: u8 = 1;
    pub const RELEASE: u8 = 2;

    impl InputType for Grip {
        const CODE: u8 = 28;
        fn decode(r: &mut R) -> Result<Self, DecodeError> {
            let (entity, hand, kind, target, body) = (r.u32()?, r.u8()?, r.u8()?, r.u32()?, r.u8()?);
            let mut v = [0f32; 9];
            for x in v.iter_mut() {
                *x = r.f32()?;
            }
            Ok(Grip { entity, hand, kind, target, body, point: Vec3::new(v[0], v[1], v[2]), pos: Vec3::new(v[3], v[4], v[5]), vel: Vec3::new(v[6], v[7], v[8]) })
        }
    }

    impl Op for Grip {
        fn entity(&self) -> EntityId {
            self.entity
        }
        fn encode(&self, w: &mut W) {
            w.u32(self.entity);
            w.u8(self.hand);
            w.u8(self.kind);
            w.u32(self.target);
            w.u8(self.body);
            for v in [self.point, self.pos, self.vel] {
                w.f32(v.x);
                w.f32(v.y);
                w.f32(v.z);
            }
        }
        fn apply(&self, cx: &mut Cx<'_, '_>) {
            // a player drives only its own hands (Cx::drive); the gate is the server's flag
            if cx.world.gates() & crate::impact::gate::GRIP == 0 {
                return;
            }
            let fin = |v: Vec3| v.x.is_finite() && v.y.is_finite() && v.z.is_finite();
            if self.hand > 1 || !fin(self.point) || !fin(self.pos) || !fin(self.vel) || self.vel.len() > 20.0 * crate::phys::UNITS_PER_M {
                return;
            }
            if let Err(why) = cx.drive(self.entity) {
                return cx.refuse(why);
            }
            super::grip(cx, self);
        }
    }

    /// A loose item enters the world moving (a drop, a throw: the server's grant path decides what and from where): a
    /// dynamic rigid body in the model physics. Server only.
    #[derive(Clone, PartialEq, Debug)]
    pub struct Toss {
        pub entity: EntityId,
        pub form: u32,
        pub pos: Vec3,
        pub vel: Vec3,
    }

    impl InputType for Toss {
        const CODE: u8 = 15;
        fn decode(r: &mut R) -> Result<Self, DecodeError> {
            Ok(Toss { entity: r.u32()?, form: r.u32()?, pos: Vec3::new(r.f32()?, r.f32()?, r.f32()?), vel: Vec3::new(r.f32()?, r.f32()?, r.f32()?) })
        }
    }

    impl Op for Toss {
        fn entity(&self) -> EntityId {
            self.entity
        }
        fn encode(&self, w: &mut W) {
            w.u32(self.entity);
            w.u32(self.form);
            for v in [self.pos, self.vel] {
                w.f32(v.x);
                w.f32(v.y);
                w.f32(v.z);
            }
        }
        fn apply(&self, cx: &mut Cx<'_, '_>) {
            if !cx.server_only() {
                return;
            }
            if cx.state.entities.contains_key(&self.entity) {
                return cx.refuse(Why::Exists);
            }
            let (pos, vel) = (self.pos, self.vel);
            if !(pos.x.is_finite() && pos.y.is_finite() && pos.z.is_finite() && vel.x.is_finite() && vel.y.is_finite() && vel.z.is_finite()) {
                return;
            }
            let mut e = Entity::new(self.entity, Kind::Prop, self.form, pos, 0.0);
            e.vel = vel;
            // a prop that rolls (gated): on its side, its axis across its travel, already rolling (no slip)
            if let Some(shape) = crate::impact::prop_shape(self.form).filter(|_| cx.world.gates() & crate::impact::gate::ROLLING_PROPS != 0) {
                let vh = crate::dmath::sqrt(vel.x * vel.x + vel.y * vel.y);
                if vh > 1e-3 {
                    let th = crate::dmath::atan2(vel.y, vel.x);
                    let (sh, ch) = (crate::dmath::sin(th * 0.5), crate::dmath::cos(th * 0.5));
                    e.rot = [0.0, 0.0, sh, ch];
                    let r = shape.radius * crate::phys::UNITS_PER_M;
                    e.angvel = Vec3::new(-vel.y / r, vel.x / r, 0.0);
                }
            }
            e.set(flag::DYNAMIC, true);
            cx.state.insert(e);
        }
    }

    /// An actor's race (races.rs: its skeleton, mass, flags). Server only.
    #[derive(Clone, PartialEq, Debug)]
    pub struct Race {
        pub entity: EntityId,
        pub race: u32,
    }

    impl InputType for Race {
        const CODE: u8 = 20;
        fn decode(r: &mut R) -> Result<Self, DecodeError> {
            Ok(Race { entity: r.u32()?, race: r.u32()? })
        }
    }

    impl Op for Race {
        fn entity(&self) -> EntityId {
            self.entity
        }
        fn encode(&self, w: &mut W) {
            w.u32(self.entity);
            w.u32(self.race);
        }
        fn apply(&self, cx: &mut Cx<'_, '_>) {
            if !cx.server_only() {
                return;
            }
            if cx.state.entities.contains_key(&self.entity) {
                cx.state.ext.races.insert(self.entity, self.race);
            }
        }
    }
}

pub mod ev {
    use super::*;

    /// An actor became a ragdoll (a death, or a knock-down when `knocked`): its bones are model physics from here
    #[derive(Clone, PartialEq, Debug)]
    pub struct Ragdoll {
        pub entity: EntityId,
        pub knocked: bool,
    }

    impl EventType for Ragdoll {
        const CODE: u32 = 11;
    }

    /// A strike that did not knock `entity` down (impact::rock): its stagger, by `by`, at body `body` (255: none).
    /// `dv` the centre of mass's level speed change (m/s) along `bearing` (radians, Skyrim's heading), `point_dv` the
    /// struck body's (the upper body's rock, a flinch), `step` metres of recovery step over `secs` (the server already
    /// moved an NPC's feet; a puppet eases it over `secs`). The one source of every game's flinch (the client's Flinch
    /// is drawn from this, not from the hit's kind). Event code 20 (the coordinator's registry, 2026-11-21).
    #[derive(Clone, PartialEq, Debug)]
    pub struct Rock {
        pub entity: EntityId,
        pub by: EntityId,
        pub body: u8,
        pub dv: f32,
        pub point_dv: f32,
        pub bearing: f32,
        pub step: f32,
        pub secs: f32,
    }

    impl EventType for Rock {
        const CODE: u32 = 20;
    }

    impl Ev for Rock {
        /// Flat: `c` = body | bearing in 1/65536 turns << 8 | step in mm << 24 | point_dv in cm/s << 40, `f` dv,
        /// `g` secs
        fn flat(&self) -> Flat {
            let turn = (self.bearing.rem_euclid(core::f32::consts::TAU) / core::f32::consts::TAU * 65536.0) as u64 & 0xFFFF;
            let mm = (self.step * 1000.0).clamp(0.0, 65535.0) as u64;
            let cms = (self.point_dv * 100.0).clamp(0.0, 65535.0) as u64;
            Flat { a: self.entity, b: self.by, c: self.body as u64 | turn << 8 | mm << 24 | cms << 40, f: self.dv, g: self.secs }
        }
        fn view(&self) -> View {
            View { target: Some(self.entity), by: Some(self.by), ..View::default() }
        }
    }

    impl Ev for Ragdoll {
        fn flat(&self) -> Flat {
            Flat { a: self.entity, c: self.knocked as u64, ..Flat::default() }
        }
        fn view(&self) -> View {
            View { target: Some(self.entity), ..View::default() }
        }
    }
}

/// The grip input (op::Grip): grab, hold, release. Distances in metres from here on (the ragdoll's own units).
fn grip(cx: &mut Cx<'_, '_>, g: &op::Grip) {
    use crate::impact::{GRIP_N, GRIP_REACH_M, GRIP_SHOULDER_M, GRIP_THROW_SECS};
    let u = crate::phys::UNITS_PER_M;
    let tick = cx.state.tick;
    let Some(holder) = cx.state.entities.get(&g.entity) else { return };
    // the shoulder anywhere from a kneel's to a stand's height (the holder bends to a body on the floor)
    let hz = g.pos.z / u - holder.pos.z / u;
    let shoulder = [holder.pos.x / u, holder.pos.y / u, holder.pos.z / u + hz.clamp(crate::impact::GRIP_KNEEL_M, GRIP_SHOULDER_M)];
    let strength = cx.state.ext.combat.fighters.get(&g.entity).map_or(1.0, |f| crate::impact::strength_of(f.stats.health, f.stats.stamina));
    let mut hand = [g.pos.x / u, g.pos.y / u, g.pos.z / u];
    let hv = [g.vel.x / u, g.vel.y / u, g.vel.z / u];
    let d = [hand[0] - shoulder[0], hand[1] - shoulder[1], hand[2] - shoulder[2]];
    let dl = crate::dmath::sqrt(d[0] * d[0] + d[1] * d[1] + d[2] * d[2]);
    let reach = dl <= GRIP_REACH_M;
    if !reach {
        // (a hold out of reach is clamped to the arm's length; a grab out of reach is refused below)
        hand = [0, 1, 2].map(|k| shoulder[k] + d[k] * GRIP_REACH_M / dl);
    }
    let mine = |h: &Held| h.holder == g.entity && h.hand == g.hand;
    match g.kind {
        op::GRAB => {
            if !reach {
                return cx.refuse(Why::OutOfReach);
            }
            // NPCs only: a player's body is an avatar (avatar-interactions.md: no grabbing another player)
            let Some(t) = cx.state.entities.get(&g.target).filter(|e| e.kind == Kind::Npc) else { return cx.refuse(Why::NoSuchEntity) };
            let tpos = t.pos;
            let p = g.point;
            if crate::dmath::sqrt(p.x * p.x + p.y * p.y + p.z * p.z) > crate::impact::GRIP_ON_BODY_M {
                return cx.refuse(Why::OutOfReach);
            }
            // one body per hand: a second grab by the same hand replaces the first
            for r in cx.state.ext.ragdolls.0.values_mut() {
                r.grips.retain(|h| !mine(h));
            }
            if !cx.state.ext.ragdolls.contains_key(&g.target) {
                // standing: the limb is yanked out from under him by the hand's motion (a strike at that body)
                let (nx, ny) = (tpos.x / u - hand[0], tpos.y / u - hand[1]);
                let near = crate::dmath::sqrt(nx * nx + ny * ny);
                if near > 1.2 {
                    return cx.refuse(Why::OutOfReach);
                }
                let speed = crate::dmath::sqrt(hv[0] * hv[0] + hv[1] * hv[1] + hv[2] * hv[2]);
                let kg = cx.world.actor_kg(cx.state, g.target);
                let limb_kg = 15.0 * kg / 80.0;
                let jm = crate::impact::yank_held(crate::impact::yank_impulse(strength, speed, limb_kg), kg, hv[2] / speed.max(1e-3));
                if jm <= 0.0 || speed <= 1e-3 {
                    return;
                }
                let j = Vec3::new(hv[0] / speed * jm, hv[1] / speed * jm, hv[2] / speed * jm);
                match cx.world.strike_actor(cx.state, g.target, j, &format!("#{}", g.body), 0.7) {
                    crate::world::Struck::Down => cx.emit(ev::Ragdoll { entity: g.target, knocked: true }),
                    crate::world::Struck::Rock(r, body) => {
                        return cx.emit(ev::Rock { entity: g.target, by: g.entity, body, dv: r.dv, point_dv: r.point_dv, bearing: r.bearing, step: r.step, secs: r.secs });
                    }
                    crate::world::Struck::None => return,
                }
            }
            let Some(r) = cx.state.ext.ragdolls.get_mut(&g.target) else { return };
            if g.body as usize >= r.bones.len() {
                return cx.refuse(Why::BadValue);
            }
            let held = Held { holder: g.entity, hand: g.hand, body: g.body, point: [p.x, p.y, p.z], hand_pos: hand, hand_vel: hv, at: tick, strength, slip: 0 };
            let at = r.grips.partition_point(|h| (h.holder, h.hand) < (g.entity, g.hand));
            r.grips.insert(at, held);
            wake_held(r, tick);
        }
        op::HOLD => {
            for r in cx.state.ext.ragdolls.0.values_mut() {
                if let Some(h) = r.grips.iter_mut().find(|h| mine(h)) {
                    h.hand_pos = hand;
                    h.hand_vel = hv;
                    h.at = tick;
                    wake_held(r, tick);
                }
            }
        }
        op::RELEASE => {
            let mut throw = None;
            for (&id, r) in cx.state.ext.ragdolls.0.iter_mut() {
                if let Some(i) = r.grips.iter().position(|h| mine(h)) {
                    let h = r.grips.remove(i);
                    // the throw: the hand's velocity over the held body's, a short shove capped by the grip
                    let b = &r.bones[h.body as usize];
                    let dv = [hv[0] - b.vel[0], hv[1] - b.vel[1], hv[2] - b.vel[2]];
                    throw = Some((id, h.body as usize, dv, GRIP_N * h.strength * GRIP_THROW_SECS));
                }
            }
            if let Some((id, body, dv, cap)) = throw {
                // the held body and its share of the rest (a quarter of the whole, as the hold's spring carries)
                let kg = 0.25 * cx.world.actor_kg(cx.state, id);
                let j = dv.map(|x| x * kg);
                let n = crate::dmath::sqrt(j[0] * j[0] + j[1] * j[1] + j[2] * j[2]);
                let s = if n > cap && n > 0.0 { cap / n } else { 1.0 };
                cx.world.push_ragdoll_body(cx.state, id, body, Vec3::new(j[0] * s, j[1] * s, j[2] * s), Vec3::ZERO);
            }
        }
        _ => cx.refuse(Why::BadValue),
    }
}

/// A held ragdoll is awake and stays down (no rest, no get-up while a hand holds it).
fn wake_held(r: &mut RagdollState, tick: Tick) {
    if r.rest {
        r.mark = RagdollState::centroid(&r.bones);
        r.mark_at = tick;
    }
    r.rest = false;
    r.still = 0;
    r.since = tick;
    r.getup_until = 0;
}

/// Rolling props (gated: impact::gate::ROLLING_PROPS) striking standing characters, after every character moved and
/// before the physics step: a prop of a known shape (impact::prop_shape) whose sweep this tick reaches a character's
/// capsule, closing faster than 0.3 m/s, gives it the collision's impulse (impact::prop_impact by the two masses) at
/// the body at the prop's height; the prop keeps the rest of its momentum. The character falls or staggers by the
/// model (World::strike_actor); the step then resolves the prop against the ragdoll or the capsule. In id order.
fn prop_strikes(cx: &mut Cx<'_, '_>) {
    if cx.world.gates() & crate::impact::gate::ROLLING_PROPS == 0 {
        return;
    }
    let u = crate::phys::UNITS_PER_M;
    let props: Vec<(EntityId, crate::impact::PropShape)> = cx.state.entities.values().filter(|e| e.has(flag::DYNAMIC)).filter_map(|e| crate::impact::prop_shape(e.form).map(|s| (e.id, s))).collect();
    for (pid, shape) in props {
        let chars: Vec<EntityId> = cx.state.entities.values().filter(|e| matches!(e.kind, Kind::Npc | Kind::Player) && !e.has(flag::DEAD) && !e.has(RAGDOLL)).map(|e| e.id).collect();
        for cid in chars {
            let (p, v) = { let e = &cx.state.entities[&pid]; (e.pos, e.vel) };
            let c = cx.state.entities[&cid].pos;
            // height: the prop's centre within the capsule's span
            if p.z + shape.half_h.max(shape.radius) * u < c.z || p.z - shape.radius * u > c.z + crate::phys::BODY_H {
                continue;
            }
            // the closest approach of the prop's centre to the capsule's axis over this tick's sweep (level)
            let (dx, dy) = (p.x - c.x, p.y - c.y);
            let (vx, vy) = (v.x * crate::sim::DT, v.y * crate::sim::DT);
            let vv = vx * vx + vy * vy;
            let t = if vv > 1e-9 { (-(dx * vx + dy * vy) / vv).clamp(0.0, 1.0) } else { 0.0 };
            let (qx, qy) = (dx + vx * t, dy + vy * t);
            let dist = crate::dmath::sqrt(qx * qx + qy * qy);
            if dist > shape.radius * u + crate::phys::BODY_R || dist < 1e-3 {
                continue;
            }
            // the normal from the character to the prop; the closing speed along it (m/s)
            let n = (qx / dist, qy / dist);
            let closing = -(v.x * n.0 + v.y * n.1) / u;
            if closing < 0.3 {
                continue;
            }
            let big = cx.world.actor_kg(cx.state, cid);
            let jm = crate::impact::prop_impact(shape.kg, big, closing);
            let j = Vec3::new(-n.0 * jm, -n.1 * jm, 0.0);
            // the body at the prop's height over the feet (a rolled barrel takes the shins)
            let h = (p.z - c.z) / u;
            let contact = if h < 0.55 { "L Calf" } else if h < 0.95 { "Pelvis" } else { "Spine1" };
            match cx.world.strike_actor(cx.state, cid, j, contact, 0.5) {
                crate::world::Struck::Down => cx.emit(ev::Ragdoll { entity: cid, knocked: true }),
                crate::world::Struck::Rock(r, body) => cx.emit(ev::Rock { entity: cid, by: pid, body, dv: r.dv, point_dv: r.point_dv, bearing: r.bearing, step: r.step, secs: r.secs }),
                crate::world::Struck::None => continue,
            }
            if let Some(e) = cx.state.entities.get_mut(&pid) {
                let dvn = jm / shape.kg * u;
                e.vel = Vec3::new(e.vel.x + n.0 * dvn, e.vel.y + n.1 * dvn, e.vel.z);
            }
        }
    }
}

/// An actor removed takes its ragdoll with it.
fn tick_end(cx: &mut Cx<'_, '_>) {
    if !cx.state.ext.ragdolls.is_empty() {
        let ents = &cx.state.entities;
        cx.state.ext.ragdolls.retain(|id, _| ents.contains_key(id));
    }
}

/// The actors that are ragdolls, by entity id (`State::ext.ragdolls`; phys.rs steps them). Section 2.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Ragdolls(pub BTreeMap<EntityId, RagdollState>);

/// The actors' races (a race's form id: races.rs has its skeleton, mass and flags), where the server knows it
/// (`State::ext.races`), and the actors whose scale is not 1 (`scales`: the actor's 3D root scale, the race's height x
/// the NPC's height x the reference's scale; a ragdoll is built at it). Section 3: the race pairs, then, only when
/// `scales` has any (the count's top bit set), the scale pairs, so a state with no scaled actor encodes as before.
/// The third map is the actors' traits the rules read from their NPC base (`TRAIT_*` bits, nonzero only), encoded after
/// the scales only when any actor has one (the count's second bit), so a state with none encodes as before.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Races(pub BTreeMap<EntityId, u32>, pub BTreeMap<EntityId, f32>, pub BTreeMap<EntityId, u32>);

/// The actor's NPC base carries ImmuneStrongUnrelentingForce (combat/shouts.rs IMMUNE_STRONG_UF_NPCS): Unrelenting Force's
/// third word staggers it and does not push it down.
pub const TRAIT_IMMUNE_STRONG_UF: u32 = 1;

/// The traits an actor of this NPC base has (the server sets them with its race).
pub fn traits_of_base(base: u32) -> u32 {
    if crate::combat::shouts::immune_strong_uf(base) {
        TRAIT_IMMUNE_STRONG_UF
    } else {
        0
    }
}

impl Races {
    /// The actor's scale (1 when it has none here).
    pub fn scale(&self, id: EntityId) -> f32 {
        self.1.get(&id).copied().filter(|s| !crate::ragdoll::unit_scale(*s)).unwrap_or(1.0)
    }
    /// The actor's traits (`TRAIT_*`; 0 when none).
    pub fn traits(&self, id: EntityId) -> u32 {
        self.2.get(&id).copied().unwrap_or(0)
    }
    /// Record an actor's traits; 0 forgets them.
    pub fn set_traits(&mut self, id: EntityId, t: u32) {
        if t == 0 {
            self.2.remove(&id);
        } else {
            self.2.insert(id, t);
        }
    }
    /// Record an actor's scale; 1 (or not a usable scale) forgets it.
    pub fn set_scale(&mut self, id: EntityId, s: f32) {
        if crate::ragdoll::unit_scale(s) {
            self.1.remove(&id);
        } else {
            self.1.insert(id, s);
        }
    }
}

macro_rules! map_newtype {
    ($t:ident, $v:ty) => {
        impl std::ops::Deref for $t {
            type Target = BTreeMap<EntityId, $v>;
            fn deref(&self) -> &Self::Target {
                &self.0
            }
        }
        impl std::ops::DerefMut for $t {
            fn deref_mut(&mut self) -> &mut Self::Target {
                &mut self.0
            }
        }
        impl<'a> IntoIterator for &'a $t {
            type Item = (&'a EntityId, &'a $v);
            type IntoIter = std::collections::btree_map::Iter<'a, EntityId, $v>;
            fn into_iter(self) -> Self::IntoIter {
                self.0.iter()
            }
        }
        impl<'a> IntoIterator for &'a mut $t {
            type Item = (&'a EntityId, &'a mut $v);
            type IntoIter = std::collections::btree_map::IterMut<'a, EntityId, $v>;
            fn into_iter(self) -> Self::IntoIter {
                self.0.iter_mut()
            }
        }
    };
}
map_newtype!(Ragdolls, RagdollState);
map_newtype!(Races, u32);

impl Section for Ragdolls {
    const TAG: u8 = 2;
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    fn encode(&self, w: &mut W) {
        w.u32(self.0.len() as u32);
        for (id, r) in &self.0 {
            w.u32(*id);
            r.encode(w);
        }
    }
    fn decode(r: &mut R) -> Result<Self, DecodeError> {
        let n = r.u32()?;
        if n == 0 {
            return Err(DecodeError("an empty ragdoll section is not canonical"));
        }
        let mut m = BTreeMap::new();
        for _ in 0..n {
            let id = r.u32()?;
            m.insert(id, RagdollState::decode(r)?);
        }
        Ok(Ragdolls(m))
    }
    fn diff(&self, o: &Self) -> Option<(u32, String)> {
        let ids: std::collections::BTreeSet<_> = self.keys().chain(o.keys()).copied().collect();
        for id in ids {
            match (self.get(&id), o.get(&id)) {
                (Some(a), Some(b)) if a != b => {
                    let bone = a.bones.iter().zip(&b.bones).position(|(x, y)| x != y);
                    return Some((id, format!("ragdoll: {}", bone.map_or("header".to_string(), |k| format!("bone {k}")))));
                }
                (Some(_), Some(_)) => {}
                (a, _) => return Some((id, if a.is_some() { "ragdoll only in the first".into() } else { "ragdoll only in the second".into() })),
            }
        }
        None
    }
}

const SCALES_FOLLOW: u32 = 0x8000_0000;
const TRAITS_FOLLOW: u32 = 0x4000_0000;

impl Section for Races {
    const TAG: u8 = 3;
    fn is_empty(&self) -> bool {
        self.0.is_empty() && self.1.is_empty() && self.2.is_empty()
    }
    fn encode(&self, w: &mut W) {
        w.u32(self.0.len() as u32 | if self.1.is_empty() { 0 } else { SCALES_FOLLOW } | if self.2.is_empty() { 0 } else { TRAITS_FOLLOW });
        for (id, race) in &self.0 {
            w.u32(*id);
            w.u32(*race);
        }
        if !self.1.is_empty() {
            w.u32(self.1.len() as u32);
            for (id, s) in &self.1 {
                w.u32(*id);
                w.f32(*s);
            }
        }
        if !self.2.is_empty() {
            w.u32(self.2.len() as u32);
            for (id, t) in &self.2 {
                w.u32(*id);
                w.u32(*t);
            }
        }
    }
    fn decode(r: &mut R) -> Result<Self, DecodeError> {
        let head = r.u32()?;
        let (n, scales, traits) = (head & !(SCALES_FOLLOW | TRAITS_FOLLOW), head & SCALES_FOLLOW != 0, head & TRAITS_FOLLOW != 0);
        if n == 0 && !scales && !traits {
            return Err(DecodeError("an empty race section is not canonical"));
        }
        let mut m = BTreeMap::new();
        for _ in 0..n {
            let id = r.u32()?;
            m.insert(id, r.u32()?);
        }
        let mut sc = BTreeMap::new();
        if scales {
            let k = r.u32()?;
            if k == 0 {
                return Err(DecodeError("an empty scale list is not canonical"));
            }
            for _ in 0..k {
                let id = r.u32()?;
                let s = r.f32()?;
                if crate::ragdoll::unit_scale(s) {
                    return Err(DecodeError("an actor's scale of 1 is not canonical"));
                }
                sc.insert(id, s);
            }
        }
        let mut tr = BTreeMap::new();
        if traits {
            let k = r.u32()?;
            if k == 0 {
                return Err(DecodeError("an empty trait list is not canonical"));
            }
            for _ in 0..k {
                let id = r.u32()?;
                let t = r.u32()?;
                if t == 0 {
                    return Err(DecodeError("an actor's traits of 0 are not canonical"));
                }
                tr.insert(id, t);
            }
        }
        Ok(Races(m, sc, tr))
    }
    fn diff(&self, o: &Self) -> Option<(u32, String)> {
        if self == o {
            return None;
        }
        if self.0 == o.0 && self.1 == o.1 {
            let id = self.2.iter().chain(o.2.iter()).find(|(id, _)| self.2.get(id) != o.2.get(id)).map_or(u32::MAX, |(id, _)| *id);
            return Some((id, "traits".into()));
        }
        if self.0 == o.0 {
            let id = self.1.iter().chain(o.1.iter()).find(|(id, _)| self.1.get(id) != o.1.get(id)).map_or(u32::MAX, |(id, _)| *id);
            return Some((id, "scale".into()));
        }
        let id = self.iter().chain(o.iter()).find(|(id, r)| self.get(id) != o.get(id) || o.get(id) != Some(r)).map_or(u32::MAX, |(id, _)| *id);
        Some((id, "race".into()))
    }
}

/// One ragdoll bone's rigid body in the model physics: metres and seconds (Rapier's units, not game units: no
/// conversion between ticks), rotation (x, y, z, w).
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Bone {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub vel: [f32; 3],
    pub angvel: [f32; 3],
}

/// An actor's ragdoll (ragdoll.rs, phys.rs): which skeleton, and every bone's body in the skeleton's body order.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct RagdollState {
    /// the skeleton (ragdoll::Skeletons id)
    pub skel: u32,
    /// the tick it started, or last woke from rest (MAX_AWAKE_TICKS counts from it)
    pub since: Tick,
    /// consecutive ticks every bone has been below the rest speeds
    pub still: u16,
    /// the bones' centroid (metres) at `mark_at`: a ragdoll that jitters in place (a limb buzzing against a wall)
    /// without getting anywhere for a second rests too (phys.rs)
    pub mark: [f32; 3],
    pub mark_at: Tick,
    /// at rest: not simulated (and costs nothing) until something moving touches it
    pub rest: bool,
    /// a knock-down (the actor lives and gets up when it rests), not a death
    pub knocked: bool,
    /// a knocked-down actor getting up: the get-up clip plays until this tick (the bones are frozen; 0 = not getting up)
    pub getup_until: Tick,
    /// the actor's scale when it went limp (ragdoll::RagdollDef::scaled): its bodies are the skeleton's times this.
    /// 1 (or 0, the default) is the skeleton's own; encoded only when it is not (bit 2 of the flags byte)
    pub scale: f32,
    pub bones: Vec<Bone>,
    /// the hands holding it (op::Grip), sorted by (holder, hand); encoded only when any (bit 3 of the flags byte)
    pub grips: Vec<Held>,
    /// a knocked-down actor stays down at least this many ticks from `since`, however soon it is still (phys.rs
    /// `min_down_secs`: the blow's size; 0 = the engine's rule alone); encoded only when not 0 (bit 4 of the flags byte)
    pub down_min: u16,
    /// a knocked-down actor struck again while down: the tick the knock-down began (the first blow's `since`; 0 = `since`). The
    /// engine's own knock-down timer runs from its knock and a blow while down does not restart it (round 20: the engine let him
    /// go 14.3-14.9 s into a knock-down the server's later blows kept going 16.5 s), so the down time is capped from here
    /// (ragdoll_rules::CHAIN_DOWN_MAX); encoded only when not 0 (bit 5 of the flags byte)
    pub down_from: Tick,
    /// a recovery in progress (round 25, recover.rs: a blow he keeps his feet through, drawn by the server's driven body); the
    /// body is handed back at its `until`. Encoded only when any (bit 6 of the flags byte)
    pub recover: Option<crate::recover::Recover>,
}

/// One hand's hold on a ragdoll's body (op::Grip; applied by phys.rs before each step).
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Held {
    pub holder: EntityId,
    pub hand: u8,
    pub body: u8,
    /// the held point in the body's frame (metres)
    pub point: [f32; 3],
    /// the hand: where (metres) and its velocity (m/s), at tick `at`
    pub hand_pos: [f32; 3],
    pub hand_vel: [f32; 3],
    pub at: Tick,
    /// the holder's strength (impact::strength_of) when it grabbed
    pub strength: f32,
    /// consecutive ticks the hand has been more than GRIP_SLIP_M from the point
    pub slip: u16,
}

impl Held {
    fn encode(&self, w: &mut W) {
        w.u32(self.holder);
        w.u8(self.hand);
        w.u8(self.body);
        for x in self.point.iter().chain(&self.hand_pos).chain(&self.hand_vel) {
            w.f32(*x);
        }
        w.u64(self.at);
        w.f32(self.strength);
        w.u16(self.slip);
    }
    fn decode(r: &mut R) -> Result<Held, DecodeError> {
        let (holder, hand, body) = (r.u32()?, r.u8()?, r.u8()?);
        let mut v = [0f32; 9];
        for x in v.iter_mut() {
            *x = r.f32()?;
        }
        Ok(Held { holder, hand, body, point: [v[0], v[1], v[2]], hand_pos: [v[3], v[4], v[5]], hand_vel: [v[6], v[7], v[8]], at: r.u64()?, strength: r.f32()?, slip: r.u16()? })
    }
}

impl RagdollState {
    /// A ragdoll starting at `tick` with these bones (awake).
    pub fn new(skel: u32, tick: Tick, knocked: bool, bones: Vec<Bone>) -> RagdollState {
        RagdollState { skel, since: tick, still: 0, mark: Self::centroid(&bones), mark_at: tick, rest: false, knocked, getup_until: 0, scale: 1.0, bones, grips: Vec::new(), down_min: 0, down_from: 0, recover: None }
    }

    /// The scale its skeleton is built at (1 for the skeleton's own).
    pub fn scale(&self) -> f32 {
        if crate::ragdoll::unit_scale(self.scale) {
            1.0
        } else {
            self.scale
        }
    }

    /// The mean of the bones' positions (metres).
    pub fn centroid(bones: &[Bone]) -> [f32; 3] {
        let mut c = [0f32; 3];
        for b in bones {
            for k in 0..3 {
                c[k] += b.pos[k];
            }
        }
        let n = bones.len().max(1) as f32;
        [c[0] / n, c[1] / n, c[2] / n]
    }

    pub fn encode(&self, w: &mut W) {
        w.u32(self.skel);
        w.u64(self.since);
        w.u16(self.still);
        for x in self.mark {
            w.f32(x);
        }
        w.u64(self.mark_at);
        let scaled = !crate::ragdoll::unit_scale(self.scale);
        let held = !self.grips.is_empty();
        let floor = self.down_min != 0;
        let chain = self.down_from != 0;
        let rec = self.recover.is_some();
        w.u8(self.rest as u8 | (self.knocked as u8) << 1 | (scaled as u8) << 2 | (held as u8) << 3 | (floor as u8) << 4 | (chain as u8) << 5 | (rec as u8) << 6);
        w.u64(self.getup_until);
        if let Some(rc) = &self.recover {
            rc.encode(w);
        }
        if floor {
            w.u16(self.down_min);
        }
        if chain {
            w.u64(self.down_from);
        }
        if scaled {
            w.f32(self.scale);
        }
        if held {
            w.u8(self.grips.len() as u8);
            for g in &self.grips {
                g.encode(w);
            }
        }
        w.u16(self.bones.len() as u16);
        for b in &self.bones {
            for x in b.pos.iter().chain(&b.rot).chain(&b.vel).chain(&b.angvel) {
                w.f32(*x);
            }
        }
    }
    pub fn decode(r: &mut R) -> Result<RagdollState, DecodeError> {
        let (skel, since, still) = (r.u32()?, r.u64()?, r.u16()?);
        let (mark, mark_at, bits) = ([r.f32()?, r.f32()?, r.f32()?], r.u64()?, r.u8()?);
        let getup_until = r.u64()?;
        if bits & 128 != 0 {
            return Err(DecodeError("a ragdoll's flags byte has an unknown bit"));
        }
        let recover = if bits & 64 != 0 { Some(crate::recover::Recover::decode(r)?) } else { None };
        let down_min = if bits & 16 != 0 {
            let d = r.u16()?;
            if d == 0 {
                return Err(DecodeError("a ragdoll's down time floor of 0 is not canonical"));
            }
            d
        } else {
            0
        };
        let down_from = if bits & 32 != 0 {
            let t = r.u64()?;
            if t == 0 {
                return Err(DecodeError("a ragdoll's knock-down start of 0 is not canonical"));
            }
            t
        } else {
            0
        };
        let scale = if bits & 4 != 0 {
            let s = r.f32()?;
            if crate::ragdoll::unit_scale(s) {
                return Err(DecodeError("a ragdoll's scale of 1 is not canonical"));
            }
            s
        } else {
            1.0
        };
        let mut grips = Vec::new();
        if bits & 8 != 0 {
            let n = r.u8()?;
            if n == 0 {
                return Err(DecodeError("a ragdoll's empty grip list is not canonical"));
            }
            for _ in 0..n {
                grips.push(Held::decode(r)?);
            }
        }
        let n = r.u16()? as usize;
        let mut bones = Vec::with_capacity(n);
        for _ in 0..n {
            let mut v = [0f32; 13];
            for x in v.iter_mut() {
                *x = r.f32()?;
            }
            bones.push(Bone { pos: [v[0], v[1], v[2]], rot: [v[3], v[4], v[5], v[6]], vel: [v[7], v[8], v[9]], angvel: [v[10], v[11], v[12]] });
        }
        Ok(RagdollState { skel, since, still, mark, mark_at, rest: bits & 1 != 0, knocked: bits & 2 != 0, getup_until, scale, bones, grips, down_min, down_from, recover })
    }
}

