//! Who can move whom, and how far: the impact model (docs/design/ragdoll.md "Impacts: strength and mass").
//!
//! The engine's KnockExplosion (ragdoll_rules.rs, docs/re/RAGDOLL.md 2) gives every body the same velocity change away
//! from the pusher's feet: mass never enters, and from a pusher a metre and a half away the torso leaves at 38 degrees
//! up (the review video's "light, kicked forward and UP"). The engine has no rule for who is strong enough to move whom.
//! This model is ours (stated, gated by `CellWorld::impact_model`, default on):
//!
//! - **A strike is a collision** between the attacker's striking mass `m_s` (a share of its body mass, plus the weapon or
//!   object) moving at `v` and the target's body mass `M`: the impulse is `J = (1 + e) * m_s * M / (m_s + M) * v`. A
//!   dragon's tail (m_s >> M) gives any human about (1 + e) * v whatever he weighs: a doll. A human's shove on a giant
//!   (m_s << M) gives J of about (1 + e) * m_s * v, spread over the giant's 510 kg: he barely moves.
//! - Body masses are the engine's: each skeleton.nif's rigid bodies (human 80 kg, draugr 95, troll 450, giant 510; the
//!   engine reported 82.4 for Orgnar). A race whose skeleton is not on hand uses `side_mass_kg` (ours, stated).
//! - **Strength** within a species scales the strike's speed by sqrt(strength) (a muscle's force over the same stroke:
//!   1/2 m v^2 = F d). `strength_of(health, stamina)` is the stated default (1 for a level-1 Nord's 100 + 100).
//! - **Direction** is the attack's: level for pushes and kicks (no upward launch), an attack's own elevation for an
//!   uppercut or a giant's club. PushActorAway (scripts, shouts) keeps the engine's momentum on a human (its per-part
//!   push summed: 60.5 kg x force on the human skeleton) but levelled at the target's centre of mass and spread over the
//!   target's own mass, so a troll or a giant moves less.
//! - **The response** is rigid at the moment of impact (momentum and angular momentum about the centre of mass exact:
//!   every body gets dv + dw x r), plus a local share on the struck body and its neighbours (a punch snaps the head)
//!   that sums to zero momentum. Rapier's joints then carry it through the limp body.
//! - **Falling**: a strike knocks the target down only when it would lose its balance: the centre of mass's horizontal
//!   change at least `FALL_DV_COM`, or a struck leg's at least `FALL_DV_LEG` (a sweep). Below that the target stays up
//!   (a stagger the sim does not model yet). PushActorAway always knocks down (the engine's KnockExplosion).

use crate::dmath;
use crate::ragdoll::RagdollDef;
use crate::state::{Bone, Vec3};

static ENGINE_PUSH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The server's emergency off switch (--sim-engine-push): worlds made after this push as the engine does (no model).
pub fn set_engine_push(on: bool) {
    ENGINE_PUSH.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Whether new worlds use this model (the default) rather than the engine's KnockExplosion.
pub fn model_on() -> bool {
    !ENGINE_PUSH.load(std::sync::atomic::Ordering::Relaxed)
}

/// The engine's knock-down momentum on a human per unit of PushActorAway force: the human skeleton's bodies' masses
/// times their part multipliers (docs/re/RAGDOLL.md 1), summed (kg).
pub const PUSH_REF_KG: f32 = 60.5;
/// A strike knocks a standing target down when its centre of mass's horizontal speed changes by this much (m/s) ...
pub const FALL_DV_COM: f32 = 1.4;
/// ... or a struck leg's (thigh, calf, foot) by this much (m/s): a sweep.
pub const FALL_DV_LEG: f32 = 1.0;
/// A grabbing hand's pull, the most it holds against (N), times the attacker's strength and mass ratio (ours).
pub const GRIP_N: f32 = 700.0;

/// The striking body and its motion: a share of the attacker's body mass, a weapon's or object's own mass, its speed,
/// how much it rebounds, the push's elevation, and how much of the impulse stays on the struck body.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Strike {
    pub name: &'static str,
    /// the share of the attacker's body mass behind the blow
    pub body_share: f32,
    /// a weapon's or a thrown/rolled object's own mass (kg)
    pub extra_kg: f32,
    /// the striking mass's speed for strength 1 (m/s)
    pub speed: f32,
    /// restitution of the collision (0: the striker stays in contact, a push; up to 1: a hard rebound)
    pub e: f32,
    /// a cutting edge passes through: only this share of the momentum is delivered (1 blunt)
    pub delivered: f32,
    /// degrees above level (negative: downward)
    pub elevation: f32,
    /// the share of the impulse kept on the struck body and its neighbours (the rest moves the whole body)
    pub local: f32,
}

