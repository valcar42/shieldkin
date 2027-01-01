//! Combat resolution: what one attack does, decided once on the server and kept in the state hash.
//!
//! The rules are SkyrimVR.exe 1.4.15's, decompiled in docs/re/COMBAT.md (sections 1-5) with the settings the game uses
//! (Skyrim.esm..SkyrimVR.esm's GMSTs where they set one, else the exe's compiled default; both named below). The timings
//! of an attack's animation (hit frame, next-attack window) are the game's MEASURED ones (docs/sim/COMBAT-PARITY.md,
//! tools/train/arena_data.py ACTION_TIMING): the behaviour graph decides them, not code.
//!
//! - `Stats`: a combatant's loadout (weapon, armour, shield, skills, mass, the race's attack data, its combat style).
//!   Set by the server's `Fighter` input; every game applies it, so every sim resolves a hit the same way.
//! - `Fighter`: the stats plus what changes (stamina, the guard, the attack in flight, stagger and recoil).
//! - `Combat`: the fighters by entity, a trailing state section (encoded only when used).
//! - The attack's life: `start` (the Attack input) -> the hit frame (`resolve`: target test, damage, armour, block,
//!   stagger, recoil, death) -> the next-attack window.
use crate::codec::{DecodeError, R, W};
use crate::dmath;
use crate::state::{EntityId, Tick, Vec3};
use std::collections::BTreeMap;

pub mod blow;
pub mod loadout;
pub mod magic;
pub mod presets;
pub mod shouts;

// ---- the settings (effective values: ESM where set, else the exe's) ----

/// fCombatDistance (ESM 141, exe 128): melee reach = this x the weapon's reach x scale.
pub const COMBAT_DISTANCE: f32 = 141.0;
/// fCombatBashReach (ESM 141).
pub const COMBAT_BASH_REACH: f32 = 141.0;
/// fCombatHitConeAngle (exe 35): the block arc, and the cone of an attack without attack data.
pub const HIT_CONE_ANGLE: f32 = 35.0;
/// fObjectHitWeaponReach / TwoHandReach / H2HReach (exe 150 / 112 / 64) and fHitCasterSizeSmall (12): the fallback cast.
pub const OBJECT_HIT_WEAPON_REACH: f32 = 150.0;
pub const OBJECT_HIT_TWO_HAND_REACH: f32 = 112.0;
pub const OBJECT_HIT_H2H_REACH: f32 = 64.0;
pub const HIT_CASTER_SIZE_SMALL: f32 = 12.0;
/// The fallback cast meets a body's collision, not its bound: MEASURED (COMBAT.md 1: the cast's edge straight ahead is
/// 182-185 from the feet = 150 + 12 + about 22).
pub const CAST_BODY_DEPTH: f32 = 22.0;
/// fDamageWeaponMult (1); fDamagePCSkillMin / Max (1 / ESM 1.5); fDamageSkillMin / Max (1 / 3).
pub const DAMAGE_WEAPON_MULT: f32 = 1.0;
pub const DAMAGE_PC_SKILL_MIN: f32 = 1.0;
pub const DAMAGE_PC_SKILL_MAX: f32 = 1.5;
pub const DAMAGE_SKILL_MIN: f32 = 1.0;
pub const DAMAGE_SKILL_MAX: f32 = 3.0;
/// fArmorScalingFactor (ESM 0.12), fArmorBaseFactor (ESM 0.03 a piece, as a fraction), fMaxArmorRating (ESM 80).
pub const ARMOR_SCALING_FACTOR: f32 = 0.12;
pub const ARMOR_BASE_FACTOR: f32 = 0.03;
pub const MAX_ARMOR_RATING: f32 = 80.0;
/// fArmorRatingBase (1) / fArmorRatingMax (2.5): the block skill's factor 1 + 1.5 Block / 100.
pub const ARMOR_RATING_BASE: f32 = 1.0;
pub const ARMOR_RATING_MAX: f32 = 2.5;
/// fShieldBaseFactor / fShieldScalingFactor (ESM 0.45 / 0.20); fBlockWeaponBase / fBlockWeaponScaling (ESM 0.30 / 0.20).
pub const SHIELD_BASE_FACTOR: f32 = 0.45;
pub const SHIELD_SCALING_FACTOR: f32 = 0.20;
pub const BLOCK_WEAPON_BASE: f32 = 0.30;
pub const BLOCK_WEAPON_SCALING: f32 = 0.20;
/// fBlockPowerAttackMult (ESM 0.66); fPlayerMaxResistance (exe 85): the block's cap.
pub const BLOCK_POWER_ATTACK_MULT: f32 = 0.66;
pub const PLAYER_MAX_RESISTANCE: f32 = 85.0;
/// fStaminaBlockDmgMult (ESM 0.25), fStaminaBlockStaggerMult (exe 5), fStaminaBlockBase (ESM 0).
pub const STAMINA_BLOCK_DMG_MULT: f32 = 0.25;
pub const STAMINA_BLOCK_STAGGER_MULT: f32 = 5.0;
pub const STAMINA_BLOCK_BASE: f32 = 0.0;
/// fStaminaAttackWeaponBase / Mult (ESM 20 / 1), fPowerAttackStaminaPenalty (ESM 2), fStaminaBashBase (ESM 35),
/// fStaminaPowerBashBase (ESM 55).
pub const STAMINA_ATTACK_WEAPON_BASE: f32 = 20.0;
pub const STAMINA_ATTACK_WEAPON_MULT: f32 = 1.0;
pub const POWER_ATTACK_STAMINA_PENALTY: f32 = 2.0;
pub const STAMINA_BASH_BASE: f32 = 35.0;
pub const STAMINA_POWER_BASH_BASE: f32 = 55.0;
/// fShieldBashMin / Max (ESM 0.05 / 0.25), fShieldBashPCMin / Max (exe 0.1 / ESM 0.25); fWeaponBashMin (exe 0.1),
/// fWeaponBashMax (ESM 0.25), fWeaponBashPCMin / Max (exe 0.1 / 0.5).
pub const SHIELD_BASH: (f32, f32) = (0.05, 0.25);
pub const SHIELD_BASH_PC: (f32, f32) = (0.1, 0.25);
pub const WEAPON_BASH: (f32, f32) = (0.1, 0.25);
pub const WEAPON_BASH_PC: (f32, f32) = (0.1, 0.5);
/// Stagger (+0x3CE390, +0x3CDFE0, +0x3CE310): fStaggerMassMult 1 / Base 0, fStaggerMassOffsetBase (ESM 2.1) / Mult
/// 0.15, fStaggerPlayerMassMult (ESM 2.5), fStaggerAttackMult 0.01 / Base 0.5, fStaggerShieldMult 1, fStagger2WeapMult
/// 0.5, fStagger1WeapMult 0.2, fStaggerRecoilingMult 1.5, fStaggerRunningMult 1.5, fStaggerBlockingMult (ESM 0),
/// fStaggerMin (ESM 0), the blocker's: fStaggerBlockAttackShieldMult (ESM 0.001) / Base (ESM 0.01), fStaggerBlockMult
/// (ESM 0.005) / Base (ESM 0.001), the item ratings fStagger1WeapAR 10, fStaggerDaggerAR 5, fStagger2WeapAR 15,
/// fStaggerBowAR 5; iStaggerAttackChance (ESM 50).
pub const STAGGER_MASS_MULT: f32 = 1.0;
pub const STAGGER_MASS_BASE: f32 = 0.0;
pub const STAGGER_MASS_OFFSET_BASE: f32 = 2.1;
pub const STAGGER_MASS_OFFSET_MULT: f32 = 0.15;
pub const STAGGER_PLAYER_MASS_MULT: f32 = 2.5;
pub const STAGGER_ATTACK_MULT: f32 = 0.01;
pub const STAGGER_ATTACK_BASE: f32 = 0.5;
pub const STAGGER_RECOILING_MULT: f32 = 1.5;
pub const STAGGER_RUNNING_MULT: f32 = 1.5;
pub const STAGGER_BLOCKING_MULT: f32 = 0.0;
pub const STAGGER_MIN: f32 = 0.0;
pub const STAGGER_BLOCK_ATTACK_SHIELD_MULT: f32 = 0.001;
pub const STAGGER_BLOCK_ATTACK_SHIELD_BASE: f32 = 0.01;
pub const STAGGER_BLOCK_MULT: f32 = 0.005;
pub const STAGGER_BLOCK_BASE: f32 = 0.001;
pub const STAGGER_ATTACK_CHANCE: i32 = 50;
/// fDiffMultHPToPC (exe, Legendary ESM 3.0) and fDiffMultHPByPC, Very Easy .. Legendary: health damage only.
pub const DIFF_TO_PC: [f32; 6] = [0.5, 0.75, 1.0, 1.5, 2.0, 3.0];
pub const DIFF_BY_PC: [f32; 6] = [2.0, 1.5, 1.0, 0.75, 0.5, 0.25];
/// Adept.
pub const DEFAULT_DIFFICULTY: u8 = 2;
/// The player's sneak attack (HitData +0x76F230; COMBAT.md 5): x the weapon type's fCombatSneak*Mult (1H sword, axe, mace
/// and dagger 3; 2H sword and axe 2; hand 2), x fCombatDamageBonusSneakingMult 2 for a bow, when the target's detection
/// level of the attacker is below 1 (RequestDetectionLevel(target, player, 3) < 1).
pub fn sneak_mult(class: Class) -> f32 {
    match class {
        Class::OneHand | Class::Dagger => 3.0,
        Class::TwoHand | Class::Unarmed | Class::Bow => 2.0,
        Class::Staff => 1.0,
    }
}
/// fCombatStaminaRegenRateMult (ESM 0.35): stamina regenerates at the race's rate x this in combat.
pub const COMBAT_STAMINA_REGEN_MULT: f32 = 0.35;
/// fDamagedStaminaRegenDelay (ESM 0.5 s) after stamina is spent.
pub const DAMAGED_STAMINA_REGEN_DELAY: f32 = 0.5;
/// fCombatMagickaRegenRateMult (ESM 0.33) and fDamagedMagickaRegenDelay (ESM 0.5 s): MAGIC.md 5.
pub const COMBAT_MAGICKA_REGEN_MULT: f32 = 0.33;
pub const DAMAGED_MAGICKA_REGEN_DELAY: f32 = 0.5;
/// The spell cost's skill term (+0x3D0B90, MAGIC.md 1): the player's fMagicCasterPCSkillCostBase (ESM 0.0025),
/// fMagicPCSkillCostScale (ESM 0.65), mult 1; NPCs' fMagicCasterSkillCostBase 0.005, fMagicSkillCostScale 0.5,
/// fMagicCasterSkillCostMult (ESM 0.5).
pub const MAGIC_PC_SKILL_COST: (f32, f32, f32) = (0.0025, 0.65, 1.0);
pub const MAGIC_SKILL_COST: (f32, f32, f32) = (0.005, 0.5, 0.5);
/// The bow (COMBAT.md 6, +0x3CE8A0 / +0x3CE910): fArrowMinPower 0.35 until fArrowBowMinTime 0.8 s, then linear to 1 over
/// (fBowDrawTime 1.6667 - 0.8) / the bow's speed; the arrow flies at its PROJ speed x ((power - 0.35) / 0.65 x (1 -
/// fArrowMinVelocity 0.2) + 0.2).
pub const ARROW_MIN_POWER: f32 = 0.35;
pub const ARROW_BOW_MIN_TIME: f32 = 0.8;
pub const BOW_DRAW_TIME: f32 = 1.6667;
pub const ARROW_MIN_VELOCITY: f32 = 0.2;
/// fArrowWeakGravity (the exe's; no plugin overrides it): an arrow's gravity factor is this at no power, the PROJ's at
/// full (ArrowProjectile `+0x75CAC0`)
pub const ARROW_WEAK_GRAVITY: f32 = 1.75;
/// The arrows' PROJ gravity (every ArrowXProjectile but two odd ones: 0.35). Not carried per ammo yet.
pub const ARROW_PROJ_GRAVITY: f32 = 0.35;
/// Projectile::sub_14074FF20 `+0x77B240`: the velocity's z loses this x the gravity factor x the frame time (9.81 m/s^2 in
/// game units)
pub const PROJECTILE_GRAVITY: f32 = 686.378_66;
/// How long a projectile flies before the sim drops it (ours: the PROJ range is not carried; 5 s is past any range at
/// these speeds)
pub const MISSILE_MAX_SECS: f32 = 5.0;
/// `Hit.kind` for an arrow.
pub const ARROW_HIT: u8 = 5;
/// The Attack input's bow kinds: 4 draw, 5 release.
pub const KIND_DRAW: u8 = 4;
pub const KIND_RELEASE: u8 = 5;

/// +0x3CE8A0: the bow's power after `held` seconds of draw.
pub fn draw_power(held: f32, bow_speed: f32) -> f32 {
    let t = held - ARROW_BOW_MIN_TIME;
    if t <= 0.0 {
        return ARROW_MIN_POWER;
    }
    let span = (BOW_DRAW_TIME - ARROW_BOW_MIN_TIME) / if 0.0 < bow_speed { bow_speed } else { 1.0 };
    if t >= span {
        1.0
    } else {
        t / span * (1.0 - ARROW_MIN_POWER) + ARROW_MIN_POWER
    }
}

/// The draw that reaches full power (+0x3CE8A0's curve): fArrowBowMinTime + (fBowDrawTime - fArrowBowMinTime) / the bow's speed.
pub fn full_draw_secs(bow_speed: f32) -> f32 {
    ARROW_BOW_MIN_TIME + (BOW_DRAW_TIME - ARROW_BOW_MIN_TIME) / if 0.0 < bow_speed { bow_speed } else { 1.0 }
}

