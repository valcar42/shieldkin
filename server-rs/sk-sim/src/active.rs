//! Active reactions (docs/design/ragdoll.md "Active reactions", round 23; ours, clean-room from published ideas: PD-driven
//! joints, capture-point balance, protective-reach reflexes). A knocked-down man is not a mannequin pushed over: he tries to
//! catch his balance (the trunk counter-leans, the arms swing out, the leg on the fall's side steps), then protects himself
//! (the arms reach for the floor in the fall's direction, the knees and hips fold, the head tucks away from the floor), then
//! lets go once he is down. A corpse gets none of it.
//!
//! The mechanism is the tone's (tone.rs): explicit joint torques before each of the tick's substeps, computed from that
//! substep's bodies and the time since the blow, equal and opposite on each joint's two bodies (internal: the blow's momentum is
//! untouched), capped per joint (a strong blow still wins). No state field: every target is a function of the bodies now, so
//! every game's sim (Mac == PC: f32 with the crate's dmath, in a fixed order) draws the same fall and the stream is unchanged.
use crate::dmath;
use crate::ragdoll::RagdollDef;
use crate::state::Bone;

/// The active layer's default: OFF in rounds 23-24 (built and measured headless; round 24: round18's feet bar and the reviewer bar not met; its gauntlet bars and the cargo suites that assert the
/// passive fall are not yet reconciled: ragdoll.md "Active reactions", Status). The process switch below forces it either way for
/// A/B runs, the renders and the step-cost bench (a sim with it forced is a different sim: its hashes are not the server's).
pub const ACTIVE: bool = false;
/// 0: the default (ACTIVE), 1: forced off, 2: forced on
static FORCE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
pub fn set_active(on: bool) {
    FORCE.store(if on { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
}
pub fn active() -> bool {
    match FORCE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => ACTIVE,
    }
}

// ------------------------------------------------------------------------------------------------ balance: the capture point

/// gravity (m/s^2)
pub const G: f32 = 9.81;
/// The longest recovery step by direction against his facing (m at scale 1; ours): forward, to the side, backward. A blow in
/// the face on a standing man falls at the impact model's old 1.4 m/s with REACH_BACK_M (his centre ~1.0 m up).
pub const REACH_FWD_M: f32 = 0.50;
pub const REACH_SIDE_M: f32 = 0.40;
pub const REACH_BACK_M: f32 = 0.45;

/// How far one step reaches along level direction `d` (unit) for a man facing `fwd` (unit, level): an ellipse with the forward
/// (or backward) and the side reach as its half-axes.
pub fn reach(d: [f32; 2], fwd: [f32; 2], scale: f32) -> f32 {
    let c = d[0] * fwd[0] + d[1] * fwd[1];
    let s = d[0] * fwd[1] - d[1] * fwd[0];
    let a = if c >= 0.0 { REACH_FWD_M } else { REACH_BACK_M };
    let b = REACH_SIDE_M;
    let r = dmath::sqrt((c / a) * (c / a) + (s / b) * (s / b));
    if r < 1e-6 {
        a.min(b) * scale
    } else {
        scale / r
    }
}

/// The capture point's distance from his centre's ground point (m): his level speed `v` (m/s) over sqrt(g / h).
pub fn capture(v: [f32; 2], h: f32) -> f32 {
    let s = dmath::sqrt(v[0] * v[0] + v[1] * v[1]);
    s * dmath::sqrt(h.max(0.05) / G)
}

/// Does a man fall: his centre's level velocity after the blow `v` (his own plus the blow's change, m/s), his centre's height
/// `h` (m), his heading `yaw` (Skyrim's: clockwise from +Y), his scale. He falls when one step cannot reach his capture point.
pub fn falls(v: [f32; 2], h: f32, yaw: f32, scale: f32) -> bool {
    let s = dmath::sqrt(v[0] * v[0] + v[1] * v[1]);
    if s < 1e-4 {
        return false;
    }
    let fwd = [dmath::sin(yaw), dmath::cos(yaw)];
    capture(v, h) > reach([v[0] / s, v[1] / s], fwd, scale.max(0.1))
}

/// The fall decision for a standing actor whose bodies are `bones` (with his own motion in their velocities) given the blow's
/// rigid response `r`: with the active layer, the capture point (plus the impact model's sweep: a struck leg at FALL_DV_LEG);
/// without it, the impact model's fixed threshold (impact::knocks_down).
pub fn knocks_down(def: &RagdollDef, bones: &[Bone], r: &crate::impact::Response, leg: bool, yaw: f32, scale: f32) -> bool {
    if !active() {
        return crate::impact::knocks_down(r, leg);
    }
    if leg && r.point_horizontal() >= crate::impact::FALL_DV_LEG {
        return true;
    }
    let (mut kg, mut v, mut cz, mut low) = (0.0f32, [0.0f32; 2], 0.0f32, f32::INFINITY);
    for (d, b) in def.bodies.iter().zip(bones) {
        let m = d.mass as f32;
        kg += m;
        v[0] += m * b.vel[0];
        v[1] += m * b.vel[1];
        low = low.min(b.pos[2]);
    }
    if kg <= 0.0 {
        return crate::impact::knocks_down(r, leg);
    }
    let coms = crate::impact::body_coms(def, bones);
    for (d, c) in def.bodies.iter().zip(&coms) {
        cz += d.mass as f32 * c[2] as f32;
    }
    let h = cz / kg - low;
    falls(perturbed([v[0] / kg, v[1] / kg], [r.dv_com[0], r.dv_com[1]]), h, yaw, scale)
}

/// The share of his own level speed along the blow that adds to it (a man walking into the blow's direction is mid-stride: his next
/// step is committed); none of it against the blow (a walker is balanced at his gait: his own speed is not a perturbation).
pub const OWN_SPEED_SHARE: f32 = 0.5;

/// The level velocity the balance test judges: the blow's change `dv` plus OWN_SPEED_SHARE of his own speed `u` along it.
pub fn perturbed(u: [f32; 2], dv: [f32; 2]) -> [f32; 2] {
    let l = dmath::sqrt(dv[0] * dv[0] + dv[1] * dv[1]);
    if l < 1e-6 {
        return dv;
    }
    let d = [dv[0] / l, dv[1] / l];
    let along = (u[0] * d[0] + u[1] * d[1]).max(0.0) * OWN_SPEED_SHARE;
    [dv[0] + along * d[0], dv[1] + along * d[1]]
}

// ------------------------------------------------------------------------------------------------ the rig

/// The bodies the reflexes drive, found by name (the human skeleton's), and per joint the lighter side's inertia about it
/// (tone.rs's: the stiffness then moves a hand and a hip alike at a given frequency) and its torque cap.
#[derive(Clone, Debug)]
pub struct Rig {
    pub pelvis: usize,
    pub head: usize,
    /// the trunk's bodies from the pelvis's child up to the neck (each aimed at the next one up)
    pub trunk: Vec<usize>,
    pub neck: Option<usize>,
    /// [left, right] x (upper arm, forearm, hand)
    pub arms: [[usize; 3]; 2],
    /// [left, right] x (thigh, calf, foot)
    pub legs: [[usize; 3]; 2],
    /// per body: its parent (toward the pelvis) and the joint between them
    pub parent: Vec<Option<(usize, usize)>>,
    /// per joint: the lighter side's inertia about it (kg m^2) and the cap (N m)
    pub inertia: Vec<f32>,
    pub cap: Vec<f32>,
    pub kg: f32,
}

/// a joint's torque cap by its distal body (N m per kg of the whole body; ours: a man's joint strengths, ~80 kg)
fn cap_per_kg(name: &str) -> f32 {
    if name.contains("Thigh") || name.contains("Spine") {
        3.0
    } else if name.contains("Calf") {
        2.5
    } else if name.contains("UpperArm") || name.contains("Clavicle") {
        1.0
    } else if name.contains("Forearm") {
        0.6
    } else if name.contains("Neck") || name.contains("Head") {
        0.5
    } else {
        0.3
    }
}

impl Rig {
    /// The rig of a human-like skeleton, None where it lacks the parts. `stand`: the standing pose's bones (the inertia's lever).
    pub fn new(def: &RagdollDef, stand: &[Bone]) -> Option<Rig> {
        let n = def.bodies.len();
        let find = |k: &str| def.bodies.iter().position(|b| b.name.contains(k));
        let side = |s: &str, k: &str| def.bodies.iter().position(|b| b.name.contains(s) && b.name.contains(k));
        let pelvis = def.root();
        let head = find("Head")?;
        let arms = [[side(" L ", "UpperArm")?, side(" L ", "Forearm")?, side(" L ", "Hand")?], [side(" R ", "UpperArm")?, side(" R ", "Forearm")?, side(" R ", "Hand")?]];
        let legs = [[side(" L ", "Thigh")?, side(" L ", "Calf")?, side(" L ", "Foot")?], [side(" R ", "Thigh")?, side(" R ", "Calf")?, side(" R ", "Foot")?]];
        // the tree from the pelvis (each body's parent and joint), breadth first in joint order
        let mut parent: Vec<Option<(usize, usize)>> = vec![None; n];
        let mut seen = vec![false; n];
        seen[pelvis] = true;
        let mut todo = std::collections::VecDeque::from([pelvis]);
        while let Some(x) = todo.pop_front() {
            for (ji, j) in def.joints.iter().enumerate() {
                for (p, q) in [(j.a, j.b), (j.b, j.a)] {
                    if p == x && q < n && !seen[q] {
                        seen[q] = true;
                        parent[q] = Some((x, ji));
                        todo.push_back(q);
                    }
                }
            }
        }
        // the trunk: the head's ancestors below it, pelvis excluded, bottom up
        let mut chain = vec![];
        let mut x = parent[head].map(|p| p.0);
        while let Some(b) = x {
            if b == pelvis {
                break;
            }
            chain.push(b);
            x = parent[b].map(|p| p.0);
        }
        chain.reverse();
        let neck = chain.iter().copied().find(|&b| def.bodies[b].name.contains("Neck"));
        let trunk: Vec<usize> = chain.iter().copied().filter(|&b| Some(b) != neck).collect();
        let w = 2.0 * core::f32::consts::PI * crate::tone::TONE_HZ;
        let td = crate::tone::tone_def(def, stand);
        let inertia: Vec<f32> = td.k.iter().map(|k| k / (w * w)).collect();
        let kg: f32 = def.bodies.iter().map(|b| b.mass as f32).sum();
        let cap: Vec<f32> = def
            .joints
            .iter()
            .map(|j| {
                // the distal body: the one whose parent is the other
                let d = if parent[j.a].is_some_and(|p| p.0 == j.b) { j.a } else { j.b };
                cap_per_kg(&def.bodies[d].name) * kg
            })
            .collect();
        Some(Rig { pelvis, head, trunk, neck, arms, legs, parent, inertia, cap, kg })
    }
}

// ------------------------------------------------------------------------------------------------ the reflexes

/// The bodies in one substep: each body's origin (m), centre of mass (m), rotation, linear and angular velocity.
pub struct Now<'a> {
    pub pos: &'a [[f32; 3]],
    pub com: &'a [[f32; 3]],
    pub vel: &'a [[f32; 3]],
    pub angvel: &'a [[f32; 3]],
    /// each body's rotation (x, y, z, w), where the caller has them (recover.rs's drive needs them; the reflexes do not)
    pub rot: Option<&'a [[f32; 4]]>,
}