/// The gauntlet's attack table (ours, from human biomechanics; docs/design/ragdoll.md has the sources and the table).
pub mod strikes {
    use super::Strike;
    const fn s(name: &'static str, body_share: f32, extra_kg: f32, speed: f32, e: f32, delivered: f32, elevation: f32, local: f32) -> Strike {
        Strike { name, body_share, extra_kg, speed, e, delivered, elevation, local }
    }
    /// a hand on the chest, moving him aside
    pub const NUDGE: Strike = s("nudge", 0.10, 0.0, 1.0, 0.0, 1.0, 0.0, 0.1);
    /// two hands, legs and back behind it
    pub const SHOVE: Strike = s("shove", 0.35, 0.0, 2.6, 0.0, 1.0, 0.0, 0.1);
    /// a front (push) kick: the leg's mass at its speed
    pub const KICK: Strike = s("kick", 0.17, 0.0, 6.5, 0.1, 1.0, 0.0, 0.3);
    /// a punch: the fist and forearm with some body behind it
    pub const PUNCH: Strike = s("punch", 0.05, 0.0, 8.0, 0.2, 1.0, 5.0, 0.6);
    /// a body blow (a hook to the ribs)
    pub const BODY_BLOW: Strike = s("body-blow", 0.06, 0.0, 7.0, 0.1, 1.0, 0.0, 0.4);
    /// a low sweeping kick to the shins
    pub const LEG_SWEEP: Strike = s("leg-sweep", 0.15, 0.0, 6.0, 0.0, 1.0, 0.0, 0.6);
    /// a sword's slash: the arm and a 1.4 kg blade, a cut delivers half its momentum
    pub const SWORD: Strike = s("sword", 0.04, 1.4, 11.0, 0.0, 0.5, 0.0, 0.5);
    /// a mace's blow: the arm and a 2.5 kg head
    pub const MACE: Strike = s("mace", 0.05, 2.5, 9.0, 0.2, 1.0, -10.0, 0.5);
    /// a two-handed warhammer
    pub const WARHAMMER: Strike = s("warhammer", 0.08, 5.0, 8.0, 0.2, 1.0, -10.0, 0.4);
    /// a shield bash with the body behind it (the Shield Charge's sprint bash is 1.8x)
    pub const SHIELD_BASH: Strike = s("shield-bash", 0.25, 6.0, 4.0, 0.1, 1.0, 0.0, 0.2);
    /// an arrow: 25 g at 55 m/s (a draw of the game's longbow; the momentum is all it has)
    pub const ARROW: Strike = s("arrow", 0.0, 0.025, 55.0, 0.0, 1.0, 0.0, 0.8);
    /// a rolling 60 kg barrel at 3 m/s, at the shins (no attacker body)
    pub const BARREL: Strike = s("barrel", 0.0, 60.0, 3.0, 0.3, 1.0, 0.0, 0.5);
    /// a troll's swipe: its arm (a tenth of 450 kg) at 8 m/s
    pub const TROLL_SWIPE: Strike = s("troll-swipe", 0.10, 0.0, 8.0, 0.3, 1.0, 10.0, 0.2);
    /// a giant's club: the arm and a 30 kg club, swung up (the giant's launch)
    pub const GIANT_CLUB: Strike = s("giant-club", 0.10, 30.0, 10.0, 0.3, 1.0, 35.0, 0.1);
    /// a dragon's tail sweep
    pub const DRAGON_TAIL: Strike = s("dragon-tail", 0.10, 0.0, 9.0, 0.3, 1.0, 10.0, 0.1);
    /// a dragon's bite, tossing upward
    pub const DRAGON_BITE: Strike = s("dragon-bite", 0.06, 0.0, 6.0, 0.0, 1.0, 40.0, 0.3);
    /// an open-handed smack to the face: the hand and forearm (~1 kg of the arm moving) at 9 m/s, most of it on the head
    pub const SLAP: Strike = s("slap", 0.015, 0.0, 9.0, 0.3, 1.0, 0.0, 0.8);
    /// a shove from above (a man on a step, two hands on the shoulders) and from below (under the ribs, lifting)
    pub const SHOVE_DOWN: Strike = s("shove-down", 0.35, 0.0, 2.6, 0.0, 1.0, -30.0, 0.1);
    pub const SHOVE_UP: Strike = s("shove-up", 0.35, 0.0, 2.6, 0.0, 1.0, 30.0, 0.1);
    /// thrown objects (no body behind them): a tankard 0.5 kg at 12 m/s, a bucket 3 kg at 8, a rock 5 kg at 10, a chair 7 kg
    /// at 6
    pub const MUG: Strike = s("thrown-mug", 0.0, 0.5, 12.0, 0.3, 1.0, 0.0, 0.8);
    pub const BUCKET: Strike = s("thrown-bucket", 0.0, 3.0, 8.0, 0.2, 1.0, 0.0, 0.6);
    pub const ROCK: Strike = s("thrown-rock", 0.0, 5.0, 10.0, 0.2, 1.0, 0.0, 0.7);
    pub const CHAIR: Strike = s("thrown-chair", 0.0, 7.0, 6.0, 0.2, 1.0, 0.0, 0.4);
    pub const ALL: [Strike; 16] = [NUDGE, SHOVE, KICK, PUNCH, BODY_BLOW, LEG_SWEEP, SWORD, MACE, WARHAMMER, SHIELD_BASH, ARROW, BARREL, TROLL_SWIPE, GIANT_CLUB, DRAGON_TAIL, DRAGON_BITE];
}

/// A race's body mass (kg) where its skeleton.nif is not on hand (ours, stated: a dragon of Skyrim's size, about 3 t;
/// mammoth 6 t; else the race's Mass actor value times the human's 80 kg).
pub fn side_mass_kg(edid: &str, mass_av: f32) -> f32 {
    match edid {
        e if e.starts_with("Dragon") || e.starts_with("DLC1UndeadDragon") || e.starts_with("AlduinRace") => 3000.0,
        e if e.starts_with("Mammoth") => 6000.0,
        _ => 80.0 * mass_av.max(0.05),
    }
}

/// An actor's strength from its actor values (ours: the user's 11-20 "based on health?" taken as health and stamina
/// together, 1 for a level-1 Nord's 100 and 100, clamped to 0.5 .. 2).
pub fn strength_of(health: f32, stamina: f32) -> f32 {
    ((health + stamina) / 200.0).clamp(0.5, 2.0)
}

/// The impulse a strike delivers to a free target of mass `target_kg` (N s), by an attacker of body mass `attacker_kg`
/// and `strength`.
pub fn strike_impulse(s: &Strike, attacker_kg: f32, strength: f32, target_kg: f32) -> f32 {
    let ms = s.body_share * attacker_kg + s.extra_kg;
    if ms <= 0.0 || target_kg <= 0.0 {
        return 0.0;
    }
    let v = s.speed * dmath::sqrt(strength.max(0.0));
    (1.0 + s.e) * ms * target_kg / (ms + target_kg) * v * s.delivered
}

/// The strike's direction: `bearing` (radians, the way the blow travels, Skyrim's heading: 0 north, clockwise) lifted
/// by its elevation.
pub fn strike_dir(s: &Strike, bearing: f32) -> Vec3 {
    let el = s.elevation.to_radians();
    let (ce, se) = (dmath::cos(el), dmath::sin(el));
    Vec3::new(dmath::sin(bearing) * ce, dmath::cos(bearing) * ce, se)
}

/// A killing blow's size at which the death strike is the plain blow (damage points; ours).
pub const DEATH_REF_DAMAGE: f32 = 25.0;

