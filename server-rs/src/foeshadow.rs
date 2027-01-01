//! (round 436, the server-run-foes plan's slice 1) The shadow start: for each foe a game's engine still runs, the moment the server
//! WOULD have started its fight and on whom, compared with the start a game's report then makes (the adoption, fights.rs
//! `on_owner_combat` / `on_owner_target`). **Read-only**: it starts nothing, changes no state of the server's and sends nothing; it
//! reads `&Fights` and what the owner table holds, keeps its own notes, and returns log lines. `SK_FOE_SHADOW` (default on; 0: off).
//!
//! **What it computes, and from what.** A game-run foe has no body on the server, so the region's full detection (simhost.rs
//! `detect`: the level from light, sneak, movement, the view cone and line of sight, AI.md 11) cannot be run for it: the server has
//! no collision around it, no light for its cell, not its heading, and a player's sneak state only inside a region. The shadow uses
//! what the server does hold, and invents nothing:
//!  - the foe's place: its owner game's last NPC batch (`age` seconds old; a report older than `STALE` is not used);
//!  - each player's place: that game's pose stream;
//!  - the engine's detection distance cutoff for the space (`detection::max_distance`, AI.md 11.1: beyond it nothing is detected);
//!  - the attack-on-sight rule (AI.md 19.3) as fights.rs has it (`Fights::attacks_players_on_sight`: its record's aggression and
//!    factions, and what the story's scripts changed).
//!
//! The would-be start is: the foe attacks players on sight, and a player is in its space within the cutoff; on the nearest such
//! player. **Assumed, not decompiled** (AI.md 19.9: the call that turns detection into StartCombat is missing): that a fight starts
//! at the first moment of detection with no delay, and that inside the cutoff a player is detected (no sneak, light, cone or line
//! of sight). So the shadow can only be early, never late, where its inputs are right; the comparison's time difference measures
//! that, and its agreement number tests the assumption in game.
//!
//! Log lines (fixed `key=value` fields):
//!
//! ```text
//! fights: shadow: FFFFFFFF would start on #N at t=T.T (dist=D cutoff=C report_age=A.AA)
//! fights: shadow: FFFFFFFF adopted at t=T.T (combat|target) on #N|#?: predicted=yes|no same_player=yes|no|unknown dt=S.S verdict=agree|early|other_player|missed[ why]
//! fights: shadow: FFFFFFFF would-be start lapsed at t=T.T after S.S s: no game started it
//! foe shadow: adopted=A predicted=P agree=G early=E other_player=O missed=M shadow_only=S server_started=V tolerance_s=5.0 agreement_pct=X.X
//! ```
//!
//! `dt` = the adoption's time minus the would-be start's (positive: the shadow was first). `agree`: the same NPC, the same player
//! (or the report named none: `on_owner_combat`), and `0 <= dt <= TOLERANCE`. `agreement_pct` = agree / adopted (the plan's bar: 95).

use crate::fights::Fights;
use std::collections::BTreeMap;

/// A prediction agrees with the game's start when it came at most this long before it (seconds of the fights' clock).
pub const TOLERANCE: f64 = 5.0;
/// An owner's report older than this is no place to compute from (the owner went quiet: ownership.rs hands it on after 1 s).
pub const STALE: f64 = 2.0;

pub fn shadow_on() -> bool {
    std::env::var("SK_FOE_SHADOW").map_or(true, |v| v != "0")
}

/// A foe a game's engine runs, as its owner last reported it.
#[derive(Clone, Copy, Debug)]
pub struct Reported {
    pub form: u32,
    pub space: u32,
    pub pos: [f32; 3],
    /// seconds since that report
    pub age: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tally {
    pub adopted: u64,
    pub predicted: u64,
    pub agree: u64,
    pub early: u64,
    pub other_player: u64,
    pub missed: u64,
    pub shadow_only: u64,
    pub server_started: u64,
}

#[derive(Clone, Debug)]
struct Would {
    at: f64,
    on: u16,
}

#[derive(Debug, Default)]
pub struct Shadow {
    pub on: bool,
    would: BTreeMap<u32, Would>,
    /// why the last look at a foe predicted nothing (for a missed start's line)
    quiet: BTreeMap<u32, String>,
    pub tally: Tally,
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

impl Shadow {
    pub fn new(on: bool) -> Shadow {
        Shadow { on, ..Shadow::default() }
    }