/// (mq-run round 227) An arrow's physical damage before the perks' critical, armour, block and difficulty (`arrow_land`):
/// (bow + arrow) x DAMAGE_WEAPON_MULT x the Marksman skill mult x the power x the reference's scale and damage mult, x the
/// player's sneak (x2 for a bow) when unseen.
pub fn arrow_physical(a: &Stats, player: bool, unseen: bool, power: f32) -> f32 {
    let mut physical = (a.weapon.damage + a.ammo_damage) * DAMAGE_WEAPON_MULT * skill_mult(a.weapon.skill, player) * power * a.ref_scale * a.damage_mult;
    if player && unseen {
        physical *= sneak_mult(Class::Bow);
    }
    physical
}

/// (mq-run round 227) An NPC's arrow on an NPC that does not block (no critical: the loader gives NPCs none, `Stats.crit_chance`
/// 0): `arrow_land`'s damage, `arrow_physical` x (1 - the target's armour share) x the difficulty (1 between NPCs).
pub fn npc_arrow_damage(a: &Stats, t: &Stats, power: f32) -> f32 {
    arrow_physical(a, false, false, power) * (1.0 - armor_reduction(t)) * difficulty_mult(a, false, t, false)
}

/// +0x3CE910: the arrow's speed as a share of its projectile's.
pub fn arrow_speed_mult(power: f32) -> f32 {
    (power - ARROW_MIN_POWER) / (1.0 - ARROW_MIN_POWER) * (1.0 - ARROW_MIN_VELOCITY) + ARROW_MIN_VELOCITY
}

/// The resistance cap for the player (fPlayerMaxResistance 85, each resist separately): MAGIC.md 4.
pub const RESIST_CAP_PLAYER: f32 = 85.0;

// ---- the animation's timings: MEASURED, not decompiled (the behaviour graph's) ----

/// Seconds from the command at weapon speed 1: (hit frame, AttackWinStart = when the next attack is accepted).
/// Iron Sword medians (COMBAT-PARITY.md; arena_data.py ACTION_TIMING): light n=6, power forward n=3 (the body moving
/// faster than 120 u/s), power in place n=3, bash n=1. Other weapons scale by their speed (provisional, as the arena).
pub const TIME_LIGHT: (f32, f32) = (0.35, 0.83);
pub const TIME_POWER_FORWARD: (f32, f32) = (0.72, 1.16);
pub const TIME_POWER_IN_PLACE: (f32, f32) = (0.25, 0.70);
pub const TIME_BASH: (f32, f32) = (0.98, 1.20);
pub const POWER_FORWARD_SPEED: f32 = 120.0;
/// Stagger, recoil (ActionRecoil) and large recoil (ActionLargeRecoil): the animations' lengths, UNMEASURED (the arena's).
pub const STAGGER_TIME: f32 = 0.7;
pub const RECOIL_TIME: f32 = 0.6;
pub const LARGE_RECOIL_TIME: f32 = 1.0;

fn ticks(secs: f32) -> Tick {
    let t = secs * crate::sim::TICK_HZ as f32 + 0.5;
    if t < 1.0 {
        1
    } else {
        t as Tick
    }
}

/// What an attack is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Kind {
    Light = 0,
    Power = 1,
    Bash = 2,
    PowerBash = 3,
}

impl Kind {
    pub fn from_u8(v: u8) -> Option<Kind> {
        Some(match v {
            0 => Kind::Light,
            1 => Kind::Power,
            2 => Kind::Bash,
            3 => Kind::PowerBash,
            _ => return None,
        })
    }
    pub fn power(self) -> bool {
        matches!(self, Kind::Power | Kind::PowerBash)
    }
    pub fn bash(self) -> bool {
        matches!(self, Kind::Bash | Kind::PowerBash)
    }
    /// An attack sent while blocking is a bash (the behaviour graph turns ActionRightAttack into one; COMBAT-PARITY.md).
    pub fn while_blocking(self) -> Kind {
        match self {
            Kind::Light => Kind::Bash,
            Kind::Power => Kind::PowerBash,
            k => k,
        }
    }
}

/// The weapon's class for the rules that depend on it (WEAP DNAM animation type).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Class {
    Unarmed = 0,
    OneHand = 1,
    Dagger = 2,
    TwoHand = 3,
    Bow = 4,
    Staff = 5,
}

impl Class {
    fn from_u8(v: u8) -> Result<Class, DecodeError> {
        Ok(match v {
            0 => Class::Unarmed,
            1 => Class::OneHand,
            2 => Class::Dagger,
            3 => Class::TwoHand,
            4 => Class::Bow,
            5 => Class::Staff,
            _ => return Err(DecodeError("bad weapon class")),
        })
    }
}

/// The weapon in the right hand (WEAP: damage, reach, speed, stagger, weight) and the wielder's skill in it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Weapon {
    pub form: u32,
    pub class: Class,
    pub damage: f32,
    pub reach: f32,
    pub speed: f32,
    pub stagger: f32,
    pub weight: f32,
    pub skill: f32,
}

/// One entry of the race's attack data (RACE ATKD) the sim uses for a kind of attack.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct AttackData {
    pub damage_mult: f32,
    pub stamina_mult: f32,
    pub stagger: f32,
    pub strike_angle: f32,
    pub attack_angle: f32,
    /// the ATKD's chance and recovery (the NPC's attack pick)
    pub chance: f32,
    pub recovery: f32,
    /// ATKD knockDown (+0x28 in the record, +0x40 in memory): a hit with this attack > 0 knocks the target down from the
    /// attacker's position with this magnitude, no roll (docs/re/RAGDOLL.md 2; the hit task +0x62F270). In the game's
    /// data only the beast races' sprinting attacks have one; every humanoid attack is 0.
    pub knockdown: f32,
    /// The knock-down of the attack's spell (ATKD spell) when it is an area spell with an explosion: the magic hit's area
    /// explosion (`+0x552BD0`, se33636) knocks each target it reaches down from the target's own position with the
    /// explosion's force, clamped to fMagicExplosionPowerMax 100 (docs/re/RAGDOLL.md 2: the giants' power attacks,
    /// crGiantClubSlam / crGiantStomp, force 100). 0: none (every humanoid attack).
    pub area_knock: f32,
}

/// The NordRace ATKD entries (combat.json): attackStart (light, 50 deg), attackPowerStartInPlace (x2, stagger 1, 35
/// deg, chance 0.2), bashStart (x0.5, stagger 0.5, chance 0.5), bashPowerStart (x1.5, stagger 1.5, chance 0.33).
/// Every humanoid race uses the same (COMBAT.md 1, "The strike angles").
pub const HUMANOID_ATTACKS: [AttackData; 4] = [
    AttackData { damage_mult: 1.0, stamina_mult: 1.0, stagger: 0.0, strike_angle: 50.0, attack_angle: 0.0, chance: 1.0, recovery: 0.0, knockdown: 0.0, area_knock: 0.0 },
    AttackData { damage_mult: 2.0, stamina_mult: 1.0, stagger: 1.0, strike_angle: 35.0, attack_angle: 0.0, chance: 0.2, recovery: 0.0, knockdown: 0.0, area_knock: 0.0 },
    AttackData { damage_mult: 0.5, stamina_mult: 1.0, stagger: 0.5, strike_angle: 35.0, attack_angle: 0.0, chance: 0.5, recovery: 0.0, knockdown: 0.0, area_knock: 0.0 },
    AttackData { damage_mult: 1.5, stamina_mult: 1.0, stagger: 1.5, strike_angle: 35.0, attack_angle: 0.0, chance: 0.33, recovery: 0.0, knockdown: 0.0, area_knock: 0.0 },
];

/// The element of a damage spell: its MGEF's resist AV and secondary (MAGIC.md 3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Element {
    /// no element (a generic magic damage)
    None = 0,
    /// FireResist; a taper burn (not ported)
    Fire = 1,
    /// FrostResist; Stamina by the same amount
    Frost = 2,
    /// ShockResist; Magicka x the record's second AV weight
    Shock = 3,
}

/// A spell in a hand: an aimed fire-and-forget damage spell (SPEL + its first MGEF + its PROJ). `form` 0: empty.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Spell {
    pub form: u32,
    /// the spell's cost before the caster's skill term (SPIT, or the effects' EffectCost sum: MAGIC.md 1)
    pub cost: f32,
    /// the caster's skill in the spell's school
    pub skill: f32,
    /// SPIT charge time (seconds)
    pub charge: f32,
    pub magnitude: f32,
    pub element: Element,
    /// the MGEF's second AV weight (a shock's magicka share)
    pub second_weight: f32,
    /// the projectile's speed (units/s) and collision radius
    pub speed: f32,
    pub radius: f32,
}

pub const NO_SPELL: Spell = Spell { form: 0, cost: 0.0, skill: 0.0, charge: 0.0, magnitude: 0.0, element: Element::None, second_weight: 0.0, speed: 1.0, radius: 0.0 };

/// A combatant's loadout: what the `Fighter` input carries. Static while it fights.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Stats {
    pub health: f32,
    pub stamina: f32,
    pub magicka: f32,
    /// the race's stamina and magicka regeneration, percent of the maximum a second (RACE: Nord 5 and 3)
    pub stamina_regen: f32,
    pub magicka_regen: f32,
    pub weapon: Weapon,
    /// RACE unarmed damage and reach (the UnarmedDamage AV; Nord 4 and 96)
    pub unarmed_damage: f32,
    pub unarmed_reach: f32,
    /// the worn armour's summed rating (after the armour skill) and how many pieces
    pub armor_rating: f32,
    pub armor_pieces: u8,
    /// the shield's rating, 0 without one
    pub shield: f32,
    /// the Block skill
    pub block: f32,
    /// the Mass AV (RACE mass; Nord 1)
    pub mass: f32,
    /// the actor's scale (ref scale x race height x NPC height: the reach) and its radius (+0x60A590: bound max y x
    /// scale, 16 empty)
    pub scale: f32,
    /// the reference's own scale (HitData::Populate multiplies the damage by it; 1 for the player)
    pub ref_scale: f32,
    pub radius: f32,
    /// perk entry 35 (ModAttackDamage) for this weapon: crNerfDamage05 0.5, crExtraDamage015 1.5 ...
    pub damage_mult: f32,
    /// the player's difficulty (0 Very Easy .. 5 Legendary); NPCs ignore it
    pub difficulty: u8,
    /// the race's attack data, by `Kind`
    pub attacks: [AttackData; 4],
    /// the combat style (CSTY), for the NPC runtime
    pub style: crate::ai::combat::Style,
    /// the spells in the right and left hand
    pub spells: [Spell; 2],
    /// resistances, percent: magic, fire, frost, shock (race abilities and gear)
    pub resist: [f32; 4],
    /// the arrows a bow shoots (AMMO damage, PROJ speed and collision radius)
    pub ammo_damage: f32,
    pub ammo_speed: f32,
    pub ammo_radius: f32,
    /// the critical-hit chance in thousandths (perk entries 1 and 17; 0 without the perks) and the weapon's critical
    /// damage (WEAP CRDT, with perk entry 2)
    pub crit_chance: f32,
    pub crit_damage: f32,
    /// the shouts it knows and its ShoutRecoveryMult (combat/shouts.rs)
    pub shouts: shouts::Shouts,
    /// a story NPC the server's story keeps (set by the server: simhost from its Story Guardian's list, as fights.rs `kept`): a
    /// lethal blow knocks it down instead (features/combat.rs `emit_with_ragdolls`): never dead, its health floored at
    /// KEPT_HEALTH of its own. Encoded as bit 3 of the difficulty byte, only when set (ragdoll.md "Blend and sync, round 6").
    pub kept: bool,
}

/// The share of its health a kept story NPC (`Stats::kept`) is left with after a lethal blow (fights.rs keep_down's quarter).
pub const KEPT_HEALTH: f32 = 0.25;

impl Stats {
    /// A Nord with no loadout: NordRace's values from the export (health, stamina and magicka 50 at level 1 plus the
    /// player's iBaseAttribute 100 is the player's; here the race's), unarmed (damage 4, reach 96), mass 1, no armour,
    /// skills 15, radius 14 (the human bound's max y, 22 x 14: COMBAT.md "Radii"). Used for an entity that fights
    /// without a `Fighter` (its health stays the entity's).
    pub const fn unarmed_nord() -> Stats {
        Stats {
            health: 100.0,
            stamina: 100.0,
            magicka: 100.0,
            stamina_regen: 5.0,
            magicka_regen: 3.0,
            weapon: Weapon { form: 0x1F4, class: Class::Unarmed, damage: 0.0, reach: 1.0, speed: 1.0, stagger: 0.0, weight: 0.0, skill: 15.0 },
            unarmed_damage: 4.0,
            unarmed_reach: 96.0,
            armor_rating: 0.0,
            armor_pieces: 0,
            shield: 0.0,
            block: 15.0,
            mass: 1.0,
            scale: 1.0,
            ref_scale: 1.0,
            radius: 14.0,
            damage_mult: 1.0,
            difficulty: DEFAULT_DIFFICULTY,
            attacks: HUMANOID_ATTACKS,
            style: NEUTRAL_STYLE,
            spells: [NO_SPELL; 2],
            resist: [0.0; 4],
            ammo_damage: 0.0,
            ammo_speed: 3600.0,
            ammo_radius: 0.5,
            crit_chance: 0.0,
            crit_damage: 0.0,
            shouts: shouts::Shouts::NONE,
            kept: false,
        }
    }
}

/// The CSTY of an actor without one: csHumanMeleeLvl1's numbers would be data; this is "no style" (all 0.5 mults,
/// offensive / defensive 0.5), used only when nothing set one.
pub const NEUTRAL_STYLE: crate::ai::combat::Style = crate::ai::combat::Style {
    offensive: 0.5,
    defensive: 0.5,
    attack_staggered_mult: 0.5,
    power_attack_staggered_mult: 0.5,
    bash_mult: 0.5,
    bash_recoil_mult: 0.5,
    bash_attack_mult: 0.5,
    bash_power_attack_mult: 0.5,
    circle_mult: 0.5,
    fallback_mult: 0.5,
    power_attack_blocking_mult: 0.5,
    special_attack_mult: 0.0,
    strafe_mult: DEFAULT_STRAFE_MULT,
};

