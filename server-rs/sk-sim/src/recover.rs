//! Balance without a fall (docs/design/ragdoll.md "Round 25"; ours, clean-room from published ideas: a physically simulated
//! body tracking an animation clip with PD-driven joints and a root assist, a capture-point step). A living human struck by a
//! blow the capture-point test says he survives is not only the engine's stagger clip: for a second or so his body is the
//! server's, a ragdoll whose joints are driven hard toward the engine's own stagger (or recoil) clip, frame by frame
//! (react_poses.txt, tools/re/stand_pose.py --react). The blow is applied to it; the floor and anything in the way perturb it.
//! One leg steps to a point on the floor at his capture point (two-bone IK on the cell's ground under it), the other follows; the
//! trunk counter-leans into the blow. A pelvis assist (an external force and torque, capped: the stand-in for the feet's ground
//! reaction, which joint torques alone cannot make) carries him along the step. At `until` the body is handed back to the
//! actor, standing where the step put him. If he leans past 45 deg, or his pelvis falls more than RECOVER_LOST_M behind the
//! step, the recovery is lost: it becomes an ordinary knock-down from where he is (the reflexes and the get-up take over).
//!
//! State: `RagdollState::recover` (an optional field, flags bit 6); every target is a function of it, the time since the blow
//! and the bodies now (f32 with the crate's dmath, in a fixed order: every machine draws the same recovery).
use crate::active::{Now, Rig};
use crate::codec::{DecodeError, R, W};
use crate::dmath;
use crate::ragdoll::{ClipSamples, RagdollDef};
use crate::state::{Bone, Tick};
use crate::Vec3;

