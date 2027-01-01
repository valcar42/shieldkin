//! Muscle tone: a knocked-down man is not limp from the first tick (ours, clean-room; docs/design/ragdoll.md "Blend and
//! sync", round 8). Measured on the gauntlet's warhammer case (#2320, 1.6 m/s at the chest): with every joint limp from
//! the blow, his knees and hips folded at once, his centre fell in near free fall (0.98 m to 0.16 m in 0.57 s) and he
//! read as a puppet with its strings cut: "snaps flat" (round 7's reviewers). A man struck braces: his joints hold the
//! pose he stood in, so he topples about his feet as one body and folds only as the tone goes.
//!
//! The model: every joint gets an angular spring-damper (a "muscle") toward its relative rotation in the race's standing
//! pose (the ragdoll's start, ragdoll.md "Start pose"), equal and opposite on its two bodies (momentum is untouched; only
//! internal torques). Each joint's stiffness is the lighter side's mass x TONE_ARM_M^2 at TONE_HZ, critically damped
//! (the same frequency for a hand as for a hip: stable at the substep for every joint), its torque capped at
//! TONE_NM_PER_KG x the body's mass. The whole is scaled by the tone `s`: s0 by the blow (a warhammer's 1.6 m/s keeps
//! all of it; a troll's 3.7 m/s little; a giant's club none), fading to 0 over TONE_FADE_S. The blow's size is read
//! back from the ragdoll's own time-down floor (`down_min`, the same function of the blow), so the state carries no new
//! field: the same state bytes, the same digest for a ragdoll with no tone (corpses, the engine's push).
//! Applied before each of the tick's substeps from the bodies' state in that substep's world; pure f32 with the
//! crate's deterministic math, in joint order.
use crate::ragdoll::RagdollDef;
use crate::state::Bone;

/// the muscles' frequency (Hz) and damping ratio
pub const TONE_HZ: f32 = 3.0;
pub const TONE_ZETA: f32 = 1.0;
/// the lever each joint's lighter side is taken to act at (m): its stiffness is m_side x TONE_ARM_M^2 x (2 pi f)^2
pub const TONE_ARM_M: f32 = 0.3;
/// the strongest a joint pulls (N m per kg of the whole body: 3 -> 240 N m on 80 kg, about a man's hip extensors)
pub const TONE_NM_PER_KG: f32 = 3.0;
/// how long the tone lasts after the blow (s): it fades linearly to nothing
pub const TONE_FADE_S: f32 = 0.8;
/// the tone at the blow by its change in the centre's speed dv (m/s): all of it up to TONE_FULL_DV, none from TONE_NONE_DV
pub const TONE_FULL_DV: f32 = 1.8;
pub const TONE_NONE_DV: f32 = 5.0;

/// The blow's dv as the time-down floor recorded it (phys::min_down_secs inverted; the floor's own clamp makes any
/// blow under 1.1 m/s read 1.1: a full tone either way).
pub fn dv_of_floor(down_min_ticks: u16) -> f32 {
    let secs = down_min_ticks as f32 * crate::sim::DT;
    ((secs - crate::phys::DOWN_BASE_S) / crate::phys::DOWN_PER_MS).max(0.0)
}

/// The tone `secs` after a blow of `dv`.
pub fn tone(dv: f32, secs: f32) -> f32 {
    let s0 = if dv <= TONE_FULL_DV { 1.0 } else { ((TONE_NONE_DV - dv) / (TONE_NONE_DV - TONE_FULL_DV)).clamp(0.0, 1.0) };
    s0 * (1.0 - secs / TONE_FADE_S).clamp(0.0, 1.0)
}

/// The share of the tone a body keeps by how upright it is: `tall` its bodies' height span over the standing pose's.
/// All of it from TONE_UP_FULL, none under TONE_UP_NONE (smoothstep between): a man braces while he is coming down,
/// not where he lies (a lying man struck again kept his tone and was pulled toward his standing shape: +10..500 J in
/// the gauntlet's "down" stance).
pub const TONE_UP_FULL: f32 = 0.7;
pub const TONE_UP_NONE: f32 = 0.4;