/// An attack in flight.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Swing {
    pub kind: Kind,
    pub left: bool,
    pub target: EntityId,
    pub start: Tick,
    pub hit: Tick,
    /// the next attack is accepted from here (AttackWinStart)
    pub win: Tick,
    /// the hit frame has been resolved
    pub done: bool,
}

/// A spell being cast: charged until `release`, then (an aimed spell) its projectile reaches `aim` at `arrive`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Casting {
    pub hand: u8,
    pub target: EntityId,
    pub release: Tick,
    /// set at the release
    pub arrive: Tick,
    pub aim: Vec3,
    pub released: bool,
}

/// A combatant: its loadout and what changes while it fights.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Fighter {
    pub stats: Stats,
    pub stamina: f32,
    pub magicka: f32,
    /// the guard is up
    pub blocking: bool,
    pub swing: Option<Swing>,
    /// staggered until (no attack, no guard)
    pub stagger_until: Tick,
    /// recoiling until (an attack blocked, or a bash's interrupt); `large` for the interrupt
    pub recoil_until: Tick,
    pub large_recoil: bool,
    /// when stamina was last spent (its regeneration waits fDamagedStaminaRegenDelay)
    pub spent_at: Tick,
    /// when it last attacked (the NPC's attack chance bonus)
    pub last_attack: Tick,
    pub casting: Option<Casting>,
    /// a bow drawn since this tick, at this target
    pub draw: Option<(Tick, EntityId)>,
    /// an arrow in flight (the cast's shape: target, release tick, arrival, aim; `hand` 0)
    pub arrow: Option<(Casting, f32)>,
    /// when magicka was last spent or drained
    pub magicka_spent_at: Tick,
}

impl Fighter {
    pub fn new(stats: Stats) -> Fighter {
        Fighter { stats, stamina: stats.stamina, magicka: stats.magicka, blocking: false, swing: None, stagger_until: 0, recoil_until: 0, large_recoil: false, spent_at: 0, last_attack: 0, casting: None, magicka_spent_at: 0, draw: None, arrow: None }
    }
    pub fn staggered(&self, now: Tick) -> bool {
        now < self.stagger_until
    }
    pub fn recoiling(&self, now: Tick) -> bool {
        now < self.recoil_until
    }
    /// Winding up or swinging (attack state draw / swing): from the command to the hit frame.
    pub fn attacking(&self, now: Tick) -> bool {
        self.swing.is_some_and(|s| !s.done && now <= s.hit)
    }
    /// Can it start an attack now?
    pub fn free(&self, now: Tick) -> bool {
        !self.staggered(now) && !self.recoiling(now) && self.swing.is_none_or(|s| s.done && now >= s.win) && self.casting.is_none_or(|c| c.released)
    }
}

/// The fighters: a trailing state section, encoded only when there is one.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Combat {
    pub fighters: BTreeMap<EntityId, Fighter>,
    /// (observer, observed) -> the observer's detection level (the server's detection, stamped by the Detect input when it
    /// crosses 0/1): what a sneak attack reads. A pair never stamped counts as detected.
    pub detect: BTreeMap<(EntityId, EntityId), i8>,
    pub voice: Voice,
}

/// Bit 7 of the encoded difficulty byte: the attacks' knock-downs follow the attacks (`put_stats`).
const KNOCKS_FOLLOW: u8 = 0x80;
/// Bit 6: the known shouts and ShoutRecoveryMult follow the arrows' numbers (`put_stats`).
const SHOUTS_FOLLOW: u8 = 0x40;
/// Bit 31 of the encoded detection count: the voice part (recoveries, cones in flight) follows the detection list.
const VOICE_FOLLOWS: u32 = 0x8000_0000;
/// Bit 7 of an encoded cone's level byte (0..=2): the ragdoll bodies it pushed follow its hits.
const BODIES_FOLLOW: u8 = 0x80;

/// The voices: each shouter's recovery (the tick it ends) and the cones in flight, in launch order. Encoded only when
/// there is one.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Voice {
    pub until: BTreeMap<EntityId, Tick>,
    pub flights: Vec<shouts::Flight>,
    /// arrows and aimed spells in flight, in launch order
    pub missiles: Vec<Missile>,
}

impl Voice {
    pub fn is_empty(&self) -> bool {
        self.until.is_empty() && self.flights.is_empty() && self.missiles.is_empty()
    }
}

/// An arrow or an aimed spell's projectile in flight (Projectile `+0x77C5C0`): each frame it moves by its velocity, then
/// the velocity's z loses PROJECTILE_GRAVITY x its gravity factor x the frame time (`+0x77B240`); its sphere phantom
/// (the PROJ collision radius) is cast along the move (`+0x77C660`), and the first thing in the way is its impact.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Missile {
    pub caster: EntityId,
    /// what it was loosed at (a Miss names it)
    pub target: EntityId,
    /// the casting hand of a spell, ARROW for an arrow
    pub hand: u8,
    /// an arrow's draw power
    pub power: f32,
    pub pos: Vec3,
    pub vel: Vec3,
    pub gravity: f32,
    pub radius: f32,
    pub start: Tick,
}

/// `Missile::hand` for an arrow.
pub const ARROW: u8 = 255;
/// Bit 5 of the encoded difficulty byte: the attacks' spell knock-downs (`area_knock`) follow the knock-downs. (Bit 6 is
/// re/combat3's known shouts.)
const AREA_KNOCKS_FOLLOW: u8 = 0x20;
/// Bit 4: the style's strafe mult (CSTY CSLR) follows the known shouts, written only when it is not
/// `DEFAULT_STRAFE_MULT`, so a loadout from before it encodes as before.
const STRAFE_FOLLOWS: u8 = 0x10;
/// Bit 3: `Stats::kept` (no payload), only when set, so every other loadout encodes as before.
const KEPT: u8 = 0x08;
/// The strafe mult of a style without long-range data (the loadout export's default for a missing field, as for the
/// other mults; an encoding without bit 4 decodes to it).
pub const DEFAULT_STRAFE_MULT: f32 = 0.5;

impl Combat {
    pub fn is_empty(&self) -> bool {
        self.fighters.is_empty() && self.detect.is_empty() && self.voice.is_empty()
    }
    /// Does `observer` detect `observed` (level >= 1, or never reported)?
    pub fn detects(&self, observer: EntityId, observed: EntityId) -> bool {
        self.detect.get(&(observer, observed)).is_none_or(|l| *l >= 1)
    }

    pub fn encode(&self, w: &mut W) {
        w.u32(self.fighters.len() as u32);
        for (e, f) in &self.fighters {
            w.u32(*e);
            put_stats(w, &f.stats);
            w.f32(f.stamina);
            w.f32(f.magicka);
            w.u8(f.blocking as u8);
            match f.swing {
                None => w.u8(0),
                Some(s) => {
                    w.u8(1);
                    w.u8(s.kind as u8);
                    w.u8(s.left as u8);
                    w.u32(s.target);
                    w.u64(s.start);
                    w.u64(s.hit);
                    w.u64(s.win);
                    w.u8(s.done as u8);
                }
            }
            w.u64(f.stagger_until);
            w.u64(f.recoil_until);
            w.u8(f.large_recoil as u8);
            w.u64(f.spent_at);
            w.u64(f.last_attack);
            match f.casting {
                None => w.u8(0),
                Some(c) => {
                    w.u8(1);
                    w.u8(c.hand);
                    w.u32(c.target);
                    w.u64(c.release);
                    w.u64(c.arrive);
                    w.f32(c.aim.x);
                    w.f32(c.aim.y);
                    w.f32(c.aim.z);
                    w.u8(c.released as u8);
                }
            }
            w.u64(f.magicka_spent_at);
            match f.draw {
                None => w.u8(0),
                Some((t, e)) => {
                    w.u8(1);
                    w.u64(t);
                    w.u32(e);
                }
            }
            match f.arrow {
                None => w.u8(0),
                Some((c, power)) => {
                    w.u8(1);
                    w.u32(c.target);
                    w.u64(c.release);
                    w.u64(c.arrive);
                    w.f32(c.aim.x);
                    w.f32(c.aim.y);
                    w.f32(c.aim.z);
                    w.f32(power);
                }
            }
        }
        let voice = !self.voice.is_empty();
        w.u32(self.detect.len() as u32 | if voice { VOICE_FOLLOWS } else { 0 });
        for ((a, b), l) in &self.detect {
            w.u32(*a);
            w.u32(*b);
            w.u8(*l as u8);
        }
        if voice {
            w.u32(self.voice.until.len() as u32);
            for (e, t) in &self.voice.until {
                w.u32(*e);
                w.u64(*t);
            }
            w.u32(self.voice.flights.len() as u32);
            for f in &self.voice.flights {
                w.u32(f.caster);
                w.u32(f.shout);
                // bit 7: the bodies it pushed follow its hits (only when there is one: older bytes unchanged)
                w.u8(f.level | if f.bodies.is_empty() { 0 } else { BODIES_FOLLOW });
                for v in [f.origin.x, f.origin.y, f.origin.z, f.dir.x, f.dir.y, f.dir.z, f.travelled] {
                    w.f32(v);
                }
                w.u64(f.start);
                w.u32(f.hits.len() as u32);
                for h in &f.hits {
                    w.u32(*h);
                }
                if !f.bodies.is_empty() {
                    w.u32(f.bodies.len() as u32);
                    for (e, k) in &f.bodies {
                        w.u32(*e);
                        w.u8(*k);
                    }
                }
            }
            w.u32(self.voice.missiles.len() as u32);
            for m in &self.voice.missiles {
                w.u32(m.caster);
                w.u32(m.target);
                w.u8(m.hand);
                for v in [m.power, m.pos.x, m.pos.y, m.pos.z, m.vel.x, m.vel.y, m.vel.z, m.gravity, m.radius] {
                    w.f32(v);
                }
                w.u64(m.start);
            }
        }
    }

    pub fn decode(r: &mut R) -> Result<Combat, DecodeError> {
        let mut c = Combat::default();
        for _ in 0..r.u32()? {
            let e = r.u32()?;
            let stats = get_stats(r)?;
            let stamina = r.f32()?;
            let magicka = r.f32()?;
            let blocking = r.u8()? != 0;
            let swing = match r.u8()? {
                0 => None,
                _ => Some(Swing {
                    kind: Kind::from_u8(r.u8()?).ok_or(DecodeError("bad attack kind"))?,
                    left: r.u8()? != 0,
                    target: r.u32()?,
                    start: r.u64()?,
                    hit: r.u64()?,
                    win: r.u64()?,
                    done: r.u8()? != 0,
                }),
            };
            let f = Fighter {
                stats,
                stamina,
                magicka,
                blocking,
                swing,
                stagger_until: r.u64()?,
                recoil_until: r.u64()?,
                large_recoil: r.u8()? != 0,
                spent_at: r.u64()?,
                last_attack: r.u64()?,
                casting: match r.u8()? {
                    0 => None,
                    _ => Some(Casting { hand: r.u8()?, target: r.u32()?, release: r.u64()?, arrive: r.u64()?, aim: Vec3::new(r.f32()?, r.f32()?, r.f32()?), released: r.u8()? != 0 }),
                },
                magicka_spent_at: r.u64()?,
                draw: match r.u8()? {
                    0 => None,
                    _ => Some((r.u64()?, r.u32()?)),
                },
                arrow: match r.u8()? {
                    0 => None,
                    _ => {
                        let (target, release, arrive) = (r.u32()?, r.u64()?, r.u64()?);
                        let aim = Vec3::new(r.f32()?, r.f32()?, r.f32()?);
                        Some((Casting { hand: 0, target, release, arrive, aim, released: true }, r.f32()?))
                    }
                },
            };
            c.fighters.insert(e, f);
        }
        let n = r.u32()?;
        for _ in 0..n & !VOICE_FOLLOWS {
            let (a, b) = (r.u32()?, r.u32()?);
            c.detect.insert((a, b), r.u8()? as i8);
        }
        if n & VOICE_FOLLOWS != 0 {
            for _ in 0..r.u32()? {
                let e = r.u32()?;
                c.voice.until.insert(e, r.u64()?);
            }
            for _ in 0..r.u32()? {
                let (caster, shout, lv) = (r.u32()?, r.u32()?, r.u8()?);
                let level = lv & !BODIES_FOLLOW;
                let mut v = [0.0f32; 7];
                for x in v.iter_mut() {
                    *x = r.f32()?;
                }
                let start = r.u64()?;
                let mut hits = Vec::new();
                for _ in 0..r.u32()? {
                    hits.push(r.u32()?);
                }
                let mut bodies = Vec::new();
                if lv & BODIES_FOLLOW != 0 {
                    for _ in 0..r.u32()? {
                        bodies.push((r.u32()?, r.u8()?));
                    }
                    if bodies.is_empty() || bodies.windows(2).any(|w| w[0] >= w[1]) {
                        return Err(DecodeError("bad cone bodies"));
                    }
                }
                if shouts::def(shout).is_none() || level > 2 {
                    return Err(DecodeError("bad shout"));
                }
                c.voice.flights.push(shouts::Flight { caster, shout, level, origin: Vec3::new(v[0], v[1], v[2]), dir: Vec3::new(v[3], v[4], v[5]), travelled: v[6], start, hits, bodies });
            }
            for _ in 0..r.u32()? {
                let (caster, target, hand) = (r.u32()?, r.u32()?, r.u8()?);
                let mut v = [0.0f32; 9];
                for x in v.iter_mut() {
                    *x = r.f32()?;
                }
                let start = r.u64()?;
                c.voice.missiles.push(Missile { caster, target, hand, power: v[0], pos: Vec3::new(v[1], v[2], v[3]), vel: Vec3::new(v[4], v[5], v[6]), gravity: v[7], radius: v[8], start });
            }
            if c.voice.is_empty() {
                return Err(DecodeError("voice flagged but empty"));
            }
        }
        Ok(c)
    }
}

