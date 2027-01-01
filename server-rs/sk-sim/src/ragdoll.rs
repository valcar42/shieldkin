//! Skyrim's ragdolls in the sim's Rapier world: a race's skeleton.nif (its `bhkRigidBody` per bone, the
//! `bhkRagdollConstraint`, `bhkLimitedHingeConstraint` and `bhkMalleableConstraint` between them) becomes rigid bodies
//! joined by impulse joints with Havok's limits, falling deterministically (replication.md §1b, brawl.md's
//! 18-body human mapping: bodies are named by their bone, and BRAWL's `Ragdoll_` prefix is [`BodyDef::ragdoll_name`]).
//!
//! The joint mapping (measured by `limit_error`, tests/ragdoll.rs; numbers in docs/design/sim-import.md):
//! - Havok reads a constraint's frames as "entity A moves against entity B": the cone, plane and twist angles are
//!   those of A's twist axis seen in B's (twist, plane, motor) frame, and a hinge's angle is A's rotation about the
//!   axis relative to B (checked on the human skeleton: thighs swing out 50 degrees and in 15, knees bend through
//!   -110..0). So Rapier's body1 is Havok's B and body2 is A.
//! - `bhkRagdollConstraint`: frames (twist, plane, motor) as the joint's X, Y, Z. The **cone** limit is Rapier's
//!   coupled angular limit on Y and Z (the angle between the two X axes <= cone: exactly Havok's cone). The **twist**
//!   limit is the X angular limit. The **plane** limits (an asymmetric slab on the swing toward the plane axis) are a
//!   second joint between the same two bodies limiting Z, added only where the slab is tighter than the cone.
//! - `bhkLimitedHingeConstraint`: a revolute joint (linear and Y, Z locked) with the X limit; the hinge's perpendicular
//!   axes fix the zero angle.
//! - `bhkMalleableConstraint`: the wrapped joint, its strength as the joint's softness (stiffness falls with strength).
//! - Motors are not imported (BRAWL drives the ragdoll; max friction is not modelled).
//! Adjacent bodies' contacts are off (the joint disables them); other pairs collide.
//!
//! Units: metres (Havok units) inside; game units at the interface.

use crate::colimport::shape_of;
use crate::dmath::{atan2_64, cos, cos64, sin, sin64};
use crate::nif::{matrix_quat, quat_matrix, Constraint, Geo, Joint, Nif, NifError, Part, Xf, HAVOK, V3};
use crate::phys::{G_DYN, G_ITEMS, G_MOVER, UNITS_PER_M};
use crate::state::{Bone, Vec3};
use rapier3d::math::{AngVector, Pose, Rotation, Vector};
use rapier3d::prelude::*;

/// A joint frame: a pivot and an orientation, in the owning body's own frame (metres).
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub pos: V3,
    pub rot: [f64; 4],
}

/// The identity frame.
pub const IDENT_FRAME: Frame = Frame { pos: [0.0; 3], rot: [0.0, 0.0, 0.0, 1.0] };

#[derive(Clone, Debug)]
pub struct BodyDef {
    /// the bone node's name ("NPC L Thigh [LThg]")
    pub name: String,
    pub block: usize,
    pub parts: Vec<Part>,
    /// in the skeleton's rest pose, metres and a unit quaternion (x, y, z, w), Z up
    pub pos: V3,
    pub rot: [f64; 4],
    pub mass: f64,
    pub com: V3,
    /// principal inertia and its frame
    pub inertia: V3,
    pub inertia_frame: [f64; 4],
    pub lin_damp: f64,
    pub ang_damp: f64,
    pub friction: f64,
    pub restitution: f64,
    /// the biped part number (docs/re/RAGDOLL.md 1: the death push's and the knock-down's per-part multiplier)
    pub part: u8,
    /// the bone's node in this body's frame (metres): the inverse of bhkRigidBodyT's offset, identity without one. What
    /// the body stream sends is node poses (bodies.rs); not part of `digest` (it changes no physics).
    pub node: Frame,
}

impl BodyDef {
    /// BRAWL's bone name for this body.
    pub fn ragdoll_name(&self) -> String {
        format!("Ragdoll_{}", self.name)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Limits {
    /// a cone about the twist axis, a slab on the swing toward the plane axis, and a twist range (radians)
    Cone { cone: f64, plane: [f64; 2], twist: [f64; 2] },
    Hinge { min: f64, max: f64 },
    FreeHinge,
    Ball,
}

#[derive(Clone, Debug)]
pub struct JointDef {
    /// the moving body (Havok's entity A) and the reference (B), as indices into `bodies`
    pub a: usize,
    pub b: usize,
    pub fa: Frame,
    pub fb: Frame,
    pub limits: Limits,
    pub strength: Option<f64>,
    /// the constraint's own max friction (Havok's `maxFrictionTorque`, the nif descriptor's "Max Friction"): the torque the joint
    /// resists any motion with (N m; 0 for a joint with none). Round 19: read, used by `JOINT_FRICTION`.
    pub friction: f64,
}

#[derive(Clone, Debug, Default)]
pub struct RagdollDef {
    pub name: String,
    pub bodies: Vec<BodyDef>,
    pub joints: Vec<JointDef>,
    pub warnings: Vec<String>,
}

const PI64: f64 = core::f64::consts::PI;

fn sqrt(x: f64) -> f64 {
    x.sqrt()
}

fn asin(x: f64) -> f64 {
    atan2_64(x, sqrt(1.0 - x * x))
}
fn acos(x: f64) -> f64 {
    atan2_64(sqrt(1.0 - x * x), x)
}

fn norm(v: V3) -> V3 {
    let l = sqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2]);
    if l < 1e-12 {
        v
    } else {
        [v[0] / l, v[1] / l, v[2] / l]
    }
}

fn cross(a: V3, b: V3) -> V3 {
    crate::nif::cross(a, b)
}
fn dot(a: V3, b: V3) -> f64 {
    crate::nif::dot(a, b)
}

/// A frame whose axes (columns of the rotation) are the given three, made right-handed (a mirrored Havok frame flips
/// its third axis) and orthonormal.
fn frame(pivot: V3, x: V3, y: V3, z: V3) -> Frame {
    let x = norm(x);
    let mut y = norm([y[0] - dot(y, x) * x[0], y[1] - dot(y, x) * x[1], y[2] - dot(y, x) * x[2]]);
    let mut z3 = cross(x, y);
    if dot(z3, z) < 0.0 {
        // a left-handed set: keep the axis that matters (x) and the second, flip the third's sign by the cross
        y = [-y[0], -y[1], -y[2]];
        z3 = cross(x, y);
    }
    let m = [[x[0], y[0], z3[0]], [x[1], y[1], z3[1]], [x[2], y[2], z3[2]]];
    Frame { pos: pivot, rot: matrix_quat(&m) }
}

/// Eigen-decomposition of a symmetric 3x3 (cyclic Jacobi, a fixed 32 sweeps): eigenvalues and the matrix whose
/// columns are the eigenvectors.
pub fn eigen_sym3(a: [[f64; 3]; 3]) -> (V3, [[f64; 3]; 3]) {
    let mut a = a;
    let mut v = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    for _ in 0..32 {
        for (p, q) in [(0, 1), (0, 2), (1, 2)] {
            if a[p][q].abs() < 1e-300 {
                continue;
            }
            let theta = (a[q][q] - a[p][p]) / (2.0 * a[p][q]);
            let t = theta.signum() / (theta.abs() + sqrt(theta * theta + 1.0));
            let t = if theta == 0.0 { 1.0 } else { t };
            let c = 1.0 / sqrt(t * t + 1.0);
            let s = t * c;
            for k in 0..3 {
                let (akp, akq) = (a[k][p], a[k][q]);
                a[k][p] = c * akp - s * akq;
                a[k][q] = s * akp + c * akq;
            }
            for k in 0..3 {
                let (apk, aqk) = (a[p][k], a[q][k]);
                a[p][k] = c * apk - s * aqk;
                a[q][k] = s * apk + c * aqk;
            }
            for row in v.iter_mut() {
                let (vkp, vkq) = (row[p], row[q]);
                row[p] = c * vkp - s * vkq;
                row[q] = s * vkp + c * vkq;
            }
        }
    }
    ([a[0][0], a[1][1], a[2][2]], v)
}

/// How a scaled actor's ragdoll mass follows its scale: mass x scale^MASS_SCALE_POW (inertia x scale^(POW + 2)).
/// 3 (ours, stated, 2026-11-21): the same density at every size, so a body scaled `s` weighs s^3 as much (a child-size
/// 0.7 human 27 kg, not the adult's 80; a 1.287 one 171 kg) and its inertia s^5. With 0 a child-size body kept 80 kg in
/// limbs 0.7 long (2.9x the density: the gauntlet's tight-limbed child). The engine's own rule is still unread: BrawlBodies
/// logs its ragdoll mass (the sum of 1 / inertiaAndMassInv.w) at link-up, and `sim-ragdoll-knock` (scale 1) against
/// `sim-ragdoll-knock-scaled` (1.25) gives the exponent (docs/re/RAGDOLL.md 4); change this to match when read.
pub const MASS_SCALE_POW: i32 = 3;

/// A scale the server treats as 1 (the sim's ragdoll is the skeleton's own).
pub fn unit_scale(s: f32) -> bool {
    !(s.is_finite() && s > 0.0) || (s - 1.0).abs() < 1e-4
}

impl RagdollDef {
    /// This ragdoll on an actor scaled `s` (the actor's 3D root scale: its bones hang from it, so every length in the
    /// skeleton grows by `s`): body places, centres of mass, shapes, joint pivots and node frames times `s`; rotations
    /// and limits unchanged; mass and inertia by [`MASS_SCALE_POW`].
    pub fn scaled(&self, s: f64) -> RagdollDef {
        let mul = |v: V3| [v[0] * s, v[1] * s, v[2] * s];
        // (integer powers by multiplication: the sim's determinism bans `powi`, tests/lint.rs)
        let pow = |n: i32| (0..n.max(0)).fold(1.0, |k, _| k * s);
        let mass_k = pow(MASS_SCALE_POW);
        let inertia_k = pow(MASS_SCALE_POW + 2);
        let mut d = self.clone();
        for b in &mut d.bodies {
            b.pos = mul(b.pos);
            b.com = mul(b.com);
            b.node.pos = mul(b.node.pos);
            b.mass *= mass_k;
            b.inertia = [b.inertia[0] * inertia_k, b.inertia[1] * inertia_k, b.inertia[2] * inertia_k];
            for p in &mut b.parts {
                let t = mul(p.xf.t);
                p.xf = p.xf.scaled(s);
                p.xf.t = t;
            }
        }
        for j in &mut d.joints {
            j.fa.pos = mul(j.fa.pos);
            j.fb.pos = mul(j.fb.pos);
        }
        d
    }

