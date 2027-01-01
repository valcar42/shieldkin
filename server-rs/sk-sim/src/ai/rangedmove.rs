//! Ranged combat movement: `CombatBehaviorTreeRangedMovement` (built at 0x140844090) and the behaviours it runs, and the
//! ranges CombatInventory keeps for a bow, decompiled from SkyrimVR.exe 1.4.15 (docs/re/AI.md section 20c). Pure
//! functions; ai::fight drives them.
//!
//! The tree: `Ranged Movement Context -> Ranged Movement Repeat -> Ranged Movement Selector [`
//! - `Out of Range Movement Selector` (ValueNode CheckOutOfRange 0x140843210) `[ Use Cover (link UseCover), Find Attack
//!   Location (link FindAttackLocation), Maintain Optimal Range (0x1408439E0 / 0x140843D80), Strafe Selector, Ranged
//!   Movement Idle 0.25 s ]`,
//! - `In Range Movement Selector` (ValueNode, always) `[ Use Cover, Find Attack Location, Strafe Selector, Idle 0.25 s ] ]`;
//! - `Strafe Selector` = RandomNode lerp(CSTY strafe mult +0x78, fCombatStrafeChanceMin 0, Max 0.75) (0x140871A30) over a
//!   selector `[ Strafe (ValueNode IMovementState::CanStrafe 0x141120930; 0x140843460), Circle (CombatBehaviorCircle,
//!   the close tree's) ]`.
//!
//! The combat master tree (0x140841A30) runs this tree instead of the close one when the equipped set's maximum range
//! (CombatInventory +0x19C - the radii +0x1A8, the value node at 0x140843000) exceeds fCombatRangedDistance 1024.
use super::closemove::{self as cm, Dir, MoveType};
use crate::dmath;
use crate::state::Vec3;

// ---- settings (exe values; Skyrim.esm sets none of these) ----
/// fCombatRangedDistance: the master tree's switch to ranged movement, and the item range that sets the minimum.
pub const RANGED_DISTANCE: f32 = 1024.0;
/// fCombatRangedMinimumRange: a ranged item's minimum range when its maximum is beyond fCombatRangedDistance.
pub const RANGED_MINIMUM_RANGE: f32 = 256.0;
/// fCombatMaximumProjectileRange 4096 and fCombatProjectileMaxRangeMult 0.9 (SE 46068).
pub const MAXIMUM_PROJECTILE_RANGE: f32 = 4096.0;
pub const PROJECTILE_MAX_RANGE_MULT: f32 = 0.9;
/// fCombatMaximumOptimalRangeMin / Mid / Max (SE 49776): the cap on the optimal range, by the style.
pub const MAXIMUM_OPTIMAL_RANGE: (f32, f32, f32) = (1024.0, 1280.0, 1536.0);
/// fCombatOptimalRangeMinBufferDistance 256, MaxBufferDistance 512 (Character::sub_140846800, SE 49777).
pub const OPTIMAL_RANGE_MIN_BUFFER: f32 = 256.0;
pub const OPTIMAL_RANGE_MAX_BUFFER: f32 = 512.0;
/// fCombatMaintainRangeDistanceMin: Maintain Optimal Range's least move (with twice the bound radius).
pub const MAINTAIN_RANGE_DISTANCE_MIN: f32 = 64.0;
/// fCombatMaintainOptimalDistanceMaxAngle (degrees): Maintain Optimal Range gives up when its destination leaves this line.
pub const MAINTAIN_MAX_ANGLE: f32 = 20.0;
/// Maintain Optimal Range's check times: the first 0.5 s after the path starts, then every 0.1 s.
pub const MAINTAIN_CHECK: (f32, f32) = (0.5, 0.1);
/// fCombatStrafeChanceMin 0 / Max 0.75, fCombatStrafeDistanceMin 96 / Max 256, fCombatStrafeMinDistanceRadiusMult 3.
pub const STRAFE_CHANCE: (f32, f32) = (0.0, 0.75);
pub const STRAFE_DISTANCE: (f32, f32) = (96.0, 256.0);
pub const STRAFE_MIN_DISTANCE_RADIUS_MULT: f32 = 3.0;
/// Strafe needs the target inside this view cone of the actor (radians, full width: the constant 0x3F860A92).
pub const STRAFE_VIEW_CONE: f32 = 1.047_197_6;
/// fArrowBowFastMult 1, fArrowBowSlowMult 0.5, fArrowMinBowVelocity 0.7 (SE 25870).
pub const ARROW_BOW_FAST_MULT: f32 = 1.0;
pub const ARROW_BOW_SLOW_MULT: f32 = 0.5;
pub const ARROW_MIN_BOW_VELOCITY: f32 = 0.7;
/// Ranged Movement Idle's time.
pub const IDLE: f32 = 0.25;

