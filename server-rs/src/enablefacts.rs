//! (r1019, 12-24, `SK_ENABLE_FACT_FOLLOWS`) An `enable` fact the server holds says what the server's model says, whoever moved the model.
//!
//! The model of "is this reference on" (`Story::ref_enabled`) has many writers: a script's Enable / Disable (natives.rs), its enable parents
//! followed (`Model::follow_enable_parent`), a Delete, a stage's restore, a quest's start, a gym fixture, a runtime record. The ledger's
//! `enable` facts were moved by two of those paths only, and there only for the kinds of storytrig.rs `SWITCHED_KINDS`. But any reference
//! gets a fact: a game's first causer-less word on one is refused and the model's value ledgered as the server's (statepipe.rs, `SK_WORLD_STRICT`).
//! Helgen, build 34e66556: the trees 000C2C26 and 000C2C2A were seeded on (seq 863, 864); the box 000D9623 disabled their enable parent
//! 000D9614; the model had them off, every game showed them off, and the ledger held every game to "on".
//!
//! One funnel for all the writers (nothing here names a form or a writer): `Follow::run` compares each `enable` fact that is the server's
//! own word (cause `a`) with the model and moves the ones that differ, told to every game, replayed to a joiner. main.rs runs it after every
//! story outcome and four times a second beside (a writer outside an outcome). It never makes a fact.
//!
//! Left out: actors (r1002's `SK_ACTOR_FACT_FOLLOWS`, storyfacts.rs); a fact that is a player's or an NPC's doing (cause `p`, `n`); a loose
//! thing somebody took (an `item` fact): never told on again; and, after a start that had no exact record of the model (no runtime record
//! with bodies), the facts that differed then, until the model moves: the restore re-derives the model from the stages, which know nothing
//! of what a trigger box did, so there the ledger is the better witness.

use crate::statepipe::{Out, Pipe};
use crate::story::Story;
use std::collections::BTreeMap;

/// Seconds between two looks when no story outcome asked for one.
pub const EVERY: f64 = 0.25;

/// (r1019, 12-24) default on; 0: off (the ledger keeps a seeded value when an enable parent switches; a tree is no switched kind).
pub fn on() -> bool {
    std::env::var("SK_ENABLE_FACT_FOLLOWS").map_or(true, |v| v.trim() != "0") // (r1019, 12-24)
}

/// The server's `enable` facts that are not the model's value: (reference, the model's).
pub fn stale(pipe: &Pipe, st: &Story) -> Vec<(u32, bool)> {
    let facts = pipe.server_facts("enable");
    facts.into_iter().map(|(f, v)| (f, v, st.ref_enabled(f))).filter(|&(f, v, m)| (v != 0) != m && f < 0xFD00_0000 && !st.is_actor(f)).map(|(f, _, m)| (f, m)).collect()
}

#[derive(Default)]
pub struct Follow {
    /// the facts that differed at an inexact start -> the model's value then
    held: BTreeMap<u32, bool>,
    next: f64,
}

impl Follow {
    /// At the server's start, after the restores. `exact`: the model is a runtime record's, bodies and enables included.
    pub fn start(&mut self, pipe: &Pipe, st: &Story, exact: bool) -> Option<String> {
        self.held = if exact { BTreeMap::new() } else { stale(pipe, st).into_iter().collect() };
        let some: Vec<String> = self.held.keys().take(8).map(|f| format!("{f:08X}")).collect();
        (!some.is_empty()).then(|| format!("{} enable facts differ from the restored model, which has no exact record: the ledger stands until the model moves ({}{})", self.held.len(), some.join(" "), if self.held.len() > 8 { " .." } else { "" }))
    }

    pub fn due(&mut self, now: f64) -> bool {
        let due = now >= self.next;
        if due {
            self.next = now + EVERY;
        }
        due
    }

    /// Every stale fact moved to the model's value: the sets for every game, and one line for them all.
    pub fn run(&mut self, pipe: &mut Pipe, st: &Story, now: f64) -> (Vec<Out>, Option<String>) {
        self.held.retain(|&f, was| st.ref_enabled(f) == *was);
        let (mut outs, mut moved) = (Vec::new(), Vec::new());
        for (f, v) in stale(pipe, st) {
            if self.held.contains_key(&f) || (v && !crate::storytrig::switched_kind(st, f) && pipe.taken(f)) {
                continue;
            }
            let (cell, space) = st.place_of(f);
            outs.extend(pipe.set_authority("enable", f, v as i32, now, cell, space).0);
            moved.push(format!("{f:08X}={}", v as u8));
        }
        let more = moved.len().saturating_sub(12);
        moved.truncate(12);
        let line = (!moved.is_empty()).then(|| format!("enable facts follow the server's model: {}{} (SK_ENABLE_FACT_FOLLOWS: every game told)", moved.join(" "), if more > 0 { format!(" and {more} more") } else { String::new() }));
        (outs, line)
    }
}
