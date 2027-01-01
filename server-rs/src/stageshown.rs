//! (r1063, 12-26) Quest stages in the desync tracker's words: a stage a game shows that the server's story has not reached is a DESYNC.
//!
//! The state pipeline compares facts of a cell (desync.rs); a quest's stage is no such fact, so 467's stall-mq105-80-push had MQ105 at 90 on
//! three screens and at 82 on the server for 4 s (batch-1226-0417: each game's own copy of a phantom's script set it) and not a word was said.
//!
//! What a game says of a stage, both its own engine's word:
//! - its stage report (`QuestStage`): its engine set the stage itself. The story refuses it (storyauth.rs); that it HAPPENED there is kept here;
//! - `shieldkin.stage shows "<quest> <stage>"` (client Quests.cpp `ConformToLedger`, `[Experimental] StageShown`): the stage its quest stands at
//!   when that is not the ledger's, once per value, and once more when it is the ledger's again. A stream (docs/design/delivery.md): the latest
//!   counts, a repeat says nothing new, a game that rejoins says it again. Never relayed, and never a request: nothing here sets a stage.
//!
//! Only a quest the server runs, and only a stage it has NOT done: a game a stage behind is on its way (its `put back` and `setting it` lines),
//! stage 0 is a quest not begun (or reset) there, behind too; and a side quest's own engine is no divergence of the story. Lines in the tracker's form (class word `stage`), so the gym's bar
//! (tools/linux/gym/desync_bar.py) judges them like any other: `DESYNC #3 stage 000242BA: shows 90, server 82 since 71.900`, then `SYNCED ..
//! after 4.02 s (it shows the server's again)`, or `(the server's value became what it showed)` when the server's own rule set it since.
//! `SK_STAGE_DESYNC=0`: none of it.
//!
//! (r1085, 12-27) The answer. A quest the server has set no stage of has no line in its ledger, so no game was ever told its stage 0: one that
//! went past it by itself stayed there (build 472, stall-mq103-claw-door: MS13 40 in three games for 44.8 s, the server at 0, each report
//! refused and nothing said back). `SK_STAGE_ANSWER`: a stretch that is said is answered to that game with the server's own stage, once.
//! `SK_STAGE_WORLD`: the stages in a game's world report (every quest that runs there) are compared too, so a loaded save that stands past the
//! story is found at its first report after the load; a radiant quest is left out, as in divergence.rs.
use std::collections::BTreeMap;

pub const NS: &str = "shieldkin.stage";
pub const SHOWS: &str = "shows";
/// A game's own report a moment before the server's own rule sets the same stage is no news (as desync.rs `LOG_MIN`).
pub const SAY_AFTER: f64 = 0.25;
/// Quests one game may have open (a modified game's flood).
const MOST: usize = 64;

/// `SK_STAGE_DESYNC` (r1063, 12-26): on, =0 off.
pub fn on() -> bool {
    std::env::var("SK_STAGE_DESYNC").map_or(true, |v| v.trim() != "0")
}

/// `SK_STAGE_ANSWER` (r1085, 12-27): on, =0 off.
pub fn answer_on() -> bool {
    std::env::var("SK_STAGE_ANSWER").map_or(true, |v| v.trim() != "0")
}

/// `SK_STAGE_WORLD` (r1085, 12-27): off, =1 on, until a probe in a game has shown it (tests/r1085_stage_answer.rs is green).
pub fn world_on() -> bool {
    std::env::var("SK_STAGE_WORLD").map_or(false, |v| v.trim() == "1")
}

/// Answers one game gets of one quest: its engine may set the stage again after each (the client gives up after kFollowEpisodes too).
const ANSWERS: u32 = 8;

pub fn parse(payload: &str) -> Option<(u32, u16)> {
    let mut w = payload.split_whitespace();
    let r = (u32::from_str_radix(w.next()?, 16).ok()?, w.next()?.parse().ok()?);
    w.next().is_none().then_some(r)
}

struct Open {
    shows: u16,
    since: f64,
    said: bool,
}

/// What the server's story has of a quest: its stage while it runs (None: it does not run it), and whether it has done a stage.
pub trait Stages {
    fn stage(&self, quest: u32) -> Option<u16>;
    fn done(&self, quest: u32, stage: u16) -> bool;
}

