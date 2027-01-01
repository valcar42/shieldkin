//! Combat AI decisions: docs/re/AI.md section 12. SkyrimVR.exe 1.4.15:
//! - `CombatTargetSelectorStandard` (vtable 0x141713B98): the cadence 0x1407E11A0 (SE 45918) and the choice
//!   0x1407E1340 (SE 45922), weights at 0x141EB1D08..0x141EB1D38.
//! - the combat group's per-target detection bookkeeping 0x140796920 (SE 43501): noticed, lost, re-acquired, and the
//!   priority it asks detection for.
//! - the CSTY chances: attack 0x140870CC0 (SE 49747), bash 0x1408710D0 (SE 49755) with 0x140871190, circle
//!   0x140870320, fallback 0x140870260; `lerp` 0x14086FFD0, `map` 0x14086FFF0. (Block, block-attack and the attack
//!   pick are in docs/re/COMBAT.md section 7, not ported here.)
// The comparisons are written as the exe's branches (a NaN falls the way the compiled code does), so clippy's
// rewrites (`!(a < b)` -> `a >= b`, manual clamps -> `clamp`) are declined here.
#![allow(clippy::neg_cmp_op_on_partial_ord, clippy::manual_clamp)]
use crate::state::Vec3;

/// The settings and constants (exe values; Skyrim.esm overrides none of these).
pub const SELECT_TARGET_UPDATE_TIME: f32 = 1.0; // fCombatSelectTargetUpdateTime
pub const SELECT_TARGET_SWITCH_UPDATE_TIME: f32 = 3.0; // fCombatSelectTargetSwitchUpdateTime
pub const COMBAT_RANGED_DISTANCE: f32 = 1024.0; // fCombatRangedDistance
pub const DETECTION_NOTICED_TIME_LIMIT: f32 = 10.0;
pub const DETECTION_NOTICED_DISTANCE_LIMIT: f32 = 768.0;
pub const DETECTION_LOST_TIME_LIMIT: f32 = 10.0;
pub const DETECTION_LOST_CHECK_NOTICED_DISTANCE: f32 = 256.0;
pub const DETECTION_LOW_PRIORITY_DISTANCE: f32 = 2048.0;
pub const STEALTH_POINT_DETECTION_THRESHOLD: i32 = 25; // iCombatStealthPointDetectionThreshold (esm 25)
pub const STEALTH_POINT_SNEAK_DETECTION_THRESHOLD: i32 = 70;

/// The target-selection weights (0x141EB1D08..): raw constants in the exe, not settings.
pub mod w {
    pub const KNOWLEDGE_FRESH: f32 = 2.0; // +0x08: the detection state is at most this old
    pub const SEEN: f32 = 1000.0; // +0x0C: line of sight now
    pub const RECENTLY_SEEN_CURRENT: f32 = 1000.0; // +0x10: the current target, seen within RECENT
    pub const IN_VIEW: f32 = 100.0; // +0x14
    pub const CURRENT: f32 = 100.0; // +0x18
    pub const SAME_CLASS: f32 = 100.0; // +0x1C: both or neither melee-armed (Character::sub_1407BCB40, SE 46039)
    pub const DISTANCE: f32 = 1000.0; // +0x20: x (1 - min(d, 2048) / 2048)
    pub const RECENT: f32 = 2.0; // +0x24
    pub const OTHER_SPACE_DISTANCE: f32 = 2048.0; // +0x28
    pub const UNREACHABLE: f32 = 2000.0; // +0x2C
    pub const OTHER_SPACE_UNREACHABLE: f32 = 2500.0; // +0x30
    pub const DEAD: f32 = 500.0; // +0x34
    pub const DOWNED: f32 = 500.0; // +0x38: the target is fleeing (Character::sub_1405ECB70 = IsFleeing, SE 36575)
}

/// A combat group's entry for one target (0xA8 bytes in the group's target array), the fields the selection reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GroupTarget {
    pub target: u32,
    /// +0x04: the group's detection level of it.
    pub level: i32,
    /// +0x08: stealth points (> 0: the target is hidden from the group until a level above the threshold).
    pub stealth_points: f32,
    /// +0x0A6 bit 0 "noticed", bit 1 "lost".
    pub noticed: bool,
    pub lost: bool,
    /// +0x0A4: how many of the group attack it.
    pub attackers: u16,
    /// +0x88 last time a member had LOS, +0x8C last detected, +0x90 last known position's time, +0x94 lost at.
    pub last_los: f32,
    pub last_detected: f32,
    pub last_known: f32,
    pub lost_at: f32,
    /// +0x28 where it was detected, +0x10 its last known position.
    pub detected_pos: Vec3,
    pub known_pos: Vec3,
    /// +0xA0: the member whose detection set `level`.
    pub by: u32,
}

/// What the scoring reads about one candidate, from the selecting actor's point of view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Candidate {
    pub entry: GroupTarget,
    /// The encounter-zone test passes (bEncounterZoneTargetRestrict).
    pub zone_ok: bool,
    /// The selector is flagged (+0xE0 bit 26) and the target is a child (vfunc +0x2F0): never.
    pub excluded_child: bool,
    /// The selector's detection state of the target: (age in seconds, LOS, in view, seconds since LOS), if any.
    pub knowledge: Option<(f32, bool, bool, f32)>,
    pub is_current: bool,
    /// Both or neither are melee-armed (`Character::sub_1407BCB40`, SE 46039: no weapon in either hand, or a right-hand
    /// weapon of type hand-to-hand .. two-handed axe; bows, staffs and crossbows are not).
    pub same_class: bool,
    /// Same space (cell/worldspace) and the distance between them.
    pub same_space: bool,
    pub distance: f32,
    /// For a selector whose combat range (+0x1B8) is under fCombatRangedDistance or a target in another space:
    /// reachable (SE 32512) and, for another space, the other test (SE 46043).
    pub reachable: bool,
    pub other_space_reachable: bool,
    pub dead: bool,
    /// The target is fleeing (`IsFleeing`: its combat controller says so, the process flag +0x32B, or a running Flee
    /// (type 22) / FleeNotCombat (type 10) package).
    pub downed: bool,
    /// Seconds since it was last known (+0x90), for the fallback order.
    pub since_known: f32,
}

/// Eligible for scoring: detected by the group, not hidden by stealth points, not lost; or the current target while
/// still noticed.
pub fn eligible(e: &GroupTarget, is_current: bool) -> bool {
    (0 < e.level && e.stealth_points <= 0.0 && !e.lost) || (is_current && e.noticed)
}

