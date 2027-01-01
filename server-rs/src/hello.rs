//! Idle Hellos decided by the server (mq-run round 137; `--no-server-hellos` turns it off). Some main-quest stages are set by an NPC's
//! **Hello**: the engine has the NPC greet a player who comes near on its own, and the line's End fragment sets the stage (MQ102A 60:
//! Hadvar's 0002C654 in topic MQ102Hello, `setstage 60`). Until this round the server answered only Talks and ForceGreet packages, so
//! the stage came from whichever game's engine said the line (a client's authority, refused or raced). Now the server decides it:
//!
//! - **When** (decompiled, docs/re/AI.md 14.3 "When an NPC greets", SE 38601 from SE 38606; sk-sim `dialogue::GreetClock`): per
//!   update, nothing while the NPC is in dialogue; with the player detected, within fAIMinGreetingDistance (150, exe default: Skyrim.esm
//!   does not override it) and the greeting timer (process +0x314) run out, its package allowing Hellos (interrupt flag 0x1) and its
//!   dialogue target not the player, it says Hello; a begun greeting restarts the timer at fAIGreetingTimer (5, Skyrim.esm) and the
//!   exclusive one at fAIExclusiveGreetingTimer (2.5). The timers run down only while the NPC detects the player and is not in dialogue.
//! - **What** (`Talks::hello`): the Story Manager's Hello (7, 79) over the running quests (14.3 step 3, `story_pick`), its conditions
//!   run on the server (subject the NPC, target the nearest player). Scope: only an info that carries a fragment (a story greeting,
//!   `talk::hello_in_scope`); an ambient one is each game's engine's own and only restarts the server's timer.
//! - **Said once for the party**: a conversation of one line held by no player (`talking <npc> <conv> 0`, `line`, `end`): every game
//!   has the NPC say the server's line (client/src/Talk.cpp `SayHere`), its Begin and End fragments run in the server's VM.
//!
//! Stand-ins, named (not decompiled or not modelled): the topic SE 36376 says is taken to be the Story Manager's Hello (14.3 step 3; the
//! call was not followed); detection is the server sim's where it runs the NPC, else "not sneaking" (as forcegreet.rs); the remaining
//! greet gates (`GreetView::may_greet`: can see, sit/sleep state, the player not flagged, SE 38482) are taken as passing; the End event
//! comes at once, not when the voice ends; with several players the nearest one in the NPC's space is "the player" (the engine has one);
//! a package the server does not know allows Hellos.

use sk_sim::ai::dialogue::{Greet, GreetClock, GreetView, GREET};

/// (r898, 2026-12-20) `SK_SERVER_BARKS` (default on; `=0` off: as before, an ambient Hello is each game's own engine's and only the
/// alias-held story NPCs are greeted by the server). On: every Hello the server decides is said by the server to every game (a
/// one-line conversation held by no player, as a story Hello: the same line on every screen), ambient ones too, and the NPCs the
/// server's sim runs in a player's space greet as well as the story's (main.rs `tick_hellos`). The client's `[Experimental]
/// BlockEngineBarks` (default 1) keeps its engine's own Hello (0x1405E2270, SE 36376) and its own (category, subtype) lines
/// (0x1406580B0, SE 38350: idle chatter, combat barks) from being said by any actor but our player. A Hello whose conditions read
/// what the server cannot judge is not said (counted, `dlg: hello: .. not decided`), never guessed. Not yet the server's: idle
/// chatter (7, 94) and the combat barks (silent in a session until they are).
pub fn barks_on() -> bool {
    std::env::var("SK_SERVER_BARKS").map_or(true, |v| v != "0")
}
use sk_sim::ai::talk::Hello;
use sk_sim::rng::{stream, Rolls};
use std::collections::BTreeMap;

/// A story NPC as the server knows it this pass.
#[derive(Clone, Debug, PartialEq)]
pub struct Npc {
    pub npc: u32,
    pub space: u32,
    pub pos: [f32; 3],
    /// its running package's interrupt flags lack 0x1 (Hellos to player); false when the package is unknown (stand-in)
    pub hellos_off: bool,
    /// in a conversation (or one is asked of it), dead, unconscious: the early outs
    pub blocked: bool,
    /// (r1092) its voice plays a line of the server's (barks.rs `voice_plays`): the early out "the actor's voice playing"; its greeting
    /// timer runs on, as the engine's does out of dialogue
    pub voice: bool,
    /// (r899) idle chatter allowed: its running package's interrupt flag 0x80 (Some(true) set, Some(false) clear); None: the package
    /// is not known (not judged: no chatter, counted)
    pub chatter: Option<bool>,
}

