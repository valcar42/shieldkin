//! (r1024, 2026-12-25, class AB step D) The characters a story-event ("radiant") quest creates have a body on every screen.
//!
//! The engine starts a quest that has a story event (QUST ENAM) only through its own Story Manager: a `Quest.Start` of one, and a stage
//! set on one that is not running, is refused (`attempting to start event scoped quest outside of story manager.`, all three games' logs
//! of batch-1225-0458: WE05 00098B52, WE06 0009CABF, WEDL02 000B813F, WEBountyCollectorQST 000F8A80, WERoad02 001027A5). The server's
//! Story Manager is the one that starts them (r886), so such a quest runs on the server alone, its aliases are empty in every game, and
//! r1014's adoption (the actor the game's engine holds in the alias) has nobody to adopt: the server walked characters no player saw.
//!
//! The rule: each character such a quest creates is placed in every game from the server's own kSpawn, under the ONE id the server
//! already names it by everywhere (its story number, FDxxxxxx: `shieldkin.npc server`, the batches, the `enable` fact, r1015b's acts).
//! No second name (a FE NetId beside it) is made, so nothing has to be translated, its drivers do not change, and when it fights the fight
//! runs on that same body (main.rs `radiant_fight`), where `story_foe` would swap it for another. The alias is held
//! (`ShieldKin.ServerHolds`), so a copy a game's own engine has in it (a save's) is put away: one body, the server's, on every screen.
use crate::papyrus::model::Model;
use std::collections::{BTreeMap, BTreeSet};

/// (r1024, 12-25) `SK_RADIANT_BODIES` (default on; 0: off, as before): the characters a story-event quest creates are placed in every game
/// by the server, and the games are told of such a quest's start with `ShieldKin.EventQuest`, not a `Quest.Start` their engine refuses.
pub fn on() -> bool {
    !matches!(std::env::var("SK_RADIANT_BODIES").ok().as_deref().map(str::trim), Some("0" | "off" | "false" | "no")) // (r1024, 12-25)
}

/// (r1033, 12-25) `SK_RADIANT_NAMED_SENT` (default on; 0: off, as before): such a character is in the list a game is told (`shieldkin.npc
/// server`) only from when its body has been sent. Before, its driver's list named it first, and one whose kind waited for a player's level
/// (leveledpick.rs LEVEL_WAIT, 5 s) was a character with nothing to show for as long.
pub fn named_sent_on() -> bool {
    on() && !matches!(std::env::var("SK_RADIANT_NAMED_SENT").ok().as_deref().map(str::trim), Some("0" | "off" | "false" | "no")) // (r1033, 12-25)
}

/// (r1033, 12-25) `SK_EVENT_QUESTS_RETOLD` (default on; 0: off, as before): a game that joins or resumes is told `ShieldKin.EventQuest` of every
/// story-event quest running here, as those in the session were when it started.
pub fn retold_on() -> bool {
    on() && !matches!(std::env::var("SK_EVENT_QUESTS_RETOLD").ok().as_deref().map(str::trim), Some("0" | "off" | "false" | "no")) // (r1033, 12-25)
}

/// (r1124, 12-29) `SK_RADIANT_HELD_ALWAYS` (default on; 0: off, as before): every game is told the server holds the alias of EVERY character a
/// running story-event quest created, from the quest's start, whether it stands or is off, with a body or without. Before, the hold went out
/// with the body only (`Do::Make`), so one the story has off was held by nobody. A game's engine that runs such a quest itself (Quests.cpp
/// RetryStarts sets the server's stage until it starts) fills the alias with a character of its own, enabled, and the stage fragment that puts
/// it off is the server's and not run there. mqrun-0002wv-shippable at be1576b4: CR07 00025250 "Escaped Criminal", whose stage 0 disables its
/// criminal (alias 3): three games had three Bandits in three places on the Whiterun road, and the server's own was off.
pub fn held_always_on() -> bool {
    on() && !matches!(std::env::var("SK_RADIANT_HELD_ALWAYS").ok().as_deref().map(str::trim), Some("0" | "off" | "false" | "no")) // (r1124, 12-29)
}

/// (r1164, 12-30) `SK_RADIANT_JOINS_ITSELF` (default on; 0: off, as before): such a character that joins a fight of the server's (fightjoins.rs)
/// fights in the body every game already has, under its own number, as one whose own fight starts does (main.rs `radiant_fight`). Before, the
/// join made it anew under a NetId and the next look at the cast took the first body out of every game and put the story's character off:
/// WEJS21 000E892E's dog (alias 39) in 7 of the 12 runs of 29-30 Dec that placed it (batch-1230-0619: FD0000BD -> FE000006).
pub fn joins_itself_on() -> bool {
    on() && !matches!(std::env::var("SK_RADIANT_JOINS_ITSELF").ok().as_deref().map(str::trim), Some("0" | "off" | "false" | "no")) // (r1164, 12-30)
}

/// (r1124) The characters whose alias is held with no body sent, by the server's number. One given a body is `Bodies`' from then on, under the
/// same number (`Do::Make` tells its hold again, after its spawn).
#[derive(Default, Debug)]
pub struct Held(BTreeMap<u32, (u32, i32)>);