/// SE 25870 (0x1403CE950): an arrow's launch speed share for a bow of speed `speed` (TESObjectWEAP +0x170): the speed
/// clamped to [fArrowBowSlowMult, fArrowBowFastMult], mapped linearly from 1 (slow) to fArrowMinBowVelocity (fast).
pub fn bow_velocity_mult(speed: f32) -> f32 {
    let k = (1.0 - ARROW_MIN_BOW_VELOCITY) / (ARROW_BOW_FAST_MULT - ARROW_BOW_SLOW_MULT);
    let s = speed.min(ARROW_BOW_FAST_MULT).max(ARROW_BOW_SLOW_MULT);
    (ARROW_BOW_SLOW_MULT - s) * k + 1.0
}

/// BGSProjectile SE 46032 (0x1407E6E20), the arrow branch (a projectile with gravity): v^2 / (gravity x g), g = the
/// havok world's gravity x 69.99125 (DAT_143010180, written by SE 46010: crate::combat::PROJECTILE_GRAVITY).
/// (A projectile without gravity, a beam or a flame returns its PROJ range +0x8C: not carried by the sim.)
pub fn projectile_range(speed: f32, gravity: f32) -> f32 {
    speed * speed / (gravity * crate::combat::PROJECTILE_GRAVITY)
}

/// TESObjectREFR SE 46068 (0x1407E9EE0), the bow / crossbow branch: (minimum, maximum) range of a ranged item whose
/// projectile reaches `proj_range`: max = min(range x 0.9, 4096); beyond fCombatRangedDistance the minimum is at least
/// fCombatRangedMinimumRange 256; the minimum is at most max - 256 and at least 0. (The ammo's explosion radius also
/// raises the minimum: arrows have none here.)
pub fn ranged_item_range(proj_range: f32) -> (f32, f32) {
    let max = (proj_range * PROJECTILE_MAX_RANGE_MULT).min(MAXIMUM_PROJECTILE_RANGE);
    let mut min = 0.0f32;
    if RANGED_DISTANCE < max {
        min = min.max(RANGED_MINIMUM_RANGE);
    }
    min = min.min(max - 256.0);
    (min.max(0.0), max)
}

/// CombatInventoryItemRanged's optimal range (vfunc +0x38, 0x1407A9820): min + (max - min) x fCombatInventoryOptimalRangePercent.
pub fn item_optimal(min: f32, max: f32) -> f32 {
    (max - min) * cm::OPTIMAL_RANGE_PERCENT + min
}

/// The ranges the combat controller reads (CombatInventory 0x1407A43F0 writes +0x19C, +0x1A0, +0x1A4).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ranges {
    /// +0x19C: the radii + the equipped set's smallest maximum range
    pub max: f32,
    /// +0x1A0 / +0x1A4: the radii + each set's smallest optimal range, clamped to [+0x1AC, the optimal cap + the radii]
    /// and sorted (low <= high)
    pub low: f32,
    pub high: f32,
}

/// The ranges for a kit of one ranged item (it is both equip sets' only weapon, so the sets' fields are equal and the
/// set-1/set-2 swap at the end of 0x1407A43F0 changes nothing). `radii` = SE 46015 (+0x1A8), `lo` = SE 46016 (+0x1AC);
/// the cap = SE 49776: lerp3(defensive - offensive; fCombatMaximumOptimalRangeMin, Mid, Max) + the radii.
pub fn ranged_ranges(radii: f32, lo: f32, item_min: f32, item_max: f32, offensive: f32, defensive: f32) -> Ranges {
    let cap = cm::lerp3(defensive - offensive, MAXIMUM_OPTIMAL_RANGE.0, MAXIMUM_OPTIMAL_RANGE.1, MAXIMUM_OPTIMAL_RANGE.2) + radii;
    let mut opt = radii + item_optimal(item_min, item_max);
    if opt > cap {
        opt = cap;
    }
    if opt < lo {
        opt = lo;
    }
    Ranges { max: radii + item_max, low: opt, high: opt }
}

/// The combat master tree's "Ranged Movement Link" value (0x140843000 > fCombatRangedDistance, 0x140842E90): the
/// equipped set's maximum range beyond 1024 runs the ranged movement tree.
pub fn uses_ranged_movement(r: &Ranges, radii: f32) -> bool {
    RANGED_DISTANCE < r.max - radii
}

