//! (r894, 2026-12-20) The pickpocket is the server's (`SK_SERVER_PICKPOCKET`, default on, `=0` off; docs/re/CRIME.md 3a). A game asks
//! (`shieldkin.coop pickpocket <target> <item base> <count> #<id>`, its engine's own roll blocked: ShieldKin.ini `BlockPickpocketRoll`);
//! the server works out `PlayerCharacter::AttemptPickpocket` (0x1406D58A0): the chance by `AIFormulas::ComputePickpocketSuccess`
//! (0x1403CCD90, sk_sim `pickpocket_chance`) on its own inputs (the thief's reported Pickpocket and perks, the target's Pickpocket from
//! its record or auto-calc, the stack's value and weight, the server's detection of the thief), the perk entry point 0x38 on the thief's
//! perks, then the roll `[0, 100)` on the server's seeded stream. Stolen (`roll < chance`): the item is the thief's. Caught: the
//! pickpocket crime (0x1405E67B0) with the victim's crime faction, its pickpocket gold on the thief's own bounty. The verdict goes to
//! every game (`crime pickpocket ...`): one result on every screen; a game's own result (its bounty) is refused (crime.rs evidence).
//!
//! Exactly once per (character, the attempt's id). Not judged (counted, named): a target that is not a placed NPC the server knows, one
//! in another space or out of reach, a thief whose skill the game has not reported, an item with no weight in the export (keys), a
//! target whose Pickpocket the server cannot work out, a pair the server's detection has not judged.
use std::collections::{BTreeMap, BTreeSet};

use sk_sim::ai::crime::{self as rules, PickpocketIn, PickpocketSettings};

/// The data: server-rs/data/pickpocket.txt (tools/re/pickpocket_export.py from combat.json).
pub const DATA: &str = include_str!("../data/pickpocket.txt");

/// (r894) `SK_SERVER_PICKPOCKET` (2026-12-20; default ON, `=0` off: a game's pickpocket request is ignored, the old rule).
pub fn on() -> bool {
    std::env::var("SK_SERVER_PICKPOCKET").map_or(true, |v| v != "0")
}

/// (r896) `SK_PICKPOCKET_HOSTILE` (2026-12-20; default ON, `=0` off): a caught pickpocket's victim that takes the crime and is not
/// a guard fights the thief alone (0x1405E67B0: `+0x1FC |= 0x800` when the victim's +0xE0 bit 30, the guard bit, is clear).
pub fn hostile_on() -> bool {
    std::env::var("SK_PICKPOCKET_HOSTILE").map_or(true, |v| v != "0")
}

/// (r896) `SK_PICKPOCKET_HOLDS` (2026-12-20; default ON, `=0` off): a take is judged only when the server's inventory says the
/// target holds the item (inventories.rs: its starting items less what the party took out of it; a leveled entry: the game's roll, named).
pub fn holds_on() -> bool {
    std::env::var("SK_PICKPOCKET_HOLDS").map_or(true, |v| v != "0")
}

/// (r896) `SK_PICKPOCKET_GIVE` (2026-12-20; default ON, `=0` off: a give is refused, r894's rule): a reverse pickpocket (the container
/// menu's give in pickpocket mode, AttemptPickpocket's fifth argument false) is judged by the same AttemptPickpocket.
pub fn give_on() -> bool {
    std::env::var("SK_PICKPOCKET_GIVE").map_or(true, |v| v != "0")
}

/// Pickpocket is actor value 0xD.
pub const AV_PICKPOCKET: u8 = 0xD;
/// The farthest the thief may stand from the target (not an engine rule: an abuse bound; the engine's activation reach is far shorter).
pub const REACH: f32 = 400.0;

/// One entry point 0x38 effect: (perk, priority, function, data, conditions (func, op, value, p1, or)).
#[derive(Clone, Debug, PartialEq)]
pub struct Effect {
    pub perk: u32,
    pub priority: u8,
    pub function: u8,
    pub data: Vec<f32>,
    pub conds: Vec<(u16, u8, f32, u32, bool)>,
}