    /// One look (main.rs, with the census's cadence or faster): every game-run actor `reported`, against the players as the fights
    /// have them. Returns the log lines; changes nothing but its own notes.
    pub fn observe(&mut self, fights: &Fights, reported: &[Reported], now: f64) -> Vec<String> {
        let mut log = Vec::new();
        if !self.on {
            return log;
        }
        let players = fights.player_poses();
        let mut holds: BTreeMap<u32, ()> = BTreeMap::new();
        for r in reported {
            if r.form >= 0xFF00_0000 || r.space == 0 || fights.drives(r.form) {
                continue;
            }
            if r.age > STALE {
                self.quiet.insert(r.form, format!("its owner's report is {:.1} s old", r.age));
                continue;
            }
            if !fights.attacks_players_on_sight(r.form) {
                self.quiet.insert(r.form, "it does not attack players on sight (AI.md 19.3)".into());
                continue;
            }
            let cutoff = fights.sight_cutoff(r.space);
            let near = players.iter().filter(|p| p.1 == r.space).map(|p| (p.0, dist(p.2, r.pos))).min_by(|a, b| a.1.total_cmp(&b.1));
            match near {
                Some((who, d)) if d <= cutoff => {
                    holds.insert(r.form, ());
                    self.quiet.remove(&r.form);
                    if !self.would.contains_key(&r.form) {
                        self.would.insert(r.form, Would { at: now, on: who });
                        log.push(format!("fights: shadow: {:08X} would start on #{who} at t={now:.1} (dist={d:.0} cutoff={cutoff:.0} report_age={:.2})", r.form, r.age));
                    }
                }
                Some((who, d)) => {
                    self.quiet.insert(r.form, format!("the nearest player #{who} was {d:.0} off, beyond the cutoff {cutoff:.0}"));
                }
                None => {
                    self.quiet.insert(r.form, "no player in its space".into());
                }
            }
        }
        // a would-be start whose condition no longer holds: the server began that fight itself (a blow, the story), or nobody did
        let gone: Vec<u32> = self.would.keys().copied().filter(|f| !holds.contains_key(f)).collect();
        for f in gone {
            let w = self.would.remove(&f).unwrap();
            if fights.drives(f) {
                self.tally.server_started += 1;
            } else {
                self.tally.shadow_only += 1;
                log.push(format!("fights: shadow: {f:08X} would-be start lapsed at t={now:.1} after {:.1} s: no game started it", now - w.at));
            }
        }
        log
    }

    /// A game's report began `form`'s fight and the server adopted it, on `target` if the report named a player.
    pub fn adopted(&mut self, form: u32, target: Option<u16>, now: f64) -> Vec<String> {
        if !self.on {
            return Vec::new();
        }
        self.tally.adopted += 1;
        let kind = if target.is_some() { "target" } else { "combat" };
        let on = target.map_or("#?".to_string(), |t| format!("#{t}"));
        let line = match self.would.remove(&form) {
            Some(w) => {
                self.tally.predicted += 1;
                let dt = now - w.at;
                let same = target.map(|t| t == w.on);
                let verdict = if same == Some(false) {
                    self.tally.other_player += 1;
                    "other_player"
                } else if (0.0..=TOLERANCE).contains(&dt) {
                    self.tally.agree += 1;
                    "agree"
                } else {
                    self.tally.early += 1;
                    "early"
                };
                let same = match same {
                    Some(true) => "yes",
                    Some(false) => "no",
                    None => "unknown",
                };
                format!("fights: shadow: {form:08X} adopted at t={now:.1} ({kind}) on {on}: predicted=yes same_player={same} dt={dt:.1} verdict={verdict}")
            }
            None => {
                self.tally.missed += 1;
                let why = self.quiet.remove(&form).unwrap_or_else(|| "the shadow never saw it reported".into());
                format!("fights: shadow: {form:08X} adopted at t={now:.1} ({kind}) on {on}: predicted=no same_player=unknown dt=0.0 verdict=missed ({why})")
            }
        };
        vec![line]
    }

