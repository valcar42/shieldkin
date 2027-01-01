//! (r723) A quest item the story made In an actor's inventory is looted off that actor's body through the server, from any game.
//!
//! The case is leg 03's Golden Claw 00039647 (MS13 00039645 alias 11, made In alias 1: Arvel the Swift 00039655; server-rs/data/
//! created-in.txt). The server's model holds the claw In Arvel from the quest's start (`Model::fill_created_items`, round 173;
//! `Story::actor_items`), but nothing said so, and the claw reached the story only through the looting game's own take: a `cont`
//! lease's `done` naming it (`<base>:-1q`, round 429, main.rs `created_item_takes`). A game whose copy of the body held no quest object
//! (a personal `ownc` visit: its engine never made the claw, or made it without the quest-object flag) looted the body and gave the
//! party nothing: no MS13 40, no claw on any screen, and every other game's copy of the body still held its own.
//!
//! So a member's loot of a dead actor's body that ends (the arbiter's accepted `done`, arbitration.rs `Looted`) is decided here, once, by
//! the server (behind SK_ALIAS_ITEM_LOOT until r736, the only path since: proven in the game on 13-14 Dec with stall-mq103-30-claw):
//!   - an `ownc` loot (the looter's copy held no quest object): every created item the server's model still has In the body is taken
//!     (`Story::body_looted`: once each), its scripts run on the server (MS13GoldenClawScript.OnContainerChanged: MS13 40). A `cont`
//!     loot's items are its game's own named takes (round 429's path, run first); what that looter left in its copy stays in it, as in
//!     the engine, and is logged;
//!   - the party holds each item: every member is told to hold one copy (questitems.rs `server_took`), one who joins or rejoins later
//!     too (its `inv load` report); never a second (QuestCarry's `want` counts every copy the player has, the engine's or the party's);
//!   - no copy of the body keeps it, on any screen: the state pipeline's `cont` fact (the item gone from that body, the fact a `cont`
//!     take's `q` word ledgers), told to every game, replayed to a joiner, applied when the body loads there (client StatePipe.cpp kCont);
//!   - the looter stood at the body: in its space, within REACH of where the server has it (a modified client's loot from afar is
//!     refused and logged), and the story has the actor dead (alive, its inventory is its own);
//!   - exactly once through races, resends and reconnects: the arbiter accepts one `done` per lease and per (pid, seq), and the story
//!     takes each item once; a second looter (another game, a race's loser, a resent report) gets nothing more.
//! `Tracker` says in the log where each such item is and when its holder dies. A Realm runs no story: nothing here.
use crate::arbitration::Looted;
use crate::questitems::{self, QuestItems};
use crate::statepipe::{self, Pipe};
use crate::story::{Outcome, Story};
use std::collections::BTreeSet;

/// How far (units, in the body's space) the looter may stand from where the server has the body. Generous: the server's place of a
/// body can lag the games' (an owner's last report, the story's last walk), and a corpse slides in each game's own physics.
pub const REACH: f32 = 1500.0;

/// Whether the looter at `looter` may loot the body at `body` (both (space, position)): Err with why not. A place the server does not
/// know is not judged.
pub fn reach(looter: Option<(u32, [f32; 3])>, body: Option<(u32, [f32; 3])>) -> Result<(), String> {
    let (Some((ls, lp)), Some((bs, bp))) = (looter, body) else { return Ok(()) };
    if ls != 0 && bs != 0 && ls != bs {
        return Err(format!("the looter is in {ls:08X}, the body in {bs:08X}"));
    }
    let d = ((lp[0] - bp[0]).powi(2) + (lp[1] - bp[1]).powi(2) + (lp[2] - bp[2]).powi(2)).sqrt();
    if d > REACH {
        return Err(format!("the looter is {d:.0} units from where the server has the body (reach {REACH:.0})"));
    }
    Ok(())
}

/// What one loot did: the story's outcomes (one per item taken, for the server's `story_outcome`), the items taken (quest, alias,
/// the server's reference, base), the quest items' outs (every member's `want`), the state pipeline's (the `cont` facts) and the lines
/// for the log.
#[derive(Default)]
pub struct Applied {
    pub outcomes: Vec<Outcome>,
    pub taken: Vec<(u32, i32, u32, u32)>,
    pub qitems: Vec<questitems::Out>,
    pub state: Vec<statepipe::Out>,
    pub lines: Vec<String>,
}

