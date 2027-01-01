//! A story script's paired kill move (`Actor.PlayIdleWithTarget` with a kill-move idle): the target dies by the server's decision.
//!
//! mq-run round 91 (leg 11 `mqrun-11-mq206`, batch-1129-0225/bdbb492f): MQ206 stood at 40 for six minutes. In the Elder Scroll's vision
//! MQ206BattleScene 00044241 phase 9 has one completion condition, `GetDead == 1` run on alias 55 (Dragon1, 00043788; scenes.txt
//! `SPE 00044241 9 ... 2e00 ... 05 ... 37`), and nothing in the server ever killed the dragon. In the engine it dies by Gormlaith's
//! kill move: stage 40's fragment (QF_MQ206_00036193 Fragment_44) is `Gormlaith.PlayIdleWithTarget(GormlaithDragonKillMove, Dragon1)`,
//! the idle 000F4661 pa_1HMKillMoveDragonRodeoStabShort (idles.txt `event=pa_KillMove1HMDragonRodeoStabShort`), and the paired kill
//! move kills its target. The server flies the dragon (flyers.rs) and sends the call as a command; every game's copy of both actors is
//! the server's puppet, so no engine plays the pair and no game ever reports the death.
//!
//! The rule (a stated stand-in, not decompiled): a script's `PlayIdleWithTarget` whose idle sends a paired kill-move event (the event
//! name begins `pa_KillMove`, the vanilla kill-move naming: 336 such idles in idles.txt, the vampire lord's feeds among them) kills its
//! target `KILL_MOVE_S` after the call, through the server's death (fights.rs `kill` where the server fights it, else the `death`
//! fact): every game's DeathRelay kills its copy, the story's OnDying / OnDeath run once on the server (main.rs `send_fights`), and
//! GetDead reads it. A death the ledger has first (a game's engine that did play the pair) is the same death, once. Switch:
//! `--no-kill-moves`.

//!
//! mq-run round 242 (leg 0, batch-1202-2220/fea02b0f: MQ101 stood at 85 for 10 minutes, every game at 20-38 fps): Helgen's execution.
//! The prisoner 000654ED is the server's scene actor (a puppet on every screen), so no engine plays the block's idle. The block's
//! HeadChopBlockHookupScript has the executionee `PlayIdle(IdleHeadChop 00074EC5)` (event IdleExecutionerChop); in the behaviour
//! graph (mt_behavior.hkx, `tools/re/clip_triggers.py`) the executionee's clip AOExecutioneeChop.hkx (20 s, speed 1) carries two
//! clip triggers relative to its end: `Decapitate` at -8.161 s and `KillActor` at -3.394 s. The actor whose graph sends KillActor
//! dies. That data (now server-rs/data/clip-events.txt, round 251): an actor's own `PlayIdle` of such an idle sends `Decapitate` to the scripts watching it at 11.839 s
//! and kills it at 16.606 s, through the same death as a kill move. Switch: SK_IDLE_KILLS=0 (a PlayIdle kills nobody, as before).
//! Not read: the clip's blend in.
//!
//! mq-run round 248, the engine's handlers (docs/re/IDLES.md "The `KillActor` / `Decapitate` clip annotations", SkyrimVR.exe 1.4.15):
//! `KillActorHandler::Handle` 0x14074C160 (SE 0x1407217B0) is `Actor::KillImpl(victim, killer, 0.0, sendEvent 1, ragdollInstant 0)`
//! (0x1405DCCC0, SE id 36326), the ordinary kill: the death events reach the scripts (OnDying / OnDeath), and the killer is the first
//! *other* actor of the BGSSynchronizedAnimationManager (0x142FC4880) instance the victim plays in, none when it plays alone. The
//! block's executionee plays IdleHeadChop alone (the headsman's swing is his own idle), so the engine kills him with no killer: no
//! murder, nobody credited. The server matches: `note_idle` records killer 0 and main.rs kills through the server's death with no
//! attacker. `DecapitateHandler::Handle` 0x14074C2B0 (SE 0x140721900) is `Actor::Decapitate` 0x1405FAC70 (SE id 36631): when the head
//! (limb 1) is not gone and the race has a decapitation armour for the sex (TESRace +0x270 + sex*8), the actor wears it, the head
//! limb is marked gone, and the blood spray is queued; it kills nobody. The server sends the event to the scripts watching the
//! actor and nothing else (the games' puppets are not shown headless: a client-side gap, docs/re/IDLES.md).