/// The score of one candidate (0x1407E1340), used when the group has more than one target.
pub fn score(c: &Candidate, selector_range: f32) -> f32 {
    let mut s = 0.0;
    if let Some((age, los, in_view, since_los)) = c.knowledge {
        if age <= w::KNOWLEDGE_FRESH {
            let mut seen = w::SEEN;
            if !los {
                seen = if c.is_current && since_los < w::RECENT { w::RECENTLY_SEEN_CURRENT } else { 0.0 };
            }
            s = seen + if in_view { w::IN_VIEW } else { 0.0 };
        }
    }
    if c.is_current {
        s += w::CURRENT;
    }
    if c.same_class {
        s += w::SAME_CLASS;
    }
    let mut d = if c.same_space {
        c.distance
    } else if c.is_current {
        0.0
    } else {
        w::OTHER_SPACE_DISTANCE
    };
    if 2048.0 <= d {
        d = 2048.0;
    }
    s += (1.0 - d * 0.000_488_281_25) * w::DISTANCE;
    // + the float at 0x143010168 when more of the group attack it than (current ? 1 : 0): that address is a field of
    //   a static factory object, not a tuning value (0 in the image); taken as 0
    if selector_range < COMBAT_RANGED_DISTANCE || !c.same_space {
        if !c.reachable {
            s -= w::UNREACHABLE;
        }
        if !c.same_space && !c.other_space_reachable {
            s -= w::OTHER_SPACE_UNREACHABLE;
        }
    }
    if c.dead {
        s -= w::DEAD;
    }
    if c.downed {
        s -= w::DOWNED;
    }
    s
}

/// The choice: the highest score (strictly: the first of equals) among the eligible; with one target in the group, the
/// first eligible; if none is eligible, the ineligible ones by time since last known, most recent first.
pub fn select(cands: &[Candidate], selector_range: f32) -> Option<u32> {
    let mut best: Option<(u32, f32)> = None;
    let many = 1 < cands.len();
    for c in cands {
        if !eligible(&c.entry, c.is_current) {
            continue;
        }
        if !c.zone_ok || c.excluded_child {
            continue;
        }
        let s = if many { score(c, selector_range) } else { 0.0 };
        if best.is_none_or(|(_, b)| b < s) {
            best = Some((c.entry.target, s));
        }
    }
    if let Some((t, _)) = best {
        return Some(t);
    }
    let mut rest: Vec<&Candidate> = cands.iter().filter(|c| !eligible(&c.entry, c.is_current)).collect();
    rest.sort_by(|a, b| a.since_known.partial_cmp(&b.since_known).unwrap_or(std::cmp::Ordering::Equal));
    rest.into_iter().find(|c| c.zone_ok && !c.excluded_child).map(|c| c.entry.target)
}

/// The selector's cadence (0x1407E11A0): re-select when the current target is no longer valid for the group, or its
/// timer ran out; the timer is 1 s, or 3 s after a switch.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SelectorClock {
    pub current: u32,
    pub last: f32,
    pub wait: f32,
}

impl SelectorClock {
    pub fn due(&self, current_valid: bool, now: f32) -> bool {
        let el = now - self.last;
        !current_valid || (self.wait <= el && el != self.wait)
    }
    pub fn chose(&mut self, target: u32, now: f32) {
        self.wait = if target != self.current { SELECT_TARGET_SWITCH_UPDATE_TIME } else { SELECT_TARGET_UPDATE_TIME };
        self.current = target;
        self.last = now;
    }
}

/// One member's detection result applied to the group's entry (0x140796920). Returns the priority the member should
/// request detection of this target at next (detection::PRIORITY).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MemberView {
    pub member: u32,
    pub level: i32,
    pub in_view: bool,
    pub los: bool,
    /// Where the target is now (its position as the member's detection saw it).
    pub target_pos: Vec3,
    pub target_sneaking: bool,
    pub target_invisible: bool,
    /// The member is within 256 of the last known position and a path from it reaches the spot.
    pub at_last_known_and_reachable: bool,
    /// The member's combat target is this target (and whether that is the player).
    pub member_fights_it: bool,
    pub target_is_player: bool,
    /// The member is the one that set the level last.
    pub same_member: bool,
    pub dist_sq: f32,
    /// The group has 2 or more members (a lower level from one member makes the group recompute its best).
    pub group_of_many: bool,
}

pub fn update_entry(e: &mut GroupTarget, v: &MemberView, now: f32) -> u8 {
    // the group's level: a higher one replaces; a lower one only from the same member (or a group of one)
    if v.level < e.level {
        if v.same_member || !v.group_of_many {
            e.level = v.level;
        }
        // with several members the engine recomputes the group's best (SE 43560): the caller supplies it
    } else {
        e.level = v.level;
        e.by = v.member;
    }
    let old = e.level;
    let mut lvl = e.level;
    if 0 < old {
        let mut hidden = false;
        if 0.0 < e.stealth_points {
            let th = if v.target_sneaking { STEALTH_POINT_SNEAK_DETECTION_THRESHOLD } else { STEALTH_POINT_DETECTION_THRESHOLD };
            if old <= th {
                lvl = 0;
                hidden = true;
            } else {
                e.stealth_points = 0.0;
            }
        }
        if !hidden {
            e.last_detected = now;
            e.detected_pos = v.target_pos;
            e.noticed = true;
            if v.los {
                e.last_los = now;
            }
        }
    }
    if e.noticed {
        let (dx, dy, dz) = (v.target_pos.x - e.detected_pos.x, v.target_pos.y - e.detected_pos.y, v.target_pos.z - e.detected_pos.z);
        let far = DETECTION_NOTICED_DISTANCE_LIMIT * DETECTION_NOTICED_DISTANCE_LIMIT <= dx * dx + dy * dy + dz * dz;
        if DETECTION_NOTICED_TIME_LIMIT <= now - e.last_detected || far {
            e.noticed = false;
        } else {
            e.last_known = now;
            e.known_pos = v.target_pos;
        }
    }
    let lose = |e: &mut GroupTarget| {
        if !e.lost {
            e.lost = true;
            e.lost_at = now;
            e.noticed = false;
        }
    };
    if 0 < old && lvl < 1 {
        lose(e);
        e.last_known = now;
        e.known_pos = v.target_pos;
    }
    if e.lost || now - e.last_known <= DETECTION_LOST_TIME_LIMIT {
        if e.noticed && e.lost {
            e.lost = false; // re-acquired
            e.lost_at = f32::MIN;
        }
    } else {
        lose(e);
    }
    if lvl < 0 && !e.lost {
        if !v.in_view || (e.noticed && !v.target_invisible) {
            if !e.noticed && v.at_last_known_and_reachable {
                lose(e); // searched the spot: nothing there
            }
        } else {
            lose(e); // it is in view and not detected
        }
    }
    // the request priority
    if v.member_fights_it {
        return 4 + v.target_is_player as u8;
    }
    if v.target_is_player || v.same_member {
        return 3;
    }
    if DETECTION_LOW_PRIORITY_DISTANCE * DETECTION_LOW_PRIORITY_DISTANCE < v.dist_sq {
        return 2;
    }
    3 // (the 4096 "very low priority" branch returns 1 only when it is unreachable: as coded)
}