/// The recovery's default: OFF until it is seen in game (an old client reads a recovering body as a knock-down and ragdolls
/// the actor). `set_recover` forces it for A/B runs, the renders and the server flag `--ragdoll-recover`.
pub const RECOVER: bool = false;
static FORCE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
pub fn set_recover(on: bool) {
    FORCE.store(if on { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
}
pub fn recover() -> bool {
    match FORCE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => RECOVER,
    }
}

/// A blow whose level dv is under this (m/s) is only the flinch and the engine's clip (no body of the server's). Round 28: 0.2 (was
/// 0.45: the gym's ordinary sword blows rock a man by 0.30-0.42 m/s, batch-1125-1026, so no ordinary blow was ever a recovery); a
/// light blow is a small recovery (`amp`: the clip's swing scaled down toward his standing pose, a short step).
pub const MIN_DV: f32 = 0.2;
/// round 28: the clip's swing at full size from this level dv (m/s); a lighter blow plays it scaled toward his standing pose, at
/// least AMP_MIN of it
pub const AMP_DV: f32 = 0.9;
pub const AMP_MIN: f32 = 0.5;
/// The clips a recovery tracks, by index (the encoded `clip`): the engine's 1hm stagger by direction (forward: struck from
/// behind) and size, and the recoils (a light blow from the side). 1hm_staggerbacksmallest does not decode: "b_small" is the least.
pub const CLIPS: [&str; 8] = ["stagger_f_small", "stagger_f_medium", "stagger_f_large", "stagger_b_small", "stagger_b_medium", "stagger_b_large", "recoil_l", "recoil_r"];
/// How long a recovery lasts (s): the clip's own length within these. Round 28: MAX_S 1.9 (was 1.5), and the whole clip is played
/// within it (`clip_time`): the back staggers (1.6-2.5 s) were cut at 1.25 s, mid-crouch, held there and eased to standing (the
/// reviewer's "statue in a crouch"); the clip's own way back up is the man getting his balance back.
pub const MIN_S: f32 = 1.1;
pub const MAX_S: f32 = 1.9;
/// The joints' drive toward the clip (Hz) and their caps (a share over active.rs's per-joint strengths).
pub const DRIVE_HZ: f32 = 7.0;
pub const DRIVE_CAP: f32 = 1.6;
/// The pelvis assist: its position spring (Hz), damping ratio, and caps (a share of his weight; vertical only upward).
pub const ASSIST_HZ: f32 = 2.2;
pub const ASSIST_ZETA: f32 = 0.9;
pub const ASSIST_LEVEL_G: f32 = 0.6;
pub const ASSIST_UP_G: f32 = 0.5;
/// The pelvis's turn back toward the clip's (Hz; the whole body's inertia about it taken as kg x ASSIST_GYR_M^2) and its cap (N m per kg).
pub const ASSIST_TURN_HZ: f32 = 3.0;
pub const ASSIST_GYR_M: f32 = 0.35;
pub const ASSIST_TURN_NM_PER_KG: f32 = 8.0;
/// the ankles' strength while recovering (N m per kg of the body) and the upper trunk's world hold's cap (N m per kg)
pub const ANKLE_NM_PER_KG: f32 = 2.0;
pub const TRUNK_NM_PER_KG: f32 = 6.0;
/// The steps (s after the blow): the first foot lifts from STEP_FROM_S and is down at STEP_END_S; the other foot follows from
/// STEP2_FROM_S to STEP2_END_S. The swing's lift (m at scale 1) and the stance's half width (m).
pub const STEP_FROM_S: f32 = 0.03;
pub const STEP_END_S: f32 = 0.40;
pub const STEP2_FROM_S: f32 = 0.30;
pub const STEP2_END_S: f32 = 0.68;
/// round 28: the follow-up step goes past the first foot (a second, corrective step) by this share of the first step plus what the
/// first left of his capture point (the step's reach capped it), at most SECOND_MAX_M; the pelvis ends between the feet. Was: the
/// other foot only closed up beside the first (the reviewer saw one step).
pub const SECOND_SHARE: f32 = 0.35;
pub const SECOND_MAX_M: f32 = 0.30;
/// his centre's height over the floor for the capture point when only the stream's fields are at hand (m at scale 1)
pub const COM_H_M: f32 = 1.0;
pub const STEP_LIFT_M: f32 = 0.12;
pub const STANCE_HALF_M: f32 = 0.11;
/// the ankle's height over the floor (m at scale 1: the foot body's origin)
pub const ANKLE_M: f32 = 0.16;
/// the step's length: the capture point plus this (m), at least STEP_MIN_M
pub const STEP_MARGIN_M: f32 = 0.05;
pub const STEP_MIN_M: f32 = 0.12;
/// round 26: the trunk carried with the blow (deg at size 1, peak ~0.14 s), then the counter-lean as the step lands (deg at size 1)
pub const LEAN_WITH_DEG: f32 = 12.0;
pub const LEAN_BACK_DEG: f32 = 1.5;
/// round 26: the arms' counter-swing toward the blow's source and out from the sides (deg at size 1). Round 28: a swing that
/// returns (`arm_swing`, a damped swing through and back), out from the sides only on the outward part, 10 deg (18 read as "arms
/// out like a crab"); the far arm a beat later and smaller.
pub const ARM_DEG: f32 = 32.0;
pub const ARM_OUT_DEG: f32 = 10.0;
pub const ARM_HZ: f32 = 1.35;
pub const ARM_TAU_S: f32 = 0.45;
pub const ARM_FAR_LAG_S: f32 = 0.07;
pub const ARM_FAR_SHARE: f32 = 0.7;
/// round 36: a try's arms (control, `rc.tries`): the fall side's arm reaches along the fall (deg about z x dir), the other comes in
/// across the chest (deg) on its counter-swing; risen over TRY_ARM_RISE_S, at most TRY_ARM_SIZE of the blow's size. Reach 50: at 60 a
/// swept leg (#1280) slid 0.36 m further than the reflexes alone (its bar 0.3); at 20-40 the head landed harder still at the median
pub const TRY_REACH_DEG: f32 = 50.0;
pub const TRY_GUARD_IN_DEG: f32 = 25.0;
pub const TRY_ARM_RISE_S: f32 = 0.15;
pub const TRY_ARM_SIZE: f32 = 1.0;
/// round 28: the trunk's sway through the hold (deg at size 1: pitch along the blow, roll across it; Hz; decay s; from s): his
/// body swinging over his new support until it settles, never a held frame
pub const SWAY_DEG: f32 = 5.0;
pub const SWAY_ROLL_DEG: f32 = 3.0;
pub const SWAY_HZ: f32 = 1.1;
pub const SWAY_TAU_S: f32 = 0.7;
pub const SWAY_FROM_S: f32 = 0.30;
/// round 28: the head held level against the trunk's tilt and sway (the share of the tilt taken off: the eyes stay on the horizon)
pub const HEAD_STAB: f32 = 0.6;
/// round 28: his weight shifted over the standing foot as the other swings, then over the stepped foot as it lands (m at scale 1)
pub const SHIFT_M: f32 = 0.05;
/// round 26: how far the knees give while he absorbs the blow (m at scale 1 and size 1)
pub const DIP_M: f32 = 0.07;
/// round 26: the last part of the recovery over which his pose eases into his standing pose (s; the client's fade is as long)
pub const RECENTER_S: f32 = 0.4;
/// round 29: the pose is his standing pose this long before the hand-back (the recentring ends here, not at the hand-back): a game
/// shows the body 8 ticks (0.15 s) behind the server and draws the last pose it had on to the hand-back (KnockHoldRules.h
/// RecoverTail), so the last 0.2 s must already be the pose his animation resumes in, standing still
pub const HOLD_END_S: f32 = 0.2;
/// round 29: the entry. The body starts in his animated pose (phys.rs start_bones_anim, what every game drew until the blow) and the
/// targets go from his standing pose into the clip over ENTER_S, instead of the clip's first frame laid at once (the 1hm stagger's
/// weapon stance: in game 21-46 units from an idle man's arms, a pop squeezed into the games' blend-in)
pub const ENTER_S: f32 = 0.3;
/// round 29: feet. A planted foot is held flat in the world (its standing pose's turn: heel down, no toes-down hover); the swinging
/// foot lands heel first, its toes up by HEEL_DEG over the swing's end
pub const FOOT_FLAT_HZ: f32 = 6.0;
pub const HEEL_DEG: f32 = 14.0;
/// round 26: a stepped foot stays planted on its floor point (the IK at this share) until the recentring
pub const PLANT_W: f32 = 0.4;
/// round 26: a shove from behind steps further (the step's margin, m) and sooner (the first step's end, s)
pub const STEP_MARGIN_FWD_M: f32 = 0.14;
pub const STEP_END_FWD_S: f32 = 0.30;
/// lost: the trunk past 60 deg from upright or LOST_DEG off the clip's, or the pelvis LOST_M (m) from where the step should have it
pub const LOST_COS: f32 = 0.5;
pub const LOST_DEG: f32 = 50.0;
pub const LOST_M: f32 = 0.6;
/// a lost recovery's knock-down lasts at least this (s)
pub const LOST_DOWN_S: f32 = 1.5;
/// Round 31 (docs/design/ragdoll.md "Round 31"): a knock-down begins as a failed recovery, a try. How long he tries (s): TRY_K over
/// how far past his reach the blow put his capture point (capture / reach: just past 1 tries the longest), within TRY_MIN_S..TRY_MAX_S.
/// The reviewers' "horizontal within 0.2 s, no step or bracing first": the try is the step and the arms before the fall.
pub const TRY_K: f32 = 0.5;
pub const TRY_MIN_S: f32 = 0.16;
pub const TRY_MAX_S: f32 = 0.42;
/// in a try, the assist's shares (he is losing it): the level hold (the feet's friction against the lurch), the trunk's turn (he
/// fights the topple), the upward support (his legs under him); all fade out over the try's last TRY_FADE share
pub const TRY_LEVEL: f32 = 0.3;
pub const TRY_TURN: f32 = 0.45;
pub const TRY_UP: f32 = 0.8;
pub const TRY_FADE: f32 = 0.5;

/// past this many steps' reach (capture / reach) there is no try: a giant's club, a dragon's tail (6-9 m/s) throws a man before
/// any step could start (the gauntlet: a try there only slid him on his feet a metre further)
pub const TRY_RATIO_MAX: f32 = 3.5;

/// Round 33 (docs/design/ragdoll.md "Round 33"): a try where the centre is not carried past a step (a swept leg, a walker tipped
/// over his own gait). Its length (s); the tip's speed the step is planned from, within TIP_V_MIN..TIP_V_MAX (m/s): TIP_SHARE of his
/// upper body's level velocity against his feet's; none under TIP_FROM (nothing tips him).
pub const TIP_TRY_S: f32 = 0.22;
pub const TIP_FROM: f32 = 0.25;
pub const TIP_SHARE: f32 = 0.5;
pub const TIP_V_MIN: f32 = 0.5;
pub const TIP_V_MAX: f32 = 0.9;
/// a tip try's step (m, at scale 1) at most: his own catch step, not a walk on (the blow's travel stands: the gauntlet's bar)
pub const TIP_STEP_M: f32 = 0.15;

/// Where a man tips (m/s, level) and the leg that still has the floor (0 left, 1 right: the slower foot), from his bodies `bones`
/// (their centres `coms`) and his centre's height `cz` (m): the bodies above it against his feet. None when it is under TIP_FROM.
pub fn tip_of(def: &RagdollDef, bones: &[Bone], coms: &[[f64; 3]], cz: f32) -> Option<([f32; 2], u8)> {
    let feet = foot_bodies(def)?;
    let (mut up, mut kg) = ([0.0f32; 2], 0.0f32);
    for ((d, b), c) in def.bodies.iter().zip(bones).zip(coms) {
        if (c[2] as f32) > cz {
            let m = d.mass as f32;
            up[0] += m * b.vel[0];
            up[1] += m * b.vel[1];
            kg += m;
        }
    }
    if kg <= 0.0 {
        return None;
    }
    let fv = |k: usize| [bones[feet[k]].vel[0], bones[feet[k]].vel[1]];
    let (l, r) = (fv(0), fv(1));
    let rel = [up[0] / kg - 0.5 * (l[0] + r[0]), up[1] / kg - 0.5 * (l[1] + r[1])];
    let s = dmath::sqrt(rel[0] * rel[0] + rel[1] * rel[1]);
    if s < TIP_FROM {
        return None;
    }
    let k = (s * TIP_SHARE).clamp(TIP_V_MIN, TIP_V_MAX) / s;
    let slow = (r[0] * r[0] + r[1] * r[1] < l[0] * l[0] + l[1] * l[1]) as u8;
    Some(([rel[0] * k, rel[1] * k], slow))
}

/// A try's length (s) for a capture point `capture` (m) past a step's `reach` (m); None past TRY_RATIO_MAX.
pub fn try_len(capture: f32, reach: f32) -> Option<f32> {
    let ratio = (capture / reach.max(1e-3)).max(1.0);
    (ratio <= TRY_RATIO_MAX).then(|| (TRY_K / ratio).clamp(TRY_MIN_S, TRY_MAX_S))
}

/// The assist's shares (level, turn, up) `secs` into a recovery of `total` s: 1 for a recovery; for a try its shares, fading out
/// over its last TRY_FADE.
pub fn assist_shares(rc: &Recover, secs: f32, total: f32) -> (f32, f32, f32) {
    if !rc.tries {
        return (1.0, 1.0, 1.0);
    }
    let fade = 1.0 - smooth((1.0 - TRY_FADE) * total, total, secs);
    (TRY_LEVEL * fade, TRY_TURN * fade, TRY_UP * fade)
}

/// The work the recoveries' drive did (J; this thread's, for the gauntlet and the tests: not state): the joints' torques on their
/// bodies, and the pelvis assist's external force and torque (the ground reaction's stand-in).
pub fn work() -> (f64, f64) {
    WORK.with(|w| *w.borrow())
}
pub fn reset_work() {
    WORK.with(|w| *w.borrow_mut() = (0.0, 0.0));
}
thread_local! {
    static WORK: std::cell::RefCell<(f64, f64)> = const { std::cell::RefCell::new((0.0, 0.0)) };
}
/// Adds one substep's work of `o` on bodies moving at `vel`, `angvel` over `dt` (the positive part: what the drive put in).
pub fn account(o: &Out, vel: &[[f32; 3]], angvel: &[[f32; 3]], dt: f32) {
    let (mut joints, mut assist) = (0.0f64, 0.0f64);
    for k in 0..o.torque.len() {
        joints += dot(o.torque[k], angvel[k]) as f64 * dt as f64;
        assist += dot(o.force[k], vel[k]) as f64 * dt as f64;
    }
    WORK.with(|w| {
        let mut w = w.borrow_mut();
        w.0 += joints.max(0.0);
        w.1 += assist.max(0.0);
    });
}

/// the last share of the recovery over which the drive eases into the clip's last frame and the assist holds him still
pub const SETTLE_S: f32 = 0.25;

/// A recovery in progress (RagdollState::recover; flags bit 6).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Recover {
    /// the tick it ends (the body is handed back)
    pub until: Tick,
    /// CLIPS index
    pub clip: u8,
    /// the stepping leg (0 left, 1 right)
    pub leg: u8,
    /// the blow's level direction (unit, world)
    pub dir: [f32; 2],
    /// the step's length (m) and the blow's level dv (m/s)
    pub step: f32,
    pub dv: f32,
    /// his feet at the blow (m, world) and his heading (sim radians, counter-clockwise: start_bones' yaw)
    pub origin: [f32; 3],
    pub yaw: f32,
    /// the floor's height at the step's target (m, from the cell's collision)
    pub floor: f32,
    /// round 31: a try, not a recovery. A blow that floors him begins as this: his body driven toward the stagger clip with its step
    /// and arms for a moment (`until`: the blow plus `try_len`), the assist weak (he is losing), then lost into the knock-down's
    /// reflexes (active.rs) from wherever it left him. The stream shows a knock-down from the first tick (no F_RECOVER).
    pub tries: bool,
    /// round 37: where the blow landed (HIGH_*): the torso (or unknown), the head or neck, a leg. Carried in the `tries` byte's bits
    /// 1-2 (every game's world steps the same targets).
    pub high: u8,
}

/// round 37: Recover::high's values
pub const HIGH_TORSO: u8 = 0;
pub const HIGH_HEAD: u8 = 1;
pub const HIGH_LEG: u8 = 2;

/// round 37: the struck body's part (Recover::high) by its name: the head or neck, a thigh, calf or foot, else the torso
pub fn high_of(name: &str) -> u8 {
    if name.contains("Head") || name.contains("Neck") {
        HIGH_HEAD
    } else if ["Thigh", "Calf", "Foot", "Toe"].iter().any(|k| name.contains(k)) {
        HIGH_LEG
    } else {
        HIGH_TORSO
    }
}

