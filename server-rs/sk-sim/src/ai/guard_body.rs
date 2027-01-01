//! (r1139, 12-29, `SK_GUARD_NEEDS_GRAPH`) Which bodies can raise a guard at all.
//!
//! The engine has no "blocks" flag on a race. A guard is up while the actor's want-block flag is, and only the behaviour graph's `blockStart`
//! raises that (docs/re/COMBAT.md, "The player's guard"). The combat tree asks for a block whatever the body; what sends `blockStart` is an
//! IDLE record for the body's own graph. In the game's plugins (idles.txt, all six) those exist for five graphs and no other: the character's
//! (BlockingStart 00013217), the draugr's (DraugrBlockStart 0003533C), the falmer's (FalmerBlockStart 00036A77), the frost atronach's
//! (AtronachFrostLeftAttack 0005965D) and the wisp's (WispLeftAttack 0008FB7B). The four creature graphs are also the only creature ones whose
//! exported events have a `blockStart` (events.txt). A wolf, bear, troll, spider or dragon is asked to block and nothing happens.
use std::sync::OnceLock;

/// The actor folders (races.txt `skel=actors/<folder>/...`, the graph's own folder too) of the graphs with a guard.
const FOLDERS: [&str; 5] = ["character", "draugr", "falmer", "atronachfrost", "wisp"];

/// Has the skeleton's graph a guard? An empty path (no table on this machine) is not known: true, as before r1139.
pub fn skeleton_can(skel: &str) -> bool {
    let Some(rest) = skel.strip_prefix("actors/") else { return true };
    rest.split('/').next().is_some_and(|folder| FOLDERS.contains(&folder))
}

/// Can a body of `race` raise a guard? A race that is not known keeps the guard it had.
pub fn can(race: Option<u32>) -> bool {
    !on() || race.is_none_or(|r| crate::races::Races::installed().get(r).is_none_or(|i| skeleton_can(&i.skel)))
}

pub fn on() -> bool {
    static ENV: OnceLock<bool> = OnceLock::new();
    // (r1139, 12-29) SK_GUARD_NEEDS_GRAPH: default on; 0: any body guards, as before. Origin: the coop suite's three damage rows on g12a:
    // the server's wolf (00023ABE) held a guard, and a player's sword blow on it came off at 5.3 (a weapon block, x 0.682), not 7.7
    SET.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_GUARD_NEEDS_GRAPH").map_or(true, |v| v != "0")))
}
thread_local! {
    static SET: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// Tests: `SK_GUARD_NEEDS_GRAPH` for this thread alone (None: the environment's).
pub fn set(v: Option<bool>) {
    SET.set(v);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_five_graphs_with_a_guard_have_one() {
        for s in ["character/character assets/skeleton.nif", "character/character assets/skeletonbeast.nif", "draugr/character assets/skeletons.nif", "falmer/character assets/skeleton.nif", "atronachfrost/character assets/skeleton.nif", "wisp/character assets/skeleton.nif"] {
            assert!(skeleton_can(&format!("actors/{s}")), "{s}");
        }
        for s in ["canine/character assets wolf/skeleton.nif", "canine/character assets dog/skeleton.nif", "bear/character assets/skeleton.nif", "troll/character assets/skeleton.nif", "dragon/character assets/skeleton.nif", "atronachflame/character assets/skeleton.nif", "witchlight/character assets/skeleton.nif", "dlc02/riekling/character assets/skeleton.nif"] {
            assert!(!skeleton_can(&format!("actors/{s}")), "{s}");
        }
        assert!(skeleton_can("") && can(None), "not known: as before");
    }
}