#[derive(Clone, Debug)]
pub struct Data {
    pub settings: PickpocketSettings,
    pub weights: BTreeMap<u32, f32>,
    pub effects: Vec<Effect>,
}

impl Data {
    pub fn parse(text: &str) -> Data {
        let mut s = PickpocketSettings::SKYRIM;
        let (mut weights, mut effects) = (BTreeMap::new(), Vec::new());
        let hex = |x: &str| u32::from_str_radix(x, 16).ok();
        for l in text.lines() {
            let w: Vec<&str> = l.split_whitespace().collect();
            match (w.first().copied(), w.len()) {
                (Some("GS"), 3) => {
                    let Ok(v) = w[2].parse::<f32>() else { continue };
                    match w[1] {
                        "fPickPocketActorSkillBase" => s.actor_skill_base = v,
                        "fPickPocketActorSkillMult" => s.actor_skill_mult = v,
                        "fPickPocketTargetSkillBase" => s.target_skill_base = v,
                        "fPickPocketTargetSkillMult" => s.target_skill_mult = v,
                        "fPickPocketAmountBase" => s.amount_base = v,
                        "fPickPocketAmountMult" => s.amount_mult = v,
                        "fPickPocketWeightBase" => s.weight_base = v,
                        "fPickPocketWeightMult" => s.weight_mult = v,
                        "fPickPocketDetected" => s.detected = v,
                        "fPickPocketMinChance" => s.min_chance = v,
                        "fPickPocketMaxChance" => s.max_chance = v,
                        _ => {}
                    }
                }
                (Some("W"), 3) => {
                    if let (Some(b), Ok(v)) = (hex(w[1]), w[2].parse()) {
                        weights.insert(b, v);
                    }
                }
                (Some("PE"), 6) => {
                    let conds = if w[5] == "-" {
                        Vec::new()
                    } else {
                        w[5].split(';')
                            .filter_map(|c| {
                                let f: Vec<&str> = c.split(':').collect();
                                Some((f.first()?.parse().ok()?, f.get(1)?.parse().ok()?, f.get(2)?.parse().ok()?, hex(f.get(3)?)?, *f.get(5)? == "1"))
                            })
                            .collect()
                    };
                    if let (Some(perk), Ok(priority), Ok(function)) = (hex(w[1]), w[2].parse(), w[3].parse()) {
                        effects.push(Effect { perk, priority, function, data: w[4].split(',').filter_map(|x| x.parse().ok()).collect(), conds });
                    }
                }
                _ => {}
            }
        }
        Data { settings: s, weights, effects }
    }

    pub fn installed() -> Data {
        Data::parse(DATA)
    }

    /// The perk entry point 0x38 (ModPickpocketChance) on `value` for a thief with `perks` taking `item` from `target_base`, in
    /// priority order. Conditions ported: HasPerk (448, the thief's perks), GetIsID (72: the PRKC tab is not exported; true when p1 is
    /// the item or the target, whose form types differ). An effect with another condition, or a function not ported, is left out and
    /// named in `notes`. The perk owner's actor values a function reads (fortify effects: AV 103, 142) are its game's state: taken as 0, named.
    pub fn perk_entry(&self, value: f32, perks: &[u32], item: u32, target_base: u32, notes: &mut Vec<String>) -> f32 {
        let mut fx: Vec<&Effect> = self.effects.iter().filter(|e| perks.contains(&e.perk)).collect();
        fx.sort_by_key(|e| e.priority);
        let mut v = value;
        for e in fx {
            let mut groups: Vec<bool> = Vec::new();
            let mut or_open = false;
            let mut unported = None;
            for &(func, op, cv, p1, or) in &e.conds {
                let lhs = match func {
                    448 => perks.contains(&p1) as i32 as f32,
                    72 => (p1 == item || p1 == target_base) as i32 as f32,
                    _ => {
                        unported = Some(func);
                        break;
                    }
                };
                let r = match op {
                    0 => lhs == cv,
                    1 => lhs != cv,
                    2 => lhs > cv,
                    3 => lhs >= cv,
                    4 => lhs < cv,
                    _ => lhs <= cv,
                };
                if or_open {
                    *groups.last_mut().unwrap() |= r;
                } else {
                    groups.push(r);
                }
                or_open = or;
            }
            if let Some(f) = unported {
                notes.push(format!("perk {:08X}'s effect left out (condition function {f} not ported)", e.perk));
                continue;
            }
            if !groups.iter().all(|g| *g) {
                continue;
            }
            if matches!(e.function, 5 | 12 | 13 | 14) {
                notes.push(format!("perk {:08X}: the thief's actor value {} taken as 0 (its fortify effects are its game's)", e.perk, e.data.first().copied().unwrap_or(0.0)));
            }
            match rules::entry_point_apply(v, e.function, &e.data, &|_| 0.0) {
                Some(n) => v = n,
                None => notes.push(format!("perk {:08X}'s effect left out (function {} not ported)", e.perk, e.function)),
            }
        }
        v
    }
}

