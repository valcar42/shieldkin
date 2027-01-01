//! (r1051, 12-26, `SK_ENABLE_PARENT_TOLD`) A script's Enable or Disable that carries enable children is told to a game as the parent's one
//! command. Every engine switches the children inside the parent's own call, loaded or not (docs/re/ENABLE.md 3), and its Papyrus natives
//! refuse a call on a child ("cannot enable an object with an enable state parent": 204 to 220 of them in each game's log of one
//! nav-helgen-party-gate, build 468d). The model's own calls for the children (`Model::follow_enable_parent`) stay in the outcome: the
//! server's fights, regions and facts read them. A child's `enable` fact stays too: a game puts it on with the engine's internal call,
//! which refuses nothing, so a game whose child is not where its parent has it is put right, a late joiner's the same.

use crate::story::{Call, Story};
use std::collections::BTreeMap;

/// Default on; 0: a command for the parent and one for each child, as before.
pub fn on() -> bool {
    std::env::var("SK_ENABLE_PARENT_TOLD").map_or(true, |v| v.trim() != "0") // (r1051, 12-26)
}

fn switch(c: &Call) -> Option<bool> {
    if c.alias >= 0 || c.target == 0 {
        return None;
    }
    match c.native.to_ascii_lowercase().as_str() {
        "objectreference.enable" | "objectreference.enablenowait" => Some(true),
        "objectreference.disable" | "objectreference.disablenowait" => Some(false),
        _ => None,
    }
}

/// For each of `calls`: a child's switch that its parent's call, earlier in the same outcome, makes in every game's engine. A call on a
/// child with no such parent's call (the gym's fixtures) is not one.
pub fn carried(on: bool, st: &Story, calls: &[Call]) -> Vec<bool> {
    let parents = &st.model().world.enable_parent;
    let mut now: BTreeMap<u32, bool> = BTreeMap::new();
    calls
        .iter()
        .map(|c| {
            let Some(v) = switch(c) else { return false };
            let by = on && parents.get(&c.target).is_some_and(|(p, opposite)| now.get(p).is_some_and(|&pv| (pv != *opposite) == v));
            now.insert(c.target, v);
            by
        })
        .collect()
}