    /// A hash of everything the import decided (bodies, shapes, mass data, joint frames and limits).
    pub fn digest(&self) -> u64 {
        let mut buf: Vec<u8> = vec![];
        let mut f = |x: f64| buf.extend_from_slice(&x.to_bits().to_le_bytes());
        for b in &self.bodies {
            for x in b.pos.iter().chain(&b.rot).chain(&b.com).chain(&b.inertia).chain(&b.inertia_frame) {
                f(*x);
            }
            for x in [b.mass, b.lin_damp, b.ang_damp, b.friction, b.restitution, b.part as f64] {
                f(x);
            }
            for p in &b.parts {
                match &p.geo {
                    Geo::Capsule { a, ra, b, rb } => a.iter().chain(b).chain([ra, rb]).for_each(|x| f(*x)),
                    Geo::Sphere { r } => f(*r),
                    Geo::Box { half } => half.iter().for_each(|x| f(*x)),
                    Geo::Hull { pts } => pts.iter().flatten().for_each(|x| f(*x)),
                    Geo::Mesh { .. } => {}
                }
                p.xf.m.iter().flatten().chain(&p.xf.t).for_each(|x| f(*x));
            }
        }
        for j in &self.joints {
            for x in j.fa.pos.iter().chain(&j.fa.rot).chain(&j.fb.pos).chain(&j.fb.rot) {
                f(*x);
            }
            match &j.limits {
                Limits::Cone { cone, plane, twist } => [*cone, plane[0], plane[1], twist[0], twist[1]].iter().for_each(|x| f(*x)),
                Limits::Hinge { min, max } => [*min, *max].iter().for_each(|x| f(*x)),
                _ => {}
            }
        }
        xxhash_rust::xxh3::xxh3_64(&buf)
    }

    /// A race's ragdoll from its skeleton.nif.
    pub fn from_nif(name: &str, bytes: &[u8]) -> Result<RagdollDef, NifError> {
        let mut nif = Nif::parse(bytes)?;
        let bodies = nif.bodies()?;
        let constraints = nif.constraints()?;
        let mut def = RagdollDef { name: name.to_string(), ..Default::default() };
        let mut by_block = std::collections::BTreeMap::new();
        for b in &bodies {
            if b.mass <= 0.0 || b.parts.is_empty() {
                def.warnings.push(format!("{}: no mass or shape: left out", b.node));
                continue;
            }
            by_block.insert(b.block, def.bodies.len());
            // the body's frame: the node's, then bhkRigidBodyT's offset (Havok units = metres)
            let (nx, ns) = (&b.node_world.0, b.node_world.1);
            if (ns - 1.0).abs() > 1e-3 {
                def.warnings.push(format!("{}: node scale {ns}", b.node));
            }
            let mut rot = nx.m;
            let mut pos = [nx.t[0] / HAVOK, nx.t[1] / HAVOK, nx.t[2] / HAVOK];
            let mut node = IDENT_FRAME;
            if let Some(o) = &b.offset {
                let mt = [[o.m[0][0], o.m[1][0], o.m[2][0]], [o.m[0][1], o.m[1][1], o.m[2][1]], [o.m[0][2], o.m[1][2], o.m[2][2]]];
                let p = mat_mul_vec(&mt, o.t);
                node = Frame { pos: [-p[0], -p[1], -p[2]], rot: matrix_quat(&mt) };
                let t = nx.apply_vec(o.t);
                pos = [pos[0] + t[0], pos[1] + t[1], pos[2] + t[2]];
                rot = nx.then(&Xf { m: o.m, t: [0.0; 3] }).m;
            }
            let (ev, evec) = eigen_sym3(b.inertia);
            let mut frame_m = evec;
            // (a right-handed principal frame)
            let det = dot(cross([evec[0][0], evec[1][0], evec[2][0]], [evec[0][1], evec[1][1], evec[2][1]]), [evec[0][2], evec[1][2], evec[2][2]]);
            if det < 0.0 {
                for row in frame_m.iter_mut() {
                    row[2] = -row[2];
                }
            }
            let parts: Vec<Part> = b.parts.iter().filter(|p| !matches!(p.geo, Geo::Mesh { .. })).cloned().collect();
            def.bodies.push(BodyDef {
                name: b.node.clone(),
                block: b.block,
                parts,
                pos,
                rot: matrix_quat(&rot),
                mass: b.mass,
                com: b.centre,
                inertia: [ev[0].max(1e-9), ev[1].max(1e-9), ev[2].max(1e-9)],
                inertia_frame: matrix_quat(&frame_m),
                lin_damp: b.lin_damp,
                ang_damp: b.ang_damp,
                friction: b.friction,
                restitution: b.restitution,
                part: b.part,
                node,
            });
        }
        for c in &constraints {
            let (Some(&a), Some(&b)) = (by_block.get(&c.a), by_block.get(&c.b)) else {
                def.warnings.push(format!("constraint between blocks {} and {}: a body is missing", c.a, c.b));
                continue;
            };
            def.joints.push(joint_def(a, b, c));
        }
        def.floor_inertia();
        Ok(def)
    }

    /// Raise each body's principal inertias to at least the largest principal inertia of any body jointed to it
    /// ([`INERTIA_FLOOR`] times it). Ours, stated (docs/design/ragdoll.md "Gauntlet round 4"): the game's light links
    /// between heavy neighbours (the human's 2 kg upper arm, I 0.02, between a 7 kg chest and a 6 kg forearm with a 4 kg
    /// hand; the troll's arms likewise) are a mass ratio of ~25:1 about the shoulder's twist axis once the elbow bends,
    /// and the per-tick world (no warm start across ticks, phys.rs) cannot hold the shoulder's 10-degree twist range
    /// against it: the gauntlet measured the upper arm twisted 40-80 degrees past its limit after a heavy landing
    /// (85 of its 95 peak joint failures). Masses and centres are untouched (momentum, the impact model's dv and
    /// every fall's travel are the same); only how fast a light limb spins under a torque changes.
    pub fn floor_inertia(&mut self) {
        let imax: Vec<f64> = self.bodies.iter().map(|b| b.inertia.iter().cloned().fold(0.0, f64::max)).collect();
        for (i, b) in self.bodies.iter_mut().enumerate() {
            let mut fl = 0.0f64;
            for j in &self.joints {
                if j.a == i {
                    fl = fl.max(imax[j.b]);
                } else if j.b == i {
                    fl = fl.max(imax[j.a]);
                }
            }
            let fl = fl * INERTIA_FLOOR;
            for x in b.inertia.iter_mut() {
                *x = x.max(fl);
            }
        }
    }
}

/// The share of its heaviest jointed neighbour's largest principal inertia every ragdoll body has at least
/// ([`RagdollDef::floor_inertia`]; measured on the full gauntlet: 0.5 left 49 peak joint failures, 1.0 left 28).
pub const INERTIA_FLOOR: f64 = 1.0;

/// Round 19 (ragdoll.md "Blend and sync, round 19"): the ragdoll constraints' own max friction (the nif's "Max Friction", parsed
/// since the importer was written and never applied: "max friction is not modelled") is applied at every joint. The engine's ragdoll
/// has it; ours flailed without it (the seat landing's roll-back onto the shoulders, the feet flung up, the shin whipped onto the
/// knee's stop).
pub const JOINT_FRICTION: bool = true;
static JOINT_FRICTION_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Turn the joints' friction off (or back on) for this process: the step-cost bench and A/B tests only (a sim with it
/// off is a different sim: its hashes are not the server's).
pub fn set_joint_friction(on: bool) {
    JOINT_FRICTION_OFF.store(!on, std::sync::atomic::Ordering::Relaxed);
}
pub fn joint_friction() -> bool {
    JOINT_FRICTION && !JOINT_FRICTION_OFF.load(std::sync::atomic::Ordering::Relaxed)
}
/// the friction row's motor damping (N m s per rad/s): far over any body's, so the motor holds the joint still up to the friction
/// torque and slips past it (Coulomb), never springy
pub const FRICTION_HOLD: f32 = 1.0e4;

fn joint_def(a: usize, b: usize, c: &Constraint) -> JointDef {
    let friction = match &c.joint {
        Joint::Ragdoll { friction, .. } | Joint::LimitedHinge { friction, .. } => *friction,
        _ => 0.0,
    };
    let (fa, fb, limits) = match &c.joint {
        Joint::Ragdoll { twist_a, plane_a, motor_a, pivot_a, twist_b, plane_b, motor_b, pivot_b, cone, plane_min, plane_max, twist_min, twist_max, .. } => (
            frame(*pivot_a, *twist_a, *plane_a, *motor_a),
            frame(*pivot_b, *twist_b, *plane_b, *motor_b),
            Limits::Cone { cone: *cone, plane: [*plane_min, *plane_max], twist: [*twist_min, *twist_max] },
        ),
        Joint::LimitedHinge { axis_a, perp1_a, perp2_a, pivot_a, axis_b, perp1_b, perp2_b, pivot_b, min, max, .. } => (frame(*pivot_a, *axis_a, *perp1_a, *perp2_a), frame(*pivot_b, *axis_b, *perp1_b, *perp2_b), Limits::Hinge { min: *min, max: *max }),
        Joint::Hinge { axis_a, perp1_a, perp2_a, pivot_a, axis_b, perp1_b, perp2_b, pivot_b } => (frame(*pivot_a, *axis_a, *perp1_a, *perp2_a), frame(*pivot_b, *axis_b, *perp1_b, *perp2_b), Limits::FreeHinge),
        Joint::Ball { pivot_a, pivot_b } => (frame(*pivot_a, [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]), frame(*pivot_b, [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]), Limits::Ball),
    };
    JointDef { a, b, fa, fb, limits, strength: c.strength, friction }
}

// ---------------------------------------------------------------- Rapier

fn vec(v: V3) -> Vector {
    Vector::new(v[0] as f32, v[1] as f32, v[2] as f32)
}
fn rot(q: [f64; 4]) -> Rotation {
    Rotation::from_xyzw(q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32)
}
fn pose(f: &Frame) -> Pose {
    Pose::from_parts(vec(f.pos), rot(f.rot))
}

/// The handles of one spawned ragdoll, in `RagdollDef::bodies` order.
#[derive(Clone, Debug)]
pub struct Ragdoll {
    pub bodies: Vec<RigidBodyHandle>,
    pub joints: Vec<ImpulseJointHandle>,
}

/// Havok's per-body damping (0.1, 0.05 on the human) is too little for Rapier's solver to settle a body lying in a
/// heap: these floors let it come to rest and sleep (tests/ragdoll.rs measures the settle time).
pub const LIN_DAMP_FLOOR: f32 = 0.3;
pub const ANG_DAMP_FLOOR: f32 = 1.0;

/// Rapier's solver settings for ragdolls (16 solver iterations against the default 4: an 18-body chain lying under its own weight needs them to hold its limits, measured in tests/ragdoll.rs).
pub fn tune(p: &mut IntegrationParameters) {
    p.num_solver_iterations = 16;
}

fn mat_mul_vec(m: &[[f64; 3]; 3], v: V3) -> V3 {
    [m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2], m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2], m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2]]
}

impl RagdollDef {
    /// Add this ragdoll to `w`: feet at `feet` (game units), turned `yaw` radians about Z (counter-clockwise: Skyrim's
    /// heading is clockwise, so an actor's ragdoll takes `-heading`), every body moving at `vel` (game units per
    /// second). A persistent world (the joint-mapping probes, the bench); the sim's own path is [`rest_bones`] into
    /// the state, then [`insert`] each tick (phys.rs).
    pub fn spawn(&self, w: &mut PhysicsWorld, feet: Vec3, yaw: f32, vel: Vec3) -> Ragdoll {
        self.insert(w, &self.rest_bones(feet, yaw, vel), &self.near_pairs())
    }