pub fn put_stats(w: &mut W, s: &Stats) {
    for v in [s.health, s.stamina, s.magicka, s.stamina_regen, s.magicka_regen] {
        w.f32(v);
    }
    let wp = &s.weapon;
    w.u32(wp.form);
    w.u8(wp.class as u8);
    for v in [wp.damage, wp.reach, wp.speed, wp.stagger, wp.weight, wp.skill, s.unarmed_damage, s.unarmed_reach, s.armor_rating] {
        w.f32(v);
    }
    w.u8(s.armor_pieces);
    for v in [s.shield, s.block, s.mass, s.scale, s.ref_scale, s.radius, s.damage_mult] {
        w.f32(v);
    }
    // bit 7 of the difficulty byte (0..=5): the attacks' knock-downs follow them, written only when one is set, so a
    // loadout without one encodes as before
    let knocks = s.attacks.iter().any(|a| a.knockdown != 0.0);
    let shouts = !s.shouts.is_default();
    let areas = s.attacks.iter().any(|a| a.area_knock != 0.0);
    let strafe = s.style.strafe_mult != DEFAULT_STRAFE_MULT;
    w.u8(s.difficulty | if knocks { KNOCKS_FOLLOW } else { 0 } | if shouts { SHOUTS_FOLLOW } else { 0 } | if areas { AREA_KNOCKS_FOLLOW } else { 0 } | if strafe { STRAFE_FOLLOWS } else { 0 } | if s.kept { KEPT } else { 0 });
    for a in &s.attacks {
        for v in [a.damage_mult, a.stamina_mult, a.stagger, a.strike_angle, a.attack_angle, a.chance, a.recovery] {
            w.f32(v);
        }
    }
    if knocks {
        for a in &s.attacks {
            w.f32(a.knockdown);
        }
    }
    // bit 5: the attacks' spell knock-downs (area_knock) follow, only when one is set
    if areas {
        for a in &s.attacks {
            w.f32(a.area_knock);
        }
    }
    let st = &s.style;
    for v in [
        st.offensive,
        st.defensive,
        st.attack_staggered_mult,
        st.power_attack_staggered_mult,
        st.bash_mult,
        st.bash_recoil_mult,
        st.bash_attack_mult,
        st.bash_power_attack_mult,
        st.circle_mult,
        st.fallback_mult,
        st.power_attack_blocking_mult,
        st.special_attack_mult,
    ] {
        w.f32(v);
    }
    for sp in &s.spells {
        w.u32(sp.form);
        w.u8(sp.element as u8);
        for v in [sp.cost, sp.skill, sp.charge, sp.magnitude, sp.second_weight, sp.speed, sp.radius] {
            w.f32(v);
        }
    }
    for v in s.resist {
        w.f32(v);
    }
    w.f32(s.crit_chance);
    w.f32(s.crit_damage);
    for v in [s.ammo_damage, s.ammo_speed, s.ammo_radius] {
        w.f32(v);
    }
    // bit 6: the known shouts, only when there are any (or the recovery mult is not 1)
    if shouts {
        w.u8(s.shouts.n);
        for (f, n) in &s.shouts.known[..s.shouts.n as usize] {
            w.u32(*f);
            w.u8(*n);
        }
        w.f32(s.shouts.recovery_mult);
    }
    // bit 4: the strafe mult, only when not the default
    if strafe {
        w.f32(s.style.strafe_mult);
    }
}

pub fn get_stats(r: &mut R) -> Result<Stats, DecodeError> {
    let (health, stamina, magicka, stamina_regen, magicka_regen) = (r.f32()?, r.f32()?, r.f32()?, r.f32()?, r.f32()?);
    let form = r.u32()?;
    let class = Class::from_u8(r.u8()?)?;
    let mut f = [0.0f32; 9];
    for v in f.iter_mut() {
        *v = r.f32()?;
    }
    let armor_pieces = r.u8()?;
    let mut g = [0.0f32; 7];
    for v in g.iter_mut() {
        *v = r.f32()?;
    }
    let d = r.u8()?;
    let difficulty = d & !(KNOCKS_FOLLOW | SHOUTS_FOLLOW | AREA_KNOCKS_FOLLOW | STRAFE_FOLLOWS | KEPT);
    if difficulty > 5 {
        return Err(DecodeError("bad difficulty"));
    }
    let mut attacks = HUMANOID_ATTACKS;
    for a in attacks.iter_mut() {
        *a = AttackData { damage_mult: r.f32()?, stamina_mult: r.f32()?, stagger: r.f32()?, strike_angle: r.f32()?, attack_angle: r.f32()?, chance: r.f32()?, recovery: r.f32()?, knockdown: 0.0, area_knock: 0.0 };
    }
    if d & KNOCKS_FOLLOW != 0 {
        for a in attacks.iter_mut() {
            a.knockdown = r.f32()?;
        }
        // canonical: the flag only with one set
        if attacks.iter().all(|a| a.knockdown == 0.0) {
            return Err(DecodeError("knock-downs flagged but none set"));
        }
    }
    if d & AREA_KNOCKS_FOLLOW != 0 {
        for a in attacks.iter_mut() {
            a.area_knock = r.f32()?;
        }
        if attacks.iter().all(|a| a.area_knock == 0.0) {
            return Err(DecodeError("spell knock-downs flagged but none set"));
        }
    }
    let mut st = [0.0f32; 12];
    for v in st.iter_mut() {
        *v = r.f32()?;
    }
    let mut style = crate::ai::combat::Style {
        offensive: st[0],
        defensive: st[1],
        attack_staggered_mult: st[2],
        power_attack_staggered_mult: st[3],
        bash_mult: st[4],
        bash_recoil_mult: st[5],
        bash_attack_mult: st[6],
        bash_power_attack_mult: st[7],
        circle_mult: st[8],
        fallback_mult: st[9],
        power_attack_blocking_mult: st[10],
        special_attack_mult: st[11],
        strafe_mult: DEFAULT_STRAFE_MULT,
    };
    let mut spells = [NO_SPELL; 2];
    for sp in spells.iter_mut() {
        let form = r.u32()?;
        let element = match r.u8()? {
            0 => Element::None,
            1 => Element::Fire,
            2 => Element::Frost,
            3 => Element::Shock,
            _ => return Err(DecodeError("bad element")),
        };
        *sp = Spell { form, element, cost: r.f32()?, skill: r.f32()?, charge: r.f32()?, magnitude: r.f32()?, second_weight: r.f32()?, speed: r.f32()?, radius: r.f32()? };
    }
    let mut resist = [0.0f32; 4];
    for v in resist.iter_mut() {
        *v = r.f32()?;
    }
    let (crit_chance, crit_damage) = (r.f32()?, r.f32()?);
    let (ammo_damage, ammo_speed, ammo_radius) = (r.f32()?, r.f32()?, r.f32()?);
    let mut known = shouts::Shouts::NONE;
    if d & SHOUTS_FOLLOW != 0 {
        let n = r.u8()?;
        if n as usize > shouts::MAX_KNOWN {
            return Err(DecodeError("too many shouts"));
        }
        for i in 0..n as usize {
            known.known[i] = (r.u32()?, r.u8()?);
            if !(1..=3).contains(&known.known[i].1) || known.known[..i].iter().any(|k| k.0 == known.known[i].0) {
                return Err(DecodeError("bad shout words"));
            }
        }
        known.n = n;
        known.recovery_mult = r.f32()?;
        // canonical: the flag only when not the default
        if known.is_default() {
            return Err(DecodeError("shouts flagged but none set"));
        }
    }
    if d & STRAFE_FOLLOWS != 0 {
        style.strafe_mult = r.f32()?;
        // canonical: the flag only when not the default
        if style.strafe_mult == DEFAULT_STRAFE_MULT || !style.strafe_mult.is_finite() {
            return Err(DecodeError("bad strafe mult"));
        }
    }
    Ok(Stats {
        health,
        stamina,
        magicka,
        stamina_regen,
        magicka_regen,
        weapon: Weapon { form, class, damage: f[0], reach: f[1], speed: f[2], stagger: f[3], weight: f[4], skill: f[5] },
        unarmed_damage: f[6],
        unarmed_reach: f[7],
        armor_rating: f[8],
        armor_pieces,
        shield: g[0],
        block: g[1],
        mass: g[2],
        scale: g[3],
        ref_scale: g[4],
        radius: g[5],
        damage_mult: g[6],
        difficulty,
        attacks,
        style,
        spells,
        resist,
        crit_chance,
        crit_damage,
        ammo_damage,
        ammo_speed,
        ammo_radius,
        shouts: known,
        kept: d & KEPT != 0,
    })
}

/// Every number finite and in its range: the server refuses a `Fighter` that is not.
pub fn stats_ok(s: &Stats) -> bool {
    let mut w = W::default();
    put_stats(&mut w, s);
    let mut r = R::new(&w.b);
    get_stats(&mut r).is_ok()
        && [s.health, s.stamina, s.magicka, s.stamina_regen, s.weapon.damage, s.weapon.reach, s.weapon.speed, s.weapon.stagger, s.weapon.weight, s.weapon.skill, s.unarmed_damage, s.unarmed_reach, s.armor_rating, s.shield, s.block, s.mass, s.scale, s.ref_scale, s.radius, s.damage_mult, s.crit_chance, s.crit_damage, s.ammo_damage, s.ammo_radius]
            .iter()
            .all(|v| v.is_finite() && *v >= 0.0)
        && s.health > 0.0
        && s.weapon.speed > 0.0
        && s.mass > 0.0
        && s.scale > 0.0
        && s.ref_scale > 0.0
        && s.ammo_speed > 0.0
        && s.magicka_regen.is_finite()
        && s.magicka_regen >= 0.0
        && s.resist.iter().all(|v| v.is_finite())
        && s.shouts.recovery_mult.is_finite()
        && s.shouts.recovery_mult >= 0.0
        && s.spells.iter().all(|p| [p.cost, p.skill, p.charge, p.magnitude, p.second_weight, p.speed, p.radius].iter().all(|v| v.is_finite() && *v >= 0.0) && p.speed > 0.0)
        && s.attacks.iter().all(|a| [a.damage_mult, a.stamina_mult, a.stagger, a.strike_angle, a.attack_angle, a.chance, a.recovery, a.knockdown, a.area_knock].iter().all(|v| v.is_finite()))
}

// ---- the formulas ----

/// +0x3CD6F0: the weapon skill's damage multiplier.
pub fn skill_mult(skill: f32, player: bool) -> f32 {
    let (lo, hi) = if player { (DAMAGE_PC_SKILL_MIN, DAMAGE_PC_SKILL_MAX) } else { (DAMAGE_SKILL_MIN, DAMAGE_SKILL_MAX) };
    lo + (hi - lo) * skill.clamp(0.0, 100.0) / 100.0
}

/// +0x3CDE50: a bash's damage before the ATKD's mult: the item (shield rating, else the weapon's base damage, 1 empty)
/// x (min + Block / 100 x (max - min)).
pub fn bash_base(s: &Stats, player: bool) -> f32 {
    let (item, (lo, hi)) = if s.shield > 0.0 {
        (s.shield, if player { SHIELD_BASH_PC } else { SHIELD_BASH })
    } else {
        (if s.weapon.class == Class::Unarmed { 1.0 } else { s.weapon.damage }, if player { WEAPON_BASH_PC } else { WEAPON_BASH })
    };
    item * (lo + s.block / 100.0 * (hi - lo))
}

/// +0x3CD7A0 then HitData::Populate (+0x76D400, +0x76F230): one attack's damage before the target's armour and block.
/// Unarmed: the UnarmedDamage AV (the race's) with no skill. Sneak attacks and criticals (perks, the player's sneak)
/// are not ported.
pub fn attack_damage(s: &Stats, kind: Kind, player: bool) -> f32 {
    let atk = &s.attacks[kind as usize];
    let base = if kind.bash() {
        bash_base(s, player) * atk.damage_mult
    } else if s.weapon.class == Class::Unarmed {
        s.unarmed_damage * atk.damage_mult
    } else {
        s.weapon.damage * DAMAGE_WEAPON_MULT * skill_mult(s.weapon.skill, player) * atk.damage_mult
    };
    base * s.ref_scale * s.damage_mult
}

/// +0x76E110: the share of physical damage the target's armour takes off.
pub fn armor_reduction(s: &Stats) -> f32 {
    let pct = s.armor_rating * ARMOR_SCALING_FACTOR + s.armor_pieces as f32 * ARMOR_BASE_FACTOR * 100.0;
    pct.min(MAX_ARMOR_RATING) / 100.0
}

/// +0x3CE280: the share a block takes off. `attacker_weapon_damage` is the HIT's weapon's base damage (a weapon
/// block's item); against a power attack x fBlockPowerAttackMult; capped at fPlayerMaxResistance.
pub fn block_percent(blocker: &Stats, attacker_weapon_damage: f32, power: bool) -> f32 {
    let f = (ARMOR_RATING_MAX - ARMOR_RATING_BASE) * blocker.block / 100.0 + ARMOR_RATING_BASE;
    let mut pb = if blocker.shield > 0.0 {
        f * blocker.shield * SHIELD_SCALING_FACTOR / 100.0 + SHIELD_BASE_FACTOR
    } else {
        f * attacker_weapon_damage * BLOCK_WEAPON_SCALING / 100.0 + BLOCK_WEAPON_BASE
    };
    if power {
        pb *= BLOCK_POWER_ATTACK_MULT;
    }
    pb.min(PLAYER_MAX_RESISTANCE / 100.0)
}

/// +0x3CE510: an attack's stamina cost (paid at the hit frame).
pub fn stamina_cost(s: &Stats, kind: Kind) -> f32 {
    let m = s.attacks[kind as usize].stamina_mult;
    match kind {
        Kind::Light => 0.0,
        Kind::Bash => STAMINA_BASH_BASE * m,
        Kind::PowerBash => STAMINA_POWER_BASH_BASE * m,
        Kind::Power => {
            let w = if s.weapon.class == Class::Unarmed { 1.0 } else { s.weapon.weight };
            (w * STAMINA_ATTACK_WEAPON_MULT + STAMINA_ATTACK_WEAPON_BASE) * POWER_ATTACK_STAMINA_PENALTY * m
        }
    }
}

/// +0x646020: an attack with a cost is refused only when the stamina is already <= 0.
pub fn attack_allowed(cost: f32, stamina: f32) -> bool {
    cost <= 0.0 || stamina > 0.0
}

