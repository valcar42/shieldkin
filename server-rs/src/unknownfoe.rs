//! A hostile actor one game has that the server does not know (mq-run round 90; the client's `[Experimental] UnknownFoeReport`,
//! EncounterRules.h `IsUnknownFoe`). unknown-foe-harm (batch-1129-0225/a841e7cf): Bjorn's own Bandit Marauder FF000D6C downed Bjorn
//! for real and "killed" the other players' bodies on his screen while the server knew nothing of it, against "the same on every
//! screen". The game that has such an actor tells the server (`shieldkin.foe unknown <form> <base> <space> <x> <y> <z> <yaw>`, a mod
//! event: no sk-sim number); the server is the only authority, so it either **adopts** it (its own actor under a NetId, spawned in
//! every game and fought by the server's fights, `Fights::story_spawn`) when it can, or not; either way it tells that game to remove
//! its own copy (`shieldkin.foe remove <form> <why>`). Until the answer the client holds the actor harmless. Never a story NPC: the
//! client never reports one and never removes one whatever the server says; the server takes only run-time (FF) references.
//!
//! Adopted when: the fights are on, the base is a record of the master files (not a run-time FF base: a leveled actor's generated
//! base, which no other game has), the space is known, and the game has not had `ADOPT_PER_MINUTE` adopted in the last minute (a
//! modified client cannot flood the world with spawns). A repeat report of the same form from the same game is answered as before.
//! (r973) Since 12-23 nothing is adopted: the server knows its actors (it makes the story's created ones itself: createdfoes.rs), so a
//! report is answered with a removal and counted (`strict: REFUSED fight unknown:<base>`). `SK_FOE_ADOPT=1`: the adoption above.
//! `--no-foe-adopt`: every report is answered with a removal; `--no-unknown-foes`: reports are ignored (the client's hold stays).
use std::collections::BTreeMap;

pub const NS: &str = "shieldkin.foe";

/// Is a game's own hostile actor adopted as the server's foe?
pub fn adopt_on() -> bool {
    // (r973, 12-23) default off: the 142 recorded reports are a game's own world encounters, a save's leftovers (MQ101's priestess set on
    // the party at Helgen) and summons of NPCs that then ran in games; none belongs on the other screens. `1`: adopted (before r973).
    std::env::var("SK_FOE_ADOPT").is_ok_and(|v| v == "1")
}
/// at most this many adoptions per game in any minute; past it a report is answered with a removal
pub const ADOPT_PER_MINUTE: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Report {
    pub form: u32,
    pub base: u32,
    pub space: u32,
    pub pos: [f32; 3],
    pub yaw: f32,
}

/// `<form> <base> <space> <x> <y> <z> <yaw>` (hex, hex, hex, floats). None when malformed or not a run-time (FF) reference.
pub fn parse(payload: &str) -> Option<Report> {
    let t: Vec<&str> = payload.split_whitespace().collect();
    if t.len() < 7 {
        return None;
    }
    let hex = |s: &str| u32::from_str_radix(s, 16).ok();
    let f = |s: &str| s.parse::<f32>().ok().filter(|v| v.is_finite());
    let r = Report { form: hex(t[0])?, base: hex(t[1])?, space: hex(t[2])?, pos: [f(t[3])?, f(t[4])?, f(t[5])?], yaw: f(t[6])? };
    (r.form >> 24 == 0xFF).then_some(r)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// spawn `base` as the server's own at the report's place, then tell the game to remove its copy
    Adopt,
    /// tell the game to remove its copy (the reason, for both logs)
    Remove(String),
}

#[derive(Default)]
pub struct UnknownFoes {
    /// (game, its form) -> the answer given (the NetId adopted as, 0: removed)
    answered: BTreeMap<(u16, u32), u32>,
    /// each game's adoption times (s)
    adopted_at: BTreeMap<u16, Vec<f64>>,
}

impl UnknownFoes {
    /// The answer given before to this game for this form: Some(net id) (0: removed). A repeat is answered alike.
    pub fn answered(&self, game: u16, form: u32) -> Option<u32> {
        self.answered.get(&(game, form)).copied()
    }

