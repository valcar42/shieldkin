//! (r1017; r1018's finding 4, docs/re/WIRE.md) What the story's scripts ask of the characters its quests create (FDxxxxxx: story.rs
//! `is_story_made`). No game has a form of that number, so story.rs `route_of` sends no command on one (or naming one) to any game; until
//! now it dropped them all without a word. Here each such call is either APPLIED by the server to its own character (`applied`, with
//! how it reaches the games) or it is said in the log once per (quest, alias, call) and counted (`Unapplied`). SK_CREATED_CALLS=0: as
//! before (no idle shown, a Delete no fact, nothing said).
//! tests/r1017_created_calls.rs reads every call Act 1 makes on one from the compiled scripts and pins which are not applied.
use crate::net::CmdArg;
use crate::papyrus::model::PLAYER_REF;
use crate::story::{is_story_made, Call};
use sk_sim::present::Show;
use std::collections::BTreeSet;

/// `SK_CREATED_CALLS` (default on; =0 off).
pub fn on() -> bool {
    !matches!(std::env::var("SK_CREATED_CALLS").ok().as_deref().map(str::trim), Some("0" | "off" | "false" | "no"))
}

/// How the server applies `native` (class.method) on its own created character, None when it does not. `at_player`: its first argument
/// is the player.
pub fn applied(native: &str, at_player: bool) -> Option<&'static str> {
    let method = native.rsplit('.').next().unwrap_or(native).to_ascii_lowercase();
    match method.as_str() {
        "enable" | "enablenowait" | "disable" | "disablenowait" | "delete" => Some("the enable fact (storyfacts.rs)"),
        "startcombat" if at_player => Some("the server's own fight (main.rs story_foe)"),
        "startcombat" if pairs_on() => Some("the server's own fight between the two (main.rs story_pairs)"),
        "playidle" => Some("ShieldKin.Show, the idle's graph event (idle_show)"),
        "moveto" => Some("its place on the server (Model::place_in, regions.script_move)"),
        "setactorvalue" | "setav" => Some("the story's own value (natives.rs; a foe's aggression is read from it)"),
        _ => None,
    }
}

/// (r1021) The same for a call on something else that names a created character. An Activate the server ran never comes here as a call
/// (natives.rs: no game's command); one that does was not run.
pub fn applied_naming(native: &str) -> Option<&'static str> {
    match native.rsplit('.').next().unwrap_or(native).to_ascii_lowercase().as_str() {
        "startcombat" if pairs_on() => Some("the server's own fight between the two (main.rs story_pairs)"),
        "activate" if activate_on() => Some("the server's VM runs the target's activation (natives.rs), the presser's motion shown (press_show)"),
        // (a script's registration for an animation event is the server VM's own: natives.rs `anim_watches`)
        "registerforanimationevent" | "unregisterforanimationevent" => Some("the server's VM keeps the registration"),
        _ => None,
    }
}

/// `SK_STORY_PAIRS` (default on; =0 off): a script's StartCombat between two actors, one of them created, is the server's fight between
/// those two bodies (main.rs `story_pairs`, fights.rs `story_pair`). Off: the story hears stand-in blows and nobody fights (duels.rs).
pub fn pairs_on() -> bool {
    !matches!(std::env::var("SK_STORY_PAIRS").ok().as_deref().map(str::trim), Some("0" | "off" | "false" | "no")) // (r1021, 12-25)
}

/// `SK_STORY_SPAWN_OFF` (default on; =0 off): a script's Disable, Delete or StopCombat of a created character reaches the server's spawn
/// of it (main.rs `spawns_put_off`). Off: asked by a number the fights do not know, the spawn stays.
pub fn spawn_off_on() -> bool {
    !matches!(std::env::var("SK_STORY_SPAWN_OFF").ok().as_deref().map(str::trim), Some("0" | "off" | "false" | "no")) // (r1021, 12-25)
}

/// `SK_CREATED_ACTIVATE` (default on; =0 off): sk-papyrus `Model::created_activate`'s switch.
pub fn activate_on() -> bool {
    std::env::var("SK_CREATED_ACTIVATE").map_or(true, |v| v.trim() != "0") // (r1021, 12-25)
}

/// (r1021) The motion of `body` activating a furniture whose base has `keywords` (a chain, a lever): the idle the engine's furniture tree
/// picks for it, the one under a parent whose every HasKeyword of the target holds (its other conditions, the seat's state, are not judged) (idles.txt: the keep's
/// chain FURN 00109A7D, keyword 00106514, IdlePullChain 00106515 -> IdlePullChainEnter 00106516). None: the data has none (a listed gap).
pub fn press_show(body: u32, keywords: &[u32]) -> Option<Show> {
    const HAS_KEYWORD: u16 = 560;
    let idles = sk_sim::idles::Idles::installed();
    // every keyword it asks of the target, not one of them (the bar counter's wipe shares one keyword with the chain and asks for two more)
    let asks = |i: &sk_sim::idles::Idle| {
        let mut words = i.conds.iter().filter(|c| c.func == HAS_KEYWORD && c.run == 1).peekable();
        words.peek().is_some() && words.all(|c| c.op == 0 && c.value == 1.0 && keywords.contains(&c.p1))
    };
    let tree = idles.idles.values().filter(|i| asks(i)).flat_map(|i| std::iter::once(i.form).chain(idles.children(i.form)));
    let event = tree.filter_map(|f| idles.idles.get(&f)).map(|i| i.event.clone()).find(|e| has_event(e))?;
    Some(Show::Anim { actor: body, event })
}