fn mass_of(s: &Stats, player: bool) -> f32 {
    s.mass * if player { STAGGER_PLAYER_MASS_MULT } else { 1.0 }
}

fn inv_mass(m: f32) -> f32 {
    let den = m * STAGGER_MASS_MULT + STAGGER_MASS_BASE;
    if den.abs() > 1e-4 {
        1.0 / den
    } else {
        1.0
    }
}

fn mass_offset(m: f32) -> f32 {
    ((m - STAGGER_MASS_OFFSET_BASE) * STAGGER_MASS_OFFSET_MULT).max(0.0)
}

/// +0x3CE390: a weapon hit's stagger magnitude on the target.
pub fn weapon_stagger(attacker: &Stats, kind: Kind, target: &Stats, target_player: bool) -> f32 {
    let m = mass_of(target, target_player);
    inv_mass(m) * attacker.weapon.stagger * attacker.attacks[kind as usize].stagger - mass_offset(m)
}

/// +0x3CDFE0: a bash's stagger magnitude.
pub fn bash_stagger(attacker: &Stats, kind: Kind, target: &Stats, target_player: bool, target_recoiling: bool, target_running: bool, target_blocking: bool) -> f32 {
    let m = mass_of(target, target_player);
    let item = if attacker.shield > 0.0 {
        1.0 // fStaggerShieldMult
    } else {
        match attacker.weapon.class {
            Class::TwoHand | Class::Bow => 0.5, // fStagger2WeapMult
            Class::OneHand | Class::Dagger | Class::Staff => 0.2, // fStagger1WeapMult
            Class::Unarmed => 1.0,
        }
    };
    let mut st = 1.0;
    if target_recoiling {
        st *= STAGGER_RECOILING_MULT;
    }
    if target_running {
        st *= STAGGER_RUNNING_MULT;
    }
    if target_blocking {
        st *= STAGGER_BLOCKING_MULT;
    }
    let mag = inv_mass(m) * (attacker.block * STAGGER_ATTACK_MULT + STAGGER_ATTACK_BASE) * st * item * attacker.attacks[kind as usize].stagger;
    mag.max(STAGGER_MIN)
}

/// +0x76DDD0 / +0x3CE310: what a blocker's guard takes off a stagger.
pub fn stagger_block_reduction(blocker: &Stats, blocker_player: bool) -> f32 {
    let item = if blocker.shield > 0.0 {
        blocker.shield
    } else {
        match blocker.weapon.class {
            Class::OneHand | Class::Staff => 10.0,
            Class::Dagger => 5.0,
            Class::TwoHand => 15.0,
            Class::Bow => 5.0,
            Class::Unarmed => 0.0,
        }
    };
    STAGGER_BLOCK_ATTACK_SHIELD_MULT * item + STAGGER_BLOCK_ATTACK_SHIELD_BASE + STAGGER_BLOCK_MULT * blocker.block + STAGGER_BLOCK_BASE + mass_offset(mass_of(blocker, blocker_player))
}

/// +0x62CCC0: the attack's reach (beyond both radii).
pub fn reach(s: &Stats, kind: Kind) -> f32 {
    let r = if kind.bash() {
        COMBAT_BASH_REACH
    } else if s.weapon.class == Class::Unarmed {
        s.unarmed_reach
    } else {
        COMBAT_DISTANCE * s.weapon.reach
    };
    r * s.scale
}

/// +0x631F60's length: the fallback cast.
pub fn cast_length(s: &Stats) -> f32 {
    match s.weapon.class {
        Class::TwoHand => OBJECT_HIT_TWO_HAND_REACH,
        Class::Unarmed => OBJECT_HIT_H2H_REACH,
        _ => OBJECT_HIT_WEAPON_REACH,
    }
}

/// The bearing from `a` to `b` (0 = +Y, clockwise positive: atan(dx / dy)).
pub fn bearing(a: Vec3, b: Vec3) -> f32 {
    let d = b.sub(a);
    dmath::atan2(d.x, d.y)
}

/// Degrees between heading `h` (+ an offset in degrees) and the bearing to `to`, folded to 0..180.
pub fn off_axis(h: f32, offset_deg: f32, from: Vec3, to: Vec3) -> f32 {
    dmath::wrap_pi(h + offset_deg * (dmath::PI / 180.0) - bearing(from, to)).abs() * (180.0 / dmath::PI)
}

/// What the hit frame needs to know about one side.
#[derive(Clone, Copy, Debug)]
pub struct Side {
    pub pos: Vec3,
    pub yaw: f32,
    pub player: bool,
    pub running: bool,
}

/// The melee target test (+0x630CE0 -> +0x7E55E0, then +0x631F60): in the cone and reach, else the fallback cast
/// straight ahead. The player's cone is its hand's sweep (the VR swing chose the target), so the player needs only the
/// reach or the cast's length; an NPC's cone is its attack's strike angle.
pub fn in_reach(a: &Stats, kind: Kind, att: &Side, t: &Stats, tgt: &Side, target_dead: bool) -> bool {
    let d = tgt.pos.sub(att.pos);
    let dist = d.len() - (a.radius + t.radius);
    let atk = &a.attacks[kind as usize];
    let ang = off_axis(att.yaw, atk.attack_angle, att.pos, tgt.pos);
    let cone = att.player || ang <= atk.strike_angle || (target_dead && ang <= 2.0 * atk.strike_angle);
    if cone && dist <= reach(a, kind) {
        return true;
    }
    // the fallback: a 12-unit sphere swept along the body's heading for the cast length (horizontal: pitch 0)
    let (s, c) = dmath::sin_cos(att.yaw);
    let fwd = d.x * s + d.y * c;
    let lat = d.x * c - d.y * s;
    let rc = HIT_CASTER_SIZE_SMALL + t.radius.max(CAST_BODY_DEPTH);
    lat.abs() <= rc && -rc <= fwd && fwd <= cast_length(a) + rc
}

/// Is a blocker facing the attacker within the block arc (fCombatHitConeAngle)?
pub fn block_facing(blocker: &Side, attacker_pos: Vec3) -> bool {
    off_axis(blocker.yaw, 0.0, blocker.pos, attacker_pos) <= HIT_CONE_ANGLE
}

/// The difficulty's health multiplier for a hit.
pub fn difficulty_mult(attacker: &Stats, attacker_player: bool, target: &Stats, target_player: bool) -> f32 {
    let mut m = 1.0;
    if target_player {
        m *= DIFF_TO_PC[target.difficulty.min(5) as usize];
    }
    if attacker_player {
        m *= DIFF_BY_PC[attacker.difficulty.min(5) as usize];
    }
    m
}

/// The timings of an attack starting now: (hit frame, next-attack window) in ticks from now.
pub fn timing(s: &Stats, kind: Kind, speed_now: f32) -> (Tick, Tick) {
    let (hit, win) = match kind {
        Kind::Light => TIME_LIGHT,
        Kind::Power if speed_now > POWER_FORWARD_SPEED => TIME_POWER_FORWARD,
        Kind::Power => TIME_POWER_IN_PLACE,
        Kind::Bash | Kind::PowerBash => TIME_BASH,
    };
    let sp = if kind.bash() || s.weapon.speed <= 0.0 { 1.0 } else { s.weapon.speed };
    (ticks(hit / sp), ticks(win / sp))
}

/// The outcome of one hit frame, for the events.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Outcome {
    pub damage: f32,
    pub blocked: bool,
    /// the stagger played on the target (0: none)
    pub stagger: f32,
    /// the bash met the target winding up: its large recoil
    pub interrupt: bool,
    /// the attacker recoils (its melee hit was blocked)
    pub recoil: bool,
    /// stamina the blocker spent
    pub block_stamina: f32,
}

/// HitData::Populate (+0x76D400 -> +0x76E110) and HandleHit (+0x62F270) for one melee hit that connected. `roll` is
/// the stagger chance's draw (rand % 100) for an unblocked melee hit on an NPC.
#[allow(clippy::too_many_arguments)]
pub fn hit(a: &Stats, att: &Side, kind: Kind, t: &Stats, tgt: &Side, t_blocking: bool, t_attacking: bool, t_recoiling: bool, unseen: bool, roll: &mut dyn FnMut(i32) -> i32) -> Outcome {
    let mut physical = attack_damage(a, kind, att.player);
    // +0x76F230: the player's sneak attack on a target that does not detect it, then a critical hit (rand % 1000 <
    // the perks' chance) adds the weapon's critical damage; both before armour and block (+0x76E110)
    if att.player && unseen && !kind.bash() {
        physical *= sneak_mult(a.weapon.class);
    }
    if 0.0 < a.crit_chance && !kind.bash() && (roll(1000) as f32) < a.crit_chance {
        physical += a.crit_damage;
    }
    let mut damage = physical * (1.0 - armor_reduction(t));
    let blocked = t_blocking && block_facing(tgt, att.pos);
    let mut pb = 0.0;
    if blocked {
        pb = block_percent(t, a.weapon.damage, kind.power());
        damage *= 1.0 - pb;
    }
    damage *= difficulty_mult(a, att.player, t, tgt.player);
    let mut mag = if kind.bash() { bash_stagger(a, kind, t, tgt.player, t_recoiling, tgt.running, t_blocking) } else { weapon_stagger(a, kind, t, tgt.player) };
    if mag > 0.0 && t_blocking {
        mag = (mag - stagger_block_reduction(t, tgt.player)).max(STAGGER_MIN);
    }
    let block_stamina = if blocked { pb * physical * STAMINA_BLOCK_DMG_MULT + STAMINA_BLOCK_STAGGER_MULT * mag.max(0.0) + STAMINA_BLOCK_BASE } else { 0.0 };
    let interrupt = kind.bash() && t_attacking;
    let mut stagger = 0.0;
    if !interrupt && mag > 0.0 {
        // the player is always staggered (bPlayerAlwaysStaggered); a blocked hit or a bash always; else iStaggerAttackChance %
        let always = tgt.player || blocked || kind.bash();
        if always || roll(100) < STAGGER_ATTACK_CHANCE {
            stagger = mag.min(1.0);
        }
    }
    Outcome { damage, blocked, stagger, interrupt, recoil: blocked && !kind.bash(), block_stamina }
}

// ---- the sim's side: inputs and the hit frame ----

use crate::features::combat::{ev, op};
use crate::input::{EventKind, Why};
use crate::state::{flag, State};

/// A fighter's state (inserting the unarmed Nord for an actor that fights without a `Fighter`).
fn fighter(state: &mut State, id: EntityId) -> &mut Fighter {
    state.ext.combat.fighters.entry(id).or_insert_with(|| Fighter::new(Stats::unarmed_nord()))
}

/// Is `id` in an attack's animation (from the command to its next-attack window)?
pub fn busy(state: &State, id: EntityId) -> bool {
    state.ext.combat.fighters.get(&id).is_some_and(|f| !f.free(state.tick))
}

/// The Attack input (and Swing, its alias): start an attack now. The checks are the action's (+0x646020: a cost with
/// no stamina refuses) and the graph's (no new attack before the last one's AttackWinStart, none while staggered or
/// recoiling: MEASURED behaviour, COMBAT-PARITY.md).
pub fn start(state: &mut State, id: EntityId, target: EntityId, kind: u8, left: bool, emit: &mut dyn FnMut(EventKind)) -> Result<(), Why> {
    let now = state.tick;
    if kind == KIND_DRAW || kind == KIND_RELEASE {
        return bow(state, id, target, kind, emit);
    }
    let Some(kind) = Kind::from_u8(kind) else { return Err(Why::BadValue) };
    let speed = state.entities.get(&id).map_or(0.0, |e| e.vel.len_xy());
    let f = fighter(state, id);
    if f.staggered(now) || f.recoiling(now) {
        return Err(Why::Staggered);
    }
    if !f.free(now) {
        return Err(Why::Busy);
    }
    let kind = if f.blocking { kind.while_blocking() } else { kind };
    if !attack_allowed(stamina_cost(&f.stats, kind), f.stamina) {
        return Err(Why::NoStamina);
    }
    let (hit, win) = timing(&f.stats, kind, speed);
    f.swing = Some(Swing { kind, left, target, start: now, hit: now + hit, win: now + win, done: false });
    f.last_attack = now;
    emit(ev::Swing { by: id, target, hit_tick: now + hit }.into());
    Ok(())
}

/// The bow (Attack kinds 4 draw and 5 release): a bow in the hand, the draw held, then the arrow at the release with
/// its power from the time held (COMBAT.md 6). The arrow then flies like a spell's projectile (`cast_tick`'s rule).
fn bow(state: &mut State, id: EntityId, target: EntityId, kind: u8, emit: &mut dyn FnMut(EventKind)) -> Result<(), Why> {
    let now = state.tick;
    let f = fighter(state, id);
    if f.stats.weapon.class != Class::Bow {
        return Err(Why::BadValue);
    }
    if f.staggered(now) || f.recoiling(now) {
        return Err(Why::Staggered);
    }
    if kind == KIND_DRAW {
        if !f.free(now) || f.blocking || f.arrow.is_some() {
            return Err(Why::Busy);
        }
        f.draw = Some((now, target));
        f.last_attack = now;
        // the drawn bow's full power, as the hit frame the views show
        let full = ticks(full_draw_secs(f.stats.weapon.speed.max(1e-3)));
        emit(ev::Swing { by: id, target, hit_tick: now + full }.into());
        return Ok(());
    }
    let Some((t0, _)) = f.draw.take() else { return Err(Why::Busy) };
    let power = draw_power((now - t0) as f32 / crate::sim::TICK_HZ as f32, f.stats.weapon.speed);
    let speed = f.stats.ammo_speed * arrow_speed_mult(power);
    let radius = f.stats.ammo_radius;
    let (Some(me), Some(t)) = (state.entities.get(&id).map(|e| e.pos), state.entities.get(&target).map(|e| e.pos)) else {
        emit(ev::Miss { by: id, target }.into());
        return Ok(());
    };
    let gravity = ARROW_WEAK_GRAVITY - (ARROW_WEAK_GRAVITY - ARROW_PROJ_GRAVITY) * power;
    launch(state, id, me, t, target, ARROW, power, speed, gravity, radius);
    Ok(())
}

