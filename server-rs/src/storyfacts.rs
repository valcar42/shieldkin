//! (r492) What the server's own scripts do to a placed reference's world state is the server's fact.
//!
//! Since r482 (client `SceneFragsServer`, PuppetRules.h `DropFragment`) no game runs a scene (SF_) or package (PF_) fragment of a quest
//! the server runs, and the world host never runs a guest's commands: main.rs `story_outcome_run` sends a story outcome's engine
//! commands to the guests only (hostpuppet.rs off), on the old premise that the host's engine ran the same fragment. So a scene
//! fragment's `Lock` reached no host at all, and nothing ledgered it: batch-1208-1303 leg 08, DRGScene 000E670A's begin fragment
//! (`Utility.Wait(2.0); pNorthGate.Lock(false, false)`) ran on the server, and Riften's north gate 00042284 stayed locked on the
//! host's screen for 15 minutes (out/reports/diag-legs-08-10-1208c.md A).
//!
//! The rule (no form named here): each world-state call of a server story outcome on a placed reference becomes the server's own fact
//! in the state pipeline (`Pipe::set_authority`): told to every game the host included, ledgered (exactly once: an equal fact is not
//! told again), replayed to a joiner and after a restart.
//! - `ObjectReference.Lock(abLock = true, ...)` -> `lock` (1 locked, 0 not), any placed reference (doors, containers);
//! - `ObjectReference.SetOpen(abOpen = true)` -> `door`, on a door (base DOOR);
//! - `Enable` / `Disable` (and the NoWait kinds) -> `enable`, on the script-switched kinds (storytrig.rs `SWITCHED_KINDS`; actors and
//!   loose items stay the story actors', the fights' and the players' own, as round 402 left them).
//!
//! - (r565) `PlayAnimation` / `PlayAnimationAndWait` / `PlayGamebryoAnimation` of an open/close event (`ANIM_PAIRS`) -> `anim`
//!   (`anim_state`), on a placed reference that is no actor, no door (its `door` fact) and no two-state activator (its `act2` fact).
//!
//! `SK_STORY_STATE_FACTS=0` is the off-switch (the A/B: the commands alone, as before r492). The `anim` facts have had no switch of their own since
//! r690 (SK_ANIM_STATE_FACTS productionized).
//!
//! (r565) Why `anim`: an object whose script opens it by its animation alone, with no SetOpen and no isOpen a game can read, had no
//! fact at all. Ustengrav Depths' three sprint gates (dunUstenPuzGateSCRIPT's OpenGate: its linked collision box Disable, then
//! `PlayAnimation("open")`; CloseGate: Wait 1.5, Enable, `PlayAnimation("close")`): the command reached every game in the cell, but a
//! game that loaded the cell later, joined later, or reloaded saw the gate shut while the server had it open, and the third gate
//! (0003B2E7) has no linked box, so nothing about it was kept anywhere. The catalogue's census (out/reports/r565/anim_census.txt): 300
//! scripts play a literal animation, 48 of them an open/close one.

use crate::statepipe::{Out, Pipe};
use crate::net::CmdArg;
use crate::story::{Call, CreatedOne, Story};
use std::collections::BTreeSet;

pub fn on() -> bool {
    crate::storytrig::on_from(std::env::var("SK_STORY_STATE_FACTS").ok().as_deref())
}

/// (r1002, 12-24) `SK_ACTOR_FACT_FOLLOWS` (default on; 0: off, as before): an actor that has an `enable` fact (the gym's `disable`, the
/// only maker of one: an actor's own enable makes no fact, storytrig.rs SWITCHED_KINDS) keeps it equal to the story's state when a script, a
/// parent's switch or the gym enables or disables it later. Before, `disable X` then `enable X` left the ledger at 0 for good: every join,
/// and since r1002 the client's hold of a disabled actor (ActorDisableHold), would put X off again against the server's own enable.
pub fn actor_facts_follow_on() -> bool {
    std::env::var("SK_ACTOR_FACT_FOLLOWS").map_or(true, |v| v.trim() != "0") // (r1002, 12-24) default on; 0: off
}

