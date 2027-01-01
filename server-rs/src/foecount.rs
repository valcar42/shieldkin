//! (round 436, the server-run-foes plan's slice 0) Two measurements, read-only: they change no behaviour.
//!
//! (a) **Fight starts by origin** (`Starts`): a fight a game's engine began and the server then took (`fights.rs` `on_owner_combat`,
//! `on_owner_target`, `take_ally`, `take_npc_fight`: all four begin with a game's report) against a fight the server began itself
//! (the story, a party blow, a player back in reach, its own detection). In-game on 2026-12-07: 337 of 497 starts were adopted.
//!
//! (b) **The foe census** (`FoeCensus`): the NPCs a game's engine runs *because they are foes of the players*, by why the server
//! does not run them: an exterior foe the regions skip (main.rs's `skip` closure), or an interior's foe its region's hand-over
//! refused (interiors.rs `region_runs`: no leaf for its procedure, a package the server cannot decide, the cap).
//!
//! Both print one line with `key=value` fields in a fixed order, for a script's grep:
//!
//! ```text
//! foe starts: total=T game=G server=S adopted_combat=a adopted_target=b game_ally=c game_npc_fight=d
//! foe census: total=N exterior_foe=a interior_unsupported_procedure=b interior_undecidable_package=c interior_cap=d interior_other=e other=f
//! ```
//!
//! `game` = `adopted_combat + adopted_target + game_ally + game_npc_fight`; the audit's "adopted" (68%) is the first two. At shutdown
//! the same two lines are printed with the prefix `summary: ` (the census then counts each distinct foe once, by its last reason).

use std::collections::{BTreeMap, BTreeSet};

/// Who began a fight.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Origin {
    /// a game's NPC batch had it in combat (`on_owner_combat`): "(adopted)"
    AdoptedCombat,
    /// a game's engine turned it on a player (`on_owner_target`): "(adopted)"
    AdoptedTarget,
    /// a game's engine had a friend of the party in combat beside a foe the server fights (`take_ally`)
    GameAlly,
    /// a game's engine had it fighting another NPC (`take_npc_fight`)
    GameNpcFight,
    /// the server's own rule (the story, a party blow, a player back in reach, its detection)
    Server,
}

impl Origin {
    /// The origin of a start by the reason `Fights::start` was given (its `why`): every start from a game's report says
    /// "its owner's engine ...".
    pub fn of_why(why: &str) -> Origin {
        if why.starts_with("its owner's engine saw it turn") {
            Origin::AdoptedTarget
        } else if why.contains("beside a friend") {
            Origin::GameAlly
        } else if why.starts_with("its owner's engine") {
            Origin::AdoptedCombat
        } else {
            Origin::Server
        }
    }

    /// The origin a server log's line names, if the line is a fight's start (`fights: F starts its fight (why)`, and the two lines of
    /// `take_ally` / `take_npc_fight`): the form and who began it. For a recorded run's log (legreplay.rs).
    pub fn of_log_line(line: &str) -> Option<(u32, Origin)> {
        let rest = line.strip_prefix("fights: ")?;
        let form = u32::from_str_radix(rest.get(..8)?, 16).ok()?;
        if let Some((_, why)) = rest.split_once(" starts its fight (") {
            return Some((form, Origin::of_why(why)));
        }
        if rest.contains("on the party's side (its owner's engine had it in combat") {
            return Some((form, Origin::GameAlly));
        }
        if rest.contains(": an NPC fight, the server's from now") {
            return Some((form, Origin::GameNpcFight));
        }
        None
    }

    pub fn by_game(self) -> bool {
        self != Origin::Server
    }
}

/// Fight starts counted by origin.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Starts {
    by: BTreeMap<Origin, u64>,
    /// the server-begun starts by their reason
    pub server_why: BTreeMap<String, u64>,
    /// the forms a game began a fight for, and those the server began one for
    pub game_forms: BTreeSet<u32>,
    pub server_forms: BTreeSet<u32>,
}

impl Starts {
    pub fn note(&mut self, form: u32, origin: Origin, why: &str) {
        *self.by.entry(origin).or_default() += 1;
        if origin.by_game() {
            self.game_forms.insert(form);
        } else {
            self.server_forms.insert(form);
            *self.server_why.entry(why.chars().take(60).collect()).or_default() += 1;
        }
    }

