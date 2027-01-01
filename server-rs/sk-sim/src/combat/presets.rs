//! Named loadouts (`Stats`) with the numbers from the game's own records (combat.json: WEAP, ARMO, RACE, CSTY, NPC_),
//! for scenes (sk-gym `fighter = "<name>"`) and training (sk-train's melee targets). A loader from the NPC records
//! (levelled gear, CombatInventory's pick, auto-calc stats) would replace these.
use super::{Class, Stats, Weapon};
use crate::ai::combat::Style;

/// IronSword 00012EB7: damage 7, reach 1, speed 1, stagger 0.75, weight 9.
fn iron_sword(skill: f32) -> Weapon {
    Weapon { form: 0x12EB7, class: Class::OneHand, damage: 7.0, reach: 1.0, speed: 1.0, stagger: 0.75, weight: 9.0, skill }
}

/// csHumanMeleeLvl1 0003BE1B (the level-1 melee bandits').
pub const CS_HUMAN_MELEE_LVL1: Style = Style {
    offensive: 0.32,
    defensive: 0.11,
    attack_staggered_mult: 0.38,
    power_attack_staggered_mult: 0.0,
    bash_mult: 0.76,
    bash_recoil_mult: 0.76,
    bash_attack_mult: 0.76,
    bash_power_attack_mult: 0.76,
    circle_mult: 0.73,
    fallback_mult: 0.42,
    power_attack_blocking_mult: 0.76,
    special_attack_mult: 0.1,
    // (r914) the record's CSLR strafe mult (loadout v4 `strafe=0.200000003`); 0.5 was the parser's default before the export carried it
    strafe_mult: 0.2,
};

/// A loadout by name.
pub fn preset(name: &str) -> Option<Stats> {
    let nord = Stats::unarmed_nord();
    Some(match name {
        // a Nord player at level 1: iBaseAttribute 100 health and stamina, OneHanded 20 and Block 20 (15 + NordRace's
        // boosts 5 and 5), an Iron Sword; Adept
        "player-iron-sword" => Stats { health: 100.0, stamina: 100.0, weapon: iron_sword(20.0), block: 20.0, radius: 14.42, scale: 1.03, ..nord },
        // the same with an Iron Shield (ArmorIronShield 00012EB6, rating 20)
        "player-sword-shield" => Stats { health: 100.0, stamina: 100.0, weapon: iron_sword(20.0), block: 20.0, shield: 20.0, radius: 14.42, scale: 1.03, ..nord },
        // Orgnar 00013479 (Nord, level 4, auto-calc): DNAM health 75, stamina 60, OneHanded 24, Block 22, given an Iron
        // Sword; his record has no combat style, so the level-1 human melee style
        "orgnar-iron-sword" => Stats { health: 75.0, stamina: 60.0, magicka: 60.0, weapon: iron_sword(24.0), block: 22.0, style: CS_HUMAN_MELEE_LVL1, ..nord },
        // EncBandit01Melee1HNordF 00039CF5 at level 1 (her levelled gear rolled: SteelMace 00013988 damage 10, speed 0.8,
        // stagger 1, weight 14; ArmorBanditCuirass1, ArmorBanditGauntlets, ArmorHideBoots: 45 after the skill), health 35,
        // stamina 70, magicka 25, OneHanded 20, Block 20, crNerfDamage05 (x0.5), csHumanMeleeLvl1
        "bandit-l1-mace" => Stats {
            health: 35.0,
            stamina: 70.0,
            magicka: 25.0,
            weapon: Weapon { form: 0x13988, class: Class::OneHand, damage: 10.0, reach: 1.0, speed: 0.8, stagger: 1.0, weight: 14.0, skill: 20.0 },
            armor_rating: 45.0,
            armor_pieces: 3,
            block: 20.0,
            damage_mult: 0.5,
            style: CS_HUMAN_MELEE_LVL1,
            ..nord
        },
        // EncBandit01MissileKhajiitM 0009A549 at level 1: LongBow 0003B562 (damage 6, speed 1, weight 5) with Iron Arrows
        // (AMMO 0001397D, damage 8), Marksman 20, health 35, stamina 70, magicka 25, armour 37 over 3 pieces,
        // crNerfDamage05, csHumanMissile 0003BE1D
        "bandit-l1-archer" => Stats {
            health: 35.0,
            stamina: 70.0,
            magicka: 25.0,
            weapon: Weapon { form: 0x3B562, class: Class::Bow, damage: 6.0, reach: 1.0, speed: 1.0, stagger: 0.0, weight: 5.0, skill: 20.0 },
            ammo_damage: 8.0,
            armor_rating: 37.0,
            armor_pieces: 3,
            block: 15.0,
            damage_mult: 0.5,
            style: Style {
                offensive: 0.34,
                defensive: 0.24,
                attack_staggered_mult: 0.42,
                power_attack_staggered_mult: 0.3,
                bash_mult: 0.38,
                bash_recoil_mult: 0.38,
                bash_attack_mult: 0.11,
                bash_power_attack_mult: 0.11,
                circle_mult: 0.45,
                fallback_mult: 0.65,
                power_attack_blocking_mult: 0.72,
                special_attack_mult: 0.0,
                // (r914) csHumanMissile's own CSLR strafe mult (loadout v4 `strafe=0.200000003`), not the default 0.5
                strafe_mult: 0.2,
            },
            ..nord
        },
        // the Dragonborn after the Greybeards and Paarthurnax: player-iron-sword knowing all three words of
        // UnrelentingForceShout 00013E07 and ClearSkiesShout 0003CD34 (ShoutRecoveryMult 1)
        "player-dragonborn" => {
            let mut s = Stats { health: 100.0, stamina: 100.0, weapon: iron_sword(20.0), block: 20.0, radius: 14.42, scale: 1.03, ..nord };
            s.shouts.set(0x13E07, 3);
            s.shouts.set(0x3CD34, 3);
            s
        }
        _ => return None,
    })
}

pub const PRESETS: &[&str] = &["player-iron-sword", "player-sword-shield", "orgnar-iron-sword", "bandit-l1-mace", "bandit-l1-archer", "player-dragonborn"];
