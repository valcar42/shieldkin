//! (r890, `SK_SERVER_THEFT`) The server judges a theft: a player's take of an owned reference that the server granted
//! (arbitration's `taken`, class `take`) runs `Actor::StealAlarm` (docs/re/CRIME.md 2; sk-sim `ai::crime` `steal_alarm`,
//! `faction_owner_actor`, `theft_witnesses`, `steal_warn_throttle`) with the server's own detection levels (detect.rs): the owner
//! actor, the steal warning, the witnesses of the crime's faction, the bounty on the thief alone (the owner's decision 2026-11-01:
//! crime lands on the thief only), told to every game. A game's own steal alarm and its theft gold are refused (main.rs: the bounty
//! report's non-violent gold is the server's while this is on; the client blocks its engine's StealAlarm, `BlockStealAlarm`).
//!
//! Exactly once: a reference's take is granted once (arbitration), and the judge remembers (character, reference).
//! (r893, `SK_CONTAINER_THEFT`) A granted take of items out of a container (arbitration's `cont`, ItemTake::Bases) is judged the same
//! way: the container's owner, the items' value x count; each grant once.
//! Not judged here (counted): a body's items, a stack's own owner inside a container (not exported), an NPC owner that
//! is not unique, a player-owned or player-faction-owned thing (the player's factions are its game's state).
use std::collections::{BTreeMap, BTreeSet};

use sk_papyrus::model::Model;
use sk_sim::ai::crime::{self as rules, CrimeType, StealIn, StealOut, TheftWitness};

use crate::crime::CrimeData;

/// `SK_SERVER_THEFT` (r890, 2026-12-20; default ON, `=0` off: a take is not judged and the game's own theft gold is taken as
/// before): the server judges a take of an owned reference and keeps the theft's bounty.
pub fn on() -> bool {
    std::env::var("SK_SERVER_THEFT").map_or(true, |v| v != "0")
}

/// (r893) `SK_CONTAINER_THEFT` (2026-12-20; default ON, `=0` off: a container's items are not judged, as r890): items taken out of an
/// owned container are a theft judged by the server like a placed reference's.
pub fn container_on() -> bool {
    std::env::var("SK_CONTAINER_THEFT").map_or(true, |v| v != "0")
}

/// (r950) `SK_OWN_CONTAINER_THEFT` (2026-12-22; default ON, `=0` off: only a shared `cont` grant's items are judged, as r893): items out of the
/// thief's own copy of an owned container (`ownc`, PersonalLoot) are judged the same. Needs SK_CONTAINER_THEFT.
pub fn own_container_on() -> bool {
    container_on() && std::env::var("SK_OWN_CONTAINER_THEFT").map_or(true, |v| v != "0")
}

/// The player's record and the player faction: what they own is not stolen.
pub const PLAYER_NPC: u32 = 0x7;
pub const PLAYER_FACTION: u32 = 0xDB1;

/// What the server decided about one take.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// not owned, or owned by the player: no theft
    NotStolen,
    /// not judged (why): counted
    Unjudged(String),
    /// owned but no owner actor (or nobody saw it): the value is the faction's unreported theft, no bounty
    Unseen { owner: u32, value: i32 },
    /// the owner saw it and warns the thief: no crime (iStealWarnings 2, once a game hour)
    Warned { owner_actor: u32 },
    /// a crime: the faction's gold on the thief, the witnesses that saw it
    Crime { faction: u32, gold: u32, owner_actor: Option<u32>, witnesses: Vec<u32>, value: i32 },
}