/// The voice and the eyes: projectiles leave from 100 units up and are aimed at the target's point 100 units up, straight
/// (ours: the launch node and the aim's gravity compensation, CombatProjectileAimController, are not ported).
const LAUNCH_HEIGHT: f32 = 100.0;

fn launch(state: &mut State, id: EntityId, me: Vec3, t: Vec3, target: EntityId, hand: u8, power: f32, speed: f32, gravity: f32, radius: f32) {
    let up = Vec3::new(0.0, 0.0, LAUNCH_HEIGHT);
    let (from, to) = (me.add(up), t.add(up));
    let d = to.sub(from);
    let l = d.len();
    let dir = if l > 1e-4 { d.scale(1.0 / l) } else { Vec3::new(0.0, 1.0, 0.0) };
    let start = state.tick;
    state.ext.combat.voice.missiles.push(Missile { caster: id, target, hand, power, pos: from, vel: dir.scale(speed), gravity, radius, start });
}

/// The point pair nearest between segments p0-p1 and q0-q1: (the parameter along p, the distance).
fn segments_nearest(p0: Vec3, p1: Vec3, q0: Vec3, q1: Vec3) -> (f32, f32) {
    let (d1, d2, r) = (p1.sub(p0), q1.sub(q0), p0.sub(q0));
    let (a, e, f) = (d1.dot(d1), d2.dot(d2), d2.dot(r));
    let (mut s, mut t);
    if a <= 1e-9 && e <= 1e-9 {
        return (0.0, r.len());
    }
    if a <= 1e-9 {
        s = 0.0;
        t = (f / e).clamp(0.0, 1.0);
    } else {
        let c = d1.dot(r);
        if e <= 1e-9 {
            t = 0.0;
            s = (-c / a).clamp(0.0, 1.0);
        } else {
            let b = d1.dot(d2);
            let den = a * e - b * b;
            s = if den > 1e-9 { ((b * f - c * e) / den).clamp(0.0, 1.0) } else { 0.0 };
            t = (b * s + f) / e;
            if t < 0.0 {
                t = 0.0;
                s = (-c / a).clamp(0.0, 1.0);
            } else if t > 1.0 {
                t = 1.0;
                s = ((b - c) / a).clamp(0.0, 1.0);
            }
        }
    }
    let cp = p0.add(d1.scale(s));
    let cq = q0.add(d2.scale(t));
    (s, cp.sub(cq).len())
}

/// Once a tick: every arrow and spell in flight moves (Euler, as `+0x77C5C0`: the move by the velocity, then gravity on
/// the velocity), and its sphere is swept along the move against the sim's character capsules (phys.rs BODY_R / BODY_H
/// at the actor's scale; not its caster) and the static world (`World::ray_hit`, the line-of-sight collision): the first
/// along the move is its impact. An actor takes the arrow's or the spell's hit (whoever it is: a friend in the way too);
/// the world stops it (a Miss). Dropped after MISSILE_MAX_SECS.
pub fn missile_tick(state: &mut State, world: &mut dyn crate::world::World, emit: &mut dyn FnMut(EventKind)) {
    if state.ext.combat.voice.missiles.is_empty() {
        return;
    }
    let now = state.tick;
    let dt = 1.0 / crate::sim::TICK_HZ as f32;
    let missiles = std::mem::take(&mut state.ext.combat.voice.missiles);
    let mut keep = Vec::new();
    for mut m in missiles {
        let next = m.pos.add(m.vel.scale(dt));
        let mut best: Option<(f32, EntityId)> = None;
        for (&id, e) in &state.entities {
            if id == m.caster || !matches!(e.kind, crate::state::Kind::Player | crate::state::Kind::Npc) || e.has(flag::DEAD) || e.has(flag::DISABLED) {
                continue;
            }
            let sc = state.ext.combat.fighters.get(&id).map_or(1.0, |f| f.stats.scale);
            let (rad, top) = (crate::phys::BODY_R, (crate::phys::BODY_H * sc - crate::phys::BODY_R).max(crate::phys::BODY_R));
            let (s, d) = segments_nearest(m.pos, next, e.pos.add(Vec3::new(0.0, 0.0, rad)), e.pos.add(Vec3::new(0.0, 0.0, top)));
            if d <= rad + m.radius && best.is_none_or(|(bs, _)| s < bs) {
                best = Some((s, id));
            }
        }
        let wall = world.ray_hit(m.pos, next);
        match (best, wall) {
            (Some((s, t)), w) if w.is_none_or(|w| s <= w) => {
                if m.hand == ARROW {
                    arrow_land(state, m.caster, t, m.power, emit);
                } else {
                    spell_land(state, m.caster, t, m.hand, emit);
                }
            }
            (_, Some(_)) => emit(ev::Miss { by: m.caster, target: m.target }.into()),
            _ if now >= m.start + ticks(MISSILE_MAX_SECS) => emit(ev::Miss { by: m.caster, target: m.target }.into()),
            _ => {
                m.pos = next;
                m.vel.z -= PROJECTILE_GRAVITY * m.gravity * dt;
                keep.push(m);
            }
        }
    }
    // (a missile launched while these landed, none today, goes after them)
    keep.append(&mut state.ext.combat.voice.missiles);
    state.ext.combat.voice.missiles = keep;
}

/// An arrow's landing on the actor it hit (`missile_tick`): damage = (bow + arrow) x the Marksman skill mult x the power, x the player's sneak (x2 for a bow) when unseen, the
/// perks' critical, armour, the block (a shield or a weapon; bare hands do not block an arrow), difficulty.
fn arrow_land(state: &mut State, id: EntityId, target: EntityId, power: f32, emit: &mut dyn FnMut(EventKind)) {
    let now = state.tick;
    let c = Casting { hand: 0, target, release: now, arrive: now, aim: Vec3::ZERO, released: true };
    let a = state.ext.combat.fighters.get(&id).map_or(Stats::unarmed_nord(), |f| f.stats);
    let (Some(att), Some(tgt)) = (side(state, id), side(state, c.target)) else { return emit(ev::Miss { by: id, target: c.target }.into()) };
    let ts = state.ext.combat.fighters.get(&c.target).map_or(Stats::unarmed_nord(), |f| f.stats);
    let unseen = !state.ext.combat.detects(c.target, id);
    let mut physical = arrow_physical(&a, att.player, unseen, power);
    let tf = *fighter(state, c.target);
    let mut rng = state.rng(c.target, crate::rng::stream::COMBAT);
    if 0.0 < a.crit_chance && (rng.range_i32(0, 999) as f32) < a.crit_chance {
        physical += a.crit_damage;
    }
    drop(rng);
    let mut damage = physical * (1.0 - armor_reduction(&ts));
    let blocked = tf.blocking && !tf.staggered(now) && block_facing(&tgt, att.pos) && (ts.shield > 0.0 || ts.weapon.class != Class::Unarmed);
    if blocked {
        damage *= 1.0 - block_percent(&ts, a.weapon.damage, false);
    }
    damage *= difficulty_mult(&a, att.player, &ts, tgt.player);
    let te = state.entities.get_mut(&c.target).unwrap();
    te.health = (te.health - damage).max(0.0);
    let (health, dead) = (te.health, te.health <= 0.0);
    if dead {
        te.set(flag::DEAD, true);
    }
    emit(ev::Hit { by: id, target: c.target, damage, health, kind: ARROW_HIT, blocked, stagger: 0.0 }.into());
    if dead {
        let tf = state.ext.combat.fighters.get_mut(&c.target).unwrap();
        tf.swing = None;
        tf.casting = None;
        tf.draw = None;
        tf.blocking = false;
        emit(ev::Death { entity: c.target, by: id }.into());
    }
}

/// The Block input: the guard up (not while staggered, recoiling or in an attack's wind-up) or down (always).
pub fn guard(state: &mut State, id: EntityId, on: bool, emit: &mut dyn FnMut(EventKind)) -> Result<(), Why> {
    let now = state.tick;
    let f = fighter(state, id);
    if on {
        if f.staggered(now) || f.recoiling(now) {
            return Err(Why::Staggered);
        }
        if f.attacking(now) {
            return Err(Why::Busy);
        }
    }
    if f.blocking != on {
        f.blocking = on;
        emit(ev::Block { entity: id, on }.into());
    }
    Ok(())
}

/// The Cast input: an aimed fire-and-forget damage spell from a hand. Refused when the hand holds no such spell (form 0
/// or another), when the body is busy (attacking, casting, staggered), or when magicka is below the cost (MAGIC.md 1:
/// "a cast is refused when magicka < cost"). Concentration, self and area spells are not ported (refused, never guessed).
pub fn cast(state: &mut State, id: EntityId, spell: u32, target: EntityId, hand: u8, _emit: &mut dyn FnMut(EventKind)) -> Result<(), Why> {
    let now = state.tick;
    if hand > 1 || spell == 0 {
        return Err(Why::BadValue);
    }
    let player = state.entities.get(&id).is_some_and(|e| e.kind == crate::state::Kind::Player);
    let f = fighter(state, id);
    let sp = f.stats.spells[hand as usize];
    if sp.form != spell {
        return Err(Why::BadValue);
    }
    if f.staggered(now) || f.recoiling(now) {
        return Err(Why::Staggered);
    }
    if !f.free(now) || f.blocking {
        return Err(Why::Busy);
    }
    if f.magicka < spell_cost(&sp, player) {
        return Err(Why::NoMagicka);
    }
    f.casting = Some(Casting { hand, target, release: now + ticks(sp.charge), arrive: 0, aim: Vec3::ZERO, released: false });
    Ok(())
}

/// +0x3D0B90: the spell's cost after the caster's skill (MAGIC.md 1).
pub fn spell_cost(sp: &Spell, player: bool) -> f32 {
    let (base, scale, mult) = if player { MAGIC_PC_SKILL_COST } else { MAGIC_SKILL_COST };
    sp.cost * (1.0 - dmath::pow(base * sp.skill.max(0.0), scale)) * mult
}

/// MagicTarget::CheckResistance (+0x639340 -> +0x3D0C50, MAGIC.md 4): (1 - magic / 100) x (1 - element / 100), each
/// capped at 85 for the player; 0 when either is 100 or more.
pub fn resist_mult(t: &Stats, element: Element, player: bool) -> f32 {
    let cap = |v: f32| if player { v.min(RESIST_CAP_PLAYER) } else { v };
    let general = cap(t.resist[0]);
    let elem = match element {
        Element::None => 0.0,
        Element::Fire => cap(t.resist[1]),
        Element::Frost => cap(t.resist[2]),
        Element::Shock => cap(t.resist[3]),
    };
    if general >= 100.0 || elem >= 100.0 {
        return 0.0;
    }
    (1.0 - general / 100.0) * (1.0 - elem / 100.0)
}

/// A spell's release at the end of the charge: the magicka is paid and its projectile launched at the target
/// (`missile_tick` flies it).
fn cast_tick(state: &mut State, _world: &mut dyn crate::world::World, id: EntityId, c: Casting, emit: &mut dyn FnMut(EventKind)) {
    let now = state.tick;
    let player = state.entities.get(&id).is_some_and(|e| e.kind == crate::state::Kind::Player);
    let sp = state.ext.combat.fighters[&id].stats.spells[c.hand as usize];
    if !c.released {
        if now < c.release {
            return;
        }
        let (Some(me), Some(t)) = (state.entities.get(&id).map(|e| e.pos), state.entities.get(&c.target).map(|e| e.pos)) else {
            state.ext.combat.fighters.get_mut(&id).unwrap().casting = None;
            return emit(ev::Miss { by: id, target: c.target }.into());
        };
        let f = state.ext.combat.fighters.get_mut(&id).unwrap();
        f.magicka = (f.magicka - spell_cost(&sp, player)).max(0.0);
        f.magicka_spent_at = now;
        f.last_attack = now;
        f.casting = None;
        // the spells the sim ports fly straight (their PROJ gravity 0; the creatures' spits, gravity 1, are not ported)
        launch(state, id, me, t, c.target, c.hand, 1.0, sp.speed, 0.0, sp.radius);
        return;
    }
}

/// An aimed spell's landing on the actor its projectile hit (`missile_tick`): its magnitude x the resistances x the
/// difficulty multipliers; frost drains stamina, shock magicka.
fn spell_land(state: &mut State, id: EntityId, target: EntityId, hand: u8, emit: &mut dyn FnMut(EventKind)) {
    let now = state.tick;
    let player = state.entities.get(&id).is_some_and(|e| e.kind == crate::state::Kind::Player);
    let a = state.ext.combat.fighters.get(&id).map_or(Stats::unarmed_nord(), |f| f.stats);
    let sp = a.spells[hand.min(1) as usize];
    let c = Casting { hand, target, release: now, arrive: now, aim: Vec3::ZERO, released: true };
    let Some(tplayer) = state.entities.get(&c.target).filter(|t| !t.has(flag::DEAD)).map(|t| t.kind == crate::state::Kind::Player) else { return emit(ev::Miss { by: id, target: c.target }.into()) };
    let ts = state.ext.combat.fighters.get(&c.target).map_or(Stats::unarmed_nord(), |f| f.stats);
    let amount = sp.magnitude * resist_mult(&ts, sp.element, tplayer);
    let damage = amount * difficulty_mult(&a, player, &ts, tplayer);
    let te = state.entities.get_mut(&c.target).unwrap();
    te.health = (te.health - damage).max(0.0);
    let (health, dead) = (te.health, te.health <= 0.0);
    if dead {
        te.set(flag::DEAD, true);
    }
    emit(ev::Hit { by: id, target: c.target, damage, health, kind: SPELL_HIT, blocked: false, stagger: 0.0 }.into());
    let tf = fighter(state, c.target);
    match sp.element {
        Element::Frost => {
            tf.stamina = (tf.stamina - amount).max(0.0);
            tf.spent_at = now;
        }
        Element::Shock => {
            tf.magicka = (tf.magicka - amount * sp.second_weight).max(0.0);
            tf.magicka_spent_at = now;
        }
        _ => {}
    }
    if dead {
        tf.swing = None;
        tf.casting = None;
        tf.blocking = false;
        emit(ev::Death { entity: c.target, by: id }.into());
    }
}