/// (r1017, 12-25) `SK_CREATED_ENABLE_FACTS` (default on; 0: off, as before): a script's Enable or Disable of a character the server's quests
/// CREATED (its run-time id, FDxxxxxx) is an `enable` fact like any other: told to every game once, ledgered, replayed to a joiner and after
/// a restart. Before, no word of it left the server (`route_of` drops a command on an id no game has a form for, and this file made no
/// fact): MQ104's messenger (alias 36), enabled by 10 and disabled by 50, stood on every screen for ever. The games find the body by the
/// name in `shieldkin.npc server`, so one the story has off stays named there (`named_off`).
pub fn created_enable_facts_on() -> bool {
    std::env::var("SK_CREATED_ENABLE_FACTS").map_or(true, |v| v.trim() != "0") // (r1017, 12-25) default on; 0: off
}

/// (r1023, 12-25) `SK_CREATED_IN_DIGEST` (default on; 0: off, as before): what the ledger holds of a character a quest created (its `enable`,
/// its `death`) is filed under the cell the server has the character in, and follows it, so every game with that cell must show it and the
/// desync digest compares it (desync.rs). Before, it was filed under cell 0, which no game lists: MQ101's Headsman stood on no screen of
/// build 460b and every desync line read SYNCED.
pub fn created_in_digest_on() -> bool {
    std::env::var("SK_CREATED_IN_DIGEST").map_or(true, |v| v.trim() != "0") // (r1023, 12-25) default on; 0: off
}

/// (r1023, 12-25) `SK_CAST_STANDING_FACTS` (default on; 0: off; needs SK_CREATED_ENABLE_FACTS): a created character that stands enabled and
/// that no script has switched has an `enable` fact of 1 too. Only a switched one had one (r1017), so there was nothing to compare for the
/// rest of the cast. One that is off and never switched still has none.
pub fn cast_standing_on() -> bool {
    std::env::var("SK_CAST_STANDING_FACTS").map_or(true, |v| v.trim() != "0") // (r1023, 12-25) default on; 0: off
}

/// (r1056, 12-26) `SK_SPAWNS_IN_DIGEST` (default on; 0: off, as before): the server's own spawns (NetIds, FE......: MQ105's phantoms, a fight's
/// foes, a conjured creature) are compared on every screen (desync.rs `spawns_on`; the game's half is [Experimental] SpawnsInDigest). Their
/// deaths were filed in the right cell and every game answered `-` for them: stall-mq105-80-push on build 467.
pub fn spawns_in_digest_on() -> bool {
    std::env::var("SK_SPAWNS_IN_DIGEST").map_or(true, |v| v.trim() != "0") // (r1056, 12-26) default on; 0: off
}

/// (r1056, `spawns_in_digest_on`) The server takes a spawn's body away from every game (a conjured creature's after its death and the fade, one the
/// story puts off, a DM's undone): what the ledger holds of it stays, filed nowhere, for no screen has it to show. As `file_created` does for
/// one a quest created. A line when something moved.
pub fn taken_away(pipe: &mut Pipe, net: u32) -> Option<String> {
    if !spawns_in_digest_on() || !crate::servermade::net_id(net) {
        return None;
    }
    let n = pipe.refile(net, 0, 0);
    (n > 0).then(|| format!("spawn {net:08X} is taken out of every game: {n} facts of it filed nowhere (SK_SPAWNS_IN_DIGEST)"))
}

/// (r1161, 12-30) `SK_CREATED_FILED_WHERE_OFF` (default on; 0: off, as before): the facts of a created character the story has disabled are filed
/// where its region let it go, not at the story's own record of it. No driver has a disabled one, and that record does not follow one a region
/// walks: leg 06 on g12i (batch-1230-0546), the farmer FD00026D, made in 00009129, walked to (125812, 24194) in 0000910A and was disabled there; his
/// facts went back to 00009129, which all three games still had attached, and none could say anything of him there: "never compared", 15 to 19 s.
pub fn created_filed_where_off_on() -> bool {
    std::env::var("SK_CREATED_FILED_WHERE_OFF").map_or(true, |v| v.trim() != "0") // (r1161, 12-30) default on; 0: off
}