pub fn upright(tall: f32) -> f32 {
    let u = ((tall - TONE_UP_NONE) / (TONE_UP_FULL - TONE_UP_NONE)).clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

/// The get-up blend's length (s): the last GETUP_BLEND_S of the time-down floor, his joints drawn into the get-up clip's
/// first frame (ragdoll.rs `getup_poses`) at full tone, ramped in over GETUP_RAMP_S. He gets up no earlier than the floor
/// (phys.rs), so the blend is always done when the engine's clip starts; a man still rolling past the floor keeps it.
pub const GETUP_BLEND_S: f32 = 0.5;

/// The get-up lay-in (phys.rs `lay_in_getup`, round 5): in the blend's window, lying, his bodies are laid into the get-up
/// clip's first frame where the engine will lay it, along a smoothstep over GETUP_LAY_IN_S ending at the floor (and held after
/// it until he is up), so the stream ends on the clip's frame 0 (the engine's clip then starts with no jump on any screen).
/// ON since round 6: round 5's #5141 (a man lying in the laid frame 0 struck again: energy +5.2 J) was the clip's frame 0 lying
/// 8.8 deg past the ragdoll's own limits; it is now laid inside them with its pivots met (RagdollDef::within_limits), and not
/// through a wall or a table (phys.rs). Full sweep 10093 / 83 (off 10098 / 78; round 5's unclamped 10058 / 118). ragdoll.md
/// "Blend and sync, round 5" and "round 6".
pub const GETUP_LAY_IN: bool = true;
/// the lay-in only while his bodies lie within this height of each other (m, at scale 1): on the level, not across a
/// ledge, propped on a wall or half on a table
pub const GETUP_LAY_IN_LEVEL_M: f32 = 0.6;
/// ... and only where the ground under every laid body is the floor under his root within this (units): no table, step or drop
pub const GETUP_LAY_IN_STEP_U: f32 = 6.0;
/// The lay-in is the measured human's: a grown man or woman (the get-up alignment was measured at scale 1.03; a child of
/// 0.7 across a ledge was laid 0.8 m into it in the gauntlet).
pub fn lays_in(scale: f32) -> bool {
    GETUP_LAY_IN && (0.9..=1.35).contains(&scale)
}
/// the lay-in's length: from GETUP_LAY_IN_S before the floor to the floor, on a smoothstep
pub const GETUP_LAY_IN_S: f32 = 1.0;
pub const GETUP_RAMP_S: f32 = 0.2;

/// The get-up blend's tone `down_ticks` into a knock-down whose floor is `down_min` ticks (0: none, no floor no blend).
pub fn getup_tone(down_ticks: u64, down_min: u16) -> f32 {
    if !GETUP_BLEND || down_min == 0 {
        return 0.0;
    }
    let from = down_min as f32 * crate::sim::DT - GETUP_BLEND_S;
    let t = down_ticks as f32 * crate::sim::DT - from;
    // in over GETUP_RAMP_S, held to the floor + GETUP_HOLD_S, out over GETUP_RAMP_S: a pose he cannot reach (a limb on a
    // table's edge, a ledge) never keeps him moving, so the still rule always gets him up (a blend held for as long as he
    // was not still kept 407 of the gauntlet's 10176 down past 10 s)
    let end = GETUP_BLEND_S + GETUP_HOLD_S;
    if t <= 0.0 || t >= end + GETUP_RAMP_S {
        0.0
    } else if t > end {
        1.0 - (t - end) / GETUP_RAMP_S
    } else {
        (t / GETUP_RAMP_S).min(1.0)
    }
}

/// The get-up blend is ON (blend and sync round 2): the crawl that kept it off (the limbs' sweep against the floor's
/// friction moved a lying man 0.1-0.9 m; three "a stronger drag moves him less" group checks) is gone with the pelvis
/// held where it lies while the blend runs (phys.rs: its level speed and its turn about the vertical zeroed each
/// substep). Full gauntlet with it on: 10176 cases, 10106 pass, 0 group checks. Its poses are in Skeletons::digest.
pub const GETUP_BLEND: bool = true;

/// Round 19: the get-up waits until he is down. The blend and the lay-in were timed from the blow's floor alone (a light blow's
/// 1.5 s: the blend from 1.0 s, the lay-in from 0.5 s), so they caught a man still coming down (gauntlet #440: head 0.93 -> 0.68 m,
/// lean 60-68 deg at 0.9-1.1 s, and the blend's pull rolled him over backwards, feet 1.65 m up, centre up 2.9 m/s; #680's seat pop).
/// Measured with both off: #440 lies down by himself by 1.35 s (head 0.26 m, lean 88 deg). So the floor is pushed out, a tick at a
/// time, while he is not yet down ([`is_down`]), from the tone's end ([`TONE_FADE_S`]) to at most [`DOWN_WAIT_MAX_S`] after the blow:
/// the blend and the lay-in then start from a body lying on the floor, the engine's get-up from its back or its front (on_back,
/// decompiled) from there.
pub const GETUP_WAITS_DOWN: bool = true;
/// down: his head over his lowest body under this share of the standing pose's
pub const DOWN_HEAD_SHARE: f32 = 0.35;
/// ... and his centre's vertical speed under this (m/s)
pub const DOWN_SPEED: f32 = 0.3;
/// the floor is pushed out no later than this after the blow (s): a man propped sitting on a wall gets up as before
pub const DOWN_WAIT_MAX_S: f32 = 3.0;

/// He lies down: `head_share` his head's height over his lowest body over the standing pose's, `centre_vz` his centre's
/// vertical speed (m/s).
pub fn is_down(head_share: f32, centre_vz: f32) -> bool {
    head_share < DOWN_HEAD_SHARE && centre_vz.abs() < DOWN_SPEED
}

/// The floor (ticks) to keep `down_ticks` into a knock-down whose floor is `down_min`: pushed out so the get-up's lead-in
/// (the blend, or the lay-in where it applies: `lead_s`) starts no sooner than the next tick while he is not down.
pub fn waited_floor(down_ticks: u64, down_min: u16, lead_s: f32, down: bool, travelling: bool) -> u16 {
    let dt = crate::sim::DT;
    if !GETUP_WAITS_DOWN || down || down_min == 0 {
        return down_min;
    }
    let secs = down_ticks as f32 * dt;
    if secs < TONE_FADE_S || secs >= DOWN_WAIT_MAX_S {
        return down_min;
    }
    let lead = (lead_s / dt).ceil() as u64;
    // (round 40: once the get-up's lead-in has begun its own pull moves him, and a body the lay-in lifts reads as "not down": the floor
    // was pushed by the lead-in's own motion, 1.72 -> 2.94 -> 4.19 s on a man lying still since 0.8 s (ragdoll_blend). From there the
    // floor stands)
    if LIE_FROM_LANDING && down_ticks + lead >= down_min as u64 {
        return down_min;
    }
    let lie = if LIE_FROM_LANDING { (LIE_MIN_S / dt).ceil() as u64 } else { 0 };
    let want = down_ticks + 2 + lead + lie;
    // (round 39: each tick he is still coming down past an ordinary fall's FALL_REF_S is a tick added to his time down: the blow's floor
    // is counted from the landing, not the blow, for a man thrown far)
    let carried = if LIE_FROM_LANDING && travelling && secs > FALL_REF_S && down_ticks + lead < down_min as u64 { down_min as u64 + 1 } else { down_min as u64 };
    carried.max(want).min(u16::MAX as u64) as u16
}

/// Round 39: the time down is counted from the landing. A blow's floor (`down_min`, ragdoll_rules) was counted from the blow, so a man
/// thrown far (the troll's swipe: still coming down at 2.0 s of a 3.8 s floor, the lay-in from 2.8 s) had ~0.5 s of lying before the
/// lay-in, and the lying life (active.rs) no time to show (round 38's run). Now every tick he is not yet down past FALL_REF_S (an
/// ordinary knock-down's fall from standing to the floor: round 19's #440 lies down by itself at 1.35 s, most at 0.8-1.2 s) and still
/// travelling (his centre over TRAVEL_MPS: thrown, not propped against a wall, which waited_floor's own push already covers), before
/// the get-up's lead-in has begun (the blend's own pull moves him: it must not push his floor away), adds one
/// to the floor, so the floor's lying time is the same whether he fell where he stood or was thrown 3 m; and the get-up's lead-in (the
/// lay-in, or the blend) starts no sooner than LIE_MIN_S after he is down: a body that lands and at once glides into the get-up's first
/// frame reads as a bounce, not a man lying; 0.3 s is about the shortest stillness the reviewers read as "down" (round 34-38's sheets
/// at 15 fps: 4-5 frames). A short knock-down that is down by FALL_REF_S keeps its floor, at most LIE_MIN_S longer.
/// (default OFF this round: on, ragdoll_blend's get-up came 4.2 s after a 1.72 s floor and the gauntlet's #440 rose 0.6 m/s; to be
/// reconciled before it goes on)
pub const LIE_FROM_LANDING: bool = false;
pub const FALL_REF_S: f32 = 1.0;
pub const LIE_MIN_S: f32 = 0.3;
pub const TRAVEL_MPS: f32 = 0.6;

/// how long past the floor the get-up blend holds at full tone (s)
pub const GETUP_HOLD_S: f32 = 0.3;

/// Per joint (def.joints order): the standing pose's relative rotation (conj(q_a) q_b), and the spring and damper; the cap.
pub struct ToneDef {
    pub rel0: Vec<[f32; 4]>,
    pub k: Vec<f32>,
    pub c: Vec<f32>,
    pub cap: f32,
}

fn qmul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

fn conj(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

/// the rotation vector (axis x angle, radians) of unit quaternion q, the short way round
pub fn rotvec(q: [f32; 4]) -> [f32; 3] {
    let q = if q[3] < 0.0 { [-q[0], -q[1], -q[2], -q[3]] } else { q };
    let s = crate::dmath::sqrt(q[0] * q[0] + q[1] * q[1] + q[2] * q[2]);
    if s < 1e-6 {
        return [2.0 * q[0], 2.0 * q[1], 2.0 * q[2]];
    }
    let a = 2.0 * crate::dmath::atan2(s, q[3]);
    [q[0] / s * a, q[1] / s * a, q[2] / s * a]
}

/// The muscles of `def` toward its standing pose `stand` (the ragdoll's start bones: their relative rotations do not
/// depend on where or which way he stood).
pub fn tone_def(def: &RagdollDef, stand: &[Bone]) -> ToneDef {
    let n = def.bodies.len();
    let total: f32 = def.bodies.iter().map(|b| b.mass as f32).sum();
    let w = 2.0 * core::f32::consts::PI * TONE_HZ;
    let (mut rel0, mut k, mut c) = (vec![], vec![], vec![]);
    for (ji, j) in def.joints.iter().enumerate() {
        let (qa, qb) = (stand.get(j.a).map_or([0.0, 0.0, 0.0, 1.0], |b| b.rot), stand.get(j.b).map_or([0.0, 0.0, 0.0, 1.0], |b| b.rot));
        rel0.push(qmul(conj(qa), qb));
        // the side of the tree on j.b's end with joint ji cut (a walk over the other joints)
        let mut side = vec![false; n];
        let mut todo = vec![j.b];
        side[j.b] = true;
        while let Some(x) = todo.pop() {
            for (oi, o) in def.joints.iter().enumerate() {
                if oi == ji {
                    continue;
                }
                for (p, q) in [(o.a, o.b), (o.b, o.a)] {
                    if p == x && q < n && !side[q] {
                        side[q] = true;
                        todo.push(q);
                    }
                }
            }
        }
        let mb: f32 = def.bodies.iter().zip(&side).filter(|(_, s)| **s).map(|(b, _)| b.mass as f32).sum();
        // the lighter side's own inertia about the joint (its bodies' centres about the pivot, the light side's bone
        // origin at the joint, plus each body's own): the spring then turns that side at TONE_HZ whatever it is, a
        // hand as a leg (a lever guessed at TONE_ARM_M over-stiffened a hand ~90 times: the damper overshot, +40 J)
        let light_b = mb <= total - mb;
        let (pivot_body, light) = if light_b { (j.b, side.clone()) } else { (j.a, side.iter().map(|s| !s).collect::<Vec<bool>>()) };
        let cs = crate::impact::body_coms(def, stand);
        let pv = stand.get(pivot_body).map_or([0.0f64; 3], |b| [b.pos[0] as f64, b.pos[1] as f64, b.pos[2] as f64]);
        let mut ie = 0.0f64;
        for (i, b) in def.bodies.iter().enumerate() {
            if !light[i] {
                continue;
            }
            let d = [cs[i][0] - pv[0], cs[i][1] - pv[1], cs[i][2] - pv[2]];
            ie += b.mass * (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]) + (b.inertia[0] + b.inertia[1] + b.inertia[2]) / 3.0;
        }
        let ie = (ie as f32).clamp(1e-4, (mb.min(total - mb).max(0.1)) * TONE_ARM_M * TONE_ARM_M * 4.0);
        k.push(w * w * ie);
        c.push(2.0 * TONE_ZETA * w * ie);
    }
    ToneDef { rel0, k, c, cap: TONE_NM_PER_KG * total }
}

/// The muscles' torques (N m, world axes) on each body for tone `s`, from the bodies' rotations and angular velocities
/// now: per joint, the turn that would bring body b back to its standing pose relative to body a, sprung and damped.
pub fn torques(def: &RagdollDef, td: &ToneDef, s: f32, rot: &[[f32; 4]], angvel: &[[f32; 3]]) -> Vec<[f32; 3]> {
    let mut out = vec![[0.0f32; 3]; rot.len()];
    if s <= 0.0 {
        return out;
    }
    for (ji, j) in def.joints.iter().enumerate() {
        let (Some(&qa), Some(&qb)) = (rot.get(j.a), rot.get(j.b)) else { continue };
        // where b should be: q_a rel0; the world turn from b to it
        let want = qmul(qa, td.rel0[ji]);
        let e = rotvec(qmul(want, conj(qb)));
        let (wa, wb) = (angvel[j.a], angvel[j.b]);
        let mut t = [0.0f32; 3];
        for i in 0..3 {
            t[i] = s * (td.k[ji] * e[i] - td.c[ji] * (wb[i] - wa[i]));
        }
        let l = crate::dmath::sqrt(t[0] * t[0] + t[1] * t[1] + t[2] * t[2]);
        let cap = s * td.cap;
        if l > cap {
            for v in t.iter_mut() {
                *v *= cap / l;
            }
        }
        for i in 0..3 {
            out[j.b][i] += t[i];
            out[j.a][i] -= t[i];
        }
    }
    out
}

/// The legs give (blend and sync round 7, ragdoll.md "The plank"): a man knocked off his feet folds at the knees and hips
/// as he goes, instead of toppling about his pinned feet as a straight plank (round 4: 113 of 228 standing knock-downs kept
/// the knees under 15 deg; reviewers' weight 3-4 on every knock). His standing knees sit at their extension stop, a limp
/// knee there takes his weight straight down the bone and never bends, and every joint starts with no relative turn; so
/// for BUCKLE_S after the blow, while he is still up, a flexion couple acts at each knee (calf back, thigh forward) and
/// each hip (thigh forward, pelvis back): equal and opposite on the joint's two bodies (internal: no momentum, the throw
/// is untouched), fading linearly. It is the support leg failing: the knee comes off its stop and his own weight does the
/// rest. The knees' and hips' standing tone fades over LEG_TONE_FADE_S (the rest of him keeps tone::tone's), so a
/// braced man still stiffens his trunk but does not lock his knees. Not a corpse (no muscles) and the human skeleton only (phys.rs).
pub const BUCKLE: bool = true;
/// Round 17 (ragdoll.md "Blend and sync, round 17"): a corpse's legs give too. Its standing knees sit at their stop as a living man's do,
/// and a man killed where he stands dropped with them locked: the pelvis came straight down, the hips spread instead, and the feet
/// slid into a side split (review-ragdoll-kill: the server's stream spread Embry's feet 0.49 -> 1.46 m in 0.17 s, knees 16-23 deg).
/// No muscle makes it: the same couple only takes the knee off the stop it was posed on; the corpse's own weight folds it.
pub const BUCKLE_CORPSE: bool = true;
/// (its couple's share of a living man's: the whole couple put +129 J into a scaled walking man killed onto a table, gauntlet #3880)
pub const BUCKLE_CORPSE_SHARE: f32 = 0.5;
pub const BUCKLE_S: f32 = 0.4;
/// the couple's size at the blow (N m per kg of the whole body: 1.8 -> 72 N m at each knee of an 80 kg man, a fraction of a
/// man's knee extensors' 200-250 N m: the couple only takes the knee off its stop and starts the fold)
pub const BUCKLE_KNEE_NM_PER_KG: f32 = 1.8;
pub const BUCKLE_HIP_NM_PER_KG: f32 = 0.6;
pub const LEG_TONE_FADE_S: f32 = 0.2;

/// The share of the buckle `secs` after the blow.
pub fn buckle(secs: f32) -> f32 {
    if !BUCKLE {
        return 0.0;
    }
    (1.0 - secs / BUCKLE_S).clamp(0.0, 1.0)
}

/// A biped's legs for the buckle: (pelvis, left thigh, left calf, right thigh, right calf), by the bodies' names (the
/// human's and the beasts' skeletons name them alike); None for a skeleton without two of each.
pub fn buckle_legs(def: &RagdollDef, pelvis: usize) -> Option<[usize; 5]> {
    let find = |side: &str, part: &str| def.bodies.iter().position(|b| b.name.contains(side) && b.name.contains(part));
    Some([pelvis, find(" L ", "Thigh")?, find(" L ", "Calf")?, find(" R ", "Thigh")?, find(" R ", "Calf")?])
}

/// Is joint `j` a knee or a hip of `legs`?
pub fn is_leg_joint(j: &crate::ragdoll::JointDef, legs: &[usize; 5]) -> bool {
    let pair = |x: usize, y: usize| (j.a == x && j.b == y) || (j.a == y && j.b == x);
    pair(legs[1], legs[2]) || pair(legs[3], legs[4]) || pair(legs[0], legs[1]) || pair(legs[0], legs[3])
}

/// The buckle's couples (N m, world axes) added into `out` for share `s` (tone::buckle) on a body of `kg`: `com` each
/// body's centre now (metres), `head` the head's body. The flexion axis is the hips' line (left thigh to right) and the
/// trunk's up: a knee flexes when its calf turns its lower end back (about -lateral) and its thigh its knee forward.
pub fn buckle_torques(legs: &[usize; 5], head: usize, com: &[[f32; 3]], kg: f32, s: f32, out: &mut [[f32; 3]]) {
    if s <= 0.0 || head >= com.len() || legs.iter().any(|&b| b >= com.len()) {
        return;
    }
    let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let lat = sub(com[legs[3]], com[legs[1]]);
    let up = sub(com[head], com[legs[0]]);
    // the lateral axis made square to the trunk's up (a man turning as he falls)
    let uu = up[0] * up[0] + up[1] * up[1] + up[2] * up[2];
    if uu < 1e-6 {
        return;
    }
    let d = (lat[0] * up[0] + lat[1] * up[1] + lat[2] * up[2]) / uu;
    let lat = [lat[0] - d * up[0], lat[1] - d * up[1], lat[2] - d * up[2]];
    let l = crate::dmath::sqrt(lat[0] * lat[0] + lat[1] * lat[1] + lat[2] * lat[2]);
    if l < 1e-4 {
        return;
    }
    let a = lat.map(|x| x / l);
    let (tk, th) = (s * BUCKLE_KNEE_NM_PER_KG * kg * 0.5, s * BUCKLE_HIP_NM_PER_KG * kg * 0.5);
    for (thigh, calf) in [(legs[1], legs[2]), (legs[3], legs[4])] {
        for i in 0..3 {
            // the knee: the calf back, the thigh forward
            out[calf][i] -= tk * a[i];
            out[thigh][i] += tk * a[i];
            // the hip: the thigh forward, the pelvis back
            out[thigh][i] += th * a[i];
            out[legs[0]][i] -= th * a[i];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tone_by_blow_and_time() {
        assert_eq!(tone(1.6, 0.0), 1.0);
        assert!(tone(1.6, 0.4) > 0.49 && tone(1.6, 0.4) < 0.51);
        assert_eq!(tone(1.6, TONE_FADE_S), 0.0);
        assert!(tone(3.8, 0.0) > 0.3 && tone(3.8, 0.0) < 0.4);
        assert_eq!(tone(6.5, 0.0), 0.0);
        // the floor round-trips the blow (phys::min_down_secs)
        let dv = 2.5f32;
        let ticks = (crate::phys::min_down_secs(dv) / crate::sim::DT) as u16;
        assert!((dv_of_floor(ticks) - dv).abs() < 0.05, "{}", dv_of_floor(ticks));
    }

    #[test]
    fn rotvec_is_the_short_way() {
        let h = core::f32::consts::FRAC_1_SQRT_2;
        let v = rotvec([0.0, 0.0, h, h]);
        assert!((v[2] - core::f32::consts::FRAC_PI_2).abs() < 1e-5);
        let v = rotvec([0.0, 0.0, -h, -h]);
        assert!((v[2] - core::f32::consts::FRAC_PI_2).abs() < 1e-5);
        assert_eq!(rotvec([0.0, 0.0, 0.0, 1.0]), [0.0, 0.0, 0.0]);
    }
}

#[cfg(test)]
mod lie_tests {
    use super::*;

    /// Round 39: the floor follows the landing. The tick loop as phys.rs runs it: a 3.8 s floor, the lay-in's 1.0 s lead; one man down at
    /// FALL_REF_S (fell where he stood), one still coming down until 2.0 s (thrown): the lying before the lead-in is the same, and a short
    /// knock-down (1.5 s floor, down at 0.9 s) is stretched by no more than LIE_MIN_S past its lead-in
    #[test]
    fn the_floor_is_counted_from_the_landing() {
        if !LIE_FROM_LANDING {
            return;
        }
        let dt = crate::sim::DT;
        let run = |floor_s: f32, land_s: f32| -> f32 {
            let mut f = (floor_s / dt) as u16;
            for t in 0..(6.0 / dt) as u64 {
                f = waited_floor(t, f, GETUP_LAY_IN_S, t as f32 * dt >= land_s, t as f32 * dt < land_s);
            }
            f as f32 * dt
        };
        let (near, thrown) = (run(3.8, FALL_REF_S), run(3.8, 2.0));
        let (lie_near, lie_thrown) = (near - GETUP_LAY_IN_S - FALL_REF_S, thrown - GETUP_LAY_IN_S - 2.0);
        assert!((near - 3.8).abs() < 0.05, "fell where he stood: the blow's floor, {near:.2}");
        assert!(lie_thrown >= lie_near - 0.05, "thrown: lies {lie_thrown:.2} s before the lay-in, as long as one who fell where he stood ({lie_near:.2})");
        let short = run(1.5, 0.9);
        assert!(short <= 1.5f32.max(0.9 + GETUP_LAY_IN_S) + LIE_MIN_S + 0.05, "a short knock-down is not stretched: {short:.2}");
        assert!(short - GETUP_LAY_IN_S - 0.9 >= LIE_MIN_S - 0.05, "but lies LIE_MIN_S before the lead-in: {short:.2}");
    }
}
