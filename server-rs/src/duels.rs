//! The story's fights between two of its own actors (mq-run round 163): a script's `Actor.StartCombat` whose target is another
//! actor, not the player. MQ206 140's Fragment_27: `SetEnemy(AncientAlduinFaction, PaarthurnaxFaction, false, false)` then
//! `Paarthurnax.StartCombat(Alduin)`; MQ206PaarthurnaxScript.OnHit (state waitingForAlduin, alias 62) sets 160 when its akAggressor is
//! `Alias_Alduin.GetRef()`. No player can strike Paarthurnax as Alduin, so before this round 160 waited on a game's engine and its
//! report (refused: the server owns it) and never came.
//!
//! The server is the only authority: it runs the pair's fight, and each blow is the story's `OnHit` on the struck actor with the other
//! as the aggressor (Story::tick_with, sk-papyrus host.rs `hit`). The engine's rules this follows:
//! - the actor the script started combat on is struck first (the attacker's first attack), and the struck one answers (the victim's
//!   turn after a hit: AI.md 19, `ai/assault.rs`): it takes its attacker as a combat target;
//! - the fight ends on `StopCombat` of either, on either's `Disable` / `Delete`, or on the script starting a new fight for the attacker.
//!
//! Stand-ins (not decompiled, COMBAT.md "Not decompiled": the group's target selection, the dragons' flight attacks): the first blow
//! lands `FIRST_BLOW` s after the StartCombat (the attacker's approach), the answer `ANSWER` s after it, then each strikes in turn every
//! `EVERY` s. The blows carry no damage: both MQ206 actors are essential (the story's protected NPCs; a fall is the fights' keep-down,
//! never this), and the story hears only the hit. SK_STORY_DUELS=0: off (the story's StartCombat on an actor is the games' alone, as
//! before).

use crate::net::CmdArg;
use crate::papyrus::model::PLAYER_REF;

/// The attacker's first blow, seconds after the StartCombat (stand-in: its approach)
pub const FIRST_BLOW: f64 = 5.0;
/// The struck actor's answer, seconds after the first blow (stand-in: the victim's turn)
pub const ANSWER: f64 = 3.0;
/// Then each strikes in turn this often (stand-in: an attack's recovery)
pub const EVERY: f64 = 6.0;

/// Whether the server runs the story's actor-on-actor fights (SK_STORY_DUELS=0: off).
pub fn on() -> bool {
    std::env::var("SK_STORY_DUELS").map_or(true, |v| v != "0")
}

#[derive(Clone, Debug, PartialEq)]
pub struct Duel {
    pub attacker: u32,
    pub target: u32,
    /// when the StartCombat came (None until the next tick stamps it)
    pub since: Option<f64>,
    /// blows struck so far (even: the attacker's turn next)
    pub blows: u32,
}

#[derive(Default, Debug)]
pub struct Duels {
    pub live: Vec<Duel>,
    /// (struck, aggressor) pairs already logged (a blow is logged once per pair)
    pub said: std::collections::BTreeSet<(u32, u32)>,
}

impl Duels {
    /// The story's calls of an outcome: a StartCombat by an actor on another actor (not the player, not None) starts a fight (one per
    /// attacker: a new StartCombat replaces its last); a StopCombat, Disable or Delete of either ends it.
    pub fn note_calls(&mut self, calls: &[crate::story::Call]) {
        for c in calls {
            let n = c.native.to_ascii_lowercase();
            if c.target == 0 {
                continue;
            }
            if n == "actor.startcombat" {
                let Some(CmdArg::Form(t, _)) = c.args.first() else { continue };
                let t = *t;
                if t == 0 || t == PLAYER_REF || t == c.target {
                    continue;
                }
                self.live.retain(|d| d.attacker != c.target);
                self.live.push(Duel { attacker: c.target, target: t, since: None, blows: 0 });
            } else if n == "actor.stopcombat" || n == "objectreference.disable" || n == "objectreference.delete" {
                self.live.retain(|d| d.attacker != c.target && d.target != c.target);
            }
        }
    }

    /// The blows due by `now`, as (struck, aggressor), in order. `alive` says whether an actor can still fight (enabled, not dead): a
    /// fight with one gone ends.
    pub fn due(&mut self, now: f64, alive: impl Fn(u32) -> bool) -> Vec<(u32, u32)> {
        self.live.retain(|d| alive(d.attacker) && alive(d.target));
        let mut out = Vec::new();
        for d in &mut self.live {
            let since = *d.since.get_or_insert(now);
            loop {
                let at = since + FIRST_BLOW + if d.blows == 0 { 0.0 } else { ANSWER + EVERY * (d.blows - 1) as f64 };
                if at > now {
                    break;
                }
                out.push(if d.blows % 2 == 0 { (d.target, d.attacker) } else { (d.attacker, d.target) });
                d.blows += 1;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::story::Call;

    const PAARTHURNAX: u32 = 0x0003_C57C;
    const ALDUIN: u32 = 0x0004_424B;

    fn call(native: &str, target: u32, arg: Option<u32>) -> Call {
        Call { native: native.into(), target, alias: -1, args: arg.map(|a| vec![CmdArg::Form(a, String::new())]).unwrap_or_default(), route: crate::story::Route::Everyone, root: Default::default() }
    }

    /// MQ206 140: Paarthurnax.StartCombat(Alduin). Paarthurnax strikes first, then Alduin answers (the blow MQ206PaarthurnaxScript's
    /// OnHit sets 160 on), then in turn. A StartCombat on the player is the fights' (`story_combat`), never a duel.
    #[test]
    fn an_actor_on_an_actor_trades_blows_attacker_first() {
        let mut d = Duels::default();
        d.note_calls(&[call("Actor.StartCombat", ALDUIN, Some(PLAYER_REF)), call("Actor.StartCombat", PAARTHURNAX, Some(ALDUIN))]);
        assert_eq!(d.live.len(), 1, "only the actor-on-actor StartCombat");
        assert!(d.due(10.0, |_| true).is_empty(), "stamped, nothing yet");
        assert!(d.due(14.9, |_| true).is_empty());
        assert_eq!(d.due(15.0, |_| true), vec![(ALDUIN, PAARTHURNAX)], "the attacker's first blow");
        assert_eq!(d.due(18.0, |_| true), vec![(PAARTHURNAX, ALDUIN)], "Alduin's answer");
        assert_eq!(d.due(30.0, |_| true), vec![(ALDUIN, PAARTHURNAX), (PAARTHURNAX, ALDUIN)]);
    }

    #[test]
    fn stop_disable_or_a_gone_actor_ends_it() {
        let mut d = Duels::default();
        d.note_calls(&[call("Actor.StartCombat", PAARTHURNAX, Some(ALDUIN))]);
        d.note_calls(&[call("Actor.StopCombat", PAARTHURNAX, None)]);
        assert!(d.live.is_empty());
        d.note_calls(&[call("Actor.StartCombat", PAARTHURNAX, Some(ALDUIN))]);
        d.note_calls(&[call("ObjectReference.Disable", ALDUIN, None)]);
        assert!(d.live.is_empty());
        d.note_calls(&[call("Actor.StartCombat", PAARTHURNAX, Some(ALDUIN))]);
        d.due(0.0, |_| true);
        assert!(d.due(100.0, |a| a != ALDUIN).is_empty(), "Alduin gone: no blows");
        assert!(d.live.is_empty());
    }
}