impl Recover {
    pub fn encode(&self, w: &mut W) {
        w.u64(self.until);
        w.u8(self.clip);
        w.u8(self.leg);
        for x in self.dir.iter().chain([self.step, self.dv].iter()).chain(self.origin.iter()).chain([self.yaw, self.floor].iter()) {
            w.f32(*x);
        }
        w.u8(self.tries as u8 | (self.high.min(3) << 1));
    }
    pub fn decode(r: &mut R) -> Result<Recover, DecodeError> {
        let (until, clip, leg) = (r.u64()?, r.u8()?, r.u8()?);
        if until == 0 || clip as usize >= CLIPS.len() || leg > 1 {
            return Err(DecodeError("a ragdoll's recovery is not canonical"));
        }
        let dir = [r.f32()?, r.f32()?];
        let (step, dv) = (r.f32()?, r.f32()?);
        let origin = [r.f32()?, r.f32()?, r.f32()?];
        let (yaw, floor) = (r.f32()?, r.f32()?);
        let b = r.u8()?;
        if b > 5 {
            return Err(DecodeError("a ragdoll's recovery is not canonical"));
        }
        let (tries, high) = (b & 1 == 1, b >> 1);
        Ok(Recover { until, clip, leg, dir, step, dv, origin, yaw, floor, tries, high })
    }
    /// his facing (unit, level) from `yaw`
    pub fn fwd(&self) -> [f32; 2] {
        let (s, c) = dmath::sin_cos(self.yaw);
        // (start_bones turns the model's +Y forward by yaw counter-clockwise)
        [-s, c]
    }
}

/// The clip for a blow along `dir` (unit, level) of level dv `dv` on a man facing `fwd`: forward staggers for a blow from
/// behind, back staggers from the front, the recoils for a light blow from the side; the size by the dv.
pub fn clip_for(dir: [f32; 2], fwd: [f32; 2], dv: f32) -> u8 {
    let c = dir[0] * fwd[0] + dir[1] * fwd[1];
    // (his right: fwd turned clockwise)
    let s = dir[0] * fwd[1] - dir[1] * fwd[0];
    if s.abs() > c.abs() * 1.4 && dv < 0.9 {
        return if s > 0.0 { 7 } else { 6 };
    }
    let size = if dv < 0.75 { 0 } else if dv < 1.05 { 1 } else { 2 };
    // (a hard blow from the side staggers back: the back clips step out sideways better than the forward lurch, measured)
    if c > 0.3 {
        size
    } else {
        3 + size
    }
}

/// The step's length (m) for a level speed `v` after the blow and the centre's height `h`: the capture point plus a margin.
pub fn step_len(v: f32, h: f32, scale: f32) -> f32 {
    (v * dmath::sqrt(h.max(0.05) / crate::active::G) + STEP_MARGIN_M * scale).max(STEP_MIN_M * scale)
}

/// A recovery for a man standing on `bones` (the blow already in their velocities) at `tick`: the clip by the blow, the step to
/// his capture point, the floor there from `ground` (x, y, from z in m -> z in m). None: the skeleton has no reaction clips.
#[allow(clippy::too_many_arguments)]
pub fn plan(def: &RagdollDef, reacts: &std::collections::BTreeMap<String, ClipSamples>, bones: &[Bone], dv: [f32; 2], yaw: f32, scale: f32, tick: Tick, ground: &dyn Fn(f32, f32, f32) -> Option<f32>) -> Option<Recover> {
    let l = dmath::sqrt(dv[0] * dv[0] + dv[1] * dv[1]);
    if l < 1e-4 || bones.len() != def.bodies.len() {
        return None;
    }
    let dir = [dv[0] / l, dv[1] / l];
    let (s, c) = dmath::sin_cos(yaw);
    let fwd = [-s, c];
    let clip = clip_for(dir, fwd, l);
    let (secs, _) = reacts.get(CLIPS[clip as usize])?;
    let (mut kg, mut cz, mut low) = (0.0f32, 0.0f32, f32::INFINITY);
    let coms = crate::impact::body_coms(def, bones);
    for ((d, b), cm) in def.bodies.iter().zip(bones).zip(&coms) {
        kg += d.mass as f32;
        cz += d.mass as f32 * cm[2] as f32;
        low = low.min(b.pos[2]);
    }
    let h = cz / kg.max(1e-3) - low;
    let root = def.root();
    // (his feet: the floor under his pelvis, from the cell's collision; the lowest body's origin is the ankle, not the floor)
    let pz = bones[root].pos[2];
    let fz = ground(bones[root].pos[0], bones[root].pos[1], pz).filter(|z| *z <= low + 0.02 && *z > low - 0.6 * scale).unwrap_or(low - ANKLE_M * scale);
    let origin = [bones[root].pos[0], bones[root].pos[1], fz];
    let fwd_clip = (clip as usize) < 3;
    let margin = if fwd_clip { STEP_MARGIN_FWD_M } else { STEP_MARGIN_M };
    let step = (step_len(l, h, scale) + (margin - STEP_MARGIN_M) * scale).min(crate::active::reach(dir, fwd, scale) + margin * scale);
    // the leg that steps: toward the blow's side; along his facing, the foot behind (it swings past the other)
    let right = [fwd[1], -fwd[0]];
    let side = dir[0] * right[0] + dir[1] * right[1];
    let rig_feet = foot_bodies(def)?;
    let along = |b: usize| (bones[b].pos[0] - origin[0]) * dir[0] + (bones[b].pos[1] - origin[1]) * dir[1];
    let leg = if side.abs() > 0.35 { (side > 0.0) as u8 } else if along(rig_feet[0]) <= along(rig_feet[1]) { 0 } else { 1 };
    let to = [origin[0] + dir[0] * step, origin[1] + dir[1] * step];
    let floor = ground(to[0], to[1], pz).filter(|z| (z - origin[2]).abs() < 0.3 * scale).unwrap_or(origin[2]);
    let len = secs.clamp(MIN_S, MAX_S);
    Some(Recover { until: tick + (len / crate::sim::DT).round().max(1.0) as Tick, clip, leg, dir, step, dv: l, origin, yaw, floor, tries: false, high: 0 })
}

fn foot_bodies(def: &RagdollDef) -> Option<[usize; 2]> {
    let side = |s: &str| def.bodies.iter().position(|b| b.name.contains(s) && b.name.contains("Foot"));
    Some([side(" L ")?, side(" R ")?])
}

fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The pelvis's way along the step at `secs` (0..1 of `step`) and its rate (1/s): braking at a constant rate from the blow's level
/// speed `dv` to rest at the step's end (the path the blow's own momentum takes when the feet stop it: the assist does not brake
/// him before his feet could), over T = 2 step / dv within BRAKE_MIN_S..BRAKE_MAX_S.
/// Round 28: the path is `path_len` (the first step and half the second: he ends between his feet); the returned u is of that.
fn step_u_of(rc: &Recover, secs: f32, scale: f32) -> (f32, f32) {
    let t_end = (2.0 * path_len(rc, scale) / rc.dv.max(0.05)).clamp(BRAKE_MIN_S, BRAKE_MAX_S);
    let x = (secs / t_end).clamp(0.0, 1.0);
    (1.0 - (1.0 - x) * (1.0 - x), if x < 1.0 { 2.0 * (1.0 - x) / t_end } else { 0.0 })
}

/// round 28: how far the follow-up foot lands past the first (m): SECOND_SHARE of the first step, plus what the reach left of his
/// capture point, at most SECOND_MAX_M (a function of the stream's fields: every game draws the same)
/// Round 29: the follow-up step closes into his stance beside the first (feet where his animation will put them at the hand-back:
/// the round-28 step *past* the first left him in a side-on lunge the hand-back turned 90 deg into a feet-together idle in two
/// frames); it goes past only by what the reach left of his capture point
pub fn second(rc: &Recover, scale: f32) -> f32 {
    let want = step_len(rc.dv, COM_H_M * scale, scale);
    (want - rc.step).max(0.0).min(SECOND_MAX_M * scale)
}

/// round 28: the pelvis's way along the blow (m): the first step and half the second
pub fn path_len(rc: &Recover, scale: f32) -> f32 {
    rc.step + 0.5 * second(rc, scale)
}

/// round 28: the clip's swing for this blow (1 full; a light blow less, toward his standing pose)
pub fn amp(rc: &Recover) -> f32 {
    (rc.dv / AMP_DV).clamp(AMP_MIN, 1.0)
}

/// round 29: the recentring's weight `secs` into a recovery of `len` s (0 until it starts, 1 from HOLD_END_S before the hand-back)
pub fn recentre(len: f32, secs: f32) -> f32 {
    smooth(len - HOLD_END_S - RECENTER_S, len - HOLD_END_S, secs)
}

/// round 29: the clip's share over his standing pose at the entry (0 at the blow, 1 from ENTER_S)
pub fn enter(secs: f32) -> f32 {
    smooth(0.0, ENTER_S, secs)
}

/// round 28: the clip's own time `secs` into a recovery of `len` s: the whole clip played by `len - SETTLE_S` (faster when it is
/// longer, never slower than its own speed), then its last frame
pub fn clip_time(clip_s: f32, len: f32, secs: f32) -> f32 {
    let rate = (clip_s / (len - SETTLE_S - HOLD_END_S).max(0.1)).max(1.0);
    (secs * rate).clamp(0.0, clip_s)
}

/// the braking's length (s)
pub const BRAKE_MIN_S: f32 = 0.3;
pub const BRAKE_MAX_S: f32 = 0.9;

/// The standing pose (Skeleton::stand: model-space frames at scale 1 and the lift that puts the lowest collider on the floor).
pub type Stand = (Vec<([f64; 3], [f64; 4])>, f32);