/// The killing blow under the impact model (ours, stated in docs/design/ragdoll.md "Death blows"; the engine's own
/// death push, `ragdoll_rules::death_push`, is ~16 m/s per torso body for a 15-damage blow with no cap: corpses flew
/// ~2 m). The blow is a strike by a strength-1 human: a sword's for a melee kill, an arrow's for a ranged one, times
/// the spell multiplier `mult`, times the damage over [`DEATH_REF_DAMAGE`] (clamped 0.5 .. 3: a huge blow throws, a
/// normal one drops the body roughly where it stood). Level along the hit's direction (a kill never launches upward),
/// at the body whose centre is nearest the hit point (`hit_m`, metres). Returns (impulse N s, body, local share).
pub fn death_strike(def: &RagdollDef, bones: &[Bone], hit_m: [f32; 3], hit_dir: Vec3, damage: f32, mult: f32, ranged: bool) -> ([f64; 3], Option<usize>, f32) {
    let s = if ranged { strikes::ARROW } else { strikes::SWORD };
    let target_kg: f32 = def.bodies.iter().map(|b| b.mass as f32).sum();
    let k = (damage / DEATH_REF_DAMAGE).clamp(0.5, 3.0) * mult.max(0.0);
    let jm = strike_impulse(&s, 80.0, 1.0, target_kg) * k;
    let l = dmath::sqrt(hit_dir.x * hit_dir.x + hit_dir.y * hit_dir.y);
    if l <= 1e-6 || jm <= 0.0 {
        return ([0.0; 3], None, 0.0);
    }
    let cs = body_coms(def, bones);
    let d2 = |c: &[f64; 3]| (0..3).map(|a| (c[a] - hit_m[a] as f64) * (c[a] - hit_m[a] as f64)).sum::<f64>();
    let body = (0..cs.len()).min_by(|&a, &b| d2(&cs[a]).partial_cmp(&d2(&cs[b])).unwrap_or(std::cmp::Ordering::Equal).then(a.cmp(&b)));
    ([(hit_dir.x / l * jm) as f64, (hit_dir.y / l * jm) as f64, 0.0], body, s.local)
}

/// The ragdoll's mass properties now: total mass, centre of mass, and the composite inertia about it (metres, kg).
pub struct Mass {
    pub kg: f64,
    pub com: [f64; 3],
    pub inertia: [[f64; 3]; 3],
}

pub fn qrot(q: [f64; 4], v: [f64; 3]) -> [f64; 3] {
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    let t = [2.0 * (y * v[2] - z * v[1]), 2.0 * (z * v[0] - x * v[2]), 2.0 * (x * v[1] - y * v[0])];
    [v[0] + w * t[0] + (y * t[2] - z * t[1]), v[1] + w * t[1] + (z * t[0] - x * t[2]), v[2] + w * t[2] + (x * t[1] - y * t[0])]
}

fn qmul(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    let (x1, y1, z1, w1) = (a[0], a[1], a[2], a[3]);
    let (x2, y2, z2, w2) = (b[0], b[1], b[2], b[3]);
    [w1 * x2 + x1 * w2 + y1 * z2 - z1 * y2, w1 * y2 - x1 * z2 + y1 * w2 + z1 * x2, w1 * z2 + x1 * y2 - y1 * x2 + z1 * w2, w1 * w2 - x1 * x2 - y1 * y2 - z1 * z2]
}

fn q64(q: [f32; 4]) -> [f64; 4] {
    [q[0] as f64, q[1] as f64, q[2] as f64, q[3] as f64]
}

/// Each body's centre of mass in the world (metres).
pub fn body_coms(def: &RagdollDef, bones: &[Bone]) -> Vec<[f64; 3]> {
    def.bodies
        .iter()
        .zip(bones)
        .map(|(d, b)| {
            let c = qrot(q64(b.rot), d.com);
            [b.pos[0] as f64 + c[0], b.pos[1] as f64 + c[1], b.pos[2] as f64 + c[2]]
        })
        .collect()
}

pub fn mass(def: &RagdollDef, bones: &[Bone]) -> Mass {
    let cs = body_coms(def, bones);
    let mut kg = 0.0;
    let mut com = [0.0; 3];
    for (d, c) in def.bodies.iter().zip(&cs) {
        kg += d.mass;
        for k in 0..3 {
            com[k] += d.mass * c[k];
        }
    }
    if kg > 0.0 {
        for v in com.iter_mut() {
            *v /= kg;
        }
    }
    let mut i = [[0.0; 3]; 3];
    for ((d, b), c) in def.bodies.iter().zip(bones).zip(&cs) {
        // the body's own principal inertia, turned into the world
        let q = qmul(q64(b.rot), d.inertia_frame);
        for a in 0..3 {
            let mut e = [0.0; 3];
            e[a] = 1.0;
            let ax = qrot(q, e);
            for r in 0..3 {
                for s in 0..3 {
                    i[r][s] += d.inertia[a] * ax[r] * ax[s];
                }
            }
        }
        // parallel axis
        let r = [c[0] - com[0], c[1] - com[1], c[2] - com[2]];
        let rr = r[0] * r[0] + r[1] * r[1] + r[2] * r[2];
        for a in 0..3 {
            for s in 0..3 {
                i[a][s] += d.mass * ((if a == s { rr } else { 0.0 }) - r[a] * r[s]);
            }
        }
    }
    Mass { kg, com, inertia: i }
}

fn inv3(m: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let c = |r1: usize, c1: usize, r2: usize, c2: usize| m[r1][c1] * m[r2][c2] - m[r1][c2] * m[r2][c1];
    let det = m[0][0] * c(1, 1, 2, 2) - m[0][1] * c(1, 0, 2, 2) + m[0][2] * c(1, 0, 2, 1);
    if det.abs() < 1e-12 {
        return [[0.0; 3]; 3];
    }
    let d = 1.0 / det;
    [
        [c(1, 1, 2, 2) * d, -c(0, 1, 2, 2) * d, c(0, 1, 1, 2) * d],
        [-c(1, 0, 2, 2) * d, c(0, 0, 2, 2) * d, -c(0, 0, 1, 2) * d],
        [c(1, 0, 2, 1) * d, -c(0, 0, 2, 1) * d, c(0, 0, 1, 1) * d],
    ]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// The bodies joined to `body` by a joint (and `body` itself), ascending.
pub fn neighbours(def: &RagdollDef, body: usize) -> Vec<usize> {
    let mut v = vec![body];
    for j in &def.joints {
        if j.a == body {
            v.push(j.b);
        } else if j.b == body {
            v.push(j.a);
        }
    }
    v.sort_unstable();
    v.dedup();
    v
}

/// What an impulse did at the moment of impact (the rigid response): the centre of mass's velocity change and the
/// struck point's (m/s).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Response {
    pub dv_com: [f32; 3],
    pub dv_point: [f32; 3],
    pub dw: [f32; 3],
}

impl Response {
    pub fn com_horizontal(&self) -> f32 {
        dmath::sqrt(self.dv_com[0] * self.dv_com[0] + self.dv_com[1] * self.dv_com[1])
    }
    pub fn point_horizontal(&self) -> f32 {
        dmath::sqrt(self.dv_point[0] * self.dv_point[0] + self.dv_point[1] * self.dv_point[1])
    }
}

