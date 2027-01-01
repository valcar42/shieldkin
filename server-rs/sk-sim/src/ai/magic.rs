//! Magic combat AI: docs/re/AI.md section 13. SkyrimVR.exe 1.4.15: `CombatBehaviorTreeMagic` 0x140835130, the cast
//! chances `CombatBehaviorContextMagic::CalcCastMagicChance` 0x140834240 / `CalcDualCastMagicChance` 0x140834280, the
//! casters' chance (vfunc +0x40: 1 for every caster but `CombatMagicCasterOffensive` 0x1407AD870), the equip checks
//! (`CombatMagicCaster::sub_1407821F0` 0x1407AD540, `CombatMagicCasterOffensive` +0x30 / +0x38), the skill check
//! (`CombatMagicItemSkillChecker` 0x1407ACE70) and the item's ranges (`CombatInventoryItemMagic` vtable 0x141704F90).
//! Which caster type a spell gets (a runtime registry keyed by the effect's archetype, actor value, delivery and hand,
//! DAT_143010030) and the choice among several usable spells are not decompiled yet.
use super::combat::{lerp, roll};
use crate::rng::Rolls;

/// The caster archetypes (one `CombatMagicCaster` subclass each).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caster {
    Offensive,
    Ward,
    Restore,
    Summon,
    Stagger,
    Disarm,
    Cloak,
    Light,
    Invisibility,
    BoundItem,
    Armor,
    TargetEffect,
    Reanimate,
    Paralyze,
    Script,
}

/// MagicSystem::CastingType (the spell's vfunc +0x2A8): 0 constant effect, 1 fire and forget, 2 concentration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CastingType {
    ConstantEffect,
    FireAndForget,
    Concentration,
}

/// The cast chance (`CalcCastMagicChance` -> the caster's vfunc +0x40): the offensive caster uses its CSTY offensive
/// value: fire and forget lerp(offensive, fCombatCastImmediateOffensiveMagicChanceMin 0.05, Max 0.75) (0x1408709C0),
/// otherwise lerp(offensive, fCombatCastConcentrationOffensiveMagicChanceMin 0.25, Max 1) (0x140870AD0); every other
/// caster 1 (0x1407ACFE0).
pub fn cast_chance(caster: Caster, casting: CastingType, offensive: f32) -> f32 {
    match caster {
        Caster::Offensive => {
            if casting == CastingType::FireAndForget {
                lerp(offensive, 0.05, 0.75)
            } else {
                lerp(offensive, 0.25, 1.0)
            }
        }
        _ => 1.0,
    }
}

/// `CalcDualCastMagicChance`: cast chance x fCombatMagicDualCastChance (0.33) when the item's vfunc +0xA8 returns 0
/// (not decoded: which items it excludes), else 0.
pub fn dual_cast_chance(cast: f32, item_allows_dual: bool) -> f32 {
    if item_allows_dual {
        cast * 0.33
    } else {
        0.0
    }
}

/// One pass of a casting branch (`Cast Immediate Repeat` / `Cast Concentration Repeat`): Prepare Dual Cast (dual
/// chance) -> dual cast, Cast (cast chance), else Idle 0.25 s. The branch is chosen by the spell's casting type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MagicChoice {
    DualCast,
    Cast,
    Idle,
}

pub fn magic_choice(cast: f32, dual: f32, rolls: &mut Rolls) -> MagicChoice {
    if roll(dual, rolls) {
        return MagicChoice::DualCast;
    }
    if roll(cast, rolls) {
        return MagicChoice::Cast;
    }
    MagicChoice::Idle
}

/// The base equip check (0x1407AD540): a spell with a cost (item +0x40 > 0) needs more of its casting actor value
/// (magicka, from GetActorValueForCost) than the cost; a free one always passes.
pub fn can_afford(cost: f32, casting_av_value: f32) -> bool {
    !(0.0 < cost) || cost < casting_av_value
}

/// The offensive caster's equip / unequip checks (+0x30, +0x38): their timers must have run out (now - start > wait),
/// and to equip, `can_afford`.
pub fn offensive_may_equip(now: f32, timer_start: f32, timer_wait: f32, affordable: bool) -> bool {
    let el = now - timer_start;
    timer_wait <= el && el != timer_wait && affordable
}

/// `CombatMagicItemSkillChecker` (0x1407ACE70): an effect with a skill (effect +0x78 != -1) needs the caster's skill
/// actor value to be at least its minimum skill (+0xA8).
pub fn skill_ok(effect_has_skill: bool, min_skill: i32, caster_skill: f32) -> bool {
    !effect_has_skill || min_skill as f32 <= caster_skill
}

/// The item's ranges (+0x30 min, +0x34 max): the optimal range = min + (max - min) x fCombatInventoryOptimalRangePercent
/// 0.75 (0x1407AAA00); a max range <= 0 means unlimited (0x1407AAA20).
pub fn optimal_range(min: f32, max: f32) -> f32 {
    (max - min) * 0.75 + min
}
pub fn max_range(max: f32) -> f32 {
    if max <= 0.0 {
        f32::MAX
    } else {
        max
    }
}

