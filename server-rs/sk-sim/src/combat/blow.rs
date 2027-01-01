//! A player's blow judged by the server (r887, docs/design/client-rng-timing.md section 2 row 1; docs/re/COMBAT.md 5 "The
//! server's damage for a player's blow"). The attacker's game reports only the input: what struck (its weapon or spell, a
//! melee, ranged, spell or unarmed blow, the power and bash flags) and what it touched. The damage is the engine's formula
//! here, with the server's own seeded rolls for the critical and the stagger, never the health its target lost in the
//! attacker's game (that number carried the attacker's engine's critical and sneak rolls, and its own difficulty).
//!
//! Decompiled (SkyrimVR.exe 1.4.15; out/reports/r887/ holds the listings):
//! - the hit handler `+0x62F270` calls `Actor::DamageHealth` `+0x5DE930` (se36345) with HitData.totalDamage and
//!   onlyReduceDamage = 0; DamageHealth's `AdjustHealthDamageToDifficulty` `+0x5ECEA0` (se36506) multiplies by
//!   `GetDifficultyMultiplier` `+0x3D0A80` (se25920): fDiffMultHPToPC[difficulty] when the VICTIM is the player, else
//!   fDiffMultHPByPC[difficulty], whoever struck (the tables at `+0x1EA1208` / `+0x1EA1238`). With onlyReduceDamage set
//!   (the plugin's `DoDamage(dmg, attacker, true)`) a multiplier of 1 or more is skipped: only a reduction applies.
//! - the critical `+0x76F230` (se42844): chance = (hand to hand: 1, else (condition index + 1) x
//!   fWeaponConditionCriticalChanceMult 0.1) x the CriticalChance AV (0x21) x the WEAP CRDT % mult [x perks 1 and 17],
//!   x 10 per mille; `rand % 1000 < chance`; then + the CRDT damage (hand to hand: fCombatUnarmedCritDamageMult 0.5 x the
//!   damage so far) [+ perk 2]. `ActorValueOwner +0x3CED00` (se25874) is the chance.
//! - the sneak attack (same function): the attacker is the player, sneaking, the target an actor alive, and the target's
//!   `RequestDetectionLevel(target, player, 3) < 1` (combat targets with a melee weapon and some combat states skip the
//!   check); x the weapon type's fCombatSneak* mult [x perk 18].

use super::{arrow_physical, armor_reduction, block_percent, difficulty_mult, hit, Class, Kind, Side, Spell, Stats, DIFF_BY_PC, DIFF_TO_PC};
use crate::state::Vec3;

/// fWeaponConditionCriticalChanceMult (the exe's; no plugin sets it).
pub const WEAPON_CONDITION_CRIT_MULT: f32 = 0.1;
/// fCombatUnarmedCritDamageMult (the exe's).
pub const UNARMED_CRIT_DAMAGE_MULT: f32 = 0.5;

/// What the attacker's game says struck (its input), as the server reads the `hit` line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Struck {
    /// a melee weapon's attack (light, power, bash, power bash)
    Melee(Kind),
    /// bare hands (the race's UnarmedDamage)
    Unarmed(Kind),
    /// an arrow from the bow in hand at this draw power (0.35..1)
    Arrow(f32),
    /// an aimed damage spell the server ports
    Spell(Spell),
}

/// One blow's inputs as the server has them. `unseen`: the server's own judgement that the target does not detect the
/// attacker (the engine's RequestDetectionLevel < 1); `target_blocking`: the target's guard is up and faces the attacker.
#[derive(Clone, Copy, Debug)]
pub struct Blow<'a> {
    pub attacker: &'a Stats,
    pub attacker_player: bool,
    pub target: &'a Stats,
    pub target_player: bool,
    pub struck: Struck,
    pub unseen: bool,
    pub target_blocking: bool,
}

/// What the server decided for one blow.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Judged {
    /// the health the target loses (after armour, block and the difficulty)
    pub damage: f32,
    pub critical: bool,
    pub sneak: bool,
    pub blocked: bool,
    /// the stagger the hit plays (0: none); melee only
    pub stagger: f32,
}

/// `+0x3CED00`: the critical chance in per mille. `hand_to_hand`: the weapon's type is 0; `condition_index`: the
/// HitData's weapon condition x 0.1 rounded up, less 1 above 1 (an untempered weapon, condition 1.0: 1); `crit_av`: the
/// attacker's CriticalChance actor value; `crdt_mult`: the WEAP CRDT's % mult (negative: not applied).
pub fn crit_chance_permille(hand_to_hand: bool, condition_index: i32, crit_av: f32, crdt_mult: f32) -> f32 {
    let base = if hand_to_hand { 1.0 } else { (condition_index as f32 + 1.0) * WEAPON_CONDITION_CRIT_MULT };
    let mut c = base * crit_av;
    if 0.0 <= crdt_mult {
        c *= crdt_mult;
    }
    c * 10.0
}

