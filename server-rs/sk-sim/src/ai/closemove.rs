//! Close-range combat movement: `CombatBehaviorTreeCloseMovement` (built at 0x140804B20) and the behaviours it runs,
//! decompiled from SkyrimVR.exe 1.4.15 (docs/re/AI.md section 20). Pure functions; ai::fight drives them.
//!
//! The tree: `Close Movement Context -> Movement Repeat -> Movement Selector [`
//! - `Out of Range Movement Selector` (CheckOutOfRange 0x140800FD0) `[ Fallback To Ranged (CheckShouldFallbackToRanged
//!   0x1408015F0), Advance, Surround, Circle Distant (chance lerp(circle mult, 0.25, 0.75)), Idle 0.25 s ]`,
//! - `Out of Position Movement Selector` (CheckOutOfPosition 0x140801210) `[ Reposition, Surround, Idle ]`,
//! - `In Range Movement Selector` (always) `[ Fallback/Circle Selector [ Fallback (chance lerp(fallback mult, 0, 0.5)),
//!   Circle (chance lerp(circle mult, 0, 0.75)) ], Backoff (chance fCombatBackoffChance 0.25), Idle 0.25 s ] ]`.
//!
//! Each actor in a fight holds a *target location*: an angular sector around its target (`Sectors`), so several
//! attackers spread around one target (CombatTargetLocation, the manager at DAT_143010038 + 0x38).
use crate::dmath;
use crate::state::Vec3;
use std::collections::BTreeMap;

// ---- settings (the ESM's where it sets one: Skyrim.esm overrides marked) ----
/// fCombatAdvanceInnerRadiusMin / Mid / Max (exe 0 / 0 / 512; esm Max 256) and fCombatAdvanceOuterRadiusMin / Mid /
/// Max (esm 128 / 256 / 512).
pub const INNER_RADIUS: (f32, f32, f32) = (0.0, 0.0, 256.0);
pub const OUTER_RADIUS: (f32, f32, f32) = (128.0, 256.0, 512.0);
/// fCombatAdvanceRadiusStaggerMult 0, fCombatAdvanceLastDamagedThreshold 10 s.
pub const ADVANCE_RADIUS_STAGGER_MULT: f32 = 0.0;
pub const ADVANCE_LAST_DAMAGED_THRESHOLD: f32 = 10.0;
/// fCombatAnticipateTime.
pub const ANTICIPATE: f32 = 0.5;
/// fCombatTargetLocationRadiusSizeMult 1.25, WidthSizeMult 2, WidthMin 10 deg, WidthMax 180 deg, RepositionAngleMult 0.67.
pub const LOCATION_RADIUS_SIZE_MULT: f32 = 1.25;
pub const LOCATION_WIDTH_SIZE_MULT: f32 = 2.0;
pub const LOCATION_WIDTH_MIN: f32 = 10.0;
pub const LOCATION_WIDTH_MAX: f32 = 180.0;
pub const LOCATION_REPOSITION_ANGLE_MULT: f32 = 0.67;
/// fCombatCircleAngleMin 30, Max 90, PlayerMult 0.75, MinDistanceRadiusMult 3, ViewConeAngle 150, MinMovementDistance 64;
/// the circle chance lerp(circle mult, fCombatCircleChanceMin 0, Max 0.75); Circle Distant lerp(circle mult,
/// fCombatCircleDistantChanceMin 0.25, Max 0.75).
pub const CIRCLE_ANGLE: (f32, f32) = (30.0, 90.0);
pub const CIRCLE_ANGLE_PLAYER_MULT: f32 = 0.75;
pub const CIRCLE_MIN_DISTANCE_RADIUS_MULT: f32 = 3.0;
pub const CIRCLE_VIEW_CONE: f32 = 150.0;
pub const MIN_MOVEMENT: f32 = 64.0;
/// fCombatFallbackDistanceMin 96 / Max 256, fCombatFallbackMaxAngle 20, fCombatFallbackWaitTimeMin 0.75 / Max 1.5; the
/// chance lerp(fallback mult, fCombatFallbackChanceMin 0, Max 0.5).
pub const FALLBACK_DISTANCE: (f32, f32) = (96.0, 256.0);
pub const FALLBACK_MAX_ANGLE: f32 = 20.0;
pub const FALLBACK_WAIT: (f32, f32) = (0.75, 1.5);
/// fCombatBackoffChance 0.25, fCombatBackoffMinDistanceMult 0.75.
pub const BACKOFF_CHANCE: f32 = 0.25;
pub const BACKOFF_MIN_DISTANCE_MULT: f32 = 0.75;
/// fCombatInventoryOptimalRangePercent 0.75 (a melee item's optimal range is 0.75 of its range).
pub const OPTIMAL_RANGE_PERCENT: f32 = 0.75;
/// The approach speed controller (CombatApproachTargetSpeedController 0x140867B70): fCombatApproachTargetSlowdownDistance 96,
/// SlowdownVelocityAngle 135, SprintStopRange 768, SprintStopMovingRange 0, UpdateTime 0.25, SlowdownUpdateTime 0.05;
/// bCombatPathSprinting:Combat 1.
pub const APPROACH_SLOWDOWN_DISTANCE: f32 = 96.0;
pub const APPROACH_SLOWDOWN_ANGLE: f32 = 135.0;
pub const APPROACH_SPRINT_STOP_RANGE: f32 = 768.0;
pub const APPROACH_SPRINT_STOP_MOVING_RANGE: f32 = 0.0;
pub const APPROACH_UPDATE: (f32, f32) = (0.25, 0.05);
/// fCombatPathingNormalizedRotationSpeed: the aim controller turns the actor at this speed index (0x1405107B0).
pub const NORMALIZED_ROTATION_SPEED: f32 = 2.25;
/// The idle node's time.
pub const IDLE: f32 = 0.25;

