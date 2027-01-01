//! The world state the story's commands left, for a game that comes back (a relaunched player loads a save from
//! before them): per reference, the latest of each kind of state command (enabled, open, locked, activation
//! blocked, destroyed, motion type, where it was moved), replayed to that game on its rejoin. Only commands that
//! set a state are kept, so applying one again is harmless (Enable on an enabled reference, SetOpen(true) on an
//! open door, MoveTo the same marker); counted things (AddItem, RemoveItem), the player, actor behaviour (packages,
//! scenes, idles: those go to the game that runs the actor) and anything moved relative to the player are not.
//! (Why not a replay of the command stream since the game's last sequence: the games don't acknowledge commands,
//! a save can be older than any sequence the server knows, and most of the stream isn't idempotent: scenes,
//! idles, items, combat.)

use crate::net::CmdArg;
use crate::story::{Call, Route};
use std::collections::BTreeMap;

/// The state group of a native ("ObjectReference.Enable" -> "enabled"), if it's one that is replayed.
fn group(native: &str) -> Option<&'static str> {
    let method = native.rsplit('.').next()?.to_ascii_lowercase();
    Some(match method.as_str() {
        "enable" | "enablenowait" | "disable" | "disablenowait" => "enabled",
        "setopen" => "open",
        "lock" => "lock",
        "setlocklevel" => "locklevel",
        "blockactivation" => "blockactivation",
        "setdestroyed" => "destroyed",
        "setmotiontype" => "motion",
        "moveto" | "movetomyeditorlocation" | "movetonode" | "setposition" => "position",
        _ => return None,
    })
}

#[derive(Default)]
pub struct Record {
    latest: BTreeMap<(u32, &'static str), (u32, Call)>, // (reference, group) -> (quest, the call as sent)
    pub kept: u64,
    registered: BTreeMap<(u32, String), (u32, Call)>, // (r975) (listener, arguments) -> as sent
}

pub fn on() -> bool {
    std::env::var("SK_STANDING_REPLAY").map_or(true, |v| v.trim() != "0") // (r975, 12-23)
}

/// (r975) An actor's enable or disable: the state it asks for.
pub fn actor_switch(c: &Call) -> Option<bool> {
    (matches!(c.route, Route::Owner(_)) && group(&c.native) == Some("enabled")).then(|| c.native.to_ascii_lowercase().contains(".enable"))
}

impl Record {
    /// A command the story sent everyone (or a game's own change mirrored to the others).
    pub fn note(&mut self, quest: u32, c: &Call, player_ref: u32) {
        if !matches!(c.route, Route::Everyone) || c.alias >= 0 || c.target == 0 || c.target == player_ref {
            return;
        }
        if c.args.iter().any(|a| matches!(a, CmdArg::Form(f, _) if *f == player_ref)) {
            return; // (moved to the player, or anything about the player: each game's own)
        }
        if let Some(g) = group(&c.native) {
            self.latest.insert((c.target, g), (quest, c.clone()));
            self.kept += 1;
        }
    }

    /// (r975, 12-23, `SK_STANDING_REPLAY`, default on) `note`, and what it leaves out though every game was told it: an actor's switch and
    /// motion type (route `Owner`: no game runs an actor since r847, main.rs `story_to_all`, so its commands go to all), SetNoFavorAllowed,
    /// and the animation events a script registered for (one per listener and event; an unregister takes it back). A cell's set-up runs
    /// once for the party (cellload.rs) and each game drops its own run (r888): a game that joined later had none of these.
    pub fn note_all(&mut self, quest: u32, c: &Call, player_ref: u32) {
        self.note(quest, c, player_ref);
        if !on() || c.alias >= 0 || c.target == 0 || c.target == player_ref {
            return;
        }
        let actor = matches!(c.route, Route::Owner(_));
        if !actor && !matches!(c.route, Route::Everyone) {
            return;
        }
        let n = c.native.to_ascii_lowercase();
        let key = (c.target, format!("{:?}", c.args));
        match n.as_str() {
            "form.registerforanimationevent" => {
                self.registered.insert(key, (quest, c.clone()));
            }
            "form.unregisterforanimationevent" => {
                self.registered.remove(&key);
            }
            "objectreference.setnofavorallowed" => {
                self.latest.insert((c.target, "nofavor"), (quest, c.clone()));
            }
            _ if actor => {
                if let Some(g @ ("enabled" | "motion")) = group(&n) {
                    self.latest.insert((c.target, g), (quest, c.clone()));
                }
            }
            _ => {}
        }
    }