impl Held {
    /// One pass over the cast: (those to hold now, the numbers whose quest let them go).
    pub fn step(&mut self, cast: &[Cast], bodies: &Bodies) -> (Vec<Cast>, Vec<u32>) {
        let now: BTreeSet<u32> = cast.iter().map(|c| c.r).collect();
        let gone: Vec<u32> = self.0.keys().copied().filter(|r| !now.contains(r)).collect();
        self.0.retain(|r, _| now.contains(r) && !bodies.has(*r));
        let new = cast.iter().filter(|c| !bodies.has(c.r) && self.0.insert(c.r, (c.quest, c.alias)).is_none()).copied().collect();
        (new, gone)
    }
}

/// (r1033) The characters no game has been sent a body of yet. `made_as_net`: made under a NetId before (its list name is that one's).
pub fn unsent(cast: &[Cast], bodies: &Bodies, made_as_net: impl Fn(u32) -> bool) -> BTreeSet<u32> {
    cast.iter().map(|c| c.r).filter(|&r| !bodies.has(r) && !made_as_net(r)).collect()
}

/// (r1033) Those that stand and still have no body after `SAY_AFTER` s: withheld from the list, so said here, once each.
#[derive(Default, Debug)]
pub struct Waits(BTreeMap<u32, (f64, bool)>);

pub const SAY_AFTER: f64 = 10.0;

impl Waits {
    pub fn late(&mut self, cast: &[Cast], unsent: &BTreeSet<u32>, now: f64) -> Vec<Cast> {
        let owed: BTreeMap<u32, &Cast> = cast.iter().filter(|c| c.enabled && !c.dead && unsent.contains(&c.r)).map(|c| (c.r, c)).collect();
        self.0.retain(|r, _| owed.contains_key(r));
        let mut out = Vec::new();
        for (r, c) in owed {
            let (since, said) = self.0.entry(r).or_insert((now, false));
            if !*said && now - *since >= SAY_AFTER {
                *said = true;
                out.push(*c);
            }
        }
        out
    }
}

/// Would a game's engine refuse to start `quest`: it has a story event (the export's `SE`, QUST ENAM). One the export has no record of (no
/// script of its own: quest_catalog.py writes none) but that a Story Manager node starts is one too: both seen were refused
/// (WISkillIncrease01 0002D385, WISkillIncrease02 000F2593). A quest with a record and no event is not (MQ104 0002610C).
pub fn event_scoped(m: &Model, quest: u32) -> bool {
    match m.bindings.get(&quest) {
        Some(b) => !b.start_event.is_empty(),
        None => m.story_nodes.values().any(|n| n.quests.iter().any(|&(q, _)| q == quest)),
    }
}

/// A character of a running story-event quest as the story has it now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cast {
    pub r: u32,
    pub quest: u32,
    pub alias: i32,
    pub base: u32,
    pub enabled: bool,
    pub dead: bool,
    /// where the server has it: its space and position (None: not known yet)
    pub at: Option<(u32, [f32; 3])>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Do {
    /// place it in every game, and hold its alias
    Make(Cast),
    /// its quest is over (or let it go): out of every game
    Gone { r: u32, quest: u32, alias: i32 },
}

/// The characters that have a body, by the server's number.
#[derive(Default, Debug)]
pub struct Bodies {
    made: BTreeMap<u32, (u32, i32, bool)>, // -> (quest, alias, dead)
}

impl Bodies {
    pub fn has(&self, r: u32) -> bool {
        self.made.contains_key(&r)
    }

    /// One made outside `step` (a fight started before the first pass). False: it has a body.
    pub fn add(&mut self, c: &Cast) -> bool {
        self.made.insert(c.r, (c.quest, c.alias, c.dead)).is_none()
    }

    pub fn refs(&self) -> Vec<u32> {
        self.made.keys().copied().collect()
    }

    /// One pass over the running story-event quests' characters. Made once, from the moment it is enabled, alive and its place known; one a
    /// script disables later keeps its body, put off by its `enable` fact. Gone when no running quest of the kind has it; a corpse waits
    /// until no player's game can show it (`shown`), as the engine keeps one while its cell is loaded.
    pub fn step(&mut self, cast: &[Cast], shown: impl Fn(u32) -> bool) -> Vec<Do> {
        let mut out = Vec::new();
        let now: BTreeMap<u32, &Cast> = cast.iter().map(|c| (c.r, c)).collect();
        self.made.retain(|&r, m| {
            if let Some(c) = now.get(&r) {
                *m = (c.quest, c.alias, c.dead);
                return true;
            }
            if m.2 && shown(r) {
                return true;
            }
            out.push(Do::Gone { r, quest: m.0, alias: m.1 });
            false
        });
        for c in cast {
            if !self.made.contains_key(&c.r) && c.enabled && !c.dead && c.base != 0 && c.at.is_some_and(|a| a.0 != 0) {
                self.made.insert(c.r, (c.quest, c.alias, false));
                out.push(Do::Make(*c));
            }
        }
        out
    }
}