const DEG: f32 = 0.017_453_292;

/// 0x14086FFD0.
pub fn lerp(t: f32, a: f32, b: f32) -> f32 {
    (b - a) * t + a
}

/// 0x140870030: the three-point lerp of x in [-1, 1].
pub fn lerp3(x: f32, a: f32, b: f32, c: f32) -> f32 {
    if 0.0 < x {
        (c - b) * x + b
    } else {
        (b - a) * (x + 1.0) + a
    }
}

/// 0x140870070: x mapped through two segments, [a, b] -> [lo, mid] and [b, c] -> [mid, hi], clamped.
pub fn lerp2(x: f32, a: f32, b: f32, c: f32, lo: f32, mid: f32, hi: f32) -> f32 {
    if b < x {
        let t = ((x - b) / (c - b)).clamp(0.0, 1.0);
        return (hi - mid) * t + mid;
    }
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    (mid - lo) * t + lo
}

/// A movement type (MOVT SPED): (walk, run) by direction, and the rotation speeds (radians a second).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MoveType {
    /// left, right, forward, back: (walk, run)
    pub dirs: [(f32, f32); 4],
    pub rotate: (f32, f32),
}

/// NPC_Default_MT 0003580D (Skyrim.esm, tools/re/movement_export.py): left 80.09 / 370, right 79.75 / 370, forward
/// 80.1 / 370, back 71.93 / 205.25, rotate in place pi / pi.
pub const NPC_DEFAULT_MT: MoveType = MoveType { dirs: [(80.09, 370.0), (79.75, 370.0), (80.1, 370.0), (71.93, 205.25)], rotate: (std::f32::consts::PI, std::f32::consts::PI) };

/// The combat path's speed types (the table at 0x141EB1ED0): speed indices 1.0 (walk), 1.33, 1.66, 2.0 (run), 2.0.
pub const SPEED_INDEX: [f32; 5] = [1.0, 1.33, 1.66, 2.0, 2.0];

/// Directions as the callers pass them (0 forward, 1 back, 2 left, 3 right: the table at 0x141EB1EF8 -> SPED pairs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Forward = 0,
    Back = 1,
    Left = 2,
    Right = 3,
}