/// The rigid response of the body (its bones as they are) to impulse `j` (N s, world axes) at body `body`'s centre of
/// mass (`None`: at the centre of mass of the whole), without changing it.
pub fn response(def: &RagdollDef, bones: &[Bone], body: Option<usize>, j: [f64; 3]) -> Response {
    let m = mass(def, bones);
    if m.kg <= 0.0 {
        return Response::default();
    }
    let cs = body_coms(def, bones);
    let p = body.and_then(|b| cs.get(b).copied()).unwrap_or(m.com);
    let r = [p[0] - m.com[0], p[1] - m.com[1], p[2] - m.com[2]];
    let dv = [j[0] / m.kg, j[1] / m.kg, j[2] / m.kg];
    let ii = inv3(m.inertia);
    let l = cross(r, j);
    let dw = [0, 1, 2].map(|a| ii[a][0] * l[0] + ii[a][1] * l[1] + ii[a][2] * l[2]);
    let at = cross(dw, r);
    Response { dv_com: dv.map(|x| x as f32), dv_point: [0, 1, 2].map(|k| (dv[k] + at[k]) as f32), dw: dw.map(|x| x as f32) }
}

/// Apply impulse `j` (N s) at body `body` (None: the centre of mass): every body gets the rigid response (dv + dw x r);
/// then `local` of it moves the struck body and its neighbours on top, paid back evenly by the whole so the total
/// momentum is exactly `j`.
pub fn apply(def: &RagdollDef, bones: &mut [Bone], body: Option<usize>, j: [f64; 3], local: f32) -> Response {
    let resp = response(def, bones, body, j);
    let m = mass(def, bones);
    let cs = body_coms(def, bones);
    let (dv, dw) = (resp.dv_com.map(|x| x as f64), resp.dw.map(|x| x as f64));
    for (b, c) in bones.iter_mut().zip(&cs) {
        let r = [c[0] - m.com[0], c[1] - m.com[1], c[2] - m.com[2]];
        let a = cross(dw, r);
        for k in 0..3 {
            b.vel[k] += (dv[k] + a[k]) as f32;
            b.angvel[k] += dw[k] as f32;
        }
    }
    if let Some(body) = body.filter(|&b| b < bones.len() && local > 0.0) {
        let group = neighbours(def, body);
        let mg: f64 = group.iter().map(|&g| def.bodies[g].mass).sum();
        if mg > 0.0 && m.kg > mg {
            let jl = j.map(|x| x * local as f64);
            for (i, b) in bones.iter_mut().enumerate() {
                let inside = group.binary_search(&i).is_ok();
                for k in 0..3 {
                    let add = if inside { jl[k] / mg } else { 0.0 } - jl[k] / m.kg;
                    b.vel[k] += add as f32;
                }
            }
        }
    }
    resp
}

/// PushActorAway's push in this model: the engine's momentum on a human (PUSH_REF_KG x force), level from the pusher at
/// the target's centre of mass height (a pusher standing on the same floor pushes level; one above pushes down), spread
/// by the engine's part multipliers (its shape: limbs lag) and scaled so the whole gets exactly that momentum.
pub fn push_away(def: &RagdollDef, bones: &mut [Bone], parts: &[u8], from_m: [f32; 3], feet_z_m: f32, force: f32) {
    let m = mass(def, bones);
    if m.kg <= 0.0 {
        return;
    }
    // the pusher's centre at the same height over its feet as the target's centre over its own
    // (within half a metre of the target's feet is the same floor: level)
    let lift = m.com[2] as f32 - feet_z_m;
    let dz = if (from_m[2] - feet_z_m).abs() < 0.5 { 0.0 } else { m.com[2] as f32 - (from_m[2] + lift) };
    let d = [m.com[0] as f32 - from_m[0], m.com[1] as f32 - from_m[1], dz];
    let l = dmath::sqrt(d[0] * d[0] + d[1] * d[1] + d[2] * d[2]);
    let dir = if l > 1e-4 { d.map(|x| x / l) } else { [0.0, 0.0, 1.0] };
    let w: Vec<f64> = parts.iter().map(|&p| crate::ragdoll_rules::part_mult(p) as f64).collect();
    let wm: f64 = def.bodies.iter().zip(&w).map(|(b, w)| b.mass * w).sum();
    if wm <= 0.0 {
        return;
    }
    let jmag = (PUSH_REF_KG * force) as f64;
    for ((b, w), _) in bones.iter_mut().zip(&w).zip(&def.bodies) {
        let dvb = jmag * w / wm;
        for k in 0..3 {
            b.vel[k] += (dir[k] as f64 * dvb) as f32;
        }
    }
}

/// A grab's pull this tick: the impulse (N s) toward `target` (metres, moving at `target_vel`) on a held body at `at`
/// moving at `vel`: a stiff
/// spring and damper whose force is capped at `max_n` (the grip: GRIP_N x the attacker's strength), over `dt`.
pub fn grab_impulse(at: [f32; 3], vel: [f32; 3], target: [f32; 3], target_vel: [f32; 3], body_kg: f32, max_n: f32, dt: f32) -> [f32; 3] {
    // critically damped at 4 Hz on the held body's own mass
    let w = 2.0 * core::f32::consts::PI * 4.0;
    let (kp, kd) = (body_kg * w * w, 2.0 * body_kg * w);
    let f = [0, 1, 2].map(|k| kp * (target[k] - at[k]) + kd * (target_vel[k] - vel[k]));
    let n = dmath::sqrt(f[0] * f[0] + f[1] * f[1] + f[2] * f[2]);
    let s = if n > max_n && n > 0.0 { max_n / n } else { 1.0 };
    f.map(|x| x * s * dt)
}

/// Would this strike's response knock a standing target down? (`leg`: the struck body is a thigh, calf or foot)
pub fn knocks_down(r: &Response, leg: bool) -> bool {
    r.com_horizontal() >= FALL_DV_COM || (leg && r.point_horizontal() >= FALL_DV_LEG)
}