    /// The bodies of this ragdoll in its rest (bind) pose: feet at `feet` (game units), turned `yaw` radians about Z
    /// (counter-clockwise), all moving at `vel` (game units per second). Metres inside.
    pub fn rest_bones(&self, feet: Vec3, yaw: f32, vel: Vec3) -> Vec<Bone> {
        let frames: Vec<(V3, [f64; 4])> = self.bodies.iter().map(|b| (b.pos, b.rot)).collect();
        self.bones_at(&frames, feet, yaw, vel)
    }

    /// The bodies at model-space frames `frames` (metres, xyzw, feet at 0, in body order), placed like [`rest_bones`].
    pub fn bones_at(&self, frames: &[(V3, [f64; 4])], feet: Vec3, yaw: f32, vel: Vec3) -> Vec<Bone> {
        let (s, c) = (sin(yaw), cos(yaw));
        let rz = [[c as f64, -(s as f64), 0.0], [s as f64, c as f64, 0.0], [0.0, 0.0, 1.0]];
        let qz = matrix_quat(&rz);
        let origin = [feet.x as f64 / HAVOK, feet.y as f64 / HAVOK, feet.z as f64 / HAVOK];
        let v = [vel.x / UNITS_PER_M, vel.y / UNITS_PER_M, vel.z / UNITS_PER_M];
        frames
            .iter()
            .map(|&(pos, rot)| {
                let p = mat_mul_vec(&rz, pos);
                let q = mul_quat(qz, rot);
                Bone { pos: [(p[0] + origin[0]) as f32, (p[1] + origin[1]) as f32, (p[2] + origin[2]) as f32], rot: [q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32], vel: v, angvel: [0.0; 3] }
            })
            .collect()
    }

    /// Body pairs two joints apart (contacts off between them, as Havok keeps a ragdoll's neighbours apart: a thigh and
    /// the spine on the pelvis, the shoulders overlap in the rest pose), ascending.
    pub fn near_pairs(&self) -> Vec<(usize, usize)> {
        let n = self.bodies.len();
        let mut direct = vec![vec![false; n]; n];
        for j in &self.joints {
            direct[j.a][j.b] = true;
            direct[j.b][j.a] = true;
        }
        let mut out = vec![];
        for i in 0..n {
            for m in (i + 1)..n {
                if !direct[i][m] && (0..n).any(|k| direct[i][k] && direct[k][m]) {
                    out.push((i, m));
                }
            }
        }
        out
    }

    /// The body the actor's place follows (the pelvis, else the first).
    pub fn root(&self) -> usize {
        self.bodies.iter().position(|b| b.name.contains("Pelvis")).unwrap_or(0)
    }

    /// Insert this ragdoll's bodies (`bones`, in body order: the state's) and its joints into `w`, in a fixed order:
    /// the bodies, then each joint as the def lists it, then the no-contact pairs (`near`, from [`near_pairs`]).
    /// A body's collider shape in the body's frame (metres): its parts, one shape or a compound.
    pub fn body_shape(b: &BodyDef) -> SharedShape {
        let mut shapes: Vec<(Pose, SharedShape)> = vec![];
        for part in &b.parts {
            // the part's shape is in Havok units (metres): shape_of wants a placement into game units
            let mut x = part.xf.scaled(UNITS_PER_M as f64);
            x.t = [part.xf.t[0] * UNITS_PER_M as f64, part.xf.t[1] * UNITS_PER_M as f64, part.xf.t[2] * UNITS_PER_M as f64];
            if let Some(sp) = shape_of(&Part { geo: part.geo.clone(), xf: x, layer: part.layer, material: part.material }) {
                shapes.push((sp.1, sp.0));
            }
        }
        if shapes.len() == 1 && shapes[0].0 == Pose::IDENTITY { shapes.pop().unwrap().1 } else { SharedShape::compound(shapes) }
    }

    /// A resting ragdoll as fixed colliders (its bodies' shapes where its bones lie, no bodies, no joints): the support
    /// an item lying on or against a resting corpse keeps while the corpse is not stepped. Without it the item lost
    /// its support the tick the corpse rested, moved, and woke the corpse again, every 28 ticks for as long as the
    /// item lay there (the golden inn-ragdoll corpse, round 5).
    pub fn insert_fixed(&self, w: &mut PhysicsWorld, bones: &[Bone]) {
        for (b, bone) in self.bodies.iter().zip(bones) {
            let groups = InteractionGroups::new(G_DYN, G_ITEMS | G_DYN, InteractionTestMode::And);
            let at = Pose::from_parts(Vector::new(bone.pos[0], bone.pos[1], bone.pos[2]), Rotation::from_xyzw(bone.rot[0], bone.rot[1], bone.rot[2], bone.rot[3]));
            w.insert_collider(ColliderBuilder::new(Self::body_shape(b)).position(at).friction(b.friction as f32).restitution(b.restitution as f32).restitution_combine_rule(CoefficientCombineRule::Multiply).collision_groups(groups).build(), None);
        }
    }

    pub fn insert(&self, w: &mut PhysicsWorld, bones: &[Bone], near: &[(usize, usize)]) -> Ragdoll {
        let mut handles = Vec::with_capacity(self.bodies.len());
        for (b, bone) in self.bodies.iter().zip(bones) {
            let mp = MassProperties::with_principal_inertia_frame(vec(b.com), b.mass as f32, AngVector::new(b.inertia[0] as f32, b.inertia[1] as f32, b.inertia[2] as f32), rot(b.inertia_frame));
            let rb = RigidBodyBuilder::dynamic()
                .pose(Pose::from_parts(Vector::new(bone.pos[0], bone.pos[1], bone.pos[2]), Rotation::from_xyzw(bone.rot[0], bone.rot[1], bone.rot[2], bone.rot[3])))
                .additional_mass_properties(mp)
                .linear_damping((b.lin_damp as f32).max(LIN_DAMP_FLOOR))
                .angular_damping((b.ang_damp as f32).max(ANG_DAMP_FLOOR))
                .linvel(Vector::new(bone.vel[0], bone.vel[1], bone.vel[2]))
                .angvel(Vector::new(bone.angvel[0], bone.angvel[1], bone.angvel[2]))
                .build();
            let h = w.insert_body(rb);
            let groups = InteractionGroups::new(G_DYN, G_ITEMS | G_DYN | G_MOVER, InteractionTestMode::And);
            let shape = Self::body_shape(b);
            // restitution combined by product, as Havok combines materials (sqrt(a b)): our statics carry none, so a body
            // lands dead on the floor; Rapier's default (the average) bounced the skeletons' 0.8 at 0.4 (the gauntlet's
            // push-from-above cases rose 0.4 m off the floor)
            w.insert_collider(ColliderBuilder::new(shape).density(0.0).friction(b.friction as f32).restitution(b.restitution as f32).restitution_combine_rule(CoefficientCombineRule::Multiply).collision_groups(groups).build(), Some(h));
            handles.push(h);
        }
        let mut joints = vec![];
        for j in &self.joints {
            let (ha, hb) = (handles[j.a], handles[j.b]);
            let (f1, f2) = (pose(&j.fb), pose(&j.fa)); // body1 = Havok's reference B, body2 = the mover A
            let soft = j.strength.map(|st| {
                // a malleable constraint's strength 1 is rigid (Rapier's joint default); weaker ones are springs of
                // 2..100 Hz (an approximation: Havok's strength is a dimensionless blend)
                let st = st.clamp(0.0, 1.0) as f32;
                if st >= 1.0 {
                    SpringCoefficients::joint_defaults()
                } else {
                    SpringCoefficients::new(2.0 + 98.0 * st, 1.0)
                }
            });
            let mut twist_row: Option<GenericJointBuilder> = None;
            let mut push_on = |b1: RigidBodyHandle, b2: RigidBodyHandle, mut jb: GenericJointBuilder| {
                if let Some(sf) = soft {
                    jb = jb.softness(sf);
                }
                joints.push(w.insert_impulse_joint(b1, b2, jb.build()));
            };
            let mut push = |jb: GenericJointBuilder| push_on(hb, ha, jb);
            match &j.limits {
                Limits::Cone { cone, plane, twist } => {
                    let (f2t, tlo, thi) = recentred(&j.fa, 0, twist[0], twist[1]);
                    let mut jb = GenericJointBuilder::new(JointAxesMask::LOCKED_SPHERICAL_AXES).local_frame1(f1).local_frame2(f2t).contacts_enabled(false);
                    if TWIST_ON_CHILD {
                        // the twist on its own row with the child as body 1: Rapier's angular limit pushes about frame 1's
                        // axis, and the twist it limits is about the child's (tests/ragdoll_twist.rs: on the parent's frame a
                        // kick at a 55 deg swing passed the limit by up to 95 deg; 0 at no swing). The relative rotation is
                        // the inverse, so the twist is negated: the recentred range is symmetric, the same bounds.
                        twist_row = Some(GenericJointBuilder::new(JointAxesMask::empty()).local_frame1(f2t).local_frame2(f1).contacts_enabled(false).limits(JointAxis::AngX, [-thi, -tlo]));
                    } else {
                        jb = jb.limits(JointAxis::AngX, [tlo, thi]);
                    }
                    // (the coupled cone limit ignores the centre Rapier works out for its axis)
                    jb = jb.limits(JointAxis::AngY, [0.0, *cone as f32]).coupled_axes(JointAxesMask::ANG_Y | JointAxesMask::ANG_Z);
                    push(jb);
                    // the plane slab only where it is tighter than the cone allows
                    let (lo, hi) = (plane[0], plane[1]);
                    if lo > -*cone || hi < *cone {
                        let (f2p, plo, phi) = recentred(&j.fa, 2, lo, hi);
                        let jb = GenericJointBuilder::new(JointAxesMask::empty()).local_frame1(f1).local_frame2(f2p).contacts_enabled(false).limits(JointAxis::AngZ, [plo, phi]);
                        push(jb);
                    }
                }
                Limits::Hinge { min, max } => {
                    let (f2h, lo, hi) = recentred(&j.fa, 0, *min, *max);
                    push(GenericJointBuilder::new(JointAxesMask::LOCKED_REVOLUTE_AXES).local_frame1(f1).local_frame2(f2h).contacts_enabled(false).limits(JointAxis::AngX, [lo, hi]))
                }
                Limits::FreeHinge => push(GenericJointBuilder::new(JointAxesMask::LOCKED_REVOLUTE_AXES).local_frame1(f1).local_frame2(f2).contacts_enabled(false)),
                Limits::Ball => push(GenericJointBuilder::new(JointAxesMask::LOCKED_SPHERICAL_AXES).local_frame1(f1).local_frame2(f2).contacts_enabled(false)),
            }
            if let Some(tj) = twist_row {
                push_on(ha, hb, tj);
            }
            // the constraint's own friction (round 19, JOINT_FRICTION): a row that limits nothing, its free angular axes held at no
            // relative speed by a motor whose torque is capped at the nif's max friction: Coulomb friction at the joint, as Havok's
            // angular friction atom applies it (10 N m at the human's hips, spine, neck, head and shoulders; 0.01 at the knees,
            // elbows, ankles and wrists)
            if joint_friction() && j.friction > 0.0 {
                let axes: &[JointAxis] = match j.limits {
                    Limits::Hinge { .. } | Limits::FreeHinge => &[JointAxis::AngX],
                    _ => &[JointAxis::AngX, JointAxis::AngY, JointAxis::AngZ],
                };
                let mut jb = GenericJointBuilder::new(JointAxesMask::empty()).local_frame1(f1).local_frame2(f2).contacts_enabled(false);
                for &ax in axes {
                    jb = jb.motor_model(ax, MotorModel::ForceBased).motor_velocity(ax, 0.0, FRICTION_HOLD).motor_max_force(ax, j.friction as f32);
                }
                joints.push(w.insert_impulse_joint(hb, ha, jb.build()));
            }
        }
        // the near pairs' contacts off: a joint that locks nothing (no hooks, no group bits: the contact graph itself
        // drops the pair)
        for &(i, k) in near {
            joints.push(w.insert_impulse_joint(handles[i], handles[k], GenericJointBuilder::new(JointAxesMask::empty()).contacts_enabled(false).build()));
        }
        Ragdoll { bodies: handles, joints }
    }
}

