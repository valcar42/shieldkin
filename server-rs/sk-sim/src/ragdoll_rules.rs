//! The engine's ragdoll rules, decompiled (docs/re/RAGDOLL.md): the death push, the knock-down push and its gate, and the
//! get-up. Pure functions over the sim's bones (metres); phys.rs applies them. Settings are the game's defaults (GMSTs).
//!
//! What is the engine's and what is ours is said at each rule. Ours where nothing is decompiled: the hit position of a
//! reach-test melee hit (the target's first body; the engine's comes from the weapon's contact), and the get-up
//! animation's length (the behaviour graph's clip: the actor is up at once).

use crate::dmath;
use crate::phys::UNITS_PER_M;
use crate::state::{Bone, Vec3};

/// Havok units per game unit (the engine's 0.0142875).
pub const HAVOK_SCALE: f32 = 0.014_287_5;

/// fDeathForce* (RAGDOLL.md 1)
pub const DEATH_FORCE_MIN: f32 = 35.0;
pub const DEATH_FORCE_MAX: f32 = 85.0;
pub const DEATH_FORCE_DAMAGE_MIN: f32 = 0.0;
pub const DEATH_FORCE_DAMAGE_MAX: f32 = 50.0;
pub const DEATH_FORCE_RANGED_MIN: f32 = 20.0;
pub const DEATH_FORCE_RANGED_MAX: f32 = 40.0;
pub const DEATH_FORCE_RANGED_DAMAGE_MIN: f32 = 0.1;
pub const DEATH_FORCE_RANGED_DAMAGE_MAX: f32 = 10.0;
pub const DEATH_FORCE_MASS_BASE: f32 = 3.0;
pub const DEATH_FORCE_MASS_MULT: f32 = 0.15;
pub const DEATH_FORCE_SPELL_IMPACT_MULT: f32 = 2.0;
/// how far behind the hit the push's centre is (game units): a melee hit with an attacker, else
pub const DEATH_PUSH_BACK_MELEE: f32 = 1024.0;
pub const DEATH_PUSH_BACK_RANGED: f32 = 2048.0;

/// The race flags the knock-down gate reads (TESRace DATA, CommonLib RACE_DATA::Flag).
pub const RACE_IMMOBILE: u32 = 1 << 9;
pub const RACE_NO_KNOCKDOWNS: u32 = 1 << 22;

/// fExplosionKnockStateExplodeDownTime: the longest a knocked-down actor stays down (seconds)
pub const KNOCK_DOWN_TIME: f32 = 15.0;
/// Round 20 (ragdoll.md "Blend and sync, round 20"): the longest a knock-down lasts from its first blow, however often he is struck
/// while down. The engine's timer (KNOCK_DOWN_TIME) runs from its own knock, and a blow on a man already down does not restart it;
/// the server's later blows did (each restarts `since`), so a man struck every 2 s stayed down 16.5 s on the server while every
/// game's engine let him go 14.3-14.9 s in, each at its own moment, and drew its own get-up for 1.6 s (sim-ragdoll-flinch on 8717e954,
/// 30-37 units off the server's body). Under the engine's 15 s, with a margin for its knock starting after the server's.
pub const CHAIN_DOWN_MAX: f32 = 12.0;
/// The floor (ticks from `since`) a knock-down struck again may keep, its chain having begun at `down_from` (0: none): the floor
/// ends by CHAIN_DOWN_MAX after the chain's start (at least a tick).
pub fn chain_floor(down_min: u16, since: u64, down_from: u64, dt: f32) -> u16 {
    if down_from == 0 || down_min == 0 {
        return down_min;
    }
    let end = down_from + (CHAIN_DOWN_MAX / dt).round() as u64;
    let room = end.saturating_sub(since).max(1);
    (down_min as u64).min(room).min(u16::MAX as u64) as u16
}
/// a knocked-down actor gets up when its head's body and its first body are both slower than this (squared m/s)
pub const GETUP_STILL_SQ: f32 = 0.025;

/// The per-part multiplier (table +0x1E95070), by the body's biped part number.
pub const PART_MULT: [f32; 32] = [1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.75, 0.5, 0.75, 0.5, 0.25, 1.0, 0.75, 0.5, 0.75, 0.5, 0.25, 0.75, 0.75, 0.75, 0.75, 0.75, 0.75, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];