/// `Hit.kind` for a spell's hit (melee hits carry the attack's `Kind`, 0..3).
pub const SPELL_HIT: u8 = 4;

/// The Shout input (combat/shouts.rs): the words the hold releases by the charge rule, capped by the words the fighter
/// can use; refused for a shout the sim doesn't port or the fighter doesn't know (BadValue), while the voice recovers
/// (VoiceRecovery), staggered or recoiling, or busy. The word fires now: its recovery starts (ShoutRecoveryMult x the
/// word's) and its cone leaves from the voice along the aim. A shout costs nothing else.
pub fn shout(state: &mut State, id: EntityId, form: u32, held_ms: u32, yaw: f32, pitch: f32) -> Result<(), Why> {
    let now = state.tick;
    if !yaw.is_finite() || !pitch.is_finite() {
        return Err(Why::BadValue);
    }
    let Some(d) = shouts::def(form) else { return Err(Why::BadValue) };
    let Some(pos) = state.entities.get(&id).map(|e| e.pos) else { return Err(Why::NoSuchEntity) };
    let Some(f) = state.ext.combat.fighters.get(&id) else { return Err(Why::BadValue) };
    let Some(level) = shouts::level(held_ms as f32 / 1000.0, f.stats.shouts.words(form)) else { return Err(Why::BadValue) };
    if state.ext.combat.voice.until.get(&id).is_some_and(|t| now < *t) {
        return Err(Why::VoiceRecovery);
    }
    if f.staggered(now) || f.recoiling(now) {
        return Err(Why::Staggered);
    }
    if !f.free(now) {
        return Err(Why::Busy);
    }
    let w = &d.words[level as usize];
    let recovery = f.stats.shouts.recovery_mult * w.recovery;
    if recovery > 0.0 {
        state.ext.combat.voice.until.insert(id, now + ticks(recovery));
    }
    state.ext.combat.fighters.get_mut(&id).unwrap().last_attack = now;
    let origin = pos.add(Vec3::new(0.0, 0.0, shouts::VOICE_HEIGHT));
    state.ext.combat.voice.flights.push(shouts::Flight { caster: id, shout: form, level, origin, dir: shouts::aim(yaw, pitch), travelled: 0.0, start: now, hits: Vec::new(), bodies: Vec::new() });
    Ok(())
}

/// Once a tick, after the bodies moved: the voices recover, and every cone in flight moves on by its speed, touching
/// what its sphere reaches (combat/shouts.rs): an actor (the sim's character capsule, phys.rs BODY_R / BODY_H at its
/// scale) takes the word's effects, a placed reference with a collision volume (zones.rs) is `Struck`. Each once, and only
/// what a ray from the cone's origin reaches (`+0x760F70`). Past its range the cone is gone. The first move is on the
/// tick it fires (ours: the projectile manager's frame order is not ported). Returns the words' pushes (`Push`: a push
/// script's PushActorAway, in hit order), for the caller to knock down by the ragdoll rules.
pub fn voice_tick(state: &mut State, world: &mut dyn crate::world::World, emit: &mut dyn FnMut(EventKind)) -> Vec<Push> {
    let now = state.tick;
    state.ext.combat.voice.until.retain(|_, t| now < *t);
    let mut pushes = Vec::new();
    if state.ext.combat.voice.flights.is_empty() {
        return pushes;
    }
    let hz = crate::sim::TICK_HZ as f32;
    let mut flights = std::mem::take(&mut state.ext.combat.voice.flights);
    for fl in flights.iter_mut() {
        let Some(w) = fl.word() else { continue };
        fl.travelled = (fl.travelled + w.cone.speed / hz).min(w.cone.range);
        let (p, r) = (fl.centre(), shouts::cone_radius(&w.cone, fl.travelled));
        let mut touched = Vec::new();
        let mut bodies = Vec::new();
        for (&id, e) in &state.entities {
            if id == fl.caster || fl.hits.binary_search(&id).is_ok() || e.has(flag::DISABLED) {
                continue;
            }
            if matches!(e.kind, crate::state::Kind::Player | crate::state::Kind::Npc) {
                if e.has(flag::DEAD) {
                    // a corpse: its ragdoll's bodies are rigid bodies the cone touches one by one (below)
                    if let Some(rd) = state.ext.ragdolls.get(&id) {
                        for (k, b) in rd.bones.iter().enumerate() {
                            let bp = Vec3::new(b.pos[0] * crate::phys::UNITS_PER_M, b.pos[1] * crate::phys::UNITS_PER_M, b.pos[2] * crate::phys::UNITS_PER_M);
                            if k < 256 && fl.bodies.binary_search(&(id, k as u8)).is_err() && p.sub(bp).len() <= r {
                                bodies.push((id, k as u8, bp));
                            }
                        }
                    }
                    continue;
                }
                let sc = state.ext.combat.fighters.get(&id).map_or(1.0, |f| f.stats.scale);
                let (rad, top) = (crate::phys::BODY_R, (crate::phys::BODY_H * sc - crate::phys::BODY_R).max(crate::phys::BODY_R));
                let q = shouts::nearest_on_segment(e.pos.add(Vec3::new(0.0, 0.0, rad)), e.pos.add(Vec3::new(0.0, 0.0, top)), p);
                if p.sub(q).len() <= r + rad {
                    touched.push((id, q, true));
                }
            } else if let Some(q) = state.ext.zones.volumes.get(&id).and_then(|v| crate::zones::sphere_touch(v, e.pos, p, r)) {
                touched.push((id, q, false));
            }
        }
        // the bodies: along origin -> body, `body_impulse` (the cone's impact force, the engine's scaling), plus a random
        // angular impulse of up to fConeProjectileForceMultAngular of it per axis (the game's unseeded rand; ours the
        // sim's seeded rolls, stream COMBAT on the caster). Each body once; a ray from the cone's origin must reach it.
        let j = shouts::body_impulse(&w.cone);
        for (t, k, bp) in bodies {
            if !world.line_of_sight(fl.origin, bp) {
                continue;
            }
            let at = fl.bodies.binary_search(&(t, k)).unwrap_err();
            fl.bodies.insert(at, (t, k));
            let d = bp.sub(fl.origin);
            let l = d.len();
            let dir = if l > 0.0 { d.scale(1.0 / l) } else { fl.dir };
            let ang = {
                let mut g = state.rng(fl.caster, crate::rng::stream::COMBAT);
                let a = shouts::CONE_FORCE_ANGULAR * j;
                Vec3::new(g.range_f32(-a, a), g.range_f32(-a, a), g.range_f32(-a, a))
            };
            world.push_ragdoll_body(state, t, k as usize, dir.scale(j), ang);
        }
        for (t, q, actor) in touched {
            if !world.line_of_sight(fl.origin, q) {
                continue;
            }
            let at = fl.hits.binary_search(&t).unwrap_err();
            fl.hits.insert(at, t);
            if actor {
                pushes.extend(word_hit(state, fl.caster, t, w, emit));
            } else {
                emit(ev::Struck { target: t, by: fl.caster, source: w.aimed }.into());
            }
        }
    }
    flights.retain(|f| f.word().is_some_and(|w| f.travelled < w.cone.range));
    state.ext.combat.voice.flights = flights;
    pushes
}

/// A word's push script on an actor (combat/shouts.rs `Word::push`): `Caster.PushActorAway(Target, force)`, i.e.
/// KnockExplosion(target, from the caster's position, force); whether it goes down is the ragdoll rules' (the race's
/// knock-down gate, not dead).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Push {
    pub target: EntityId,
    pub by: EntityId,
    pub from: Vec3,
    pub magnitude: f32,
}

/// Word 3 of Unrelenting Force's push on `target` (`Word::push` > 0): the effect's condition is the target lacking
/// ImmuneStrongUnrelentingForce; a dead target is not pushed (the script's PushActorAway reaches KnockExplosion, whose gate
/// refuses the dead: a corpse's bodies take the cone's impulse instead, voice_tick).
pub fn word_push(state: &State, by: EntityId, target: EntityId, w: &shouts::Word) -> Option<Push> {
    if w.push <= 0.0 {
        return None;
    }
    let te = state.entities.get(&target)?;
    if te.has(flag::DEAD) || state.ext.races.traits(target) & crate::features::ragdoll::TRAIT_IMMUNE_STRONG_UF != 0 {
        return None;
    }
    let from = state.entities.get(&by)?.pos;
    Some(Push { target, by, from, magnitude: w.push })
}

/// (r971) The Stagger archetype's magnitude on `t` (`+0x3CE390` with the effect's own magnitude, PerformStagger's clamp to 1).
pub fn word_stagger(t: &Stats, player: bool, magnitude: f32) -> f32 {
    let m = mass_of(t, player);
    (inv_mass(m) * magnitude - mass_offset(m)).clamp(0.0, 1.0)
}

/// A word's spell on an actor its cone reached: the Stagger effect (`+0x3CE390` with the effect's magnitude: no block
/// term; PerformStagger's clamp to 1, nothing at 0 or less, nothing on an actor already staggering) and the health
/// damage (UnspecifiedDamageFFAimed: no resistance, the difficulty multipliers). The Hit carries the stagger played; a
/// killing word is a Death (sim.rs ragdolls the body with the spell's death force) and no stagger.
fn word_hit(state: &mut State, by: EntityId, target: EntityId, w: &shouts::Word, emit: &mut dyn FnMut(EventKind)) -> Option<Push> {
    let now = state.tick;
    let is_player = |state: &State, id: EntityId| state.entities.get(&id).is_some_and(|e| e.kind == crate::state::Kind::Player);
    let (aplayer, tplayer) = (is_player(state, by), is_player(state, target));
    let a = state.ext.combat.fighters.get(&by).map_or(Stats::unarmed_nord(), |f| f.stats);
    let ts = state.ext.combat.fighters.get(&target).map_or(Stats::unarmed_nord(), |f| f.stats);
    let mut stagger = 0.0;
    if w.stagger > 0.0 {
        let mag = word_stagger(&ts, tplayer, w.stagger);
        if mag > 0.0 && !state.ext.combat.fighters.get(&target).is_some_and(|f| f.staggered(now)) {
            stagger = mag;
        }
    }
    if w.damage <= 0.0 && stagger <= 0.0 && w.mgef[0] == 0 {
        return word_push(state, by, target, w);
    }
    // (a word with effects but no stagger or damage played here, Dragonrend: the spell still reached the actor, a Hit of nothing, so its
    // effects are heard; mq-run round 99)
    let damage = w.damage * difficulty_mult(&a, aplayer, &ts, tplayer);
    let te = state.entities.get_mut(&target).unwrap();
    te.health = (te.health - damage).max(0.0);
    let (health, dead) = (te.health, te.health <= 0.0);
    if dead {
        te.set(flag::DEAD, true);
        stagger = 0.0;
    }
    emit(ev::Hit { by, target, damage, health, kind: SPELL_HIT, blocked: false, stagger }.into());
    let tf = fighter(state, target);
    if dead {
        tf.swing = None;
        tf.casting = None;
        tf.blocking = false;
        emit(ev::Death { entity: target, by }.into());
    } else if stagger > 0.0 {
        tf.stagger_until = now + ticks(STAGGER_TIME);
        tf.swing = None;
        emit(ev::Stagger { entity: target, by, magnitude: stagger }.into());
    }
    // (the effects in the spell's order: the stagger effect's script runs after the damage; a killing word pushes no one)
    word_push(state, by, target, w)
}

fn side(state: &State, id: EntityId) -> Option<Side> {
    let e = state.entities.get(&id)?;
    Some(Side { pos: e.pos, yaw: e.yaw, player: e.kind == crate::state::Kind::Player, running: e.has(flag::RUN) && e.vel.len_xy() > 0.0 })
}

/// Every tick, for each entity: its attack's hit frame, the end of its animation, stamina regeneration.
pub fn tick(state: &mut State, world: &mut dyn crate::world::World, id: EntityId, emit: &mut dyn FnMut(EventKind)) {
    let now = state.tick;
    let Some(f) = state.ext.combat.fighters.get(&id).copied() else { return };
    if state.entities.get(&id).is_none_or(|e| e.has(flag::DEAD)) {
        return;
    }
    if let Some(sw) = f.swing {
        if !sw.done && now >= sw.hit {
            resolve(state, world, id, sw, emit);
        } else if sw.done && now >= sw.win {
            state.ext.combat.fighters.get_mut(&id).unwrap().swing = None;
        }
    }
    if let Some(c) = state.ext.combat.fighters.get(&id).and_then(|f| f.casting) {
        cast_tick(state, world, id, c, emit);
    }
    if state.entities.get(&id).is_none_or(|e| e.has(flag::DEAD)) {
        return;
    }
    // regeneration (Character +0x6297C0, MAGIC.md 5): max x the race's rate / 100 x the combat mult a second, paused
    // fDamaged<AV>RegenDelay after any spend or drain (the sim's fighters are in combat)
    let f = state.ext.combat.fighters.get_mut(&id).unwrap();
    let hz = crate::sim::TICK_HZ as f32;
    if f.stamina < f.stats.stamina && now >= f.spent_at + ticks(DAMAGED_STAMINA_REGEN_DELAY) {
        f.stamina = (f.stamina + f.stats.stamina * f.stats.stamina_regen / 100.0 * COMBAT_STAMINA_REGEN_MULT / hz).min(f.stats.stamina);
    }
    if f.magicka < f.stats.magicka && now >= f.magicka_spent_at + ticks(DAMAGED_MAGICKA_REGEN_DELAY) {
        f.magicka = (f.magicka + f.stats.magicka * f.stats.magicka_regen / 100.0 * COMBAT_MAGICKA_REGEN_MULT / hz).min(f.stats.magicka);
    }
}