/// Gates (bits of `CellWorld::gates`, server flags; each default OFF until its gym scene passes twice, ragdoll.md
/// "Gauntlet round 4"): combat hits through the model (a stagger below the fall, a fall above), rolling props, grips.
pub mod gate {
    /// `--sim-combat-strikes`: every melee and arrow hit is a strike by the model (stagger or fall)
    pub const COMBAT_STRIKES: u32 = 1;
    /// `--sim-rolling-props`: a prop of a known shape (`prop_shape`) rolls as its own rigid body and strikes characters
    pub const ROLLING_PROPS: u32 = 2;
    /// `--sim-grip`: the Grip input (28): a VR hand holds a ragdoll's body part, or pulls a standing actor's limb
    pub const GRIP: u32 = 4;
    /// `--ragdoll-active` (active.rs): the active layer's reflexes on a fall. Not set by hand: `gates()` reports the process's
    /// effective switch, so the server's `ok` carries it and every game's world steps the same falls (round 27)
    pub const RAGDOLL_ACTIVE: u32 = 8;
    /// `--ragdoll-recover` (recover.rs): balance without a fall. Like RAGDOLL_ACTIVE, from the effective switch (round 27)
    pub const RAGDOLL_RECOVER: u32 = 16;
}

static GATES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The server's flags: worlds made after this carry these gates (`CellWorld::gates`).
pub fn set_gates(bits: u32) {
    GATES.store(bits, std::sync::atomic::Ordering::Relaxed);
}

/// The gates worlds are made with: the flags set above plus the ragdoll layers' effective switches (round 27: the server's
/// --ragdoll-active / --ragdoll-recover were process statics outside the `ok` gates, so every game's world predicted the
/// passive fall and no recovery while the server stepped both, and each such fall's hash mismatched)
pub fn gates() -> u32 {
    let mut g = GATES.load(std::sync::atomic::Ordering::Relaxed) & !(gate::RAGDOLL_ACTIVE | gate::RAGDOLL_RECOVER);
    if crate::active::active() {
        g |= gate::RAGDOLL_ACTIVE;
    }
    if crate::recover::recover() {
        g |= gate::RAGDOLL_RECOVER;
    }
    g
}

/// A game's world takes the server's gates (its `ok`): the ragdoll layers' switches follow the server's (this process's
/// statics: a game has one world; a forced switch is changed only when it differs, so an unforced default stays unforced)
pub fn follow_ragdoll_gates(bits: u32) {
    let (a, r) = (bits & gate::RAGDOLL_ACTIVE != 0, bits & gate::RAGDOLL_RECOVER != 0);
    if crate::active::active() != a {
        crate::active::set_active(a);
    }
    if crate::recover::recover() != r {
        crate::recover::set_recover(r);
    }
}

/// Below the fall: the standing target's response, a stagger (ours). The engine plays its own stagger clip when its
/// rules say (combat.rs PerformStagger: when and how long the actor can't act); how far the body is moved is the
/// model's, the same on every screen: the centre of mass's level speed change `dv` (m/s) along `bearing`, braked by
/// a stepping person's `STAGGER_BRAKE` over `secs`, which carries it `step` metres; the struck body's own speed change
/// `point_dv` sizes the upper body's rock (a flinch). A blow under `STAGGER_STEP_DV` moves no feet (a flinch only).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rock {
    pub dv: f32,
    pub point_dv: f32,
    pub bearing: f32,
    pub step: f32,
    pub secs: f32,
}

/// A stepping person's braking (m/s^2; ours: a recovery step stops a 1.4 m/s lurch in about half a second)
pub const STAGGER_BRAKE: f32 = 3.0;
/// The level speed change under which the feet stay put (m/s; ours)
pub const STAGGER_STEP_DV: f32 = 0.15;
/// The longest recovery step (m): at the fall threshold, 1.4^2 / (2 x 3) = 0.33 m
pub const STAGGER_STEP_MAX: f32 = 0.6;

/// The stagger a response `r` (below the fall) makes.
pub fn rock(r: &Response) -> Rock {
    let dv = r.com_horizontal();
    let bearing = if dv > 1e-6 { dmath::atan2(r.dv_com[0], r.dv_com[1]) } else { 0.0 };
    let step = if dv < STAGGER_STEP_DV { 0.0 } else { (dv * dv / (2.0 * STAGGER_BRAKE)).min(STAGGER_STEP_MAX) };
    Rock { dv, point_dv: r.point_horizontal(), bearing, step, secs: (dv / STAGGER_BRAKE).clamp(0.15, 0.6) }
}

/// A combat hit as a strike (ours, stated in ragdoll.md "Gauntlet round 4"): `kind` the hit's (combat.rs: 0 light, 1
/// power, 2 bash, 3 power bash, 5 an arrow; a spell's hit is no strike: None), `class` the attacker's weapon class
/// (combat::Class as u8), `weight` the weapon's (WEAP weight, pounds), `shield` whether a bash is with a shield, an
/// attacker heavier than `CREATURE_KG` striking unarmed is a creature (a troll's swipe; a dragon's bite over 1 t).
/// A light attack (or a plain bash) swings at `LIGHT_SWING` of the table's full-swing speed (a power attack is the full
/// swing); a blocked blow delivers `BLOCKED_SHARE` of it, and nothing snaps.
pub fn combat_strike(kind: u8, class: u8, weight: f32, shield: bool, attacker_kg: f32, blocked: bool) -> Option<Strike> {
    let wkg = (weight * 0.4536).max(0.0);
    let mut s = match (kind, class) {
        (4, _) => return None,
        (5, _) => strikes::ARROW,
        (2 | 3, _) if shield => strikes::SHIELD_BASH,
        (2 | 3, 3) => Strike { extra_kg: wkg, ..strikes::SHIELD_BASH },
        (2 | 3, _) => Strike { name: "bash", extra_kg: wkg, ..strikes::SHIELD_BASH },
        (_, 0) if attacker_kg >= 1000.0 => strikes::DRAGON_BITE,
        (_, 0) if attacker_kg >= CREATURE_KG => strikes::TROLL_SWIPE,
        (_, 0) => strikes::PUNCH,
        // a two-hander: the warhammer's swing with the weapon's own mass (a greatsword cuts: half delivered)
        (_, 3) => Strike { extra_kg: wkg, delivered: if weight >= 24.0 { 1.0 } else { 0.5 }, ..strikes::WARHAMMER },
        // one-handed: a mace or a war axe (13+ lb) is blunt enough to deliver all; a sword or a dagger cuts
        (_, _) if weight >= 13.0 => Strike { extra_kg: wkg, ..strikes::MACE },
        (_, _) => Strike { extra_kg: wkg.max(0.3), ..strikes::SWORD },
    };
    // the table's speeds are full swings (a power attack); a light attack is a short, controlled one
    if kind == 0 || kind == 2 {
        s.speed *= LIGHT_SWING;
    }
    // a guard takes the blow on the shield or the blade and the braced arm: part of it arrives, nothing snaps
    if blocked {
        s.delivered *= BLOCKED_SHARE;
        s.local = 0.0;
    }
    Some(s)
}