impl MoveType {
    fn pair(&self, d: Dir) -> (f32, f32) {
        match d {
            Dir::Forward => self.dirs[2],
            Dir::Back => self.dirs[3],
            Dir::Left => self.dirs[0],
            Dir::Right => self.dirs[1],
        }
    }
    /// SE 49024 (0x1408585E0): the speed of speed type `t` in direction `d`.
    pub fn speed(&self, t: usize, d: Dir) -> f32 {
        let (w, r) = self.pair(d);
        lerp2(SPEED_INDEX[t.min(4)], 0.0, 1.0, 2.0, 0.0, w, r)
    }
    /// The speed for a speed index (0x141158070, forward).
    pub fn speed_at(&self, index: f32) -> f32 {
        let (w, r) = self.pair(Dir::Forward);
        if index <= 1.0 {
            index * w
        } else if index <= 2.0 {
            (2.0 - index) * w + (index - 1.0) * r
        } else {
            (index - 1.0) * r
        }
    }
    /// The aim controller's turning speed: the rotation at fCombatPathingNormalizedRotationSpeed's index.
    pub fn turn_rate(&self) -> f32 {
        lerp2(NORMALIZED_ROTATION_SPEED, 0.0, 1.0, 2.0, 0.0, self.rotate.0, self.rotate.1)
    }
}

/// The equip set's ranges the controller keeps (CombatInventory 0x1407A43F0 -> +0x19C, +0x1A0, +0x1A4), for one melee
/// weapon of range `reach` (a CombatInventoryItemMelee: its range +0x30, optimal 0.75 of it): `radii` = both actors'
/// radii (SE 46015, +0x1A8).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ranges {
    pub optimal: f32,
    pub max: f32,
}

pub fn melee_ranges(radii: f32, reach: f32) -> Ranges {
    Ranges { optimal: radii + OPTIMAL_RANGE_PERCENT * reach, max: radii + reach }
}

/// FUN_1408700F0: the advance's inner and outer radii. x = the style's defensive - offensive (its offensive for a group of
/// one); after fCombatAdvanceLastDamagedThreshold since it was last damaged, or when the radii and reaches do not
/// overlap, the mids. `max` = the controller's +0x1A0, `target_reach` = SE 46072 (the target's reach and radii).
pub fn advance_radii(offensive: f32, defensive: f32, target_staggered: bool, max: f32, target_reach: f32, since_damaged: f32) -> (f32, f32) {
    let def = if target_staggered { defensive * ADVANCE_RADIUS_STAGGER_MULT } else { defensive };
    let x = def - offensive;
    let mut inner = lerp3(x, INNER_RADIUS.0, INNER_RADIUS.1, INNER_RADIUS.2);
    let mut outer = lerp3(x, OUTER_RADIUS.0, OUTER_RADIUS.1, OUTER_RADIUS.2);
    if 0.0 < x && (inner + max < target_reach || inner + target_reach < max || ADVANCE_LAST_DAMAGED_THRESHOLD < since_damaged) {
        inner = INNER_RADIUS.1;
        outer = OUTER_RADIUS.1;
    }
    (inner, outer)
}

/// CheckOutOfRange (0x140800FD0): the target is out of range when the squared distance predicted
/// fCombatAnticipateTime ahead (SE 46057) is beyond (optimal + inner)^2 (unless it holds a location the target is
/// still inside, and is within it now: `holding`).
pub fn out_of_range(dist_sq_ahead: f32, dist_sq_now: f32, optimal: f32, inner: f32, holding: bool) -> bool {
    let r = optimal + inner;
    if holding && dist_sq_now < r * r {
        return false;
    }
    r * r < dist_sq_ahead
}

/// SE 45707 / 45708: a location's angular width for an actor of bound radius `bound` at `dist` from its target.
pub fn location_width(bound: f32, dist: f32) -> f32 {
    let w = (bound * 2.0 * LOCATION_RADIUS_SIZE_MULT).max(bound * LOCATION_WIDTH_SIZE_MULT);
    (w / dist.max(1e-3)).clamp(LOCATION_WIDTH_MIN * DEG, LOCATION_WIDTH_MAX * DEG)
}

fn ang_diff(a: f32, b: f32) -> f32 {
    let mut d = a - b;
    if d != 0.0 {
        if 0.0 <= d {
            if std::f32::consts::PI < d {
                d = 2.0 * std::f32::consts::PI - d;
            }
        } else if d <= -std::f32::consts::PI {
            d += 2.0 * std::f32::consts::PI;
        }
    }
    d.abs()
}