/// The hit frame (+0x6307D0): pay the stamina, find the target (only the attack's: an NPC's melee hits only its combat
/// target; the player's hand chose it), then HitData and HandleHit (`hit`).
fn resolve(state: &mut State, world: &mut dyn crate::world::World, id: EntityId, sw: Swing, emit: &mut dyn FnMut(EventKind)) {
    let now = state.tick;
    {
        let f = state.ext.combat.fighters.get_mut(&id).unwrap();
        let cost = stamina_cost(&f.stats, sw.kind);
        if cost > 0.0 {
            f.stamina = (f.stamina - cost).max(0.0);
            f.spent_at = now;
        }
        f.swing = Some(Swing { done: true, ..sw });
    }
    let target = sw.target;
    let ok = target != id && state.entities.get(&target).is_some_and(|t| matches!(t.kind, crate::state::Kind::Player | crate::state::Kind::Npc) && !t.has(flag::DEAD));
    if !ok {
        return emit(ev::Miss { by: id, target }.into());
    }
    let a = state.ext.combat.fighters[&id].stats;
    let t = state.ext.combat.fighters.get(&target).map_or(Stats::unarmed_nord(), |f| f.stats);
    let (att, tgt) = (side(state, id).unwrap(), side(state, target).unwrap());
    let eye = Vec3::new(0.0, 0.0, 100.0);
    if !(in_reach(&a, sw.kind, &att, &t, &tgt, false) && world.line_of_sight(att.pos.add(eye), tgt.pos.add(eye))) {
        return emit(ev::Miss { by: id, target }.into());
    }
    let tf = *fighter(state, target);
    let (t_blocking, t_attacking, t_recoiling) = (tf.blocking && !tf.staggered(now), tf.attacking(now), tf.recoiling(now));
    let unseen = !state.ext.combat.detects(target, id);
    let mut rng = state.rng(target, crate::rng::stream::COMBAT);
    let mut roll = |n: i32| rng.range_i32(0, n - 1);
    let o = hit(&a, &att, sw.kind, &t, &tgt, t_blocking, t_attacking, t_recoiling, unseen, &mut roll);
    drop(rng);
    let te = state.entities.get_mut(&target).unwrap();
    te.health = (te.health - o.damage).max(0.0);
    let (health, dead) = (te.health, te.health <= 0.0);
    if dead {
        te.set(flag::DEAD, true);
    }
    emit(ev::Hit { by: id, target, damage: o.damage, health, kind: sw.kind as u8, blocked: o.blocked, stagger: o.stagger }.into());
    let tf = state.ext.combat.fighters.get_mut(&target).unwrap();
    if o.block_stamina > 0.0 {
        tf.stamina = (tf.stamina - o.block_stamina).max(0.0);
        tf.spent_at = now;
    }
    if dead {
        tf.swing = None;
        tf.casting = None;
        tf.blocking = false;
        return emit(ev::Death { entity: target, by: id }.into());
    }
    if o.interrupt || o.stagger > 0.0 {
        tf.casting = None; // a stagger or a recoil interrupts a cast and a draw too (the graph's)
        tf.draw = None;
    }
    if o.interrupt {
        tf.recoil_until = now + ticks(LARGE_RECOIL_TIME);
        tf.large_recoil = true;
        tf.swing = None;
        emit(ev::Recoil { entity: target, large: true }.into());
    } else if o.stagger > 0.0 {
        tf.stagger_until = now + ticks(STAGGER_TIME);
        tf.swing = None;
        emit(ev::Stagger { entity: target, by: id, magnitude: o.stagger }.into());
    }
    if o.recoil {
        let af = state.ext.combat.fighters.get_mut(&id).unwrap();
        af.recoil_until = now + ticks(RECOIL_TIME);
        af.large_recoil = false;
        emit(ev::Recoil { entity: id, large: false }.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iron_sword(skill: f32) -> Weapon {
        // combat.json IronSword 00012EB7: damage 7, reach 1, speed 1, stagger 0.75, weight 9
        Weapon { form: 0x12EB7, class: Class::OneHand, damage: 7.0, reach: 1.0, speed: 1.0, stagger: 0.75, weight: 9.0, skill }
    }

    fn side(x: f32, y: f32, yaw: f32, player: bool) -> Side {
        Side { pos: Vec3::new(x, y, 0.0), yaw, player, running: false }
    }

    #[test]
    fn damage_matches_combat_md() {
        let mut p = Stats::unarmed_nord();
        p.weapon = iron_sword(20.0);
        // the player's Iron Sword at OneHanded 20: 7 x 1.1 = 7.7; x2 at Novice
        assert!((attack_damage(&p, Kind::Light, true) - 7.7).abs() < 1e-4);
        p.difficulty = 0;
        let t = Stats::unarmed_nord();
        assert!((difficulty_mult(&p, true, &t, false) * 7.7 - 15.4).abs() < 1e-4);
        // a level-1 bandit's sword at OneHanded 15, crNerfDamage05, Novice: 7 x 1.3 x 0.5 x 0.5 = 2.275
        let mut b = Stats::unarmed_nord();
        b.weapon = iron_sword(15.0);
        b.damage_mult = 0.5;
        let mut pl = Stats::unarmed_nord();
        pl.difficulty = 0;
        let d = attack_damage(&b, Kind::Light, false) * difficulty_mult(&b, false, &pl, true);
        assert!((d - 2.275).abs() < 1e-4, "{d}");
        // power attacks x2, the stamina cost (9 + 20) x 2 = 58
        assert!((attack_damage(&p, Kind::Power, true) - 15.4).abs() < 1e-4);
        assert_eq!(stamina_cost(&p, Kind::Power), 58.0);
        assert_eq!(stamina_cost(&p, Kind::Light), 0.0);
        assert_eq!(stamina_cost(&p, Kind::Bash), 35.0);
        assert!(attack_allowed(58.0, 0.5) && !attack_allowed(58.0, 0.0) && attack_allowed(0.0, 0.0));
    }

    #[test]
    fn armour_and_block() {
        let mut t = Stats::unarmed_nord();
        t.armor_rating = 25.0;
        t.armor_pieces = 1;
        assert!((armor_reduction(&t) - 0.06).abs() < 1e-6, "25 x 0.12 + 3 = 6%");
        t.armor_rating = 1000.0;
        assert!((armor_reduction(&t) - 0.8).abs() < 1e-6, "capped at 80");
        // Iron Shield (20) at Block 20: 0.45 + 0.2 x 20 x 1.3 / 100 = 50.2%
        let mut s = Stats::unarmed_nord();
        s.shield = 20.0;
        s.block = 20.0;
        assert!((block_percent(&s, 7.0, false) - 0.502).abs() < 1e-5);
        // a weapon block against an Iron Sword (7): 0.3 + 0.2 x 7 x 1.3 / 100 = 31.8%
        s.shield = 0.0;
        assert!((block_percent(&s, 7.0, false) - 0.3182).abs() < 1e-5);
        assert!((block_percent(&s, 7.0, true) - 0.3182 * 0.66).abs() < 1e-5);
    }

    #[test]
    fn stagger_matches_combat_md() {
        let mut a = Stats::unarmed_nord();
        a.weapon = iron_sword(15.0);
        let npc = Stats::unarmed_nord();
        assert_eq!(weapon_stagger(&a, Kind::Light, &npc, false), 0.0, "a light attack never staggers");
        assert!((weapon_stagger(&a, Kind::Power, &npc, false) - 0.75).abs() < 1e-6);
        // on the player: 0.75 / 2.5 - (2.5 - 2.1) x 0.15 = 0.24
        assert!((weapon_stagger(&a, Kind::Power, &npc, true) - 0.24).abs() < 1e-5);
        // a troll (mass 3.5): 0.75 / 3.5 - 0.21 = 0.004
        let mut troll = npc;
        troll.mass = 3.5;
        assert!((weapon_stagger(&a, Kind::Power, &troll, false) - 0.004_285_7).abs() < 1e-5);
        // blocked by an Iron Shield at Block 20: 0.75 - (0.02 + 0.01 + 0.1 + 0.001) leaves 0.619 (and on the player 0.049)
        let mut sh = npc;
        sh.shield = 20.0;
        sh.block = 20.0;
        assert!((0.75 - stagger_block_reduction(&sh, false) - 0.619).abs() < 1e-5);
        assert!((0.24 - stagger_block_reduction(&sh, true) - 0.049).abs() < 1e-5);
        // a shield bash at Block 20 on mass 1: (0.2 + 0.5) x 0.5 = 0.35; on a blocking target 0
        let mut basher = sh;
        basher.weapon = iron_sword(15.0);
        assert!((bash_stagger(&basher, Kind::Bash, &npc, false, false, false, false) - 0.35).abs() < 1e-6);
        assert_eq!(bash_stagger(&basher, Kind::Bash, &npc, false, false, false, true), 0.0);
    }

    #[test]
    fn reach_cone_and_cast() {
        let mut a = Stats::unarmed_nord();
        a.weapon = iron_sword(15.0);
        a.radius = 14.42;
        let t = Stats { radius: 14.42, ..Stats::unarmed_nord() };
        let me = side(0.0, 0.0, 0.0, false);
        // straight ahead: the cone reaches 141 + 28.84 = 169.84; the cast 150 + 12 + 22 = 184
        assert!(in_reach(&a, Kind::Light, &me, &t, &side(0.0, 183.0, 0.0, false), false));
        assert!(!in_reach(&a, Kind::Light, &me, &t, &side(0.0, 185.0, 0.0, false), false));
        // at 45 degrees: the light cone (50) at 160 from the centre; not the power cone (35)
        let d = 160.0 * 0.707_106_77;
        assert!(in_reach(&a, Kind::Light, &me, &t, &side(d, d, 0.0, false), false));
        assert!(!in_reach(&a, Kind::Power, &me, &t, &side(d, d, 0.0, false), false));
        // behind: never (but the player's hand chose its target: reach only)
        assert!(!in_reach(&a, Kind::Light, &me, &t, &side(0.0, -100.0, 0.0, false), false));
        assert!(in_reach(&a, Kind::Light, &side(0.0, 0.0, 0.0, true), &t, &side(0.0, -100.0, 0.0, false), false));
    }

    #[test]
    fn a_hit_resolves_block_recoil_and_interrupt() {
        let mut a = Stats::unarmed_nord();
        a.weapon = iron_sword(15.0);
        let mut t = Stats::unarmed_nord();
        t.shield = 20.0;
        t.block = 20.0;
        let att = side(0.0, 0.0, 0.0, false);
        // the target faces the attacker (it stands ahead, turned around)
        let tgt = side(0.0, 100.0, dmath::PI, false);
        let mut never = |n: i32| n - 1;
        let o = hit(&a, &att, Kind::Light, &t, &tgt, true, false, false, false, &mut never);
        assert!(o.blocked && o.recoil && o.stagger == 0.0);
        assert!((o.damage - 9.1 * (1.0 - 0.502)).abs() < 1e-4, "{}", o.damage);
        // the guard faces away: not blocked
        let o = hit(&a, &att, Kind::Light, &t, &side(0.0, 100.0, 0.0, false), true, false, false, false, &mut never);
        assert!(!o.blocked && !o.recoil);
        // a power attack, unblocked, on an NPC: staggers only when the draw is under 50
        let o = hit(&a, &att, Kind::Power, &t, &side(0.0, 100.0, 0.0, false), false, false, false, false, &mut never);
        assert_eq!(o.stagger, 0.0);
        let o = hit(&a, &att, Kind::Power, &t, &side(0.0, 100.0, 0.0, false), false, false, false, false, &mut |_| 10);
        assert!((o.stagger - 0.75).abs() < 1e-6);
        // a bash during the target's wind-up interrupts it
        let o = hit(&a, &att, Kind::Bash, &t, &tgt, false, true, false, false, &mut never);
        assert!(o.interrupt && o.stagger == 0.0 && !o.recoil);
    }

    #[test]
    fn timings_and_codec() {
        let mut s = Stats::unarmed_nord();
        assert_eq!(timing(&s, Kind::Light, 0.0), (19, 45));
        assert_eq!(timing(&s, Kind::Power, 0.0), (14, 38));
        assert_eq!(timing(&s, Kind::Power, 200.0), (39, 63));
        s.weapon = iron_sword(10.0);
        s.weapon.speed = 0.7;
        assert_eq!(timing(&s, Kind::Light, 0.0).0, 27);
        let mut c = Combat::default();
        let mut f = Fighter::new(s);
        f.swing = Some(Swing { kind: Kind::Power, left: false, target: 3, start: 1, hit: 2, win: 3, done: false });
        c.fighters.insert(7, f);
        let mut w = W::default();
        c.encode(&mut w);
        let back = Combat::decode(&mut R::new(&w.b)).unwrap();
        assert_eq!(back, c);
        assert!(stats_ok(&s));
        assert!(!stats_ok(&Stats { mass: f32::NAN, ..s }));
        // the strafe mult: the default encodes as before (no bit 4), another value follows and round-trips
        let mut w0 = W::default();
        put_stats(&mut w0, &s);
        let mut t = s;
        t.style.strafe_mult = 0.25;
        let mut w1 = W::default();
        put_stats(&mut w1, &t);
        assert_eq!(w1.b.len(), w0.b.len() + 4);
        assert_eq!(get_stats(&mut R::new(&w1.b)).unwrap(), t);
        assert_eq!(get_stats(&mut R::new(&w0.b)).unwrap().style.strafe_mult, DEFAULT_STRAFE_MULT);
        assert!(!stats_ok(&Stats { style: crate::ai::combat::Style { strafe_mult: f32::NAN, ..s.style }, ..s }));
        // kept (bit 3, no payload): the same length, round-trips, and the difficulty is unchanged
        let k = Stats { kept: true, ..s };
        let mut wk = W::default();
        put_stats(&mut wk, &k);
        assert_eq!(wk.b.len(), w0.b.len());
        let kb = get_stats(&mut R::new(&wk.b)).unwrap();
        assert_eq!(kb, k);
        assert_eq!(kb.difficulty, s.difficulty);
        assert!(!get_stats(&mut R::new(&w0.b)).unwrap().kept);
    }
}