/// CombatBehaviorContextRangedMovement::CheckOutOfRange (0x140843210): out when the distance predicted
/// fCombatAnticipateTime ahead (SE 46055: the square root of SE 46056, 3D) is outside [max(low - 256, 0),
/// min(high + 512, max)] (Character::sub_140846800, SE 49777).
pub fn optimal_band(r: &Ranges) -> (f32, f32) {
    ((r.low - OPTIMAL_RANGE_MIN_BUFFER).max(0.0), (r.high + OPTIMAL_RANGE_MAX_BUFFER).min(r.max))
}

pub fn out_of_range(dist_ahead: f32, r: &Ranges) -> bool {
    let (lo, hi) = optimal_band(r);
    !(lo <= dist_ahead && dist_ahead <= hi)
}

/// CombatBehaviorMaintainOptimalRange::Enter (0x1408439E0): the point on the line from the target through the actor at
/// `high` from the target when the actor is farther than `high`, else at `low`; it walks there forward when farther
/// (speed type 1, SE 49024 direction 0), backward when nearer (direction 1). None when the actor stands on the target.
pub fn maintain_point(me: Vec3, target: Vec3, r: &Ranges) -> Option<(Vec3, Dir)> {
    let o = me.sub(target);
    let d = dmath::sqrt(o.dot(o));
    if d <= 1e-6 {
        return None;
    }
    let (want, dir) = if r.high < d { (r.high, Dir::Forward) } else { (r.low, Dir::Back) };
    Some((target.add(o.scale(want / d)), dir))
}

/// Maintain Optimal Range's least move: max(2 x bound radius, fCombatMaintainRangeDistanceMin).
pub fn maintain_min_move(bound: f32) -> f32 {
    (bound * 2.0).max(MAINTAIN_RANGE_DISTANCE_MIN)
}

/// SE 46075 (0x1407EA720) as CombatBehaviorMaintainOptimalRange::Update (0x140843D80) asks it: the angle at the actor
/// between its path's destination and the target, against fCombatMaintainOptimalDistanceMaxAngle (taken from pi when the
/// angle is beyond 90 degrees). The behaviour goes on while this holds, and ends (the tree re-selects) when it does not.
pub fn maintain_keeps(me: Vec3, dest: Vec3, target: Vec3) -> bool {
    let unit = |v: Vec3| {
        let l = dmath::sqrt(v.dot(v));
        if l <= 1e-6 {
            Vec3::ZERO
        } else {
            v.scale(1.0 / l)
        }
    };
    let (a, b) = (unit(dest.sub(me)), unit(target.sub(me)));
    let ang = dmath::acos(a.dot(b).clamp(-1.0, 1.0));
    let mut lim = MAINTAIN_MAX_ANGLE * 0.017_453_292;
    if std::f32::consts::FRAC_PI_2 < ang {
        lim = std::f32::consts::PI - lim;
    }
    lim < ang
}

/// IMovementState::CanStrafe (0x141120930 -> SE 89336): the movement type's left and right walk and run speeds all
/// above 0.
pub fn can_strafe(mt: &MoveType) -> bool {
    let (l, r) = (mt.dirs[0], mt.dirs[1]);
    0.0 < l.0 && 0.0 < l.1 && 0.0 < r.0 && 0.0 < r.1
}

/// Character::sub_1408466E0 (SE 49774): the strafe distance: one game-MT draw uniform in [fCombatStrafeDistanceMin,
/// Max], at least the bound radius x fCombatStrafeMinDistanceRadiusMult.
pub fn strafe_distance(u: f32, bound: f32) -> f32 {
    let d = u * (STRAFE_DISTANCE.1 - STRAFE_DISTANCE.0) + STRAFE_DISTANCE.0;
    let m = bound * STRAFE_MIN_DISTANCE_RADIUS_MULT;
    if m < d {
        d
    } else {
        m
    }
}

/// Strafe's least move: max(2 x bound radius, fCombatStrafeDistanceMin).
pub fn strafe_min_move(bound: f32) -> f32 {
    (bound * 2.0).max(STRAFE_DISTANCE.0)
}

/// CombatBehaviorStrafe::Enter (0x140843460): the two points `dist` to each side of the actor, square to the line from
/// the target (the unit (me - target) x +Z); the first by one game-MT draw (u <= 0.5: the positive side, walked left,
/// SE 49024 direction 2; the other right, direction 3).
pub fn strafe_points(me: Vec3, target: Vec3, dist: f32, u_side: f32) -> [(Vec3, Dir); 2] {
    let o = me.sub(target);
    let l = dmath::sqrt(o.dot(o));
    let n = if l <= 1e-6 { Vec3::ZERO } else { o.scale(1.0 / l) };
    let side = Vec3::new(n.y, -n.x, 0.0);
    let pos = (me.add(side.scale(dist)), Dir::Left);
    let neg = (me.add(side.scale(-dist)), Dir::Right);
    if u_side <= 0.5 {
        [pos, neg]
    } else {
        [neg, pos]
    }
}