type V = [f32; 3];
fn add(a: V, b: V) -> V {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn sub(a: V, b: V) -> V {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn mul(a: V, s: f32) -> V {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn dot(a: V, b: V) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V, b: V) -> V {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn len(a: V) -> f32 {
    dmath::sqrt(dot(a, a))
}
fn unit(a: V) -> Option<V> {
    let l = len(a);
    (l > 1e-6).then(|| mul(a, 1.0 / l))
}
fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Round 24's timing (s after the blow; ours). The catch is short (a windmill and a counter-lean, CATCH_S full, gone by
/// CATCH_END_S); the protect (the reach for the floor) starts at PROTECT_FROM_S, full by PROTECT_FULL_S; the trailing arm follows
/// the leading one by TRAIL_S. The knees give from the blow whatever the tilt for GIVE_S (no plank about the heels).
pub const CATCH_S: f32 = 0.06;
pub const CATCH_END_S: f32 = 0.20;
pub const PROTECT_FROM_S: f32 = 0.06;
pub const PROTECT_FULL_S: f32 = 0.22;
pub const TRAIL_S: f32 = 0.07;
pub const GIVE_S: f32 = 0.45;
/// the give's couples (N m per kg of the body, per leg: half of it) and the protect's fold's share of full strength
pub const GIVE_KNEE_NM_PER_KG: f32 = 2.4;
pub const GIVE_HIP_NM_PER_KG: f32 = 0.6;
pub const FOLD_SHARE: f32 = 0.6;
/// round 39: the buckle's trunk tilt from upright (deg): from where it starts to where the legs are folding at BUCKLE_SHARE
pub const BUCKLE_FROM_DEG: f32 = 25.0;
pub const BUCKLE_FULL_DEG: f32 = 40.0;
/// (their cosines, the trunk's up component: the sim bans libm's cos)
pub const BUCKLE_FROM_COS: f32 = 0.906_307_8;
pub const BUCKLE_FULL_COS: f32 = 0.766_044_4;
pub const BUCKLE_SHARE: f32 = 0.9;
/// round 40: the fold's brake (a share of critical damping at LEG_HZ on the knees and hips while the buckle runs)
pub const BUCKLE_BRAKE_ZETA: f32 = 3.0;
/// Round 39: default OFF. It folds the legs as asked (the stream test: the straighter knee at 45 deg of tilt p50 16 -> 55 deg) but the
/// trunk then drops on the folded legs instead of the planted step: the head lands harder at the median (1.05 -> 2.5 m/s, the bar 1.65)
/// and a strong man's mace throws 0.2 m further (ragdoll_active.rs). On with the server's `--ragdoll-buckle 1` for A/B runs; the next
/// step is the fold braked (the knees as dampers, not let go), then default on. Round 40: braked (BUCKLE_BRAKE_ZETA): with the buckle on the
/// median head landing 2.32 -> 1.82 m/s (within the 0.6 bar of 1.28), p95 4.18 -> 5.00 (bar 4.84) and a few tries thrown further (the
/// push from above 1.25 -> 1.82 m); at 6.0 worse (2.48: stiff legs are the plank again). Still OFF.
pub const BUCKLE_ON: bool = false;
static BUCKLE_OFF: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(!BUCKLE_ON);
/// The buckle on or off for this process (the server's `--ragdoll-buckle`, the A/B test)
pub fn set_buckle(on: bool) {
    BUCKLE_OFF.store(!on, core::sync::atomic::Ordering::Relaxed);
}
/// the stepping knee's strength given up (a share)
pub const STEP_KNEE_SOFT: f32 = 0.65;
/// lying, the knees' ease toward nearly straight (a share of full strength)
pub const LYING_KNEE_TONE: f32 = 0.3;
/// round 26: a foot this high over his lowest body (m at scale 1) starts to be brought down, fully by FOOT_UP_FULL_M
pub const FOOT_UP_FROM_M: f32 = 0.16;
pub const FOOT_UP_FULL_M: f32 = 0.26;
/// The recovery steps (s): the first (the leg on the fall's side) lifts until STEP_LIFT_S and plants by STEP_END_S; the second
/// (the other leg) from STEP2_FROM_S to STEP2_END_S while he is still up.
pub const STEP_LIFT_S: f32 = 0.14;
pub const STEP_END_S: f32 = 0.34;
pub const STEP2_FROM_S: f32 = 0.26;
pub const STEP2_END_S: f32 = 0.60;
/// The let-go: on contact, not on height. Full while his trunk's highest body is over DOWN_FULL m above his lowest body, none
/// under DOWN_NONE (lying: the trunk on the floor); and by time, gone from LET_GO_S to LET_GO_END_S after the blow. While down the
/// limbs keep TONE_LYING of the protect (limp with tone: they settle, they are not held up).
pub const DOWN_FULL: f32 = 0.42;
pub const DOWN_NONE: f32 = 0.24;
pub const LET_GO_S: f32 = 1.2;
pub const LET_GO_END_S: f32 = 2.0;
/// the reflexes' frequencies (Hz) and damping ratio
pub const ARM_HZ: f32 = 6.0;
pub const LEG_HZ: f32 = 5.0;
pub const TRUNK_HZ: f32 = 3.0;
pub const ZETA: f32 = 1.0;
/// the legs' share by the trunk's tilt (the cosine of its angle from upright) after GIVE_S: all of it from LEGS_UP, none under LEGS_FLAT
pub const LEGS_UP: f32 = 0.6;
pub const LEGS_FLAT: f32 = 0.3;
/// the elbows' bend (deg): windmilling, reaching
pub const ELBOW_CATCH_DEG: f32 = 75.0;
pub const ELBOW_REACH_DEG: f32 = 30.0;
pub const ELBOW_GUARD_DEG: f32 = 100.0;
/// lying, the arms' settle onto the floor (a share of full strength)
pub const LYING_ARM_TONE: f32 = 0.3;
/// round 35: lying, the arms settle beside him this far out (was 0.4: arms splayed wide, the scarecrow on the floor)
/// (0.15 tried: a doorway walker #3204 then slid 0.5 m further after the try than without; kept at round 34's)
pub const LYING_ARM_OUT: f32 = 0.4;
/// round 35: the catch's share a fast fall takes away (tipping 1 at 2.5 m/s level: the catch at 1 - this)
pub const CATCH_TIP_CUT: f32 = 0.85;
/// round 35: the asymmetric catch (the leading arm low, the trailing one up at the face), CATCH_TIP_CUT and the guard across the
/// chest. Off: in a doorway they threw a walker struck from behind 0.4-0.6 m further than the reflexes alone (#5740, #3204: the
/// frame decides; round 31's bar), and the hands' widest spread did not move (p50 0.88 -> 0.89 m). The lying arms near his sides are kept
pub const NEW_CATCH: bool = false;
static ARMS_OLD: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Round 34's arms (the symmetric out-flung catch, the splayed lying arms) for this process: the A/B test only.
pub fn set_old_arms(old: bool) {
    ARMS_OLD.store(old, core::sync::atomic::Ordering::Relaxed);
}
pub(crate) fn old_arms() -> bool {
    ARMS_OLD.load(core::sync::atomic::Ordering::Relaxed)
}

/// Round 25: lying (the bodies' span under 0.2 of standing's), from LYING_SETTLE_FROM_S after the blow, the limbs settle toward the
/// get-up clip's first frame for his side (phys.rs; the engine's own lying pose) at this share of full tone, ramped over
/// LYING_SETTLE_RAMP_S: no arm left pointing up or curled over the head (round 24's #3164, #3166), no frozen pose.
pub const LYING_SETTLE: f32 = 0.25;
pub const LYING_SETTLE_FROM_S: f32 = 0.5;
pub const LYING_SETTLE_RAMP_S: f32 = 0.8;

/// What the reflexes did this substep, for the gauntlet's look inside (not state).
#[derive(Clone, Copy, Debug, Default)]
pub struct Phase {
    pub catch: f32,
    pub protect: f32,
    pub on: f32,
    /// round 39: the buckle (the legs folding as the trunk passes BUCKLE_FROM_DEG)
    pub buckle: f32,
}

/// The reflexes' torques (N m, world axes) per body `secs` after the blow, from the bodies `now`; `head0` the standing pose's
/// head height over its lowest body (m, at his scale; the trunk's contact test scales with it).
pub fn torques(def: &RagdollDef, rig: &Rig, secs: f32, now: &Now, head0: f32) -> (Vec<V>, Phase) {
    let n = def.bodies.len();
    let mut out = vec![[0.0f32; 3]; n];
    let mut ph = Phase::default();
    let low = now.pos.iter().map(|p| p[2]).fold(f32::INFINITY, f32::min);
    // contact: the trunk's highest body (pelvis, spine, neck) over the lowest body; lying when it is near the floor
    let scale = head0 / 1.55;
    let trunk_h = rig.trunk.iter().chain(std::iter::once(&rig.pelvis)).map(|&b| now.pos[b][2]).fold(f32::NEG_INFINITY, f32::max) - low;
    let up_share = smooth(DOWN_NONE * scale, DOWN_FULL * scale, trunk_h);
    let time = 1.0 - smooth(LET_GO_S, LET_GO_END_S, secs);
    let on = up_share * time;
    ph.on = on;
    if time <= 0.0 {
        return (out, ph);
    }
    // the fall's direction: the centre's level velocity, else the trunk's lean
    let (mut kg, mut v) = (0.0f32, [0.0f32; 3]);
    for (d, b) in def.bodies.iter().zip(now.vel) {
        kg += d.mass as f32;
        v = add(v, mul(*b, d.mass as f32));
    }
    let v = mul(v, 1.0 / kg.max(1e-3));
    let lean = sub(now.pos[rig.head], now.pos[rig.pelvis]);
    let vh = [v[0], v[1], 0.0];
    let fall = if len(vh) > 0.3 { unit(vh) } else { unit([lean[0], lean[1], 0.0]) };
    let z = [0.0, 0.0, 1.0];
    // the trunk's frame: up (pelvis to head), right (left thigh to right), forward
    let Some(up) = unit(lean) else { return (out, ph) };
    let r0 = sub(now.pos[rig.legs[1][0]], now.pos[rig.legs[0][0]]);
    let Some(right) = unit(sub(r0, mul(up, dot(r0, up)))) else { return (out, ph) };
    let fwd = cross(up, right);
    let Some(f) = fall else { return (out, ph) };
    let fb = dot(f, fwd); // +1 falling forward, -1 falling backward
    let fr = dot(f, right);
    // a fast fall (the trunk already tipping) brings the reach forward in time
    let tipping = smooth(0.0, 2.5, len(vh));
    // (round 35: a fast throw has no time for the out-flung catch: the arms go straight to the fall's reach and the head's guard,
    // not out to a T; was 1 - 0.5 x tipping)
    let catch = (1.0 - smooth(CATCH_S, CATCH_END_S, secs)) * on * (1.0 - if old_arms() || !NEW_CATCH { 0.5 } else { CATCH_TIP_CUT } * tipping) * (1.0 - 0.8 * smooth(0.2, 0.6, fb));
    let early = 0.04 * tipping + 0.04 * smooth(0.2, 0.6, fb);
    let prot = |lag: f32| smooth((PROTECT_FROM_S + lag - early).max(0.0), PROTECT_FULL_S + lag - 2.0 * early, secs);
    let protect = prot(0.0) * on;
    ph.catch = catch;
    ph.protect = protect;
    // aim body `b`'s axis `axis` (unit, world) along `want` (unit) at strength `s`, `hz`: the torque on b, its reaction on its parent
    let mut aim = |b: usize, axis: V, want: V, s: f32, hz: f32| {
        if s <= 0.0 {
            return;
        }
        let Some((p, ji)) = rig.parent[b] else { return };
        let c = dot(axis, want).clamp(-1.0, 1.0);
        let ax = cross(axis, want);
        let e = match unit(ax) {
            Some(u) => mul(u, dmath::acos(c)),
            None => [0.0; 3],
        };
        let w = 2.0 * core::f32::consts::PI * hz;
        let i = rig.inertia[ji];
        let rel = sub(now.angvel[b], now.angvel[p]);
        let mut t = sub(mul(e, s * i * w * w), mul(rel, s * 2.0 * ZETA * w * i));
        let l = len(t);
        let cap = s * rig.cap[ji];
        if l > cap {
            t = mul(t, cap / l);
        }
        out[b] = add(out[b], t);
        out[p] = sub(out[p], t);
    };
    let axis_of = |a: usize, b: usize| unit(sub(now.pos[b], now.pos[a]));
    let blend = |a: V, b: V, t: f32| unit(add(mul(a, 1.0 - t), mul(b, t)));
    // `a` turned toward `toward` (its part across a) by `deg`
    let bend = |a: V, toward: V, deg: f32| -> Option<V> {
        let p = unit(sub(toward, mul(a, dot(toward, a))))?;
        let (s, c) = dmath::sin_cos(deg * core::f32::consts::PI / 180.0);
        unit(add(mul(a, c), mul(p, s)))
    };
    let lying = 1.0 - up_share;
    // ---- the trunk: counter-lean against the fall while catching; a little curl while protecting
    let trunk_catch = unit(sub(z, mul(f, 0.40)));
    let trunk_prot = unit(add(up, mul(f, -0.15)));
    let mut chain = rig.trunk.clone();
    if let Some(nk) = rig.neck {
        chain.push(nk);
    }
    for (k, &b) in rig.trunk.iter().enumerate() {
        let next = chain.get(k + 1).copied().unwrap_or(rig.head);
        let (Some(ax), Some(tc), Some(tp)) = (axis_of(b, next), trunk_catch, trunk_prot) else { continue };
        let total = catch + protect;
        if total > 0.0 {
            if let Some(want) = blend(tc, tp, protect / total) {
                aim(b, ax, want, total.min(1.0), TRUNK_HZ);
            }
        }
    }
    // ---- the head: away from the floor (chin to chest falling back; falling forward the face lifts and turns aside, toward the
    // trailing arm's side: the cheek, not the face, if it comes to that)
    let lead = if fr > 0.05 { 1 } else if fr < -0.05 { 0 } else { 1 };
    let aside = if lead == 1 { mul(right, -1.0) } else { right };
    if let Some(nk) = rig.neck {
        let side = 0.55 * fb.max(0.0);
        if let (Some(ax), Some(want)) = (axis_of(nk, rig.head), unit(add(sub(up, mul(f, 0.7)), mul(aside, side)))) {
            aim(nk, ax, want, (catch + protect + 0.3 * lying * time).min(1.0), ARM_HZ);
        }
    }
    // ---- the arms: asymmetric and bent at the elbow. The leading arm (the fall's side) windmills briefly and reaches first; the
    // trailing one swings higher and reaches TRAIL_S later, nearer the midline. The reach is for the floor where he is falling:
    // ahead falling forward, back and down falling backward, out to the side falling sideways. Lying, limp with a little tone.
    let front = add(fwd, mul(up, 0.5));
    for (si, arm) in rig.arms.iter().enumerate() {
        let out_side = if si == 0 { mul(right, -1.0) } else { right };
        let leading = si == lead;
        let p_arm = prot(if leading { 0.0 } else { TRAIL_S }) * on;
        let c_arm = catch * if leading { 0.8 } else { 1.0 };
        // catch (round 35: asymmetric, not a T): the leading arm reaches low toward the floor he is falling to, the trailing one
        // comes up in front of the face (the forearm across it, the elbow bent: the guard)
        let lift = if leading { 0.05 } else { 0.45 };
        let w_catch = if old_arms() || !NEW_CATCH {
            unit(add(add(mul(out_side, 0.7), mul(f, -0.5)), mul(z, lift)))
        } else if leading { unit(add(add(mul(out_side, 0.35), mul(f, 0.6)), mul(z, -0.45))) } else { unit(add(add(mul(out_side, 0.15), mul(fwd, 0.6)), mul(z, 0.55))) };
        // protect: the floor in the fall's direction; the leading arm wide of the shoulder, the trailing one nearer the midline
        let wide = if leading { 0.35 } else { 0.05 };
        // falling forward both hands go out ahead of the head (the break-fall); falling back or sideways the leading hand goes
        // back (or out) and down for the floor and the trailing arm guards, bent across in front of the chest
        let ahead = smooth(-0.2, 0.5, fb);
        let guard = (1.0 - ahead) * if leading { 0.0 } else { 1.0 };
        let w_floor = unit(add(add(mul(f, 0.6 + 0.4 * ahead), mul(z, -(0.85 - 0.5 * ahead))), mul(out_side, wide)));
        // (level, against the fall: the trunk's forward points at the sky once he is on his back)
        // (round 35: across the chest toward the other shoulder and up, the forearm bent over the face: was out in front of him,
        // which with the leading arm's reach read as both arms flung out level)
        let w_guard = if old_arms() || !NEW_CATCH { unit(add(add(mul(f, -0.6), mul(out_side, 0.35)), mul(z, -0.2))) } else { unit(add(add(mul(f, -0.35), mul(out_side, -0.45)), mul(z, 0.45))) };
        let w_reach = match (w_floor, w_guard) {
            (Some(a), Some(b)) => blend(a, b, guard),
            _ => w_floor,
        };
        let (Some(ax_u), Some(ax_f)) = (axis_of(arm[0], arm[1]), axis_of(arm[1], arm[2])) else { continue };
        let total = c_arm + p_arm;
        let tone = LYING_ARM_TONE * lying * time;
        // lying, the arm settles onto the floor beside him (a guard or a reach left up in the air drops within ~0.3 s)
        if tone > 0.0 {
            if let (Some(w), Some(ax_u)) = (unit(add(mul(z, -1.0), mul(out_side, if old_arms() { 0.4 } else { LYING_ARM_OUT }))), axis_of(arm[0], arm[1])) {
                aim(arm[0], ax_u, w, tone, ARM_HZ);
            }
        }
        if total <= 0.0 && tone <= 0.0 {
            continue;
        }
        let t = if total > 0.0 { p_arm / total } else { 1.0 };
        if let (Some(a), Some(b)) = (w_catch, w_reach) {
            if let Some(uw) = blend(a, b, t) {
                aim(arm[0], ax_u, uw, total.min(1.0), ARM_HZ);
                // the forearm from the upper arm as it is now, bent toward the front (the elbow's own way)
                let c_deg = if old_arms() || !NEW_CATCH { ELBOW_CATCH_DEG } else if leading { ELBOW_REACH_DEG } else { ELBOW_GUARD_DEG };
                let deg = c_deg * (1.0 - t) + (ELBOW_REACH_DEG * (1.0 - guard) + ELBOW_GUARD_DEG * guard) * t;
                if let Some(fw) = bend(ax_u, front, deg) {
                    aim(arm[1], ax_f, fw, total.min(1.0), ARM_HZ);
                }
            }
        }
    }
    // ---- the legs. From the blow both knees give (the support leg failing: no plank about the heels) and the hips flex. The leg on
    // the fall's side steps toward it (lift, then plant: the step happens even when it cannot save him and collapses under him);
    // the other leg takes a second step while he is still up. Protecting, both fold (sit into a backward fall, kneel into a forward
    // one). After GIVE_S the legs let go as the trunk goes flat (folded legs on a man lying on his back are feet in the air).
    let step_leg = if fr > 0.05 { 1 } else if fr < -0.05 { 0 } else { 1 };
    let rad = core::f32::consts::PI / 180.0;
    let legs_on = (1.0 - smooth(GIVE_S - 0.1, GIVE_S, secs)).max(smooth(LEGS_FLAT, LEGS_UP, up[2])) * time * (1.0 - lying);
    let still_up = smooth(0.55, 0.8, up[2]);
    // the give: a couple at each knee (the calf back, the thigh forward) and hip (the thigh forward, the pelvis back), not a spring
    // to an angle: the support leg lets go and his weight bends it (a spring to a set of angles is a stiff shape: the mannequin)
    let give = (1.0 - smooth(GIVE_S - 0.15, GIVE_S + 0.1, secs)) * legs_on;
    let mut gives = [0.0f32; 2];
    // round 39 (the planks): once the trunk passes BUCKLE_FROM_DEG a step cannot save him; the step's straight planted leg was the
    // board he toppled about (the push's stream: one knee 8 deg until 0.3 s). Past it the step gives way to the fold: both knees and
    // hips buckle as the trunk goes, full by BUCKLE_FULL_DEG, so he goes down as a man folding, onto the arm that reaches
    let buckle = if old_arms() || BUCKLE_OFF.load(core::sync::atomic::Ordering::Relaxed) { 0.0 } else { 1.0 - smooth(BUCKLE_FULL_COS, BUCKLE_FROM_COS, up[2]) };
    ph.buckle = buckle;
    for (li, leg) in rig.legs.iter().enumerate() {
        let (Some(ax_t), Some(ax_c)) = (axis_of(leg[0], leg[1]), axis_of(leg[1], leg[2])) else { continue };
        // the step's weight and the knee it wants: lifting, then planting
        let (s_from, s_lift, s_end) = if li == step_leg { (0.0, STEP_LIFT_S, STEP_END_S) } else { (STEP2_FROM_S, STEP2_FROM_S + 0.14, STEP2_END_S) };
        let stepping = smooth(s_from, s_from + 0.04, secs) * (1.0 - smooth(s_end - 0.06, s_end, secs)) * if li == step_leg { 1.0 } else { still_up } * legs_on * (1.0 - buckle);
        let lifting = 1.0 - smooth(s_lift - 0.04, s_lift + 0.04, secs);
        gives[li] = give * (1.0 - stepping);
        // the fold while protecting (sit into a backward fall, kneel into a forward one), softer than the step
        // (falling back he sits down into it: sooner and deeper)
        let back = smooth(0.2, 0.6, -fb);
        let fold = (protect * legs_on * (FOLD_SHARE + 0.35 * back) * smooth(0.2 - 0.12 * back, 0.35 - 0.15 * back, secs)).max(BUCKLE_SHARE * buckle * legs_on);
        let total = stepping.max(fold);
        if total <= 0.0 {
            continue;
        }
        let tw = stepping / total;
        let (hs, hc) = dmath::sin_cos((35.0 - 15.0 * fb + 15.0 * back) * rad);
        let thigh_fold = unit(add(mul(up, -hc), mul(fwd, hs)));
        // the step: the thigh swung toward the fall (and up while lifting), the knee bent while lifting, nearly straight to plant
        let reach = if lifting > 0.5 { 0.7 } else { 0.55 };
        let thigh_step = unit(add(add(mul(z, -1.0), mul(f, reach)), mul(fwd, 0.15 * lifting)));
        if let (Some(a), Some(b)) = (thigh_fold, thigh_step) {
            if let Some(want) = blend(a, b, tw) {
                aim(leg[0], ax_t, want, total.min(1.0), LEG_HZ);
            }
        }
        // the knee: the calf from the thigh as it is now, folded back by the knee's angle
        let kdeg = (60.0 - 8.0 * fb + 15.0 * back) * (1.0 - tw) + tw * (12.0 + 33.0 * lifting * (1.0 - 0.7 * fb.max(0.0)));
        // (softer while stepping: the knee's couple reacts on the thigh, and at full strength it kicked the swinging leg up to the hip)
        if let Some(want) = bend(ax_t, mul(fwd, -1.0), kdeg) {
            aim(leg[1], ax_c, want, total.min(1.0) * (1.0 - STEP_KNEE_SOFT * tw), LEG_HZ);
        }
    }
    // round 40: the buckle braked. The fold let the knees and hips go at the fold's spring, and the trunk dropped on the folded legs
    // (the head landed at 2.3 m/s at the median against 1.3). Under his weight a man's knees and hips give as dampers: each joint's
    // folding speed is resisted at BUCKLE_BRAKE_ZETA of critical at LEG_HZ, on top of the fold, while the buckle runs
    if buckle > 0.0 && BUCKLE_BRAKE_ZETA > 0.0 {
        // (aim at the axis as it is: no spring, only its damper, at BUCKLE_BRAKE_ZETA times the drive's strength and torque cap)
        for leg in rig.legs.iter() {
            for k in 0..2 {
                if let Some(ax) = axis_of(leg[k], leg[k + 1]) {
                    aim(leg[k], ax, ax, buckle * legs_on * BUCKLE_BRAKE_ZETA, LEG_HZ);
                }
            }
        }
    }
    // round 26: a foot thrown up off the floor (the step's or the fold's swing carried past, or a backward fall's legs flying) is
    // brought back down toward the floor ahead of him in the fall's direction: the hip driven down, the knee nearly straight, from
    // FOOT_UP_FROM_M over the lowest body to full at FOOT_UP_FULL_M (the round-18 bar is 0.40 m)
    for leg in rig.legs.iter() {
        let rise = (now.pos[leg[2]][2] - low) / scale.max(0.1);
        let wdn = smooth(FOOT_UP_FROM_M, FOOT_UP_FULL_M, rise) * time;
        if wdn <= 0.0 {
            continue;
        }
        if let (Some(ax_t), Some(ax_c), Some(want)) = (axis_of(leg[0], leg[1]), axis_of(leg[1], leg[2]), unit(add(mul(z, -1.0), mul(f, 0.3)))) {
            aim(leg[0], ax_t, want, wdn, LEG_HZ);
            if let Some(k) = bend(ax_t, mul(fwd, -1.0), 15.0) {
                aim(leg[1], ax_c, k, wdn, LEG_HZ);
            }
        }
    }
    // lying, the knees ease straight and the hips into the trunk's line (limp with tone: folded knees on a man face down are shins
    // in the air, a hip held by its friction a leg in the air)
    let ease = LYING_KNEE_TONE * lying * time;
    if ease > 0.0 {
        for leg in rig.legs.iter() {
            if let (Some(ax_t), Some(ax_c)) = (axis_of(leg[0], leg[1]), axis_of(leg[1], leg[2])) {
                if let Some(want) = bend(ax_t, mul(fwd, -1.0), 10.0) {
                    aim(leg[1], ax_c, want, ease, LEG_HZ);
                }
                // and the hips toward the trunk's line (a leg left up in the air comes down)
                aim(leg[0], ax_t, mul(up, -1.0), ease, LEG_HZ);
            }
        }
    }
    let half = 0.5 * rig.kg;
    for (li, leg) in rig.legs.iter().enumerate() {
        let g = gives[li];
        if g <= 0.0 {
            continue;
        }
        let (tk, th) = (g * GIVE_KNEE_NM_PER_KG * half, g * GIVE_HIP_NM_PER_KG * half);
        out[leg[1]] = sub(out[leg[1]], mul(right, tk));
        out[leg[0]] = add(out[leg[0]], mul(right, tk + th));
        out[rig.pelvis] = sub(out[rig.pelvis], mul(right, th));
    }
    (out, ph)
}

// ------------------------------------------------------------------------------------------------ lying (round 35)

/// Round 35 (ragdoll.md "Round 35"): a knocked-down man lying is a live man, not a statue. Nothing in the sim pins a lying body
/// (150 N m about the knee's hinge lifts the foot 0.45 m in 0.25 s); round 34's stir moved nothing because nothing drove him there:
/// once lying (the span under 0.2 of standing's, LYING_SETTLE_FROM_S after the blow) phys.rs ran only the weak settle toward the
/// get-up's first frame. Now, on top of it, from LIFE_FROM_S after the blow until the get-up's lay-in: off an awkward heap he
/// rolls flat (to his back or front, whichever is nearer), then draws a knee (the leg already more bent), brings that side's arm
/// in under the shoulder to push, and lifts his head from the floor (chin to chest on his back, the face up off it face down),
/// each eased in over LIFE_RAMP_S; it fades over the last LIFE_FADE_S before the lay-in takes him into the clip's first frame.
pub const LIFE_FROM_S: f32 = 0.75;
static LIFE_OFF: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// The lying layer and the corpse's settle off (or back on) for this process: A/B tests only (they run under the active gate).
pub fn set_life(on: bool) {
    LIFE_OFF.store(!on, core::sync::atomic::Ordering::Relaxed);
}
pub fn life() -> bool {
    active() && !LIFE_OFF.load(core::sync::atomic::Ordering::Relaxed)
}
pub const LIFE_RAMP_S: f32 = 0.2;
pub const LIFE_FADE_S: f32 = 0.25;
/// the roll's torque about the trunk's long axis (N m per kg of the body, at full strength) while he lies on his side
pub const LIFE_ROLL_NM_PER_KG: f32 = 1.6;
/// lying on his side: the hips' left-right axis this far toward the vertical (its z share)
pub const LIFE_SIDE: f32 = 0.55;
pub const LIFE_KNEE_DEG: f32 = 85.0;
pub const LIFE_HIP_DEG: f32 = 50.0;
pub const LIFE_LEG: f32 = 1.0;
pub const LIFE_ARM: f32 = 0.9;
pub const LIFE_HEAD: f32 = 1.0;
/// round 38, the stir: the legs' cycle (Hz: one draw and slide in 2 s), the other leg's share of a full draw, the knee's bend lying
/// long (deg), the head's lift-and-sink cycle (Hz) and its turn to the side (the share of his left-right axis in its aim)
pub const LIFE_STIR_HZ: f32 = 0.5;
pub const LIFE_OTHER_LEG: f32 = 0.7;
pub const LIFE_KNEE_MIN_DEG: f32 = 15.0;
pub const LIFE_LOOK_HZ: f32 = 0.6;
pub const LIFE_LOOK: f32 = 0.6;

/// aim body `b`'s axis along `want` at strength `s`, `hz` (the reflexes' PD, capped by the joint's strength): into `out`
fn aim_into(out: &mut [V], rig: &Rig, now: &Now, b: usize, axis: V, want: V, s: f32, hz: f32) {
    if s <= 0.0 {
        return;
    }
    let Some((p, ji)) = rig.parent[b] else { return };
    let c = dot(axis, want).clamp(-1.0, 1.0);
    let e = match unit(cross(axis, want)) {
        Some(u) => mul(u, dmath::acos(c)),
        None => [0.0; 3],
    };
    let w = 2.0 * core::f32::consts::PI * hz;
    let i = rig.inertia[ji];
    let rel = sub(now.angvel[b], now.angvel[p]);
    let mut t = sub(mul(e, s * i * w * w), mul(rel, s * 2.0 * ZETA * w * i));
    let l = len(t);
    let cap = s * rig.cap[ji];
    if l > cap {
        t = mul(t, cap / l);
    }
    out[b] = add(out[b], t);
    out[p] = sub(out[p], t);
}

/// What the lying layer did (for the tests' look inside; not state).
#[derive(Clone, Copy, Debug, Default)]
pub struct Life {
    pub roll: f32,
    pub on: f32,
    /// the leg drawn (0 left, 1 right)
    pub leg: usize,
}

/// The lying man's torques (N m, world axes), `secs` after the blow, `left` seconds before the lay-in begins (phys.rs).
pub fn lying_life(rig: &Rig, secs: f32, left: f32, now: &Now) -> (Vec<V>, Life) {
    let n = now.pos.len();
    let mut out = vec![[0.0f32; 3]; n];
    let mut life = Life::default();
    let on = smooth(LIFE_FROM_S, LIFE_FROM_S + LIFE_RAMP_S, secs) * smooth(0.0, LIFE_FADE_S, left);
    life.on = on;
    if on <= 0.0 {
        return (out, life);
    }
    let z = [0.0, 0.0, 1.0];
    let axis_of = |a: usize, b: usize| unit(sub(now.pos[b], now.pos[a]));
    let Some(up) = axis_of(rig.pelvis, rig.head) else { return (out, life) };
    let r0 = sub(now.pos[rig.legs[1][0]], now.pos[rig.legs[0][0]]);
    let Some(right) = unit(sub(r0, mul(up, dot(r0, up)))) else { return (out, life) };
    // the belly's way: up on his back, down face down
    let fwd = cross(up, right);
    // ---- the roll: on his side (the hips' axis near vertical) he rolls the nearer way flat (the belly's way toward the sky or the floor)
    let side = right[2].abs();
    let roll = smooth(LIFE_SIDE - 0.15, LIFE_SIDE + 0.15, side) * on;
    life.roll = roll;
    if roll > 0.0 {
        // turning about `up` takes `right` toward level: the sign that lowers right's high end
        let sgn = if right[2] > 0.0 { 1.0 } else { -1.0 };
        let t = mul(up, sgn * roll * LIFE_ROLL_NM_PER_KG * rig.kg * 0.5);
        out[rig.pelvis] = add(out[rig.pelvis], t);
        for &b in &rig.trunk {
            out[b] = add(out[b], mul(t, 1.0 / rig.trunk.len().max(1) as f32));
        }
    }
    let flat = 1.0 - smooth(LIFE_SIDE - 0.15, LIFE_SIDE + 0.15, side);
    let rad = core::f32::consts::PI / 180.0;
    let back = fwd[2] > 0.0;
    // ---- the knee: the leg already more bent draws up (thigh from the trunk's line toward the belly's way, the calf folded back)
    let bent = |l: &[usize; 3]| match (axis_of(l[0], l[1]), axis_of(l[1], l[2])) {
        (Some(a), Some(b)) => dot(a, b),
        _ => 1.0,
    };
    let leg = if bent(&rig.legs[0]) < bent(&rig.legs[1]) { 0 } else { 1 };
    life.leg = leg;
    // round 38: the stir. Rounds 35-37 drove each limb to one fixed aim: one knee draw and one head lift in the first half second,
    // then the same pose to the lay-in (batch-1126-0853's stream: a statue from 1.5 s). Now the aims move all the time he lies:
    // the legs take turns drawing up and sliding down (LIFE_STIR_HZ), the arm on the drawn leg's side comes in to push as that
    // leg draws and the other goes up toward his head as it slides, the head lifts and sinks and turns to look (LIFE_LOOK_HZ).
    // Each is a function of the time since the blow and the bodies now (no state): every game draws the stream.
    let u = (secs - LIFE_FROM_S).max(0.0);
    let tau = 2.0 * core::f32::consts::PI;
    let wave = |hz: f32, lag: f32| 0.5 - 0.5 * dmath::cos(tau * hz * (u - lag).max(0.0));
    // (0 lying long, 1 fully drawn: the first leg from the start, the other half a cycle behind it)
    let draw = [wave(LIFE_STIR_HZ, 0.0), wave(LIFE_STIR_HZ, 0.5 / LIFE_STIR_HZ)];
    let s_leg = LIFE_LEG * on * smooth(LIFE_FROM_S + 0.1, LIFE_FROM_S + 0.1 + LIFE_RAMP_S, secs);
    for (k, l) in [rig.legs[leg], rig.legs[1 - leg]].iter().enumerate() {
        let (Some(ax_t), Some(ax_c)) = (axis_of(l[0], l[1]), axis_of(l[1], l[2])) else { continue };
        let amt = draw[k] * if k == 0 { 1.0 } else { LIFE_OTHER_LEG };
        let (hs, hc) = dmath::sin_cos(LIFE_HIP_DEG * amt * rad);
        let Some(want) = unit(add(mul(up, -hc), mul(fwd, hs))) else { continue };
        aim_into(&mut out, rig, now, l[0], ax_t, want, s_leg, LEG_HZ);
        // the knee folds the calf back from the thigh's wanted line (the foot slides up toward the seat), straight as it lies long
        if let Some(p) = unit(sub(mul(fwd, -1.0), mul(want, dot(mul(fwd, -1.0), want)))) {
            let (ks, kc) = dmath::sin_cos((LIFE_KNEE_MIN_DEG + (LIFE_KNEE_DEG - LIFE_KNEE_MIN_DEG) * amt) * rad);
            if let Some(cw) = unit(add(mul(want, kc), mul(p, ks))) {
                aim_into(&mut out, rig, now, l[1], ax_c, cw, s_leg, LEG_HZ);
            }
        }
    }
    // ---- the arms: the one on the drawn leg's side comes in under the shoulder to push while that leg draws (the upper arm along his
    // side toward his hip and a little to the floor, the elbow bent); the other rests along his side and, as the first leg slides
    // down, comes up toward his head (a hand to the face, dazed)
    let s_arm = LIFE_ARM * on * flat * smooth(LIFE_FROM_S + 0.25, LIFE_FROM_S + 0.25 + LIFE_RAMP_S, secs);
    // (the floor's way from his trunk: the belly's way face down, his back's on his back)
    let floor = if back { mul(fwd, -1.0) } else { fwd };
    for (si, arm) in rig.arms.iter().enumerate() {
        let out_side = if si == 0 { mul(right, -1.0) } else { right };
        let (Some(ax_u), Some(ax_f)) = (axis_of(arm[0], arm[1]), axis_of(arm[1], arm[2])) else { continue };
        let push = si == leg;
        let rest = unit(add(add(mul(up, -0.9), mul(out_side, 0.3)), mul(floor, 0.2)));
        let (want, fore, s) = if push {
            let w = unit(add(add(mul(up, -0.55), mul(floor, 0.55)), mul(out_side, 0.45)));
            (w, 0.4, s_arm * (0.35 + 0.65 * draw[0]))
        } else {
            // up toward the head: the upper arm along his trunk toward his head and away from the floor
            let k = draw[1];
            let w = rest.and_then(|r| unit(add(mul(r, 1.0 - k), mul(add(add(mul(up, 0.45), mul(floor, -0.8)), mul(out_side, 0.25)), k))));
            (w, 0.0, s_arm * (0.3 + 0.5 * k))
        };
        if let Some(w) = want {
            aim_into(&mut out, rig, now, arm[0], ax_u, w, s, ARM_HZ);
            // the forearm bent up off the upper arm toward the head and the floor (the hand under the shoulder, or at the face)
            if let Some(fw) = unit(add(mul(w, 0.25), add(mul(up, 0.75), mul(floor, fore)))) {
                aim_into(&mut out, rig, now, arm[1], ax_f, fw, s, ARM_HZ);
            }
        }
    }
    // ---- the head lifts from the floor (chin to chest on his back, the face up off it face down), sinks back a little and lifts
    // again, and turns to one side and the other as he looks about
    let s_head = LIFE_HEAD * on * flat * smooth(LIFE_FROM_S + 0.35, LIFE_FROM_S + 0.35 + LIFE_RAMP_S, secs);
    if let Some(nk) = rig.neck {
        let lift = 0.9 * (1.0 - 0.6 * wave(LIFE_LOOK_HZ, 0.6));
        let look = LIFE_LOOK * dmath::sin(tau * LIFE_LOOK_HZ * 0.5 * (u - 0.35).max(0.0));
        if let (Some(ax), Some(want)) = (axis_of(nk, rig.head), unit(add(add(up, mul(z, lift)), mul(right, look)))) {
            aim_into(&mut out, rig, now, nk, ax, want, s_head, ARM_HZ);
        }
    }
    (out, life)
}

/// Round 35: a corpse lying in a heap (face down on his knees, the seat up: round 32's reviewer's "frozen kneeling") settles flat: the
/// hips and knees let go into the trunk's line at CORPSE_SETTLE of a joint's strength while the seat is up, and the rest rule waits.
/// Round 36 (tests/ragdoll_corpse.rs, 48 kills on the inn's floor, 6 s each): at 0.45 heaps 6 -> 4 and the pelvis stayed 0.39-0.50 m
/// up; at 0.9 heaps 6 -> 3 and the left ones' pelvis 0.08-0.26 m (was 0.47-0.51)
pub const CORPSE_SETTLE: f32 = 0.9;
/// the heap: the pelvis this far over the lowest of the head and the upper trunk (m, at his scale), the trunk itself low
pub const HEAP_RISE_M: f32 = 0.16;
pub const CORPSE_SETTLE_MAX_S: f32 = 4.0;
/// Round 39: the corpse's settle has its own gate (`--ragdoll-corpse-settle 1`; default: on with the active layer, as before). Built to
/// be default ON, but on by default 9 of the rest gauntlet's corpses never sleep in 8 s (ragdoll_gauntlet.rs), so not yet (it rode the active layer's `--ragdoll-active`, so main's corpses still
/// knelt with the seat 30.9 units up on every screen: round 38's sim-ragdoll-kept). The server's `--ragdoll-corpse-settle 0` turns it
/// off for this process (an emergency switch; a sim with it off is a different sim: its hashes are not the server's).
pub const CORPSE_SETTLE_ON: bool = false;
static SETTLE_FORCE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
pub fn set_corpse_settle(on: bool) {
    SETTLE_FORCE.store(if on { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
}
/// the corpse's settle runs: its gate (default CORPSE_SETTLE_ON), and not turned off with the lying layer for an A/B test
pub fn settle_on() -> bool {
    let on = match SETTLE_FORCE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => CORPSE_SETTLE_ON || active(),
    };
    on && !LIFE_OFF.load(core::sync::atomic::Ordering::Relaxed)
}
/// round 38: a corpse whose pelvis is this far over his lowest point (m, at his scale) is not down yet (kneeling, sitting)
pub const SEAT_UP_M: f32 = 0.12;
/// round 39: the settle lets go only while neither the seat nor the head climbs faster than this (m/s)
pub const SETTLE_RISE_STOP: f32 = 0.05;

/// Is this body a heap (the seat up over a trunk that is down)? `scale` the actor's.
pub fn heap(rig: &Rig, pos: &[[f32; 3]], scale: f32) -> bool {
    let low = pos.iter().map(|p| p[2]).fold(f32::INFINITY, f32::min);
    let top = rig.trunk.last().copied().unwrap_or(rig.head);
    let trunk_low = pos[top][2].min(pos[rig.head][2]);
    // (round 38: or his seat still up at all: in game, batch-1126-0853, Embry knelt hunched over his thighs, the seat 0.44 m up and
    // the head over it, which the face-down rule missed, and the rest rule froze him so 1.6 s after the kill for the rest of the scene)
    (pos[rig.pelvis][2] - trunk_low > HEAP_RISE_M * scale && trunk_low - low < 0.35 * scale) || pos[rig.pelvis][2] - low > SEAT_UP_M * scale
}

/// The corpse's settle torques (the hips and knees eased into the trunk's line).
pub fn corpse_settle(rig: &Rig, now: &Now, s: f32) -> Vec<V> {
    let mut out = vec![[0.0f32; 3]; now.pos.len()];
    // (round 39: a dead man only lets go downward. Straightening the hips and knees of a man kneeling on the floor lifts him: the kill
    // scene's corpse went down, came back up to his knees and dived (review of 7ff1b8cd), and 14 of 48 inn kills' heads climbed 0.16-0.68 m
    // after coming down (tests/ragdoll_stream_life.rs). No torque while the seat or the head climbs faster than SETTLE_RISE_STOP)
    if now.vel[rig.pelvis][2] > SETTLE_RISE_STOP || now.vel[rig.head][2] > SETTLE_RISE_STOP {
        return out;
    }
    let axis_of = |a: usize, b: usize| unit(sub(now.pos[b], now.pos[a]));
    let Some(up) = axis_of(rig.pelvis, rig.head) else { return out };
    for leg in rig.legs.iter() {
        if let (Some(ax_t), Some(ax_c)) = (axis_of(leg[0], leg[1]), axis_of(leg[1], leg[2])) {
            aim_into(&mut out, rig, now, leg[0], ax_t, mul(up, -1.0), s, LEG_HZ * 0.6);
            aim_into(&mut out, rig, now, leg[1], ax_c, ax_t, s, LEG_HZ * 0.6);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blow_in_the_face_falls_at_the_old_threshold() {
        // facing +Y, pushed back (-Y), centre 1.0 m up: 1.4 m/s is at the edge
        assert!(!falls([0.0, -1.35], 1.0, 0.0, 1.0));
        assert!(falls([0.0, -1.45], 1.0, 0.0, 1.0));
        // from behind he steps into it a little further
        assert!(!falls([0.0, 1.5], 1.0, 0.0, 1.0));
        assert!(falls([0.0, 1.65], 1.0, 0.0, 1.0));
        // to the side, sooner
        assert!(falls([1.3, 0.0], 1.0, 0.0, 1.0));
        // walking into a blow from behind: half his own 1.3 m/s adds; walking against a blow takes nothing off
        assert!(falls(perturbed([0.0, 1.3], [0.0, 1.1]), 1.0, 0.0, 1.0));
        assert!(!falls(perturbed([0.0, 1.3], [0.0, 0.8]), 1.0, 0.0, 1.0));
        assert!(falls(perturbed([0.0, 1.3], [0.0, -1.45]), 1.0, 0.0, 1.0));
        assert!(!falls(perturbed([0.0, 1.3], [0.3, 0.0]), 1.0, 0.0, 1.0));
    }
}