/// `f` with its orientation turned by `-centre` about its own axis (0 = X, 1 = Y, 2 = Z): the frame of a joint whose
/// limits are then the symmetric `[-h, h]` around zero. Rapier computes the centre of an angular limit with the
/// platform's `sin_cos` (joint_constraint_helper.rs `AngularLimitParams::new`: not the libm crate the rest of its
/// determinism mode uses), and Apple's and glibc's differ in the last bit for some angles; a centre of exactly zero
/// is sin 0, cos 1 on every machine. So no joint ever hands Rapier an off-centre limit.
/// A cone joint's twist limit on its own joint row with the child as body 1 (its Jacobian the child's twist axis), not on
/// the cone joint (the parent's axis): docs/design/ragdoll.md "Blend and sync, round 5", tests/ragdoll_twist.rs.
/// ON since round 6 (with CLIP_START): it holds the twist (tests/ragdoll_twist.rs: 95 deg -> 0); the full gauntlet with both
/// 10098 / 78 (round 4 10100 / 76). Round 5's blocker, the rest gauntlet's #88 waking 2 mm after rest, was the item on him, not
/// the row: held one tick at its calm bound, it slid 1.7 units off his arm in the hold (gauntlet/rest.rs now waits REST_TICKS).
pub const TWIST_ON_CHILD: bool = true;

fn recentred(f: &Frame, axis: usize, lo: f64, hi: f64) -> (Pose, f32, f32) {
    let c = 0.5 * (lo + hi);
    let h = (0.5 * (hi - lo)) as f32;
    let (s, co) = (sin64(-c * 0.5), cos64(-c * 0.5));
    let mut q = [0.0; 4];
    q[axis] = s;
    q[3] = co;
    (Pose::from_parts(vec(f.pos), rot(mul_quat(f.rot, q))), -h, h)
}

fn mul_quat(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    let (x1, y1, z1, w1) = (a[0], a[1], a[2], a[3]);
    let (x2, y2, z2, w2) = (b[0], b[1], b[2], b[3]);
    [w1 * x2 + x1 * w2 + y1 * z2 - z1 * y2, w1 * y2 - x1 * z2 + y1 * w2 + z1 * x2, w1 * z2 + x1 * y2 - y1 * x2 + z1 * w2, w1 * w2 - x1 * x2 - y1 * y2 - z1 * z2]
}

impl Ragdoll {
    /// A hash over every body's pose and velocity (f32 bits), in body order: the ragdoll's state for the cross-machine
    /// determinism check.
    pub fn digest(&self, w: &PhysicsWorld) -> u64 {
        let mut buf = Vec::with_capacity(self.bodies.len() * 52);
        for &h in &self.bodies {
            let b = &w.bodies[h];
            let (t, r, v, a) = (b.translation(), b.rotation(), b.linvel(), b.angvel());
            for x in [t.x, t.y, t.z, r.x, r.y, r.z, r.w, v.x, v.y, v.z, a.x, a.y, a.z] {
                buf.extend_from_slice(&x.to_bits().to_le_bytes());
            }
        }
        xxhash_rust::xxh3::xxh3_64(&buf)
    }

    /// Fastest body, metres per second.
    pub fn max_speed(&self, w: &PhysicsWorld) -> f32 {
        self.bodies.iter().map(|&h| w.bodies[h].linvel().length()).fold(0.0, f32::max)
    }

    pub fn max_angspeed(&self, w: &PhysicsWorld) -> f32 {
        self.bodies.iter().map(|&h| w.bodies[h].angvel().length()).fold(0.0, f32::max)
    }

    pub fn all_finite(&self, w: &PhysicsWorld) -> bool {
        self.bodies.iter().all(|&h| {
            let b = &w.bodies[h];
            b.translation().is_finite() && b.rotation().is_finite() && b.linvel().is_finite() && b.angvel().is_finite()
        })
    }

    pub fn all_asleep(&self, w: &PhysicsWorld) -> bool {
        self.bodies.iter().all(|&h| w.bodies[h].is_sleeping())
    }

    /// The lowest and highest point of the bodies' centres (metres).
    pub fn height_range(&self, w: &PhysicsWorld) -> (f32, f32) {
        let zs: Vec<f32> = self.bodies.iter().map(|&h| w.bodies[h].translation().z).collect();
        (zs.iter().cloned().fold(f32::MAX, f32::min), zs.iter().cloned().fold(f32::MIN, f32::max))
    }
}

// ---------------------------------------------------------------- measuring against Havok's limits

/// A joint's Havok-defined angles from the two bodies' current poses (degrees would hide nothing; radians).
#[derive(Clone, Copy, Debug, Default)]
pub struct Angles {
    /// the angle between the twist axes
    pub cone: f64,
    /// asin of the moving twist axis's component along the reference plane axis
    pub plane: f64,
    /// the twist about the twist axis after removing the swing
    pub twist: f64,
    /// the hinge angle (A relative to B about the axis)
    pub hinge: f64,
    /// the azimuth of the swing around the twist axis: 0 toward the plane axis, a quarter turn toward the motor axis
    pub azimuth: f64,
    /// the distance between the two pivots in the world (metres)
    pub pivot_gap: f64,
}