// ---- which caster a spell gets, and its score (CombatMagicItemData 0x1407AC540 / 0x1407AC8F0) ----

/// One row of the static table at 0x141EB17B0 (23 rows: the count 0x141EB1C30 is 0x17; 0x30 bytes) the runtime registry
/// DAT_143010030 is built from (0x1407AC9F0): the key (effect archetype, its actor value or 0xFF, the item flag +0x4C =
/// the spell is delivered to self (CombatMagicItemData ctor 0x1407AC290: MagicItem vfunc +0x2B8 GetDelivery == 0),
/// the effect's Hostile flag), the score multiplier, the minimum time between casts (a setting), the caster it creates
/// (None: no caster), and how the effect's base value and its adjustment are taken.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Row {
    pub archetype: u32,
    pub av: u8,
    pub item_flag: bool,
    pub hostile: bool,
    pub mult: f32,
    pub min_cast_time: f32,
    pub caster: Option<Caster>,
    /// The base (+0x20): the effect's magnitude (0 with MGEF flag 0x400 no magnitude) or its +0x18 field.
    pub base_is_magnitude: bool,
    pub adjust: Adjust,
}

/// The adjustment (+0x28).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Adjust {
    /// 0x1407B2000: a hostile effect with a resist actor value is scaled by the target's resistance.
    Resist,
    /// 0x1407B2080: as Resist, and then only while the target has more than 20% of the value and is a caster (Magicka,
    /// SE 46041) or melee-armed (Stamina); else 0.
    ResistIfUseful,
    /// 0x1407B2110: the effect's MGEF +0x14C.
    MgefField,
}

/// Actor values: Health 0x18, Magicka 0x19, Stamina 0x1A; Paralysis 0x35; 0x3F (ward power).
pub const ROWS: [Row; 23] = {
    use Adjust::*;
    use Caster::*;
    const fn r(archetype: u32, av: u8, item_flag: bool, hostile: bool, mult: f32, min_cast_time: f32, caster: Option<Caster>, base_is_magnitude: bool, adjust: Adjust) -> Row {
        Row { archetype, av, item_flag, hostile, mult, min_cast_time, caster, base_is_magnitude, adjust }
    }
    [
        r(0, 0x18, false, true, 1.0, 3.0, Some(Offensive), true, Resist), // fCombatMagicOffensiveMinCastTime
        r(0, 0x19, false, true, 0.5, 3.0, None, true, ResistIfUseful),
        r(0, 0x1A, false, true, 0.33, 3.0, None, true, ResistIfUseful),
        r(33, 0xFF, false, true, 10.0, 1.0, Some(Stagger), true, Resist), // fCombatMagicDefaultMinCastTime
        r(9, 0xFF, false, true, 10.0, 1.0, Some(Disarm), true, Resist),
        r(10, 0xFF, false, true, 10.0, 10.0, Some(TargetEffect), true, Resist), // fCombatMagicTargetEffectMinCastTime
        r(42, 0x01, false, true, 5.0, 10.0, Some(TargetEffect), true, Resist),
        r(24, 0x01, false, true, 3.0, 10.0, Some(TargetEffect), true, Resist),
        r(21, 0x35, false, true, 20.0, 2.0, Some(Paralyze), false, Resist), // fCombatMagicParalyzeMinCastTime
        r(1, 0xFF, false, true, 1.0, 1.0, Some(Script), false, MgefField),
        r(0, 0x18, true, false, 1.0, 1.0, Some(Restore), true, Resist),
        r(0, 0x19, true, false, 0.33, 1.0, Some(Restore), true, Resist),
        r(0, 0x1A, true, false, 0.1, 1.0, None, true, Resist),
        r(0, 0x3F, true, false, 1.0, 1.5, Some(Ward), true, Resist), // fCombatMagicWardMinCastTime
        r(18, 0xFF, true, false, 1.0, 15.0, Some(Summon), false, Resist), // fCombatMagicSummonMinCastTime
        r(18, 0xFF, false, false, 1.0, 15.0, Some(Summon), false, Resist),
        r(35, 0xFF, true, false, 1.0, 5.0, Some(Cloak), true, Resist), // fCombatMagicCloakMinCastTime
        r(12, 0xFF, true, false, 1.0, 10.0, Some(Light), true, Resist), // fCombatMagicLightMinCastTime
        r(11, 0x36, true, false, 1.0, 15.0, Some(Invisibility), false, Resist), // fCombatMagicInvisibilityMinCastTime
        r(17, 0xFF, true, false, 1.0, 1.0, Some(BoundItem), false, Resist), // fCombatMagicDefaultMinCastTime
        r(0, 0x27, true, false, 1.0, 15.0, Some(Armor), true, Resist), // DamageResist; fCombatMagicArmorMinCastTime
        r(22, 0xFF, false, false, 10.0, 15.0, Some(Reanimate), true, Resist), // fCombatMagicReanimateMinCastTime
        r(1, 0xFF, true, false, 1.0, 1.0, Some(Script), false, MgefField),
    ]
};