    /// The summary line (the would-be starts still standing count as the shadow's alone).
    pub fn summary(&self) -> String {
        let t = &self.tally;
        let pct = if t.adopted == 0 { 0.0 } else { 100.0 * t.agree as f64 / t.adopted as f64 };
        format!(
            "foe shadow: adopted={} predicted={} agree={} early={} other_player={} missed={} shadow_only={} server_started={} tolerance_s={TOLERANCE:.1} agreement_pct={pct:.1}",
            t.adopted,
            t.predicted,
            t.agree,
            t.early,
            t.other_player,
            t.missed,
            t.shadow_only + self.would.len() as u64,
            t.server_started
        )
    }
}

/// A game's report handed to the fights (`report`: `on_owner_combat` or `on_owner_target`), with the shadow told when it began a
/// fight (the starts' count by a game went up: foecount.rs). The fights' outputs are returned untouched; the lines are the log's.
pub fn adopting<T>(shadow: &mut Shadow, fights: &mut Fights, form: u32, target: Option<u16>, now: f64, report: impl FnOnce(&mut Fights) -> T) -> (T, Vec<String>) {
    let before = fights.starts.adopted();
    let out = report(fights);
    let lines = if fights.starts.adopted() > before { shadow.adopted(form, target, now) } else { Vec::new() };
    (out, lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fights::{Data, Out, PLAYER_TARGET};
    use std::collections::BTreeMap as Map;

    const CAMP: u32 = 0x3C;
    const BANDIT: u32 = 0x0003_9F01;
    const BANDIT_BASE: u32 = 0x0003_9F00;
    const FARMER: u32 = 0x0001_3480;
    const FARMER_BASE: u32 = 0x0001_347F;
    // assault.txt lines (the catalogue's format): a bandit (aggression 1, BanditFaction, an enemy of PlayerFaction) and a farmer
    // (aggression 0, no enemy of the players)
    const DATA: &str = "AI 00039F00 agg=1 conf=3 energy=50 moral=3 mood=0 assist=0 radius=0 warn=0 warnattack=0 attack=0 tplt=00000000 tflags=0000
NF 00039F00 crime=00000000 factions=0001BCC0:0
AI 0001347F agg=0 conf=2 energy=50 moral=3 mood=0 assist=0 radius=0 warn=0 warnattack=0 attack=0 tplt=00000000 tflags=0000
NF 0001347F crime=00000000 factions=00013481:0
AI 00000007 agg=0 conf=0 energy=50 moral=3 mood=0 assist=0 radius=0 warn=0 warnattack=0 attack=0 tplt=00000000 tflags=0000
NF 00000007 crime=00000000 factions=00000DB1:0
FR 0001BCC0 00000DB1 0 1
FR 00000DB1 0001BCC0 0 1
";

    fn fights() -> Fights {
        let mut refs = Map::new();
        refs.insert(BANDIT, (BANDIT_BASE, [3000.0, 0.0, 0.0]));
        refs.insert(FARMER, (FARMER_BASE, [3000.0, 300.0, 0.0]));
        let data = Data { assault: Some(std::sync::Arc::new(sk_sim::ai::assault::Catalog::parse(DATA))), refs, flat: true, ..Data::default() };
        Fights::new(true, data)
    }

    fn at(form: u32, x: f32) -> Reported {
        Reported { form, space: CAMP, pos: [x, 0.0, 0.0], age: 0.1 }
    }

    /// The scenario: two players walk up the road to a bandit and a farmer their games run; inside the cutoff the owner's engine
    /// has the bandit fighting (its batch's combat flag), the server adopts it and fights it for a while. Everything the fights
    /// produced (every `Out`, in order) and their state at the end, with the shadow's lines beside.
    fn scenario(shadow_on: bool, report_at: f64, target: Option<u16>) -> (String, Vec<String>, Shadow) {
        let mut f = fights();
        let mut s = Shadow::new(shadow_on);
        let (mut ledger, mut lines) = (Vec::<Out>::new(), Vec::new());
        let cutoff = f.sight_cutoff(CAMP);
        let mut reported = false;
        for k in 0..600 {
            let now = k as f64 / 10.0;
            // the party walks +x at 400 a second from 9000 short of the bandit
            let x = -6000.0 + 400.0 * now as f32;
            f.pose(1, CAMP, [x.min(2600.0), 0.0, 0.0]);
            f.pose(2, CAMP, [(x - 300.0).min(2300.0), 100.0, 0.0]);
            let seen: Vec<Reported> = [BANDIT, FARMER].into_iter().filter(|&n| !f.drives(n)).map(|n| at(n, 3000.0)).collect();
            lines.extend(s.observe(&f, &seen, now));
            if now >= report_at && !reported {
                reported = true;
                let (o, l) = adopting(&mut s, &mut f, BANDIT, target, now, |f| match target {
                    Some(t) => f.on_owner_target(BANDIT, (PLAYER_TARGET | t as u32) as i32, Some((CAMP, [3000.0, 0.0, 0.0])), now),
                    None => f.on_owner_combat(BANDIT, CAMP, [3000.0, 0.0, 0.0], now),
                });
                ledger.extend(o);
                lines.extend(l);
            }
            ledger.extend(f.advance(now));
        }
        assert!(cutoff > 1000.0 && reported);
        (format!("{ledger:?} | {:?} | {} | hp {:?} at {:?}", f.stats, f.starts.line(), f.health_of(BANDIT), f.pos_of(BANDIT)), lines, s)
    }

    /// A hostile game-run NPC and a player come within detection: the shadow logs the would-be start, and the game's start after it
    /// is compared (the same NPC, the time difference). The neutral farmer beside it: no line at all.
    #[test]
    fn a_hostile_game_run_npc_gets_a_would_be_start_a_neutral_one_none() {
        let cutoff = fights().sight_cutoff(CAMP) as f64;
        // the party reaches the cutoff when 3000 - x = cutoff (the lead player), x = -6000 + 400 t
        let t_in = (9000.0 - cutoff) / 400.0;
        let (_, lines, s) = scenario(true, t_in + 2.0, None);
        let would: Vec<&String> = lines.iter().filter(|l| l.contains("would start")).collect();
        assert_eq!(would.len(), 1, "{lines:#?}");
        assert!(would[0].starts_with(&format!("fights: shadow: {BANDIT:08X} would start on #1 at t=")), "{}", would[0]);
        assert!(!lines.iter().any(|l| l.contains(&format!("{FARMER:08X}"))), "the farmer attacks nobody on sight: no line {lines:#?}");
        let cmp = lines.iter().find(|l| l.contains("adopted at")).expect("the comparison");
        assert!(cmp.contains("(combat) on #?: predicted=yes same_player=unknown dt=") && cmp.ends_with("verdict=agree"), "{cmp}");
        let dt: f64 = cmp.split("dt=").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap();
        assert!((dt - 2.0).abs() <= 0.2, "the game's start came 2 s after the shadow's: {cmp}");
        assert_eq!(s.tally, Tally { adopted: 1, predicted: 1, agree: 1, ..Tally::default() });
        assert_eq!(s.summary(), "foe shadow: adopted=1 predicted=1 agree=1 early=0 other_player=0 missed=0 shadow_only=0 server_started=0 tolerance_s=5.0 agreement_pct=100.0");
    }

    /// The comparison's other verdicts: a start long after the prediction (early), on another player than predicted, one the
    /// shadow never predicted (missed), and a prediction no game followed (the shadow's alone).
    #[test]
    fn the_comparison_names_early_other_player_missed_and_shadow_only() {
        let cutoff = fights().sight_cutoff(CAMP) as f64;
        let t_in = (9000.0 - cutoff) / 400.0;
        let (_, lines, s) = scenario(true, t_in + 9.0, None);
        assert!(lines.iter().any(|l| l.ends_with("verdict=early")), "{lines:#?}");
        assert_eq!((s.tally.early, s.tally.agree), (1, 0));
        let (_, lines, s) = scenario(true, t_in + 1.0, Some(2));
        assert!(lines.iter().any(|l| l.contains("(target) on #2: predicted=yes same_player=no") && l.ends_with("verdict=other_player")), "{lines:#?}");
        assert_eq!(s.tally.other_player, 1);
        // the owner's engine starts it while the party is still beyond the cutoff (a save loaded mid-fight, on_owner_target)
        let (_, lines, s) = scenario(true, 1.0, Some(1));
        assert!(lines.iter().any(|l| l.contains("predicted=no") && l.contains("verdict=missed (the nearest player #1 was") && l.contains("beyond the cutoff")), "{lines:#?}");
        assert_eq!((s.tally.missed, s.tally.predicted), (1, 0));
        // a foe the shadow would start that no game ever reports fighting, and the party walks away
        let f = {
            let mut f = fights();
            f.pose(1, CAMP, [2000.0, 0.0, 0.0]);
            f
        };
        let mut s = Shadow::new(true);
        assert_eq!(s.observe(&f, &[at(BANDIT, 3000.0)], 1.0).len(), 1);
        assert!(s.observe(&f, &[at(BANDIT, 3000.0)], 2.0).is_empty(), "said once");
        assert!(s.observe(&f, &[Reported { age: 30.0, ..at(BANDIT, 3000.0) }], 3.0)[0].contains("lapsed at t=3.0 after 2.0 s: no game started it"));
        assert!(s.summary().contains("shadow_only=1"));
    }

    /// Strictly read-only: the same scenario with the shadow on and off gives the same ledger (every output of the fights, in
    /// order, their counters, the foe's health and place), and off it says nothing.
    #[test]
    fn the_ledger_is_identical_with_the_shadow_on_or_off() {
        let cutoff = fights().sight_cutoff(CAMP) as f64;
        let t_in = (9000.0 - cutoff) / 400.0;
        let (on, lines_on, _) = scenario(true, t_in + 2.0, None);
        let (off, lines_off, s_off) = scenario(false, t_in + 2.0, None);
        assert!(on.len() > 2000 && on.contains("Combat"), "a real fight ran: {} bytes", on.len());
        assert!(on == off, "the shadow changed the fights' ledger");
        assert!(!lines_on.is_empty() && lines_off.is_empty());
        assert_eq!(s_off.tally, Tally::default());
    }
}