//!
//! mq-run round 251, the general path (`SK_CLIP_EVENTS`, default on): the table above is extracted data now,
//! server-rs/data/clip-events.txt (tools/re/clip_events.py: idle -> its clip in the actor's third-person behaviour graph -> the
//! clip's triggers, with the clip's length). When the server's scripts play an idle on an actor (`Actor.PlayIdle`, the player's
//! body included: the script's "the player" is the model's one player 00000014), every event of that idle's clip is raised on
//! the actor at its time, once per play: `OnAnimationEvent` to the scripts registered for (actor, event), and the engine's
//! built-in handlers for KillActor (the death, as above) and Decapitate (the scripts' event only). A newer idle on the same actor
//! cancels what the older one had still to send; a dead or disabled actor sends nothing. MQ101 140's Fragment_295: the player
//! plays IdleExecutionerAlduinReactionDeath 00106AE7 (AOExecutioneeAlduinReaction.hkx, 11.6667 s): `PlayImod` at 1.589 s
//! (MQ101QuestScript sets 145) and `IdleFurnitureExit` at 10.6667 s (it sets 160). SK_CLIP_EVENTS=0: only the built-in
//! handlers' events (KillActor, Decapitate) are scheduled, round 242's behaviour.
//!
//! Round 466 (`SK_FURN_GRAPH_EVENTS`, default on): an actor's clip event reaches the behaviour graph of the furniture it sits in.
//! MQ101DragonAttack 103 (Helgen's tower wall): Alduin sits in DragonTowerHole 0006CF54 (base 0006CF46, package 0006CF55: the
//! server's held seat), MQ101AlduinScript.OnUpdate replays PerchTowerAttackSmashBite each second, and that clip's annotation `Open`
//! (0.4 s, clip-events.txt) moves the wall's graph Closed -> Open, whose clip triggers `Begin` at local 0 (data/furniture-graphs.txt,
//! tools/re/furniture_graphs.py); dragonTowerWallScript hears `Begin` and sets 103. The forwarding is inferred from the data (the
//! annotation exists only for it; the designers' 1 s replay waits on it), NOT seen in engine code (docs/re/IDLES.md "Helgen's tower
//! wall"). The rule: when an actor's clip event is due and the actor holds a seat whose base has a graph in furniture-graphs.txt,
//! every state machine of that graph whose current state (or a wildcard) has a transition on the event moves, and the entered
//! state's clip triggers are raised on the furniture at event time + their local time; the furniture's own triggers move its
//! machines too (Open --Opening--> Opened). A machine's state lives on the server, per furniture reference, from its start state.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

/// The extracted data (tools/re/clip_events.py; regenerate from the game's Animations archive, the script's docstring).
pub const CLIP_EVENTS: &str = include_str!("../data/clip-events.txt");

/// One idle's clip and the graph events it sends while it plays, from the idle's start (seconds).
#[derive(Clone, Debug, PartialEq)]
pub struct ClipEvents {
    pub idle: u32,
    pub edid: String,
    /// the idle's animation event (idles.txt `event=`)
    pub event: String,
    pub clip: String,
    pub clip_s: f64,
    pub at: Vec<(f64, String)>,
}

impl ClipEvents {
    /// When the clip sends `name`, if it does.
    pub fn time_of(&self, name: &str) -> Option<f64> {
        self.at.iter().find(|(_, e)| e.eq_ignore_ascii_case(name)).map(|(t, _)| *t)
    }
}

/// Parse `I <idle> <edid> event=.. graph=.. clip=.. len=.. speed=.. <event>@<s> ...` lines.
pub fn parse_clip_events(text: &str) -> BTreeMap<u32, ClipEvents> {
    let mut out = BTreeMap::new();
    for line in text.lines().filter(|l| l.starts_with("I ")) {
        let f: Vec<&str> = line.split_whitespace().collect();
        let (Some(idle), Some(edid)) = (f.get(1).and_then(|x| u32::from_str_radix(x, 16).ok()), f.get(2)) else { continue };
        let kv = |k: &str| f.iter().find_map(|x| x.strip_prefix(k)).unwrap_or("");
        let at = f[3..].iter().filter(|x| !x.contains('=')).filter_map(|x| x.split_once('@')).filter_map(|(e, t)| Some((t.parse::<f64>().ok()?, e.to_string()))).collect();
        out.insert(
            idle,
            ClipEvents { idle, edid: edid.to_string(), event: kv("event=").into(), clip: kv("clip=").into(), clip_s: kv("len=").parse().unwrap_or(0.0), at },
        );
    }
    out
}

/// The committed table, parsed once.
pub fn clip_events_table() -> &'static BTreeMap<u32, ClipEvents> {
    static T: OnceLock<BTreeMap<u32, ClipEvents>> = OnceLock::new();
    T.get_or_init(|| parse_clip_events(CLIP_EVENTS))
}

/// The events this idle's clip sends, if the data has it.
pub fn clip_events(idle: u32) -> Option<&'static ClipEvents> {
    clip_events_table().get(&idle)
}