/// A player the NPC could greet.
#[derive(Clone, Debug, PartialEq)]
pub struct Player {
    pub conn: u16,
    pub pid: String,
    pub space: u32,
    pub pos: [f32; 3],
    /// GetDetected's answer for this NPC when the server knows it (its sim runs the NPC); None: the stand-in (not sneaking)
    pub detected: Option<bool>,
    pub sneaking: bool,
}

/// A Hello to ask of the talk server (talk.rs `hello`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    pub npc: u32,
    pub conn: u16,
    pub pid: String,
}

#[derive(Default)]
pub struct Hellos {
    clocks: BTreeMap<u32, GreetClock>,
    tick: u64,
    pub asked: u64,
    /// (r899, SK_SERVER_CHATTER) the idle chatter (7, 94) the last passes decided, for main.rs to ask of the talk server (taken)
    pub chatter: Vec<Ask>,
    /// (r1092) the NPCs whose Hello was due at the last passes and held back by their voice (taken: barks.rs `say_held` logs them)
    pub held: Vec<u32>,
    /// (r899) chatter not judged: an NPC whose package is unknown, its chatter timer run out
    pub chatter_unjudged: u64,
}

fn d2(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|k| (a[k] - b[k]).powi(2)).sum()
}

impl Hellos {
    pub fn new() -> Hellos {
        Hellos::default()
    }

    /// One update of every story NPC's greeting clock (`dt` seconds since the last): the Hellos to ask now.
    pub fn pass(&mut self, npcs: &[Npc], players: &[Player], dt: f32) -> Vec<Ask> {
        self.tick += 1;
        let live: std::collections::BTreeSet<u32> = npcs.iter().map(|n| n.npc).collect();
        self.clocks.retain(|n, _| live.contains(n));
        let mut out = Vec::new();
        for n in npcs {
            // the player: the nearest one in the NPC's space (the engine has one player)
            let Some(p) = players.iter().filter(|p| p.space == n.space && n.space != 0).min_by(|a, b| d2(a.pos, n.pos).total_cmp(&d2(b.pos, n.pos)).then(a.conn.cmp(&b.conn))) else {
                continue;
            };
            let detects = p.detected.unwrap_or(!p.sneaking);
            let clock = self.clocks.entry(n.npc).or_default();
            clock.tick(dt, detects, n.blocked);
            // (r899, SK_SERVER_CHATTER) idle chatter is the server's where it knows the package's flag 0x80; the other idle chatter
            // gates (SE 38818's procedure override, SE 36426, the package type 0x12) are taken as passing (named stand-in)
            let chatter = crate::barks::chatter_on() && n.chatter == Some(true);
            if crate::barks::chatter_on() && n.chatter.is_none() && clock.chatter <= 0.0 && !n.blocked {
                self.chatter_unjudged += 1;
            }
            let dist_sq = d2(p.pos, n.pos);
            if n.voice && !n.blocked && !n.hellos_off && detects && clock.greeting <= 0.0 && dist_sq <= GREET.min_greeting_distance * GREET.min_greeting_distance {
                self.held.push(n.npc);
            }
            let view = GreetView {
                blocked: n.blocked || n.voice,
                detects_player: detects,
                may_greet: true,
                hellos_off: n.hellos_off,
                chatter_off: !chatter, // (before r899: always off, each game's own)
                may_chatter: chatter,
                talking_to_player: n.blocked,
                dist_sq,
            };
            let mut rolls = Rolls { seed: 0x6865_6c6c, entity: n.npc, stream: stream::AI, tick: self.tick, n: 0 };
            match clock.update(&GREET, &view, dt, &mut rolls) {
                Greet::Hello => {
                    self.asked += 1;
                    out.push(Ask { npc: n.npc, conn: p.conn, pid: p.pid.clone() });
                }
                Greet::IdleChatter => self.chatter.push(Ask { npc: n.npc, conn: p.conn, pid: p.pid.clone() }),
                Greet::Nothing => {}
            }
        }
        out
    }

    /// What the talk server's flush made of the asked Hellos: a begun greeting (the server's story line, or an ambient one each game's
    /// engine says) restarts the NPC's timers (SE 36376); nothing said leaves them run out (asked again next update).
    pub fn results(&mut self, r: &[(u32, Hello)]) {
        for &(npc, h) in r {
            if matches!(h, Hello::Story(_) | Hello::Ambient(_)) {
                self.clocks.entry(npc).or_default().started_greeting(&GREET);
            }
        }
    }