fn qconj(q: [f64; 4]) -> [f64; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

/// The angles of joint `j` for body poses (position metres, rotation xyzw).
pub fn angles(j: &JointDef, pa: (V3, [f64; 4]), pb: (V3, [f64; 4])) -> Angles {
    // A's frame and B's frame in the world
    let wa = mul_quat(pa.1, j.fa.rot);
    let wb = mul_quat(pb.1, j.fb.rot);
    // A's frame seen from B's
    let rel = mul_quat(qconj(wb), wa);
    let m = quat_matrix(rel);
    let t = [m[0][0], m[1][0], m[2][0]]; // A's twist axis in B's frame
    let cone = acos(t[0].clamp(-1.0, 1.0));
    let plane = asin(t[1].clamp(-1.0, 1.0));
    // swing-twist about X: the twist is the rotation left after the swing is taken off
    let twist = 2.0 * atan2_64(rel[0], rel[3]);
    let twist = if twist > PI64 { twist - 2.0 * PI64 } else if twist < -PI64 { twist + 2.0 * PI64 } else { twist };
    let hinge = twist;
    let ra = quat_matrix(pa.1);
    let rb = quat_matrix(pb.1);
    let ga = mat_mul_vec(&ra, j.fa.pos);
    let gb = mat_mul_vec(&rb, j.fb.pos);
    let d = [pa.0[0] + ga[0] - pb.0[0] - gb[0], pa.0[1] + ga[1] - pb.0[1] - gb[1], pa.0[2] + ga[2] - pb.0[2] - gb[2]];
    Angles { cone, plane, twist, hinge, azimuth: atan2_64(t[2], t[1]), pivot_gap: sqrt(dot(d, d)) }
}

/// How far past its Havok limits a joint is (radians; 0 inside): cone, the plane slab, the twist or hinge range.
pub fn overshoot(j: &JointDef, a: &Angles) -> f64 {
    match &j.limits {
        Limits::Cone { cone, plane, twist } => {
            let mut o = (a.cone - cone).max(0.0);
            o = o.max(plane[0] - a.plane).max(a.plane - plane[1]);
            o.max(twist[0] - a.twist).max(a.twist - twist[1])
        }
        Limits::Hinge { min, max } => (min - a.hinge).max(a.hinge - max).max(0.0),
        _ => 0.0,
    }
}

/// The body poses of a spawned ragdoll in `RagdollDef` order.
pub fn poses(r: &Ragdoll, w: &PhysicsWorld) -> Vec<(V3, [f64; 4])> {
    r.bodies
        .iter()
        .map(|&h| {
            let b = &w.bodies[h];
            let (t, q) = (b.translation(), b.rotation());
            ([t.x as f64, t.y as f64, t.z as f64], [q.x as f64, q.y as f64, q.z as f64, q.w as f64])
        })
        .collect()
}

/// How far inside a limit a pose laid by [`RagdollDef::within_limits`] is put (radians): at the stop itself the solver's
/// limit row is live from the first tick, and a blow on such a body pushes into the stop (round 6: the laid get-up frame 0).
pub const LAY_LIMIT_MARGIN: f64 = PI64 / 180.0;

impl RagdollDef {
    /// `p` (body poses in `bodies` order, metres) with every joint's relative rotation clamped inside its Havok limits (by
    /// LAY_LIMIT_MARGIN) and every child rebuilt from its parent so each joint's pivots meet: the root body keeps its pose.
    /// For poses not made by this ragdoll (an animation's frame laid on it): the human get-up clip's frame 0 lies past some
    /// of the ragdoll's limits with its pivots apart, so a man laid in it and struck again gained 5-8 J from the limit rows
    /// (round 5's #5141; ragdoll.md "Blend and sync, round 6").
    pub fn within_limits(&self, p: &mut [(V3, [f64; 4])]) {
        if p.len() != self.bodies.len() {
            return;
        }
        // rebuilt parent first (the root: the body no joint moves); each child's turn is its own pose's against its parent as
        // already laid, clamped, so a parent's correction is not carried down the limb (a hand stays where the clip has it
        // as far as its own joints allow)
        let mut done = vec![true; p.len()];
        for j in &self.joints {
            done[j.a] = false;
        }
        let mut left: Vec<usize> = (0..self.joints.len()).collect();
        while !left.is_empty() {
            let before = left.len();
            left.retain(|&k| {
                let j = &self.joints[k];
                if !done[j.b] {
                    return true;
                }
                let (pb, qb) = p[j.b];
                let wb = mul_quat(qb, j.fb.rot);
                let rel = clamp_rel(j, mul_quat(qconj(wb), mul_quat(p[j.a].1, j.fa.rot)));
                let wa = mul_quat(wb, rel);
                let qa = normq(mul_quat(wa, qconj(j.fa.rot)));
                let piv = mat_mul_vec(&quat_matrix(qb), j.fb.pos);
                let off = mat_mul_vec(&quat_matrix(qa), j.fa.pos);
                p[j.a] = ([pb[0] + piv[0] - off[0], pb[1] + piv[1] - off[1], pb[2] + piv[2] - off[2]], qa);
                done[j.a] = true;
                false
            });
            if left.len() == before {
                break; // (not a tree: the rest left as they are)
            }
        }
    }
}

fn normq(q: [f64; 4]) -> [f64; 4] {
    let n = sqrt(q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).max(1e-12);
    [q[0] / n, q[1] / n, q[2] / n, q[3] / n]
}

/// A joint's relative rotation `rel` (as [`angles`] reads it: the twist about X after the swing) inside its limits, by
/// LAY_LIMIT_MARGIN (at most a quarter of the range).
fn clamp_rel(j: &JointDef, rel: [f64; 4]) -> [f64; 4] {
    let inside = |lo: f64, hi: f64, x: f64| {
        let e = LAY_LIMIT_MARGIN.min(0.25 * (hi - lo).max(0.0));
        x.clamp(lo + e, (hi - e).max(lo + e))
    };
    let rel = if rel[3] < 0.0 { [-rel[0], -rel[1], -rel[2], -rel[3]] } else { rel };
    let twist_of = |q: [f64; 4]| 2.0 * atan2_64(q[0], q[3]);
    let about_x = |a: f64| [sin64(0.5 * a), 0.0, 0.0, cos64(0.5 * a)];
    match &j.limits {
        Limits::Cone { cone, plane, twist } => {
            let mt = quat_matrix(rel);
            let mut t = [mt[0][0], mt[1][0], mt[2][0]];
            // the swing's axis into the plane slab, then the cone (twice: the cone's rescale moves the plane's component)
            let e = LAY_LIMIT_MARGIN.min(0.25 * (plane[1] - plane[0]).max(0.0));
            let (slo, shi) = (sin64(plane[0] + e), sin64((plane[1] - e).max(plane[0] + e)));
            let ce = inside(0.0, *cone, *cone);
            for _ in 0..2 {
                let ty = t[1].clamp(slo, shi);
                let xz = sqrt(t[0] * t[0] + t[2] * t[2]);
                let r = sqrt((1.0 - ty * ty).max(0.0));
                t = if xz > 1e-12 { [t[0] / xz * r, ty, t[2] / xz * r] } else { [r, ty, 0.0] };
                let yz = sqrt(t[1] * t[1] + t[2] * t[2]);
                if acos(t[0].clamp(-1.0, 1.0)) > ce && yz > 1e-12 {
                    let (sc, cc) = (sin64(ce), cos64(ce));
                    t = [cc, t[1] / yz * sc, t[2] / yz * sc];
                }
            }
            // the shortest turn from X to t, then the twist about X
            let w = 1.0 + t[0];
            let swing = if w < 1e-9 { [0.0, 0.0, 1.0, 0.0] } else { normq([0.0, -t[2], t[1], w]) };
            mul_quat(swing, about_x(inside(twist[0], twist[1], twist_of(rel))))
        }
        Limits::Hinge { min, max } => about_x(inside(*min, *max, twist_of(rel))),
        Limits::FreeHinge => about_x(twist_of(rel)),
        Limits::Ball => rel,
    }
}

pub fn joint_angles(def: &RagdollDef, p: &[(V3, [f64; 4])]) -> Vec<Angles> {
    def.joints.iter().map(|j| angles(j, p[j.a], p[j.b])).collect()
}

// ---------------------------------------------------------------- a human built in code (no game data)

impl RagdollDef {
    /// An 18-body human of our own (limb lengths and limits typical of the Havok human's, nothing from the game's
    /// files): standing, arms down, for the tests that must run where no skeleton.nif is. Z up, feet at 0.
    pub fn synthetic_human() -> RagdollDef {
        struct Seg {
            name: &'static str,
            parent: Option<usize>,
            // the body's centre, half length (capsule axis along local Z), radius, mass
            c: V3,
            hl: f64,
            r: f64,
            m: f64,
            // the joint to the parent sits at this world point (the segment's top end)
            at: V3,
            lim: Limits,
        }
        let deg = |d: f64| d * PI64 / 180.0;
        let cone = |c: f64, p0: f64, p1: f64, t: f64| Limits::Cone { cone: deg(c), plane: [deg(p0), deg(p1)], twist: [-deg(t), deg(t)] };
        let leg_x = 0.095;
        let segs = [
            Seg { name: "Pelvis", parent: None, c: [0.0, 0.0, 0.98], hl: 0.04, r: 0.14, m: 10.0, at: [0.0, 0.0, 1.0], lim: Limits::Ball },
            Seg { name: "L Thigh", parent: Some(0), c: [-leg_x, 0.0, 0.72], hl: 0.17, r: 0.085, m: 8.0, at: [-leg_x, 0.0, 0.93], lim: cone(45.0, -50.0, 15.0, 10.0) },
            Seg { name: "L Calf", parent: Some(1), c: [-leg_x, 0.0, 0.31], hl: 0.17, r: 0.06, m: 4.0, at: [-leg_x, 0.0, 0.52], lim: Limits::Hinge { min: -deg(110.0), max: 0.0 } },
            Seg { name: "L Foot", parent: Some(2), c: [-leg_x, 0.04, 0.05], hl: 0.07, r: 0.045, m: 1.5, at: [-leg_x, 0.0, 0.08], lim: Limits::Hinge { min: -deg(34.0), max: deg(4.0) } },
            Seg { name: "R Thigh", parent: Some(0), c: [leg_x, 0.0, 0.72], hl: 0.17, r: 0.085, m: 8.0, at: [leg_x, 0.0, 0.93], lim: cone(45.0, -50.0, 15.0, 10.0) },
            Seg { name: "R Calf", parent: Some(4), c: [leg_x, 0.0, 0.31], hl: 0.17, r: 0.06, m: 4.0, at: [leg_x, 0.0, 0.52], lim: Limits::Hinge { min: -deg(110.0), max: 0.0 } },
            Seg { name: "R Foot", parent: Some(5), c: [leg_x, 0.04, 0.05], hl: 0.07, r: 0.045, m: 1.5, at: [leg_x, 0.0, 0.08], lim: Limits::Hinge { min: -deg(34.0), max: deg(4.0) } },
            Seg { name: "Spine", parent: Some(0), c: [0.0, 0.0, 1.08], hl: 0.04, r: 0.13, m: 6.0, at: [0.0, 0.0, 1.03], lim: cone(5.0, -30.0, 30.0, 5.0) },
            Seg { name: "Spine1", parent: Some(7), c: [0.0, 0.0, 1.19], hl: 0.05, r: 0.14, m: 7.0, at: [0.0, 0.0, 1.12], lim: cone(5.0, -30.0, 30.0, 5.0) },
            Seg { name: "Spine2", parent: Some(8), c: [0.0, 0.0, 1.31], hl: 0.05, r: 0.15, m: 7.0, at: [0.0, 0.0, 1.24], lim: cone(5.0, -30.0, 30.0, 5.0) },
            Seg { name: "Neck", parent: Some(9), c: [0.0, 0.0, 1.46], hl: 0.03, r: 0.05, m: 2.0, at: [0.0, 0.0, 1.4], lim: cone(5.0, -30.0, 30.0, 5.0) },
            Seg { name: "Head", parent: Some(10), c: [0.0, 0.0, 1.58], hl: 0.04, r: 0.095, m: 5.0, at: [0.0, 0.0, 1.5], lim: cone(40.0, -15.0, 15.0, 40.0) },
            Seg { name: "L UpperArm", parent: Some(9), c: [-0.30, 0.0, 1.30], hl: 0.11, r: 0.045, m: 2.5, at: [-0.2, 0.0, 1.41], lim: cone(60.0, -75.0, 5.0, 10.0) },
            Seg { name: "L Forearm", parent: Some(12), c: [-0.30, 0.0, 1.00], hl: 0.11, r: 0.04, m: 1.8, at: [-0.30, 0.0, 1.19], lim: Limits::Hinge { min: 0.0, max: deg(110.0) } },
            Seg { name: "L Hand", parent: Some(13), c: [-0.30, 0.0, 0.84], hl: 0.04, r: 0.04, m: 0.6, at: [-0.30, 0.0, 0.89], lim: Limits::Hinge { min: -deg(5.0), max: deg(20.0) } },
            Seg { name: "R UpperArm", parent: Some(9), c: [0.30, 0.0, 1.30], hl: 0.11, r: 0.045, m: 2.5, at: [0.2, 0.0, 1.41], lim: cone(60.0, -75.0, 5.0, 10.0) },
            Seg { name: "R Forearm", parent: Some(15), c: [0.30, 0.0, 1.00], hl: 0.11, r: 0.04, m: 1.8, at: [0.30, 0.0, 1.19], lim: Limits::Hinge { min: 0.0, max: deg(110.0) } },
            Seg { name: "R Hand", parent: Some(16), c: [0.30, 0.0, 0.84], hl: 0.04, r: 0.04, m: 0.6, at: [0.30, 0.0, 0.89], lim: Limits::Hinge { min: -deg(5.0), max: deg(20.0) } },
        ];
        let mut def = RagdollDef { name: "synthetic-human".into(), ..Default::default() };
        for s in &segs {
            let i = (s.m * 0.4 * (s.r * s.r + s.hl * s.hl)).max(1e-3);
            def.bodies.push(BodyDef {
                name: s.name.to_string(),
                block: def.bodies.len(),
                parts: vec![Part { geo: Geo::Capsule { a: [0.0, 0.0, -s.hl], ra: s.r, b: [0.0, 0.0, s.hl], rb: s.r }, xf: Xf::IDENT, layer: 8, material: 0 }],
                pos: s.c,
                rot: [0.0, 0.0, 0.0, 1.0],
                mass: s.m,
                com: [0.0; 3],
                inertia: [i, i, (s.m * 0.5 * s.r * s.r).max(1e-3)],
                inertia_frame: [0.0, 0.0, 0.0, 1.0],
                lin_damp: 0.1,
                ang_damp: 0.05,
                friction: 0.5,
                restitution: 0.05,
                part: 0,
                node: IDENT_FRAME,
            });
        }
        for (i, s) in segs.iter().enumerate() {
            let Some(p) = s.parent else { continue };
            let local = |b: usize, w: V3| [w[0] - segs[b].c[0], w[1] - segs[b].c[1], w[2] - segs[b].c[2]];
            let (pa, pb) = (local(i, s.at), local(p, s.at));
            // rest pose: all frames world-aligned; hinges bend about X, cones twist along Z (limbs hang along Z)
            let (fa, fb) = match s.lim {
                Limits::Hinge { .. } => (frame(pa, [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]), frame(pb, [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0])),
                _ => {
                    // twist along the limb: down (-Z) for legs and arms, up for the trunk; the plane axis is lateral for
                    // legs and arms, front-back for the trunk (mirrored sides share the same signs by the rule below)
                    let up = if s.name.contains("Thigh") || s.name.contains("UpperArm") { -1.0 } else { 1.0 };
                    let side = if s.name.starts_with('L') { 1.0 } else if s.name.starts_with('R') { -1.0 } else { 1.0 };
                    let (tw, pl) = if s.name.contains("Thigh") { ([0.0, 0.0, up], [side, 0.0, 0.0]) } else if s.name.contains("UpperArm") { ([0.0, 0.0, up], [0.0, -1.0, 0.0]) } else { ([0.0, 0.0, up], [0.0, 1.0, 0.0]) };
                    let mo = cross(tw, pl);
                    (frame(pa, tw, pl, mo), frame(pb, tw, pl, mo))
                }
            };
            def.joints.push(JointDef { a: i, b: p, fa, fb, limits: s.lim.clone(), strength: None, friction: 0.0 });
        }
        def
    }
}

// ---------------------------------------------------------------- the skeletons a world's ragdolls are built from

/// The synthetic human (always there: tests and machines without the game's files).
pub const SYNTHETIC: u32 = 0;
/// The skeletons imported where races.txt isn't on the machine (the five the importer was measured on).
pub const FALLBACK_SKELETONS: [&str; 5] = ["actors/character/character assets/skeleton.nif", "actors/draugr/character assets/skeleton.nif", "actors/troll/character assets/skeleton.nif", "actors/giant/character assets/skeleton.nif", "actors/wolf/character assets/skeleton.nif"];
/// The human skeleton's model (the playable races' but the beast races').
pub const HUMAN_SKELETON: &str = "actors/character/character assets/skeleton.nif";

/// A skeleton's id in the state: a hash of its model path (never 0, the synthetic human's).
pub fn skel_id(path: &str) -> u32 {
    (xxhash_rust::xxh3::xxh3_64(path.as_bytes()) as u32) | 1
}

pub struct Skeleton {
    pub id: u32,
    /// the model path ("" for the synthetic human)
    pub path: String,
    pub def: RagdollDef,
    pub root: usize,
    pub near: Vec<(usize, usize)>,
    /// each body's biped part number, in body order (the engine's pushes scale by it)
    pub parts: Vec<u8>,
    /// the bodies the engine's get-up reads: the head's, the first (the COM's), the spine's (RAGDOLL.md 3)
    pub head: usize,
    pub spine: Option<usize>,
    /// how far the bind pose's shapes reach below its feet (metres, 0 when none do): a ragdoll started standing is
    /// lifted by it (at its scale), or its feet start inside the floor and the contact solver throws it up (the troll's
    /// and the giant's feet: +400 J at the start, the gauntlet's energy check)
    pub lift: f32,
    /// the standing pose's body frames at scale 1 (model space, [`stand_poses`]), and how far to raise them so the
    /// lowest collider touches the floor (metres, either sign); None where the skeleton has no stand pose
    pub stand: Option<(Vec<(V3, [f64; 4])>, f32)>,
    /// the get-up clips' first frames (model space, scale 1; [`getup_poses`]): from his back, from his front. The pose the
    /// engine's get-up starts from; the server's muscles draw the lying ragdoll into it before its `end` (tone.rs)
    pub getup: [Option<Vec<(V3, [f64; 4])>>; 2],
    /// the common clips sampled over their length (model space, scale 1; [`clip_poses`]): state ("walk", "run",
    /// "attack", "block") -> (the clip's seconds, its samples evenly over it, each with its floor lift as `stand`'s)
    pub clips: std::collections::BTreeMap<String, ClipSamples>,
    /// the reaction clips sampled over their length (model space, scale 1; [`react_poses`]): "stagger_f_small" .. "recoil_r",
    /// the pose tracks a recovering body follows under physics (recover.rs; ragdoll.md "Round 25")
    pub reacts: std::collections::BTreeMap<String, ClipSamples>,
}

/// One clip's samples: its length (s) and its frames evenly over it, each (body frames, floor lift).
pub type ClipSamples = (f32, Vec<(Vec<(V3, [f64; 4])>, f32)>);

impl RagdollDef {
    /// How far below the feet (z = 0) the bind pose's colliders reach (metres; 0 when none do).
    pub fn below_feet(&self) -> f32 {
        let low = self.lowest(&self.bodies.iter().map(|b| (b.pos, b.rot)).collect::<Vec<_>>());
        if low.is_finite() && low < 0.0 {
            -low
        } else {
            0.0
        }
    }

    /// Body pairs whose colliders touch with the bodies at model-space `frames` (ascending, i < k): in the stand pose the
    /// arms hang against the hips and thighs, and the contact solver would throw them apart at the start (the draugr's,
    /// the troll's: the gauntlet's energy check). Their contacts are off like the near pairs' (Skeleton::near).
    pub fn touching_pairs(&self, frames: &[(V3, [f64; 4])]) -> Vec<(usize, usize)> {
        let mut w = PhysicsWorld::new();
        let bones = self.bones_at(frames, Vec3::ZERO, 0.0, Vec3::ZERO);
        let r = self.insert(&mut w, &bones, &[]);
        let mut per: Vec<Vec<ColliderHandle>> = vec![vec![]; self.bodies.len()];
        for (i, &h) in r.bodies.iter().enumerate() {
            per[i] = w.bodies[h].colliders().to_vec();
        }
        let mut out = vec![];
        for i in 0..per.len() {
            for k in i + 1..per.len() {
                let hit = per[i].iter().any(|&a| {
                    per[k].iter().any(|&b| {
                        let (ca, cb) = (&w.colliders[a], &w.colliders[b]);
                        rapier3d::parry::query::intersection_test(ca.position(), ca.shape(), cb.position(), cb.shape()).is_ok_and(|x| x.intersecting)
                    })
                });
                if hit {
                    out.push((i, k));
                }
            }
        }
        out
    }

    /// The lowest point of the colliders with the bodies at model-space `frames` (metres; +inf with no colliders).
    pub fn lowest(&self, frames: &[(V3, [f64; 4])]) -> f32 {
        let mut w = PhysicsWorld::new();
        let bones = self.bones_at(frames, Vec3::ZERO, 0.0, Vec3::ZERO);
        self.insert(&mut w, &bones, &[]);
        w.colliders.iter().map(|(_, c)| c.compute_aabb().mins.z).fold(f32::INFINITY, f32::min)
    }

    /// Each body's model-space frame (metres, xyzw; feet at 0, the bind pose's facing) in the standing pose `pose`.
    /// Rotations are the animation's: each body turns by its bone's change from the HKX reference pose to the posed
    /// frame (dq = posed o reference^-1, so a constant offset between the HKX and the NIF bone frames cancels). Places
    /// are this ragdoll's own: the root body (the pelvis) sits where the posed bone puts it, and every other body hangs
    /// from its neighbour through their joint's pivots, outward along the joint tree (the clip's bone lengths are not
    /// the NIF's: the troll's arms sat 17 cm off their shoulders). A joint the clip bends past the ragdoll's limits is
    /// eased back toward its bind-pose angle until it is within them (the bind pose's own overshoot or 1 degree).
    /// None when any body's bone is missing from the pose (the bind pose is used whole then: never half-posed).
    pub fn stand_frames(&self, pose: &StandPose) -> Option<Vec<(V3, [f64; 4])>> {
        let n = self.bodies.len();
        let mut want: Vec<[f64; 4]> = Vec::with_capacity(n);
        for b in &self.bodies {
            let &(_, pq, rq) = pose.bones.get(&b.name)?;
            let q = mul_quat(mul_quat(pq, qconj(rq)), b.rot);
            let l = sqrt(q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]);
            want.push(q.map(|x| x / l));
        }
        let root = self.root();
        let mut out: Vec<Option<(V3, [f64; 4])>> = vec![None; n];
        {
            let rb = &self.bodies[root];
            let &(bp, _, _) = pose.bones.get(&rb.name)?;
            let q = want[root];
            let r = mat_mul_vec(&quat_matrix(q), rb.node.pos);
            out[root] = Some(([bp[0] - r[0], bp[1] - r[1], bp[2] - r[2]], q));
        }
        let bind = |i: usize| (self.bodies[i].pos, self.bodies[i].rot);
        // breadth first over the joints, in the def's order (deterministic)
        let mut queue = std::collections::VecDeque::from([root]);
        while let Some(k) = queue.pop_front() {
            for j in &self.joints {
                let (other, k_is_a) = if j.a == k { (j.b, true) } else if j.b == k { (j.a, false) } else { continue };
                if out[other].is_some() {
                    continue;
                }
                let pk = out[k].unwrap();
                let (fk, fo) = if k_is_a { (&j.fa, &j.fb) } else { (&j.fb, &j.fa) };
                let pivot = {
                    let r = mat_mul_vec(&quat_matrix(pk.1), fk.pos);
                    [pk.0[0] + r[0], pk.0[1] + r[1], pk.0[2] + r[2]]
                };
                let place = |q: [f64; 4]| {
                    let r = mat_mul_vec(&quat_matrix(q), fo.pos);
                    ([pivot[0] - r[0], pivot[1] - r[1], pivot[2] - r[2]], q)
                };
                let over = |q: [f64; 4]| {
                    let po = place(q);
                    let (pa, pb) = if k_is_a { (pk, po) } else { (po, pk) };
                    overshoot(j, &angles(j, pa, pb))
                };
                // the neighbour keeping its bind-pose angle to k
                let (bk, bo) = (bind(k), bind(other));
                let keep = mul_quat(mul_quat(pk.1, qconj(bk.1)), bo.1);
                let (kp, ko) = if k_is_a { (bk, bo) } else { (bo, bk) };
                let allowed = overshoot(j, &angles(j, kp, ko)).max(1f64.to_radians());
                // a hinge turns about its X axis only: the clip's bend about the other two (the bones' frames differ
                // from the ragdoll's a little) is dropped, or the joint snaps it out at the first tick (the troll's
                // and the giant's hands: 17 m/s)
                let on_hinge = |q: [f64; 4]| {
                    if !matches!(j.limits, Limits::Hinge { .. } | Limits::FreeHinge) {
                        return q;
                    }
                    let (wk, fo_rot) = (mul_quat(pk.1, fk.rot), fo.rot);
                    // the other's joint frame relative to k's (k is A: rel = conj(wa) wb inverted below)
                    let wo = mul_quat(q, fo_rot);
                    let rel = if k_is_a { mul_quat(qconj(wo), wk) } else { mul_quat(qconj(wk), wo) };
                    let l = sqrt(rel[0] * rel[0] + rel[3] * rel[3]);
                    let tw = if l < 1e-9 { [0.0, 0.0, 0.0, 1.0] } else { [rel[0] / l, 0.0, 0.0, rel[3] / l] };
                    let wo2 = if k_is_a { mul_quat(wk, qconj(tw)) } else { mul_quat(wk, tw) };
                    mul_quat(wo2, qconj(fo_rot))
                };
                let mut q = on_hinge(want[other]);
                if over(q) > allowed {
                    let (mut lo, mut hi) = (0.0f64, 1.0f64);
                    for _ in 0..14 {
                        let t = 0.5 * (lo + hi);
                        if over(nlerp_q(keep, want[other], t)) > allowed {
                            hi = t;
                        } else {
                            lo = t;
                        }
                    }
                    q = on_hinge(nlerp_q(keep, want[other], lo));
                }
                out[other] = Some(place(q));
                queue.push_back(other);
            }
        }
        // (a body no joint reaches: on its posed bone through its node frame)
        (0..n)
            .map(|i| {
                out[i].or_else(|| {
                    let b = &self.bodies[i];
                    let &(bp, _, _) = pose.bones.get(&b.name)?;
                    let r = mat_mul_vec(&quat_matrix(want[i]), b.node.pos);
                    Some(([bp[0] - r[0], bp[1] - r[1], bp[2] - r[2]], want[i]))
                })
            })
            .collect()
    }
}