/// `+0x76F230`'s critical damage: the CRDT damage, or for hand to hand 0.5 x the damage so far (perk 2 not ported).
pub fn crit_damage(hand_to_hand: bool, crdt_damage: f32, damage_so_far: f32) -> f32 {
    if hand_to_hand {
        UNARMED_CRIT_DAMAGE_MULT * damage_so_far
    } else {
        crdt_damage
    }
}

/// `AdjustHealthDamageToDifficulty` `+0x5ECEA0`: the multiplier DamageHealth applies to a blow on `victim_player` (the
/// victim is that game's player) at that game's `difficulty`.
pub fn victim_difficulty_mult(victim_player: bool, difficulty: u8) -> f32 {
    let d = difficulty.min(5) as usize;
    if victim_player {
        DIFF_TO_PC[d]
    } else {
        DIFF_BY_PC[d]
    }
}

/// What a game's `DoDamage(sent, attacker, true)` takes off (onlyReduceDamage set): a multiplier below 1 applies, one of 1
/// or more does not.
pub fn applied_by_do_damage(sent: f32, mult: f32) -> f32 {
    if 1.0 <= mult {
        sent
    } else {
        sent * mult
    }
}

/// The number to send a game so that its `DoDamage(_, _, true)` takes `want` off: the inverse of `applied_by_do_damage`.
pub fn send_for_do_damage(want: f32, mult: f32) -> f32 {
    if 1.0 <= mult || mult <= 0.0 {
        want
    } else {
        want / mult
    }
}