/// A game's request: `<target ref> <item base> <count> #<id> [give]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Attempt {
    pub target: u32,
    pub item: u32,
    pub count: i32,
    pub id: u32,
    /// (r896) a reverse pickpocket: the thief puts the item into the target (AttemptPickpocket's `fromContainer` false)
    pub give: bool,
}

pub fn parse_attempt(payload: &str) -> Option<Attempt> {
    let t: Vec<&str> = payload.split_whitespace().collect();
    let (t, give) = match t[..] {
        [a, b, c, d] => ([a, b, c, d], false),
        [a, b, c, d, "give"] => ([a, b, c, d], true),
        _ => return None,
    };
    let [target, item, count, id] = t;
    Some(Attempt {
        give,
        target: u32::from_str_radix(target, 16).ok().filter(|&v| v != 0)?,
        item: u32::from_str_radix(item, 16).ok().filter(|&v| v != 0)?,
        count: count.parse().ok().filter(|&c| c > 0)?,
        id: id.strip_prefix('#')?.parse().ok()?,
    })
}

/// What the server knows for one attempt (main.rs gathers it).
#[derive(Clone)]
pub struct Inputs<'a> {
    /// the thief's character scope (exactly once is per character)
    pub ch: u32,
    pub thief_skill: Option<f32>,
    pub perks: &'a [u32],
    /// the target's base NPC (0: not a placed NPC the server knows)
    pub target_base: u32,
    pub target_skill: Result<f32, String>,
    /// the target's crime faction (0: none)
    pub crime_faction: u32,
    /// the item's GetGoldValue (world.txt V; none: 0)
    pub item_value: i32,
    /// `RequestDetectionLevel(target, thief, 3)` as the server judged it; None: not judged
    pub level: Option<i32>,
    /// the thief's and the target's places: Err why not in reach
    pub reach: Result<(), String>,
    /// (r896) a take: whether the server's inventory has the item in the target (Err why not; Ok for a give or with the check off)
    pub holds: Result<(), String>,
    /// (r896) the target is a guard (crime.rs `is_guard`: +0xE0 bit 30)
    pub victim_guard: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    Unjudged(String),
    Stolen { chance: i32, roll: i32 },
    /// (r896) a give the target did not notice: the item is the target's
    Given { chance: i32, roll: i32 },
    /// caught: `crime` the faction and its gold (None: no crime: the faction ignores it or tracks none); `hostile`: the victim fights
    /// the thief (the crime taken and the victim no guard: 0x1405E67B0's `+0x1FC |= 0x800`)
    Caught { chance: i32, roll: i32, crime: Option<(u32, u32)>, hostile: bool },
}

impl Verdict {
    /// The wire's line for every game: `pickpocket <thief> <target> <item>:<n> stolen|given|caught|unjudged ...` (`hostile` last when
    /// the victim fights the thief).
    pub fn line(&self, thief: u16, a: &Attempt) -> String {
        let head = format!("pickpocket {thief} {:08X} {:08X}:{}", a.target, a.item, a.count);
        match self {
            Verdict::Unjudged(_) => format!("{head} unjudged"),
            Verdict::Stolen { chance, roll } => format!("{head} stolen {chance} {roll}"),
            Verdict::Given { chance, roll } => format!("{head} given {chance} {roll}"),
            Verdict::Caught { chance, roll, crime: Some((f, g)), hostile } => format!("{head} caught {chance} {roll} crime {f:08X} {g}{}", if *hostile { " hostile" } else { "" }),
            Verdict::Caught { chance, roll, crime: None, .. } => format!("{head} caught {chance} {roll} none"),
        }
    }
}

