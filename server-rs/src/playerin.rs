//! A player's own inputs the story listens for that the server does not simulate: a spell its player cast and a skill its
//! player raised (mq-run round 21). Each game reports only its own player's (`shieldkin.player cast <SPEL>`,
//! `shieldkin.player skill <actor value> <new level>`, client Sim.cpp, `[Experimental] PlayerReports`); the server checks it
//! here and its story decides (story.rs `spell_cast` -> OnSpellCast on the player's scripts; `skill_increased` -> the Story
//! Manager's SKIL event). A shout's word is reported as a shout (voice.rs) and becomes OnSpellCast of the word's spell there.
//!
//! Delivery: both are **events** (a one-shot happening of one game's player; the outcome the story makes is ledgered as
//! stages, the server's facts). A lost report is a missed remark or stage that the player's next cast or skill-up makes again;
//! a duplicate is refused by the rate limit (casts) or the level rule (skills).
//!
//! Abuse (a modified client): a cast must name a spell the story's data has (a SPEL), at most one per `CAST_GAP` seconds per
//! player; a skill must be one of the 18 skills (actor values 6..=23), its level 1..=100 and above the last one this player
//! reported for it, at most one per `SKILL_GAP` seconds for that skill (round 22: the gap was per player, so a poll that saw two
//! skills rise, as a training session or a level-up's pick can, had the second refused). What gets through can only do what a real cast or skill-up does in the
//! engine; it never sets a stage directly.

use std::collections::BTreeMap;

pub const NS: &str = "shieldkin.player";

/// The engine's casts are no quicker than this apart (a spell's cast and release; a concentration spell reports its cast once).
pub const CAST_GAP: f64 = 0.25;
/// Skill-ups: one per this per (player, skill) at most (one poll may carry several skills' rises).
pub const SKILL_GAP: f64 = 0.2;
/// Equips, as a sustained rate: a player's bucket gains one per this many seconds (before r947 this was a hard gap between any two,
/// which the engine does not have).
pub const EQUIP_GAP: f64 = 0.1;
/// (r947) Equips the engine makes in one frame: a load, a dressing or a set from a menu sends every piece off and every piece on at once
/// (build 458: 5 on, then 5 off, in every game after every load; 4 of each 5 were refused, so the server's hands kept a cuirass that was
/// off and the story missed the equips). The bucket holds one whole change of clothes: the 32 biped slots, two hands, the ammunition and
/// the shout or power, each off and on.
pub const EQUIP_BURST: f64 = 72.0;

/// (r947) SK_EQUIP_BURST (default on; =0: the hard EQUIP_GAP between two equips, as before). What a modified client gains from fast
/// equips is only the server's work: an equip grants nothing, and a real one can be repeated by hand. So the bound is on the sustained
/// rate (`EQUIP_GAP`) with room for one honest burst (`EQUIP_BURST`), never on the gap inside it.
pub fn equip_burst_on() -> bool {
    std::env::var("SK_EQUIP_BURST").map_or(true, |v| v != "0")
}
/// The skills: actor values OneHanded (6) .. Enchanting (23).
pub const SKILLS: std::ops::RangeInclusive<u32> = 6..=23;

#[derive(Clone, Debug, PartialEq)]
pub enum Report {
    Cast { spell: u32 },
    Skill { skill: u32, level: u32 },
    /// the player put on (`on`) or took off a base object: a shout, a spell, a weapon, an armour (mq-run round 23: MQ104 92 is
    /// MQ104PlayerScript.OnObjectEquipped(UnrelentingForceShout))
    /// (round 270) with the hand the engine put it in (`L`/`R`/`B`/`N`, hands.rs) and, for armour, its biped slots; None: an older
    /// game's report (no hand)
    Equip { form: u32, on: bool, hand: Option<crate::hands::Hand>, slots: u32 },
}

/// The message (`cast <hex SPEL>` / `skill <AV> <level>`), or None for a malformed one.
pub fn parse(name: &str, payload: &str) -> Option<Report> {
    let mut it = payload.split_whitespace();
    match name {
        "cast" => Some(Report::Cast { spell: u32::from_str_radix(it.next()?.trim_start_matches("0x"), 16).ok()? }),
        "skill" => Some(Report::Skill { skill: it.next()?.parse().ok()?, level: it.next()?.parse().ok()? }),
        "equip" => {
            let form = u32::from_str_radix(it.next()?.trim_start_matches("0x"), 16).ok()?;
            let on = it.next()? == "1";
            // (round 270) `<L|R|B|N> [<biped slots hex>]`; a token that is not a hand is malformed
            let hand = match it.next() {
                Some(h) => Some(crate::hands::Hand::parse(h)?),
                None => None,
            };
            let slots = match it.next() {
                Some(v) => u32::from_str_radix(v.trim_start_matches("0x"), 16).ok()?,
                None => 0,
            };
            Some(Report::Equip { form, on, hand, slots })
        }
        _ => None,
    }
}