/// (r1023, `cast_standing_on`) The facts of the cast that stands and has none yet: the sets for every game, one line each.
pub fn stand_created(pipe: &mut Pipe, st: &Story, now: f64) -> (Vec<Out>, Vec<String>) {
    let (mut outs, mut lines) = (Vec::new(), Vec::new());
    if !on() || !created_enable_facts_on() || !cast_standing_on() {
        return (outs, lines);
    }
    for c in st.created_cast().into_iter().filter(|c| c.enabled && !c.switched && st.is_actor(c.r)) {
        if pipe.fact("enable", c.r).is_some() {
            continue;
        }
        let (o, line) = pipe.set_vm_enable(c.r, 1, now, 0, 0);
        outs.extend(o);
        lines.push(format!("{line} ({:08X}.{}: a quest's created character, standing, SK_CAST_STANDING_FACTS)", c.quest, c.alias));
    }
    (outs, lines)
}

/// (r1023, `created_in_digest_on`) Every fact on a created character filed where the server has it now (`Pipe::refile`). `place`: its driver's
/// place for it; Some(None): the server took its body away; None: no driver has it, so the story's own place. One no running quest's alias
/// holds any more (the games let its body go: Npcs.cpp KeepsName), or whose place is not known, is filed nowhere. One line per move.
/// `let_go` (r1161, `created_filed_where_off_on`): of one with no driver that the story has off, given the story's place, where its region let it
/// go (interiors.rs `let_go_place`: None once the story has moved it since).
pub fn file_created(pipe: &mut Pipe, st: &Story, place: &dyn Fn(u32) -> Option<Option<(u32, [f32; 3])>>, let_go: &dyn Fn(u32, Option<(u32, [f32; 3])>) -> Option<(u32, [f32; 3])>) -> Vec<String> {
    let made = if created_in_digest_on() { pipe.made_subjects() } else { Default::default() };
    if made.is_empty() {
        return Vec::new();
    }
    let cast: std::collections::BTreeMap<u32, (u32, i32)> = st.created_cast().into_iter().map(|c| (c.r, (c.quest, c.alias))).collect();
    let mut lines = Vec::new();
    for r in made {
        let at = cast.get(&r).and_then(|_| {
            place(r).unwrap_or_else(|| {
                let story = st.ref_place(r);
                let off = created_filed_where_off_on() && !st.ref_enabled(r);
                off.then(|| let_go(r, story)).flatten().or(story)
            })
        });
        let (cell, space) = at.map_or((0, 0), |(space, pos)| (st.fact_cell_at(space, pos), space));
        let n = pipe.refile(r, cell, space);
        if n > 0 {
            let who = cast.get(&r).map_or("no running quest holds it".to_string(), |(q, a)| format!("{q:08X}.{a}"));
            lines.push(format!("created {r:08X} ({who}): {n} facts filed under cell {cell:08X} (SK_CREATED_IN_DIGEST)"));
        }
    }
    lines
}

/// (r1017) The created characters the ledger has disabled, whose names the games need to put them off (a joiner most of all). Nobody
/// drives one: it is named, never streamed.
pub fn named_off(pipe: &Pipe, st: &Story) -> Vec<u32> {
    if !created_enable_facts_on() {
        return Vec::new();
    }
    st.created_cast().into_iter().filter(|c| !c.enabled && pipe.fact("enable", c.r).is_some_and(|f| f.0 == 0)).map(|c| c.r).collect()
}

/// (r1025, 12-25) `SK_CREATED_NAMED` (default on; 0: off, as before): a character the server's quests created is named to every game for as
/// long as it stands (enabled, alive), driven or not, near a player or not: a game's own copy in that alias is then the server's
/// (client AdoptAliasHolder). One no driver has is kept at the server's place where a game has its cell loaded, dormant there elsewhere
/// (norun.rs). Before, only a driver's list named one: MQ104's guards were unnamed through the dragon fight, until the outro's scene took
/// them, and each game held its own. One the story has off is named by `named_off`, whether or not a script said so (`off_unsaid`).
pub fn created_named_on() -> bool {
    std::env::var("SK_CREATED_NAMED").map_or(true, |v| v.trim() != "0") // (r1025, 12-25) default on; 0: off
}