/// The server's damage for one blow. `roll(n)` is the server's seeded draw in 0..n (the critical's 1000, the stagger's 100).
pub fn judge(b: &Blow, roll: &mut dyn FnMut(i32) -> i32) -> Judged {
    let a = b.attacker;
    let t = b.target;
    let sneak = b.attacker_player && b.unseen;
    match b.struck {
        Struck::Melee(kind) | Struck::Unarmed(kind) => {
            let mut a2 = *a;
            if matches!(b.struck, Struck::Unarmed(_)) {
                a2.weapon.class = Class::Unarmed;
                a2.weapon.damage = 0.0;
            }
            // (the guard faces the attacker when the caller says it blocks: the target looks down -y, the attacker stands at -y)
            let att = Side { pos: Vec3 { x: 0.0, y: -100.0, z: 0.0 }, yaw: 0.0, player: b.attacker_player, running: false };
            let tgt = Side { pos: Vec3::ZERO, yaw: crate::dmath::PI, player: b.target_player, running: false };
            let mut crit = false;
            let mut r = |n: i32| {
                let v = roll(n);
                if n == 1000 && (v as f32) < a2.crit_chance {
                    crit = true;
                }
                v
            };
            let o = hit(&a2, &att, kind, t, &tgt, b.target_blocking, false, false, b.unseen, &mut r);
            Judged { damage: o.damage, critical: crit, sneak: sneak && !kind.bash(), blocked: o.blocked, stagger: o.stagger }
        }
        Struck::Arrow(power) => {
            let mut physical = arrow_physical(a, b.attacker_player, b.unseen, power.clamp(super::ARROW_MIN_POWER, 1.0));
            let mut critical = false;
            if 0.0 < a.crit_chance && (roll(1000) as f32) < a.crit_chance {
                physical += a.crit_damage;
                critical = true;
            }
            let mut damage = physical * (1.0 - armor_reduction(t));
            let blocked = b.target_blocking && (t.shield > 0.0 || t.weapon.class != Class::Unarmed);
            if blocked {
                damage *= 1.0 - block_percent(t, a.weapon.damage, false);
            }
            damage *= difficulty_mult(a, b.attacker_player, t, b.target_player);
            Judged { damage, critical, sneak, blocked, stagger: 0.0 }
        }
        Struck::Spell(sp) => {
            let amount = sp.magnitude * super::resist_mult(t, sp.element, b.target_player);
            Judged { damage: amount * difficulty_mult(a, b.attacker_player, t, b.target_player), critical: false, sneak: false, blocked: false, stagger: 0.0 }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::combat::presets::preset;

    fn never(_: i32) -> i32 {
        999
    }

    fn blow<'a>(a: &'a Stats, t: &'a Stats, struck: Struck) -> Blow<'a> {
        Blow { attacker: a, attacker_player: true, target: t, target_player: false, struck, unseen: false, target_blocking: false }
    }

    #[test]
    fn the_players_iron_sword_is_the_measured_number() {
        // COMBAT.md 5: the player's Iron Sword at OneHanded 20: 7 x 1.1 = 7.7, x2 at Novice = 15.4 on an unarmoured NPC
        let mut a = preset("player-iron-sword").unwrap();
        a.difficulty = 0;
        let mut t = Stats::unarmed_nord();
        t.difficulty = 0;
        let j = judge(&blow(&a, &t, Struck::Melee(Kind::Light)), &mut never);
        assert!((j.damage - 15.4).abs() < 0.01, "{j:?}");
        // a power attack (NordRace ATKD x2) and Adept (x1)
        a.difficulty = 2;
        let j = judge(&blow(&a, &t, Struck::Melee(Kind::Power)), &mut never);
        assert!((j.damage - 15.4).abs() < 0.01, "{j:?}");
        assert!(!j.critical && !j.sneak);
    }

    #[test]
    fn a_sneak_attack_is_the_servers_judgement_not_the_games_flag() {
        let mut a = preset("player-iron-sword").unwrap();
        a.difficulty = 2;
        let t = Stats::unarmed_nord();
        let mut b = blow(&a, &t, Struck::Melee(Kind::Light));
        b.unseen = true;
        let j = judge(&b, &mut never);
        assert!((j.damage - 7.7 * 3.0).abs() < 0.01, "one-handed sneak x3: {j:?}");
        assert!(j.sneak);
        b.attacker_player = false;
        assert!((judge(&b, &mut never).damage - 7.0 * 1.4).abs() < 0.01, "an NPC never sneak-attacks (the NPC skill mult at 20: 1.4)");
    }

    #[test]
    fn armour_and_difficulty_follow_the_decompiled_rules() {
        // the level-1 bandit's armour 45 after skill, 3 pieces: 45 x 0.12 + 3 x 0.03 x 100 = 14.4 %
        let mut a = preset("player-iron-sword").unwrap();
        a.difficulty = 5; // Legendary: x0.25 dealt
        let t = preset("bandit-l1-mace").unwrap();
        let share = armor_reduction(&t);
        let j = judge(&blow(&a, &t, Struck::Melee(Kind::Light)), &mut never);
        assert!((j.damage - 7.7 * (1.0 - share) * 0.25).abs() < 0.01, "{j:?} {share}");
    }

    #[test]
    fn the_critical_is_the_servers_roll() {
        let mut a = preset("player-iron-sword").unwrap();
        a.difficulty = 2;
        a.crit_chance = crit_chance_permille(false, 1, 10.0, 1.0); // 0.2 x 10 x 10 = 20 per mille
        assert!((a.crit_chance - 20.0).abs() < 1e-4);
        a.crit_damage = 3.0; // the Iron Sword's CRDT
        let t = Stats::unarmed_nord();
        let lucky = judge(&blow(&a, &t, Struck::Melee(Kind::Light)), &mut |n| if n == 1000 { 5 } else { 99 });
        assert!(lucky.critical && (lucky.damage - 10.7).abs() < 0.01, "{lucky:?}");
        let not = judge(&blow(&a, &t, Struck::Melee(Kind::Light)), &mut |_| 999);
        assert!(!not.critical && (not.damage - 7.7).abs() < 0.01);
        assert_eq!(crit_damage(true, 3.0, 8.0), 4.0, "hand to hand: half the damage so far");
        assert_eq!(crit_chance_permille(true, 5, 10.0, -1.0), 100.0, "hand to hand ignores the condition; no CRDT");
    }

    #[test]
    fn a_full_draw_arrow_and_a_spell() {
        // COMBAT.md combat2: the measured full draw 32.25 at Novice (16.125 at Adept) for the scene's bow
        let mut a = preset("bandit-l1-archer").unwrap();
        a.difficulty = 2;
        a.damage_mult = 1.0;
        let t = Stats::unarmed_nord();
        let full = judge(&blow(&a, &t, Struck::Arrow(1.0)), &mut never).damage;
        let weak = judge(&blow(&a, &t, Struck::Arrow(0.35)), &mut never).damage;
        assert!((weak / full - 0.35).abs() < 1e-4, "damage scales with the draw: {weak} / {full}");
        let fire = Spell { form: 0x12FCD, magnitude: 25.0, element: crate::combat::Element::Fire, ..crate::combat::NO_SPELL };
        let mut t2 = Stats::unarmed_nord();
        t2.resist[1] = 50.0;
        let j = judge(&blow(&a, &t2, Struck::Spell(fire)), &mut never);
        assert!((j.damage - 12.5).abs() < 0.01, "{j:?}");
    }

    #[test]
    fn damage_health_applies_the_victims_side_only_and_do_damage_only_reduces() {
        assert_eq!(victim_difficulty_mult(true, 0), 0.5);
        assert_eq!(victim_difficulty_mult(false, 0), 2.0);
        assert_eq!(victim_difficulty_mult(true, 5), 3.0);
        assert_eq!(applied_by_do_damage(10.0, 2.0), 10.0, "Novice's x2 on an NPC is not applied by DoDamage(.., true)");
        assert_eq!(applied_by_do_damage(10.0, 0.5), 5.0);
        for m in [0.25f32, 0.5, 0.75, 1.0, 1.5, 3.0] {
            let sent = send_for_do_damage(12.0, m);
            assert!((applied_by_do_damage(sent, m) - 12.0).abs() < 1e-4, "{m}");
        }
    }
}