/// The clip's pose `secs` into the recovery, laid where the step has taken his feet, facing his heading: each body's target (m,
/// rotation). The clip plays at its own speed; past `len - SETTLE_S` it holds the frame it reaches there. Round 26: over the last
/// RECENTER_S the pose eases from the clip's into his standing pose (`stand`: what his animation draws at the hand-back, so the
/// hand-back is no pop), and while the blow is absorbed the pose sinks by `dip` (the knees give: the pelvis assist only lifts).
pub fn targets(def: &RagdollDef, samples: &ClipSamples, stand: Option<&Stand>, rc: &Recover, secs: f32, scale: f32) -> Vec<Bone> {
    let (clip_s, frames) = samples;
    let n = frames.len();
    let len = clip_s.clamp(MIN_S, MAX_S);
    let tc = clip_time(*clip_s, len, secs);
    let x = tc / clip_s.max(1e-3) * n as f32;
    let k = (x as usize).min(n - 1);
    let k1 = (k + 1).min(n - 1);
    let f = (x - k as f32).clamp(0.0, 1.0) as f64;
    let s = if crate::ragdoll::unit_scale(scale) { 1.0 } else { scale as f64 };
    let (a, b) = (&frames[k].0, &frames[k1].0);
    let slerp = |qa: [f64; 4], qb: [f64; 4], f: f64| {
        let d = qa[0] * qb[0] + qa[1] * qb[1] + qa[2] * qb[2] + qa[3] * qb[3];
        let sg = if d < 0.0 { -1.0 } else { 1.0 };
        let mut q = [0.0f64; 4];
        for i in 0..4 {
            q[i] = qa[i] * (1.0 - f) + qb[i] * sg * f;
        }
        let m = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt().max(1e-9);
        [q[0] / m, q[1] / m, q[2] / m, q[3] / m]
    };
    let lerp3 = |pa: [f64; 3], pb: [f64; 3], f: f64| [pa[0] * (1.0 - f) + pb[0] * f, pa[1] * (1.0 - f) + pb[1] * f, pa[2] * (1.0 - f) + pb[2] * f];
    let mut lift = (frames[k].1 as f64 * (1.0 - f) + frames[k1].1 as f64 * f) as f32;
    // (the recentring's weight: 0 until len - RECENTER_S, 1 at len; round 28: a light blow's clip is played partly toward his
    // standing pose all along, 1 - amp of the way)
    let rw = recentre(len, secs) as f64;
    let rw = 1.0 - (1.0 - rw) * amp(rc) as f64;
    // (round 29: and from his standing pose into the clip over ENTER_S: the body starts in his animated pose, not the clip's frame 0)
    let rw = 1.0 - (1.0 - rw) * enter(secs) as f64;
    let st = stand.filter(|st| st.0.len() == a.len() && rw > 0.0);
    let pose: Vec<([f64; 3], [f64; 4])> = a
        .iter()
        .zip(b)
        .enumerate()
        .map(|(i, (&(pa, qa), &(pb, qb)))| {
            let (mut p, mut q) = (lerp3(pa, pb, f), slerp(qa, qb, f));
            if let Some(st) = st {
                p = lerp3(p, st.0[i].0, rw);
                q = slerp(q, st.0[i].1, rw);
            }
            ([p[0] * s, p[1] * s, p[2] * s], q)
        })
        .collect();
    if let Some(st) = st {
        lift += (st.1 - lift) * rw as f32;
    }
    // round 37 (the reviewer: "every blow gets the same flinch: double over, hand to the belly"): the back staggers are the engine's
    // winded doubling-up; a blow from the front snaps the chest back first. Their upper body (above the pelvis) is his standing
    // pose's on the clip's pelvis for CALM_UNTIL_S, then eases to CALM_KEEP of it: the lean along the blow (`lean`) reads, the hand
    // stays off the belly until he has caught himself
    let mut pose = pose;
    let cw = calm(rc, secs) as f64;
    if let (true, Some(st)) = (cw > 0.0, stand.filter(|st| st.0.len() == pose.len())) {
        let root = def.root();
        let qm = |a: [f64; 4], b: [f64; 4]| [a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1], a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0], a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3], a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2]];
        let cj = |q: [f64; 4]| [-q[0], -q[1], -q[2], q[3]];
        let rot = |q: [f64; 4], v: [f64; 3]| {
            let r = qm(qm(q, [v[0], v[1], v[2], 0.0]), cj(q));
            [r[0], r[1], r[2]]
        };
        let (pc, qc) = pose[root];
        let (ps, qs) = (st.0[root].0.map(|x| x * s), st.0[root].1);
        for (i, d) in def.bodies.iter().enumerate() {
            if i == root || ["Thigh", "Calf", "Foot", "Toe"].iter().any(|k| d.name.contains(k)) {
                continue;
            }
            let (psi, qsi) = (st.0[i].0.map(|x| x * s), st.0[i].1);
            let rq = qm(cj(qs), qsi);
            let rp = rot(cj(qs), [psi[0] - ps[0], psi[1] - ps[1], psi[2] - ps[2]]);
            let tq = qm(qc, rq);
            let tp0 = rot(qc, rp);
            let tp = [pc[0] + tp0[0], pc[1] + tp0[1], pc[2] + tp0[2]];
            pose[i] = (lerp3(pose[i].0, tp, cw), slerp(pose[i].1, tq, cw));
        }
    }
    let lift = lift * s as f32 - dip(rc, secs, len) * scale;
    let (u, _) = step_u_of(rc, secs, scale);
    let pl = path_len(rc, scale);
    let feet = Vec3::new((rc.origin[0] + rc.dir[0] * pl * u) * crate::phys::UNITS_PER_M, (rc.origin[1] + rc.dir[1] * pl * u) * crate::phys::UNITS_PER_M, (rc.origin[2] + lift) * crate::phys::UNITS_PER_M);
    let mut out = def.bones_at(&pose, feet, rc.yaw, Vec3::ZERO);
    // (the cap eases from TILT_CAP_DEG while the blow carries him to TILT_LATE_DEG once his step is under him)
    upright(def, &mut out, TILT_CAP_DEG + (TILT_LATE_DEG - TILT_CAP_DEG) * smooth(0.40, 0.65, secs));
    // (round 26: once the steps land, the pose is laid with his pelvis over his feet: the clip's pelvis sits off its own feet,
    // which the steps do not follow, and tracked off the support it read as a plank on the trailing leg)
    let wins = step_windows(rc);
    let (first_end, second_end) = (wins[rc.leg as usize].1, wins[1 - rc.leg as usize].1);
    let w = smooth(first_end - 0.05, second_end, secs);
    let root = def.root();
    let mut d = [0.0f32; 2];
    if w > 0.0 {
        let sup = [rc.origin[0] + rc.dir[0] * (pl + 0.04 * scale), rc.origin[1] + rc.dir[1] * (pl + 0.04 * scale)];
        d = [(sup[0] - out[root].pos[0]) * w, (sup[1] - out[root].pos[1]) * w];
    }
    // round 28: his weight over the standing foot while the other swings, then over the stepped foot as it takes him, then
    // between them (across the blow only: along it the step's path is the weight's)
    let sh = shift(rc, secs) * SHIFT_M * scale;
    if sh != 0.0 {
        let fwd = rc.fwd();
        let right = [fwd[1], -fwd[0]];
        // (the standing foot's side: the stepping leg's other; across the blow)
        let side = if rc.leg == 0 { 1.0 } else { -1.0 };
        let o = [right[0] * side, right[1] * side];
        let al = o[0] * rc.dir[0] + o[1] * rc.dir[1];
        let a = [o[0] - rc.dir[0] * al, o[1] - rc.dir[1] * al];
        d[0] += a[0] * sh;
        d[1] += a[1] * sh;
    }
    if d != [0.0; 2] {
        for b in out.iter_mut() {
            b.pos[0] += d[0];
            b.pos[1] += d[1];
        }
    }
    // round 28: the head held level: the share HEAD_STAB of the trunk's tilt (pelvis to head) taken off the head's turn
    stabilise_head(def, &mut out, HEAD_STAB);
    // round 37: a blow to the head snaps it along the blow (the neck gives first), over the lean's carry
    let hs = head_snap(rc, secs);
    if hs != 0.0 {
        let axis = cross([0.0, 0.0, 1.0], [rc.dir[0], rc.dir[1], 0.0]);
        for (d, b) in def.bodies.iter().zip(out.iter_mut()) {
            if d.name.contains("Head") || d.name.contains("Neck") {
                b.rot = turn(b.rot, axis, if d.name.contains("Head") { hs } else { 0.5 * hs });
            }
        }
    }
    out
}

/// round 37: the standing upper body's share over a back stagger's (the winded doubling-up) `secs` after the blow: all of it
/// until CALM_UNTIL_S, CALM_KEEP of it from CALM_GONE_S; none for the forward staggers and the recoils (a lurch from behind, a
/// twist from the side are the blow's own)
pub fn calm(rc: &Recover, secs: f32) -> f32 {
    if !(3..6).contains(&(rc.clip as usize)) || rc.tries || old_reaction() {
        return 0.0;
    }
    1.0 - (1.0 - CALM_KEEP) * smooth(CALM_UNTIL_S, CALM_GONE_S, secs)
}
static OLD_REACTION: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Round 36's reactions (no calm, no snap, no head snap, the leg blow carried as the chest) for this process: the A/B test only.
pub fn set_old_reaction(old: bool) {
    OLD_REACTION.store(old, core::sync::atomic::Ordering::Relaxed);
}
fn old_reaction() -> bool {
    OLD_REACTION.load(core::sync::atomic::Ordering::Relaxed)
}
pub const CALM_UNTIL_S: f32 = 0.35;
pub const CALM_GONE_S: f32 = 0.75;
pub const CALM_KEEP: f32 = 0.5;