/// Normalised linear interpolation of unit quaternions from `a` (t 0) to `b` (t 1), the shorter way.
fn nlerp_q(a: [f64; 4], b: [f64; 4], t: f64) -> [f64; 4] {
    let d = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    let sb = if d < 0.0 { -1.0 } else { 1.0 };
    let q = [0, 1, 2, 3].map(|k| (1.0 - t) * a[k] + t * sb * b[k]);
    let l = sqrt(q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]);
    if l < 1e-12 {
        a
    } else {
        q.map(|x| x / l)
    }
}

/// One skeleton's standing pose (tools/re/stand_pose.py: its race's standing idle clip, first frame): each bone's
/// model-space transform, metres and xyzw.
#[derive(Clone, Debug, Default)]
pub struct StandPose {
    /// bone name -> (posed translation, posed rotation, HKX reference rotation)
    pub bones: std::collections::BTreeMap<String, (V3, [f64; 4], [f64; 4])>,
}

/// The standing poses compiled in (stand_poses.txt, from the game's idle clips by tools/re/stand_pose.py): the
/// server has no animation system, so every knock-down starts from this one canonical pose per skeleton, the same on
/// every machine (ragdoll.md "Start pose").
pub const STAND_POSES: &str = include_str!("stand_poses.txt");

/// The get-up clips' first frames (getup_poses.txt, tools/re/stand_pose.py --getup), keyed "<model path> side=back|front".
pub const GETUP_POSES: &str = include_str!("getup_poses.txt");