/// The row for an effect: (archetype, its actor value if the archetype uses one else 0xFF, the item's +0x4C flag, the
/// effect's Hostile flag (MGEF flags bit 0)). The engine tries the actor value key, then, for an archetype with a
/// secondary actor value (MGEF +0xE0), that one with the effect's +0xBC as the weight.
pub fn row_for(archetype: u32, av: u8, item_flag: bool, hostile: bool) -> Option<&'static Row> {
    ROWS.iter().find(|r| r.archetype == archetype && r.av == av && r.item_flag == item_flag && r.hostile == hostile)
}

/// One effect's score (0x1407AC8F0): `row.mult x adjust(duration_term x base x weight)` with duration_term =
/// fCombatMagicConcentrationScoreDuration 3 for a concentration item, else max(the effect's duration, 1); plus, for an
/// effect with neither "no magnitude" nor "no duration" (MGEF flags 0x600) and a taper weight > 0, taper duration x
/// taper weight x 0.5.
pub fn effect_score(row: &Row, base: f32, weight: f32, concentration: bool, duration: i32, taper: Option<(f32, f32)>, adjusted: impl Fn(f32) -> f32) -> f32 {
    let mut d = if concentration { 3.0 } else if (duration as f32) <= 1.0 { 1.0 } else { duration as f32 };
    if let Some((taper_duration, taper_weight)) = taper {
        if 0.0 < taper_weight {
            d += taper_duration * taper_weight * 0.5;
        }
    }
    adjusted(d * base * weight) * row.mult
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chances() {
        assert!((cast_chance(Caster::Offensive, CastingType::FireAndForget, 0.5) - 0.4).abs() < 1e-6);
        assert!((cast_chance(Caster::Offensive, CastingType::Concentration, 0.5) - 0.625).abs() < 1e-6);
        assert_eq!(cast_chance(Caster::Restore, CastingType::FireAndForget, 0.5), 1.0);
        assert!((dual_cast_chance(0.4, true) - 0.132).abs() < 1e-6);
        assert_eq!(dual_cast_chance(0.4, false), 0.0);
        let mut r = Rolls { seed: 2, entity: 1, stream: crate::rng::stream::COMBAT, tick: 0, n: 0 };
        let mut n = [0; 3];
        for _ in 0..10_000 {
            n[magic_choice(0.4, 0.132, &mut r) as usize] += 1;
        }
        // dual 13.2%, then cast 0.868 x 0.4 = 34.7%, idle 52.1%
        assert!((1150..1500).contains(&n[0]) && (3250..3700).contains(&n[1]), "{n:?}");
    }

    #[test]
    fn equip_checks() {
        assert!(can_afford(0.0, 0.0) && can_afford(30.0, 31.0) && !can_afford(30.0, 30.0));
        assert!(offensive_may_equip(5.0, 0.0, 4.0, true) && !offensive_may_equip(3.0, 0.0, 4.0, true) && !offensive_may_equip(5.0, 0.0, 4.0, false));
        assert!(skill_ok(true, 25, 30.0) && !skill_ok(true, 50, 30.0) && skill_ok(false, 100, 0.0));
        assert_eq!(optimal_range(0.0, 1000.0), 750.0);
        assert_eq!(max_range(0.0), f32::MAX);
    }

    #[test]
    fn classification_and_scores() {
        // a firebolt: ValueModifier on Health, hostile -> Offensive; a heal on self -> Restore
        assert_eq!(row_for(0, 0x18, false, true).unwrap().caster, Some(Caster::Offensive));
        assert_eq!(row_for(0, 0x18, true, false).unwrap().caster, Some(Caster::Restore));
        assert_eq!(row_for(18, 0xFF, false, false).unwrap().min_cast_time, 15.0);
        assert!(row_for(0, 0x19, false, true).unwrap().caster.is_none(), "magicka damage scores but makes no caster");
        assert!(row_for(11, 0xFF, false, false).is_none(), "invisibility is not in this table");
        // Firebolt 25 points, 1 s: 1 x 25 x 1 = 25; concentration Flames 8/s: 3 x 8 = 24
        let off = row_for(0, 0x18, false, true).unwrap();
        assert_eq!(effect_score(off, 25.0, 1.0, false, 1, None, |v| v), 25.0);
        assert_eq!(effect_score(off, 8.0, 1.0, true, 0, None, |v| v), 24.0);
        // a damage-over-time: duration 3 and a taper of 2 s at weight 0.5 -> (3 + 0.5) x 10 = 35
        assert_eq!(effect_score(off, 10.0, 1.0, false, 3, Some((2.0, 0.5)), |v| v), 35.0);
    }
}