    /// The NPC's greeting timer (tests and the log).
    pub fn timer(&self, npc: u32) -> Option<f32> {
        self.clocks.get(&npc).map(|c| c.greeting)
    }
}

/// One Hello pass headless, as main.rs `tick_hellos` + `flush_talk` run it (the leg replay and the tests): the story's alias-held NPCs
/// where the story has them, the asked Hellos decided by `talk`, their fragments run on `st` after the answers (a Hello is said and
/// ended at once: nothing is decided after its fragment). Returns the answers for the games and each fragment run with its outcome.
#[allow(clippy::type_complexity)]
pub fn pass_story(h: &mut Hellos, talk: &mut crate::talk::TalkServer, st: &mut crate::story::Story, players: &[Player], dt: f32, t: f64) -> (Vec<crate::talk::Out>, Vec<(crate::talk::Frag, crate::story::Outcome)>) {
    pass_story_voiced(h, talk, st, None, players, dt, t)
}

/// (r1092) `pass_story` with the NPCs' voices, as main.rs has them (`Barks::voice_plays` before the pass, `note_lines` after the flush);
/// a player's talk may be in the flush too, so each fragment runs when its line is said, before the menu after it (main.rs's hook).
#[allow(clippy::type_complexity)]
pub fn pass_story_voiced(h: &mut Hellos, talk: &mut crate::talk::TalkServer, st: &mut crate::story::Story, mut barks: Option<&mut crate::barks::Barks>, players: &[Player], dt: f32, t: f64) -> (Vec<crate::talk::Out>, Vec<(crate::talk::Frag, crate::story::Outcome)>) {
    h.results(&std::mem::take(&mut talk.hello_results));
    if st.dialogue.is_none() {
        return (Vec::new(), Vec::new());
    }
    let busy = talk.talking_npcs();
    let npcs: Vec<Npc> = st
        .alias_actors()
        .into_iter()
        .filter_map(|(npc, _)| st.ref_place(npc).map(|(space, pos)| Npc { npc, space, pos, hellos_off: false, blocked: busy.contains(&npc), voice: barks.as_ref().is_some_and(|b| b.voice_plays(npc, t)), chatter: None }))
        .collect();
    for a in h.pass(&npcs, players, dt) {
        talk.hello(a.conn, &a.pid, a.npc);
    }
    let held = std::mem::take(&mut h.held);
    if let Some(b) = barks.as_mut() {
        b.say_held(&held, t);
    }
    if !talk.pending() {
        return (Vec::new(), Vec::new());
    }
    let d = st.dialogue.take().expect("dialogue");
    let running = st.running_quests();
    let date = sk_sim::ai::dialogue::GameDate::from_days((201, 7, 17), st.game_days(t));
    let said = std::cell::RefCell::new(Vec::new());
    let (frags, outs) = {
        let (model, vm, forms) = st.talk_parts();
        let vm = std::cell::RefCell::new(vm);
        let env = crate::papyrus::model::ModelEnv::new(model);
        let hook = |f: crate::talk::Frag| {
            let o = env.with_model(|m| crate::story::topic_info_parts(m, &mut vm.borrow_mut(), forms, f.info, f.speaker, f.end, t));
            said.borrow_mut().push((f, o));
        };
        talk.flush(&d, &running, &env, date, barks.is_some().then_some(&hook as &dyn Fn(crate::talk::Frag)))
    };
    st.dialogue = Some(d);
    if let Some(b) = barks {
        b.note_lines(&outs, t);
    }
    let mut ran = said.into_inner();
    ran.extend(frags.into_iter().map(|f| (f, st.topic_info(f.info, f.speaker, f.end, t)))); // (the ones no hook ran)
    (outs, ran)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn npc(pos: [f32; 3]) -> Npc {
        Npc { npc: 0x2BFA0, space: 60, pos, hellos_off: false, blocked: false, voice: false, chatter: None }
    }
    fn player(conn: u16, pos: [f32; 3]) -> Player {
        Player { conn, pid: format!("p{conn}"), space: 60, pos, detected: None, sneaking: false }
    }

    #[test]
    fn a_player_within_150_is_greeted_and_the_timer_restarts_at_5_s() {
        let mut h = Hellos::new();
        let n = [npc([0.0, 0.0, 0.0])];
        assert!(h.pass(&n, &[player(1, [151.0, 0.0, 0.0])], 0.5).is_empty(), "beyond fAIMinGreetingDistance");
        let a = h.pass(&n, &[player(1, [149.0, 0.0, 0.0])], 0.5);
        assert_eq!(a, vec![Ask { npc: 0x2BFA0, conn: 1, pid: "p1".into() }]);
        h.results(&[(0x2BFA0, Hello::Story(0x2C654))]);
        assert_eq!(h.timer(0x2BFA0), Some(5.0));
        // 4.5 s later: still waiting; at 5 s: again
        for _ in 0..9 {
            assert!(h.pass(&n, &[player(1, [100.0, 0.0, 0.0])], 0.5).is_empty());
        }
        assert_eq!(h.pass(&n, &[player(1, [100.0, 0.0, 0.0])], 0.5).len(), 1);
    }

    #[test]
    fn nothing_said_keeps_asking_and_the_nearest_player_is_the_one() {
        let mut h = Hellos::new();
        let n = [npc([0.0, 0.0, 0.0])];
        let ps = [player(1, [140.0, 0.0, 0.0]), player(2, [0.0, 60.0, 0.0]), player(3, [0.0, 0.0, 400.0])];
        let a = h.pass(&n, &ps, 0.5);
        assert_eq!(a.iter().map(|a| a.conn).collect::<Vec<_>>(), vec![2]);
        h.results(&[(0x2BFA0, Hello::Nothing)]);
        assert_eq!(h.pass(&n, &ps, 0.5).len(), 1, "no line began: the timer is still run out");
    }

    #[test]
    fn the_gates_dialogue_sneaking_package_and_space() {
        let mut h = Hellos::new();
        let p = [player(1, [50.0, 0.0, 0.0])];
        assert!(h.pass(&[Npc { blocked: true, ..npc([0.0; 3]) }], &p, 0.5).is_empty(), "in dialogue");
        assert!(h.pass(&[Npc { hellos_off: true, ..npc([0.0; 3]) }], &p, 0.5).is_empty(), "the package forbids Hellos");
        assert!(h.pass(&[npc([0.0; 3])], &[Player { sneaking: true, ..p[0].clone() }], 0.5).is_empty(), "undetected (the stand-in)");
        assert!(h.pass(&[npc([0.0; 3])], &[Player { detected: Some(false), ..p[0].clone() }], 0.5).is_empty(), "the sim's detection");
        assert!(h.pass(&[npc([0.0; 3])], &[Player { space: 61, ..p[0].clone() }], 0.5).is_empty(), "another space");
        assert_eq!(h.pass(&[npc([0.0; 3])], &p, 0.5).len(), 1);
    }

    #[test]
    fn r1092_an_npc_whose_voice_plays_greets_no_one_and_its_timer_runs_on() {
        let mut h = Hellos::new();
        let p = [player(1, [50.0, 0.0, 0.0])];
        assert_eq!(h.pass(&[npc([0.0; 3])], &p, 0.5).len(), 1);
        h.results(&[(0x2BFA0, Hello::Ambient(0x1234))]);
        let speaking = [Npc { voice: true, ..npc([0.0; 3]) }];
        for _ in 0..9 {
            assert!(h.pass(&speaking, &p, 0.5).is_empty());
        }
        assert!(h.held.is_empty(), "not due yet: nothing held back");
        for _ in 0..9 {
            assert!(h.pass(&speaking, &p, 0.5).is_empty(), "its voice plays (SE 38601's early out)");
        }
        assert_eq!(h.held.len(), 9, "due from 5 s on, held back");
        assert_eq!(h.pass(&[npc([0.0; 3])], &p, 0.5).len(), 1, "the line over: greeted at once, the timer ran out meanwhile");
    }

    #[test]
    fn the_timer_runs_down_only_while_the_npc_detects_the_player() {
        let mut h = Hellos::new();
        let n = [npc([0.0; 3])];
        let near = [player(1, [50.0, 0.0, 0.0])];
        assert_eq!(h.pass(&n, &near, 0.5).len(), 1);
        h.results(&[(0x2BFA0, Hello::Ambient(0x1234))]);
        let hidden = [Player { sneaking: true, ..near[0].clone() }];
        for _ in 0..20 {
            assert!(h.pass(&n, &hidden, 0.5).is_empty());
        }
        assert_eq!(h.timer(0x2BFA0), Some(5.0), "undetected: the timer held");
    }
}