/// (round 466) The furniture behaviour graphs (tools/re/furniture_graphs.py; regenerate from the game's archives, its docstring).
pub const FURNITURE_GRAPHS: &str = include_str!("../data/furniture-graphs.txt");

/// One state machine of a furniture graph: its start state, transitions (from state or `*`, event, to state), and each state's
/// clip triggers from entering it (seconds, event).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Machine {
    pub start: String,
    pub trans: Vec<(String, String, String)>,
    pub enter: BTreeMap<String, Vec<(f64, String)>>,
}

impl Machine {
    /// The state `event` moves this machine to from `state`, if any (the state's own transitions first, then the wildcards).
    pub fn next(&self, state: &str, event: &str) -> Option<&str> {
        let hit = |from: &str| self.trans.iter().find(|(f, e, _)| f == from && e.eq_ignore_ascii_case(event)).map(|t| t.2.as_str());
        hit(state).or_else(|| hit("*"))
    }
}

/// A furniture base's graph: its machines by name (all run side by side).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FurnGraph {
    pub graph: String,
    pub machines: BTreeMap<String, Machine>,
}

/// Parse furniture-graphs.txt (`M`, `T`, `X`, `B` lines) -> base form -> its graph.
pub fn parse_furniture_graphs(text: &str) -> BTreeMap<u32, FurnGraph> {
    let mut graphs: BTreeMap<String, BTreeMap<String, Machine>> = BTreeMap::new();
    let mut bases = Vec::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        match f.as_slice() {
            ["M", g, m, start] => graphs.entry(g.to_string()).or_default().entry(m.to_string()).or_default().start = start.trim_start_matches("start=").into(),
            ["T", g, m, from, ev, to] => graphs.entry(g.to_string()).or_default().entry(m.to_string()).or_default().trans.push((from.to_string(), ev.to_string(), to.to_string())),
            ["X", g, m, st, rest @ ..] => {
                let at = rest.iter().filter(|x| !x.contains('=')).filter_map(|x| x.split_once('@')).filter_map(|(e, t)| Some((t.parse::<f64>().ok()?, e.to_string())));
                graphs.entry(g.to_string()).or_default().entry(m.to_string()).or_default().enter.entry(st.to_string()).or_default().extend(at);
            }
            ["B", base, g] => {
                if let Ok(b) = u32::from_str_radix(base, 16) {
                    bases.push((b, g.to_string()));
                }
            }
            _ => {}
        }
    }
    bases.into_iter().filter_map(|(b, g)| Some((b, FurnGraph { machines: graphs.get(&g)?.clone(), graph: g }))).collect()
}

/// The committed furniture table, parsed once.
pub fn furniture_graphs() -> &'static BTreeMap<u32, FurnGraph> {
    static T: OnceLock<BTreeMap<u32, FurnGraph>> = OnceLock::new();
    T.get_or_init(|| parse_furniture_graphs(FURNITURE_GRAPHS))
}

/// (round 466) SK_FURN_GRAPH_EVENTS=0: a seated actor's clip events stay its own (the furniture's graph hears nothing; before 466).
pub fn furn_graph_events_on() -> bool {
    !std::env::var("SK_FURN_GRAPH_EVENTS").is_ok_and(|v| v == "0")
}

/// The graph events the engine handles itself (docs/re/IDLES.md): KillActorHandler (the actor dies) and DecapitateHandler.
pub const BUILT_IN: [&str; 2] = ["KillActor", "Decapitate"];

/// (round 251) SK_CLIP_EVENTS=0: only the built-in handlers' events are scheduled (round 242's behaviour; PlayImod is not raised).
pub fn clip_events_on() -> bool {
    !std::env::var("SK_CLIP_EVENTS").is_ok_and(|v| v == "0")
}

/// (round 242) SK_IDLE_KILLS=0: an actor's own `PlayIdle` never kills it nor sends its clip's events (the callers skip
/// `KillMoves::note_idle`).
pub fn idle_kills_on() -> bool {
    !std::env::var("SK_IDLE_KILLS").is_ok_and(|v| v == "0")
}

/// From the script's call to the target's death: the paired kill moves' clips are code-driven (idles.txt `clip=-`), a few seconds in
/// the engine; MQ206's scene reads GetDead two phases later (a 2 s timer and a line), so the stand-in is in time for it.
pub const KILL_MOVE_S: f64 = 4.0;