#[derive(Default)]
pub struct Judge {
    seen: BTreeSet<(u32, u32)>,
    /// (r896) (character, target, item): how many the thief pickpocketed from that target and still has not given back. A give of
    /// them is valued as the target's own (0x1401E9C20: an entry whose owner is the target counts its value; any other gives 1).
    owned_by: BTreeMap<(u32, u32, u32), i32>,
    pub given: u64,
    /// (r896) hostile victims the server could not take into a fight (story-held or region-sim)
    pub hostile_unfought: u64,
    pub stolen: u64,
    pub caught: u64,
    pub unjudged: u64,
}

impl Judge {
    /// One attempt. `roll`: the server's seeded `[0, 100)`, drawn only once the attempt is judged. `notes`: what was left out (perks).
    pub fn judge(&mut self, a: &Attempt, i: &Inputs, data: &Data, crime: &crate::crime::CrimeData, roll: &mut dyn FnMut() -> i32, notes: &mut Vec<String>) -> Verdict {
        if !self.seen.insert((i.ch, a.id)) {
            return Verdict::Unjudged("judged already (a resend)".into());
        }
        let v = self.decide(a, i, data, crime, roll, notes);
        match &v {
            Verdict::Unjudged(_) => self.unjudged += 1,
            Verdict::Stolen { .. } => {
                self.stolen += 1;
                *self.owned_by.entry((i.ch, a.target, a.item)).or_insert(0) += a.count;
            }
            Verdict::Given { .. } => {
                self.given += 1;
                if let Some(n) = self.owned_by.get_mut(&(i.ch, a.target, a.item)) {
                    *n = (*n - a.count).max(0);
                }
            }
            Verdict::Caught { .. } => self.caught += 1,
        }
        v
    }

    fn decide(&mut self, a: &Attempt, i: &Inputs, data: &Data, crime: &crate::crime::CrimeData, roll: &mut dyn FnMut() -> i32, notes: &mut Vec<String>) -> Verdict {
        if i.target_base == 0 {
            return Verdict::Unjudged(format!("{:08X} is not a placed NPC the server knows", a.target));
        }
        if let Err(why) = &i.reach {
            return Verdict::Unjudged(why.clone());
        }
        if a.give && !give_on() {
            return Verdict::Unjudged("a give (SK_PICKPOCKET_GIVE=0)".into());
        }
        if let Err(why) = &i.holds {
            return Verdict::Unjudged(why.clone());
        }
        let Some(thief_skill) = i.thief_skill else { return Verdict::Unjudged("the thief's Pickpocket (its game hasn't sent pstate s=)".into()) };
        let target_skill = match &i.target_skill {
            Ok(s) => *s,
            Err(e) => return Verdict::Unjudged(format!("the target's Pickpocket: {e}")),
        };
        let Some(&w) = data.weights.get(&a.item) else { return Verdict::Unjudged(format!("{:08X}'s weight (not in pickpocket.txt: a key?)", a.item)) };
        let Some(level) = i.level else { return Verdict::Unjudged(format!("{:08X}'s detection of the thief (the server has not judged the pair)", a.target)) };
        // 0x1401E9C20: the stack's value, at least 1; GetWeight x count
        let value = self.value_of(a, i);
        let inp = PickpocketIn { thief_skill, target_skill, value, weight: w * a.count as f32, detected: level > 0 };
        let chance = rules::pickpocket_chance(&inp, &data.settings, |c| data.perk_entry(c, i.perks, a.item, i.target_base, notes));
        let r = roll();
        if !rules::pickpocket_caught(chance, r) {
            return if a.give { Verdict::Given { chance, roll: r } } else { Verdict::Stolen { chance, roll: r } };
        }
        // caught: the pickpocket crime (0x1405E67B0): the thief is a player with crime on; the faction may ignore it
        let gold = crime.pickpocket_gold(i.crime_faction);
        let made = rules::pickpocket_alarm(true, gold.is_none(), false, false);
        let hostile = made && hostile_on() && victim_turns_hostile(i.victim_guard);
        Verdict::Caught { chance, roll: r, crime: made.then(|| (i.crime_faction, gold.unwrap_or(0))), hostile }
    }