pub fn part_mult(part: u8) -> f32 {
    PART_MULT[(part & 0x1F) as usize]
}

/// DeathForce(damage, ranged) `+0x3CEA10`.
pub fn death_force(damage: f32, ranged: bool) -> f32 {
    let (fmin, fmax, dmin, dmax) = if ranged {
        (DEATH_FORCE_RANGED_MIN, DEATH_FORCE_RANGED_MAX, DEATH_FORCE_RANGED_DAMAGE_MIN, DEATH_FORCE_RANGED_DAMAGE_MAX)
    } else {
        (DEATH_FORCE_MIN, DEATH_FORCE_MAX, DEATH_FORCE_DAMAGE_MIN, DEATH_FORCE_DAMAGE_MAX)
    };
    let t = ((damage.abs() - dmin) / (dmax - dmin)).clamp(0.0, 1.0);
    (fmax - fmin) * t + fmin
}

/// AddExplosionImpulse `+0x3B4AE0`: every body's velocity += partMult x `force` (m/s) away from `centre` (metres).
pub fn explosion_push(bones: &mut [Bone], parts: &[u8], centre: [f32; 3], force: f32) {
    for (b, &part) in bones.iter_mut().zip(parts) {
        let d = [b.pos[0] - centre[0], b.pos[1] - centre[1], b.pos[2] - centre[2]];
        let l = dmath::sqrt(d[0] * d[0] + d[1] * d[1] + d[2] * d[2]);
        if l <= 0.0 {
            continue;
        }
        let k = part_mult(part) * force / l;
        for i in 0..3 {
            b.vel[i] += d[i] * k;
        }
    }
}

/// What made a ragdoll.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cause {
    /// a killing hit: `hit_pos` and `hit_dir` in game units, `damage` the hit's total, `mult` 1 (weapons) or
    /// DEATH_FORCE_SPELL_IMPACT_MULT (spells), `ranged` a projectile's, `attacker` whether there was one
    Death { hit_pos: Vec3, hit_dir: Vec3, damage: f32, mult: f32, ranged: bool, attacker: bool },
    /// AIProcess::KnockExplosion: pushed away from `from` (game units) by `magnitude` (m/s per body, by part)
    Knock { from: Vec3, magnitude: f32 },
    /// a strike (impact.rs, docs/design/ragdoll.md "Impacts"): impulse `j` (N s, world axes) at body `body` (None: the
    /// centre of mass), `local` of it kept on the struck body and its neighbours. A living actor is knocked down (it
    /// gets up); a ragdoll already down is pushed.
    Impact { j: Vec3, body: Option<u8>, local: f32 },
}

/// The killing hit's push `+0x633110`, on top of Actor::Kill's own (`kill_push`).
pub fn death_push(bones: &mut [Bone], parts: &[u8], cause: &Cause, mass: f32) {
    let Cause::Death { hit_pos, hit_dir, damage, mult, ranged, attacker } = *cause else { return };
    let l = hit_dir.len();
    let back = if !ranged && attacker { DEATH_PUSH_BACK_MELEE } else { DEATH_PUSH_BACK_RANGED };
    let d = if l > 1e-6 { hit_dir.scale(-1.0 / l) } else { Vec3::ZERO };
    let p = hit_pos.add(d.scale(back));
    let force = death_force(damage, ranged) * mult * (1.0 / (mass * DEATH_FORCE_MASS_MULT + DEATH_FORCE_MASS_BASE));
    explosion_push(bones, parts, [p.x * HAVOK_SCALE, p.y * HAVOK_SCALE, p.z * HAVOK_SCALE], force);
}

/// Actor::Kill's own push (`+0x3B5080` with fDeathForceForceMin): every body +0.5 m/s along the actor's movement, or
/// along its heading when it stands still.
pub fn kill_push(bones: &mut [Bone], move_vel: Vec3, heading: f32) {
    let v = if move_vel.len() > 1e-6 { move_vel.scale(UNITS_PER_M) } else { Vec3::new(dmath::sin(heading), dmath::cos(heading), 0.0) };
    let l = v.len();
    if l <= 1e-6 {
        return;
    }
    let k = DEATH_FORCE_MIN * HAVOK_SCALE / l;
    for b in bones.iter_mut() {
        b.vel[0] += v.x * k;
        b.vel[1] += v.y * k;
        b.vel[2] += v.z * k;
    }
}