impl Verdict {
    /// The wire's line for every game (`crime theft <thief> <ref> <verdict> ...`): one result on every screen.
    pub fn line(&self, thief: u16, reference: u32) -> String {
        match self {
            Verdict::NotStolen => format!("theft {thief} {reference:08X} none"),
            Verdict::Unjudged(_) => format!("theft {thief} {reference:08X} unjudged"),
            Verdict::Unseen { owner, value } => format!("theft {thief} {reference:08X} unseen {owner:08X} {value}"),
            Verdict::Warned { owner_actor } => format!("theft {thief} {reference:08X} warned {owner_actor:08X}"),
            Verdict::Crime { faction, gold, owner_actor, witnesses, .. } => {
                let w: Vec<String> = owner_actor.iter().chain(witnesses.iter()).map(|w| format!("{w:08X}")).collect();
                format!("theft {thief} {reference:08X} crime {faction:08X} {gold} {}", if w.is_empty() { "-".into() } else { w.join(",") })
            }
        }
    }
}

/// The per-character state StealAlarm reads (the player's warnings +0xCC0, the +0xE0 bit 15 / +0x110 stamp) and what was judged.
#[derive(Default)]
pub struct Judge {
    warnings: BTreeMap<u32, i32>,
    throttle: BTreeMap<u32, (bool, i64)>,
    judged: BTreeSet<(u32, u64)>,
    pub crimes: u64,
    pub warned: u64,
    pub unseen: u64,
    pub unjudged: u64,
}

/// The server's view of one take.
pub struct Take<'a> {
    /// the thief's character scope and connection
    pub ch: u32,
    pub conn: u16,
    pub reference: u32,
    /// the thief's space (its interior cell)
    pub space: u32,
    /// whole game hours since the start (the warning's throttle)
    pub hour: i64,
    /// (r893, SK_CONTAINER_THEFT) an item taken out of the container `reference`: (its base, how many); None: the reference itself
    pub item: Option<(u32, i32)>,
    /// (r893) the grant's own key for exactly-once (a container's take: the arbitration key; 0: the reference's)
    pub once: u64,
    /// the actors the server places in the thief's room (the high process list's stand-in: the loaded actors there)
    pub room_actors: &'a [u32],
    /// `RequestDetectionLevel(actor, thief, 3)` as the server judged it (detect.rs); None: not judged
    pub level: &'a dyn Fn(u32) -> Option<i32>,
}

/// The owner form of a reference (0x1402B7DE0): its XOWN, else its cell's.
pub fn owner_of(m: &Model, reference: u32) -> u32 {
    m.world.owners.get(&reference).copied().or_else(|| m.world.refs.get(&reference).and_then(|r| m.world.owners.get(&r.cell)).copied()).unwrap_or(0)
}

/// The placed actor of an NPC record (a unique NPC has one): the first ACHR with that base.
fn actor_of(m: &Model, base: u32, prefer_cell: u32) -> Option<u32> {
    let mut any = None;
    for (&r, x) in m.world.refs.iter().filter(|(_, x)| x.base == base) {
        if x.cell == prefer_cell {
            return Some(r);
        }
        any.get_or_insert(r);
    }
    any
}

fn in_faction(m: &Model, base: u32, faction: u32) -> Option<i32> {
    m.world.npc_factions.get(&base).and_then(|v| v.iter().find(|(f, _)| *f == faction).map(|(_, r)| *r))
}

/// The owner actor (CRIME.md 2): a unique NPC owner's actor; a faction's first unique member (record order: the form id order of the
/// export stands in for the data handler's array) whose actor is in it (rank >= 0).
pub fn owner_actor(m: &Model, owner: u32, cell: u32) -> Option<u32> {
    if let Some(n) = m.world.npcs.get(&owner) {
        return if n.flags & 0x20 != 0 { actor_of(m, owner, cell) } else { None };
    }
    let members: Vec<(u32, bool, bool, Option<(u32, bool)>)> = m
        .world
        .npcs
        .iter()
        .filter_map(|(&b, n)| {
            let rank = in_faction(m, b, owner)?;
            let unique = n.flags & 0x20 != 0;
            Some((b, unique, true, if unique { actor_of(m, b, cell).map(|a| (a, rank >= 0)) } else { None }))
        })
        .collect();
    rules::faction_owner_actor(&members)
}