/// What a leveled character's roll hangs on in place of a placed reference's id: its quest and alias. The story numbers its characters anew
/// in each run (`FD......`), and a restored campaign's character must be the same one.
pub fn roll_key(quest: u32, alias: i32) -> u32 {
    quest.rotate_left(7) ^ (alias as u32).wrapping_mul(0x9E37_79B1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::papyrus::model::QuestBinding;

    fn orc(r: u32) -> Cast {
        Cast { r, quest: 0x98B52, alias: 16, base: 0x1E7A0, enabled: true, dead: false, at: Some((0x3C, [1.0, 2.0, 3.0])) }
    }

    #[test]
    fn r1024_the_engine_refuses_a_quest_with_a_story_event_and_no_other() {
        let mut m = Model::default();
        m.bindings.insert(0x98B52, QuestBinding { start_event: "SCPT".into(), ..Default::default() });
        m.bindings.insert(0x2610C, QuestBinding::default());
        assert!(event_scoped(&m, 0x98B52));
        assert!(!event_scoped(&m, 0x2610C), "MQ104: a record, no event");
        assert!(!event_scoped(&m, 0x12345), "no record and in no Story Manager node");
    }

    #[test]
    fn r1024_a_character_has_one_body_from_when_it_stands_until_its_quest_ends() {
        let mut b = Bodies::default();
        let c = orc(0xFD00_005B);
        assert!(b.step(&[Cast { enabled: false, ..c }, Cast { r: 0xFD00_005C, at: None, ..c }, Cast { r: 0xFD00_005D, dead: true, ..c }], |_| true).is_empty());
        assert_eq!(b.step(&[c], |_| true), vec![Do::Make(c)]);
        assert!(b.step(&[c], |_| true).is_empty(), "once");
        assert!(b.step(&[Cast { enabled: false, ..c }], |_| true).is_empty(), "disabled later: its enable fact puts it off, the body stays");
        assert_eq!(b.step(&[], |_| true), vec![Do::Gone { r: c.r, quest: c.quest, alias: 16 }], "a living one goes with its quest");
        assert!(!b.has(c.r));
        b.step(&[c], |_| true);
        b.step(&[Cast { dead: true, ..c }], |_| true);
        assert!(b.step(&[], |_| true).is_empty(), "a corpse a player may be looking at stays");
        assert_eq!(b.step(&[], |_| false).len(), 1);
    }

    #[test]
    fn r1124_one_that_is_off_is_held_at_once_and_given_its_body_when_it_is_switched_on() {
        let (mut b, mut h, off) = (Bodies::default(), Held::default(), Cast { enabled: false, ..orc(0xFD00_0048) });
        assert!(b.step(&[off], |_| true).is_empty(), "no body");
        assert_eq!(h.step(&[off], &b), (vec![off], vec![]), "and held all the same");
        assert_eq!(h.step(&[off], &b), (vec![], vec![]), "once");
        let on = Cast { enabled: true, ..off };
        assert_eq!(b.step(&[on], |_| true), vec![Do::Make(on)], "switched on: the server's body, under the same number");
        assert_eq!(h.step(&[on], &b), (vec![], vec![]), "its hold is the body's now");
        assert_eq!(h.step(&[Cast { r: 0xFD00_0049, ..off }], &b).0.len(), 1);
        assert_eq!(h.step(&[], &b), (vec![], vec![0xFD00_0049]), "its quest is over: let go");
    }

    #[test]
    fn r1033_one_with_no_body_sent_is_not_named_and_is_said_when_it_stays_so() {
        let (mut b, c) = (Bodies::default(), orc(0xFD00_005B));
        let placeless = Cast { r: 0xFD00_005C, at: None, ..c };
        let cast = [c, placeless];
        assert_eq!(unsent(&cast, &b, |_| false), BTreeSet::from([c.r, placeless.r]));
        b.step(&cast, |_| true);
        let left = unsent(&cast, &b, |_| false);
        assert_eq!(left, BTreeSet::from([placeless.r]), "named from its body on");
        assert!(unsent(&cast, &b, |r| r == placeless.r).is_empty(), "one made under a NetId has its body");
        let mut w = Waits::default();
        assert!(w.late(&cast, &left, 100.0).is_empty() && w.late(&cast, &left, 109.9).is_empty());
        assert_eq!(w.late(&cast, &left, 110.0), vec![placeless], "never silent");
        assert!(w.late(&cast, &left, 200.0).is_empty(), "once");
        assert!(w.late(&[Cast { enabled: false, ..placeless }], &left, 300.0).is_empty(), "one that is off is owed no body");
    }

    #[test]
    fn r1024_a_leveled_ones_roll_is_its_quests_and_aliass_not_its_numbers() {
        assert_eq!(roll_key(0x98B52, 16), roll_key(0x98B52, 16));
        assert!(roll_key(0x98B52, 16) != roll_key(0x98B52, 17) && roll_key(0x98B52, 16) != roll_key(0x9CABF, 16));
    }
}