pub fn getup_poses() -> &'static std::collections::BTreeMap<String, StandPose> {
    static P: std::sync::OnceLock<std::collections::BTreeMap<String, StandPose>> = std::sync::OnceLock::new();
    P.get_or_init(|| parse_stand_poses(GETUP_POSES))
}

/// The common clips sampled (clip_poses.txt, tools/re/stand_pose.py --clips), keyed "<model path> state=<s> phase=<k>
/// of=<n> secs=<len>": a knock-down starts from the pose the actor's own state implies ([`Skeleton::start_bones`]).
pub const CLIP_POSES: &str = include_str!("clip_poses.txt");

pub fn clip_poses() -> &'static std::collections::BTreeMap<String, StandPose> {
    static P: std::sync::OnceLock<std::collections::BTreeMap<String, StandPose>> = std::sync::OnceLock::new();
    P.get_or_init(|| parse_stand_poses(CLIP_POSES))
}

/// The reaction clips sampled (react_poses.txt, tools/re/stand_pose.py --react; the clip_poses format): the stagger and recoil
/// clips a recovering body tracks (recover.rs). Compiled in: the same bytes on every machine. Not in the skeletons' digest (the
/// recovery is behind active::RECOVER; the file is the build's own).
pub const REACT_POSES: &str = include_str!("react_poses.txt");

pub fn react_poses() -> &'static std::collections::BTreeMap<String, StandPose> {
    static P: std::sync::OnceLock<std::collections::BTreeMap<String, StandPose>> = std::sync::OnceLock::new();
    P.get_or_init(|| parse_stand_poses(REACT_POSES))
}

/// The start pose from the actor's own clip ([`Skeleton::start_bones_anim`], phys.rs `anim_of`): built, OFF. With it on
/// the full gauntlet is no worse (10106 pass / 70 fail vs 10105 / 71) but the walking cases' failures move: the fast
/// strict subset's #3007 (a dragon's tail on a walking man into a table) takes his right upper arm 61 deg past its twist
/// (the standing pose: within), and easing the clip's joints 15 deg inside their twist range did not change it. The
/// upper arm's twist overshoot is the gauntlet's largest failure class either way (28 cases): fixed by TWIST_ON_CHILD (round 5;
/// 6 left), ON since round 6. ragdoll.md "Blend and sync, round 2" and "round 6". Its poses join Skeletons::digest only when on.
pub const CLIP_START: bool = true;

/// Round 15 (ragdoll.md "Blend and sync, round 15"): the clip's start velocities without its own centre-of-mass motion. An in-place
/// clip sways his centre about the actor's place (tests/ragdoll_round15.rs: the human's attack clip, sampled 8 times, carries it at up to
/// 1.31 m/s, its direction changing from sample to sample); as a start velocity that sway threw a corpse killed mid-swing up to a metre
/// (the reviewer's "the killed Embry lunges about 1 m", round 11). The actor's own velocity is his centre's; the limbs keep the clip's
/// motion relative to it.
pub const CLIP_IN_PLACE: bool = true;

/// A skeleton's clips from [`clip_poses`]: state -> (secs, samples in phase order). A clip with any sample missing a
/// body's bone is left out whole.
fn clip_samples(def: &RagdollDef, path: &str, src: &std::collections::BTreeMap<String, StandPose>) -> std::collections::BTreeMap<String, ClipSamples> {
    let mut by: std::collections::BTreeMap<String, (f32, Vec<(usize, Option<Vec<(V3, [f64; 4])>>)>)> = Default::default();
    for (key, pose) in src {
        let Some(rest) = key.strip_prefix(path).and_then(|r| r.strip_prefix(" state=")) else { continue };
        let mut it = rest.split_whitespace();
        let state = it.next().unwrap_or("").to_string();
        let mut phase = None;
        let mut secs = 0.0f32;
        for kv in it {
            if let Some(v) = kv.strip_prefix("phase=") {
                phase = v.parse::<usize>().ok();
            } else if let Some(v) = kv.strip_prefix("secs=") {
                secs = v.parse().unwrap_or(0.0);
            }
        }
        let Some(phase) = phase else { continue };
        let e = by.entry(state).or_insert((secs, vec![]));
        e.1.push((phase, def.stand_frames(pose)));
    }
    let mut out = std::collections::BTreeMap::new();
    for (state, (secs, mut v)) in by {
        v.sort_by_key(|x| x.0);
        if secs <= 0.0 || v.iter().enumerate().any(|(i, x)| x.0 != i || x.1.is_none()) {
            continue;
        }
        let samples = v.into_iter().map(|(_, f)| {
            let f = f.unwrap();
            let low = def.lowest(&f);
            (f, if low.is_finite() { -low } else { 0.0 })
        }).collect();
        out.insert(state, (secs, samples));
    }
    out
}

/// [`STAND_POSES`] parsed, keyed by the skeleton's model path.
pub fn stand_poses() -> &'static std::collections::BTreeMap<String, StandPose> {
    static P: std::sync::OnceLock<std::collections::BTreeMap<String, StandPose>> = std::sync::OnceLock::new();
    P.get_or_init(|| parse_stand_poses(STAND_POSES))
}

pub fn parse_stand_poses(text: &str) -> std::collections::BTreeMap<String, StandPose> {
    let mut out: std::collections::BTreeMap<String, StandPose> = Default::default();
    let mut cur: Option<String> = None;
    let nums = |s: &str| s.split_whitespace().filter_map(|x| x.parse::<f64>().ok()).collect::<Vec<f64>>();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("S ") {
            let path = rest.split(" clip=").next().unwrap_or("").trim().to_string();
            out.entry(path.clone()).or_default();
            cur = Some(path);
        } else if let (Some(rest), Some(path)) = (line.strip_prefix("B "), cur.as_ref()) {
            let f: Vec<&str> = rest.split('|').collect();
            if f.len() < 3 {
                continue;
            }
            let (q, t, r) = (nums(f[1]), nums(f[2]), if f.len() > 3 { nums(f[3]) } else { vec![] });
            if q.len() == 4 && t.len() == 3 && r.len() == 4 {
                let p = out.get_mut(path).unwrap();
                // (a bone named twice: the first wins)
                p.bones.entry(f[0].to_string()).or_insert(([t[0] / HAVOK, t[1] / HAVOK, t[2] / HAVOK], [q[0], q[1], q[2], q[3]], [r[0], r[1], r[2], r[3]]));
            }
        }
    }
    out
}

impl Skeleton {
    /// The get-up clip's first frame as bones (`back`: from his back), at `scale`, standing at the origin facing 0: only
    /// its joints' relative rotations are used (tone.rs), so where and which way do not matter. None: no clip pose.
    pub fn getup_bones(&self, def: &RagdollDef, scale: f32, back: bool) -> Option<Vec<Bone>> {
        let f = self.getup[if back { 0 } else { 1 }].as_ref()?;
        let s = if unit_scale(scale) { 1.0 } else { scale as f64 };
        let f: Vec<(V3, [f64; 4])> = f.iter().map(|&(p, q)| ([p[0] * s, p[1] * s, p[2] * s], q)).collect();
        Some(def.bones_at(&f, Vec3::ZERO, 0.0, Vec3::ZERO))
    }

    /// [`getup_bones`](Self::getup_bones) laid in the world: the actor at `feet` (units) facing `yaw` (sim radians,
    /// counter-clockwise), at rest.
    pub fn getup_bones_at(&self, def: &RagdollDef, scale: f32, back: bool, feet: Vec3, yaw: f32) -> Option<Vec<Bone>> {
        let f = self.getup[if back { 0 } else { 1 }].as_ref()?;
        let s = if unit_scale(scale) { 1.0 } else { scale as f64 };
        let mut f: Vec<(V3, [f64; 4])> = f.iter().map(|&(p, q)| ([p[0] * s, p[1] * s, p[2] * s], q)).collect();
        // (inside the ragdoll's own limits, its pivots met: the clip's frame 0 is not the ragdoll's pose; round 6)
        def.within_limits(&mut f);
        Some(def.bones_at(&f, feet, yaw, Vec3::ZERO))
    }

    /// The bodies a ragdoll starts from on a standing actor of scale `scale` whose feet are at `feet`, facing `yaw`
    /// (sim radians, counter-clockwise) and moving at `vel`: the stand pose when `stand` and the skeleton has one, else
    /// the bind pose (lifted out of the floor with `lift_bind`). `def` is [`def_at`](Self::def_at)(`scale`).
    pub fn start_bones(&self, def: &RagdollDef, scale: f32, feet: Vec3, yaw: f32, vel: Vec3, stand: bool, lift_bind: bool) -> Vec<Bone> {
        let s = if unit_scale(scale) { 1.0 } else { scale as f64 };
        let (mut bones, up) = match (&self.stand, stand) {
            (Some((frames, up)), true) => {
                let f: Vec<(V3, [f64; 4])> = frames.iter().map(|&(p, q)| ([p[0] * s, p[1] * s, p[2] * s], q)).collect();
                (def.bones_at(&f, feet, yaw, vel), *up)
            }
            _ => (def.rest_bones(feet, yaw, vel), if lift_bind { self.lift } else { 0.0 }),
        };
        if up != 0.0 {
            let dz = up * s as f32;
            for b in bones.iter_mut() {
                b.pos[2] += dz;
            }
        }
        bones
    }

    /// [`Skeleton::start_bones`] (standing, the impact model's) from the clip the actor's state implies, at `phase`
    /// (0..1 over the clip): `anim` is (state, phase), e.g. ("walk", 0.4) (phys.rs `anim_of`). Each body moves at the
    /// actor's `vel` plus its own speed in the clip there (to the next sample), so a walking man carries his stride and a
    /// swinging arm its swing. Falls back to the standing pose when the skeleton has no such clip.
    /// Round 30: the pose a recovery enters from and hands back in: the stance's clip at its first frame (phys.rs `stance_of`: a
    /// fighter's combat idle) when this skeleton has it, else the standing pose.
    pub fn stance(&self, stance: Option<&str>) -> Option<&(Vec<(V3, [f64; 4])>, f32)> {
        stance.and_then(|k| self.clips.get(k)).and_then(|c| c.1.first()).or(self.stand.as_ref())
    }