    /// 0x1401E9C20 (target, entry, count, fromContainer): a take (fromContainer) counts every item at GetGoldValue; a give counts only
    /// the items whose owner is the target (the server's record: what this thief pickpocketed from it); the stack's value at least 1.
    pub fn value_of(&self, a: &Attempt, i: &Inputs) -> u32 {
        let n = if a.give { self.owned_by.get(&(i.ch, a.target, a.item)).copied().unwrap_or(0).min(a.count) } else { a.count };
        (i.item_value.max(0) as i64 * n as i64).clamp(1, u32::MAX as i64) as u32
    }
}

/// (r896) 0x1405E67B0, after the crime is taken: a victim whose +0xE0 bit 30 (a guard) is clear gets `+0x1FC |= 0x800` (hostile to
/// the player: it attacks the thief); a guard does not (its faction's guards answer the crime: the alarm, not this bit).
pub fn victim_turns_hostile(victim_guard: bool) -> bool {
    !victim_guard
}

/// The judged inputs, for the log (a test recomputes the chance from them): `thief <skill> target <skill> value <v> weight <w> detected <0|1>`.
pub fn describe(a: &Attempt, i: &Inputs, data: &Data, judge: &Judge) -> String {
    let value = judge.value_of(a, i);
    let weight = data.weights.get(&a.item).map_or(-1.0, |w| w * a.count as f32);
    format!(
        "thief {} target {} value {value} weight {weight} detected {}",
        i.thief_skill.map_or("?".into(), |s| s.to_string()),
        i.target_skill.as_ref().map_or("?".into(), |s| s.to_string()),
        i.level.map_or("?".into(), |l| ((l > 0) as u8).to_string())
    )
}