/// round 37: a head blow's snap of the head along the blow (deg) `secs` after it: by the blow's size, in by 0.07 s, gone by 0.45 s
pub fn head_snap(rc: &Recover, secs: f32) -> f32 {
    if rc.high != HIGH_HEAD || old_reaction() {
        return 0.0;
    }
    HEAD_SNAP_DEG * size(rc).max(LIGHT_SIZE) * smooth(0.0, 0.07, secs) * (1.0 - smooth(0.18, 0.45, secs))
}
pub const HEAD_SNAP_DEG: f32 = 22.0;
/// round 37: a blow from the front carries the chest back this much further (deg x size), longer: the snap back
pub const SNAP_DEG: f32 = 9.0;
/// round 37: a leg blow carries the trunk less (a share of the lean): it takes his leg, not his chest
pub const LEG_CARRY: f32 = 0.5;

/// round 28: the weight shift (+1 over the standing foot, -1 over the stepped one) `secs` after the blow
pub fn shift(rc: &Recover, secs: f32) -> f32 {
    let wins = step_windows(rc);
    let (a, b) = wins[rc.leg as usize];
    let (c, e) = wins[1 - rc.leg as usize];
    let over_stance = smooth(0.0, a + 0.08, secs) * (1.0 - smooth(b - 0.10, b + 0.02, secs));
    let over_step = smooth(b - 0.08, b + 0.04, secs) * (1.0 - smooth(c + 0.05, e, secs));
    over_stance - 0.8 * over_step
}

/// round 28: the head turned back toward level by `share` of the trunk's tilt (the vestibular reflex: the eyes stay level while the
/// body sways), about the head body's own origin (the neck's top)
pub fn stabilise_head(def: &RagdollDef, tg: &mut [Bone], share: f32) {
    let root = def.root();
    let Some(head) = def.bodies.iter().position(|b| b.name.contains("Head")) else { return };
    let up = sub(tg[head].pos, tg[root].pos);
    let l = len(up);
    if l < 1e-4 {
        return;
    }
    let tilt = dmath::acos((up[2] / l).clamp(-1.0, 1.0));
    let Some(axis) = unit(cross(up, [0.0, 0.0, 1.0])) else { return };
    let (sn, cs) = dmath::sin_cos(0.5 * share * tilt);
    tg[head].rot = qmul([axis[0] * sn, axis[1] * sn, axis[2] * sn, cs], tg[head].rot);
}

/// round 28: his feet (level, m) where the recovery's first frame laid them: the swings' starts (`control`'s `feet0`)
pub fn feet_at_start(def: &RagdollDef, samples: &ClipSamples, stand: Option<&Stand>, rc: &Recover, scale: f32) -> Option<[[f32; 2]; 2]> {
    let f = foot_bodies(def)?;
    let tg = targets(def, samples, stand, rc, 0.0, scale);
    Some([[tg[f[0]].pos[0], tg[f[0]].pos[1]], [tg[f[1]].pos[0], tg[f[1]].pos[1]]])
}

/// round 29: his feet (level, m) in the pose he is handed back in (the targets at the hand-back: his standing pose where the steps
/// end): both steps land there, so his animation resumes on the feet he stands on
pub fn feet_at_end(def: &RagdollDef, samples: &ClipSamples, stand: Option<&Stand>, rc: &Recover, scale: f32) -> Option<[[f32; 2]; 2]> {
    let f = foot_bodies(def)?;
    let len = samples.0.clamp(MIN_S, MAX_S);
    let tg = targets(def, samples, stand, rc, len, scale);
    Some([[tg[f[0]].pos[0], tg[f[0]].pos[1]], [tg[f[1]].pos[0], tg[f[1]].pos[1]]])
}

/// round 26: the engine's forward staggers fold him 40-59 deg over his hips (the clip's own hunch: tracked, it is a man pitching
/// onto his face, and half the shoves from behind were lost to it). The pose's upper body (all but the legs) is turned about the
/// pelvis back to TILT_CAP_DEG from upright, keeping the clip's bends within it.
pub fn upright(def: &RagdollDef, tg: &mut [Bone], cap_deg: f32) {
    let root = def.root();
    let Some(head) = def.bodies.iter().position(|b| b.name.contains("Head")) else { return };
    let p = tg[root].pos;
    let up = sub(tg[head].pos, p);
    let l = len(up);
    if l < 1e-4 {
        return;
    }
    let tilt = dmath::acos((up[2] / l).clamp(-1.0, 1.0)) * 180.0 / core::f32::consts::PI;
    let excess = tilt - cap_deg;
    let Some(axis) = unit(cross([0.0, 0.0, 1.0], [up[0], up[1], 0.0])) else { return };
    if excess <= 0.0 {
        return;
    }
    let (sn, cs) = dmath::sin_cos(-0.5 * excess * core::f32::consts::PI / 180.0);
    let q = [axis[0] * sn, axis[1] * sn, axis[2] * sn, cs];
    for (d, b) in def.bodies.iter().zip(tg.iter_mut()) {
        if ["Thigh", "Calf", "Foot", "Toe"].iter().any(|k| d.name.contains(k)) {
            continue;
        }
        b.rot = qmul(q, b.rot);
        b.pos = add(p, qrot(q, sub(b.pos, p)));
    }
}

/// v turned by the unit quaternion q
fn qrot(q: [f32; 4], v: V) -> V {
    let r = qmul(qmul(q, [v[0], v[1], v[2], 0.0]), conj(q));
    [r[0], r[1], r[2]]
}
/// round 26: the most the pose's trunk leans from upright (deg; the clip's hunch past it is turned back)
pub const TILT_CAP_DEG: f32 = 26.0;
/// round 26: and once his step is under him (a man who has caught himself stands over his feet: the back staggers' hunch toward
/// the attacker read as a plank leaning on the air)
pub const TILT_LATE_DEG: f32 = 10.0;

/// The response's size by the blow (round 26: a warhammer is not a sword): 1 at a level dv of 1 m/s, within 0.5..2.
pub fn size(rc: &Recover) -> f32 {
    (rc.dv / SIZE_DV).clamp(0.5, 2.0)
}
pub const SIZE_DV: f32 = 1.0;
/// round 29: the least size a blow's lean and arm swing are drawn at (the reviewer: ordinary sword hits showed almost no reaction)
pub const LIGHT_SIZE: f32 = 0.75;

/// How far his pose sinks while he absorbs the blow (m at scale 1): the knees give over the first step, and come back up through
/// the recentring.
pub fn dip(rc: &Recover, secs: f32, len: f32) -> f32 {
    DIP_M * size(rc) * smooth(0.06, 0.30, secs) * (1.0 - recentre(len, secs))
}

/// The trunk's lean (deg; positive: along the blow) `secs` after it: carried with the blow first (the blow moves the chest before
/// the feet can), then a small counter-lean as the step lands under him, gone before the recentring. A shove from behind is
/// already the forward stagger clip's lean: half the carry.
pub fn lean(rc: &Recover, secs: f32) -> f32 {
    let carry = if (rc.clip as usize) < 3 { 0.5 } else { 1.0 };
    // (round 37: a blow at his legs carries the trunk less; a blow from the front, a back stagger's, snaps the chest back further
    // and holds it a little longer: the doubling-up comes after, `calm`)
    let carry = carry * if rc.high == HIGH_LEG && !old_reaction() { LEG_CARRY } else { 1.0 };
    let (snap, until) = if calm(rc, 0.0) > 0.0 && rc.high != HIGH_LEG && !old_reaction() { (SNAP_DEG, 0.10) } else { (0.0, 0.0) };
    // (round 29: an ordinary sword or fist blow, dv 0.3-0.4 m/s, leans him at least LIGHT_SIZE's worth: readable, not a twitch)
    let with = (LEAN_WITH_DEG * carry + snap) * size(rc).max(LIGHT_SIZE) * smooth(0.0, 0.06, secs) * (1.0 - smooth(0.14 + until, 0.38 + until, secs));
    let back = LEAN_BACK_DEG * size(rc) * smooth(0.28, 0.45, secs) * (1.0 - smooth(0.55, 0.85, secs));
    with - back
}

/// The arms' counter-swing (of ARM_DEG x size; signed): thrown toward where the blow came from as the trunk is carried with it (a
/// man windmills against the fall), and out from the sides. Round 28: a damped swing, not a held throw: up by ~0.13 s, back through
/// the clip's arms and past (as his weight comes back over the step), a smaller swing again, settled by ~1.2 s.
pub fn arm_swing(secs: f32) -> f32 {
    if secs <= 0.0 {
        return 0.0;
    }
    let t = secs - 0.13;
    // (normalised so the first peak is ~1)
    smooth(0.0, 0.13, secs) * dmath::exp(-secs.max(0.13) / ARM_TAU_S) * dmath::cos(2.0 * core::f32::consts::PI * ARM_HZ * t.max(0.0)) / dmath::exp(-0.13 / ARM_TAU_S) * (1.0 - smooth(1.0, 1.35, secs))
}