// ---- the combat style's chances ----

/// 0x14086FFD0.
pub fn lerp(t: f32, a: f32, b: f32) -> f32 {
    (b - a) * t + a
}

/// 0x14086FFF0: x mapped from [x0, x1] to [y0, y1], clamped.
pub fn map(x: f32, x0: f32, x1: f32, y0: f32, y1: f32) -> f32 {
    let mut t = (x - x0) / (x1 - x0);
    if 1.0 < t {
        t = 1.0;
    } else if t < 0.0 {
        t = 0.0;
    }
    (y1 - y0) * t + y0
}

/// The CSTY fields the chances read (the style's general data: offensive, defensive, and the mults at +0x48..+0x6C).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub offensive: f32,
    pub defensive: f32,
    pub attack_staggered_mult: f32,
    pub power_attack_staggered_mult: f32,
    pub bash_mult: f32,
    pub bash_recoil_mult: f32,
    pub bash_attack_mult: f32,
    pub bash_power_attack_mult: f32,
    pub circle_mult: f32,
    pub fallback_mult: f32,
    /// +0x50 power attack against a blocking target, +0x64 special attack.
    pub power_attack_blocking_mult: f32,
    pub special_attack_mult: f32,
    /// CSTY long-range data (CSLR) +0x78: the strafe mult (the ranged movement's Strafe Selector, ai::rangedmove).
    pub strafe_mult: f32,
}

/// What the attack chance reads about the fight.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AttackSituation {
    /// The target is staggered or recoiling (`Character::sub_1407BE940`).
    pub target_staggered: bool,
    /// The attacker is blocking (+0xC4 bit 8).
    pub attacker_blocking: bool,
    /// The target's attack state (+0xC0 >> 28) is 1 or 2 (drawing or swinging).
    pub target_drawing_or_swinging: bool,
    /// SE 46040 (`Character::sub_1407BCBD0`, 0x1407E7F20): the target carries a magic item (spell, shout, staff or
    /// scroll with effects); then the blocking scale does not apply.
    pub target_has_magic: bool,
    /// Seconds since the attacker's last attack, if it has a combat controller.
    pub since_last_attack: Option<f32>,
}

/// 0x140870CC0.
pub fn attack_chance(st: &Style, a: &AttackSituation) -> f32 {
    let mut c = lerp(st.offensive, 0.05, 1.0); // fCombatAttackChanceMin, Max
    if a.target_staggered {
        c *= st.attack_staggered_mult.max(st.power_attack_staggered_mult);
    } else if a.attacker_blocking {
        if a.target_drawing_or_swinging {
            c *= 0.0; // fCombatAttackChanceBlockingSwingMult
        } else if !a.target_has_magic {
            c *= lerp(st.defensive, 0.67, 0.2); // fCombatAttackChanceBlockingMultMax, Min
        }
    }
    if let Some(t) = a.since_last_attack {
        let t = if 5.0 <= t { 5.0 } else { t }; // fCombatAttackChanceLastAttackBonusTime
        c *= map(t, 0.0, 5.0, 1.0, 1.5); // fCombatAttackChanceLastAttackBonus
    }
    c
}

/// What bash reads about the target (0x140871190).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BashTarget {
    /// +0xC4 & 0xC00: recoiling.
    pub recoiling: bool,
    pub power_attacking: bool,
    pub attacking: bool,
    /// Blocking and facing the basher (`Character::sub_1407BBB50`).
    pub blocking_facing: bool,
}

/// 0x1408710D0.
pub fn bash_chance(st: &Style, t: &BashTarget) -> f32 {
    bash_situation_mult(st, t) * lerp(st.defensive, 0.025, 0.2) // fCombatBashChanceMin, Max
}

/// 0x140871190: the CSTY bash mult x the target's situation.
pub fn bash_situation_mult(st: &Style, t: &BashTarget) -> f32 {
    let mut m = st.bash_mult;
    if t.recoiling {
        m *= st.bash_recoil_mult;
    } else if t.power_attacking {
        m *= st.bash_power_attack_mult;
    } else if t.attacking {
        m *= st.bash_attack_mult;
    } else if t.blocking_facing {
        m *= 0.0; // fCombatBashTargetBlockingMult
    }
    m
}

/// 0x140870320 and 0x140870260.
pub fn circle_chance(st: &Style) -> f32 {
    lerp(st.circle_mult, 0.0, 0.75)
}
pub fn fallback_chance(st: &Style) -> f32 {
    lerp(st.fallback_mult, 0.0, 0.5)
}

// ---- the behaviour trees (COMBAT.md 7, re-read 2026-11-03: CombatBehaviorTreeMelee 0x1408392B0,
//      CombatBehaviorTreeBlock 0x1407FF970) ----

/// A chance node (`RandomNode`, 0x1407FFDD0 with `RE::random` 0x1403D5F20): it passes when one game-MT draw u satisfies
/// u <= chance.
pub fn roll(chance: f32, rolls: &mut crate::rng::Rolls) -> bool {
    super::engine_rng::mt_unit(rolls) <= chance
}

/// 0x140870EB0: lerp(special attack mult +0x64, fCombatSpecialAttackChanceMin 0, Max 1).
pub fn special_attack_chance(st: &Style) -> f32 {
    lerp(st.special_attack_mult, 0.0, 1.0)
}
/// 0x140871130: lerp(offensive, fCombatOffensiveBashChanceMin 0, Max 0.05) x the bash situational mult.
pub fn offensive_bash_chance(st: &Style, t: &BashTarget) -> f32 {
    bash_situation_mult(st, t) * lerp(st.offensive, 0.0, 0.05)
}
/// 0x140870EE0: lerp(defensive, fCombatBlockAttackChanceMin 0, Max 1).
pub fn block_attack_chance(st: &Style) -> f32 {
    lerp(st.defensive, 0.0, 1.0)
}
/// 0x140870F10: lerp(defensive, fCombatBlockChanceMin 0, Max 1), x fCombatBlockChanceWeaponMult 0.25 without a shield.
pub fn block_chance(st: &Style, has_shield: bool) -> f32 {
    let c = lerp(st.defensive, 0.0, 1.0);
    if has_shield {
        c
    } else {
        c * 0.25
    }
}