/// The thief's bounty fact after the pickpocket's gold: non-violent gold added (iCrimeGoldPickpocket is non-violent).
pub fn after_pickpocket(standing: i32, gold: u32) -> i32 {
    crate::theft::after_theft(standing, gold)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_and_the_chance_with_perks() {
        let d = Data::installed();
        assert_eq!(d.settings, PickpocketSettings::SKYRIM, "pickpocket.txt's settings are Skyrim.esm's");
        assert!(d.weights.len() > 9000 && d.weights.get(&0x0001_397E) == Some(&2.0), "the iron dagger weighs 2");
        let mut notes = Vec::new();
        // Light Fingers rank 1 (000BE124) alone: +20; with rank 2 (00018E6A) too: rank 1's is off (HasPerk 00018E6A == 0), rank 2's +40
        assert_eq!(d.perk_entry(10.0, &[0x000B_E124], 0x1397E, 0x1347A, &mut notes), 30.0);
        assert_eq!(d.perk_entry(10.0, &[0x000B_E124, 0x0001_8E6A], 0x1397E, 0x1347A, &mut notes), 50.0);
        // Cutpurse (00058204): +50 on gold (0000000F) only
        assert_eq!(d.perk_entry(10.0, &[0x0005_8204], 0xF, 0x1347A, &mut notes), 60.0);
        assert_eq!(d.perk_entry(10.0, &[0x0005_8204], 0x1397E, 0x1347A, &mut notes), 10.0);
        assert!(notes.is_empty(), "{notes:?}");
        // Night Thief (GetSleeping) is named, not guessed
        assert_eq!(d.perk_entry(10.0, &[0x0005_8202], 0x1397E, 0x1347A, &mut notes), 10.0);
        assert!(notes.iter().any(|n| n.contains("00058202") && n.contains("49")), "{notes:?}");
    }

    #[test]
    fn the_judge_rolls_once_and_names_what_it_lacks() {
        let d = Data::installed();
        let c = crate::crime::CrimeData::installed();
        let a = parse_attempt("00013487 0001397E 1 #5").unwrap();
        assert_eq!(a, Attempt { target: 0x13487, item: 0x1397E, count: 1, id: 5, give: false });
        assert!(parse_attempt("00013487 0001397E 0 #5").is_none() && parse_attempt("0 0001397E 1 #5").is_none());
        let i = Inputs { ch: 9, thief_skill: Some(15.0), perks: &[], target_base: 0x1347A, target_skill: Ok(15.0), crime_faction: 0x267EA, item_value: 10, level: Some(-20), reach: Ok(()), holds: Ok(()), victim_guard: false };
        let mut j = Judge::default();
        let mut notes = Vec::new();
        // 15 + 20 - 3.75 + 20 - 1 - 8 = 42.25 -> 42: roll 41 stolen, roll 42 caught (Whiterun's 25)
        assert_eq!(j.judge(&a, &i, &d, &c, &mut || 41, &mut notes), Verdict::Stolen { chance: 42, roll: 41 });
        assert_eq!(j.judge(&a, &i, &d, &c, &mut || 0, &mut notes), Verdict::Unjudged("judged already (a resend)".into()));
        let b = Attempt { id: 6, ..a };
        let v = j.judge(&b, &i, &d, &c, &mut || 42, &mut notes);
        assert_eq!(v, Verdict::Caught { chance: 42, roll: 42, crime: Some((0x267EA, 25)), hostile: true });
        assert_eq!(v.line(2, &b), "pickpocket 2 00013487 0001397E:1 caught 42 42 crime 000267EA 25 hostile");
        // seen: -25 (17)
        let seen = Inputs { level: Some(40), ..i.clone() };
        assert!(matches!(j.judge(&Attempt { id: 7, ..a }, &seen, &d, &c, &mut || 99, &mut notes), Verdict::Caught { chance: 17, .. }));
        // not judged, never guessed: no detection, no skill, a key
        let mut never = || -> i32 { panic!("no roll for an unjudged attempt") };
        assert!(matches!(j.judge(&Attempt { id: 8, ..a }, &Inputs { level: None, ..i.clone() }, &d, &c, &mut never, &mut notes), Verdict::Unjudged(w) if w.contains("detection")));
        assert!(matches!(j.judge(&Attempt { id: 9, ..a }, &Inputs { thief_skill: None, ..i.clone() }, &d, &c, &mut never, &mut notes), Verdict::Unjudged(w) if w.contains("Pickpocket")));
        assert!(matches!(j.judge(&Attempt { id: 10, item: 0x00FF_FFFE, ..a }, &i, &d, &c, &mut never, &mut notes), Verdict::Unjudged(w) if w.contains("weight")));
        assert_eq!((j.stolen, j.caught, j.unjudged), (1, 2, 3));
    }

    fn lucan(ch: u32) -> Inputs<'static> {
        Inputs { ch, thief_skill: Some(15.0), perks: &[], target_base: 0x1347A, target_skill: Ok(15.0), crime_faction: 0x267EA, item_value: 10, level: Some(-20), reach: Ok(()), holds: Ok(()), victim_guard: false }
    }

    /// (r896, SK_PICKPOCKET_HOSTILE) 0x1405E67B0: a caught victim that takes the crime turns hostile (+0x1FC |= 0x800) unless it is a
    /// guard (+0xE0 bit 30); a victim whose faction ignores the crime makes none and stays calm.
    #[test]
    fn r896_a_caught_victim_turns_hostile_unless_a_guard() {
        let (d, c) = (Data::installed(), crate::crime::CrimeData::installed());
        let mut j = Judge::default();
        let mut notes = Vec::new();
        let a = parse_attempt("00013487 0001397E 1 #1").unwrap();
        assert!(matches!(j.judge(&a, &lucan(1), &d, &c, &mut || 99, &mut notes), Verdict::Caught { hostile: true, crime: Some(_), .. }));
        let guard = Inputs { victim_guard: true, ..lucan(1) };
        let v = j.judge(&Attempt { id: 2, ..a }, &guard, &d, &c, &mut || 99, &mut notes);
        assert!(matches!(v, Verdict::Caught { hostile: false, crime: Some(_), .. }), "{v:?}");
        assert!(!v.line(1, &a).ends_with("hostile"));
        let none = Inputs { crime_faction: 0, ..lucan(1) };
        assert!(matches!(j.judge(&Attempt { id: 3, ..a }, &none, &d, &c, &mut || 99, &mut notes), Verdict::Caught { hostile: false, crime: None, .. }));
        assert!(victim_turns_hostile(false) && !victim_turns_hostile(true));
    }

    /// (r896, SK_PICKPOCKET_HOLDS) a take the server's inventory says the target does not hold is not judged: no roll, no item.
    #[test]
    fn r896_a_take_of_an_item_the_target_does_not_hold_is_not_judged() {
        let (d, c) = (Data::installed(), crate::crime::CrimeData::installed());
        let mut j = Judge::default();
        let mut notes = Vec::new();
        let a = parse_attempt("00013487 0001397E 1 #1").unwrap();
        let gone = Inputs { holds: Err("00013487 does not hold 0001397E (the server's inventory)".into()), ..lucan(1) };
        let mut never = || -> i32 { panic!("no roll for an item the target does not hold") };
        assert!(matches!(j.judge(&a, &gone, &d, &c, &mut never, &mut notes), Verdict::Unjudged(w) if w.contains("does not hold")));
        assert_eq!((j.stolen, j.caught, j.unjudged), (0, 0, 1));
    }

    /// (r896, SK_PICKPOCKET_GIVE) a reverse pickpocket: the same AttemptPickpocket. 0x1401E9C20 with fromContainer false values only
    /// the target's own items: a give of the thief's own dagger is worth 1 (15 + 20 - 3.75 + 20 - 0.1 - 8 = 43.15 -> 43); a give back of
    /// the dagger it pickpocketed from this target is worth 10 (42, as the take); caught, the same crime and hostility.
    #[test]
    fn r896_a_give_is_judged_by_the_same_rule() {
        let (d, c) = (Data::installed(), crate::crime::CrimeData::installed());
        let mut j = Judge::default();
        let mut notes = Vec::new();
        let g = parse_attempt("00013487 0001397E 1 #1 give").unwrap();
        assert!(g.give && parse_attempt("00013487 0001397E 1 #1 take").is_none());
        let i = lucan(1);
        assert_eq!(j.value_of(&g, &i), 1);
        let v = j.judge(&g, &i, &d, &c, &mut || 0, &mut notes);
        assert_eq!(v, Verdict::Given { chance: 43, roll: 0 });
        assert_eq!(v.line(3, &g), "pickpocket 3 00013487 0001397E:1 given 43 0");
        // stolen from Lucan, then given back: the target's own item, its value counts
        let t = parse_attempt("00013487 0001397E 1 #2").unwrap();
        assert!(matches!(j.judge(&t, &i, &d, &c, &mut || 0, &mut notes), Verdict::Stolen { chance: 42, .. }));
        let back = Attempt { id: 3, ..g };
        assert_eq!(j.value_of(&back, &i), 10);
        assert_eq!(j.value_of(&back, &lucan(2)), 1, "another character's give: not this target's item");
        assert!(matches!(j.judge(&back, &i, &d, &c, &mut || 99, &mut notes), Verdict::Caught { chance: 42, hostile: true, crime: Some((0x267EA, 25)), .. }));
        assert_eq!(j.value_of(&Attempt { id: 4, ..g }, &i), 10, "caught: the item was not given, still the target's own");
        assert!(matches!(j.judge(&Attempt { id: 5, ..g }, &i, &d, &c, &mut || 0, &mut notes), Verdict::Given { chance: 42, .. }));
        assert_eq!(j.value_of(&Attempt { id: 6, ..g }, &i), 1, "given back: none of its own left with the thief");
        assert_eq!((j.stolen, j.given, j.caught), (1, 2, 1));
    }
}