/// A light attack's speed over the full swing's (ours: about half the swing's energy)
pub const LIGHT_SWING: f32 = 0.7;
/// The share of a blocked blow that reaches the body through the guard (ours)
pub const BLOCKED_SHARE: f32 = 0.6;
/// An unarmed attacker this heavy (kg) strikes as a creature, not a man's fist (ours: a troll is 450 kg)
pub const CREATURE_KG: f32 = 200.0;

/// A prop that rolls and strikes (ours, stated: the shapes of the barrels and casks Skyrim's cellars have, upright
/// cylinders; radius and half height in metres, mass in kg). Props of other forms keep the item box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PropShape {
    pub radius: f32,
    pub half_h: f32,
    pub kg: f32,
}

/// Base objects known to roll (`gate::ROLLING_PROPS`): real Skyrim.esm forms (no sim-only ids: the form space is the
/// games'), so every game draws the rolled ref with its own model. Sizes from the meshes' look (ours, to be measured
/// from the NIFs' bounds): Barrel01.NIF (BarrelFood01, a container) and Barrel02.nif (Barrel02Static) 0.62 m across,
/// 0.9 m tall, 60 kg full; MeadBarrel01.nif a smaller mead barrel, 30 kg; BreweryCaskLargeClosed01.nif, 150 kg.
pub const PROPS: [(u32, PropShape); 4] = [
    (PROP_BARREL, PropShape { radius: 0.31, half_h: 0.45, kg: 60.0 }),
    (PROP_BARREL_FOOD, PropShape { radius: 0.31, half_h: 0.45, kg: 60.0 }),
    (PROP_KEG, PropShape { radius: 0.24, half_h: 0.33, kg: 30.0 }),
    (PROP_CASK, PropShape { radius: 0.4, half_h: 0.55, kg: 150.0 }),
];
/// Barrel02Static (STAT, Skyrim.esm 0x0010C0E3: the Sleeping Giant has four by its walls)
pub const PROP_BARREL: u32 = 0x0010_C0E3;
/// BarrelFood01 (CONT 0x00000845)
pub const PROP_BARREL_FOOD: u32 = 0x0000_0845;
/// MeadBarrel01 (STAT 0x0001E3A3): the gauntlet's light barrel ("keg")
pub const PROP_KEG: u32 = 0x0001_E3A3;
/// BreweryCaskLargeClosed01 (STAT 0x0007F871)
pub const PROP_CASK: u32 = 0x0007_F871;

pub fn prop_shape(form: u32) -> Option<PropShape> {
    PROPS.iter().find(|(f, _)| *f == form).map(|(_, s)| *s)
}

/// A rolling prop of mass `m` meeting a standing character of mass `big_m` with closing speed `v` (m/s) along the
/// contact normal: the impulse (N s) the character receives, and the prop's speed change along the normal. The
/// barrel's staves against a body: restitution `PROP_E` (ours).
pub fn prop_impact(m: f32, big_m: f32, v: f32) -> f32 {
    if m <= 0.0 || big_m <= 0.0 || v <= 0.0 {
        return 0.0;
    }
    (1.0 + PROP_E) * m * big_m / (m + big_m) * v
}
pub const PROP_E: f32 = 0.2;

/// A grip (input 28) on a held body: the hand's spring (grab_impulse) capped at `GRIP_N` x the holder's strength;
/// it slips when the hand is this far (m) past the body it holds for `GRIP_SLIP_SECS` (a pull the grip can't hold:
/// a human hanging on to a giant's leg), and lapses with no hold stream for `GRIP_LAPSE_SECS`.
pub const GRIP_SLIP_M: f32 = 0.45;
pub const GRIP_SLIP_SECS: f32 = 0.5;
pub const GRIP_LAPSE_SECS: f32 = 0.5;
/// A hand reaches this far from the holder's shoulder (m: 0.75 m of arm plus the body's lean)
pub const GRIP_REACH_M: f32 = 1.0;
/// The holder's shoulder over its feet (m), standing, and kneeling to a body on the floor
pub const GRIP_SHOULDER_M: f32 = 1.4;
pub const GRIP_KNEEL_M: f32 = 0.5;
/// A grabbed point within this of the body's centre (m) is on it (the largest body's half length plus a hand)
pub const GRIP_ON_BODY_M: f32 = 0.45;
/// A release throws the body with at most this speed change (m/s) per unit of strength, over the held body's mass
/// share (the grip's impulse over 0.15 s: a throw is a short shove)
pub const GRIP_THROW_SECS: f32 = 0.15;
/// A grab on a standing actor's limb pulls it out from under him: the grip's force for `GRIP_YANK_SECS` along the
/// hand's motion (a strike at that body; impact::knocks_down decides the fall, FALL_DV_LEG for a leg)
pub const GRIP_YANK_SECS: f32 = 0.25;

/// The yank's impulse (N s) on a standing actor's limb by a holder of `strength` moving its hand at `hand_speed` (m/s):
/// the grip's force over the yank, but never more than the hand's own momentum could give the limb's share of the
/// body (`limb_kg`): a still hand pulls nothing out.
pub fn yank_impulse(strength: f32, hand_speed: f32, limb_kg: f32) -> f32 {
    (GRIP_N * strength.max(0.0) * GRIP_YANK_SECS).min(limb_kg.max(0.0) * 2.0 * hand_speed.max(0.0))
}

/// The floor's grip on a standing foot (ours, as the item and character friction: flagstone and boot leather)
pub const FOOT_FRICTION: f32 = 0.5;

/// How long the man's weight presses his feet to the floor during a blow, for the friction that holds them (s, ours: a
/// blow's contact and the first frames after it)
pub const FOOT_HOLD_SECS: f32 = 0.15;

