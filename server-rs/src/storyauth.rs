//! Story authority audit (docs/design/mq-run.md round 11): the server is the only story authority. A game's report that its own
//! engine reached a quest stage is a diagnostic, never the cause: "this game's engine reached X; the server's model has / hasn't".
//!
//! Every report is held `grace` seconds. If the server's own rule (a stage fragment, a scene phase, a line, a package fragment, a
//! trigger the poses cross) sets the stage in that time, the report was only early: the server's word stands and nothing is counted.
//! If not, the stage was **first reached by a game's report**: it is counted and listed (`story-authority:` lines in server.log; the
//! mq-run legs list them), and then either accepted (today's default, so no leg stalls on a missing setter) or, under
//! `--story-server-only` (all stages, or a list of `QUEST:STAGE`), refused: the server waits for its own rule.
//!
//! The list is the measured map of what the server cannot yet do; each stage leaves it when its setter lands, and is then turned
//! server-only. Pure logic here (unit tested); main.rs owns the wire, the ledger and the clock.
use std::collections::{BTreeMap, BTreeSet};

/// Which reported stages are refused (the server waits for its own rule).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ServerOnly {
    /// Every report is accepted when the server's rule has not set it in the grace (counted, listed).
    #[default]
    Off,
    /// Every report is refused.
    All,
    /// These (quest, stage) are refused; the rest accepted (and counted).
    Stages(BTreeSet<(u32, u16)>),
}

impl ServerOnly {
    pub fn refuses(&self, quest: u32, stage: u16) -> bool {
        match self {
            ServerOnly::Off => false,
            ServerOnly::All => true,
            ServerOnly::Stages(s) => s.contains(&(quest, stage)),
        }
    }

    /// These stages refused too (the ones a server mechanism owns: carts.rs RIDE_STAGES); `All` stays `All`.
    pub fn with(self, more: impl IntoIterator<Item = (u32, u16)>) -> ServerOnly {
        match self {
            ServerOnly::All => ServerOnly::All,
            ServerOnly::Off => ServerOnly::Stages(more.into_iter().collect()),
            ServerOnly::Stages(mut s) => {
                s.extend(more);
                ServerOnly::Stages(s)
            }
        }
    }

    /// `all`, or a comma list of `QUEST:STAGE` with QUEST an EDID (resolved by `edid`) or hex form id. Unknown names are returned.
    pub fn parse(spec: &str, edid: impl Fn(&str) -> Option<u32>) -> (ServerOnly, Vec<String>) {
        let spec = spec.trim();
        if spec.is_empty() || spec.eq_ignore_ascii_case("all") {
            return (ServerOnly::All, Vec::new());
        }
        let mut set = BTreeSet::new();
        let mut bad = Vec::new();
        for tok in spec.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            let parsed = tok.rsplit_once(':').and_then(|(q, s)| {
                let quest = edid(q).or_else(|| u32::from_str_radix(q.trim_start_matches("0x"), 16).ok())?;
                Some((quest, s.parse::<u16>().ok()?))
            });
            match parsed {
                Some(qs) => {
                    set.insert(qs);
                }
                None => bad.push(tok.to_string()),
            }
        }
        (ServerOnly::Stages(set), bad)
    }
}

/// A game's stage report waiting out the grace.
#[derive(Clone, Debug, PartialEq)]
pub struct Pending<P> {
    pub quest: u32,
    pub stage: u16,
    pub reporter: u16,
    pub at: f64,
    /// what main.rs needs to accept it later (the peer, the seq, the message bytes)
    pub ctx: P,
}

/// (r879, 12-20) The least grace a game's stage report waits for the server's own rule: the gym's 3 s (gym.sh, simrun.py). Before r879
/// the shipped binary's default was 0 s (a report judged, and a non-strict quest's accepted, the moment it arrived: before the server's
/// own rule could set the stage), while every leg and sim ran 3 s (r877's switch census: a ship-vs-leg difference). The server's
/// timing is its own now, whatever `--story-report-grace` says.
pub const MIN_GRACE: f64 = 3.0;

/// (r879, 12-20) `SK_REPORT_GRACE_FLOOR` (default on; 0: off, `--story-report-grace` taken as given, 0 s included).
pub fn grace_floor_on() -> bool {
    std::env::var("SK_REPORT_GRACE_FLOOR").map_or(true, |v| v.trim() != "0") // (r879, 12-20)
}

/// The grace the gate uses for a configured one (`MIN_GRACE` at least, with the floor on).
pub fn effective_grace(configured: f64, floor: bool) -> f64 {
    if floor { configured.max(MIN_GRACE) } else { configured }
}

/// What to do with a report whose grace is over.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict<P> {
    /// The server's own rule set it in the grace: the report was early. Nothing to do.
    Early { quest: u32, stage: u16, reporter: u16, by_s: f64 },
    /// The grace is over and the server has not set it: never adopted (r984); main.rs `stage_verdict` says which rule owes it.
    Unset(Pending<P>),
    /// First reached by a game's report; refused (--story-server-only): the server waits for its own rule.
    Refuse(Pending<P>),
    /// (strict.rs guard 1, 2026-12-07) A stage of a strict quest (main quest, MS13, WE*/WI*: `strict`): refused at once, no grace,
    /// never accepted. The server does nothing: the story stays where its own rules have it.
    Strict(Pending<P>),
}