/// The melee tree's choice on one pass of its selector: Special Attack (chance), Attack (chance), else Attack Idle for
/// 0.25 s (after which the repeat runs the selector again). A chance node draws only when the selector reaches it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeleeChoice {
    SpecialAttack,
    Attack,
    Idle,
}
pub const IDLE_TIME: f32 = 0.25;

pub fn melee_choice(special: f32, attack: f32, rolls: &mut crate::rng::Rolls) -> MeleeChoice {
    if roll(special, rolls) {
        return MeleeChoice::SpecialAttack;
    }
    if roll(attack, rolls) {
        return MeleeChoice::Attack;
    }
    MeleeChoice::Idle
}

/// The block tree's choice: Block Attack (chance; it may bash from inside), Offensive Bash (chance), Block (chance; it
/// may bash from inside), else Block Idle 0.25 s. A chosen behaviour can still fail on its own conditions (below), in
/// which case the selector moves on to the next child.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockChoice {
    BlockAttack,
    OffensiveBash,
    Block,
    Idle,
}

/// Each child as (chance, its behaviour would enter): the chance node draws whenever the selector reaches it; when it
/// passes and the behaviour then fails to enter, the selector moves on to the next child.
pub fn block_choice(block_attack: (f32, bool), offensive_bash: (f32, bool), block: (f32, bool), rolls: &mut crate::rng::Rolls) -> BlockChoice {
    if roll(block_attack.0, rolls) && block_attack.1 {
        return BlockChoice::BlockAttack;
    }
    if roll(offensive_bash.0, rolls) && offensive_bash.1 {
        return BlockChoice::OffensiveBash;
    }
    if roll(block.0, rolls) && block.1 {
        return BlockChoice::Block;
    }
    BlockChoice::Idle
}

/// `CombatBehaviorBlockAttack::Enter` 0x1407FE950: block an attack being drawn. Returns the block's duration
/// (`FUN_140196550(1, 2)`: uniform 1..2 s, one MT draw) or None (the node fails).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlockAttackInputs {
    /// The target's attack state (+0xC0 >> 28) is 1 (drawing), and its controller allows anticipation (+0x20 -> +8 -> +5).
    pub target_drawing: bool,
    /// The blocker is inside the target's strike angle x fCombatBlockAttackStrikeAngleMult 1.25.
    pub inside_strike_angle: bool,
    /// The blocker's combat radius (controller +0x1A8), the target's weapon reach, the squared distance now and
    /// predicted fCombatAnticipateTime (0.5 s) ahead.
    pub combat_radius: f32,
    pub target_reach: f32,
    pub dist_sq_now: f32,
    pub dist_sq_ahead: f32,
}

pub fn block_attack_enter(i: &BlockAttackInputs, rolls: &mut crate::rng::Rolls) -> Option<f32> {
    if !(i.target_drawing && i.inside_strike_angle) {
        return None;
    }
    let reach = i.combat_radius + i.target_reach * 1.5; // fCombatBlockAttackReachMult
    if i.dist_sq_now < reach * reach || i.dist_sq_ahead < reach * reach {
        Some(super::engine_rng::mt_unit(rolls) * (2.0 - 1.0) + 1.0)
    } else {
        None
    }
}

/// `CombatBehaviorContextBlock::CheckStopBlocking` 0x1407FE750: stop unless the blocker is bashing (SE 37642, 0x140630430:
/// attack state +0xC0 bits 28-31 == 6) or the
/// target is attacking with the blocker inside its strike angle x 1.25.
pub fn check_stop_blocking(blocker_bashing: bool, target_attacking: bool, inside_strike_angle: bool) -> bool {
    if blocker_bashing {
        return false;
    }
    !(target_attacking && inside_strike_angle)
}

/// The guard (`CombatBehaviorBlock` enter, 0x1407FEF50).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GuardInputs {
    /// The target's controller allows it (+8), it is not blocking, it is melee-armed, and the blocker is in front of it.
    pub target_ok: bool,
    /// The target's speed toward the blocker (SE 46065; negative = retreating).
    pub target_closing_speed: f32,
    /// The squared distance predicted 0.5 s ahead.
    pub dist_sq_ahead: f32,
    /// Combined radii (SE 46015) and the target's weapon reach (SE 46018).
    pub radii: f32,
    pub target_reach: f32,
    /// SE 46040: the target carries a magic item (spell, shout, staff or scroll); the defensive term counts as 0.
    pub target_has_magic: bool,
}

/// Returns the guard's duration or None. Start distance = lerp(defensive, fCombatBlockStartDistanceMin 32, Max 192) +
/// radii + reach (0x140870F70); duration = the three-point lerp (0x140870030) of 2 defensive - 1 over
/// fCombatBlockTimeMin 4, Mid 8, Max 10000 (0x140871090).
pub fn guard_enter(st: &Style, i: &GuardInputs) -> Option<f32> {
    if !i.target_ok || !(-128.0 < i.target_closing_speed) {
        // fCombatBlockMaxTargetRetreatVelocity
        return None;
    }
    let def = if i.target_has_magic { 0.0 } else { st.defensive };
    let d = i.target_reach + lerp(def, 32.0, 192.0) + i.radii;
    if i.dist_sq_ahead <= d * d {
        Some(lerp3(st.defensive * 2.0 - 1.0, 4.0, 8.0, 10000.0))
    } else {
        None
    }
}

/// 0x140870030.
pub fn lerp3(x: f32, a: f32, b: f32, c: f32) -> f32 {
    if 0.0 < x {
        (c - b) * x + b
    } else {
        (b - a) * (x + 1.0) + a
    }
}

/// One attack the melee context knows (0x30-byte entries): its ATKD chance (+0x1C via +0x24 > 0 filter), whether it
/// is a power attack (ATKD flags bit 2), its stamina cost, when it was last used and its recovery.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AttackOption {
    pub chance: f32,
    pub power: bool,
    pub cost: f32,
    pub last_used: f32,
    pub recovery: f32,
    /// The target is within its strike angle x fCombatAttackStrikeAngleMult 0.67, and `attack_can_start` (SE 48140) and
    /// the animation accept it.
    pub angle_ok: bool,
    pub starts: bool,
}

/// `Actor::GetAttackChance` 0x140870DE0.
pub fn attack_weight(st: &Style, a: &AttackOption, target_staggered: bool, target_blocking_facing: bool) -> f32 {
    let mut w = a.chance;
    if target_staggered {
        w *= if a.power { st.power_attack_staggered_mult } else { st.attack_staggered_mult };
    } else if a.power && target_blocking_facing {
        w *= st.power_attack_blocking_mult;
    }
    w
}