/// Does an idle with this animation event play a paired kill move (its target dies at its end)?
pub fn is_kill_move(event: &str) -> bool {
    event.len() >= 11 && event[..11].eq_ignore_ascii_case("pa_killmove")
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KillMove {
    pub killer: u32,
    pub target: u32,
    pub idle: u32,
    pub due: f64,
}

#[derive(Default)]
pub struct KillMoves {
    pending: Vec<KillMove>,
    /// targets already killed by a kill move (once)
    done: BTreeSet<u32>,
    /// (round 242, 251) graph events a played idle's clip sends later: (when, actor, event)
    events: Vec<(f64, u32, String)>,
    /// (round 251) the idle each actor is playing whose clip still has events or a kill to send
    playing: BTreeMap<u32, u32>,
    /// (round 466) each furniture reference's graph: its machines' current states (absent: the start state)
    furn_states: BTreeMap<u32, BTreeMap<String, String>>,
    furn_base: BTreeMap<u32, u32>,
}

impl KillMoves {
    /// A script's `killer.PlayIdleWithTarget(idle, target)` at `now`, the idle's animation event `event`: noted when it is a paired
    /// kill move on another actor. -> whether it was noted.
    pub fn note(&mut self, killer: u32, idle: u32, target: u32, event: &str, now: f64) -> bool {
        if target == 0 || target == killer || !is_kill_move(event) || self.done.contains(&target) {
            return false;
        }
        self.pending.retain(|k| k.target != target);
        self.pending.push(KillMove { killer, target, idle, due: now + KILL_MOVE_S });
        true
    }

    /// The kill moves whose time has come and whose target is not dead already (`dead`: the ledger's death), each once.
    pub fn due(&mut self, now: f64, dead: impl Fn(u32) -> bool) -> Vec<KillMove> {
        let (ready, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending).into_iter().partition(|k| k.due <= now);
        self.pending = rest;
        let mut out = Vec::new();
        for k in ready {
            if self.done.insert(k.target) && !dead(k.target) {
                out.push(k);
            }
        }
        out
    }

    pub fn pending(&self) -> usize {
        self.pending.len() + self.events.len()
    }

    /// (round 242, 251) An actor's own `actor.PlayIdle(idle)` at `now`: a newer idle replaces what the older one had still to send;
    /// when the data has the idle's clip, its events are owed at their times (once for this play) and a KillActor among them owes
    /// the actor's death (no killer: a lone idle, round 248). `all`: every event of the clip (SK_CLIP_EVENTS), else only the
    /// built-in handlers'. -> the clip noted.
    pub fn note_idle(&mut self, actor: u32, idle: u32, now: f64, all: bool) -> Option<&'static ClipEvents> {
        if actor == 0 || self.done.contains(&actor) {
            return None;
        }
        if let Some(old) = self.playing.remove(&actor) {
            self.pending.retain(|k| !(k.target == actor && k.killer == 0 && k.idle == old));
            self.events.retain(|e| e.1 != actor);
        }
        let c = clip_events(idle)?;
        let built_in = |e: &str| BUILT_IN.iter().any(|b| b.eq_ignore_ascii_case(e));
        let mut any = false;
        for (t, e) in &c.at {
            if e.eq_ignore_ascii_case("KillActor") {
                self.pending.retain(|k| k.target != actor);
                // (round 248) KillActorHandler 0x14074C160: the killer is the victim's synchronized-animation partner; a lone idle has none
                self.pending.push(KillMove { killer: 0, target: actor, idle, due: now + t });
                any = true;
            } else if all || built_in(e) {
                self.events.push((now + t, actor, e.clone()));
                any = true;
            }
        }
        if !any {
            return None;
        }
        self.playing.insert(actor, idle);
        Some(c)
    }

    /// (round 466) `event` at `t` reaches furniture `f` (base `base`)'s graph: each machine with a transition on it moves, and the
    /// entered state's clip triggers are owed on `f`. -> whether any machine moved.
    pub fn furn_event(&mut self, f: u32, base: u32, event: &str, t: f64) -> bool {
        let Some(g) = furniture_graphs().get(&base) else { return false };
        self.furn_base.insert(f, base);
        let states = self.furn_states.entry(f).or_default();
        let mut moved = false;
        for (name, m) in &g.machines {
            let cur = states.get(name).cloned().unwrap_or_else(|| m.start.clone());
            let Some(to) = m.next(&cur, event) else { continue };
            states.insert(name.clone(), to.to_string());
            moved = true;
            for (lt, ev) in m.enter.get(to).into_iter().flatten() {
                self.events.push((t + lt, f, ev.clone()));
            }
        }
        moved
    }

    /// The state of furniture `f`'s machine `machine` (its start state until an event moved it), if its graph has that machine.
    pub fn furn_state(&self, f: u32, base: u32, machine: &str) -> Option<String> {
        let m = furniture_graphs().get(&base)?.machines.get(machine)?;
        Some(self.furn_states.get(&f).and_then(|s| s.get(machine)).cloned().unwrap_or_else(|| m.start.clone()))
    }

    /// (round 242, 251) The graph events whose time has come: (actor, event), each once; none for an actor `gone` (dead, or
    /// disabled: the callers' test), whose owed events are dropped with it.
    pub fn due_events(&mut self, now: f64, gone: impl Fn(u32) -> bool) -> Vec<(u32, String)> {
        self.due_events_seated(now, gone, |_| None)
    }

    /// (round 466) `due_events`, and each due event of an actor seated in furniture (`seat`: actor -> (furniture reference, its base),
    /// the server's held seat) goes on to the furniture's graph (`furniture_graphs`): the machines it moves raise their entered
    /// state's clip triggers on the furniture at the event's time + their local time (in this call when that is due already).
    /// The furniture's own events move its machines too. Callers pass `|_| None` under SK_FURN_GRAPH_EVENTS=0.
    pub fn due_events_seated(&mut self, now: f64, gone: impl Fn(u32) -> bool, seat: impl Fn(u32) -> Option<(u32, u32)>) -> Vec<(u32, String)> {
        let mut out = Vec::new();
        loop {
            let (mut ready, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.events).into_iter().partition(|e| e.0 <= now);
            self.events = rest;
            if ready.is_empty() {
                break;
            }
            ready.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (t, r, e) in ready.into_iter().filter(|e| !gone(e.1)) {
                // the seat's graph hears the occupant's event; a furniture's own events reach its own graph
                let own = self.furn_states.contains_key(&r).then_some(r);
                let mut graphs: Vec<(u32, u32)> = seat(r).into_iter().collect();
                if let Some(f) = own {
                    if let Some(b) = self.furn_base.get(&f) {
                        graphs.push((f, *b));
                    }
                }
                for (f, base) in graphs {
                    self.furn_event(f, base, &e, t);
                }
                out.push((r, e));
            }
        }
        let (events, pending) = (&self.events, &self.pending);
        self.playing.retain(|a, _| events.iter().any(|e| e.1 == *a) || pending.iter().any(|k| k.target == *a && k.killer == 0));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GORMLAITH: u32 = 0x0004_4446;
    const DRAGON1: u32 = 0x0004_3788;
    const GORMLAITH_DRAGON_KILL_MOVE: u32 = 0x000F_4661;

    #[test]
    fn mq206_gormlaiths_kill_move_kills_the_dragon_after_the_stand_in() {
        let mut k = KillMoves::default();
        assert!(k.note(GORMLAITH, GORMLAITH_DRAGON_KILL_MOVE, DRAGON1, "pa_KillMove1HMDragonRodeoStabShort", 100.0));
        assert!(k.due(100.0 + KILL_MOVE_S - 0.1, |_| false).is_empty(), "not before the kill move's time");
        let d = k.due(100.0 + KILL_MOVE_S, |_| false);
        assert_eq!(d, vec![KillMove { killer: GORMLAITH, target: DRAGON1, idle: GORMLAITH_DRAGON_KILL_MOVE, due: 100.0 + KILL_MOVE_S }]);
        assert!(k.due(200.0, |_| false).is_empty(), "once");
        assert!(!k.note(GORMLAITH, GORMLAITH_DRAGON_KILL_MOVE, DRAGON1, "pa_KillMove1HMDragonRodeoStabShort", 300.0), "a dead target is not killed again");
    }

    #[test]
    fn an_idle_that_is_no_kill_move_kills_nobody() {
        let mut k = KillMoves::default();
        for ev in ["IdleGreeting", "pa_HugA", "OffsetCarryLogStart", "", "pa_Kill", "KillMoveStart"] {
            assert!(!k.note(GORMLAITH, 1, DRAGON1, ev, 0.0), "{ev}");
        }
        assert!(is_kill_move("PA_KILLMOVEC") && is_kill_move("pa_KillMove2HMDecap"));
        assert!(!k.note(GORMLAITH, 1, GORMLAITH, "pa_KillMoveC", 0.0), "not on itself");
        assert!(!k.note(GORMLAITH, 1, 0, "pa_KillMoveC", 0.0), "no target");
        assert_eq!(k.pending(), 0);
    }

    const PRISONER: u32 = 0x0006_54ED;
    const IDLE_HEAD_CHOP: u32 = 0x0007_4EC5;

    #[test]
    fn round242_the_executionees_head_chop_kills_him_at_the_clips_kill_actor() {
        // (round 251: the same times, from the extracted data; both switch settings schedule the built-in handlers' events)
        for all in [true, false] {
            let mut k = KillMoves::default();
            let g = k.note_idle(PRISONER, IDLE_HEAD_CHOP, 100.0, all).expect("IdleHeadChop's clip sends KillActor");
            assert!((g.time_of("KillActor").unwrap() - 16.606).abs() < 1e-9 && (g.time_of("Decapitate").unwrap() - 11.839).abs() < 1e-9);
            assert_eq!(g.event, "IdleExecutionerChop");
            assert_eq!(k.pending(), 2);
            assert!(k.due_events(111.8, |_| false).is_empty() && k.due(116.6, |_| false).is_empty(), "not before the clip's triggers");
            assert_eq!(k.due_events(111.839, |_| false), vec![(PRISONER, "Decapitate".to_string())]);
            let d = k.due(116.606, |_| false);
            assert_eq!(d.len(), 1);
            assert_eq!((d[0].killer, d[0].target, d[0].idle), (0, PRISONER, IDLE_HEAD_CHOP), "no killer: he plays the idle alone (round 248)");
            assert!(k.due(200.0, |_| false).is_empty() && k.note_idle(PRISONER, IDLE_HEAD_CHOP, 300.0, all).is_none(), "once");
            // the headsman's own IdleExecutionerChop 0002E8E9 (another clip of the same event): no kill (round 242 keyed the event)
            for idle in [0x0002_E8E9, 1, 0] {
                assert!(k.note_idle(0x0001_0000, idle, 0.0, all).is_none(), "{idle:08X}: no clip of it kills its actor");
            }
        }
    }

    const PLAYER: u32 = 0x14;
    const ALDUIN_REACTION_DEATH: u32 = 0x0010_6AE7;

    #[test]
    fn round251_the_players_alduin_reaction_sends_play_imod_and_furniture_exit_once() {
        let mut k = KillMoves::default();
        let c = k.note_idle(PLAYER, ALDUIN_REACTION_DEATH, 50.0, true).expect("in the data");
        assert_eq!((c.edid.as_str(), c.event.as_str()), ("IdleExecutionerAlduinReactionDeath", "IdleExecutionerAlduinReactionDeath"));
        assert!(c.time_of("KillActor").is_none(), "the player's reaction kills nobody");
        assert!(k.due_events(51.5, |_| false).is_empty());
        assert_eq!(k.due_events(51.589, |_| false), vec![(PLAYER, "PlayImod".to_string())]);
        assert!(k.due_events(60.0, |_| false).is_empty());
        assert_eq!(k.due_events(60.6667, |_| false), vec![(PLAYER, "IdleFurnitureExit".to_string())]);
        assert!(k.due_events(1000.0, |_| false).is_empty() && k.due(1000.0, |_| false).is_empty(), "once per play");
        // a second play is a second play
        assert!(k.note_idle(PLAYER, ALDUIN_REACTION_DEATH, 2000.0, true).is_some());
        assert_eq!(k.due_events(2001.589, |_| false).len(), 1);
    }

    #[test]
    fn round251_switch_off_raises_only_the_built_in_handlers_events() {
        let mut k = KillMoves::default();
        assert!(k.note_idle(PLAYER, ALDUIN_REACTION_DEATH, 0.0, false).is_none(), "PlayImod is no built-in handler's");
        assert_eq!(k.pending(), 0);
        assert!(clip_events_on(), "default on");
        std::env::set_var("SK_CLIP_EVENTS", "0");
        let off = clip_events_on();
        std::env::remove_var("SK_CLIP_EVENTS");
        assert!(!off && clip_events_on());
    }

    #[test]
    fn round251_a_newer_idle_or_a_death_cancels_what_the_clip_still_owed() {
        let mut k = KillMoves::default();
        k.note_idle(PLAYER, ALDUIN_REACTION_DEATH, 0.0, true).unwrap();
        assert!(k.note_idle(PLAYER, 0x0000_0001, 1.0, true).is_none(), "an idle the data does not have");
        assert_eq!(k.pending(), 0, "replaced: no PlayImod, no IdleFurnitureExit");
        assert!(k.due_events(100.0, |_| false).is_empty());
        // the executionee replaced before his clip's kill: neither the Decapitate nor the death
        k.note_idle(PRISONER, IDLE_HEAD_CHOP, 0.0, true).unwrap();
        k.note_idle(PRISONER, 0x0000_0001, 5.0, true);
        assert!(k.due_events(100.0, |_| false).is_empty() && k.due(100.0, |_| false).is_empty());
        // dead (or disabled) before the event: dropped
        k.note_idle(PLAYER, ALDUIN_REACTION_DEATH, 200.0, true).unwrap();
        assert!(k.due_events(300.0, |r| r == PLAYER).is_empty());
        assert_eq!(k.pending(), 0);
    }

    #[test]
    fn round251_the_committed_data_parses() {
        let t = clip_events_table();
        assert!(t.contains_key(&IDLE_HEAD_CHOP) && t.contains_key(&ALDUIN_REACTION_DEATH));
        for c in t.values() {
            assert!(c.clip_s > 0.0 && !c.at.is_empty() && c.at.iter().all(|(s, _)| *s >= 0.0 && *s <= c.clip_s + 1e-6), "{c:?}");
        }
    }

    #[test]
    fn round242_sk_idle_kills_0_kills_nobody() {
        // (the switch is the process environment: set and cleared inside this one test)
        // (the callers ask `idle_kills_on` before `note_idle`; nothing else reads SK_IDLE_KILLS)
        assert!(idle_kills_on(), "default on");
        std::env::set_var("SK_IDLE_KILLS", "0");
        let off = idle_kills_on();
        std::env::remove_var("SK_IDLE_KILLS");
        assert!(!off && idle_kills_on());
    }

    #[test]
    fn a_death_the_ledger_has_first_is_the_same_death_once() {
        let mut k = KillMoves::default();
        assert!(k.note(GORMLAITH, GORMLAITH_DRAGON_KILL_MOVE, DRAGON1, "pa_KillMove1HMDragonRodeoStabShort", 0.0));
        assert!(k.due(KILL_MOVE_S, |r| r == DRAGON1).is_empty(), "a game's engine played the pair: its death stands, none added");
    }

    /// (round 466) Alduin's smash idle in the tower hole: the clip's `Open` at 0.4 s reaches the wall's graph (Closed -> Open),
    /// whose clip sends `Begin` at once (dragonTowerWallScript: 103), then `Done` / `Opening` at 3 s (Open -> Opened); a replay
    /// of the idle a second later finds the wall open and sends nothing more to it.
    #[test]
    fn a_seated_dragons_open_reaches_the_tower_walls_graph() {
        const ALDUIN: u32 = 0x0003_2DB7;
        const HOLE: u32 = 0x0006_CF54;
        const WALL_BASE: u32 = 0x0006_CF46;
        const SMASH: u32 = 0x0010_7A96;
        let g = furniture_graphs().get(&WALL_BASE).expect("the wall's graph");
        assert_eq!(g.machines["Behavior01"].next("Closed", "Open"), Some("Open"));
        assert_eq!(clip_events(SMASH).and_then(|c| c.time_of("Open")), Some(0.4));
        let seat = |r: u32| (r == ALDUIN).then_some((HOLE, WALL_BASE));
        let mut k = KillMoves::default();
        assert!(k.note_idle(ALDUIN, SMASH, 100.0, true).is_some());
        assert!(k.due_events_seated(100.39, |_| false, seat).is_empty());
        assert_eq!(k.due_events_seated(100.4, |_| false, seat), vec![(ALDUIN, "Open".to_string()), (HOLE, "Begin".to_string())]);
        assert_eq!(k.furn_state(HOLE, WALL_BASE, "Behavior01").as_deref(), Some("Open"));
        assert!(k.note_idle(ALDUIN, SMASH, 101.0, true).is_some());
        let later = k.due_events_seated(104.0, |_| false, seat);
        assert!(!later.contains(&(HOLE, "Begin".to_string())), "an open wall does not begin again: {later:?}");
        assert!(later.contains(&(HOLE, "Opening".to_string())), "{later:?}");
        assert_eq!(k.furn_state(HOLE, WALL_BASE, "Behavior01").as_deref(), Some("Opened"));
        // unseated (or SK_FURN_GRAPH_EVENTS=0: the callers pass no seat): the wall hears nothing
        let mut k = KillMoves::default();
        k.note_idle(ALDUIN, SMASH, 0.0, true);
        assert_eq!(k.due_events(0.4, |_| false), vec![(ALDUIN, "Open".to_string())]);
    }

    /// (r466) furniture-graphs.txt and clip-events.txt regenerate only on the game PC (the archives): this checks them where they are.
    /// Every row parses; every bound base has a graph; every event a furniture transition takes is sent by some clip (an idle's
    /// `event=` or an annotation in clip-events.txt, or a furniture state's clip trigger), else it is in `SENT_ELSEWHERE` (named
    /// below: sent by scripts' PlayAnimation, the engine's activation of the furniture, or an occupant idle not in clip-events.txt);
    /// a new unsent event fails. The two smash idles carry `Open@0.4`.
    #[test]
    fn furniture_graphs_and_clip_events_are_consistent() {
        // (graph folder, event): not sent by any exported clip
        const SENT_ELSEWHERE: &[(&str, &str)] = &[
            // the web furniture (furniturebehaviors/behaviors/web): its occupant's graph and AI (not exported)
            ("furniturebehaviors", "Alerted"), ("furniturebehaviors", "Breathing"), ("furniturebehaviors", "End"), ("furniturebehaviors", "Exit"), ("furniturebehaviors", "IdleBase"),
            ("furniturebehaviors", "IdleWebThrashShort"), ("furniturebehaviors", "IdleWebThrashShort2"), ("furniturebehaviors", "Thrash2Once"), ("furniturebehaviors", "ThrashOnce"),
            ("furniturebehaviors", "Unalerted"),
            // work furniture: the occupant's enter/exit idles (not in clip-events.txt) and the engine's reset
            ("blacksmithsharpeningwheelanimating", "BlackSmithSharpeningWheelIdle"), ("blacksmithsharpeningwheelanimating", "BlackSmithSharpeningWheelSpin"),
            ("blacksmithsharpeningwheelanimating", "IdleForceDefaultState"), ("blacksmithsharpeningwheelanimating", "IdleSharpeningWheelEnterInstant"),
            ("firespitcooking", "FireSpitCookingIdle"), ("firespitcooking", "FireSpitCookingSpin"), ("firespitcooking", "FireSpitCookingStir"),
            ("firespitcooking", "IdleForceDefaultState"), ("woodchoppingblockanimating", "SlaveWoodChop"), ("woodchoppingblockanimating", "SlaveWoodChopIdle"),
            // scripts' PlayAnimation / the activation of the furniture itself
            ("imptowerwallcollapse", "Reset"), ("leveranimating", "LeverPushStart"), ("leveranimating", "Lever_PlayerPush"),
            ("milllogpileanimating", "MillLogChuteCut"), ("milllogpileanimating", "MillLogCutSabotage"), ("milllogpileanimating", "MillLogPileLoadStart"),
            ("shackle", "ShackleClose"), ("shackle", "ShackleOpen"),
        ];
        let low = |s: &str| s.to_ascii_lowercase();
        let mut sent: std::collections::BTreeSet<String> = Default::default();
        let mut smash_open = 0;
        for l in CLIP_EVENTS.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()) {
            let f: Vec<&str> = l.split_whitespace().collect();
            assert!(f.len() >= 7 && f[0] == "I" && u32::from_str_radix(f[1], 16).is_ok(), "clip-events.txt row: {l}");
            assert!(f[3].starts_with("event=") && f[4].starts_with("graph=") && f[5].starts_with("clip="), "clip-events.txt row: {l}");
            sent.insert(low(&f[3]["event=".len()..]));
            for w in f[6..].iter().filter(|w| !w.contains('=')) {
                let (e, t) = w.split_once('@').unwrap_or_else(|| panic!("clip-events.txt annotation {w}: {l}"));
                assert!(t.parse::<f64>().is_ok(), "clip-events.txt time {w}: {l}");
                sent.insert(low(e));
            }
            if (f[1] == "00107A96" || f[1] == "00107B9B") && f[6..].contains(&"Open@0.4") {
                smash_open += 1;
            }
        }
        assert_eq!(smash_open, 2, "both smash idles (00107A96, 00107B9B) carry Open@0.4");
        let mut machines = std::collections::BTreeSet::new();
        let mut trans = Vec::new();
        for l in FURNITURE_GRAPHS.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()) {
            let f: Vec<&str> = l.split_whitespace().collect();
            match f.as_slice() {
                ["M", g, _, start] => {
                    assert!(start.starts_with("start="), "M row: {l}");
                    machines.insert(g.to_string());
                }
                ["T", g, _, _, ev, _] => trans.push((g.to_string(), ev.to_string())),
                ["X", _, _, _, rest @ ..] => {
                    assert!(rest.len() >= 2 && rest[0].starts_with("clip=") && rest[1].starts_with("len="), "X row: {l}");
                    for w in rest[2..].iter() {
                        let (e, t) = w.split_once('@').unwrap_or_else(|| panic!("X trigger {w}: {l}"));
                        assert!(t.parse::<f64>().is_ok(), "X trigger time {w}: {l}");
                        sent.insert(low(e));
                    }
                }
                ["B", b, g] => {
                    assert!(u32::from_str_radix(b, 16).is_ok(), "B row: {l}");
                    assert!(FURNITURE_GRAPHS.lines().any(|m| m.starts_with(&format!("M {g} "))), "B row's graph has no machine: {l}");
                }
                _ => panic!("furniture-graphs.txt: unknown row {l}"),
            }
        }
        let folder = |g: &str| {
            let p: Vec<&str> = g.split('/').collect();
            p.iter().position(|x| *x == "behaviors").and_then(|i| i.checked_sub(1)).map_or("behaviors", |i| p[i]).to_string()
        };
        let mut unsent: Vec<(String, String)> = trans
            .iter()
            .filter(|(_, e)| !sent.contains(&low(e)))
            .map(|(g, e)| (folder(g), e.clone()))
            .filter(|(g, e)| !SENT_ELSEWHERE.contains(&(g.as_str(), e.as_str())))
            .collect();
        unsent.dedup();
        assert!(unsent.is_empty(), "furniture transitions whose event no clip sends (add the sender, or name it in SENT_ELSEWHERE): {unsent:?}");
        assert!(!machines.is_empty() && furniture_graphs().contains_key(&0x0006_CF46), "the tower wall's base is bound");
    }
}
