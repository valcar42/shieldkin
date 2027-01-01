//! The server lock-down guards (the owner's decision, 2026-12-07: NPCs and fights are never run by a player's game; the server is the
//! only authority, every game a puppet). Each guard refuses a game's word on shared state the server decides. Each has its own flag,
//! strict (on) by default, with an off-switch (`SK_STRICT_<NAME>=0`). Some paths are log-only (counted, not refused) where refusing
//! would leave the server with no rule at all (an NPC nobody could kill); the log line says which.
//!
//! Every refusal is logged once per (guard, subject) with a stable greppable line, and counted; the periodic and shutdown summaries
//! print the counts so a run's log gives the build list (what the server still has to own):
//!
//! `strict: REFUSED <guard> <subject> from #<N>: <why>` (refused; once per subject)
//! `strict: LOGGED <guard> <subject> from #<N>: <why>` (log-only path; once per subject)
//! `strict: summary: <guard> refused R (S subjects) logged L (T subjects), ...`
//!
//! Pure logic (unit tested); main.rs and legreplay.rs call it at their intake of a game's reports.
use std::collections::BTreeMap;

/// Whether the guard `SK_STRICT_<name>` is on: on unless set to `0` (or `off`/`false`).
pub fn on(name: &str) -> bool {
    match std::env::var(format!("SK_STRICT_{name}")) {
        Ok(v) => !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"),
        Err(_) => true,
    }
}

/// Guard 1: the quests whose stages a game's report never sets (refused outright, no grace): the main quest with its helper quests
/// (every EDID beginning `MQ`: MQ101..MQ305, MQ101DragonAttack, MQ102A/B, MQ105Ustengrav, MQ201Party, MQKillDragon ...), MS13
/// (Bleak Falls Barrow), and every world encounter or world interaction (`WE*`, `WI*`, upper case: the engine's Story Manager starts
/// them in a game; `Wedding...` and the like are not these).
pub fn strict_story_edid(edid: &str) -> bool {
    let up = edid.to_ascii_uppercase();
    up.starts_with("MQ") || up.starts_with("MS13") || edid.starts_with("WE") || edid.starts_with("WI")
}

/// Guard 1's published exceptions (server-rs/data/story-report-exceptions.txt): the strict quests' stages the server cannot yet set by
/// its own rule, so a game's report of one is still accepted (through the story gate's grace) and logged every time. The list only
/// shrinks (tests/strict_story_exceptions.rs, the leg replays' pins).
pub const STORY_EXCEPTIONS_TXT: &str = include_str!("../data/story-report-exceptions.txt");

#[derive(Debug, Clone, PartialEq)]
pub struct StoryException {
    pub edid: String,
    pub stage: u16,
    /// what in the engine sets it
    pub setter: String,
    /// the work package that removes the row
    pub package: String,
}

impl StoryException {
    /// The `<why>` of the EXCEPTION line.
    pub fn why(&self) -> String {
        format!("still on the exceptions list: set in the engine by {} [{}]", self.setter, self.package.split(':').next().unwrap_or("").trim())
    }
}

/// Parses the exceptions table (`#` comments, tab-separated EDID, stage, setter, package). Err on a malformed row.
pub fn parse_story_exceptions(text: &str) -> Result<Vec<StoryException>, String> {
    let mut out = Vec::new();
    for (i, l) in text.lines().enumerate() {
        if l.trim().is_empty() || l.starts_with('#') {
            continue;
        }
        let c: Vec<&str> = l.split('\t').collect();
        if c.len() != 4 || c.iter().any(|s| s.trim().is_empty()) {
            return Err(format!("line {}: want 4 tab-separated columns: {l}", i + 1));
        }
        let stage = c[1].trim().parse::<u16>().map_err(|e| format!("line {}: stage {}: {e}", i + 1, c[1]))?;
        out.push(StoryException { edid: c[0].trim().to_string(), stage, setter: c[2].trim().to_string(), package: c[3].trim().to_string() });
    }
    Ok(out)
}

/// The built-in table (`STORY_EXCEPTIONS_TXT`); `SK_STRICT_STORY_EXCEPTIONS=0` empties it (every strict stage refused).
pub fn story_exceptions() -> Vec<StoryException> {
    if !on("STORY_EXCEPTIONS") {
        return Vec::new();
    }
    parse_story_exceptions(STORY_EXCEPTIONS_TXT).expect("server-rs/data/story-report-exceptions.txt parses")
}