    /// The server's decision for a new report. `fights_on`: the server can run it as its own actor.
    pub fn decide(&mut self, game: u16, r: &Report, fights_on: bool, adopt: bool, now: f64) -> Verdict {
        if !adopt {
            return Verdict::Remove("the server does not adopt unknown actors (SK_FOE_ADOPT)".into());
        }
        if !fights_on {
            return Verdict::Remove("the server's fights are off: it cannot run the actor".into());
        }
        if r.base == 0 || r.base >> 24 == 0xFF {
            return Verdict::Remove(format!("its base {:08X} is this game's own (a run-time base no other game has)", r.base));
        }
        if r.space == 0 {
            return Verdict::Remove("its space is unknown".into());
        }
        let times = self.adopted_at.entry(game).or_default();
        times.retain(|&t| now - t < 60.0);
        if times.len() >= ADOPT_PER_MINUTE {
            return Verdict::Remove(format!("#{game} had {ADOPT_PER_MINUTE} adopted in the last minute"));
        }
        times.push(now);
        Verdict::Adopt
    }

    /// Record the answer (net id adopted as, 0: removed).
    pub fn note(&mut self, game: u16, form: u32, net_id: u32) {
        if self.answered.len() > 4096 {
            self.answered.clear();
        }
        self.answered.insert((game, form), net_id);
    }

    /// The `remove` payload for the game: `<form> <why>`.
    pub fn remove_payload(form: u32, net_id: u32, why: &str) -> String {
        if net_id != 0 {
            format!("{form:08X} adopted as the server's {net_id:08X}")
        } else {
            format!("{form:08X} not adopted: {why}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BANDIT: &str = "FF000D6C 0003DF08 000133C6 -265 163 0 1.571";

    #[test]
    fn a_report_parses_and_only_a_run_time_reference_counts() {
        let r = parse(BANDIT).expect("parses");
        assert_eq!((r.form, r.base, r.space), (0xFF00_0D6C, 0x0003_DF08, 0x0001_33C6));
        assert!(parse("00013485 00013480 000133C6 0 0 0 0").is_none(), "a placed reference (Delphine) is never an unknown foe");
        assert!(parse("FF000D6C 0003DF08 000133C6 0 0").is_none(), "malformed");
        assert!(parse("FF000D6C 0003DF08 000133C6 nan 0 0 0").is_none(), "not finite");
    }

    #[test]
    fn the_server_adopts_what_it_can_run_and_removes_the_rest() {
        let mut u = UnknownFoes::default();
        let r = parse(BANDIT).unwrap();
        assert_eq!(u.decide(2, &r, true, true, 0.0), Verdict::Adopt);
        assert!(matches!(u.decide(2, &r, false, true, 0.0), Verdict::Remove(_)), "fights off: removed");
        assert!(matches!(u.decide(2, &r, true, false, 0.0), Verdict::Remove(_)), "--no-foe-adopt: removed");
        let lev = Report { base: 0xFF00_0D70, ..r };
        assert!(matches!(u.decide(2, &lev, true, true, 0.0), Verdict::Remove(w) if w.contains("run-time base")), "a generated base: removed");
        let nowhere = Report { space: 0, ..r };
        assert!(matches!(u.decide(2, &nowhere, true, true, 0.0), Verdict::Remove(_)));
    }

    #[test]
    fn a_flood_of_reports_is_capped_per_game_per_minute() {
        let mut u = UnknownFoes::default();
        let r = parse(BANDIT).unwrap();
        for i in 0..ADOPT_PER_MINUTE {
            assert_eq!(u.decide(3, &Report { form: 0xFF00_1000 + i as u32, ..r }, true, true, 1.0), Verdict::Adopt);
        }
        assert!(matches!(u.decide(3, &Report { form: 0xFF00_2000, ..r }, true, true, 2.0), Verdict::Remove(_)), "past the cap: removed");
        assert_eq!(u.decide(1, &r, true, true, 2.0), Verdict::Adopt, "another game has its own cap");
        assert_eq!(u.decide(3, &Report { form: 0xFF00_3000, ..r }, true, true, 62.0), Verdict::Adopt, "a minute on: adopted again");
    }

    #[test]
    fn a_repeat_report_is_answered_alike_never_adopted_twice() {
        let mut u = UnknownFoes::default();
        assert_eq!(u.answered(2, 0xFF00_0D6C), None);
        u.note(2, 0xFF00_0D6C, 0xFE00_0007);
        assert_eq!(u.answered(2, 0xFF00_0D6C), Some(0xFE00_0007));
        assert_eq!(u.answered(1, 0xFF00_0D6C), None, "keyed by the game: another game's FF000D6C is another actor");
        assert_eq!(UnknownFoes::remove_payload(0xFF00_0D6C, 0xFE00_0007, ""), "FF000D6C adopted as the server's FE000007");
        assert!(UnknownFoes::remove_payload(0xFF00_0D6C, 0, "x").starts_with("FF000D6C not adopted: x"));
    }
}