    pub fn len(&self) -> usize {
        self.latest.len()
    }

    pub fn is_empty(&self) -> bool {
        self.latest.is_empty()
    }

    /// What a rejoining game is sent: every reference's latest state, positions last (a reference enabled first,
    /// then moved).
    pub fn replay(&self) -> Vec<(u32, Call)> {
        let mut v: Vec<_> = self.latest.iter().filter(|((_, g), _)| *g != "position").map(|(_, c)| c.clone()).collect();
        v.extend(self.registered.values().cloned());
        v.extend(self.latest.iter().filter(|((_, g), _)| *g == "position").map(|(_, c)| c.clone()));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAYER: u32 = 0x14;

    fn call(native: &str, target: u32, args: Vec<CmdArg>) -> Call {
        Call { native: native.into(), target, alias: -1, args, route: Route::Everyone, root: Default::default() }
    }

    #[test]
    fn replay_keeps_the_latest_state_per_reference_and_kind() {
        let mut r = Record::default();
        r.note(1, &call("ObjectReference.Disable", 0xA, vec![CmdArg::Bool(false)]), PLAYER);
        r.note(1, &call("ObjectReference.Enable", 0xA, vec![CmdArg::Bool(false)]), PLAYER);
        r.note(1, &call("ObjectReference.SetOpen", 0xA, vec![CmdArg::Bool(true)]), PLAYER);
        r.note(2, &call("ObjectReference.MoveTo", 0xB, vec![CmdArg::Form(0xC, "ObjectReference".into())]), PLAYER);
        let out = r.replay();
        assert_eq!(out.len(), 3);
        assert!(out.iter().any(|(_, c)| c.native == "ObjectReference.Enable" && c.target == 0xA));
        assert!(!out.iter().any(|(_, c)| c.native == "ObjectReference.Disable"));
        assert_eq!(out.last().unwrap().1.native, "ObjectReference.MoveTo", "positions last");
    }

    #[test]
    fn replay_leaves_out_counted_things_the_player_behaviour_and_moves_to_the_player() {
        let mut r = Record::default();
        r.note(1, &call("ObjectReference.AddItem", 0xA, vec![]), PLAYER);
        r.note(1, &call("ObjectReference.Enable", PLAYER, vec![]), PLAYER);
        r.note(1, &call("ObjectReference.MoveTo", 0xB, vec![CmdArg::Form(PLAYER, "Actor".into())]), PLAYER);
        r.note(1, &Call { route: Route::Owner(0xD), ..call("ObjectReference.Disable", 0xD, vec![]) }, PLAYER);
        r.note(1, &Call { alias: 3, ..call("ObjectReference.Disable", 0xE, vec![]) }, PLAYER);
        r.note(1, &call("Scene.Start", 0xF, vec![]), PLAYER);
        assert!(r.is_empty());
    }

    #[test]
    fn r975_what_every_game_was_told_reaches_a_joiner() {
        let mut r = Record::default();
        let ev = |e: &str| vec![CmdArg::Form(9, "objectreference".into()), CmdArg::Str(e.into())];
        let owner = |c: Call| Call { route: Route::Owner(c.target), ..c };
        r.note_all(0, &owner(call("ObjectReference.Enable", 9, vec![CmdArg::Bool(false)])), PLAYER);
        r.note_all(0, &owner(call("Form.RegisterForAnimationEvent", 9, ev("giantStompEffect"))), PLAYER);
        r.note_all(0, &owner(call("Form.RegisterForAnimationEvent", 9, ev("gone"))), PLAYER);
        r.note_all(0, &owner(call("Form.UnregisterForAnimationEvent", 9, ev("gone"))), PLAYER);
        r.note_all(0, &owner(call("Actor.EvaluatePackage", 9, vec![])), PLAYER);
        r.note_all(0, &owner(call("ObjectReference.MoveTo", 9, vec![CmdArg::Form(0xC, "ObjectReference".into())])), PLAYER);
        r.note_all(0, &call("ObjectReference.SetNoFavorAllowed", 0xA, vec![CmdArg::Bool(true)]), PLAYER);
        let out: Vec<(u32, String)> = r.replay().into_iter().map(|(_, c)| (c.target, c.native)).collect();
        let want = [(9, "ObjectReference.Enable"), (0xA, "ObjectReference.SetNoFavorAllowed"), (9, "Form.RegisterForAnimationEvent")];
        assert_eq!(out, want.map(|(t, n)| (t, n.to_string())));
        assert_eq!(actor_switch(&owner(call("ObjectReference.DisableNoWait", 9, vec![]))), Some(false));
    }
}