    pub fn start_bones_anim(&self, def: &RagdollDef, scale: f32, feet: Vec3, yaw: f32, vel: Vec3, anim: Option<(&str, f32)>) -> Vec<Bone> {
        let Some((state, phase)) = anim else { return self.start_bones(def, scale, feet, yaw, vel, true, true) };
        let Some((secs, samples)) = self.clips.get(state) else { return self.start_bones(def, scale, feet, yaw, vel, true, true) };
        let n = samples.len();
        if n < 2 {
            return self.start_bones(def, scale, feet, yaw, vel, true, true);
        }
        let s = if unit_scale(scale) { 1.0 } else { scale as f64 };
        let k = ((phase.clamp(0.0, 1.0) * n as f32) as usize).min(n - 1);
        // the next sample (a loop wraps; the last sample of a one-shot clip looks back)
        let looped = state != "attack";
        let (a, b) = if k + 1 < n { (k, k + 1) } else if looped { (k, 0) } else { (k - 1, k) };
        let dt = *secs / n as f32;
        let at = |i: usize| -> Vec<(V3, [f64; 4])> { samples[i].0.iter().map(|&(p, q)| ([p[0] * s, p[1] * s, p[2] * s], q)).collect() };
        let up = samples[k].1 * s as f32;
        let mut bones = def.bones_at(&at(k), feet, yaw, vel);
        let (ba, bb) = (def.bones_at(&at(a), feet, yaw, Vec3::ZERO), def.bones_at(&at(b), feet, yaw, Vec3::ZERO));
        for (i, bone) in bones.iter_mut().enumerate() {
            bone.pos[2] += up;
            for c in 0..3 {
                bone.vel[c] += (bb[i].pos[c] - ba[i].pos[c]) / dt;
            }
            // the turn from sample a to b: q_b * conj(q_a), as a rotation vector over dt
            let (qa, qb) = (ba[i].rot, bb[i].rot);
            let d = [
                qb[3] * -qa[0] + qb[0] * qa[3] + qb[1] * -qa[2] - qb[2] * -qa[1],
                qb[3] * -qa[1] - qb[0] * -qa[2] + qb[1] * qa[3] + qb[2] * -qa[0],
                qb[3] * -qa[2] + qb[0] * -qa[1] - qb[1] * -qa[0] + qb[2] * qa[3],
                qb[3] * qa[3] - qb[0] * -qa[0] - qb[1] * -qa[1] - qb[2] * -qa[2],
            ];
            let d = if d[3] < 0.0 { d.map(|x| -x) } else { d };
            let sn = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            if sn > 1e-6 {
                let ang = 2.0 * crate::dmath::atan2_64(sn as f64, d[3] as f64) as f32;
                for c in 0..3 {
                    bone.angvel[c] = d[c] / sn * ang / dt;
                }
            }
        }
        if CLIP_IN_PLACE {
            // (the clip's own centre-of-mass velocity taken out: the limbs keep their motion relative to him, his centre moves at the
            // actor's velocity)
            let kg: f64 = def.bodies.iter().map(|b| b.mass).sum::<f64>().max(1e-9);
            let mut v = [0.0f64; 3];
            for (d, (a, b)) in def.bodies.iter().zip(ba.iter().zip(&bb)) {
                for c in 0..3 {
                    v[c] += d.mass * ((b.pos[c] - a.pos[c]) / dt) as f64 / kg;
                }
            }
            for bone in bones.iter_mut() {
                for c in 0..3 {
                    bone.vel[c] -= v[c] as f32;
                }
            }
        }
        bones
    }

    /// This skeleton's ragdoll on an actor of scale `s` (its own def at 1).
    pub fn def_at(&self, s: f32) -> std::borrow::Cow<'_, RagdollDef> {
        if unit_scale(s) {
            std::borrow::Cow::Borrowed(&self.def)
        } else {
            std::borrow::Cow::Owned(self.def.scaled(s as f64))
        }
    }
}

/// The ragdoll skeletons a world builds ragdolls from: loaded once per process and shared (immutable, like the cell
/// statics). Part of the world's identity (phys.rs): a game whose skeletons differ from the server's follows the
/// server instead of predicting.
pub struct Skeletons {
    pub list: Vec<Skeleton>,
    /// xxh3 over the imported (non-synthetic) skeletons' ids and import digests in id order; 0 when there are none
    pub digest: u64,
}

impl Skeletons {
    fn from_defs(defs: Vec<(u32, String, RagdollDef)>) -> Skeletons {
        let mut h = Vec::new();
        let mut list: Vec<Skeleton> = defs
            .into_iter()
            .map(|(id, path, def)| {
                if id != SYNTHETIC {
                    h.extend_from_slice(&id.to_le_bytes());
                    h.extend_from_slice(&def.digest().to_le_bytes());
                }
                let find = |k: &str| def.bodies.iter().position(|b| b.name.contains(k));
                let stand = stand_poses().get(&path).and_then(|p| def.stand_frames(p)).map(|f| {
                    let low = def.lowest(&f);
                    let up = if low.is_finite() { -low } else { 0.0 };
                    (f, up)
                });
                if id != SYNTHETIC {
                    if let Some((f, up)) = &stand {
                        for (p, q) in f {
                            for x in p.iter().chain(q.iter()) {
                                h.extend_from_slice(&x.to_bits().to_le_bytes());
                            }
                        }
                        h.extend_from_slice(&up.to_bits().to_le_bytes());
                    }
                }
                let getup = ["back", "front"].map(|side| getup_poses().get(&format!("{path} side={side}")).and_then(|p| def.stand_frames(p)));
                // (the get-up poses join the world's identity only once the blend that uses them is on: tone::GETUP_BLEND)
                if id != SYNTHETIC && crate::tone::GETUP_BLEND {
                    for f in getup.iter().flatten() {
                        for (p, q) in f {
                            for x in p.iter().chain(q.iter()) {
                                h.extend_from_slice(&x.to_bits().to_le_bytes());
                            }
                        }
                    }
                }
                let clips = if id != SYNTHETIC { clip_samples(&def, &path, clip_poses()) } else { Default::default() };
                let reacts = if id != SYNTHETIC { clip_samples(&def, &path, react_poses()) } else { Default::default() };
                if id != SYNTHETIC && CLIP_START {
                    for (state, (secs, samples)) in &clips {
                        h.extend_from_slice(state.as_bytes());
                        h.extend_from_slice(&secs.to_bits().to_le_bytes());
                        for (f, up) in samples {
                            for (p, q) in f {
                                for x in p.iter().chain(q.iter()) {
                                    h.extend_from_slice(&x.to_bits().to_le_bytes());
                                }
                            }
                            h.extend_from_slice(&up.to_bits().to_le_bytes());
                        }
                    }
                }
                let mut near = def.near_pairs();
                if let Some((f, _)) = &stand {
                    near.extend(def.touching_pairs(f));
                    near.sort_unstable();
                    near.dedup();
                }
                Skeleton { id, path, root: def.root(), near, parts: def.bodies.iter().map(|b| b.part).collect(), head: find("Head").unwrap_or(0), spine: find("Spine [").or_else(|| find("Spine0")).or_else(|| find("Spine")), lift: def.below_feet(), stand, getup, clips, reacts, def }
            })
            .collect();
        list.sort_by_key(|s| s.id);
        Skeletons { list, digest: if h.is_empty() { 0 } else { xxhash_rust::xxh3::xxh3_64(&h) } }
    }

    /// The synthetic human plus every skeleton races.txt names (or the fallback five) that is on this machine, once.
    pub fn installed() -> std::sync::Arc<Skeletons> {
        static S: std::sync::OnceLock<std::sync::Arc<Skeletons>> = std::sync::OnceLock::new();
        S.get_or_init(|| {
            let dirs = crate::colimport::mesh_dirs();
            let races = crate::races::Races::installed();
            let mut paths: std::collections::BTreeSet<String> = races.races.values().map(|r| r.skel.clone()).filter(|p| !p.is_empty()).collect();
            if paths.is_empty() {
                paths = FALLBACK_SKELETONS.iter().map(|p| p.to_string()).collect();
            }
            let mut defs = vec![(SYNTHETIC, String::new(), RagdollDef::synthetic_human())];
            for path in paths {
                if let Some(def) = dirs.iter().find_map(|d| std::fs::read(d.join(&path)).ok()).and_then(|b| RagdollDef::from_nif(&path, &b).ok()) {
                    if !def.bodies.is_empty() {
                        defs.push((skel_id(&path), path, def));
                    }
                }
            }
            std::sync::Arc::new(Skeletons::from_defs(defs))
        })
        .clone()
    }

    /// Only these skeletons (tests, the golden ragdoll line: no game data): (id, def).
    pub fn only(defs: Vec<(u32, RagdollDef)>) -> std::sync::Arc<Skeletons> {
        std::sync::Arc::new(Skeletons::from_defs(defs.into_iter().map(|(id, d)| (id, d.name.clone(), d)).collect()))
    }

    pub fn get(&self, id: u32) -> Option<&Skeleton> {
        self.list.iter().find(|s| s.id == id)
    }

    /// The skeleton an actor's ragdoll uses: its race's (when the race and that skeleton are known here), else the
    /// human's, else the synthetic one.
    pub fn for_race(&self, skel_path: Option<&str>) -> u32 {
        if let Some(id) = skel_path.map(skel_id).filter(|id| self.get(*id).is_some()) {
            return id;
        }
        let human = skel_id(HUMAN_SKELETON);
        if self.get(human).is_some() {
            human
        } else {
            SYNTHETIC
        }
    }
}

// ---------------------------------------------------------------- a ready-made drop test (tests, skimport)

/// A flat floor at z = 0 with the sim's gravity and step (a persistent world for the probes and the bench).
pub fn flat_ground() -> PhysicsWorld {
    let mut w = PhysicsWorld::new();
    w.gravity = Vector::new(0.0, 0.0, -crate::phys::GRAVITY / UNITS_PER_M);
    w.integration_parameters.dt = crate::sim::DT;
    tune(&mut w.integration_parameters);
    w.insert_collider(crate::phys::floor_collider(), None);
    w.step();
    w
}

/// Drop a ragdoll (`feet` game units up, turned `yaw`, moving at `vel`) onto the flat floor through the sim's own path
/// (a dead NPC's ragdoll in the state, stepped by phys.rs each tick) for `ticks` ticks: the state hash after every tick.
/// Equal on every machine or the sim is not deterministic.
pub fn drop_trail(def: &RagdollDef, feet: f32, yaw: f32, vel: Vec3, ticks: usize) -> Vec<u64> {
    use crate::state::{flag, Entity, Kind, RagdollState, State};
    let mut world = crate::phys::CellWorld::flat().with_skeletons(Skeletons::only(vec![(SYNTHETIC, def.clone())]));
    let mut st = State::new(1);
    let mut e = Entity::new(1, Kind::Npc, 0, Vec3::new(0.0, 0.0, feet), 0.0);
    e.set(flag::DEAD | flag::RAGDOLL, true);
    st.insert(e);
    st.ext.ragdolls.insert(1, RagdollState::new(SYNTHETIC, 0, false, def.rest_bones(Vec3::new(0.0, 0.0, feet), yaw, vel)));
    let mut events = vec![];
    (0..ticks)
        .map(|_| {
            crate::sim::step(&mut st, &mut world, &mut crate::sim::NoBrain, &[], &mut events);
            st.hash()
        })
        .collect()
}

/// The body named by `key` (a key in the skeleton's body names: "Head", "Spine2", "L Calf", ...; "-": none, the
/// centre of mass): an exact word match first, else the first name containing it.
pub fn find_body(def: &RagdollDef, key: &str) -> Option<usize> {
    if key == "-" || key.is_empty() {
        return None;
    }
    def.bodies.iter().position(|b| b.name.contains(&format!("{key} ")) || b.name.contains(&format!("{key} [")) || b.name.ends_with(key)).or_else(|| def.bodies.iter().position(|b| b.name.contains(key)))
}