/// A member's loot `l` that ended (the arbiter accepted its `done`), the looter's place and the body's as the server has them, the
/// server's clock (`now`, the story's and the state pipeline's) and the wall clock (`unix`, the quest items'). See the module's rule.
#[allow(clippy::too_many_arguments)]
pub fn apply(story: &mut Story, qi: &mut QuestItems, pipe: Option<&mut Pipe>, l: &Looted, looter: Option<(u32, [f32; 3])>, body_at: Option<(u32, [f32; 3])>, now: f64, unix: f64) -> Applied {
    let mut a = Applied::default();
    let Some(body) = l.container() else { return a };
    if !story.is_actor_ref(body) {
        return a; // (a chest's items are the looter's own named takes)
    }
    let held = story.body_items(body);
    if held.is_empty() {
        return a;
    }
    let names = |held: &[(u32, i32, u32, u32)]| held.iter().map(|h| format!("{:08X} ({:08X} alias {})", h.3, h.0, h.1)).collect::<Vec<_>>().join(", ");
    if l.class != "ownc" {
        // (its copy held a quest object: what it took is round 429's take, already run; what it left stays in its copy and the server's)
        a.lines.push(format!("bodyloot: #{}'s loot of {body:08X}'s body ({}) left the server's {} in it: its own copy holds them, the next loot takes them", l.who, l.class, names(&held)));
        return a;
    }
    if !story.is_dead(body) {
        a.lines.push(format!("bodyloot: #{}'s loot of {body:08X} ({}): alive on the story, its inventory is its own: nothing taken", l.who, l.class));
        return a;
    }
    if let Err(why) = reach(looter, body_at) {
        a.lines.push(format!("bodyloot: refused #{}'s loot of {body:08X}'s body: {why}", l.who));
        return a;
    }
    let (cell, space) = story.place_of(body);
    let mut pipe = pipe;
    for (q, al, r, b, out) in story.body_looted(body, now) {
        a.lines.push(format!(
            "story: created item {r:08X} (base {b:08X}, quest {q:08X} alias {al}) taken by #{}'s loot of {body:08X}'s body (the server's take: its copy held no quest object, r723): {} stages",
            l.who,
            out.stages.len()
        ));
        a.outcomes.push(out);
        let (_, qo) = qi.server_took(b, &format!("q:{q:08X}/{al}"), unix);
        a.qitems.extend(qo);
        if let Some(p) = pipe.as_deref_mut() {
            let (o, line) = p.set_authority("cont", b, body as i32, now, cell, space);
            if !line.is_empty() {
                a.lines.push(format!("state: {line}"));
            }
            a.state.extend(o);
        }
        a.taken.push((q, al, r, b));
    }
    a
}

/// Where the story's created quest items in actors are, said once each, and each holder's death, said once: the server's own model
/// of the item, in the log. Asked at most every 2 s of the server's clock.
#[derive(Default)]
pub struct Tracker {
    seen: BTreeSet<(u32, bool)>,
    next: f64,
}

impl Tracker {
    pub fn new() -> Tracker {
        Tracker::default()
    }

    pub fn report(&mut self, story: &mut Story, now: f64) -> Vec<String> {
        if now < self.next {
            return Vec::new();
        }
        self.next = now + 2.0;
        let mut v = Vec::new();
        for (q, a, r, b, holder, dead) in story.actor_items() {
            if self.seen.len() >= 4096 {
                break;
            }
            let name = story.name(q);
            if self.seen.insert((r, false)) {
                v.push(format!("story: alias item {r:08X} (base {b:08X}, {name} {q:08X} alias {a}) is in {holder:08X}'s inventory: the server's own copy; a member's loot of the dead body takes it (r723)"));
            }
            if dead && self.seen.insert((r, true)) {
                v.push(format!("story: {holder:08X} is dead: its body holds the server's {b:08X} ({name} alias {a}); the first member's loot of it, from any game, takes it for the party"));
            }
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r723_the_looter_stands_at_the_body() {
        let at = |s: u32, x: f32| Some((s, [x, 0.0, 0.0]));
        assert!(reach(at(7, 0.0), at(7, 300.0)).is_ok(), "beside the body");
        assert!(reach(at(7, 0.0), at(7, REACH - 1.0)).is_ok(), "within reach");
        assert!(reach(at(7, 0.0), at(7, REACH + 1.0)).is_err(), "beyond reach: refused");
        assert!(reach(at(7, 0.0), at(8, 10.0)).is_err(), "another space: refused");
        assert!(reach(None, at(7, 0.0)).is_ok() && reach(at(7, 0.0), None).is_ok(), "a place not known is not judged");
    }

    #[test]
    fn r723_a_looted_key_names_its_container_and_what_left_it() {
        let l = Looted { who: 2, pid: "bbbbbbbb22222222".into(), key: "cont:00039655".into(), class: "ownc".into(), detail: "0000000F:-12 00039647:-1q 00012EB7:1".into(), seq: 1 };
        assert_eq!(l.container(), Some(0x0003_9655));
        assert_eq!(l.took(), vec![0x0F, 0x0003_9647], "the gold and the claw left it; a put-in is no take");
        assert_eq!(Looted { key: "item:00039655".into(), ..l.clone() }.container(), None, "an item key is no container");
        assert_eq!(Looted { key: "cont:00000000".into(), ..l }.container(), None);
    }
}