/// The knock-down's push (KnockExplosion -> AddExplosionImpulse at the pusher's position).
pub fn knock_push(bones: &mut [Bone], parts: &[u8], cause: &Cause) {
    let Cause::Knock { from, magnitude } = *cause else { return };
    explosion_push(bones, parts, [from.x * HAVOK_SCALE, from.y * HAVOK_SCALE, from.z * HAVOK_SCALE], magnitude);
}

fn qmul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let (x1, y1, z1, w1) = (a[0], a[1], a[2], a[3]);
    let (x2, y2, z2, w2) = (b[0], b[1], b[2], b[3]);
    [w1 * x2 + x1 * w2 + y1 * z2 - z1 * y2, w1 * y2 - x1 * z2 + y1 * w2 + z1 * x2, w1 * z2 + x1 * y2 - y1 * x2 + z1 * w2, w1 * w2 - x1 * x2 - y1 * y2 - z1 * z2]
}

fn qrot(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let p = qmul(qmul(q, [v[0], v[1], v[2], 0.0]), [-q[0], -q[1], -q[2], q[3]]);
    [p[0], p[1], p[2]]
}

/// An impulse on one ragdoll body at its centre of mass (Havok units: `lin` kg m/s, `ang` kg m^2/s, world axes): its
/// velocity changes by lin / mass, its angular velocity by the inverse inertia (principal moments in `inertia_frame`,
/// itself in the body's frame, as the body is built: ragdoll.rs) times `ang`. (The cone's push, combat/shouts.rs
/// `body_impulse`: hkpRigidBody::applyLinearImpulse and applyAngularImpulse.)
pub fn apply_impulse(b: &mut Bone, mass: f32, inertia: [f32; 3], inertia_frame: [f32; 4], lin: [f32; 3], ang: [f32; 3]) {
    if mass > 0.0 {
        for k in 0..3 {
            b.vel[k] += lin[k] / mass;
        }
    }
    let q = qmul(b.rot, inertia_frame);
    let li = qrot([-q[0], -q[1], -q[2], q[3]], ang);
    let wi = [0, 1, 2].map(|k| if inertia[k] > 0.0 { li[k] / inertia[k] } else { 0.0 });
    let w = qrot(q, wi);
    for k in 0..3 {
        b.angvel[k] += w[k];
    }
}
/// fMagicExplosionPowerMax: the magic area explosion's knock-down magnitude cap (`+0x552BD0`).
pub const MAGIC_EXPLOSION_POWER_MAX: f32 = 100.0;

/// `+0x5EB870`: can this actor be knocked down? (the life-state and process holds have no sim state yet: not dead is
/// what the sim has)
pub fn can_knock(race_flags: u32, dead: bool) -> bool {
    !dead && race_flags & (RACE_IMMOBILE | RACE_NO_KNOCKDOWNS) == 0
}

/// `+0x600DF0`: still enough to get up (the head's body and the first body both below GETUP_STILL_SQ).
pub fn still_for_getup(bones: &[Bone], head: usize, first: usize) -> bool {
    let sq = |b: &Bone| b.vel[0] * b.vel[0] + b.vel[1] * b.vel[1] + b.vel[2] * b.vel[2];
    let h = bones.get(head).map_or(0.0, sq);
    let f = bones.get(first).map_or(0.0, sq);
    h.max(f) < GETUP_STILL_SQ
}

/// Lying on its back: the spine's local Y axis points up (the test `getup_heading` reverses by; which get-up clip
/// plays is chosen by this too: an inference, the behaviour graph's choice is not parsed).
pub fn on_back(bones: &[Bone], spine: Option<usize>) -> bool {
    spine.and_then(|s| bones.get(s)).is_some_and(|b| 2.0 * (b.rot[1] * b.rot[2] + b.rot[0] * b.rot[3]) > 0.0)
}

