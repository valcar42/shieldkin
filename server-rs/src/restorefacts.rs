//! (r1102, 12-28, `SK_RESTORE_HELD_STATE`) A restore tells every game what the server HOLDS of the world's switched things, not only what a
//! lever's stage or the ledger's file says.
//!
//! The server restores its own state from three places: the ledger's facts (state.txt), the done stages (storyact.rs, story.rs
//! `done_stage_doors`) and its runtime record (runtime.txt: script variables, script states, enables). The games are told facts only. So
//! whatever the server had from its record alone, it kept to itself, and each game went on showing its save: Bleak Falls Barrow's gates
//! 0003B9F1 and 0002AD21 (levers that set no stage) are open in the record of leg 03's MQ103 180 checkpoint, which has no state.txt; Helgen
//! Keep's bridge 000945B8 (build 473, section 485-550) was one instance of it, 120 s lost.
//!
//! The rule, for every kind and not per script or lever: each value the restored model holds that the ledger has no fact of becomes a
//! standing fact of the server's (statepipe.rs `seed_authority`), so it is told by the one pipeline: at each join, at each load, on approach.
//! Exactly once: a subject with a fact is never touched, so a restart that has its state.txt seeds nothing twice. Nothing is read from a game.
//!
//! - `act2`: every two-state activator the model holds a state of (its `isOpen` was moved, or its script ran here), moved or back at its start:
//!   a save can have either.
//! - `rotor`, `solved`: a puzzle pillar's or a claw ring's face and a claw door's keyhole, from the script state the record kept.
//! - `enable`: a placed thing (no actor) that is not as the plugin placed it. One a player may have picked up is told off, never on: a taken
//!   thing is disabled in the game that took it, and without the ledger's `item` facts the server cannot tell the two apart (`held_back`).
//!
//! Actors are left to their own pipes (puppet list, norun.rs's disabled push). Doors and locks are in no record: their facts are the
//! ledger's alone, and with none the server's value is the placed one, which the games are asked about after a load (savetruth.rs).

use crate::statepipe::Pipe;
use crate::story::Story;

/// `SK_RESTORE_HELD_STATE`
pub fn on() -> bool {
    std::env::var("SK_RESTORE_HELD_STATE").map_or(true, |v| v.trim() != "0") // (r1102, 12-28) default on; 0: the stages' levers and the ledger's facts only
}

/// One value the server holds: the pipeline's class, the reference, the value.
pub type Held = (&'static str, u32, i32);

/// Everything of these kinds the restored story holds, by class and reference.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct State {
    pub held: Vec<Held>,
    /// things a player can carry away that the server has switched on: not told (above)
    pub held_back: Vec<u32>,
}

/// A thing a player may take out of the world: its being there is the `item` fact's.
fn carried(kind: &str) -> bool {
    !crate::storytrig::SWITCHED_KINDS.contains(&kind) && !matches!(kind, "CONT" | "FLOR" | "TREE")
}

pub fn state(st: &Story) -> State {
    let mut out = State::default();
    let placed = |r: u32| r < 0xFD00_0000 && st.placed_ref(r).is_some();
    for (r, open) in st.two_states_held() {
        if placed(r) {
            out.held.push(("act2", r, open as i32));
        }
    }
    for (r, face) in st.rotors_held() {
        if placed(r) {
            out.held.push(("rotor", r, face));
        }
    }
    out.held.extend(st.keyholes_solved().into_iter().filter(|&r| placed(r)).map(|r| ("solved", r, 1)));
    // (an old catalogue has no list of what starts disabled: nothing to compare with)
    if st.initially_disabled() > 0 {
        for (r, on) in st.switched_from_placed() {
            if !placed(r) || st.is_actor(r) {
                continue;
            }
            let kind = st.base_type(r).unwrap_or("");
            if on && carried(kind) && !crate::storytrig::switched_kind(st, r) {
                out.held_back.push(r);
            } else {
                out.held.push(("enable", r, on as i32));
            }
        }
    }
    out
}

/// The held values the ledger has no fact of, ledgered as the server's standing facts. No game is in yet: each is told them at its join.
/// Returns what was seeded and one line for the log.
pub fn seed(pipe: &mut Pipe, st: &Story, now: f64) -> (Vec<Held>, String) {
    let s = state(st);
    let (mut new, mut same, mut other) = (Vec::new(), 0, Vec::new());
    for &(cls, r, v) in &s.held {
        match pipe.fact(cls, r) {
            Some((have, _)) if have == v => same += 1,
            Some((have, _)) => other.push(format!("{cls} {r:08X} {have} (the model {v})")),
            None => {
                let (cell, space) = st.place_of(r);
                pipe.seed_authority(cls, r, v, now, cell, space);
                new.push((cls, r, v));
            }
        }
    }
    let count = |c: &str| new.iter().filter(|h| h.0 == c).count();
    let named: Vec<String> = new.iter().filter(|h| h.0 != "enable").take(24).map(|h| format!("{} {:08X} {}", h.0, h.1, h.2)).collect();
    let line = format!(
        "restore: {} values the server holds had no fact, every game is told them (SK_RESTORE_HELD_STATE): act2 {}, rotor {}, solved {}, enable {} [{}]; {same} the ledger had, {} it has otherwise and keeps [{}]; {} things a player can carry are on here and not told",
        new.len(), count("act2"), count("rotor"), count("solved"), count("enable"), named.join("; "), other.len(), other.iter().take(8).cloned().collect::<Vec<_>>().join("; "), s.held_back.len()
    );
    (new, line)
}