/// round 28: the trunk's sway through the hold (deg: pitch along the blow, roll across it), `secs` after the blow of a `total` s
/// recovery: a decaying swing over his new support, gone by the recentring
pub fn sway(rc: &Recover, secs: f32, total: f32) -> (f32, f32) {
    let t = secs - SWAY_FROM_S;
    if t <= 0.0 {
        return (0.0, 0.0);
    }
    let env = size(rc).clamp(0.8, 1.3) * dmath::exp(-t / SWAY_TAU_S) * smooth(0.0, 0.15, t) * (1.0 - recentre(total, secs));
    let ph = 2.0 * core::f32::consts::PI * SWAY_HZ * t;
    (SWAY_DEG * env * dmath::sin(ph), SWAY_ROLL_DEG * env * dmath::sin(ph + 1.3))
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
/// the rotation vector (axis x angle) of a unit quaternion, on the short arc
fn rotvec(q: [f32; 4]) -> V {
    let q = if q[3] < 0.0 { [-q[0], -q[1], -q[2], -q[3]] } else { q };
    let s = dmath::sqrt(q[0] * q[0] + q[1] * q[1] + q[2] * q[2]);
    if s < 1e-7 {
        return [2.0 * q[0], 2.0 * q[1], 2.0 * q[2]];
    }
    let a = 2.0 * dmath::atan2(s, q[3]);
    [q[0] / s * a, q[1] / s * a, q[2] / s * a]
}
/// q turned by `deg` about `axis` (unit) in world
fn turn(q: [f32; 4], axis: V, deg: f32) -> [f32; 4] {
    let (s, c) = dmath::sin_cos(0.5 * deg * core::f32::consts::PI / 180.0);
    qmul([axis[0] * s, axis[1] * s, axis[2] * s, c], q)
}

/// What the controller puts on the bodies this substep: torques (N m) and forces (N) per body, world axes.
pub struct Out {
    pub torque: Vec<V>,
    pub force: Vec<V>,
}

/// Is the recovery lost (the trunk LOST_DEG off the clip's, or past LOST_COS from upright, or the pelvis LOST_M from the step's
/// path)? `tg`: the clip's pose now (`targets`).
pub fn lost(rig: &Rig, rc: &Recover, secs: f32, pos: &[[f32; 3]], tg: &[Bone], scale: f32) -> bool {
    let (Some(up), Some(want)) = (unit(sub(pos[rig.head], pos[rig.pelvis])), unit(sub(tg[rig.head].pos, tg[rig.pelvis].pos))) else { return true };
    if up[2] < LOST_COS || dot(up, want) < dmath::cos(LOST_DEG * core::f32::consts::PI / 180.0) {
        return true;
    }
    let (u, _) = step_u_of(rc, secs, scale);
    let pl = path_len(rc, scale);
    let want = [rc.origin[0] + rc.dir[0] * pl * u, rc.origin[1] + rc.dir[1] * pl * u];
    let d = [pos[rig.pelvis][0] - want[0], pos[rig.pelvis][1] - want[1]];
    dmath::sqrt(d[0] * d[0] + d[1] * d[1]) > LOST_M * scale
}

/// The steps' windows (s after the blow) per leg [left, right]: the stepping leg's, then the other's. A shove from behind steps sooner.
pub fn step_windows(rc: &Recover) -> [(f32, f32); 2] {
    let first = (STEP_FROM_S, if (rc.clip as usize) < 3 { STEP_END_FWD_S } else { STEP_END_S });
    let second = (first.1 - 0.08, first.1 - 0.08 + (STEP2_END_S - STEP2_FROM_S));
    if rc.leg == 0 {
        [first, second]
    } else {
        [second, first]
    }
}

/// The recovery's torques and forces `secs` after the blow (of `total` s, the blow to the hand-back) toward the clip's pose `tg`
/// (`targets`).
#[allow(clippy::too_many_arguments)]
/// Round 28: `feet0`, his feet where the recovery laid them at the blow (`feet_at_start`): each swing starts there (it started at
/// his stance's half width beside the pelvis, which the clip's first frame does not stand on, and a foot first slid back to it).
#[allow(clippy::too_many_arguments)]
/// Round 29: `end`, the targets at the hand-back (`targets` at `total`: his standing pose where the steps end): each step lands on
/// its foot's place there, and a planted foot is held at its turn there (flat).
pub fn control(def: &RagdollDef, rig: &Rig, rc: &Recover, secs: f32, total: f32, tg: &[Bone], now: &Now, scale: f32, feet0: Option<[[f32; 2]; 2]>, end_tg: Option<&[Bone]>) -> Out {
    let feet_b = foot_bodies(def);
    let feet1 = match (end_tg, feet_b) {
        (Some(e), Some(f)) if e.len() == def.bodies.len() => Some([[e[f[0]].pos[0], e[f[0]].pos[1]], [e[f[1]].pos[0], e[f[1]].pos[1]]]),
        _ => None,
    };
    let n = def.bodies.len();
    let mut out = Out { torque: vec![[0.0; 3]; n], force: vec![[0.0; 3]; n] };
    let w = 2.0 * core::f32::consts::PI * DRIVE_HZ;
    // round 26: the arms' counter-swing laid on the clip's arms (each arm's bodies turned together in the world, so the elbow and
    // wrist keep the clip's bend): toward where the blow came from, and out from his sides
    let fwd2 = rc.fwd();
    let fwd = [fwd2[0], fwd2[1], 0.0];
    let right = [fwd2[1], -fwd2[0], 0.0];
    let axis = cross([0.0, 0.0, 1.0], [rc.dir[0], rc.dir[1], 0.0]);
    // (round 28: each arm its own swing: the arm on the blow's far side a beat later and smaller; out from the side only while it
    // swings out)
    let blow_right = rc.dir[0] * right[0] + rc.dir[1] * right[1];
    let tgv;
    let tg: &[Bone] = if secs > 0.0 && secs < 1.4 {
        let mut v = tg.to_vec();
        for (side, arm) in rig.arms.iter().enumerate() {
            let out_sign = if side == 0 { 1.0 } else { -1.0 };
            // (the blow pushes toward its far side: the arm there is the one the push carries; the near arm leads)
            let far = (side == 1) == (blow_right > 0.0);
            if rc.tries && !crate::active::old_arms() {
                // round 36 (the round-34 run's reviewer, worst finding: "arms go out in a T before every sword knock-down", both arms at
                // shoulder height at once): a try swung both arms back toward the blow and out from the sides at the knock-down's size
                // (x2: 64 deg back, 20 out). Now one arm reaches along the fall (the side he falls to), the other keeps the counter-swing
                // at a recovery's size (x1 at most) a beat later and comes in across his chest; neither turns out from his side.
                let k = smooth(0.0, TRY_ARM_RISE_S, secs) * size(rc).min(TRY_ARM_SIZE);
                for &b in arm {
                    v[b].rot = if far {
                        turn(v[b].rot, axis, -TRY_REACH_DEG * k)
                    } else {
                        let sw = arm_swing(secs - ARM_FAR_LAG_S) * size(rc).min(TRY_ARM_SIZE);
                        turn(turn(v[b].rot, axis, ARM_DEG * sw), fwd, -out_sign * TRY_GUARD_IN_DEG * k)
                    };
                }
                continue;
            }
            let (lag, share) = if far { (ARM_FAR_LAG_S, ARM_FAR_SHARE) } else { (0.0, 1.0) };
            let sw = arm_swing(secs - lag) * share * size(rc).max(LIGHT_SIZE);
            if sw == 0.0 {
                continue;
            }
            for &b in arm {
                v[b].rot = turn(turn(v[b].rot, axis, ARM_DEG * sw), fwd, out_sign * ARM_OUT_DEG * sw.max(0.0));
            }
        }
        tgv = v;
        &tgv
    } else {
        tg
    };
    let (pitch, roll) = sway(rc, secs, total);
    let dir3 = [rc.dir[0], rc.dir[1], 0.0];
    // the legs' IK weights: the stepping leg through its swing, the other through the follow-up step; round 26: a foot that has
    // stepped stays planted on its floor point (PLANT_W) until the recentring hands the legs back to the standing pose
    let plant_out = 1.0 - recentre(total, secs);
    let wins = step_windows(rc);
    let win = |a: f32, b: f32| smooth(a, a + 0.04, secs) * (1.0 - smooth(b - 0.04, b, secs)) + PLANT_W * smooth(b - 0.04, b, secs) * plant_out;
    let ik = [win(wins[0].0, wins[0].1), win(wins[1].0, wins[1].1)];
    // ---- every joint toward the clip's relative turn (the tone's PD at DRIVE_HZ on active.rs's per-joint inertia and strengths)
    for (ji, j) in def.joints.iter().enumerate() {
        let (a, b) = (j.a, j.b);
        // the distal body (the child of the other in the rig's tree) and the leg it may belong to
        let d = if rig.parent[a].is_some_and(|p| p.0 == b) { a } else { b };
        let mut s = 1.0f32;
        for (li, leg) in rig.legs.iter().enumerate() {
            if d == leg[0] || d == leg[1] {
                s *= 1.0 - ik[li];
            }
        }
        if s <= 0.0 {
            continue;
        }
        let rel0 = qmul(conj(tg[a].rot), tg[b].rot);
        let mut want = qmul(now_rot(now, a), rel0);
        if d == rig.head {
            // round 28: the head held level against the tilt and sway the pose's targets do not carry (the lean and sway are world
            // turns of the trunk, below): HEAD_STAB of the turn from his trunk's line now to the pose's taken off
            if let (Some(un), Some(ut)) = (unit(sub(now.pos[rig.head], now.pos[rig.pelvis])), unit(sub(tg[rig.head].pos, tg[rig.pelvis].pos))) {
                if let Some(ax) = unit(cross(un, ut)) {
                    let ang = dmath::acos(dot(un, ut).clamp(-1.0, 1.0)) * 180.0 / core::f32::consts::PI;
                    want = turn(want, ax, HEAD_STAB * ang);
                }
            }
        }
        let e = rotvec(qmul(want, conj(now_rot(now, b))));
        let i = rig.inertia[ji];
        let rel = sub(now.angvel[b], now.angvel[a]);
        let mut t = sub(mul(e, s * i * w * w), mul(rel, s * 2.0 * i * w));
        let l = len(t);
        // (the ankles: a standing man's balance is mostly theirs; active.rs's 0.3 N m/kg is a limp foot's)
        let ankle = rig.legs.iter().any(|l| d == l[2]);
        let cap = s * if ankle { ANKLE_NM_PER_KG * rig.kg } else { rig.cap[ji] * DRIVE_CAP };
        if l > cap {
            t = mul(t, cap / l);
        }
        out.torque[b] = add(out.torque[b], t);
        out.torque[a] = sub(out.torque[a], t);
    }
    // ---- the steps: two-bone IK of each stepping leg onto its floor point (the knee bending forward)
    let end = [rc.origin[0] + rc.dir[0] * rc.step, rc.origin[1] + rc.dir[1] * rc.step];
    for (li, leg) in rig.legs.iter().enumerate() {
        if ik[li] <= 0.0 {
            continue;
        }
        let (a, b) = wins[li];
        let u = ((secs - a) / (b - a)).clamp(0.0, 1.0);
        let side = if li == 0 { -1.0 } else { 1.0 };
        let half = STANCE_HALF_M * scale * side;
        // from where the foot stood (his feet at the blow, the stance's half width out) to its place beside the step's end
        let from = feet0.map_or([rc.origin[0] + right[0] * half, rc.origin[1] + right[1] * half], |f| f[li]);
        // (round 28: the follow-up foot steps past the first by `second`: a second, corrective step, not a closing-up)
        let past = if li == rc.leg as usize { 0.04 * scale } else { 0.04 * scale + second(rc, scale) };
        // (round 29: into his stance at the hand-back, `feet1`: the follow-up closes beside the first)
        let to = feet1.map_or([end[0] + right[0] * half + rc.dir[0] * past, end[1] + right[1] * half + rc.dir[1] * past], |f| f[li]);
        let e = u * u * (3.0 - 2.0 * u);
        // (round 26: the swing's lift by the step's length: a short step barely clears the floor)
        let follow = if li == rc.leg as usize { 1.0 } else { 0.85 };
        let lift = follow * STEP_LIFT_M * scale * (0.35 + 0.65 * (rc.step / (0.45 * scale)).min(1.0)) * dmath::sin(core::f32::consts::PI * u);
        let z0 = rc.origin[2] + (rc.floor - rc.origin[2]) * e;
        let target = [from[0] + (to[0] - from[0]) * e, from[1] + (to[1] - from[1]) * e, z0 + ANKLE_M * scale + lift];
        let hip = now.pos[leg[0]];
        let (l1, l2) = (len(sub(now.pos[leg[1]], now.pos[leg[0]])), len(sub(now.pos[leg[2]], now.pos[leg[1]])));
        let dvec = sub(target, hip);
        let dl = len(dvec).clamp(0.05, (l1 + l2) * 0.999);
        let Some(dn) = unit(dvec) else { continue };
        let ca = ((l1 * l1 + dl * dl - l2 * l2) / (2.0 * l1 * dl)).clamp(-1.0, 1.0);
        let ang = dmath::acos(ca);
        // the knee's way: forward, across the reach
        let Some(p) = unit(sub(fwd, mul(dn, dot(fwd, dn)))) else { continue };
        let (sa, cs) = dmath::sin_cos(ang);
        let thigh = add(mul(dn, cs), mul(p, sa));
        let knee = add(hip, mul(thigh, l1));
        let Some(calf) = unit(sub(target, knee)) else { continue };
        aim(rig, now, &mut out.torque, leg[0], thigh, ik[li]);
        aim(rig, now, &mut out.torque, leg[1], calf, ik[li]);
        // round 28: the swinging foot carried along its arc (an external force on the foot toward the arc's point and its speed,
        // capped: the stand-in for the stance leg taking his weight off it, as the pelvis assist stands in for the ground's push).
        // Without it a loaded foot dragged along the floor (feet rise 0.04 m in the shoves from behind: one sliding "step" the
        // reviewer saw jump rather than travel, and no second step)
        if u > 0.0 && u < 1.0 {
            let du = 1.0 / (b - a).max(0.05);
            let de = 6.0 * u * (1.0 - u) * du;
            let dlift = follow * STEP_LIFT_M * scale * (0.35 + 0.65 * (rc.step / (0.45 * scale)).min(1.0)) * core::f32::consts::PI * du * dmath::cos(core::f32::consts::PI * u);
            let vt = [(to[0] - from[0]) * de, (to[1] - from[1]) * de, (rc.floor - rc.origin[2]) * de + dlift];
            let swing = smooth(a, a + 0.04, secs) * (1.0 - smooth(b - 0.04, b, secs));
            let wf = 2.0 * core::f32::consts::PI * FOOT_HZ;
            let m = FOOT_KG_SHARE * rig.kg;
            let f = leg[2];
            let mut fz = add(mul(sub(target, now.pos[f]), m * wf * wf), mul(sub(vt, now.vel[f]), m * 2.0 * wf));
            // (level and up capped apart, so the step's reach does not use up the lift; the lower leg's weight carried while it swings)
            let lv = dmath::sqrt(fz[0] * fz[0] + fz[1] * fz[1]);
            let cap = FOOT_N_PER_KG * rig.kg;
            if lv > cap {
                fz[0] *= cap / lv;
                fz[1] *= cap / lv;
            }
            fz[2] = (fz[2] + FOOT_CARRY_KG_SHARE * rig.kg * crate::active::G).clamp(-0.5 * cap, FOOT_UP_N_PER_KG * rig.kg);
            out.force[f] = add(out.force[f], mul(fz, swing));
        }
    }
    // ---- round 29: the feet flat. A planted foot held at its turn in the hand-back pose (his standing pose's: heel down) in the world,
    // the swinging foot's toes raised over its swing's end so it lands heel first, then lowered flat (the stance's ankle: a man's
    // weight goes through his heel and the ball of his foot, not his toes)
    if let (Some(e), Some(_)) = (end_tg, feet_b) {
        for (li, leg) in rig.legs.iter().enumerate() {
            let f = leg[2];
            let Some((pa, ji)) = rig.parent[f] else { continue };
            let (a, b) = wins[li];
            let swing = smooth(a, a + 0.04, secs) * (1.0 - smooth(b - 0.04, b, secs));
            let heel = smooth(a + 0.6 * (b - a), b - 0.03, secs) * (1.0 - smooth(b - 0.01, b + 0.08, secs));
            let wgt = (1.0 - swing).max(0.7 * heel);
            if wgt <= 0.0 {
                continue;
            }
            let want = turn(e[f].rot, right, HEEL_DEG * heel);
            let er = rotvec(qmul(want, conj(now_rot(now, f))));
            let i = rig.inertia[ji];
            let wf = 2.0 * core::f32::consts::PI * FOOT_FLAT_HZ;
            let mut t = sub(mul(er, wgt * i * wf * wf), mul(sub(now.angvel[f], now.angvel[pa]), wgt * 2.0 * i * wf));
            let l = len(t);
            let cap = wgt * ANKLE_NM_PER_KG * rig.kg;
            if l > cap {
                t = mul(t, cap / l);
            }
            out.torque[f] = add(out.torque[f], t);
            out.torque[pa] = sub(out.torque[pa], t);
        }
    }
    // ---- the pelvis assist: toward the clip's pelvis where the step has him, and turned toward the clip's pelvis leaning into the blow
    let kg = rig.kg;
    let p = rig.pelvis;
    let wa = 2.0 * core::f32::consts::PI * ASSIST_HZ;
    let (_, du) = step_u_of(rc, secs, scale);
    let pl = path_len(rc, scale);
    let vt = [rc.dir[0] * pl * du, rc.dir[1] * pl * du, 0.0];
    let ep = sub(tg[p].pos, now.pos[p]);
    let ev = sub(vt, now.vel[p]);
    let mut f = add(mul(ep, kg * wa * wa), mul(ev, kg * 2.0 * ASSIST_ZETA * wa));
    let lv = dmath::sqrt(f[0] * f[0] + f[1] * f[1]);
    let (s_level, s_turn, s_up) = assist_shares(rc, secs, total);
    let cap = ASSIST_LEVEL_G * s_level * kg * crate::active::G;
    if lv > cap {
        f[0] *= cap / lv;
        f[1] *= cap / lv;
    }
    f[2] = f[2].clamp(0.0, ASSIST_UP_G * s_up * kg * crate::active::G);
    out.force[p] = f;
    // (round 26: positive about z x dir tips him along the blow: carried with it first, then the small counter-lean)
    let lean = lean(rc, secs) + pitch;
    let want = turn(turn(tg[p].rot, axis, lean), dir3, roll);
    let e = rotvec(qmul(want, conj(now_rot(now, p))));
    let ib = kg * ASSIST_GYR_M * ASSIST_GYR_M;
    let wt = 2.0 * core::f32::consts::PI * ASSIST_TURN_HZ;
    let mut t = sub(mul(e, ib * wt * wt), mul(now.angvel[p], ib * 2.0 * wt));
    let l = len(t);
    let cap = ASSIST_TURN_NM_PER_KG * s_turn * kg;
    if l > cap {
        t = mul(t, cap / l);
    }
    out.torque[p] = add(out.torque[p], t);
    // and the upper trunk held to the clip's in the world as well (the same stand-in: without it the spine's joints, capped,
    // let the trunk fold over the pelvis the assist holds)
    if let Some(&top) = rig.trunk.last() {
        let e = rotvec(qmul(turn(turn(tg[top].rot, axis, lean), dir3, roll), conj(now_rot(now, top))));
        let iu = kg * 0.5 * ASSIST_GYR_M * ASSIST_GYR_M;
        let mut t = sub(mul(e, iu * wt * wt), mul(now.angvel[top], iu * 2.0 * wt));
        let l = len(t);
        let cap = TRUNK_NM_PER_KG * s_turn * kg;
        if l > cap {
            t = mul(t, cap / l);
        }
        out.torque[top] = add(out.torque[top], t);
    }
    out
}

/// the body's rotation now (Now carries positions; the rotations ride in `Now::rot` when given)
fn now_rot(now: &Now, b: usize) -> [f32; 4] {
    now.rot.map_or([0.0, 0.0, 0.0, 1.0], |r| r[b])
}

/// aim body `b`'s bone axis (from its origin to its child's) along `want` (unit) at strength `s`: the torque on b, its reaction
/// on its parent (active.rs's aim at the legs' IK frequency)
fn aim(rig: &Rig, now: &Now, out: &mut [V], b: usize, want: V, s: f32) {
    let Some((p, ji)) = rig.parent[b] else { return };
    // the child: the next body down the leg
    let child = rig.legs.iter().find_map(|l| if l[0] == b { Some(l[1]) } else if l[1] == b { Some(l[2]) } else { None });
    let Some(c) = child else { return };
    let Some(axis) = unit(sub(now.pos[c], now.pos[b])) else { return };
    let cth = dot(axis, want).clamp(-1.0, 1.0);
    let e = match unit(cross(axis, want)) {
        Some(u) => mul(u, dmath::acos(cth)),
        None => [0.0; 3],
    };
    let w = 2.0 * core::f32::consts::PI * IK_HZ;
    let i = rig.inertia[ji];
    let rel = sub(now.angvel[b], now.angvel[p]);
    let mut t = sub(mul(e, s * i * w * w), mul(rel, s * 2.0 * i * w));
    let l = len(t);
    let cap = s * rig.cap[ji] * DRIVE_CAP;
    if l > cap {
        t = mul(t, cap / l);
    }
    out[b] = add(out[b], t);
    out[p] = sub(out[p], t);
}

/// the stepping legs' drive (Hz)
pub const IK_HZ: f32 = 9.0;
/// round 28: the swinging foot's carry along its arc: spring (Hz), the mass it moves (a share of his), its cap (N per kg of him)
pub const FOOT_HZ: f32 = 6.0;
pub const FOOT_KG_SHARE: f32 = 0.12;
pub const FOOT_N_PER_KG: f32 = 4.0;
pub const FOOT_UP_N_PER_KG: f32 = 8.0;
/// the lower leg's weight carried while it swings (a share of his mass)
pub const FOOT_CARRY_KG_SHARE: f32 = 0.06;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clip_follows_the_blow() {
        // facing +Y (yaw 0): a blow from behind (dir +Y) is a forward stagger, from the front a back stagger, from the side a recoil
        let fwd = [0.0, 1.0];
        assert_eq!(clip_for([0.0, 1.0], fwd, 0.6), 0);
        assert_eq!(clip_for([0.0, 1.0], fwd, 1.2), 2);
        assert_eq!(clip_for([0.0, -1.0], fwd, 0.9), 4);
        assert_eq!(clip_for([1.0, 0.0], fwd, 0.6), 7);
        assert_eq!(clip_for([-1.0, 0.0], fwd, 0.6), 6);
        assert_eq!(clip_for([-1.0, 0.0], fwd, 1.2), 5, "a hard blow from the side staggers back");
    }

    #[test]
    fn the_blow_carries_him_first() {
        // round 26: the trunk goes with the blow before the step lands, then at most a small counter-lean; a warhammer's response
        // is larger than a sword's; the arms swing early and are back by 0.85 s
        let rc = |dv: f32| Recover { until: 77, clip: 4, leg: 1, dir: [0.0, 1.0], step: 0.3, dv, origin: [0.0; 3], yaw: 0.0, floor: 0.0, tries: false, high: 0 };
        assert!(lean(&rc(1.0), 0.12) > 8.0);
        assert!(lean(&rc(1.0), 0.5) <= 0.0 && lean(&rc(1.0), 0.5) > -LEAN_BACK_DEG * 1.01);
        assert!(lean(&rc(1.8), 0.12) > 1.5 * lean(&rc(1.0), 0.12));
        // round 28: the arms swing out, back past the clip's and out again, smaller each time, and are settled by 1.35 s
        assert!(arm_swing(0.13) > 0.95 && arm_swing(0.13) < 1.05);
        let back = arm_swing(0.13 + 0.5 / ARM_HZ);
        assert!(back < -0.2, "the swing comes back through: {back}");
        assert!(arm_swing(0.13 + 1.0 / ARM_HZ) > 0.0 && arm_swing(0.13 + 1.0 / ARM_HZ) < -back);
        assert!(arm_swing(1.35) == 0.0 && arm_swing(0.0) == 0.0);
        // the trunk keeps moving through the hold (no held frame) and is still by the recentring
        let r = rc(1.0);
        let s: Vec<f32> = (0..20).map(|k| sway(&r, 0.35 + k as f32 * 0.05, 1.5).0).collect();
        assert!(s.windows(2).all(|w| w[0] != w[1]) && s.iter().any(|x| *x > 1.0) && s.iter().any(|x| *x < -0.5));
        assert_eq!(sway(&r, 1.47, 1.5), (0.0, 0.0));
        // the weight goes over the standing foot, then the stepped one, then centred
        assert!(shift(&r, 0.15) > 0.8 && shift(&r, 0.45) < -0.5 && shift(&r, 1.0).abs() < 1e-6);
    }

    #[test]
    fn the_whole_clip_is_played() {
        // round 28: a 2.47 s back stagger in a 1.9 s recovery plays to its last frame by 1.65 s; a 0.53 s recoil at its own speed
        assert!((clip_time(2.4667, 1.9, 1.65) - 2.4667).abs() < 1e-4);
        assert!(clip_time(2.4667, 1.9, 0.5) > 0.7);
        assert!((clip_time(0.5333, 1.1, 0.3) - 0.3).abs() < 1e-6 && clip_time(0.5333, 1.1, 0.9) == 0.5333);
        // a light blow: a smaller swing (round 29: at least AMP_MIN 0.5) and a follow-up step that closes beside the first
        let rc = Recover { until: 77, clip: 3, leg: 0, dir: [0.0, -1.0], step: 0.15, dv: 0.3, origin: [0.0; 3], yaw: 0.0, floor: 0.0, tries: false, high: 0 };
        assert!((amp(&rc) - 0.5).abs() < 1e-6);
        assert_eq!(second(&rc, 1.0), 0.0);
        assert_eq!(path_len(&rc, 1.0), rc.step);
        // (a hard blow whose step the reach cut short: the follow-up goes past by what is left of his capture point)
        let rc = Recover { step: 0.3, dv: 2.0, ..rc };
        assert!(second(&rc, 1.0) > 0.1 && second(&rc, 1.0) <= SECOND_MAX_M);
    }

    #[test]
    fn the_recovery_round_trips() {
        let rc = Recover { until: 77, clip: 4, leg: 1, dir: [0.6, -0.8], step: 0.3, dv: 0.9, origin: [1.0, 2.0, 0.1], yaw: 0.5, floor: 0.12, tries: false, high: 0 };
        let mut w = W::default();
        rc.encode(&mut w);
        let mut r = R::new(&w.b);
        assert_eq!(Recover::decode(&mut r).unwrap(), rc);
        assert!(r.done());
        // (round 31) a try round-trips too
        let t = Recover { tries: true, ..rc };
        let mut w = W::default();
        t.encode(&mut w);
        let mut r = R::new(&w.b);
        assert_eq!(Recover::decode(&mut r).unwrap(), t);
    }

    #[test]
    fn a_try_is_longer_the_nearer_he_came_to_keeping_his_feet() {
        // just past his reach: the longest try; three times past it: about a third; never under TRY_MIN_S
        assert_eq!(try_len(0.46, 0.45), Some(TRY_MAX_S.min(TRY_K / (0.46 / 0.45))));
        assert!(try_len(1.35, 0.45).unwrap() < try_len(0.6, 0.45).unwrap());
        assert_eq!(try_len(1.5, 0.45), Some(TRY_MIN_S));
        assert_eq!(try_len(10.0, 0.45), None);
        // a try's assist fades to nothing at its end; a recovery's stays whole
        let rc = Recover { until: 77, clip: 4, leg: 1, dir: [0.0, 1.0], step: 0.3, dv: 2.0, origin: [0.0; 3], yaw: 0.0, floor: 0.0, tries: true, high: 0 };
        let (l, t, u) = assist_shares(&rc, 0.3, 0.3);
        assert!(l == 0.0 && t == 0.0 && u == 0.0);
        assert_eq!(assist_shares(&rc, 0.0, 0.3), (TRY_LEVEL, TRY_TURN, TRY_UP));
        assert_eq!(assist_shares(&Recover { tries: false, ..rc }, 0.3, 0.3), (1.0, 1.0, 1.0));
    }
}
