//! (r1030, class AI) The quests the server has over, told to every game: whether a quest may still need a character a game made for itself is
//! the server's word, never that game's own copy of the quest.
//!
//! A joining game is told no stage of a quest the server holds stopped (main.rs `join_skips_stopped`), so nothing told it that such a quest is
//! over. Build 463, spawn-check: Freya's save held four of MQ101's characters; the server had MQ101 stopped by its own stage 1000 and named
//! none of them, and her game kept them "because the story may need them".
//!
//! The word: `shieldkin.story over`, `<n> <QUEST> ...`: the quests that create characters (ALCO, an actor base) and that the server holds
//! stopped (story.rs `holds_stopped`). A fact: the whole list at each join, resume and load (main.rs `tell_story`), and to every game when it
//! changes, a quest leaving it (started again, or a fixture's earlier stage) as well as one joining it. Empty is a word too (`0`).
//! The games' half: client/src/OwnMadeRules.h, `[Experimental] OwnMadeServerWord`.

use crate::story::Story;
use std::collections::BTreeSet;

pub const NS: &str = "shieldkin.story";
pub const NAME: &str = "over";
/// Seconds between two looks at the story (the games' own grace is 2 s, OwnMadeRules.h `kGrace`).
pub const EVERY_S: f64 = 0.5;

pub fn on() -> bool {
    // (r1030, 12-25) `SK_QUESTS_OVER_TOLD` default on; `0`: never told, and the games decide by their own copies, as before.
    on_from(std::env::var("SK_QUESTS_OVER_TOLD").ok().as_deref())
}

pub fn on_from(v: Option<&str>) -> bool {
    !matches!(v.map(str::trim), Some("0" | "off" | "false" | "no"))
}

pub fn payload(over: &BTreeSet<u32>) -> String {
    over.iter().fold(over.len().to_string(), |s, q| format!("{s} {q:08X}"))
}

/// What the games were last told.
#[derive(Default, Debug)]
pub struct Told {
    last: Option<BTreeSet<u32>>,
    next: f64,
}

impl Told {
    /// At `now`: the new list if it changed since the last one told, with what came and what went. The first is no change: each game had it
    /// at its join.
    pub fn change(&mut self, now: f64, over: impl FnOnce() -> BTreeSet<u32>) -> Option<(String, Vec<u32>, Vec<u32>)> {
        if now < self.next {
            return None;
        }
        self.next = now + EVERY_S;
        let over = over();
        let Some(last) = self.last.replace(over.clone()) else { return None };
        if last == over {
            return None;
        }
        Some((payload(&over), over.difference(&last).copied().collect(), last.difference(&over).copied().collect()))
    }
}

impl Story {
    /// (coordinator, 12-25, class AR; storyfacts.rs `created_over_no_body_on`) A character the story made (FDxxxxxx) whose maker the server
    /// holds stopped and that no running quest's alias holds: the quest that made it. Every game puts its own copy of such a one away by
    /// the word above, so the server keeps no body of it either (main.rs `tick_kept`). None: a placed reference, one a running quest
    /// still holds (another quest's alias took it over), one whose maker runs, or one no quest made.
    pub fn created_over(&self, r: u32) -> Option<u32> {
        if !crate::story::is_story_made(r) {
            return None;
        }
        let q = self.model().created_maker(r)?;
        (self.holds_stopped(q) && self.model().runtime_alias_actor(r).is_none()).then_some(q)
    }

    /// The quests with created characters that the server holds stopped.
    pub fn quests_over(&self) -> BTreeSet<u32> {
        let m = self.model();
        let actor = |base: &u32| matches!(m.world.types.get(base).map(String::as_str), Some("NPC_") | Some("LVLN"));
        m.bindings.iter().filter(|(&q, b)| b.creates.values().any(actor) && self.holds_stopped(q)).map(|(&q, _)| q).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_defaults_on() {
        assert!(on_from(None) && on_from(Some("1")));
        assert!(!on_from(Some("0")) && !on_from(Some("off")));
    }

    #[test]
    fn told_when_a_quest_ends_and_when_it_is_not_over_any_more() {
        let set = |v: &[u32]| v.iter().copied().collect::<BTreeSet<u32>>();
        let mut t = Told::default();
        assert_eq!(t.change(0.0, || set(&[0x1CEEE])), None, "the first: every game had it at its join");
        assert_eq!(t.change(1.0, || set(&[0x1CEEE])), None);
        assert_eq!(t.change(1.1, || unreachable!()), None, "not looked at again so soon");
        assert_eq!(t.change(2.0, || set(&[0x1CEEE, 0x3372B])), Some(("2 0001CEEE 0003372B".into(), vec![0x3372B], vec![])));
        assert_eq!(t.change(3.0, || set(&[])), Some(("0".into(), vec![], vec![0x1CEEE, 0x3372B])), "none over is said");
    }
}