/// (coordinator, 12-25, class AR) `SK_CREATED_OVER_NO_BODY` (default on; 0: off, as before): a created character whose maker is over and
/// that no running quest holds keeps no body on the server. Every game puts its own copy of one away by the server's word that the quest
/// is over (questsover.rs; client OwnMadeRules.h), and no list names it (`named_standing` is the running quests' cast): a body kept
/// standing for it was one that no screen showed and no driver ran. The first sims of the 467 line, section 00 560-30 at ca0b055f
/// (sim-1225-152109-p2): MQ101 ended by its own stage 1000 with the headsman in the block's seat, the story actors' driver let him go, and
/// the server KEPT FD000002 MQ101Headsman ("no server driver: an exterior actor the region has not adopted (not a placed actor)"); the
/// no-game-run bar failed the section. r1025 made him stand from the quest's start; nothing took him away at its end. One a driver still
/// has (a follower's, a fight's) is never asked: the rule is read only where a body would be kept (main.rs `tick_kept`).
pub fn created_over_no_body_on() -> bool {
    std::env::var("SK_CREATED_OVER_NO_BODY").map_or(true, |v| v.trim() != "0") // (coordinator, 12-25) default on; 0: off
}

/// (class AR) The quest whose end leaves one let go, or kept, with no body. `over`: `Story::created_over`'s word for it (its maker is over
/// and no running quest holds it).
pub fn over_keeps_no_body(on: bool, over: Option<u32>) -> Option<u32> {
    over.filter(|_| on)
}

/// (r1025, SK_CREATED_NAMED) The created characters that stand in the story now, near a player or not. A dead one keeps the rule in place: the
/// game that adopted its body keeps it by the name it had (ServerMadeRules.h KeepsName), and no list names a corpse.
pub fn named_standing(st: &Story) -> BTreeSet<u32> {
    if !created_named_on() {
        return BTreeSet::new();
    }
    st.created_cast().into_iter().filter(|c| c.enabled && !st.is_dead(c.r)).map(|c| c.r).collect()
}

/// (r1025, SK_CREATED_NAMED) The created characters that are off with no word of it in the ledger (Initially Disabled, and no script has
/// switched them): the server's fact, so `named_off` names them and no game enables its own.
pub fn off_unsaid(pipe: &Pipe, st: &Story) -> Vec<CreatedOne> {
    if !on() || !created_enable_facts_on() || !created_named_on() {
        return Vec::new();
    }
    st.created_cast().into_iter().filter(|c| !c.enabled && !st.is_dead(c.r) && pipe.fact("enable", c.r).is_none()).collect()
}

/// (r1017) At the server's start: the last run's `enable` facts on run-time references are dropped (this run numbers them anew), and the
/// restored story's own word on each created character a script has switched is ledgered in their place. (dropped, the sets, lines)
pub fn seed_created(pipe: &mut Pipe, st: &Story, now: f64) -> (usize, Vec<Out>, Vec<String>) {
    let (mut outs, mut lines) = (Vec::new(), Vec::new());
    if !on() || !created_enable_facts_on() {
        return (0, outs, lines);
    }
    if st.numbers_kept() {
        return seed_kept(pipe, st, now);
    }
    let dropped = pipe.forget_facts("enable", crate::story::is_story_made);
    for c in st.created_cast().into_iter().filter(|c| c.switched) {
        let (o, line) = pipe.set_vm_enable(c.r, c.enabled as i32, now, 0, 0);
        outs.extend(o);
        lines.push(format!("{line} ({:08X}.{}: as the restored story has it, SK_CREATED_ENABLE_FACTS)", c.quest, c.alias));
    }
    // (r1025, SK_CREATED_AT_START) and the last run's deaths on run-time numbers: another character may have the number now. The restored
    // story's own dead (the record's `bdead`, the checkpoint's `C`) are ledgered in their place
    if st.model().created_at_start {
        let old = pipe.forget_facts("death", crate::story::is_story_made);
        if old > 0 {
            lines.push(format!("{old} deaths of the last run's created characters dropped (their numbers are given anew, SK_CREATED_AT_START)"));
        }
        for c in st.created_cast().into_iter().filter(|c| st.is_dead(c.r)) {
            let (o, line) = pipe.set_authority("death", c.r, 1, now, 0, 0);
            outs.extend(o);
            lines.push(format!("{line} ({:08X}.{}: dead in the restored story, SK_CREATED_AT_START)", c.quest, c.alias));
        }
    }
    (dropped, outs, lines)
}