impl Stages for crate::story::Story {
    fn stage(&self, quest: u32) -> Option<u16> {
        self.stage_of(quest)
    }
    fn done(&self, quest: u32, stage: u16) -> bool {
        self.is_past(quest, stage)
    }
}

#[derive(Default)]
pub struct StagesShown {
    open: BTreeMap<(u16, u32), Open>,
    pub desyncs: u64,
    pub log: Vec<String>,
    answered: BTreeMap<(u16, u32), u32>,
    /// (r1085) (game, quest, the server's stage) to say to that game
    pub answers: Vec<(u16, u32, u16)>,
}

impl StagesShown {
    /// Game `id` says its quest stands at `stage` (its own report of it, or its `shows`).
    pub fn shows(&mut self, id: u16, quest: u32, stage: u16, now: f64, l: &impl Stages) {
        let Some(has) = l.stage(quest) else { return };
        if stage == has || stage == 0 || l.done(quest, stage) {
            self.close(id, quest, now, "SYNCED", "it shows the server's again");
            return;
        }
        if let Some(o) = self.open.get_mut(&(id, quest)) {
            o.shows = stage; // (another wrong value: the same stretch)
        } else if self.open.range((id, 0)..=(id, u32::MAX)).count() < MOST {
            self.open.insert((id, quest), Open { shows: stage, since: now, said: false });
        }
    }

    /// Each tick: a stretch the server's own rule has ended, and one long enough to say.
    pub fn tick(&mut self, now: f64, l: &impl Stages) {
        if self.open.is_empty() {
            return;
        }
        let ended: Vec<(u16, u32, bool)> = self.open.iter().filter_map(|(&(id, q), o)| match l.stage(q) {
            Some(has) => (has == o.shows || l.done(q, o.shows)).then_some((id, q, true)),
            None => Some((id, q, l.done(q, o.shows))),
        }).collect();
        for (id, q, agreed) in ended {
            if agreed {
                self.close(id, q, now, "SYNCED", "the server's value became what it showed");
            } else {
                self.close(id, q, now, "UNRESOLVED", "the server runs the quest no more");
            }
        }
        for (&(id, q), o) in self.open.iter_mut().filter(|(_, o)| !o.said && now - o.since >= SAY_AFTER) {
            o.said = true;
            self.desyncs += 1;
            let n = self.answered.entry((id, q)).or_default();
            if let Some(has) = l.stage(q).filter(|_| *n < ANSWERS) {
                *n += 1;
                self.answers.push((id, q, has));
            }
            self.log.push(format!("{now:.3} DESYNC #{id} stage {q:08X}: shows {}, server {} since {:.3}: that game's own engine set it, no rule of the server's did", o.shows, l.stage(q).unwrap_or(0), o.since));
        }
    }

    /// Game `id` left.
    pub fn forget(&mut self, id: u16, now: f64) {
        self.answered.retain(|k, _| k.0 != id);
        let quests: Vec<u32> = self.open.range((id, 0)..=(id, u32::MAX)).map(|(k, _)| k.1).collect();
        for q in quests {
            self.close(id, q, now, "UNRESOLVED", "the game left");
        }
    }