/// A reserved sector around a target: its centre (the polar angle from the target to the holder) and width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Location {
    pub center: f32,
    pub width: f32,
}

impl Location {
    /// CombatTargetLocation::sub_1407AC7C0: is the bearing from the target inside this sector x `mult`?
    pub fn holds(&self, bearing: f32, mult: f32) -> bool {
        ang_diff(self.center, bearing) < self.width * 0.5 * mult
    }
}

/// The sectors reserved around each target (SE 45731 / 45732 / 45720 / 45721): a reservation fits when no other
/// holder's sector overlaps it (the engine keeps the free intervals; the test is the same); an actor holds one sector
/// per target and a new one replaces its old.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sectors {
    /// target -> (holder -> its sector)
    pub taken: BTreeMap<u32, BTreeMap<u32, Location>>,
}

impl Sectors {
    pub fn free(&self, target: u32, holder: u32, loc: Location) -> bool {
        self.taken.get(&target).is_none_or(|m| m.iter().filter(|(h, _)| **h != holder).all(|(_, o)| (o.width + loc.width) * 0.5 <= ang_diff(o.center, loc.center)))
    }
    pub fn reserve(&mut self, target: u32, holder: u32, loc: Location) -> bool {
        if !self.free(target, holder, loc) {
            return false;
        }
        self.release(holder);
        self.taken.entry(target).or_default().insert(holder, loc);
        true
    }
    pub fn release(&mut self, holder: u32) {
        for m in self.taken.values_mut() {
            m.remove(&holder);
        }
        self.taken.retain(|_, m| !m.is_empty());
    }
    pub fn of(&self, target: u32, holder: u32) -> Option<Location> {
        self.taken.get(&target)?.get(&holder).copied()
    }
}

/// The heading-convention bearing from `a` to `b` (0 = +Y, clockwise: NiPoint3::GetPolarAngle as the engine compares it
/// with headings).
pub fn polar(a: Vec3, b: Vec3) -> f32 {
    let mut h = dmath::atan2(b.x - a.x, b.y - a.y);
    if h < 0.0 {
        h += 2.0 * std::f32::consts::PI;
    }
    h
}

/// SE 36756 / 36757: is `p` within `cone` (radians, full width) of the actor's heading?
pub fn in_view(pos: Vec3, heading: f32, p: Vec3, cone: f32) -> bool {
    ang_diff(polar(pos, p), heading) < cone * 0.5
}

/// FUN_140870350: the circling angle (degrees): uniform in [30, lerp(circle mult, 30, 90)] (one game-MT draw),
/// x fCombatCircleAnglePlayerMult against the player, at least the angle that moves the actor its bound radius x 3.
pub fn circle_angle(circle_mult: f32, u: f32, target_is_player: bool, bound: f32, dist: f32) -> f32 {
    let hi = lerp(circle_mult, CIRCLE_ANGLE.0, CIRCLE_ANGLE.1);
    let mut a = u * (hi - CIRCLE_ANGLE.0) + CIRCLE_ANGLE.0;
    if target_is_player {
        a *= CIRCLE_ANGLE_PLAYER_MULT;
    }
    let min = bound * CIRCLE_MIN_DISTANCE_RADIUS_MULT / dist.max(1e-3) / DEG;
    if min <= a {
        a
    } else {
        min
    }
}

/// CombatBehaviorCircle::Enter (0x140803550): the two candidate points, the first side by one draw (u <= 0.5: the
/// negative angle first): the offset from the target, lengthened to `max` (the controller's +0x1A0) when shorter, turned
/// by the angle about the target.
pub fn circle_points(me: Vec3, target: Vec3, max: f32, angle_deg: f32, u: f32) -> [(Vec3, bool); 2] {
    let mut o = me.sub(target);
    let d2 = o.dot(o);
    if d2 < max * max {
        let k = max / dmath::sqrt(d2.max(1e-6));
        o = o.scale(k);
    }
    let first_neg = u <= 0.5;
    let point = |neg: bool| {
        let a = if neg { -angle_deg * DEG } else { angle_deg * DEG };
        let (s, c) = dmath::sin_cos(a);
        Vec3::new(o.x * c - o.y * s + target.x, o.y * c + o.x * s + target.y, o.z + target.z)
    };
    [(point(first_neg), first_neg), (point(!first_neg), !first_neg)]
}