/// A standing man's feet at the blow (round 8, ours; docs/design/ragdoll.md "Blend and sync"): the rigid response turns
/// a body about its centre of mass, so a blow at the chest swung a standing man's feet up and forward as his trunk went
/// back (the reviewers' "legs flung up"; #2320's feet rose 0.5 m). A man on his feet pivots about them: the floor gives
/// the impulse `F` at his feet that stops them (the rigid body's velocity there zero), never pulling down, its level part
/// held by friction (FOOT_FRICTION x (F_z + M g FOOT_HOLD_SECS); a bigger shove slides the feet with what is left).
/// Applied as a rigid impulse on the whole after the blow. Returns F (N s).
pub fn pin_feet(def: &RagdollDef, bones: &mut [Bone], feet_z_m: f32) -> [f64; 3] {
    let m = mass(def, bones);
    let feet: Vec<usize> = def.bodies.iter().enumerate().filter(|(_, b)| b.name.contains("Foot")).map(|(i, _)| i).collect();
    if m.kg <= 0.0 || feet.is_empty() {
        return [0.0; 3];
    }
    let cs = body_coms(def, bones);
    let (mut kf, mut p, mut v) = (0.0f64, [0.0f64; 3], [0.0f64; 3]);
    for &i in &feet {
        let w = def.bodies[i].mass;
        kf += w;
        for k in 0..3 {
            p[k] += w * cs[i][k];
            v[k] += w * bones[i].vel[k] as f64;
        }
    }
    for k in 0..3 {
        p[k] /= kf;
        v[k] /= kf;
    }
    p[2] = feet_z_m as f64;
    let r = [p[0] - m.com[0], p[1] - m.com[1], p[2] - m.com[2]];
    let ii = inv3(m.inertia);
    // K F = the feet's velocity change from F: F / M + (I^-1 (r x F)) x r
    let kcol = |f: [f64; 3]| {
        let l = cross(r, f);
        let dw = [0, 1, 2].map(|a| ii[a][0] * l[0] + ii[a][1] * l[1] + ii[a][2] * l[2]);
        let t = cross(dw, r);
        [f[0] / m.kg + t[0], f[1] / m.kg + t[1], f[2] / m.kg + t[2]]
    };
    let cols = [kcol([1.0, 0.0, 0.0]), kcol([0.0, 1.0, 0.0]), kcol([0.0, 0.0, 1.0])];
    let kmat = [[cols[0][0], cols[1][0], cols[2][0]], [cols[0][1], cols[1][1], cols[2][1]], [cols[0][2], cols[1][2], cols[2][2]]];
    let solve3 = |want: [f64; 3]| {
        let ki = inv3(kmat);
        [0, 1, 2].map(|a| ki[a][0] * want[0] + ki[a][1] * want[1] + ki[a][2] * want[2])
    };
    let mut f = solve3([-v[0], -v[1], -v[2]]);
    if f[2] < 0.0 {
        // the floor does not pull: the level part alone (the 2 x 2 of K)
        let (a, b, c, d) = (kmat[0][0], kmat[0][1], kmat[1][0], kmat[1][1]);
        let det = a * d - b * c;
        f = if det.abs() < 1e-12 { [0.0; 3] } else { [(d * -v[0] - b * -v[1]) / det, (-c * -v[0] + a * -v[1]) / det, 0.0] };
    }
    let g = (crate::phys::GRAVITY / crate::phys::UNITS_PER_M) as f64;
    let hold = FOOT_FRICTION as f64 * (f[2] + m.kg * g * FOOT_HOLD_SECS as f64);
    let lvl = (f[0] * f[0] + f[1] * f[1]).sqrt();
    if lvl > hold && lvl > 0.0 {
        f[0] *= hold / lvl;
        f[1] *= hold / lvl;
    }
    let l = cross(r, f);
    let dw = [0, 1, 2].map(|a| ii[a][0] * l[0] + ii[a][1] * l[1] + ii[a][2] * l[2]);
    for (b, c) in bones.iter_mut().zip(&cs) {
        let rb = [c[0] - m.com[0], c[1] - m.com[1], c[2] - m.com[2]];
        let a = cross(dw, rb);
        for k in 0..3 {
            b.vel[k] += (f[k] / m.kg + a[k]) as f32;
            b.angvel[k] += dw[k] as f32;
        }
    }
    // The whole body's spin after the blow and the floor, capped at STAND_SPIN_CAP: a blow lands on a body of soft
    // joints, not a rigid plank; a troll's swipe (300 N s at the chest) spun the rigid response at ~6 rad/s and turned
    // him over at head height (round 7's "cartwheel"), a giant's club at ~9 rad/s (feet 2.6 m up). The excess spin is
    // taken off as a rigid turn about the centre (the momentum, the throw, is untouched).
    let mut lsum = [0.0f64; 3];
    for ((d, b), c) in def.bodies.iter().zip(bones.iter()).zip(&cs) {
        let rb = [c[0] - m.com[0], c[1] - m.com[1], c[2] - m.com[2]];
        let vb = [b.vel[0] as f64, b.vel[1] as f64, b.vel[2] as f64];
        let mv = cross(rb, vb);
        // (each body's own spin through its inertia, turned into the world)
        let q = qmul(q64(b.rot), d.inertia_frame);
        let wl = [b.angvel[0] as f64, b.angvel[1] as f64, b.angvel[2] as f64];
        let mut iw = [0.0f64; 3];
        for a in 0..3 {
            let mut e = [0.0; 3];
            e[a] = 1.0;
            let ax = qrot(q, e);
            let s = d.inertia[a] * (ax[0] * wl[0] + ax[1] * wl[1] + ax[2] * wl[2]);
            for k in 0..3 {
                iw[k] += s * ax[k];
            }
        }
        for k in 0..3 {
            lsum[k] += d.mass * mv[k] + iw[k];
        }
    }
    let w = [0, 1, 2].map(|a| ii[a][0] * lsum[0] + ii[a][1] * lsum[1] + ii[a][2] * lsum[2]);
    let wl = (w[0] * w[0] + w[1] * w[1] + w[2] * w[2]).sqrt();
    if wl > STAND_SPIN_CAP as f64 {
        let k = 1.0 - STAND_SPIN_CAP as f64 / wl;
        let dw = w.map(|x| -x * k);
        for (b, c) in bones.iter_mut().zip(&cs) {
            let rb = [c[0] - m.com[0], c[1] - m.com[1], c[2] - m.com[2]];
            let a = cross(dw, rb);
            for i in 0..3 {
                b.vel[i] += a[i] as f32;
                b.angvel[i] += dw[i] as f32;
            }
        }
    }
    f
}

/// The highest a blow lifts a standing target's centre of mass in flight (m, ours; blend and sync round 7): a giant's
/// club (35 deg up, ~6.5 m/s on a man) threw his centre 0.5-1.3 m up, head-high, the reviewers' "launched like a doll".
/// A club swung up meets a man's weight on his feet and hips; it throws him far along the blow, not up. The blow's
/// upward part is capped at the speed that lifts his centre LAUNCH_APEX_M, the rest of its size turned level along
/// its bearing: the momentum's size (impact::strike_impulse's mass and strength rule) is kept, so the strength order and
/// the level push are untouched (a level or downward blow is not changed at all).
pub const LAUNCH_APEX_M: f32 = 0.15;