/// (r1037, SK_CREATED_KEEPS_NUMBER) `seed_created` when the restart kept the characters' numbers: what the ledger holds of one is still its
/// own, of every class. A number nobody has now (its quest stopped, its alias holds another, a record from before) loses ALL its facts, with
/// no word to a game: none has joined yet, and one that comes back drops the old run's ledger at the new epoch. Of the rest only what the
/// restored story says otherwise is told: on or off, and dead.
fn seed_kept(pipe: &mut Pipe, st: &Story, now: f64) -> (usize, Vec<Out>, Vec<String>) {
    let (mut outs, mut lines, mut dropped) = (Vec::new(), Vec::new(), 0);
    let cast = st.created_cast();
    let theirs: BTreeSet<u32> = cast.iter().map(|c| c.r).collect();
    // (and the twin: a body the last run's fights made, FE00xxxx, counted from 1 again by this run's: its death was the next one's)
    for (r, classes) in pipe.facts_on(|r| crate::story::is_story_made(r) && !theirs.contains(&r) || r & 0xFFFF_0000 == crate::fights::SERVER_NETID) {
        pipe.forget_subject(r);
        dropped += classes.len();
        let why = if crate::story::is_story_made(r) { st.why_nobodys(r) } else { "a body of the last run's fights".into() };
        lines.push(format!("created {r:08X} is nobody's now ({why}): {} facts dropped [{}] (SK_CREATED_KEEPS_NUMBER)", classes.len(), classes.join(" ")));
    }
    for c in &cast {
        if !c.switched && pipe.fact("enable", c.r).is_none() {
            continue;
        }
        let (o, line) = pipe.set_vm_enable(c.r, c.enabled as i32, now, 0, 0);
        if !o.is_empty() {
            lines.push(format!("{line} ({:08X}.{}: as the restored story has it, SK_CREATED_ENABLE_FACTS)", c.quest, c.alias));
        }
        outs.extend(o);
    }
    for c in cast.iter().filter(|c| st.is_dead(c.r)) {
        let (o, line) = pipe.set_authority("death", c.r, 1, now, 0, 0);
        if !o.is_empty() {
            lines.push(format!("{line} ({:08X}.{}: dead in the restored story, SK_CREATED_AT_START)", c.quest, c.alias));
        }
        outs.extend(o);
    }
    (dropped, outs, lines)
}

/// The actors `c` switched (its target, its enable children) whose `enable` fact is not the story's state now, with that state.
fn stale_actor_facts(pipe: &Pipe, st: &Story, c: &Call) -> Vec<(u32, i32)> {
    let n = c.native.to_ascii_lowercase();
    if c.alias >= 0 || c.target == 0 || !matches!(n.as_str(), "objectreference.enable" | "objectreference.enablenowait" | "objectreference.disable" | "objectreference.disablenowait") {
        return Vec::new();
    }
    let all = std::iter::once(c.target).chain(st.enable_tree(c.target));
    all.filter(|&k| st.is_actor(k)).filter_map(|k| Some((k, st.ref_enabled(k) as i32, pipe.fact("enable", k)?.0))).filter(|x| x.1 != x.2).map(|x| (x.0, x.1)).collect()
}