    /// A start `Fights::start` made, by its `why`.
    pub fn note_why(&mut self, form: u32, why: &str) {
        self.note(form, Origin::of_why(why), why);
    }

    pub fn of(&self, o: Origin) -> u64 {
        self.by.get(&o).copied().unwrap_or(0)
    }

    pub fn game(&self) -> u64 {
        self.by.iter().filter(|(o, _)| o.by_game()).map(|(_, n)| n).sum()
    }

    /// The audit's number: begun by a game's engine and adopted as a fight on the players.
    pub fn adopted(&self) -> u64 {
        self.of(Origin::AdoptedCombat) + self.of(Origin::AdoptedTarget)
    }

    pub fn server(&self) -> u64 {
        self.of(Origin::Server)
    }

    pub fn total(&self) -> u64 {
        self.by.values().sum()
    }

    /// The forms a game began a fight for that the server (`mine`) never began one for: fights the server could only learn of
    /// from a game's report. The headless proxy: a replay has no game's engine, so this is what it leaves to one.
    pub fn left_to_a_game(&self, mine: &Starts) -> Vec<u32> {
        self.game_forms.difference(&mine.server_forms).copied().collect()
    }

    /// `foe starts: total=T game=G server=S adopted_combat=a adopted_target=b game_ally=c game_npc_fight=d`
    pub fn line(&self) -> String {
        format!(
            "foe starts: total={} game={} server={} adopted_combat={} adopted_target={} game_ally={} game_npc_fight={}",
            self.total(),
            self.game(),
            self.server(),
            self.of(Origin::AdoptedCombat),
            self.of(Origin::AdoptedTarget),
            self.of(Origin::GameAlly),
            self.of(Origin::GameNpcFight)
        )
    }
}

/// Why a game's engine runs a foe of the players. The order is the line's.
pub const REASONS: [&str; 6] = ["exterior_foe", "interior_unsupported_procedure", "interior_undecidable_package", "interior_cap", "interior_other", "other"];

/// The reason of the census for a game-run foe: `class` is main.rs's `npc_run_class` (or a region's refusal for an exterior), and
/// `refusal` its interior region's last refusal (`Interiors::refusal_of`: `region_runs`'s words). None: the server runs it (a fight).
pub fn foe_reason(class: &str, refusal: Option<&str>) -> Option<&'static str> {
    if class == "a fight" {
        return None;
    }
    if class.contains("a foe of the players") {
        return Some("exterior_foe");
    }
    if class.starts_with("its interior's region has not taken it") {
        return Some(match refusal {
            Some(w) if w.contains("(the cap)") => "interior_cap",
            Some(w) if w.contains("cannot be decided") || w.contains("no package fits") || w.contains("the conditions read") || w.contains("no package list") || w.contains("package selection refused") => {
                "interior_undecidable_package"
            }
            Some(w) if w.starts_with("its package's procedure") => "interior_unsupported_procedure",
            _ => "interior_other",
        });
    }
    if class.starts_with("no region for its interior") {
        return Some("interior_cap");
    }
    if class.starts_with("its interior's region is being built") {
        return Some("interior_other");
    }
    Some("other")
}

/// The foe census: one line a pass of the census, and each distinct foe's last reason for the summary.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FoeCensus {
    pub seen: BTreeMap<u32, &'static str>,
    pub lines: u64,
}

fn census_fields(count: impl Fn(&str) -> usize) -> String {
    let total: usize = REASONS.iter().map(|r| count(r)).sum();
    let mut s = format!("foe census: total={total}");
    for r in REASONS {
        s.push_str(&format!(" {r}={}", count(r)));
    }
    s
}