impl Judge {
    /// StealAlarm for one granted take. Exactly once per (character, reference).
    pub fn judge(&mut self, t: &Take, m: &Model, data: &CrimeData) -> Verdict {
        if !self.judged.insert((t.ch, if t.once != 0 { t.once } else { t.reference as u64 })) {
            return Verdict::Unjudged("judged already (a resend)".into());
        }
        let v = self.decide(t, m, data);
        match &v {
            Verdict::Crime { .. } => self.crimes += 1,
            Verdict::Warned { .. } => self.warned += 1,
            Verdict::Unseen { .. } => self.unseen += 1,
            Verdict::Unjudged(_) => self.unjudged += 1,
            Verdict::NotStolen => {}
        }
        v
    }

    fn decide(&mut self, t: &Take, m: &Model, data: &CrimeData) -> Verdict {
        let owner = owner_of(m, t.reference);
        if owner == 0 || owner == PLAYER_NPC || owner == PLAYER_FACTION {
            return Verdict::NotStolen;
        }
        let Some(r) = m.world.refs.get(&t.reference) else { return Verdict::Unjudged(format!("{:08X} is not a placed reference the server knows", t.reference)) };
        if t.item.is_some() && m.world.types.get(&r.base).is_some_and(|ty| ty == "NPC_") {
            return Verdict::Unjudged("a body's items (an actor's inventory: the stack's own owner is not ported)".into());
        }
        if t.item.is_none() && m.world.types.get(&r.base).is_some_and(|ty| ty == "NPC_") {
            return Verdict::Unjudged("a horse (an NPC taken): iCrimeGoldStealHorse, not ported".into());
        }
        // the value: GetGoldValue x count (1 a reference; a container's take its count), 0 -> the total -> 1 (crime.rs steal_value);
        // the owner of a container's item is the container's (0x1409D17A0 passes the stack's own XOWN when it has one: not exported)
        let (vbase, count) = t.item.unwrap_or((r.base, 1));
        let value = m.world.values.get(&vbase).copied().unwrap_or(0).max(0).saturating_mul(count.max(1));
        let value = if value == 0 { 1 } else { value };
        let Some(oa) = owner_actor(m, owner, r.cell) else {
            return Verdict::Unseen { owner, value };
        };
        // the crime's faction: the owner actor's crime faction (0x1405E2CE0 on it)
        let obase = m.world.refs.get(&oa).map_or(0, |x| x.base);
        let faction = m.world.npcs.get(&obase).map_or(0, |n| n.crime_faction);
        let owner_level = (t.level)(oa);
        let owner_detects = owner_level.is_some_and(|l| l > 0);
        // the witness list: the room's other actors, each with its crime faction, group, guard flag, its detection of the thief
        let ws: Vec<TheftWitness> = t
            .room_actors
            .iter()
            .filter(|&&a| a != oa && a != t.reference)
            .filter_map(|&a| {
                let b = m.world.refs.get(&a)?.base;
                let n = m.world.npcs.get(&b)?;
                let cf = n.crime_faction;
                Some(TheftWitness {
                    actor: a,
                    crime_faction: cf,
                    group: data.group(cf),
                    guard: cf != 0 && data.guard_faction != 0 && in_faction(m, b, data.guard_faction).is_some_and(|r| r >= 0),
                    steal_mult: data.steal_mult(cf).unwrap_or(0.0),
                    detects: (t.level)(a).is_some_and(|l| l > 0),
                })
            })
            .collect();
        let (witness_saw, wfaction, listed) = rules::theft_witnesses(faction, &ws);
        let (bit, stamp) = self.throttle.get(&t.ch).copied().unwrap_or((false, 0));
        let warnings = self.warnings.get(&t.ch).copied().unwrap_or(0);
        // the throttle is read only on the warning's path (the owner saw it, idle, the warning allowed)
        let would_warn = owner_detects && warnings < rules::Settings::ENGINE.steal_warnings;
        let (may_warn, new_throttle) = if would_warn { rules::steal_warn_throttle(bit, stamp, t.hour) } else { (false, (bit, stamp)) };
        let out = rules::steal_alarm(
            &StealIn {
                thief_is_player: true,
                player_crime_enabled: true,
                victim_actor_ignores: false,
                owner_found: true,
                owner_detects,
                other_witness_reports: witness_saw,
                owner_process_ready: true,
                thief_not_in_scene: true,
                allow_warning: true,
                warnings_given: warnings,
                stolen_is_horse: false,
                warned_this_stretch: !may_warn,
            },
            &rules::Settings::ENGINE,
        );
        if would_warn {
            self.throttle.insert(t.ch, new_throttle);
        }
        match out {
            StealOut::Warn => {
                self.warnings.insert(t.ch, warnings + 1);
                Verdict::Warned { owner_actor: oa }
            }
            StealOut::Crime => {
                let faction = if owner_detects { faction } else { wfaction };
                let Some(mult) = data.steal_mult(faction) else {
                    return Verdict::Unjudged(format!("crime faction {faction:08X}'s steal multiplier (crime.txt steal=)"));
                };
                let fc = rules::FactionCrime { flags: 0, arrest: true, attack_on_sight: false, murder: 0, assault: 0, trespass: 0, pickpocket: 0, unknown: 0, steal_mult: mult, escape: 0, werewolf: 0 };
                let gold = fc.bounty(CrimeType::Steal, value as u32);
                let witnesses: Vec<u32> = listed.into_iter().filter(|a| ws.iter().any(|w| w.actor == *a && w.detects)).collect();
                Verdict::Crime { faction, gold, owner_actor: owner_detects.then_some(oa), witnesses, value }
            }
            StealOut::UnseenTheft => Verdict::Unseen { owner, value },
            StealOut::Nothing | StealOut::VictimComments => Verdict::NotStolen,
        }
    }