/// (idles.txt writes an idle with no event as `-`)
fn has_event(e: &str) -> bool {
    !matches!(e, "" | "-")
}

/// An `Actor.PlayIdle` on a created character as the show every game plays on its body (`body`: the reference the games know it by).
/// None: another call, or an idle the data has no event of.
pub fn idle_show(c: &Call, body: u32) -> Option<Show> {
    if c.alias >= 0 || !is_story_made(c.target) || !c.native.eq_ignore_ascii_case("Actor.PlayIdle") {
        return None;
    }
    let Some(CmdArg::Form(idle, _)) = c.args.first() else { return None };
    let event = sk_sim::idles::Idles::installed().idles.get(idle).map(|i| i.event.clone()).filter(|e| has_event(e))?;
    Some(Show::Anim { actor: body, event })
}

/// The calls on (or naming) a created character that the server does not apply: said once each, all counted.
#[derive(Default, Debug)]
pub struct Unapplied {
    said: BTreeSet<(u32, i32, String)>,
    pub count: u64,
}

impl Unapplied {
    /// `who`: the (quest, alias) a run-time reference is the character of (None: no character). -> the lines to log.
    pub fn note(&mut self, calls: &[Call], who: impl Fn(u32) -> Option<(u32, i32)>) -> Vec<String> {
        let mut out = Vec::new();
        for c in calls {
            let on_it = c.alias < 0 && is_story_made(c.target);
            let named = c.args.iter().find_map(|a| match a {
                CmdArg::Form(f, _) if is_story_made(*f) => Some(*f),
                _ => None,
            });
            let at_player = matches!(c.args.first(), Some(CmdArg::Form(PLAYER_REF, _)));
            let r = if on_it { c.target } else if let Some(f) = named { f } else { continue };
            let done = !on_it && applied_naming(&c.native).is_some() || on_it && applied(&c.native, at_player).is_some() && (!c.native.eq_ignore_ascii_case("Actor.PlayIdle") || idle_show(c, r).is_some());
            let Some((quest, alias)) = who(r).filter(|_| !done) else { continue };
            self.count += 1;
            let call = format!("{}{}", c.native, if on_it { "" } else { " (naming it)" });
            if self.said.insert((quest, alias, call.to_ascii_lowercase())) {
                out.push(format!("created: NOT APPLIED {call} on {quest:08X}.{alias} ({r:08X}): the server does not do this to its own character and no game is told (#{} so far)", self.count));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(native: &str, target: u32, args: Vec<CmdArg>) -> Call {
        Call { native: native.into(), target, alias: -1, args, route: crate::story::Route::Dropped, root: Default::default() }
    }

    #[test]
    fn what_the_server_does_not_apply_is_said_once_and_counted() {
        let form = |f: u32| CmdArg::Form(f, String::new());
        let who = |r: u32| (r == 0xFD00_0035).then_some((0x3372B, 47));
        let mut u = Unapplied::default();
        let quiet = [
            call("ObjectReference.Disable", 0xFD00_0035, vec![]),
            call("Actor.StartCombat", 0xFD00_0035, vec![form(PLAYER_REF)]),
            call("Form.UnregisterForAnimationEvent", 0x3372B, vec![form(0xFD00_0035)]),
            call("Actor.StopCombat", 0x1A2B3, vec![]),
            call("Actor.StopCombat", 0xFD00_0099, vec![]), // no character of a quest
        ];
        assert!(u.note(&quiet, who).is_empty() && u.count == 0);
        let loud = [call("Actor.SetOutfit", 0xFD00_0035, vec![form(0x1A2B3)]), call("ObjectReference.MoveTo", 0x1A2B3, vec![form(0xFD00_0035)])];
        let said = u.note(&loud, who);
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said[0].starts_with("created: NOT APPLIED Actor.SetOutfit on 0003372B.47 (FD000035)"), "{said:?}");
        assert!(u.note(&loud, who).is_empty(), "once per (quest, alias, call)");
        // (r1021) a fight between two actors and an Activate by one are applied
        let now = [call("Actor.StartCombat", 0xFD00_0035, vec![form(0x1A2B3)]), call("ObjectReference.Activate", 0x1A2B3, vec![form(0xFD00_0035)])];
        assert!(u.note(&now, who).is_empty() && u.count == 4);
        assert_eq!(u.count, 4, "every one counted");
    }
}