#[derive(Debug, Default)]
pub struct Gate<P> {
    pub grace: f64,
    pub server_only: ServerOnly,
    /// (strict.rs guard 1) quests whose stages a game's report never sets (SK_STRICT_STORY=0: empty)
    pub strict: BTreeSet<u32>,
    pending: Vec<Pending<P>>,
    /// (quest, stage) -> first reporter, for every stage a game reported that the server has not set
    pub by_report: BTreeMap<(u32, u16), u16>,
    pub early: u64,
    pub refused: u64,
}

impl<P> Gate<P> {
    pub fn new(grace: f64, server_only: ServerOnly) -> Self {
        Gate { grace, server_only, strict: BTreeSet::new(), pending: Vec::new(), by_report: BTreeMap::new(), early: 0, refused: 0 }
    }

    /// A game reports (quest, stage), not yet done on the server. -> Some(verdict) at once (no grace), else held (None); a second
    /// report of a stage already held is dropped (the first reporter's stands).
    pub fn report(&mut self, quest: u32, stage: u16, reporter: u16, now: f64, ctx: P) -> Option<Verdict<P>> {
        if self.strict.contains(&quest) {
            // (strict.rs guard 1) no grace, never accepted: the story stays where the server's own rules have it
            self.by_report.entry((quest, stage)).or_insert(reporter);
            self.refused += 1;
            return Some(Verdict::Strict(Pending { quest, stage, reporter, at: now, ctx }));
        }
        if self.pending.iter().any(|p| p.quest == quest && p.stage == stage) {
            return None;
        }
        let p = Pending { quest, stage, reporter, at: now, ctx };
        if self.grace <= 0.0 {
            return Some(self.judge(p));
        }
        self.pending.push(p);
        None
    }

    /// Reports whose grace is over, judged against the server's model (`done`).
    pub fn due(&mut self, now: f64, done: impl Fn(u32, u16) -> bool) -> Vec<Verdict<P>> {
        let mut out = Vec::new();
        let mut keep = Vec::new();
        for p in std::mem::take(&mut self.pending) {
            if done(p.quest, p.stage) {
                self.early += 1;
                out.push(Verdict::Early { quest: p.quest, stage: p.stage, reporter: p.reporter, by_s: now - p.at });
            } else if now - p.at >= self.grace {
                out.push(self.judge(p));
            } else {
                keep.push(p);
            }
        }
        self.pending = keep;
        out
    }

    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    fn judge(&mut self, p: Pending<P>) -> Verdict<P> {
        self.by_report.entry((p.quest, p.stage)).or_insert(p.reporter);
        self.refused += 1;
        if self.server_only.refuses(p.quest, p.stage) { Verdict::Refuse(p) } else { Verdict::Unset(p) }
    }

    /// The refused reports whose stage the server's own rule has set since (`done`): they never set anything (the server waited for
    /// its rule and its rule came), so they leave the by-report list. -> [(quest, stage, first reporter)]. Mq-run round 48: MQ103 15,
    /// the lab trigger, refused from Freya's game and set by the server's own box test a few ticks later, was counted as by report.
    pub fn followed(&mut self, done: impl Fn(u32, u16) -> bool) -> Vec<(u32, u16, u16)> {
        let hit: Vec<(u32, u16, u16)> =
            self.by_report.iter().filter(|(&(q, s), _)| done(q, s)).map(|(&(q, s), &who)| (q, s, who)).collect();
        for &(q, s, _) in &hit {
            self.by_report.remove(&(q, s));
        }
        hit
    }

    /// (mq-run round 190) Whether a game's report of (quest, stage) was refused and is still listed (the server waits for its own rule).
    pub fn is_refused(&self, quest: u32, stage: u16) -> bool {
        self.by_report.contains_key(&(quest, stage))
    }

    /// Whether any refused report is listed (main.rs checks `followed` only then).
    pub fn any_refused(&self) -> bool {
        !self.by_report.is_empty()
    }

