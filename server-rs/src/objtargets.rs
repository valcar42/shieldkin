//! (r703, the sim lane: docs/design/sim-legs.md section 2 "The eyes", M1b item 7) The sim-only objectives-targets line. A real game's
//! compass reads its own quest aliases (Eyes.cpp `Markers`: each displayed objective's targets, `GetAliasedRef`); a headless sim game
//! (server-rs/src/simgame) has no quest objects, so the server, which fills the aliases, tells it the fills and where it has them:
//!
//!   server -> games  `shieldkin.objectives` / `targets <quest> <alias>:<ref>:<space>:<x>:<y>:<z>:<actor> ...`
//!
//! every filled alias of the quest (hex ref and space; position rounded to the unit; actor 1|0), sent with the quest's objectives
//! (main.rs `publish_objectives`) and at a join. Delivery kind: **stream** (each line is the quest's whole current fill set; latest wins;
//! a game that misses one has the next). Real games have no handler for the namespace and ignore it.
//!
//! Gated: `SK_OBJECTIVE_TARGETS=1` (default off; the sim lane's runner sets it). Off, nothing is sent and nothing else changes.

pub const NS: &str = "shieldkin.objectives";

/// The switch, read once.
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_OBJECTIVE_TARGETS").is_ok_and(|v| v == "1")) // (r703, 12-12: the sim lane's objectives line, default off)
}

/// The line's payload for one quest: its filled aliases `(alias, ref, actor)` and where each ref is (`place`); None when no alias of it
/// is filled (nothing to say). Aliases in id order; a fill with no known place is sent at space 0 (the sim game then places it itself).
pub fn payload(quest: u32, fills: &[(i32, u32, bool)], place: &dyn Fn(u32) -> Option<(u32, [f32; 3])>) -> Option<String> {
    let mut fills: Vec<&(i32, u32, bool)> = fills.iter().filter(|f| f.1 != 0).collect();
    if fills.is_empty() {
        return None;
    }
    fills.sort_by_key(|f| f.0);
    let mut out = format!("{quest:08X}");
    for &&(alias, r, actor) in &fills {
        let (space, p) = place(r).unwrap_or((0, [0.0; 3]));
        out.push_str(&format!(" {alias}:{r:08X}:{space:08X}:{:.0}:{:.0}:{:.0}:{}", p[0], p[1], p[2], actor as u8));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quests_filled_aliases_with_their_places() {
        let place = |r: u32| (r == 0x2BFA2).then_some((0x5DE24, [-3500.4, -5400.6, -1228.0]));
        assert_eq!(
            payload(0x3372B, &[(73, 0x2BFA2, true), (1, 0x2BFA2, true), (99, 0, false), (176, 0xB167F, false)], &place).as_deref(),
            Some("0003372B 1:0002BFA2:0005DE24:-3500:-5401:-1228:1 73:0002BFA2:0005DE24:-3500:-5401:-1228:1 176:000B167F:00000000:0:0:0:0")
        );
        assert_eq!(payload(0x3372B, &[(99, 0, false)], &place), None, "no fill, no line");
    }
}