/// `j` (N s) on a standing target of `kg` with its upward part capped (LAUNCH_APEX_M), its size kept.
pub fn launch_capped(j: [f64; 3], kg: f64) -> [f64; 3] {
    if kg <= 0.0 || j[2] <= 0.0 {
        return j;
    }
    let g = (crate::phys::GRAVITY / crate::phys::UNITS_PER_M) as f64;
    let jz_max = kg * (2.0 * g * LAUNCH_APEX_M as f64).sqrt();
    if j[2] <= jz_max {
        return j;
    }
    let size = (j[0] * j[0] + j[1] * j[1] + j[2] * j[2]).sqrt();
    let lvl = (j[0] * j[0] + j[1] * j[1]).sqrt();
    let want = (size * size - jz_max * jz_max).max(0.0).sqrt();
    if lvl < 1e-9 {
        // straight up: no bearing to turn it to; only the cap
        return [j[0], j[1], jz_max];
    }
    [j[0] * want / lvl, j[1] * want / lvl, jz_max]
}

/// The fastest a standing man is spun by a blow (rad/s, ours: pin_feet)
pub const STAND_SPIN_CAP: f32 = 3.5;

/// The yank's impulse left after the floor holds the foot (round 5): a standing foot carries half the body's weight, and
/// the floor's friction holds it with up to `FOOT_FRICTION x (M / 2) g` for the yank's `GRIP_YANK_SECS`; only the rest
/// moves the leg. A pull with an upward part (`up`, the hand's direction's z) unloads the foot by that share. A man's
/// 700 N x strength pull does not slide a 510 kg giant's planted foot (it held at 1250 N); it pulls an 80 kg man's
/// (196 N) out from under him. Before this a strong man yanked a giant's leg out and threw him 2.6 m (gauntlet #10172).
pub fn yank_held(j: f32, target_kg: f32, up: f32) -> f32 {
    let hold = FOOT_FRICTION * 0.5 * target_kg * (crate::phys::GRAVITY / crate::phys::UNITS_PER_M) * GRIP_YANK_SECS * (1.0 - up.clamp(0.0, 1.0));
    (j - hold).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_floor_holds_a_giants_planted_foot_against_a_mans_yank_not_a_mans() {
        // a 3 m/s yank back and up (the gauntlet's: the hand's direction 0.37 up)
        let man = yank_impulse(1.0, 3.24, 15.0);
        assert!(yank_held(man, 80.0, 0.37) > 0.6 * man, "an 80 kg man's foot slides");
        let giant = yank_impulse(1.8, 3.24, 15.0 * 510.0 / 80.0);
        assert!(yank_held(giant, 510.0, 0.37) < 0.4 * giant, "a giant's foot holds most of a strong man's pull");
        assert_eq!(yank_held(giant, 510.0, 0.0), 2.0f32.mul_add(0.0, (giant - 0.5 * 0.5 * 510.0 * crate::phys::GRAVITY / crate::phys::UNITS_PER_M * GRIP_YANK_SECS).max(0.0)));
        assert_eq!(yank_held(10.0, 80.0, 1.0), 10.0, "a straight-up pull unloads the foot");
    }

    #[test]
    fn the_strong_move_the_light_and_the_light_barely_move_the_strong() {
        let human = 80.0;
        let shove_h = strike_impulse(&strikes::SHOVE, human, 1.0, human) / human;
        let shove_giant = strike_impulse(&strikes::SHOVE, human, 1.0, 510.0) / 510.0;
        let club = strike_impulse(&strikes::GIANT_CLUB, 510.0, 1.0, human) / human;
        let tail = strike_impulse(&strikes::DRAGON_TAIL, 3000.0, 1.0, human) / human;
        let tail_troll = strike_impulse(&strikes::DRAGON_TAIL, 3000.0, 1.0, 450.0) / 450.0;
        assert!(shove_h > 0.5 && shove_h < 1.4, "a human's shove moves a human ~1 m/s, not over: {shove_h}");
        assert!(shove_giant < 0.3, "{shove_giant}");
        assert!(club > 5.0 && tail > 9.0, "{club} {tail}");
        // the dragon still throws a 450 kg troll (half as fast as a human: the tail is 300 kg)
        assert!(tail_troll > 3.0 && tail_troll < tail, "{tail_troll} {tail}");
        // strength: more is more, monotonic
        let a = strike_impulse(&strikes::SHOVE, human, 0.7, human);
        let b = strike_impulse(&strikes::SHOVE, human, 1.5, human);
        assert!(b > a);
        // an arrow is a flinch, never a knock-down
        assert!(strike_impulse(&strikes::ARROW, human, 1.0, human) / human < 0.05);
    }

    #[test]
    fn strength_and_side_masses() {
        assert_eq!(strength_of(100.0, 100.0), 1.0);
        assert_eq!(strength_of(1000.0, 1000.0), 2.0);
        assert_eq!(side_mass_kg("DragonRace", 4.0), 3000.0);
        assert_eq!(side_mass_kg("HagravenRace", 1.5), 120.0);
    }

    #[test]
    fn a_level_strike_is_level() {
        let d = strike_dir(&strikes::SHOVE, 0.0);
        assert!(d.z.abs() < 1e-6 && (d.y - 1.0).abs() < 1e-6);
        let d = strike_dir(&strikes::GIANT_CLUB, core::f32::consts::FRAC_PI_2);
        assert!(d.z > 0.5 && d.x > 0.7);
    }

    #[test]
    fn the_rigid_response_keeps_momentum_and_a_low_blow_turns_the_body() {
        let def = RagdollDef::synthetic_human();
        let mut bones = def.rest_bones(Vec3::ZERO, 0.0, Vec3::ZERO);
        let foot = def.bodies.iter().position(|b| b.name.contains("Calf")).unwrap();
        let r = apply(&def, &mut bones, Some(foot), [0.0, 100.0, 0.0], 0.5);
        let p: f64 = def.bodies.iter().zip(&bones).map(|(d, b)| d.mass * b.vel[1] as f64).sum();
        assert!((p - 100.0).abs() < 0.01, "momentum {p}");
        let pz: f64 = def.bodies.iter().zip(&bones).map(|(d, b)| d.mass * b.vel[2] as f64).sum();
        assert!(pz.abs() < 0.01);
        // a blow below the centre of mass: the struck point moves faster than the centre (the legs go, the top stays)
        assert!(r.point_horizontal() > r.com_horizontal());
        assert!(knocks_down(&r, true));
    }
}