/// The get-up heading (knock state 5): the polar angle of the head minus the COM (atan2(x, y), Skyrim's heading),
/// reversed when the spine's local Y axis points up (`+0xE1AF30`: rotate[2][1] > 0).
pub fn getup_heading(bones: &[Bone], head: usize, com: usize, spine: Option<usize>) -> Option<f32> {
    let (h, c) = (bones.get(head)?, bones.get(com)?);
    let mut d = [h.pos[0] - c.pos[0], h.pos[1] - c.pos[1]];
    if let Some(s) = spine.and_then(|s| bones.get(s)) {
        let q = s.rot;
        // the rotation matrix's [2][1]: the z component of the body's local Y axis
        let r21 = 2.0 * (q[1] * q[2] + q[0] * q[3]);
        if r21 > 0.0 {
            d = [-d[0], -d[1]];
        }
    }
    if d[0] == 0.0 && d[1] == 0.0 {
        return None;
    }
    Some(dmath::wrap_pi(dmath::atan2(d[0], d[1])))
}

/// The server stands a knocked-down actor where the engine's get-up does (ragdoll.md "Blend and sync, round 3"). Off:
/// over his root body, where every game's clip did not put him (34 units off after a fall on his back), and each
/// game's puppet then warped him there at the clip's end.
pub const GETUP_ALIGN: bool = true;

/// Where the engine's get-up stands the actor (units): it lays the get-up clip's first frame on the ragdoll by the
/// root body, so the actor is that frame's root offset (`off`, model space at scale 1, metres: x right, y forward)
/// scaled and turned to the get-up heading `yaw` (Skyrim's: atan2(x, y)) back from where the root body lies (`place`,
/// units; z kept). Measured in batch-1122-0204 (review-ragdoll-entry, -knock): two falls on the back (offset 32 units)
/// within 4 units of this; the three on the front 9 off (the front clip's 7.5-unit offset points the wrong way: the
/// engine stood them 5-6 units from the body), so phys.rs uses it for a fall on the back only (ragdoll.md).
pub fn getup_place(place: Vec3, off: [f32; 2], scale: f32, yaw: f32) -> Vec3 {
    let (s, c) = dmath::sin_cos(yaw);
    let (x, y) = (off[0] * scale * UNITS_PER_M, off[1] * scale * UNITS_PER_M);
    Vec3::new(place.x - (x * c + y * s), place.y - (-x * s + y * c), place.z)
}

/// Round 4 (bug B, ragdoll.md "Blend and sync, round 4"): the engine's get-up heading is not `getup_heading`. Its
/// behaviour graph lays the get-up clip's first frame on the ragdoll by the root body and the head: the actor's heading
/// is the ragdoll's root-to-head direction less the same direction in the clip's frame 0 (model space). On his back the
/// human's clip has the head 218.8 deg round from the root (behind and to the left), so the heading is
/// `getup_heading` - 38.8 deg; `getup_heading` alone left the server 37 deg and 23 units off every game's get-up
/// (batch-1122-0647: hand-back gaps 23, 23, 22, 43; the engine's yaw 321 vs the server's 358.5). Fitted against 12
/// back falls and 15 front falls in batch-1122-0204 and -0647 (three games each): back, the heading within 0-7 deg and
/// the place within 0.7-5.4 units; front, 1-2 deg and the place 4.8-8 units before `FRONT_RESIDUAL`, 0.5-2 after.
/// An inference from the trace (the graph's alignment bones are not parsed), not a decompiled rule.
pub const GETUP_HEAD_ALIGN: bool = true;

/// What the front get-up's place still misses after the head alignment: the engine stands him this much (units, at
/// scale 1, the actor's frame: x right, y forward) from where the clip's frame 0 puts him; the same in 15 front falls
/// over two batches (right -4.1..-6.5, forward -2.2..-4.6 at scale 1.03). Not explained (the graph's own alignment).
pub const FRONT_RESIDUAL: [f32; 2] = [-4.5, -2.6];