/// The world-state fact a story call makes: (class, reference, value), or None (not one this rule takes). A call on an alias (its
/// target the quest), on a reference the runtime made (a stand-in, >= FD000000: no game has it) or on nothing is not one; but an Enable or
/// Disable of a created CHARACTER is (r1017: the games find its body by its name).
pub fn fact_of(st: &Story, c: &Call) -> Option<(&'static str, u32, i32)> {
    let r = c.target;
    if c.alias < 0 && crate::story::is_story_made(r) && created_enable_facts_on() && st.model().is_created(r) && st.is_actor(r) {
        return match c.native.to_ascii_lowercase().as_str() {
            "objectreference.enable" | "objectreference.enablenowait" => Some(("enable", r, 1)),
            "objectreference.disable" | "objectreference.disablenowait" => Some(("enable", r, 0)),
            "objectreference.delete" if crate::createdcalls::on() => Some(("enable", r, 0)),
            _ => None,
        };
    }
    if c.alias >= 0 || r == 0 || r >= 0xFD00_0000 || r == crate::papyrus::model::PLAYER_REF {
        return None;
    }
    // (an omitted argument is the Papyrus default: Lock's abLock and SetOpen's abOpen are true)
    let first = || match c.args.first() {
        Some(CmdArg::Bool(b)) => *b,
        Some(CmdArg::Int(i)) => *i != 0,
        _ => true,
    };
    match c.native.to_ascii_lowercase().as_str() {
        "objectreference.lock" if !st.is_actor(r) => Some(("lock", r, first() as i32)),
        "objectreference.setopen" if st.base_type(r) == Some("DOOR") => Some(("door", r, first() as i32)),
        "objectreference.enable" | "objectreference.enablenowait" if crate::storytrig::switched_kind(st, r) => Some(("enable", r, 1)),
        "objectreference.disable" | "objectreference.disablenowait" if crate::storytrig::switched_kind(st, r) => Some(("enable", r, 0)),
        "objectreference.playanimation" | "objectreference.playanimationandwait" | "objectreference.playgamebryoanimation" => {
            let ev = match c.args.first() {
                Some(CmdArg::Str(s)) => s.as_str(),
                _ => return None,
            };
            if st.is_actor(r) || st.base_type(r) == Some("DOOR") || st.is_two_state(r) {
                return None;
            }
            anim_state(ev).map(|v| ("anim", r, v))
        }
        _ => None,
    }
}

/// (r565) The open/close animation event pairs the game's own scripts play on objects (the catalogue's census, anim_census.txt: "open" 60
/// calls / "close" 26, "snapopen" / "snapclosed", "rotateopen" / "rotateclosed"). The `anim` fact's value is `pair << 1 | open`: a game
/// plays the pair's event of that side (StatePipe.h kAnim, proposed).
pub const ANIM_PAIRS: [(&str, &str); 3] = [("open", "close"), ("snapopen", "snapclosed"), ("rotateopen", "rotateclosed")];

/// (r565) An animation event's `anim` value (`pair << 1 | open`), None when it is no open/close event (a lever's pull, a one-shot).
pub fn anim_state(event: &str) -> Option<i32> {
    ANIM_PAIRS.iter().enumerate().find_map(|(i, (open, close))| {
        if event.eq_ignore_ascii_case(open) {
            Some((i as i32) << 1 | 1)
        } else if event.eq_ignore_ascii_case(close) {
            Some((i as i32) << 1)
        } else {
            None
        }
    })
}