    /// `MQ104 48 (#1 accepted), MQ106 25 (#2 refused)` with `name` giving a quest's EDID.
    pub fn list(&self, name: impl Fn(u32) -> String) -> String {
        self.by_report
            .iter()
            .map(|(&(q, s), &who)| format!("{} {s} (#{who} refused)", name(q)))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn r879_the_ships_zero_grace_is_the_gyms_three() {
        assert_eq!(super::effective_grace(0.0, true), 3.0, "ship = leg");
        assert_eq!(super::effective_grace(5.0, true), 5.0);
        assert_eq!(super::effective_grace(0.0, false), 0.0, "the switch off: as given");
    }

    use super::*;

    #[test]
    fn a_mechanisms_stages_join_the_server_only_set() {
        let only = ServerOnly::Off.with([(0x3372B, 20), (0x3372B, 30)]);
        assert!(only.refuses(0x3372B, 20) && only.refuses(0x3372B, 30) && !only.refuses(0x3372B, 160));
        let (parsed, _) = ServerOnly::parse("3372B:160", |_| None);
        let only = parsed.with([(0x3372B, 20)]);
        assert!(only.refuses(0x3372B, 20) && only.refuses(0x3372B, 160), "the configured ones stay");
        assert_eq!(ServerOnly::All.with([(1, 1)]), ServerOnly::All);
    }

    #[test]
    fn a_strict_quests_report_is_refused_at_once_never_accepted() {
        let mut g: Gate<u8> = Gate::new(3.0, ServerOnly::Off);
        g.strict.insert(0x0002610C);
        // no grace: refused at the report, and again for a second reporter (the caller logs once per subject)
        assert!(matches!(g.report(0x0002610C, 25, 2, 0.0, 1), Some(Verdict::Strict(Pending { stage: 25, reporter: 2, .. }))));
        assert!(matches!(g.report(0x0002610C, 25, 3, 0.1, 2), Some(Verdict::Strict(_))));
        assert_eq!(g.pending(), 0);
        assert!(g.due(10.0, |_, _| false).is_empty(), "nothing held, nothing accepted after the grace");
        assert_eq!(g.refused, 2);
        assert_eq!(g.by_report.get(&(0x0002610C, 25)), Some(&2));
        // the server's own rule sets it later: it leaves the list (the stage is the server's)
        assert_eq!(g.followed(|q, s| (q, s) == (0x0002610C, 25)), vec![(0x0002610C, 25, 2)]);
        // a quest not on the list keeps the grace
        assert!(g.report(0x0003372B, 48, 1, 0.0, 3).is_none());
    }

    #[test]
    fn early_report_is_not_counted() {
        let mut g: Gate<()> = Gate::new(3.0, ServerOnly::Off);
        assert!(g.report(0x1, 10, 2, 0.0, ()).is_none());
        // the server's trigger rule sets it 0.4 s later: the report was only early
        let v = g.due(0.5, |q, s| (q, s) == (0x1, 10));
        assert!(matches!(v[..], [Verdict::Early { quest: 1, stage: 10, reporter: 2, .. }]));
        assert!(g.by_report.is_empty());
        assert_eq!((g.early, g.refused), (1, 0));
    }

    #[test]
    fn a_report_only_stage_is_listed_and_never_accepted() {
        let mut g: Gate<u8> = Gate::new(3.0, ServerOnly::Off);
        assert!(g.report(0x0003372B, 48, 1, 10.0, 7).is_none());
        assert!(g.report(0x0003372B, 48, 2, 10.2, 8).is_none(), "a second report of a held stage is dropped");
        assert!(g.due(12.0, |_, _| false).is_empty(), "still in the grace");
        let v = g.due(13.1, |_, _| false);
        assert!(matches!(&v[..], [Verdict::Unset(Pending { stage: 48, reporter: 1, ctx: 7, .. })]));
        assert_eq!(g.by_report.get(&(0x0003372B, 48)), Some(&1));
        assert_eq!(g.list(|_| "MQ104".into()), "MQ104 48 (#1 refused)");
        assert_eq!((g.pending(), g.refused), (0, 1));
    }

    #[test]
    fn a_refused_report_the_servers_rule_then_sets_leaves_the_list() {
        let (only, _) = ServerOnly::parse("MQ103:15", |e| (e == "MQ103").then_some(0x0002610D));
        let mut g: Gate<()> = Gate::new(0.0, only);
        assert!(matches!(g.report(0x0002610D, 15, 3, 0.0, ()), Some(Verdict::Refuse(_))));
        assert!(g.any_refused());
        assert!(g.followed(|_, _| false).is_empty(), "not set yet: still listed");
        assert_eq!(g.list(|_| "MQ103".into()), "MQ103 15 (#3 refused)");
        // the server's own box test sets it a few ticks later: the refused report set nothing, the stage is the server's
        assert_eq!(g.followed(|q, s| (q, s) == (0x0002610D, 15)), vec![(0x0002610D, 15, 3)]);
        assert!(g.by_report.is_empty() && !g.any_refused());
    }

    #[test]
    fn server_only_refuses_and_still_lists() {
        let (only, bad) = ServerOnly::parse("MQ104:48, 0002610C:25,bogus", |e| (e == "MQ104").then_some(0x0003372B));
        assert_eq!(bad, vec!["bogus".to_string()]);
        let mut g: Gate<()> = Gate::new(0.0, only);
        assert!(matches!(g.report(0x0003372B, 48, 1, 0.0, ()), Some(Verdict::Refuse(_))));
        assert!(matches!(g.report(0x0002610C, 25, 1, 0.0, ()), Some(Verdict::Refuse(_))));
        assert!(matches!(g.report(0x0002610C, 30, 1, 0.0, ()), Some(Verdict::Unset(_))), "not on the list: the caller names the rule");
        assert_eq!(g.refused, 3);
        assert_eq!(ServerOnly::parse("all", |_| None).0, ServerOnly::All);
        assert!(ServerOnly::All.refuses(5, 5) && !ServerOnly::Off.refuses(5, 5));
    }
}
