//! r542: the CLASS "the server assumes what it does not know", for the conditions it evaluates on the main-quest path. sk-papyrus
//! `Model::evaluate` passes a condition whose function it does not serve (or whose data the export lacks, or whose run-on it cannot
//! resolve) as TRUE. That is how MQ204 200's log entry 1 (GetItemCount Elder Scroll >= 1) ran its skip of MQ205 with no scroll (r540).
//!
//! This lists every such condition the path meets, at the places `Model::evaluate` is called with path data:
//! - `stage`: a path stage's log entries (`stage_entries_passing` / `fragment_runs`: which fragments a SetStage runs), on the player;
//! - `alias`: the fill conditions of the path quests' aliases (`find_matching` and the location-ref-type fill);
//! - `sm_start` / `sm_node`: a path quest's own Story Manager conditions and those of the Story Manager nodes (and their parents)
//!   that start it (`try_story_node`, the branch's `start_conditions`).
//!
//! Not here, by design: the dialogue infos, scene/phase and package conditions go through sk-sim's three-valued engine
//! (`list_true`), which REFUSES a result that hangs on an unknown function (dialogue's `drop_unknown`, the scenes' "can't be
//! decided"); they never pass as true, so they are not this class.
//!
//! Severity: HIGH where the true-by-default runs a fragment that calls SetStage (it can change which stage is set: MQ204 200's
//! kind); a Story Manager condition on a path quest's start is HIGH too (a quest the engine would not start). MED: a fragment that
//! sets no stage, or an alias fill (a candidate the engine would reject may fill it). LOW: a log entry with no fragment (journal text).
use super::Story;
use crate::papyrus::model::{Condition, PLAYER_REF};
use std::collections::{BTreeMap, BTreeSet};

const SIDES: [&str; 8] = ["subject", "target", "ref", "combat_target", "linked_ref", "alias", "package", "event"];

/// One unknown condition at one place.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Unknown {
    pub severity: &'static str,
    pub site: &'static str,
    pub quest: String,
    /// stage `<stage>/<entry>`, alias `<alias>`, Story Manager node `<node hex>`
    pub at: String,
    pub func: u16,
    pub name: String,
    /// the run-on (subject/target/ref:<hex>/alias/...) and the parameters
    pub side: String,
    /// `func` (not served, counted) or `run_on` (not resolvable, passed uncounted)
    pub why: &'static str,
    /// what a true-by-default does there
    pub effect: String,
}

impl Unknown {
    /// The pinned line: everything but the effect text.
    pub fn key(&self) -> String {
        format!("{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}", self.severity, self.site, self.quest, self.at, self.func, self.name, self.side, self.why)
    }
    pub fn tsv(&self) -> String {
        format!("{}\t{}", self.key(), self.effect)
    }
}

fn side(c: &Condition) -> String {
    let on = match c.run_on {
        2 => format!("ref:{:08X}", c.reference),
        7 => format!("event:{}", String::from_utf8_lossy(&(c.p3 as u32 as u16).to_le_bytes())),
        n => SIDES.get(n as usize).map(|s| s.to_string()).unwrap_or(format!("run_on{n}")),
    };
    let a = if c.use_aliases { "alias:" } else { "" };
    format!("{on} p1={a}{:08X} p2={:08X} op{} {}", c.p1, c.p2, c.op, if c.global != 0 { format!("global:{:08X}", c.global) } else { format!("{}", c.value) })
}

fn name(func: u16) -> String {
    sk_sim::ai::conditions::function_name(func).unwrap_or("?").to_string()
}

impl Story {
    /// Every condition the path's evaluator sites pass without knowing, sorted, one per (site, place, condition).
    pub fn unknown_conditions(&mut self, path: &[(String, u16)]) -> Vec<Unknown> {
        self.unknown_conditions_counted(path).0
    }