/// SE 49718: the fallback distance: lerp(fallback mult, 96, 256), at least twice the bound radius.
pub fn fallback_distance(fallback_mult: f32, bound: f32) -> f32 {
    lerp(fallback_mult, FALLBACK_DISTANCE.0, FALLBACK_DISTANCE.1).max(bound * 2.0)
}

/// CombatBehaviorFallback::Enter (0x140802720): straight away from the target to `fallback distance + max` from it.
pub fn fallback_point(me: Vec3, target: Vec3, fallback: f32, max: f32) -> Option<Vec3> {
    let o = me.sub(target);
    let d = o.len();
    let go = fallback + max - d;
    if go <= 0.0 || go.is_nan() || d <= 1e-3 {
        return None;
    }
    let n = o.scale(1.0 / d);
    Some(me.add(n.scale(go)))
}

/// CombatBehaviorBackoff::Enter (0x140803FE0): when nearer than fCombatBackoffMinDistanceMult x R (R = max + the inner
/// radius), straight away to R.
pub fn backoff_point(me: Vec3, target: Vec3, r: f32) -> Option<Vec3> {
    let o = me.sub(target);
    let d = o.len();
    let m = BACKOFF_MIN_DISTANCE_MULT * r;
    if d * d >= m * m || d.is_nan() || d <= 1e-3 {
        return None;
    }
    Some(me.add(o.scale((r - d) / d)))
}

/// What the approach speed controller reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Approach {
    pub dist_sq: f32,
    /// R1 = inner + max, R2 = outer + max
    pub r1: f32,
    pub r2: f32,
    pub target_staggered: bool,
    /// the target's velocity component away from the attacker (>= 0)
    pub target_away_speed: f32,
    /// the angle (radians) between the attacker's velocity and the direction to the target
    pub heading_off: f32,
    /// the path's own speed type (+0x1C of the request) and the controller's (+0x20; 4 for an advance)
    pub path_type: usize,
    pub ctrl_type: usize,
}