    fn close(&mut self, id: u16, quest: u32, now: f64, how: &str, why: &str) {
        if let Some(o) = self.open.remove(&(id, quest)).filter(|o| o.said) {
            self.log.push(format!("{now:.3} {how} #{id} stage {quest:08X} after {:.2} s ({why})", now - o.since));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MQ105: u32 = 0x0002_42BA;

    /// The server's: MQ105 at `.0` with the stages `.1` done; any other quest is not run.
    struct S(u16, Vec<u16>);
    impl Stages for S {
        fn stage(&self, quest: u32) -> Option<u16> {
            (quest == MQ105).then_some(self.0)
        }
        fn done(&self, quest: u32, stage: u16) -> bool {
            quest == MQ105 && self.1.contains(&stage)
        }
    }

    #[test]
    fn r1063_three_games_at_90_with_the_server_at_82_are_three_desyncs_until_each_is_back() {
        // batch-1226-0417: #3 at 90 from its own shout, put back 4.0 s later; #2 the same; #1 later, still there at the end
        let (l, mut t) = (S(82, vec![70, 80, 82]), StagesShown::default());
        t.shows(3, MQ105, 90, 71.9, &l);
        t.shows(2, MQ105, 90, 72.1, &l);
        t.tick(72.0, &l);
        assert!(t.log.is_empty(), "under {SAY_AFTER} s: {:?}", t.log);
        t.tick(72.4, &l);
        t.shows(3, MQ105, 90, 73.0, &l); // (its report and its `shows` are one stretch)
        t.shows(1, MQ105, 90, 74.6, &l);
        t.tick(75.0, &l);
        t.shows(3, MQ105, 82, 75.92, &l);
        t.shows(2, MQ105, 82, 76.1, &l);
        t.forget(1, 78.0);
        assert_eq!(t.desyncs, 3);
        assert_eq!(t.log, [
            "72.400 DESYNC #2 stage 000242BA: shows 90, server 82 since 72.100: that game's own engine set it, no rule of the server's did",
            "72.400 DESYNC #3 stage 000242BA: shows 90, server 82 since 71.900: that game's own engine set it, no rule of the server's did",
            "75.000 DESYNC #1 stage 000242BA: shows 90, server 82 since 74.600: that game's own engine set it, no rule of the server's did",
            "75.920 SYNCED #3 stage 000242BA after 4.02 s (it shows the server's again)",
            "76.100 SYNCED #2 stage 000242BA after 4.00 s (it shows the server's again)",
            "78.000 UNRESOLVED #1 stage 000242BA after 3.40 s (the game left)",
        ]);
    }

    #[test]
    fn r1063_a_game_behind_the_server_or_a_moment_ahead_or_on_a_quest_of_its_own_is_no_desync() {
        let (mut l, mut t) = (S(82, vec![70, 80, 82]), StagesShown::default());
        t.shows(1, MQ105, 80, 1.0, &l); // (behind: the server's 82 is on its way)
        t.shows(1, 0x0002_D388, 0, 1.0, &l); // (WINewVoicePower01, which the server does not run)
        t.shows(2, MQ105, 85, 1.0, &l); // (ahead by 0.1 s: the server's own rule sets it)
        l.1.push(85);
        l.0 = 85;
        t.tick(1.1, &l);
        t.tick(9.0, &l);
        assert!(t.log.is_empty() && t.open.is_empty(), "{:?}", t.log);
        // the server's rule comes late: it was apart that long, and says how it ended
        t.shows(2, MQ105, 90, 10.0, &l);
        t.tick(10.3, &l);
        l.1.push(90);
        l.0 = 90;
        t.tick(12.0, &l);
        assert_eq!(t.log[1], "12.000 SYNCED #2 stage 000242BA after 2.00 s (the server's value became what it showed)");
        for q in 0..1000 {
            t.shows(2, q, 5, 13.0, &Any);
        }
        assert_eq!(t.open.len(), MOST, "a flood is bounded");
    }

    struct Any;
    impl Stages for Any {
        fn stage(&self, _: u32) -> Option<u16> {
            Some(1)
        }
        fn done(&self, _: u32, _: u16) -> bool {
            false
        }
    }

    #[test]
    fn r1085_a_stretch_is_answered_once_with_the_servers_stage_and_a_game_that_keeps_leaving_it_only_so_often() {
        // build 472: MS13 at 40 in a game, the server at 0 with no stage done
        let (l, mut t) = (S(0, vec![]), StagesShown::default());
        t.shows(1, MQ105, 40, 12.41, &l);
        t.tick(12.5, &l);
        assert!(t.answers.is_empty(), "a moment ahead is not answered");
        t.tick(12.67, &l);
        t.tick(20.0, &l);
        assert_eq!(t.answers, [(1, MQ105, 0)], "once a stretch");
        for k in 0..100 {
            let at = 30.0 + f64::from(k);
            t.shows(1, MQ105, 0, at, &l);
            t.shows(1, MQ105, 40, at, &l);
            t.tick(at + 0.5, &l);
        }
        assert_eq!(t.answers.len(), ANSWERS as usize);
        t.forget(1, 200.0);
        t.shows(1, MQ105, 40, 201.0, &l);
        t.tick(202.0, &l);
        assert_eq!(t.answers.len(), ANSWERS as usize + 1, "a new session is answered");
    }

    #[test]
    fn r1063_the_word_is_read_whole_or_not_at_all() {
        assert_eq!(parse("000242BA 90"), Some((MQ105, 90)));
        assert!(parse("000242BA").is_none() && parse("000242BA 90 1").is_none() && parse("x 90").is_none() && parse("000242BA 70000").is_none());
    }
}