    /// A character's warnings so far (tests, the log).
    pub fn warnings(&self, ch: u32) -> i32 {
        self.warnings.get(&ch).copied().unwrap_or(0)
    }
}

/// The thief's bounty fact after a theft's gold: non-violent gold added, violent gold and the player-enemy bit as they stood (a
/// theft never makes the faction the player's enemy).
pub fn after_theft(standing: i32, gold: u32) -> i32 {
    let (nv, v, enemy) = crate::crime::unpack(standing);
    crate::crime::pack(nv.saturating_add(gold), v, enemy)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRADER: u32 = 0x0001_33C9;
    const LUCAN: u32 = 0x0001_3487;
    const CAMILLA: u32 = 0x0001_3488;
    const DAGGER: u32 = 0x0005_ABE7;
    const WHITERUN: u32 = 0x0002_67EA;

    #[test]
    fn after_theft_adds_non_violent_gold_only() {
        let s = crate::crime::pack(3, 40, true);
        assert_eq!(crate::crime::unpack(after_theft(s, 5)), (8, 40, true));
        assert_eq!(crate::crime::unpack(after_theft(0, 5)), (5, 0, false));
    }

    /// (r890) On the real data: Riverwood Trader's Iron Dagger (CRIME.md 2). Lucan is the owner actor (faction 0005A665's first
    /// unique member); seen by him the first take is a warning, the next in the same game hour a crime with Whiterun for
    /// int(10 x 0.5) = 5 gold; unseen (he does not detect the thief, nor Camilla) it is the faction's unreported theft, no bounty.
    #[test]
    fn a_take_in_riverwood_trader_seen_by_lucan_and_unseen_on_the_real_data() {
        let Some(st) = std::env::var("SK_CATALOG").ok().and_then(|d| crate::story::Story::load(std::path::Path::new(&d)).ok()) else {
            crate::proofinputs::not_checked("no story data (world.txt) for Riverwood Trader");
            return;
        };
        let m = st.model();
        let data = CrimeData::installed();
        assert_eq!(owner_of(m, DAGGER), 0x5A665);
        assert_eq!(owner_actor(m, 0x5A665, TRADER), Some(LUCAN));
        assert_eq!(data.steal_mult(WHITERUN), Some(0.5));
        let room = [LUCAN, CAMILLA];
        let seen = |a: u32| Some(if a == LUCAN { 30 } else { -10 });
        let unseen = |_: u32| Some(-17);
        let mut j = Judge::default();
        let t1 = Take { ch: 7, conn: 1, reference: DAGGER, space: TRADER, hour: 100, item: None, once: 0, room_actors: &room, level: &seen };
        assert_eq!(j.judge(&t1, m, &data), Verdict::Warned { owner_actor: LUCAN });
        assert_eq!(j.judge(&t1, m, &data), Verdict::Unjudged("judged already (a resend)".into()), "exactly once");
        let t2 = Take { reference: 0x0005_ABE8, ..t1 };
        match j.judge(&t2, m, &data) {
            Verdict::Crime { faction, gold, owner_actor, .. } => {
                let v = m.world.values.get(&m.world.refs[&0x0005_ABE8].base).copied().unwrap_or(0);
                assert_eq!((faction, gold, owner_actor), (WHITERUN, (v as f32 * 0.5) as u32, Some(LUCAN)), "the iron sword's value {v}");
            }
            v => panic!("the second take in the hour, seen: a crime: {v:?}"),
        }
        // another character, unseen by everyone: no bounty
        let t3 = Take { ch: 8, conn: 2, reference: 0x0005_BFFD, level: &unseen, ..t1 };
        assert!(matches!(j.judge(&t3, m, &data), Verdict::Unseen { owner: 0x5A665, .. }));
        assert_eq!((j.crimes, j.warned, j.unseen), (1, 1, 1));
        // (r893, SK_CONTAINER_THEFT) items out of the shop's container 0005A364 (its owner the shop's, as its cell's): by grant, the
        // value x count; Lucan sees: a warning for a fresh character, then a crime; the same grant again is a resend; a body's items not judged
        let chest = 0x0005_A364;
        let dagger_base = m.world.refs[&DAGGER].base;
        let dv = m.world.values.get(&dagger_base).copied().unwrap_or(0);
        println!("chest {chest:08X}: owner {:08X}, dagger base {dagger_base:08X} value {dv}", owner_of(m, chest));
        let owner = owner_of(m, chest);
        let oa = owner_actor(m, owner, TRADER).expect("the container's owner has an actor in the shop");
        println!("chest owner {owner:08X}: its owner actor {oa:08X}");
        let sees = move |a: u32| Some(if a == oa { 30 } else { -10 });
        let c1 = Take { ch: 9, conn: 3, reference: chest, item: Some((dagger_base, 2)), once: 11, level: &sees, ..t1 };
        assert_eq!(j.judge(&c1, m, &data), Verdict::Warned { owner_actor: oa });
        let c2 = Take { once: 12, ..c1 };
        match j.judge(&c2, m, &data) {
            Verdict::Crime { faction, gold, value, .. } => assert_eq!((faction, gold, value), (WHITERUN, ((2 * dv) as f32 * 0.5) as u32, 2 * dv)),
            v => panic!("the second container take in the hour, seen: a crime: {v:?}"),
        }
        assert_eq!(j.judge(&c2, m, &data), Verdict::Unjudged("judged already (a resend)".into()), "a grant once");
        let body = Take { reference: LUCAN, once: 13, ..c1 };
        assert!(matches!(j.judge(&body, m, &data), Verdict::Unjudged(w) if w.contains("body")));
        // a thing the player owns, or nobody: not stolen
        let crime_line = Verdict::Crime { faction: WHITERUN, gold: 5, owner_actor: Some(LUCAN), witnesses: vec![CAMILLA], value: 10 }.line(1, DAGGER);
        assert_eq!(crime_line, "theft 1 0005ABE7 crime 000267EA 5 00013487,00013488");
    }
}