/// CombatApproachTargetSpeedController (0x140867B70): the speed to ask (units a second) and whether it is slowing.
pub fn approach_speed(mt: &MoveType, a: &Approach) -> (f32, bool) {
    let full = mt.speed(a.ctrl_type, Dir::Forward);
    if a.r2 * a.r2 < a.dist_sq || a.target_staggered {
        return (full, false);
    }
    let base = mt.speed(a.path_type, Dir::Forward);
    let mut want = base + a.target_away_speed;
    let near = APPROACH_SLOWDOWN_DISTANCE + a.r1;
    if a.dist_sq < near * near {
        let mut slow = base;
        let mut slowing = false;
        if a.heading_off.abs() < APPROACH_SLOWDOWN_ANGLE * DEG {
            slow = mt.speed(0, Dir::Forward).max(a.target_away_speed);
            slowing = true;
        }
        if full <= want {
            want = full;
        }
        return (lerp2(a.dist_sq, 0.0, a.r1 * a.r1, near * near, slow * 0.5, slow, want), slowing);
    }
    (if full < want { full } else { want }, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speeds_and_turning_from_npc_default_mt() {
        let mt = NPC_DEFAULT_MT;
        assert!((mt.speed(0, Dir::Forward) - 80.1).abs() < 1e-3);
        assert!((mt.speed(4, Dir::Forward) - 370.0).abs() < 1e-3);
        // type 1 (index 1.33) backward: 71.93 + 0.33 (205.25 - 71.93)
        assert!((mt.speed(1, Dir::Back) - (71.93 + 0.33 * (205.25 - 71.93))).abs() < 1e-2);
        assert!((mt.turn_rate() - std::f32::consts::PI).abs() < 1e-5, "index 2.25 clamps to the run rotation");
    }

    #[test]
    fn radii_ranges_and_out_of_range() {
        // csHumanMeleeLvl1: offensive 0.32, defensive 0.11 -> x = -0.21: inner lerp3 = 0, outer = 128 + 0.79 x 128
        let (i, o) = advance_radii(0.32, 0.11, false, 170.0, 170.0, 0.0);
        assert_eq!(i, 0.0);
        assert!((o - (128.0 + 0.79 * 128.0)).abs() < 1e-3);
        // a defensive style (x > 0) recently damaged keeps its inner radius when the reaches overlap
        let (i, _) = advance_radii(0.0, 0.5, false, 170.0, 170.0 + 100.0, 1.0);
        assert!((i - 128.0).abs() < 1e-3);
        let (i, o) = advance_radii(0.0, 0.5, false, 170.0, 170.0 + 100.0, 11.0);
        assert_eq!((i, o), (0.0, 256.0), "not damaged lately: the mids");
        let r = melee_ranges(28.84, 141.0);
        assert!((r.optimal - (28.84 + 105.75)).abs() < 1e-3 && (r.max - 169.84).abs() < 1e-3);
        assert!(out_of_range(200.0 * 200.0, 200.0 * 200.0, r.optimal, 0.0, false));
        assert!(!out_of_range(130.0 * 130.0, 130.0 * 130.0, r.optimal, 0.0, false));
    }

    #[test]
    fn sectors_spread_attackers() {
        let mut s = Sectors::default();
        let w = location_width(14.0, 150.0);
        assert!((w - (14.0f32 * 2.0 * 1.25 / 150.0).max(10.0 * DEG)).abs() < 1e-5);
        assert!(s.reserve(1, 10, Location { center: 0.0, width: w }));
        assert!(!s.reserve(1, 11, Location { center: w * 0.5, width: w }), "overlaps");
        assert!(s.reserve(1, 11, Location { center: w * 1.01, width: w }));
        assert!(s.reserve(1, 10, Location { center: 3.0, width: w }), "a holder moves its own sector");
        assert_eq!(s.of(1, 10).unwrap().center, 3.0);
        assert!(s.of(1, 10).unwrap().holds(3.0 + w * 0.3, LOCATION_REPOSITION_ANGLE_MULT));
        assert!(!s.of(1, 10).unwrap().holds(3.0 + w * 0.4, LOCATION_REPOSITION_ANGLE_MULT));
    }

    #[test]
    fn circle_fallback_backoff_geometry() {
        let t = Vec3::ZERO;
        let me = Vec3::new(0.0, -100.0, 0.0);
        // lengthened to max 170 and turned 45 degrees each way
        let p = circle_points(me, t, 170.0, 45.0, 0.9);
        assert!(!p[0].1 && p[1].1);
        assert!((p[0].0.len() - 170.0).abs() < 1e-2 && (p[1].0.len() - 170.0).abs() < 1e-2);
        assert!((p[0].0.x + p[1].0.x).abs() < 1e-3, "mirror images");
        let a = circle_angle(0.73, 0.0, false, 14.0, 170.0);
        assert!((a - 30.0).abs() < 1e-3);
        let f = fallback_point(me, t, fallback_distance(0.42, 14.0), 170.0).unwrap();
        assert!((f.len() - (96.0 + 0.42 * 160.0 + 170.0)).abs() < 1e-2);
        assert!(backoff_point(me, t, 170.0).is_some() && backoff_point(Vec3::new(0.0, -150.0, 0.0), t, 170.0).is_none());
    }

    #[test]
    fn the_approach_slows_near_the_inner_radius() {
        let mt = NPC_DEFAULT_MT;
        let base = Approach { dist_sq: 1000.0 * 1000.0, r1: 170.0, r2: 400.0, target_staggered: false, target_away_speed: 0.0, heading_off: 0.0, path_type: 4, ctrl_type: 4 };
        assert_eq!(approach_speed(&mt, &base).0, 370.0);
        let near = Approach { dist_sq: 200.0 * 200.0, ..base };
        let (v, slowing) = approach_speed(&mt, &near);
        assert!(slowing && v > 80.0 && v < 370.0, "{v}");
        let at = Approach { dist_sq: 100.0 * 100.0, ..base };
        assert!(approach_speed(&mt, &at).0 < 80.2);
    }
}