pub struct PlayerInputs {
    last_cast: BTreeMap<u16, f64>,
    last_skill: BTreeMap<(u16, u32), f64>,
    /// player -> (when its last equip was taken, how many more its bucket held then)
    last_equip: BTreeMap<u16, (f64, f64)>,
    /// (r947) `equip_burst_on`, read once
    pub equip_burst: bool,
    levels: BTreeMap<(u16, u32), u32>,
    pub accepted: u64,
    pub refused: u64,
}

impl Default for PlayerInputs {
    fn default() -> Self {
        PlayerInputs {
            last_cast: BTreeMap::new(),
            last_skill: BTreeMap::new(),
            last_equip: BTreeMap::new(),
            equip_burst: equip_burst_on(),
            levels: BTreeMap::new(),
            accepted: 0,
            refused: 0,
        }
    }
}

impl PlayerInputs {
    /// Checks `player`'s report at server time `now`: Ok(report) to hand to the story, or why it was refused. `is_spell`: whether
    /// a form is a spell the story's data has (for an equip: whether it is a form a player can equip, story.rs `is_equippable`).
    pub fn check(&mut self, player: u16, name: &str, payload: &str, now: f64, is_spell: &dyn Fn(u32) -> bool) -> Result<Report, String> {
        let r = self.check_inner(player, name, payload, now, is_spell);
        if r.is_ok() {
            self.accepted += 1;
        } else {
            self.refused += 1;
        }
        r
    }