/// (r565) An `anim` value's event name, the one a game plays (and a joiner is told).
pub fn anim_event(value: i32) -> Option<&'static str> {
    let (open, close) = ANIM_PAIRS.get((value >> 1) as usize)?;
    Some(if value & 1 != 0 { open } else { close })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (coordinator, 12-25, class AR) The switch's two sides. Who is over is `Story::created_over`'s (questsover.rs has its test).
    #[test]
    fn a_created_one_whose_maker_is_over_keeps_no_body() {
        assert_eq!(over_keeps_no_body(true, Some(0x3372B)), Some(0x3372B), "MQ101's headsman after MQ101 1000");
        assert_eq!(over_keeps_no_body(true, None), None, "one a running quest holds, a placed one, one no quest made: kept as before");
        assert_eq!(over_keeps_no_body(false, Some(0x3372B)), None, "SK_CREATED_OVER_NO_BODY=0: the old fault, a body no screen shows");
    }

    #[test]
    fn r565_anim_values_round_trip_and_only_open_close_events_count() {
        assert_eq!(anim_state("open"), Some(1));
        assert_eq!(anim_state("Close"), Some(0));
        assert_eq!(anim_state("SnapOpen"), Some(3));
        assert_eq!(anim_state("rotateclosed"), Some(4));
        for ev in ["FullPull", "Up", "playanim01", "trigger01", "opening", ""] {
            assert_eq!(anim_state(ev), None, "{ev}");
        }
        for v in 0..6 {
            assert_eq!(anim_state(anim_event(v).unwrap()), Some(v));
        }
        assert_eq!(anim_event(6), None);
    }

    /// (r1023) A fact on a created number no running quest's alias holds is filed nowhere, wherever it was.
    #[test]
    fn r1023_one_no_quest_holds_is_filed_nowhere() {
        use crate::story::r836 as h;
        let st = h::helgen_story(true);
        let mut p = Pipe::open(None, 7);
        p.set_vm_enable(0xFD00_0012, 1, 1.0, h::HELGEN, h::TAMRIEL);
        p.set_authority("furn", 0xFD00_0012, 5, 1.0, h::HELGEN, h::TAMRIEL);
        p.set_vm_enable(h::GUARD, 1, 1.0, h::HELGEN, h::TAMRIEL);
        assert_eq!(p.made_subjects().into_iter().collect::<Vec<_>>(), vec![0xFD00_0012]);
        let l = file_created(&mut p, &st, &|_| Some(Some((h::TAMRIEL, h::DOOR_POS))), &|_, _| None);
        assert!(l.len() == 1 && l[0].contains("no running quest holds it): 2 facts filed under cell 00000000"), "{l:?}");
        assert_eq!(p.cell_facts(h::HELGEN, u32::MAX).iter().map(|f| f.1).collect::<Vec<_>>(), vec![h::GUARD]);
        assert!(p.take_changes().iter().all(|c| (c.2 == 0) == (c.1 == 0xFD00_0012)), "its change is owed in no cell");
        assert!(file_created(&mut p, &st, &|_| None, &|_, _| None).is_empty(), "once");
    }
}

/// Every fact `calls` make, ledgered as the server's (`set_authority`): the sets for every game and one line per changed fact.
pub fn ledger(pipe: &mut Pipe, st: &Story, calls: &[Call], now: f64) -> (Vec<Out>, Vec<String>) {
    let (mut outs, mut lines) = (Vec::new(), Vec::new());
    if !on() {
        return (outs, lines);
    }
    for c in calls {
        if actor_facts_follow_on() {
            for (k, v) in stale_actor_facts(pipe, st, c) {
                let (cell, space) = st.place_of(k);
                let (o, line) = pipe.set_authority("enable", k, v, now, cell, space);
                if !line.is_empty() {
                    lines.push(format!("{line} ({} by the server's scripts: the actor's enable fact follows, SK_ACTOR_FACT_FOLLOWS)", c.native));
                }
                outs.extend(o);
            }
        }
        let Some((cls, r, v)) = fact_of(st, c) else { continue };
        let (cell, space) = st.place_of(r);
        if cls != "enable" {
            let (o, line) = pipe.set_authority(cls, r, v, now, cell, space);
            if !line.is_empty() {
                // (r836, SK_FACT_GRID_CELL) where it is filed when that is not the plugin's persistent cell: the games' cell
                let filed = if st.fact_grid_cell && st.grid_cell_of(r) == Some(cell) { format!("; filed under its grid square's cell {cell:08X}") } else { String::new() };
                lines.push(format!("{line} ({} by the server's scripts: every game told{filed})", c.native));
            }
            outs.extend(o);
            continue;
        }
        // an enable is the VM's (a game's report of another value is refused: statepipe `vm_refusal`), with its enable-parent subtree
        // as the server's model has it after the call (the engine switches them with the parent): storytrig.rs `ledger_switches`'s rule
        let (o, line) = pipe.set_vm_enable(r, v, now, cell, space);
        outs.extend(o);
        let mut kids = 0;
        for k in st.enable_tree(r).into_iter().filter(|&k| crate::storytrig::switched_kind(st, k)) {
            let (cell, space) = st.place_of(k);
            let (o, l) = pipe.set_vm_enable(k, st.ref_enabled(k) as i32, now, cell, space);
            kids += !l.is_empty() as usize;
            outs.extend(o);
        }
        if !line.is_empty() || kids > 0 {
            lines.push(format!("{line} ({} by the server's scripts, and {kids} of its enable children: every game told)", c.native));
        }
    }
    (outs, lines)
}