/// The attack pick (0x140837370, after the range test): candidates with chance > 0, recovered, and stamina > 0 or no
/// cost, weighted by `attack_weight`; draw one by weight, keep it with probability = its weight (a second draw), then
/// it must pass the angle and start tests; a refused one leaves the pool and the draw repeats. Returns its index.
pub fn pick_attack(st: &Style, opts: &[AttackOption], stamina: f32, target_staggered: bool, target_blocking_facing: bool, now: f32, rolls: &mut crate::rng::Rolls) -> Option<usize> {
    let mut pool: Vec<(usize, f32)> = Vec::new();
    let mut total = 0.0f32;
    for (k, a) in opts.iter().enumerate() {
        let el = now - a.last_used;
        if 0.0 < a.chance && a.recovery <= el && el != a.recovery && (0.0 < stamina || a.cost <= 0.0) {
            let w = attack_weight(st, a, target_staggered, target_blocking_facing);
            if 0.0 < w {
                pool.push((k, w));
                total += w;
            }
        }
    }
    while !pool.is_empty() {
        let mut r = super::engine_rng::mt_unit(rolls) * total;
        let mut pick = 0;
        for (j, (_, w)) in pool.iter().enumerate() {
            r -= *w;
            pick = j;
            if r < 0.0 {
                break;
            }
            pick = 0;
        }
        let (k, w) = pool[pick];
        let keep = !(w < super::engine_rng::mt_unit(rolls));
        if keep && opts[k].angle_ok && opts[k].starts {
            return Some(k);
        }
        total -= w;
        pool.remove(pick);
    }
    None
}

// ---- stealth points and removing targets (0x14079E200, 0x14079D950) ----

/// The settings (Skyrim.esm overrides marked).
pub const STEALTH_POINT_MAX: f32 = 100.0;
pub const STEALTH_POINT_DRAIN_MULT: f32 = 3.0; // esm (exe 0.5)
pub const STEALTH_POINT_REGEN_MULT: f32 = 0.2;
pub const STEALTH_POINT_REGEN_MIN: f32 = 5.0; // esm (exe 3)
pub const STEALTH_POINT_REGEN_ALERT_WAIT: f32 = 10.0;
pub const STEALTH_POINT_REGEN_LOST_WAIT: f32 = 10.0;
pub const STEALTH_POINT_REGEN_ATTACKED_WAIT: f32 = 15.0; // esm (exe 25)
pub const STEALTH_POINT_REGEN_DETECTED_EVENT_WAIT: f32 = 10.0; // esm (exe 20)

/// One entry's stealth points over `dt` (the group updates every 0.1 s; dt is the time since its last update, 0.1 the
/// first time). `last_attacked` (+0x98) and `last_detected_event` (+0x9C) are when the target last attacked the group
/// and last caused a detection event.
pub fn update_stealth_points(e: &mut GroupTarget, dt: f32, now: f32, last_attacked: f32, last_detected_event: f32) {
    if e.level < 0 || e.stealth_points <= 0.0 {
        if e.lost && e.stealth_points < STEALTH_POINT_MAX {
            let t = (now - e.last_known).min(now - e.lost_at);
            let wait = if e.last_detected != f32::MIN { STEALTH_POINT_REGEN_LOST_WAIT } else { STEALTH_POINT_REGEN_ALERT_WAIT };
            if wait < t && STEALTH_POINT_REGEN_ATTACKED_WAIT < now - last_attacked && STEALTH_POINT_REGEN_DETECTED_EVENT_WAIT < now - last_detected_event {
                let mut rate = (-e.level) as f32 * STEALTH_POINT_REGEN_MULT;
                if rate <= STEALTH_POINT_REGEN_MIN {
                    rate = STEALTH_POINT_REGEN_MIN;
                }
                e.stealth_points = (rate * dt + e.stealth_points).min(STEALTH_POINT_MAX);
            }
        }
    } else {
        let floor = if e.level == 0 { 0.1 } else { 0.0 };
        let p = e.stealth_points - e.level as f32 * STEALTH_POINT_DRAIN_MULT * dt;
        e.stealth_points = if p <= floor { floor } else { p };
    }
}