impl FoeCensus {
    /// One pass: the game-run foes now, each with its reason. The line for the log.
    pub fn pass(&mut self, now: &[(u32, &'static str)]) -> String {
        self.lines += 1;
        for &(f, r) in now {
            self.seen.insert(f, r);
        }
        census_fields(|r| now.iter().filter(|x| x.1 == r).count())
    }

    /// The summary: each distinct foe once, by its last reason.
    pub fn summary(&self) -> String {
        census_fields(|r| self.seen.values().filter(|x| **x == r).count())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_is_counted_by_who_began_it() {
        let mut s = Starts::default();
        s.note_why(0x9B0DD, "its owner's engine has it fighting");
        s.note_why(0x9B0DB, "its owner's engine saw it turn on a player");
        s.note_why(0x9B0DC, "its owner's engine has it fighting beside a friend the server fights");
        s.note(0x1A66E, Origin::GameNpcFight, "");
        s.note_why(0x3BF3D, "a player's blow on a streamed NPC");
        s.note_why(0x3BF3D, "the story enabled it");
        assert_eq!(s.line(), "foe starts: total=6 game=4 server=2 adopted_combat=1 adopted_target=1 game_ally=1 game_npc_fight=1");
        assert_eq!((s.adopted(), s.server()), (2, 2));
        // the headless proxy: a recorded run's game-begun fights the replay's server never began itself
        let mut mine = Starts::default();
        mine.note_why(0x9B0DB, "the story enabled it");
        assert_eq!(s.left_to_a_game(&mine), vec![0x1A66E, 0x9B0DC, 0x9B0DD]);
    }

    #[test]
    fn a_recorded_logs_start_lines_name_their_origin() {
        let l = |s: &str| Origin::of_log_line(s);
        assert_eq!(l("fights: 0009B0DD starts its fight (its owner's engine has it fighting)"), Some((0x9B0DD, Origin::AdoptedCombat)));
        assert_eq!(l("fights: 0009B0DD starts its fight (its owner's engine saw it turn on a player) on #2"), Some((0x9B0DD, Origin::AdoptedTarget)));
        assert_eq!(l("fights: 0003BF3D starts its fight (a player's blow on a streamed NPC) on #1"), Some((0x3BF3D, Origin::Server)));
        assert_eq!(l("fights: 0001A66E (base 00013BA1) fights the server's 0009B0DD on the party's side (its owner's engine had it in combat beside it): the server's from now"), Some((0x1A66E, Origin::GameAlly)));
        assert_eq!(l("fights: 000C56A4 (base 000C56A1) fights 0001A66E 300 apart, a player loading the place (its owner's target): an NPC fight, the server's from now, both sides"), Some((0xC56A4, Origin::GameNpcFight)));
        assert_eq!(l("fights: divergence: 0009B0DD: its owner's engine has it fighting before the server did (adopted)"), None);
        assert_eq!(l("fights: 0009B0DD's fight is over: nobody left within 4000"), None);
    }

    #[test]
    fn the_foe_census_names_each_reason() {
        let int = "its interior's region has not taken it (the hand-over's rule)";
        assert_eq!(foe_reason("a fight", None), None);
        assert_eq!(foe_reason("the region: a foe of the players: its fights are fights.rs's", None), Some("exterior_foe"));
        assert_eq!(foe_reason(int, Some("its package's procedure Guard (the region's runner has no leaf for it)")), Some("interior_unsupported_procedure"));
        assert_eq!(foe_reason(int, Some("its package cannot be decided: no package fits")), Some("interior_undecidable_package"));
        assert_eq!(foe_reason(int, Some("the conditions read what the server doesn't know: GetActorValue")), Some("interior_undecidable_package"));
        assert_eq!(foe_reason(int, Some("the region drives 64 already (the cap)")), Some("interior_cap"));
        assert_eq!(foe_reason(int, None), Some("interior_other"));
        assert_eq!(foe_reason("no region for its interior (the cap, or no player there)", None), Some("interior_cap"));
        assert_eq!(foe_reason("an exterior actor the region has not adopted (its placed cell is not loaded)", None), Some("other"));
        let mut c = FoeCensus::default();
        assert_eq!(
            c.pass(&[(1, "exterior_foe"), (2, "exterior_foe"), (3, "interior_cap")]),
            "foe census: total=3 exterior_foe=2 interior_unsupported_procedure=0 interior_undecidable_package=0 interior_cap=1 interior_other=0 other=0"
        );
        c.pass(&[(3, "interior_undecidable_package"), (4, "other")]);
        assert_eq!(c.summary(), "foe census: total=4 exterior_foe=2 interior_unsupported_procedure=0 interior_undecidable_package=1 interior_cap=0 interior_other=0 other=1");
    }
}