    fn check_inner(&mut self, player: u16, name: &str, payload: &str, now: f64, is_spell: &dyn Fn(u32) -> bool) -> Result<Report, String> {
        let rep = parse(name, payload).ok_or_else(|| format!("malformed {name} '{payload}'"))?;
        match rep {
            Report::Cast { spell } => {
                if !is_spell(spell) {
                    return Err(format!("{spell:08X} is not a spell"));
                }
                if self.last_cast.get(&player).is_some_and(|&t| now < t + CAST_GAP) {
                    return Err("too soon after the last cast".into());
                }
                self.last_cast.insert(player, now);
            }
            Report::Equip { form, .. } => {
                if !is_spell(form) {
                    return Err(format!("{form:08X} is not a thing a player equips"));
                }
                let size = if self.equip_burst { EQUIP_BURST } else { 1.0 };
                let have = self.last_equip.get(&player).map_or(size, |&(t, left)| (left + (now - t).max(0.0) / EQUIP_GAP).min(size));
                // (a hair under one: 0.1 s apart is one per EQUIP_GAP whatever the floats say)
                if have < 1.0 - 1e-6 {
                    return Err(if self.equip_burst { "too many equips for a player's hands".into() } else { "too soon after the last equip".into() });
                }
                self.last_equip.insert(player, (now, have - 1.0));
            }
            Report::Skill { skill, level } => {
                if !SKILLS.contains(&skill) || !(1..=100).contains(&level) {
                    return Err(format!("no skill {skill} at {level}"));
                }
                if self.last_skill.get(&(player, skill)).is_some_and(|&t| now < t + SKILL_GAP) {
                    return Err("too soon after the last skill-up".into());
                }
                if self.levels.get(&(player, skill)).is_some_and(|&l| level <= l) {
                    return Err(format!("skill {skill} at {level} is not above {}", self.levels[&(player, skill)]));
                }
                self.last_skill.insert((player, skill), now);
                self.levels.insert((player, skill), level);
            }
        }
        Ok(rep)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spells(f: u32) -> bool {
        f == 0x13E09 || f == 0x12FCD
    }

    #[test]
    fn a_cast_is_a_known_spell_and_rate_limited() {
        let mut p = PlayerInputs::default();
        assert_eq!(p.check(1, "cast", "00012FCD", 1.0, &spells), Ok(Report::Cast { spell: 0x12FCD }));
        assert!(p.check(1, "cast", "00012FCD", 1.1, &spells).is_err(), "a flood: refused");
        assert!(p.check(2, "cast", "00012FCD", 1.1, &spells).is_ok(), "another player's own cast");
        assert!(p.check(1, "cast", "00012FCD", 1.3, &spells).is_ok());
        assert!(p.check(1, "cast", "0002D385", 9.0, &spells).is_err(), "a quest is not a spell");
        assert!(p.check(1, "cast", "zz", 9.0, &spells).is_err(), "malformed");
        assert_eq!((p.accepted, p.refused), (3, 3));
    }

    #[test]
    fn a_skill_up_is_a_skill_whose_level_rose() {
        let mut p = PlayerInputs::default();
        assert!(p.check(1, "skill", "6 16", 1.0, &spells).is_ok(), "One-Handed 16");
        assert!(p.check(1, "skill", "6 16", 2.0, &spells).is_err(), "a duplicate (the same level): refused");
        assert!(p.check(1, "skill", "6 17", 2.1, &spells).is_ok());
        assert!(p.check(1, "skill", "6 18", 2.15, &spells).is_err(), "the same skill too soon after its last");
        assert!(p.check(1, "skill", "7 21", 2.15, &spells).is_ok(), "another skill in the same poll");
        assert!(p.check(1, "skill", "24 5", 9.0, &spells).is_err(), "not a skill (actor value 24 is Health)");
        assert!(p.check(1, "skill", "8 101", 9.0, &spells).is_err(), "above 100");
        assert!(p.check(2, "skill", "6 16", 9.0, &spells).is_ok(), "each player's own levels");
    }

    #[test]
    fn an_equip_is_an_equippable_form_and_rate_limited() {
        let mut p = PlayerInputs { equip_burst: false, ..PlayerInputs::default() }; // (SK_EQUIP_BURST=0: the gap as it was)
        let equippable = |f: u32| f == 0x13E07;
        assert_eq!(p.check(1, "equip", "00013E07 1", 1.0, &equippable), Ok(Report::Equip { form: 0x13E07, on: true, hand: None, slots: 0 }));
        assert!(p.check(1, "equip", "00013E07 0", 1.05, &equippable).is_err(), "a flood: refused");
        assert_eq!(p.check(1, "equip", "00013E07 0", 1.2, &equippable), Ok(Report::Equip { form: 0x13E07, on: false, hand: None, slots: 0 }));
        use crate::hands::Hand;
        assert_eq!(parse("equip", "00013989 1 R"), Some(Report::Equip { form: 0x13989, on: true, hand: Some(Hand::Right), slots: 0 }), "(round 270) the hand");
        assert_eq!(parse("equip", "00012E49 1 N 4"), Some(Report::Equip { form: 0x12E49, on: true, hand: Some(Hand::None), slots: 4 }), "armour's slots");
        assert_eq!(parse("equip", "00013989 1 X"), None, "not a hand: malformed");
        assert!(p.check(1, "equip", "0002610C 1", 9.0, &equippable).is_err(), "a quest is not equipped");
    }

    /// (r947) Build 458's burst after a load: five pieces on in one frame, then the same five off. RED with SK_EQUIP_BURST=0.
    #[test]
    fn r947_a_burst_of_equips_is_all_taken_and_a_flood_is_not() {
        let worn = ["00012E4B", "00012E49", "00012E46", "00012E4D", "00013790"];
        let any = |_: u32| true;
        let burst = |p: &mut PlayerInputs| {
            let on = worn.iter().filter(|f| p.check(1, "equip", &format!("{f} 1"), 5.0, &any).is_ok()).count();
            on + worn.iter().filter(|f| p.check(1, "equip", &format!("{f} 0"), 6.0, &any).is_ok()).count()
        };
        assert_eq!(burst(&mut PlayerInputs { equip_burst: true, ..PlayerInputs::default() }), 10, "every piece, on and off");
        assert_eq!(burst(&mut PlayerInputs { equip_burst: false, ..PlayerInputs::default() }), 2, "the old gap lost four of each five");
        // a modified client's flood: 1000 a second for 10 s gets one bucket and the sustained rate, no more
        let mut p = PlayerInputs { equip_burst: true, ..PlayerInputs::default() };
        let taken = (0..10_000).filter(|k| p.check(1, "equip", "00012E4B 1", *k as f64 * 0.001, &any).is_ok()).count() as f64;
        assert!((EQUIP_BURST..=EQUIP_BURST + 10.0 / EQUIP_GAP + 1.0).contains(&taken), "{taken}");
        assert!(p.check(2, "equip", "00012E4B 1", 9.999, &any).is_ok(), "another player's own bucket");
        // and it is whole again once the player rests a full bucket's time
        assert!((0..72).all(|_| p.check(1, "equip", "00012E4B 1", 10.0 + EQUIP_BURST * EQUIP_GAP, &any).is_ok()));
    }

    #[test]
    fn one_poll_with_several_skills_risen_is_all_accepted() {
        // (round 21's bug: the gap was per player, so the second and third skill of one poll were refused as "too soon")
        let mut p = PlayerInputs::default();
        for (k, sk) in ["8 20", "10 31", "12 15"].iter().enumerate() {
            assert!(p.check(1, "skill", sk, 5.0 + k as f64 * 0.001, &spells).is_ok(), "{sk}");
        }
        assert_eq!((p.accepted, p.refused), (3, 0));
    }
}