/// Whether the group drops the target (0x14079D950). `group_fleeing` = the group's +0x154 set and +0x158 clear;
/// `member_within_4096` = SE 43519 finds a member within fCombatDetectionLostRemoveDistance; `stealth_enabled` = the
/// group's +0xD8; `gone` = the target is dead, disabled or deleted, or in life state 0x600000.
pub fn remove_target(e: &GroupTarget, now: f32, group_fleeing: bool, member_within_4096: bool, stealth_enabled: bool, gone: bool) -> bool {
    if e.lost {
        let t = (now - e.last_known).min(now - e.lost_at);
        if group_fleeing && 30.0 < t {
            return true; // fCombatDetectionFleeingLostRemoveTime
        }
        if 30.0 < t {
            // fCombatDetectionLostRemoveTime
            if e.attackers == 0 {
                return true;
            }
            if 60.0 < t && !member_within_4096 {
                return true; // fCombatDetectionLostRemoveDistanceTime / Distance
            }
        }
    }
    (stealth_enabled && STEALTH_POINT_MAX <= e.stealth_points) || gone
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(t: u32) -> GroupTarget {
        GroupTarget {
            target: t,
            level: 10,
            stealth_points: 0.0,
            noticed: true,
            lost: false,
            attackers: 0,
            last_los: 0.0,
            last_detected: 0.0,
            last_known: 0.0,
            lost_at: f32::MIN,
            detected_pos: Vec3::ZERO,
            known_pos: Vec3::ZERO,
            by: 1,
        }
    }
    fn cand(t: u32, d: f32) -> Candidate {
        Candidate {
            entry: entry(t),
            zone_ok: true,
            excluded_child: false,
            knowledge: Some((0.5, true, true, 0.0)),
            is_current: false,
            same_class: false,
            same_space: true,
            distance: d,
            reachable: true,
            other_space_reachable: true,
            dead: false,
            downed: false,
            since_known: 0.0,
        }
    }

    #[test]
    fn nearer_seen_targets_win_and_the_current_one_is_sticky() {
        let a = cand(1, 1000.0);
        let b = cand(2, 400.0);
        assert_eq!(select(&[a, b], 128.0), Some(2));
        // the current target gets +100: 1000 at 1000 away = 1000 + 100 + 1000 * (1 - 1000/2048) + 100 = 1711.7 vs
        // 400 away: 1100 + 804.7 = 1904.7: still the nearer
        let a_cur = Candidate { is_current: true, ..a };
        assert_eq!(select(&[a_cur, b], 128.0), Some(2));
        // unseen and unreachable: never over a seen, reachable one
        let b_bad = Candidate { knowledge: Some((0.5, false, false, 9.0)), reachable: false, ..b };
        assert_eq!(select(&[a, b_bad], 128.0), Some(1));
        // a ranged attacker (range >= 1024) ignores reachability
        assert!((score(&b_bad, 2048.0) - score(&Candidate { reachable: true, ..b_bad }, 2048.0)).abs() < 1e-3);
    }

    #[test]
    fn lost_targets_fall_back_to_the_most_recent() {
        let mut a = cand(1, 100.0);
        a.entry.lost = true;
        a.entry.noticed = false;
        a.since_known = 8.0;
        let mut b = cand(2, 100.0);
        b.entry.level = 0;
        b.entry.noticed = false;
        b.since_known = 3.0;
        assert_eq!(select(&[a, b], 128.0), Some(2));
    }

    #[test]
    fn noticed_lost_and_reacquired() {
        let mut e = entry(7);
        let v = |level: i32, pos: Vec3| MemberView {
            member: 1,
            level,
            in_view: false,
            los: false,
            target_pos: pos,
            target_sneaking: false,
            target_invisible: false,
            at_last_known_and_reachable: false,
            member_fights_it: true,
            target_is_player: true,
            same_member: true,
            dist_sq: 0.0,
            group_of_many: false,
        };
        assert_eq!(update_entry(&mut e, &v(10, Vec3::ZERO), 1.0), 5, "fighting the player: priority 5");
        assert!(e.noticed && !e.lost && e.last_detected == 1.0);
        // detection drops: still noticed (detected 1 s ago, 100 away), the last known position follows it
        update_entry(&mut e, &v(-1, Vec3::new(100.0, 0.0, 0.0)), 2.0);
        assert!(!e.lost && e.noticed && e.last_known == 2.0);
        // 10 s after the last detection "noticed" ends; 10 s after the last known update it is lost
        update_entry(&mut e, &v(-1, Vec3::new(100.0, 0.0, 0.0)), 12.0);
        assert!(!e.noticed && !e.lost);
        update_entry(&mut e, &v(-1, Vec3::new(100.0, 0.0, 0.0)), 12.5);
        assert!(e.lost && e.lost_at == 12.5);
        // detected again: noticed, and the lost flag clears
        update_entry(&mut e, &v(5, Vec3::new(120.0, 0.0, 0.0)), 13.0);
        assert!(e.noticed && !e.lost);
        // nothing for over 10 s: lost
        let mut e2 = entry(8);
        e2.noticed = false;
        e2.last_known = 0.0;
        update_entry(&mut e2, &MemberView { level: 0, ..v(0, Vec3::ZERO) }, 11.0);
        assert!(e2.lost);
        // stealth points hide a level at or under 25
        let mut e3 = entry(9);
        e3.noticed = false;
        e3.stealth_points = 30.0;
        e3.last_known = 5.0;
        update_entry(&mut e3, &v(20, Vec3::ZERO), 5.0);
        assert!(!e3.noticed && e3.stealth_points == 30.0);
        update_entry(&mut e3, &v(40, Vec3::ZERO), 5.0);
        assert!(e3.noticed && e3.stealth_points == 0.0);
    }

    #[test]
    fn selector_cadence() {
        let mut c = SelectorClock::default();
        assert!(c.due(false, 0.0));
        c.chose(5, 0.0);
        assert_eq!(c.wait, 3.0, "a switch waits 3 s");
        assert!(!c.due(true, 2.9) && c.due(true, 3.1));
        c.chose(5, 3.1);
        assert_eq!(c.wait, 1.0);
    }

    #[test]
    fn the_bandits_chances() {
        // csHumanMeleeLvl1: offensive 0.32, defensive 0.11, circle 0.73, fallback 0.42 (COMBAT.md 7)
        let st = Style {
            offensive: 0.32,
            defensive: 0.11,
            attack_staggered_mult: 1.0,
            power_attack_staggered_mult: 1.0,
            bash_mult: 1.0,
            bash_recoil_mult: 1.0,
            bash_attack_mult: 1.0,
            bash_power_attack_mult: 1.0,
            circle_mult: 0.73,
            fallback_mult: 0.42,
            power_attack_blocking_mult: 1.0,
            special_attack_mult: 0.0,
            strafe_mult: 0.5,
        };
        let calm = AttackSituation { target_staggered: false, attacker_blocking: false, target_drawing_or_swinging: false, target_has_magic: false, since_last_attack: None };
        assert!((attack_chance(&st, &calm) - 0.354).abs() < 1e-3);
        assert_eq!(attack_chance(&st, &AttackSituation { attacker_blocking: true, target_drawing_or_swinging: true, ..calm }), 0.0, "never while blocking a swing");
        assert!((attack_chance(&st, &AttackSituation { since_last_attack: Some(10.0), ..calm }) - 0.531).abs() < 1e-3);
        assert!((circle_chance(&st) - 0.5475).abs() < 1e-4);
        assert!((fallback_chance(&st) - 0.21).abs() < 1e-4);
        let bt = BashTarget { recoiling: false, power_attacking: false, attacking: false, blocking_facing: true };
        assert_eq!(bash_chance(&st, &bt), 0.0);
        assert!((bash_chance(&st, &BashTarget { blocking_facing: false, ..bt }) - 0.04425).abs() < 1e-5);
    }

    #[test]
    fn trees_and_blocks() {
        let mut r = crate::rng::Rolls { seed: 4, entity: 1, stream: crate::rng::stream::COMBAT, tick: 0, n: 0 };
        let mut attacks = 0;
        for _ in 0..10_000 {
            if melee_choice(0.0, 0.354, &mut r) == MeleeChoice::Attack {
                attacks += 1;
            }
        }
        assert!((3300..3800).contains(&attacks), "{attacks}");
        assert_eq!(melee_choice(1.0, 1.0, &mut r), MeleeChoice::SpecialAttack);
        // block attack: inside 1.25 x the strike angle, within reach x 1.5 + radius now or 0.5 s ahead; 1..2 s
        let bi = BlockAttackInputs { target_drawing: true, inside_strike_angle: true, combat_radius: 40.0, target_reach: 100.0, dist_sq_now: 300.0 * 300.0, dist_sq_ahead: 180.0 * 180.0 };
        let d = block_attack_enter(&bi, &mut r).unwrap();
        assert!((1.0..=2.0).contains(&d));
        assert_eq!(block_attack_enter(&BlockAttackInputs { dist_sq_ahead: 200.0 * 200.0, ..bi }, &mut r), None, "190 reach");
        assert!(check_stop_blocking(false, false, true) && !check_stop_blocking(false, true, true) && !check_stop_blocking(true, false, false));
        // the guard: the bandit (defensive 0.11): start distance 32 + 0.11 x 160 + radii + reach; 4 + 4 x 0.22 = 4.88 s
        let st = Style {
            offensive: 0.32,
            defensive: 0.11,
            attack_staggered_mult: 1.0,
            power_attack_staggered_mult: 1.0,
            bash_mult: 1.0,
            bash_recoil_mult: 1.0,
            bash_attack_mult: 1.0,
            bash_power_attack_mult: 1.0,
            circle_mult: 0.73,
            fallback_mult: 0.42,
            power_attack_blocking_mult: 1.0,
            special_attack_mult: 0.0,
            strafe_mult: 0.5,
        };
        let gi = GuardInputs { target_ok: true, target_closing_speed: 0.0, dist_sq_ahead: 190.0 * 190.0, radii: 50.0, target_reach: 100.0, target_has_magic: false };
        let dur = guard_enter(&st, &gi).unwrap();
        assert!((dur - 4.88).abs() < 1e-3, "{dur}");
        assert_eq!(guard_enter(&st, &GuardInputs { target_closing_speed: -200.0, ..gi }), None);
        assert!((block_chance(&st, false) - 0.0275).abs() < 1e-6 && (block_chance(&st, true) - 0.11).abs() < 1e-6);
    }

    #[test]
    fn the_attack_pick() {
        let st = Style {
            offensive: 0.5,
            defensive: 0.5,
            attack_staggered_mult: 1.0,
            power_attack_staggered_mult: 2.0,
            bash_mult: 1.0,
            bash_recoil_mult: 1.0,
            bash_attack_mult: 1.0,
            bash_power_attack_mult: 1.0,
            circle_mult: 0.5,
            fallback_mult: 0.5,
            power_attack_blocking_mult: 0.0,
            special_attack_mult: 0.0,
            strafe_mult: 0.5,
        };
        let light = AttackOption { chance: 1.0, power: false, cost: 0.0, last_used: -100.0, recovery: 0.0, angle_ok: true, starts: true };
        let power = AttackOption { chance: 0.2, power: true, cost: 20.0, ..light };
        let mut r = crate::rng::Rolls { seed: 9, entity: 1, stream: crate::rng::stream::COMBAT, tick: 0, n: 0 };
        let mut n = [0; 2];
        for _ in 0..12_000 {
            n[pick_attack(&st, &[light, power], 50.0, false, false, 0.0, &mut r).unwrap()] += 1;
        }
        // P(power) = (0.2/1.2) x 0.2 accepted, rest re-drawn -> light: about 0.2/1.2*0.2 = 3.3%
        assert!((300..520).contains(&n[1]), "{n:?}");
        // against a blocking target facing us a power attack's weight is x 0 here: never
        assert!((0..300).all(|_| pick_attack(&st, &[light, power], 50.0, false, true, 0.0, &mut r) == Some(0)));
        // no stamina: only the free attack; recovering: not available
        assert_eq!(pick_attack(&st, &[power], 0.0, false, false, 0.0, &mut r), None);
        assert_eq!(pick_attack(&st, &[AttackOption { last_used: 0.0, recovery: 1.0, ..light }], 50.0, false, false, 0.5, &mut r), None);
    }

    #[test]
    fn stealth_points_and_removal() {
        let mut e = entry(3);
        e.stealth_points = 50.0;
        e.level = 10;
        update_stealth_points(&mut e, 0.1, 1.0, -100.0, -100.0);
        assert!((e.stealth_points - 47.0).abs() < 1e-4, "drain 10 x 3 x 0.1");
        e.level = -20;
        e.lost = true;
        e.lost_at = 0.0;
        e.last_known = 0.0;
        e.last_detected = f32::MIN;
        update_stealth_points(&mut e, 1.0, 5.0, -100.0, -100.0);
        assert!((e.stealth_points - 47.0).abs() < 1e-4, "within the 10 s wait");
        update_stealth_points(&mut e, 1.0, 11.0, -100.0, -100.0);
        assert!((e.stealth_points - 52.0).abs() < 1e-4, "max(20 x 0.2, 5) per s");
        // removal
        let mut lost = entry(4);
        lost.lost = true;
        lost.lost_at = 0.0;
        lost.last_known = 0.0;
        assert!(!remove_target(&lost, 20.0, false, true, true, false));
        assert!(remove_target(&lost, 31.0, false, true, true, false), "nobody attacks it");
        lost.attackers = 1;
        assert!(!remove_target(&lost, 31.0, false, true, true, false));
        assert!(remove_target(&lost, 61.0, false, false, true, false), "nobody within 4096");
        assert!(remove_target(&entry(5), 0.0, false, true, false, true), "gone");
    }
}