/// The Strafe Selector's chance (0x140871A30): lerp(strafe mult, fCombatStrafeChanceMin, Max).
pub fn strafe_chance(strafe_mult: f32) -> f32 {
    cm::lerp(strafe_mult, STRAFE_CHANCE.0, STRAFE_CHANCE.1)
}

/// A bow's ranges for the controller: the bow's speed and the arrow's projectile speed and gravity give the item's range
/// (SE 25870, SE 46032, SE 46068); one item kit (ranged_ranges).
pub fn bow_ranges(radii: f32, bow_speed: f32, ammo_speed: f32, ammo_gravity: f32, offensive: f32, defensive: f32) -> Ranges {
    let (min, max) = ranged_item_range(projectile_range(ammo_speed * bow_velocity_mult(bow_speed), ammo_gravity));
    ranged_ranges(radii, radii, min, max, offensive, defensive)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_arrow_reaches_the_projectile_cap_and_the_optimal_range_is_the_styles() {
        // a Long Bow (speed 1) and an iron arrow (3600, gravity 0.35): far beyond 4096 / 0.9
        assert!((bow_velocity_mult(1.0) - 0.7).abs() < 1e-6 && (bow_velocity_mult(0.5) - 1.0).abs() < 1e-6);
        let (min, max) = ranged_item_range(projectile_range(3600.0 * 0.7, 0.35));
        assert_eq!((min, max), (256.0, 4096.0));
        assert!((item_optimal(min, max) - (256.0 + 0.75 * 3840.0)).abs() < 1e-3);
        // a short projectile below fCombatRangedDistance keeps minimum 0
        assert_eq!(ranged_item_range(1000.0), (0.0, 900.0));
        // csHumanMissile-like: offensive 0.5, defensive 0.5 -> the cap's mid 1280
        let r = bow_ranges(40.0, 1.0, 3600.0, 0.35, 0.5, 0.5);
        assert!((r.max - 4136.0).abs() < 1e-3 && (r.low - 1320.0).abs() < 1e-3 && r.low == r.high);
        assert!(uses_ranged_movement(&r, 40.0));
        let (lo, hi) = optimal_band(&r);
        assert!((lo - 1064.0).abs() < 1e-3 && (hi - 1832.0).abs() < 1e-3);
        assert!(out_of_range(2000.0, &r) && out_of_range(900.0, &r) && !out_of_range(1300.0, &r));
    }

    #[test]
    fn maintain_walks_to_the_band_and_keeps_its_line() {
        let r = Ranges { max: 4136.0, low: 1320.0, high: 1320.0 };
        let t = Vec3::ZERO;
        let (p, d) = maintain_point(Vec3::new(0.0, 3000.0, 0.0), t, &r).unwrap();
        assert_eq!(d, Dir::Forward);
        assert!((p.y - 1320.0).abs() < 1e-2 && p.x.abs() < 1e-3);
        let (p, d) = maintain_point(Vec3::new(500.0, 0.0, 0.0), t, &r).unwrap();
        assert_eq!(d, Dir::Back);
        assert!((p.x - 1320.0).abs() < 1e-2);
        // backing straight away keeps going; a destination 30 degrees off the far line ends it
        let me = Vec3::new(500.0, 0.0, 0.0);
        assert!(maintain_keeps(me, Vec3::new(1320.0, 0.0, 0.0), t));
        assert!(!maintain_keeps(me, Vec3::new(500.0 + 100.0 * 0.866, 50.0, 0.0), t));
        // walking straight at the target: the angle is 0, under 20 degrees: the behaviour re-selects
        assert!(!maintain_keeps(Vec3::new(0.0, 3000.0, 0.0), Vec3::new(0.0, 1320.0, 0.0), t));
    }

    #[test]
    fn strafe_points_are_square_to_the_target() {
        let p = strafe_points(Vec3::new(0.0, -1000.0, 0.0), Vec3::ZERO, 150.0, 0.2);
        assert_eq!(p[0].1, Dir::Left);
        assert!((p[0].0.x + 150.0).abs() < 1e-3 && (p[0].0.y + 1000.0).abs() < 1e-3);
        assert!((p[1].0.x - 150.0).abs() < 1e-3);
        assert!((strafe_distance(0.0, 14.0) - 96.0).abs() < 1e-4 && (strafe_distance(0.0, 40.0) - 120.0).abs() < 1e-4);
        assert!(can_strafe(&cm::NPC_DEFAULT_MT));
        assert!((strafe_chance(1.0) - 0.75).abs() < 1e-6);
    }
}