/// The get-up's (place, heading): `place` is the root body's (units, z kept), `root`/`head` the ragdoll's root and head
/// bodies (metres, world), `clip_root`/`clip_head` the same bodies in the get-up clip's frame 0 (metres, model space,
/// scale 1), `back` which clip. None when the root-to-head direction is undefined (then the caller keeps its own).
pub fn getup_align(place: Vec3, root: [f32; 3], head: [f32; 3], clip_root: [f32; 2], clip_head: [f32; 2], scale: f32, back: bool) -> Option<(Vec3, f32)> {
    let (dx, dy) = (head[0] - root[0], head[1] - root[1]);
    let (cx, cy) = (clip_head[0] - clip_root[0], clip_head[1] - clip_root[1]);
    if (dx == 0.0 && dy == 0.0) || (cx == 0.0 && cy == 0.0) {
        return None;
    }
    let yaw = dmath::wrap_pi(dmath::atan2(dx, dy) - dmath::atan2(cx, cy));
    let mut p = getup_place(place, clip_root, scale, yaw);
    if !back {
        let (s, c) = dmath::sin_cos(yaw);
        let (x, y) = (FRONT_RESIDUAL[0] * scale, FRONT_RESIDUAL[1] * scale);
        p.x += x * c + y * s;
        p.y += -x * s + y * c;
    }
    Some((p, yaw))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_getup_stands_him_back_from_his_body_by_the_clips_root_offset() {
        // batch-1122-0204 review-ragdoll-entry, the first knock-down (host): the pelvis at (-219.7, -187.0), heading
        // 321.3 deg; the engine stood the actor at (-252.0, -177.8). The human's mt_getupfromback frame 0 puts the root
        // body at (15.70, -28.20) units = (0.2243, -0.4029) m, scale 1.03
        let p = getup_place(Vec3::new(-219.7, -187.0, 10.0), [0.2243, -0.4029], 1.03, 321.3f32.to_radians());
        let d = ((p.x + 252.0).powi(2) + (p.y + 177.8).powi(2)).sqrt();
        assert!(d < 5.0, "{p:?} is {d} units from the engine's");
        assert_eq!(p.z, 10.0);
        // heading 0: straight back along -y by the forward offset, right by the side offset
        let q = getup_place(Vec3::new(0.0, 0.0, 0.0), [0.0, 1.0], 1.0, 0.0);
        assert!(q.x.abs() < 1e-3 && (q.y + UNITS_PER_M).abs() < 1e-3, "{q:?}");
        let r = getup_place(Vec3::new(0.0, 0.0, 0.0), [0.0, 1.0], 1.0, std::f32::consts::FRAC_PI_2);
        assert!((r.x + UNITS_PER_M).abs() < 1e-2 && r.y.abs() < 1e-2, "{r:?}");
    }

    /// Bug B (round 4): the server's get-up place and heading against where every game's engine stood him, the host's
    /// trace in batch-1122-0647 and -0204 (the last streamed root and head body nodes, the actor's place and heading on
    /// the get-up's first frame; the other two games within 2 units and 3 deg of it). The old rule (`getup_heading`, its
    /// place by `getup_place`) left the back falls 23 units and ~37 deg off.
    #[test]
    fn the_getup_is_where_and_how_the_engine_stands_him() {
        // (root xy, head xy, back, engine xy, engine yaw deg); the human's clip frame 0 (getup_poses.txt, metres)
        let falls: [([f32; 2], [f32; 2], bool, [f32; 2], f32); 9] = [
            ([-219.8, -187.3], [-217.0, -239.3], true, [-252.3, -174.3], 320.7),
            ([-218.5, -188.1], [-206.0, -238.8], true, [-252.4, -180.2], 312.1),
            ([-219.8, -187.2], [-217.1, -239.2], true, [-252.4, -174.7], 319.8),
            ([-200.6, -218.4], [-192.2, -269.8], true, [-237.7, -208.3], 313.3),
            ([-220.9, -26.6], [-222.7, 27.9], false, [-226.2, -22.0], 354.3),
            ([-225.0, 215.3], [-237.9, 268.2], false, [-230.3, 219.1], 342.5),
            ([-1108.2, 215.0], [-1093.2, 266.7], false, [-1111.8, 221.3], 12.6),
            ([-203.1, -56.7], [-205.6, -2.5], false, [-209.6, -54.5], 352.2),
            ([-188.9, 161.6], [-205.5, 213.4], false, [-194.6, 165.1], 338.9),
        ];
        let m = |v: [f32; 2]| [v[0] / UNITS_PER_M, v[1] / UNITS_PER_M, 0.0];
        // (getup_poses.txt's frame 0, units; the skeleton keeps it in metres)
        let u = |v: [f32; 2]| [v[0] / UNITS_PER_M, v[1] / UNITS_PER_M];
        let clip = |back: bool| if back { (u([15.703769, -28.195363]), u([-13.233082, -64.055605])) } else { (u([-0.018051, -7.465871]), u([2.013152, 43.298151])) };
        let mut worst_old = 0.0f32;
        for (root, head, back, eng, eyaw) in falls {
            let (cr, ch) = clip(back);
            let place = Vec3::new(root[0], root[1], 0.0);
            let (p, yaw) = getup_align(place, m(root), m(head), cr, ch, 1.03, back).expect("a direction");
            let d = ((p.x - eng[0]).powi(2) + (p.y - eng[1]).powi(2)).sqrt();
            let dy = dmath::wrap_pi(yaw - eyaw.to_radians()).abs().to_degrees();
            assert!(d <= 5.5, "{root:?} back {back}: stands {d:.1} units from the engine's");
            assert!(dy <= 7.0, "{root:?} back {back}: heading {dy:.1} deg off the engine's");
            if back {
                // the old rule: the head-minus-root heading reversed, the same clip offset
                let old_yaw = dmath::wrap_pi(dmath::atan2(head[0] - root[0], head[1] - root[1]) + std::f32::consts::PI);
                let q = getup_place(place, cr, 1.03, old_yaw);
                worst_old = worst_old.max(((q.x - eng[0]).powi(2) + (q.y - eng[1]).powi(2)).sqrt());
            }
        }
        assert!(worst_old > 20.0, "the old rule's worst back fall {worst_old:.1} units (measured 23)");
    }

    #[test]
    fn death_force_is_the_engines_lerp() {
        assert_eq!(death_force(0.0, false), 35.0);
        assert_eq!(death_force(25.0, false), 60.0);
        assert_eq!(death_force(80.0, false), 85.0);
        assert_eq!(death_force(0.05, true), 20.0);
        assert!((death_force(5.05, true) - 30.0).abs() < 1e-4);
        assert_eq!(death_force(10.0, true), 40.0);
        assert_eq!(death_force(-25.0, false), 60.0); // |damage|
    }

    #[test]
    fn a_melee_kill_pushes_every_body_along_the_blow_scaled_by_part_and_mass() {
        let mut bones = vec![Bone { pos: [0.0, 0.0, 1.0], rot: [0.0, 0.0, 0.0, 1.0], ..Default::default() }; 2];
        let cause = Cause::Death { hit_pos: Vec3::new(0.0, 0.0, 70.0), hit_dir: Vec3::new(0.0, 1.0, 0.0), damage: 10.0, mult: 1.0, ranged: false, attacker: true };
        death_push(&mut bones, &[0, 10], &cause, 1.0);
        // 45 / (1 x 0.15 + 3) = 14.29 m/s along +y (the push centre is 1024 units behind the blow), part 10 a quarter
        assert!((bones[0].vel[1] - 14.285_714).abs() < 0.01, "{:?}", bones[0].vel);
        assert!(bones[0].vel[0].abs() < 1e-4 && bones[0].vel[2].abs() < 0.05);
        assert!((bones[1].vel[1] - 14.285_714 * 0.25).abs() < 0.01);
    }

    #[test]
    fn the_knock_gate_and_the_get_up() {
        assert!(can_knock(0x50A0_8943 & !RACE_NO_KNOCKDOWNS & !RACE_IMMOBILE, false));
        assert!(!can_knock(RACE_NO_KNOCKDOWNS, false) && !can_knock(RACE_IMMOBILE, false) && !can_knock(0, true));
        let mut b = vec![Bone::default(); 3];
        assert!(still_for_getup(&b, 1, 0));
        b[1].vel = [0.0, 0.16, 0.0];
        assert!(!still_for_getup(&b, 1, 0));
        b[1].vel = [0.0, 0.15, 0.0];
        assert!(still_for_getup(&b, 1, 0));
    }
}