/// SE 49713: `x` mapped from [a, b] onto [lo, hi], clamped.
pub fn map_clamped(x: f32, a: f32, b: f32, lo: f32, hi: f32) -> f32 {
    let mut t = (x - a) / (b - a);
    if 1.0 < t {
        t = 1.0;
    } else if t < 0.0 {
        t = 0.0;
    }
    (hi - lo) * t + lo
}

/// SE 46061: the squared distance between two actors' points, horizontal only unless their vertical gap is at least
/// half the taller one's height (heights: SE 36448).
pub fn actor_dist_sq(a: [f32; 3], a_height: f32, b: [f32; 3], b_height: f32) -> f32 {
    let dz = a[2] - b[2];
    let tall = if a_height <= b_height { b_height } else { a_height };
    let mut d = (a[1] - b[1]) * (a[1] - b[1]) + (a[0] - b[0]) * (a[0] - b[0]);
    if tall * 0.5 <= ((a_height - b_height) * 0.5 + dz).abs() {
        d += dz * dz;
    }
    d
}

/// SE 68821: the heading of a vector: atan(x / y), + pi when y < 0; on the x axis pi / 2 (x > 0) or 3 pi / 2.
pub fn heading_of(v: [f32; 3]) -> f32 {
    if v[1] == 0.0 {
        if 0.0 < v[0] {
            return 1.570_796_4;
        }
        return 4.712_389;
    }
    let h = crate::dmath::atan(v[0] / v[1]);
    if v[1] < 0.0 {
        h + std::f32::consts::PI
    } else {
        h
    }
}

/// SE 46033 for a non-player attacker: the angle (degrees) between where the attacker faces (its heading, plus the
/// attack's angle offset, ATKD +0x2C degrees) and the direction from `from` to `to`, within the attack's strike angle
/// (ATKD +0x30; fCombatHitConeAngle 35 without an attack) x `mult`, or x fCombatDeadActorHitConeMult 2 more against a
/// dead target. Returns (inside, the angle).
pub fn strike_angle_ok(heading: f32, from: [f32; 3], to: [f32; 3], attack_angle_deg: Option<f32>, strike_angle_deg: Option<f32>, mult: f32, target_dead: bool) -> (bool, f32) {
    let dir = heading_of([to[0] - from[0], to[1] - from[1], to[2] - from[2]]);
    let off = attack_angle_deg.map_or(0.0, |a| a * 0.017_453_292);
    let mut d = ((heading + off) - dir).abs() * 57.295_776;
    if 180.0 < d {
        d = (d - 360.0).abs();
    }
    let cone = strike_angle_deg.unwrap_or(35.0);
    let ok = if cone * mult < d { target_dead && d <= 2.0 * cone * mult } else { true };
    (ok, d)
}