/// The table by (quest form, stage) -> the row, quests resolved by `form` (EDID -> form, case as written); unknown EDIDs dropped (the
/// test refuses them).
pub fn story_exceptions_by_form(form: impl Fn(&str) -> Option<u32>) -> BTreeMap<(u32, u16), StoryException> {
    story_exceptions().into_iter().filter_map(|e| Some(((form(&e.edid)?, e.stage), e))).collect()
}

/// The start-up line: `strict: story exceptions: N stages (...)`.
pub fn story_exceptions_line(n: usize) -> String {
    format!("strict: story exceptions: {n} stages (no rule of the server's sets these yet; a game's report of one is refused like any other, r984; server-rs/data/story-report-exceptions.txt; the list only shrinks)")
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Tally {
    pub refused: u64,
    pub logged: u64,
    pub refused_subjects: u64,
    pub logged_subjects: u64,
    /// (guard 1's exceptions table) reports of a listed stage, still accepted
    pub excepted: u64,
    pub excepted_subjects: u64,
}

/// The refusals of every guard: counted, each subject's first logged once.
#[derive(Debug, Default)]
pub struct Refusals {
    seen: BTreeMap<(&'static str, String, bool), u64>,
    excepted_seen: std::collections::BTreeSet<(&'static str, String)>,
    pub by_guard: BTreeMap<&'static str, Tally>,
}

impl Refusals {
    /// A refusal (`refused`) or a log-only sighting (`!refused`) of `subject` from game `from`. -> the line to print, the first time
    /// for this (guard, subject); later ones are counted only.
    pub fn note(&mut self, guard: &'static str, subject: &str, from: u16, refused: bool, why: &str) -> Option<String> {
        let n = self.seen.entry((guard, subject.to_string(), refused)).or_insert(0);
        *n += 1;
        let t = self.by_guard.entry(guard).or_default();
        if refused {
            t.refused += 1;
        } else {
            t.logged += 1;
        }
        if *n > 1 {
            return None;
        }
        if refused {
            t.refused_subjects += 1;
        } else {
            t.logged_subjects += 1;
        }
        Some(format!("strict: {} {guard} {subject} from #{from}: {why}", if refused { "REFUSED" } else { "LOGGED" }))
    }

    /// Print-and-count helper.
    pub fn refuse(&mut self, guard: &'static str, subject: &str, from: u16, why: &str) {
        if let Some(l) = self.note(guard, subject, from, true, why) {
            println!("{l}");
        }
    }

    /// Print-and-count helper for a log-only path.
    pub fn log_only(&mut self, guard: &'static str, subject: &str, from: u16, why: &str) {
        if let Some(l) = self.note(guard, subject, from, false, why) {
            println!("{l}");
        }
    }

    /// (guard 1's exceptions table) A game's report of a listed stage: still accepted, counted, and its line returned EVERY time (not
    /// once): `strict: EXCEPTION <guard> <subject> from #<N>: <why>`.
    pub fn note_exception(&mut self, guard: &'static str, subject: &str, from: u16, why: &str) -> String {
        let first = self.excepted_seen.insert((guard, subject.to_string()));
        let t = self.by_guard.entry(guard).or_default();
        t.excepted += 1;
        if first {
            t.excepted_subjects += 1;
        }
        format!("strict: EXCEPTION {guard} {subject} from #{from}: {why}")
    }

    /// Print-and-count helper for an exception.
    pub fn except(&mut self, guard: &'static str, subject: &str, from: u16, why: &str) {
        println!("{}", self.note_exception(guard, subject, from, why));
    }

    pub fn tally(&self, guard: &str) -> Tally {
        self.by_guard.get(guard).copied().unwrap_or_default()
    }

    /// `strict: summary: story refused 3 (2 subjects) logged 0 (0 subjects) exception 4 (1 subjects), ...` (the exception part only
    /// when there was one); None when nothing was refused, logged or excepted.
    pub fn summary(&self) -> Option<String> {
        if self.by_guard.is_empty() {
            return None;
        }
        let parts: Vec<String> = self
            .by_guard
            .iter()
            .map(|(g, t)| {
                let ex = if t.excepted > 0 { format!(" exception {} ({} subjects)", t.excepted, t.excepted_subjects) } else { String::new() };
                format!("{g} refused {} ({} subjects) logged {} ({} subjects){ex}", t.refused, t.refused_subjects, t.logged, t.logged_subjects)
            })
            .collect();
        Some(format!("strict: summary: {}", parts.join(", ")))
    }
}

/// (round 464, guard "seat") A game's `furn` claim on an NPC. The 2026-12-07 rule: every NPC is the server's, no game decides its
/// state. (r912, 12-21) The claim is REFUSED on every path, whoever sends it and whatever runs the NPC: the server seats every NPC
/// itself (a driver's fact, else its first look's from the data: seatdata.rs), so there is no NPC whose seat is "its owner's word"
/// (deference row `main::on_state::seat-owners-word`, removed: before, any game's word on an NPC no server driver ran was ledgered
/// and told to every game). The variants only say why, for the count. No switch brings the adoption back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeatClaim {
    /// a server driver runs the NPC (its sim, its fights, a seat it holds)
    ServerRuns,
    /// the start saves disagree on the NPC: the server places it (r904)
    SavesSplit,
    /// no driver runs it: its seat is the server's first look's, from its own data (r912, seatdata.rs)
    ServersData,
}

impl SeatClaim {
    pub fn why(self) -> &'static str {
        match self {
            SeatClaim::ServerRuns => "the server runs this NPC: its seat is the server's, a game's word on it is refused",
            SeatClaim::SavesSplit => "the start saves disagree on this NPC: the server places it, its seat is the server's, a game's word on it is refused (SK_SPLIT_SEAT_REFUSED)",
            SeatClaim::ServersData => "no server driver runs this NPC: its seat is the server's own, from its data at its first look (seatdata.rs), a game's word on it is refused",
        }
    }
}

/// (r912) THE INTAKE RULE of the state pipe's server classes (`statepipe::Ctx::server_sim`): the subject's actor state is the
/// server's when a server driver runs it, and an NPC's SEAT (`furn`) and DEATH (r939) are the server's always.
pub fn server_owns(cls: &str, server_runs: bool) -> bool {
    server_runs || matches!(cls, "furn" | "death")
}

/// (r904, 12-21) `SK_SPLIT_SEAT_REFUSED` (default on; 0: off): an NPC the start saves disagree on (savetruth.rs `Answers::split`) is
/// where the SERVER has it, and so is its seat: a game's seat word on it is refused like one on an NPC the server runs, never the
/// "owner's word". Build 457's probe savetruth-split-npc (out/reports/r902/logs/st/server.log 4137): the server had Hilde 00035534 in
/// her house, each game's engine sat its own copy on her chair outside and stood it up again, and `adopted: seat 00035534 from #3:
/// game-run, its owner's word taken` ledgered a game's report of an NPC no game may run.
pub fn split_seat_refused_on() -> bool {
    std::env::var("SK_SPLIT_SEAT_REFUSED").map_or(true, |v| v.trim() != "0") // (r904, 12-21)
}

/// (r904, `split_seat_refused_on`) Whether an NPC's seat is the server's to say: it runs the NPC, or its saves split (the server places it).
pub fn server_decides_seat(on: bool, server_runs: bool, saves_split: bool) -> bool {
    server_runs || (on && saves_split)
}

/// (r912) Why a game's seat claim is refused (it always is): `server_runs`: a driver has the NPC; `saves_split`: r904's class.
pub fn seat_claim(server_runs: bool, saves_split: bool) -> SeatClaim {
    if server_runs {
        SeatClaim::ServerRuns
    } else if saves_split {
        SeatClaim::SavesSplit
    } else {
        SeatClaim::ServersData
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_strict_story_quests_are_the_main_quest_ms13_and_world_encounters() {
        for q in ["MQ101", "MQ101DragonAttack", "MQ102A", "MQ105Ustengrav", "MQ201Party", "MQ305", "MS13", "WEJS21", "WERoad07", "WE100", "WIAssaultRemember", "WICastMagic04"] {
            assert!(strict_story_edid(q), "{q}");
        }
        for q in ["MS14", "Favor013", "SolitudeOpening", "TG01", "dunValtheimKeepQST", "WeddingCeremony", "DLC2CultistAmbush"] {
            assert!(!strict_story_edid(q), "{q}");
        }
    }

    #[test]
    fn a_refusal_is_logged_once_per_subject_and_counted() {
        let mut r = Refusals::default();
        let first = r.note("story", "MQ101DragonAttack 25", 2, true, "a game's report");
        assert_eq!(first.as_deref(), Some("strict: REFUSED story MQ101DragonAttack 25 from #2: a game's report"));
        assert!(r.note("story", "MQ101DragonAttack 25", 3, true, "again").is_none(), "once per subject");
        assert!(r.note("death", "0001A2B3", 1, false, "log-only").unwrap().starts_with("strict: LOGGED death 0001A2B3 from #1"));
        assert_eq!(r.tally("story"), Tally { refused: 2, logged: 0, refused_subjects: 1, logged_subjects: 0, excepted: 0, excepted_subjects: 0 });
        assert_eq!(r.summary().unwrap(), "strict: summary: death refused 0 (0 subjects) logged 1 (1 subjects), story refused 2 (1 subjects) logged 0 (0 subjects)");
        assert!(Refusals::default().summary().is_none());
    }

    #[test]
    fn an_exception_is_logged_every_time_and_counted_in_the_summary() {
        let mut r = Refusals::default();
        assert_eq!(r.note_exception("story", "MQ104 180", 2, "why"), "strict: EXCEPTION story MQ104 180 from #2: why");
        assert_eq!(r.note_exception("story", "MQ104 180", 3, "why"), "strict: EXCEPTION story MQ104 180 from #3: why", "every time");
        r.note("story", "MQ104 170", 2, true, "refused");
        assert_eq!(r.summary().unwrap(), "strict: summary: story refused 1 (1 subjects) logged 0 (0 subjects) exception 2 (1 subjects)");
    }

    #[test]
    fn the_exceptions_table_parses_and_has_no_duplicates() {
        let rows = parse_story_exceptions(STORY_EXCEPTIONS_TXT).expect("parses");
        assert!(!rows.is_empty());
        let mut seen = std::collections::BTreeSet::new();
        for r in &rows {
            assert!(strict_story_edid(&r.edid), "{} is not a strict quest: it needs no exception", r.edid);
            assert!(seen.insert((r.edid.clone(), r.stage)), "duplicate row {} {}", r.edid, r.stage);
            assert!(r.package.starts_with("WP-"), "{} {}: the work package that removes it", r.edid, r.stage);
        }
        assert!(parse_story_exceptions("MQ101\tx\ta\tb\n").is_err());
        assert!(parse_story_exceptions("MQ101\t5\ta\n").is_err());
    }

    #[test]
    fn a_games_seat_claim_is_refused_on_a_server_run_npc_and_counted_with_its_class_on_a_game_run_one() {
        // (r912) every path is a refusal; the variant is only the reason counted. Before r912 the last two were `OwnersWord` (taken)
        assert_eq!(seat_claim(true, false), SeatClaim::ServerRuns);
        assert_eq!(seat_claim(true, true), SeatClaim::ServerRuns);
        assert_eq!(seat_claim(false, true), SeatClaim::SavesSplit, "(r904) build 457, Hilde: her saves split");
        assert_eq!(seat_claim(false, false), SeatClaim::ServersData, "an NPC no driver runs and the saves agree on: the removed row's path");
        for c in [SeatClaim::ServerRuns, SeatClaim::SavesSplit, SeatClaim::ServersData] {
            assert!(c.why().contains("a game's word on it is refused"), "{c:?}");
        }
        // the state pipe's intake bit: a seat is the server's whoever runs the NPC; another actor class only on a driver's NPC
        assert!(server_owns("furn", false) && server_owns("furn", true) && server_owns("equip", true) && !server_owns("equip", false) && server_owns("death", false));
        // (r904's switch still names its class; it no longer decides whether the claim is taken)
        assert!(server_decides_seat(true, false, true) && !server_decides_seat(false, false, true));
        let mut r = Refusals::default();
        r.refuse("seat", "00013486", 2, "the server runs this NPC");
        r.refuse("seat", "00013486", 3, "the server runs this NPC");
        r.log_only("seat", "000977F6", 1, "game-run: a foe of the players");
        let t = r.tally("seat");
        assert_eq!((t.refused, t.refused_subjects, t.logged, t.logged_subjects), (2, 1, 1, 1));
    }
}