    /// `unknown_conditions`, and how many conditions each site read (known or not).
    pub fn unknown_conditions_counted(&mut self, path: &[(String, u16)]) -> (Vec<Unknown>, BTreeMap<&'static str, usize>) {
        let mut examined: BTreeMap<&'static str, usize> = BTreeMap::new();
        let edid: BTreeMap<u32, String> = self.model.bindings.iter().map(|(&f, b)| (f, b.editor_id.clone())).collect();
        let form_of: BTreeMap<String, u32> = edid.iter().map(|(&f, e)| (e.to_ascii_lowercase(), f)).collect();
        let quests: BTreeSet<u32> = path.iter().filter_map(|(e, _)| form_of.get(&e.to_ascii_lowercase()).copied()).collect();
        let stages: BTreeSet<(u32, i32)> = path.iter().filter_map(|(e, s)| Some((*form_of.get(&e.to_ascii_lowercase())?, *s as i32))).collect();
        let mut out = Vec::new();
        let mut memo = BTreeMap::new();
        let q_name = |q: u32| edid.get(&q).cloned().unwrap_or(format!("{q:08X}"));
        // stage log entries
        for &(q, stage) in &stages {
            let Some(entries) = self.model.stage_entries.get(&(q, stage)).cloned() else { continue };
            let b = self.model.bindings.get(&q).cloned().unwrap_or_default();
            for (k, conds) in entries.iter().enumerate() {
                *examined.entry("stage").or_default() += conds.len();
                let unknown: Vec<(&Condition, &'static str)> =
                    conds.iter().filter_map(|c| self.model.condition_unknown_why(q, c, PLAYER_REF, None).map(|w| (c, w))).collect();
                if unknown.is_empty() {
                    continue;
                }
                let frags: Vec<_> = b
                    .fragments
                    .iter()
                    .filter(|f| f.stage == stage && self.model.fragment_entry.get(&(q, f.function.to_ascii_lowercase())) == Some(&(k as i32)))
                    .cloned()
                    .collect();
                let mut sets = Vec::new();
                for f in &frags {
                    let props = b.props.get(&f.script.to_ascii_lowercase());
                    for c in self.set_stage_calls(&f.script, &mut memo).into_iter().filter(|c| c.0.eq_ignore_ascii_case(&f.function)) {
                        let prop = |v: &str| v.strip_prefix("::").and_then(|x| x.strip_suffix("_var")).map(str::to_string);
                        let tq = match (prop(&c.1), c.1.strip_prefix("owner.")) {
                            (Some(p), _) => props.and_then(|m| m.get(&p)).map(|v| q_name(v.h.form)).unwrap_or(c.1.clone()),
                            (_, Some(p)) => format!("owner.{p}"),
                            (None, None) => q_name(q),
                        };
                        let ts = match &c.2 {
                            Ok(n) => n.to_string(),
                            Err(v) => props.and_then(|m| m.get(&prop(v)?)).map(|v| v.as_int().to_string()).unwrap_or(v.clone()),
                        };
                        sets.push(format!("{tq} {ts}"));
                    }
                }
                sets.sort();
                sets.dedup();
                let (severity, effect) = match (frags.is_empty(), sets.is_empty()) {
                    (true, _) => ("LOW", "log entry without a fragment".to_string()),
                    (false, true) => ("MED", format!("runs {} (sets no stage)", frags.iter().map(|f| f.function.as_str()).collect::<Vec<_>>().join(","))),
                    (false, false) => (
                        "HIGH",
                        format!("runs {} which sets {}", frags.iter().map(|f| f.function.as_str()).collect::<Vec<_>>().join(","), sets.join(", ")),
                    ),
                };
                for (c, why) in unknown {
                    out.push(Unknown {
                        severity,
                        site: "stage",
                        quest: q_name(q),
                        at: format!("{stage}/{k}"),
                        func: c.func,
                        name: name(c.func),
                        side: side(c),
                        why,
                        effect: effect.clone(),
                    });
                }
            }
        }
        for &q in &quests {
            let b = self.model.bindings.get(&q).cloned().unwrap_or_default();
            // alias fill conditions (no candidate known here: the subject-free reading of the function)
            for (alias, conds) in &b.conditions {
                *examined.entry("alias").or_default() += conds.len();
                for c in conds {
                    if let Some(why) = self.model.condition_unknown_why(q, c, 0, None) {
                        out.push(Unknown {
                            severity: "MED",
                            site: "alias",
                            quest: q_name(q),
                            at: alias.to_string(),
                            func: c.func,
                            name: name(c.func),
                            side: side(c),
                            why,
                            effect: format!("fill of alias {alias}: every candidate passes it"),
                        });
                    }
                }
            }
            // the quest's own Story Manager conditions
            let ev = (!b.start_event.is_empty()).then_some(b.start_event.as_str());
            *examined.entry("sm_start").or_default() += b.start_conditions.len();
            for c in &b.start_conditions {
                if let Some(why) = self.model.condition_unknown_why(q, c, PLAYER_REF, ev.or(Some(""))) {
                    out.push(Unknown {
                        severity: "HIGH",
                        site: "sm_start",
                        quest: q_name(q),
                        at: b.start_event.clone(),
                        func: c.func,
                        name: name(c.func),
                        side: side(c),
                        why,
                        effect: format!("Story Manager start of {} ({})", q_name(q), b.start_event),
                    });
                }
            }
        }
        // the Story Manager nodes that start a path quest, and their parents
        let nodes = self.model.story_nodes.clone();
        let mut seen: BTreeSet<(u32, u32)> = BTreeSet::new();
        for (&id, n) in &nodes {
            for &(q, _) in n.quests.iter().filter(|(q, _)| quests.contains(q)) {
                let mut chain = vec![id];
                let mut p = n.parent;
                while p != 0 && !chain.contains(&p) {
                    chain.push(p);
                    p = nodes.get(&p).map(|x| x.parent).unwrap_or(0);
                }
                let ev = chain.iter().rev().find_map(|k| nodes.get(k).filter(|x| !x.event.is_empty()).map(|x| x.event.clone())).unwrap_or_default();
                for &k in &chain {
                    if !seen.insert((k, q)) {
                        continue;
                    }
                    *examined.entry("sm_node").or_default() += nodes[&k].conditions.len();
                    for c in nodes[&k].conditions.clone() {
                        if let Some(why) = self.model.condition_unknown_why(0, &c, PLAYER_REF, Some(&ev)) {
                            out.push(Unknown {
                                severity: "HIGH",
                                site: "sm_node",
                                quest: q_name(q),
                                at: format!("{k:08X}"),
                                func: c.func,
                                name: name(c.func),
                                side: side(&c),
                                why,
                                effect: format!("Story Manager node {k:08X} ({ev}) on the way to starting {}", q_name(q)),
                            });
                        }
                    }
                }
            }
        }
        out.sort();
        out.dedup();
        (out, examined)
    }
}