/// The world queries the attack-start check makes (physics and navmesh; the server answers them from its model).
pub trait AttackWorld {
    /// SE 32512 on the combat controller: the strike point is usable (on the combat area's navmesh).
    fn strike_point_ok(&self, p: [f32; 3]) -> bool;
    /// `Actor::UpdateNavPos` (SE 46050): the attacker can move from `from` to `to` at `speed`, within `distance`.
    fn nav_ok(&self, from: [f32; 3], to: [f32; 3], speed: f32, distance: f32) -> bool;
    /// SE 46045: where an actor will be after `t` seconds (its movement controller's prediction, else position +
    /// velocity x t, kept at the position when that moves it more than fCombatAnticipatedLocationCheckDistance 32 along
    /// a blocked path).
    fn predict_attacker(&self, t: f32) -> [f32; 3];
    fn predict_target(&self, t: f32) -> [f32; 3];
    /// SE 46037 with layer 0x1E: a pick ray from the attacker's eye (offset onto `from`) to the target's point (onto
    /// `to`) hits nothing or the target.
    fn clear(&self, from: [f32; 3], to: [f32; 3]) -> bool;
}

/// One attack as the melee context's animation data has it (0x30-byte entries, SE 48146) and the context's numbers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AttackMove {
    /// +0x20: how far the animation moves the attacker (< 0: unknown, use its speed).
    pub move_dist: f32,
    /// +0x24: the animation time to the hit.
    pub duration: f32,
    /// +0x08..: the move in the attacker's frame; +0x14..: the strike point in its frame (x, y, z).
    pub movement: [f32; 3],
    pub strike: [f32; 3],
    /// ATKD +0x2C (attack angle) and +0x30 (strike angle), degrees.
    pub attack_angle: f32,
    pub strike_angle: f32,
}

/// The attacker, target and context state the check reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AttackStartState {
    pub pos: [f32; 3],
    /// The attacker's rotation matrix rows (TESObjectREFR::GetRotationMatrix) and heading (vfunc +0x528).
    pub rot: [[f32; 3]; 3],
    pub heading: f32,
    pub height: f32,
    pub target_pos: [f32; 3],
    pub target_height: f32,
    /// The current speeds (SE 36932: middle-high process +0x2A8).
    pub speed: f32,
    pub target_speed: f32,
    /// The context's reach (+0x00) and time scale (+0x34), the controller's radius (+0x10 -> +0x1A8).
    pub reach: f32,
    pub time_mult: f32,
    pub radius: f32,
    /// The target is the player and not moving away from the attacker (SE 46062 false): it is anticipated at half the
    /// time (fCombatAttackPlayerAnticipateMult 0.5).
    pub target_is_player_not_retreating: bool,
    pub target_dead: bool,
}

fn rotate(r: &[[f32; 3]; 3], p: [f32; 3]) -> [f32; 3] {
    // the engine's component order (0x140837A40): x' = y r01 + x r00 + z r02, y' = x r10 + y r11 + z r12, ...
    [p[1] * r[0][1] + p[0] * r[0][0] + p[2] * r[0][2], p[0] * r[1][0] + p[1] * r[1][1] + p[2] * r[1][2], p[0] * r[2][0] + p[1] * r[2][1] + p[2] * r[2][2]]
}

/// `CombatBehaviorContextMelee`'s attack-start check (0x140837A40, SE 48140; the Address Library names it after a
/// mod's hook there): can this attack start now? GMSTs: fCombatAttackStationaryAttackDistance 5,
/// fCombatAttackMovingAttackDistance 32, fCombatAttackAllowedOverrunDistance 128, fCombatAttackMovingAttackReachMult 0.9,
/// fCombatAttackMovingStrikeAngleMult 1.5, fCombatAttackPlayerAnticipateMult 0.5 (exe; Skyrim.esm overrides none).
pub fn attack_can_start(s: &AttackStartState, m: &AttackMove, w: &dyn AttackWorld) -> bool {
    let t = m.duration * s.time_mult;
    let mv = if m.move_dist < 0.0 { s.speed * t } else { m.move_dist };
    let reach_all = mv + s.reach + s.radius + s.target_speed * t;
    if actor_dist_sq(s.pos, s.height, s.target_pos, s.target_height) > reach_all * reach_all {
        return false;
    }
    let sp = rotate(&s.rot, [m.strike[0], m.strike[1], m.strike[2]]);
    let strike = [sp[0] + s.pos[0], sp[1] + s.pos[1], sp[2] + s.pos[2]];
    if !w.strike_point_ok(strike) {
        return false;
    }
    let mut end = s.pos;
    if 0.0 < m.move_dist || m.move_dist == 0.0 {
        if 5.0 < mv {
            // pos + r0 x + r1 y + r2 z, summed in that order
            let (r, v) = (&s.rot, m.movement);
            end = [end[0] + r[0][0] * v[0] + r[0][1] * v[1] + r[0][2] * v[2], end[1] + r[1][0] * v[0] + r[1][1] * v[1] + r[1][2] * v[2], end[2] + r[2][0] * v[0] + r[2][1] * v[1] + r[2][2] * v[2]];
            if 32.0 < mv {
                let dist = if mv <= 128.0 * 2.0 { map_clamped(mv, 32.0, 256.0, 0.0, 128.0) } else { mv - 128.0 };
                if !w.nav_ok(s.pos, end, mv / t, dist) {
                    return false;
                }
            }
        }
    } else {
        end = w.predict_attacker(t);
    }
    let tt = if s.target_is_player_not_retreating { 0.5 * t } else { t };
    let tp = w.predict_target(tt);
    let d2 = actor_dist_sq(end, s.height, tp, s.target_height);
    let (dx, dy, dz) = (end[0] - s.pos[0], end[1] - s.pos[1], end[2] - s.pos[2]);
    let stationary = dx * dx + dy * dy + dz * dz <= 32.0 * 32.0;
    let r = (if stationary { 1.0 } else { 0.9 }) * s.reach + s.radius;
    if d2 > r * r {
        return false;
    }
    if !stationary && !strike_angle_ok(s.heading, end, tp, Some(m.attack_angle), Some(m.strike_angle), 1.5, s.target_dead).0 {
        return false;
    }
    w.clear(end, tp)
}
