//! Scenes (`BGSScene`, SCEN), as the engine plays them (docs/re/AI.md 16), SkyrimVR.exe 1.4.15. Deterministic: the
//! engine's per-frame calls with the frame's seconds passed in, its events answered through `SceneEnv`.
//!
//! - `TESQuest::UpdatePlayingScenes` (0x140380C70) runs the scene update 0x140357B20 (SE 23668) for every playing scene:
//!   start (the actors ready, 0x140357EC0; the begin event and the actors bound), then wait for the begin event's answer.
//! - The phase driver 0x140357D50 (SE 23669): a phase begins (0x14035E3A0: its start conditions, then its begin
//!   fragment; failing conditions skip it), runs its actions (0x140359190 -> 0x14035A8E0) and ends (0x14035E540: its
//!   completion conditions, or with none every action that ends in it done; then its end fragment). After the last
//!   phase a scene with "repeat while conditions are true" starts again at phase 0 when its conditions pass; any other
//!   stops (0x1403580E0).
//! - Actions: dialogue (`BGSSceneActionDialogue`: say the topic's line, done when it has been said; FNAM 0x10000 loops),
//!   package (`BGSSceneActionPackage`: run the first of its packages that applies, done when the package completes),
//!   timer (`BGSSceneActionTimer`: done after its seconds).

/// A condition list of the scene, by where it is (the caller evaluates the CTDA items: ai::conditions).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cond {
    /// the scene's own conditions (SCEN CTDA before the phases)
    Scene,
    /// a phase's start conditions (subject: the player; the scene's quest)
    PhaseStart(usize),
    /// a phase's completion conditions
    PhaseEnd(usize),
}

/// Papyrus events the scene sends (each a fragment of the SCEN's VMAD when it has one); the caller runs it and reports
/// back with `fragment_done`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fragment {
    /// TESSceneEvent begin (ScriptEventSourceHolder +0xC08): the scene's begin fragment
    Begin,
    /// the scene's end fragment
    End,
    /// TESScenePhaseEvent (+0xCB8): phase `n`'s begin (false) or end (true) fragment
    Phase(usize, bool),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ActionKind {
    /// ANAM 0: say `topic` (DATA); `looping` = FNAM 0x10000
    Dialogue { topic: u32, looping: bool },
    /// ANAM 1: the packages (PNAM), in order
    Package { packages: Vec<u32> },
    /// ANAM 2: `seconds` (SNAM)
    Timer { seconds: f32 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActionData {
    pub kind: ActionKind,
    /// the actor's alias (ALID)
    pub alias: i32,
    /// SNAM / ENAM: the first and last phase it is in
    pub start_phase: u16,
    pub end_phase: u16,
    /// INAM: the number IsSceneActionComplete names the action by (BGSSceneAction +0x18 & 0x3FFFFFFF, 0x140359EF0); -1 unknown
    pub id: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PhaseData {
    /// with completion conditions (NEXT CTDAs), they decide the phase's end; without, its actions do
    pub has_completion: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SceneData {
    pub form: u32,
    pub quest: u32,
    /// FNAM: 0x08 repeat while the conditions are true
    pub flags: u32,
    pub phases: Vec<PhaseData>,
    pub actions: Vec<ActionData>,
    pub actors: Vec<SceneActor>,
}

/// A scene's actor (ALID, LNAM flags, DNAM behaviour).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SceneActor {
    pub alias: i32,
    /// LNAM: 0x2 optional (it never keeps the scene from starting)
    pub flags: u32,
    /// DNAM: for event e (death 0, combat 1, dialogue 2, observe combat 3) bit 2e pauses, bit 2e + 1 ends
    pub behaviour: u32,
}

/// What happens to an actor (the engine calls `BGSScene::sub_140348700` from Kill, StartCombat / StopCombat,
/// SetDialogueWithPlayer and the observe-combat checks).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActorEvent {
    Death = 0,
    Combat = 1,
    Dialogue = 2,
    ObserveCombat = 3,
}

/// SE 23662: the actor's behaviour for the event: 1 pause, 2 end, 0 neither.
pub fn behaviour(a: &SceneActor, e: ActorEvent) -> u8 {
    let e = e as u32;
    for i in 1..=2u32 {
        if a.behaviour >> (e * 2 + i - 1) & 1 != 0 {
            return i as u8;
        }
    }
    0
}

/// A scene's condition lists as exported (scene_export.py `SC` / `SPS` / `SPE` lines): the CTDA items for
/// `conditions::Item::from_export`, by `Cond`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SceneConditions {
    pub lists: std::collections::BTreeMap<Cond, Vec<Vec<String>>>,
}

/// Fragments a scene has (scene_export.py `SF` lines): (when, phase) -> (script, function).
pub type SceneFragments = std::collections::BTreeMap<(Fragment, i32), (String, String)>;

impl SceneData {
    /// One scene from scene_export.py's lines (tools/re/scene_export.py).
    pub fn parse(form: u32, text: &str) -> Option<(SceneData, SceneConditions, SceneFragments)> {
        let key = format!("{form:08X}");
        let hex = |s: &str| u32::from_str_radix(s, 16).ok();
        let field = |w: &[&str], k: &str| w.iter().find_map(|x| x.strip_prefix(k)).map(str::to_string);
        let mut d = SceneData { form, ..Default::default() };
        let mut conds = SceneConditions::default();
        let mut frags = SceneFragments::new();
        let mut found = false;
        for line in text.lines() {
            // (round 233) the form is the second word: skip other scenes' lines before splitting them (the whole 2.3 MB text per parse)
            if line.split_whitespace().nth(1) != Some(key.as_str()) {
                continue;
            }
            let w: Vec<&str> = line.split_whitespace().collect();
            match w[0] {
                "S" => {
                    found = true;
                    d.quest = field(&w, "quest=").and_then(|q| hex(&q)).unwrap_or(0);
                    d.flags = field(&w, "flags=").and_then(|f| hex(&f)).unwrap_or(0);
                }
                "SP" => d.phases.push(PhaseData::default()),
                "SC" | "SPS" | "SPE" => {
                    let (c, rest) = match w[0] {
                        "SC" => (Cond::Scene, &w[2..]),
                        "SPS" => (Cond::PhaseStart(w.get(2)?.parse().ok()?), &w[3..]),
                        _ => (Cond::PhaseEnd(w.get(2)?.parse().ok()?), &w[3..]),
                    };
                    if let Cond::PhaseEnd(p) = c {
                        d.phases.get_mut(p)?.has_completion = true;
                    }
                    conds.lists.entry(c).or_default().push(rest.iter().map(|x| x.to_string()).collect());
                }
                "SA" => {
                    let kind = match *w.get(3)? {
                        "dialogue" => ActionKind::Dialogue {
                            topic: field(&w, "topic=").and_then(|t| hex(&t)).unwrap_or(0),
                            looping: field(&w, "flags=").and_then(|f| hex(&f)).unwrap_or(0) & 0x10000 != 0,
                        },
                        "package" => ActionKind::Package { packages: field(&w, "packages=").unwrap_or_default().split(',').filter_map(hex).collect() },
                        "timer" => ActionKind::Timer { seconds: field(&w, "seconds=").and_then(|x| x.parse().ok()).unwrap_or(0.0) },
                        _ => return None,
                    };
                    let (a, b) = field(&w, "phases=")?.split_once('-').map(|(a, b)| (a.to_string(), b.to_string()))?;
                    d.actions.push(ActionData {
                        kind,
                        alias: field(&w, "alias=")?.parse().ok()?,
                        start_phase: a.parse::<i64>().ok()?.max(0) as u16,
                        end_phase: b.parse::<i64>().ok()?.max(0) as u16,
                        id: field(&w, "id=").and_then(|x| x.parse().ok()).unwrap_or(-1),
                    });
                }
                "SX" => {
                    d.actors.push(SceneActor {
                        alias: field(&w, "alias=")?.parse().ok()?,
                        flags: field(&w, "flags=").and_then(|f| hex(&f)).unwrap_or(0),
                        behaviour: field(&w, "behaviour=").and_then(|f| hex(&f)).unwrap_or(0),
                    });
                }
                "SF" => {
                    // SF <form> <when words...> <phase> <script> <function>
                    let n = w.len();
                    if n < 6 {
                        continue;
                    }
                    let when = w[2..n - 3].join(" ");
                    let phase: i32 = w[n - 3].parse().ok()?;
                    let f = match when.as_str() {
                        "begin" => Fragment::Begin,
                        "end" => Fragment::End,
                        "phase start" => Fragment::Phase(phase.max(0) as usize, false),
                        _ => Fragment::Phase(phase.max(0) as usize, true),
                    };
                    frags.insert((f, phase), (w[n - 2].to_string(), w[n - 1].to_string()));
                }
                _ => {}
            }
        }
        found.then_some((d, conds, frags))
    }
}

pub mod flag {
    pub const REPEAT_WHILE_TRUE: u32 = 0x8;
}

/// What a running action reports (dialogue: the line said; package: the package's state).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionStatus {
    Running,
    /// done (a dialogue line said; a package complete, or its actor dead or disabled)
    Done,
    /// a package action whose actor is no longer on its package while still in this scene: start it again
    Restart,
}

pub trait SceneEnv {
    /// The quest is running (TESQuest +0xDC bit 0 and not bit 7, no pending stop +0x248)
    fn quest_running(&self) -> bool;
    /// The actors are ready to start (0x140357EC0; `actors_ready` below decides it from the actors' states)
    fn actors_ready(&self) -> bool;
    /// The game is in menu mode (DAT_142FC4878 +0xB1: a dialogue pause holds until it is not)
    fn menu_mode(&self) -> bool {
        false
    }
    fn conditions(&mut self, c: Cond) -> bool;
    /// The actions' states as the scene's condition functions read them (IsSceneActionComplete 0x1402F07D0: the action whose
    /// INAM is the parameter, its state bit 1 "done"), told before each condition list is evaluated.
    fn note_actions(&mut self, _data: &SceneData, _run: &[ActionRun]) {}
    /// Send the event (run the fragment); `fragment_done` reports it finished.
    fn fragment(&mut self, f: Fragment);
    /// The action's actor runs another scene that keeps it (the action is ended at once instead of started)
    fn actor_busy(&self, action: usize) -> bool;
    /// Start action `i` (dialogue: begin saying; package: put the actor on its first applicable package, false when
    /// none applies or the actor cannot (dead, disabled): the action ends at once)
    fn start_action(&mut self, action: usize) -> bool;
    /// A running dialogue or package action's state
    fn action_status(&mut self, action: usize) -> ActionStatus;
    /// End action `i` (stop saying, drop the package)
    fn end_action(&mut self, action: usize);
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PhaseRun {
    /// +0x10
    pub started: bool,
    /// +0x11: its event is out
    pub waiting: bool,
    /// +0x12: the event's fragment has finished
    pub fragment_done: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ActionRun {
    /// +0x14 bit 0
    pub started: bool,
    /// +0x14 bit 1
    pub done: bool,
    /// timer: seconds so far (+0x24)
    pub elapsed: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SceneRun {
    /// +0xB0
    pub playing: bool,
    /// +0xBC: -1 before the first phase
    pub phase: i32,
    /// +0xB2: held: from the start until the begin event is answered, and while paused (the phases do not advance)
    pub hold: bool,
    /// +0xB3: the begin event has been answered (SceneResultsCallBack)
    pub begin_answered: bool,
    /// +0xB4: a stop asked for while the begin was unanswered (it happens once it is answered)
    pub stop_requested: bool,
    /// +0xB5: a random conversation scene (its two actors' cooldown, fRandomSceneAgainMin/MaxTime)
    pub random: bool,
    /// +0xB6 / +0xB7 / +0xB8: paused by an actor's combat / dialogue / observed combat (`actor_event`)
    pub paused_combat: bool,
    pub paused_dialogue: bool,
    pub paused_observe: bool,
    /// +0xB1: the current phase's actions are done
    pub actions_done: bool,
    pub phases: Vec<PhaseRun>,
    pub actions: Vec<ActionRun>,
}

impl SceneRun {
    /// `Scene.Start` (papyrus 0x1409A5880 through 0x1403580E0's start path): playing, before the first phase.
    pub fn start(data: &SceneData) -> SceneRun {
        SceneRun {
            playing: true,
            phase: -1,
            hold: false,
            begin_answered: false,
            stop_requested: false,
            random: false,
            paused_combat: false,
            paused_dialogue: false,
            paused_observe: false,
            actions_done: false,
            phases: vec![PhaseRun::default(); data.phases.len()],
            actions: vec![ActionRun::default(); data.actions.len()],
        }
    }

    pub fn fragment_done(&mut self, f: Fragment) {
        match f {
            Fragment::Begin => {
                if self.playing {
                    self.begin_answered = true;
                }
            }
            Fragment::Phase(i, _) => {
                if let Some(p) = self.phases.get_mut(i) {
                    p.fragment_done = true;
                }
            }
            Fragment::End => {}
        }
    }
}

fn loops(a: &ActionData) -> bool {
    matches!(a.kind, ActionKind::Dialogue { looping: true, .. })
}

fn in_phase(a: &ActionData, p: i64) -> bool {
    (a.start_phase as i64) <= p && p <= a.end_phase as i64
}

fn end_action(run: &mut SceneRun, data: &SceneData, i: usize, env: &mut dyn SceneEnv) {
    // the base end (0x14035BD50) and its kinds: not started; done unless it loops
    env.end_action(i);
    let a = &mut run.actions[i];
    a.started = false;
    if !loops(&data.actions[i]) {
        a.done = true;
    }
}

fn start_action(run: &mut SceneRun, data: &SceneData, i: usize, env: &mut dyn SceneEnv) {
    run.actions[i].started = true;
    if let ActionKind::Timer { .. } = data.actions[i].kind {
        return;
    }
    if !env.start_action(i) {
        end_action(run, data, i, env);
    }
}

/// An action's per-phase update (Func19): a timer counts `dt`; dialogue and package ask the caller.
fn update_action(run: &mut SceneRun, data: &SceneData, i: usize, dt: f32, env: &mut dyn SceneEnv) {
    match data.actions[i].kind {
        ActionKind::Timer { seconds } => {
            run.actions[i].elapsed += dt;
            if seconds <= run.actions[i].elapsed {
                end_action(run, data, i, env);
            }
        }
        // a dialogue action without a topic ends at its first update (Func19 0x14035C540)
        ActionKind::Dialogue { topic: 0, .. } => end_action(run, data, i, env),
        _ => match env.action_status(i) {
            ActionStatus::Running => {}
            ActionStatus::Done => end_action(run, data, i, env),
            ActionStatus::Restart => {
                run.actions[i].done = false;
                start_action(run, data, i, env);
            }
        },
    }
}

/// The actions of phase `p` (0x14035A8E0); returns false while an action that ends in this phase is not done.
fn visit_actions(run: &mut SceneRun, data: &SceneData, p: i64, dt: f32, env: &mut dyn SceneEnv) -> bool {
    let mut complete = true;
    for i in 0..data.actions.len() {
        let a = &data.actions[i];
        if !run.actions[i].started {
            if in_phase(a, p) && !run.actions[i].done {
                if env.actor_busy(i) {
                    end_action(run, data, i, env);
                } else {
                    start_action(run, data, i, env);
                }
            }
        } else if !in_phase(a, p) {
            end_action(run, data, i, env);
        }
        let st = run.actions[i];
        if st.started {
            if !st.done && !in_phase(a, p + 1) && !loops(a) {
                complete = false;
            }
            if !st.done || matches!(a.kind, ActionKind::Package { .. }) {
                update_action(run, data, i, dt, env);
            }
        }
    }
    complete
}

/// An actor's event (SE 23673 -> SE 23674): `starting` = the event begins (a fight starts, a conversation opens) or
/// ends. A pause holds the scene while the event lasts (death holds it for good); an end stops the scene when the
/// event begins.
pub fn actor_event(run: &mut SceneRun, data: &SceneData, actor: usize, e: ActorEvent, starting: bool, env: &mut dyn SceneEnv) {
    let Some(a) = data.actors.get(actor) else { return };
    match behaviour(a, e) {
        1 => {
            if starting || !run.playing {
                run.hold = true;
                match e {
                    ActorEvent::Combat => run.paused_combat = true,
                    ActorEvent::Dialogue => run.paused_dialogue = true,
                    ActorEvent::ObserveCombat => run.paused_observe = true,
                    ActorEvent::Death => {}
                }
            } else {
                match e {
                    ActorEvent::Combat => run.paused_combat = false,
                    ActorEvent::Dialogue => run.paused_dialogue = false,
                    ActorEvent::ObserveCombat => run.paused_observe = false,
                    ActorEvent::Death => {}
                }
                if !run.paused_combat && !run.paused_dialogue && !run.paused_observe && !run.random {
                    run.hold = false;
                }
            }
        }
        2 if starting => stop(run, data, env),
        _ => {}
    }
}

/// An actor of the scene as the start test (0x14035A2F0, SE 23710) sees it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ActorView {
    /// the alias is empty or its reference is not an actor: no say
    Absent,
    /// free, or only in this scene
    Free,
    /// dead or unavailable (vfunc +0x4D0, or lifeState 4)
    Gone,
    /// in another playing scene; `interruptible` = that scene's flag 0x10 (it is stopped and the actor taken)
    InOtherScene { interruptible: bool },
}

/// What the start test decided.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Readiness {
    pub ready: bool,
    /// actors whose other scene is stopped to free them
    pub interrupt: Vec<usize>,
    /// a gone actor whose death behaviour pauses the scene (hold) or ends it (stop)
    pub hold: bool,
    pub stop: bool,
}

/// 0x14035A2F0: every actor present must be free, or in an interruptible scene (stopped for it); an actor in another
/// scene that cannot be interrupted keeps the scene from starting unless it is optional (LNAM 0x2). A gone actor's death
/// behaviour applies (pause: hold; end: stop). Actors are visited in order until one blocks.
pub fn actors_ready(data: &SceneData, views: &[ActorView], playing: bool) -> Readiness {
    let mut r = Readiness { ready: true, ..Default::default() };
    for (i, a) in data.actors.iter().enumerate() {
        let v = views.get(i).copied().unwrap_or(ActorView::Absent);
        if a.alias == -1 || v == ActorView::Absent {
            continue;
        }
        if v == ActorView::Gone {
            match behaviour(a, ActorEvent::Death) {
                1 => r.hold = true,
                2 => r.stop = true,
                _ => {}
            }
        }
        if !playing {
            r.ready = false;
        } else if let ActorView::InOtherScene { interruptible } = v {
            if interruptible {
                r.interrupt.push(i);
            } else {
                r.ready = false;
            }
        }
        if !r.ready && a.flags & 0x2 != 0 {
            r.ready = true;
        }
        if !r.ready {
            break;
        }
    }
    r
}

/// Stop (0x1403580E0): every started action ends, the end event goes out, the scene is no longer playing.
pub fn stop(run: &mut SceneRun, data: &SceneData, env: &mut dyn SceneEnv) {
    for i in 0..data.actions.len() {
        if run.actions[i].started {
            end_action(run, data, i, env);
        }
    }
    env.fragment(Fragment::End);
    run.playing = false;
    run.phase = -1;
}

/// One frame of a playing scene: the scene update (0x140357B20) then the phase driver (0x140357D50). `dt` = the frame's
/// seconds (DAT_1430C3A08).
pub fn update(run: &mut SceneRun, data: &SceneData, dt: f32, env: &mut dyn SceneEnv) {
    if !run.playing {
        return;
    }
    if (run.stop_requested && run.begin_answered) || (data.quest != 0 && !env.quest_running()) {
        stop(run, data, env);
        return;
    }
    if run.phase == -1 {
        if env.actors_ready() {
            env.fragment(Fragment::Begin);
            run.phase = 0;
            run.hold = true;
        }
        return;
    }
    if !run.begin_answered {
        // a dialogue pause ends once no menu is open; then, with no other pause, the scene goes on (and its package and
        // timer actions are ticked: 0x1403592B0)
        if run.hold && run.paused_dialogue && !env.menu_mode() {
            run.paused_dialogue = false;
            if !run.paused_combat && !run.paused_observe && !run.random {
                run.hold = false;
            }
        }
    } else {
        if !run.random && !run.paused_combat && !run.paused_dialogue && !run.paused_observe {
            run.hold = false;
        }
        run.begin_answered = false;
    }
    if run.hold {
        return;
    }
    let n = data.phases.len();
    let phase = run.phase as usize;
    if n <= phase {
        env.note_actions(data, &run.actions);
        if data.flags & flag::REPEAT_WHILE_TRUE != 0 && env.conditions(Cond::Scene) {
            run.phase = 0;
            run.actions_done = false;
            // 0x1403591E0: every started action ends (done unless it loops); all are reset (Func13)
            for i in 0..data.actions.len() {
                if run.actions[i].started {
                    end_action(run, data, i, env);
                }
                run.actions[i] = ActionRun::default();
            }
            return;
        }
        stop(run, data, env);
        return;
    }
    if !run.phases[phase].started {
        // 0x14035E3A0
        let p = &mut run.phases[phase];
        let mut began = false;
        if p.waiting {
            if p.fragment_done {
                p.waiting = false;
                p.fragment_done = false;
                p.started = true;
                began = true;
            }
        } else if {
            env.note_actions(data, &run.actions);
            env.conditions(Cond::PhaseStart(phase))
        } {
            p.fragment_done = false;
            p.waiting = true;
            env.fragment(Fragment::Phase(phase, false));
        }
        if !began && !run.phases[phase].waiting {
            run.phase += 1; // its start conditions fail: the phase is skipped
        }
        return;
    }
    // started: its actions, then 0x14035E540
    let done = visit_actions(run, data, phase as i64, dt, env);
    if done {
        run.actions_done = true;
    }
    env.note_actions(data, &run.actions);
    let ends = if data.phases[phase].has_completion { env.conditions(Cond::PhaseEnd(phase)) } else { run.actions_done };
    let p = &mut run.phases[phase];
    let mut next = false;
    if ends && !p.waiting {
        p.fragment_done = false;
        p.waiting = true;
        env.fragment(Fragment::Phase(phase, true));
    } else if p.fragment_done {
        *p = PhaseRun::default();
        next = true;
    }
    if next {
        run.phase += 1;
        run.actions_done = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// A world that answers every event at once (the server's VM runs fragments synchronously) and records them.
    struct World {
        events: Vec<Fragment>,
        false_conds: BTreeSet<Cond>,
        said_after: u32,
        polls: Vec<u32>,
        started: Vec<usize>,
        menu: bool,
    }
    impl SceneEnv for World {
        fn quest_running(&self) -> bool {
            true
        }
        fn actors_ready(&self) -> bool {
            true
        }
        fn conditions(&mut self, c: Cond) -> bool {
            !self.false_conds.contains(&c)
        }
        fn fragment(&mut self, f: Fragment) {
            self.events.push(f);
        }
        fn actor_busy(&self, _: usize) -> bool {
            false
        }
        fn start_action(&mut self, i: usize) -> bool {
            self.started.push(i);
            true
        }
        fn action_status(&mut self, i: usize) -> ActionStatus {
            self.polls[i] += 1;
            if self.polls[i] >= self.said_after {
                ActionStatus::Done
            } else {
                ActionStatus::Running
            }
        }
        fn end_action(&mut self, _: usize) {}
        fn menu_mode(&self) -> bool {
            self.menu
        }
    }

    fn run_until_stopped(data: &SceneData, w: &mut World, frames: usize) -> SceneRun {
        let mut run = SceneRun::start(data);
        for _ in 0..frames {
            frame(&mut run, data, w);
            if !run.playing {
                break;
            }
        }
        run
    }

    /// One frame, then the answers to the events it sent (the fragments ran).
    fn frame(run: &mut SceneRun, data: &SceneData, w: &mut World) {
        let seen = w.events.len();
        update(run, data, 0.1, w);
        let new: Vec<Fragment> = w.events.split_off(seen);
        w.events.extend(new.iter().copied());
        for f in new {
            run.fragment_done(f);
        }
    }

    fn talk(start: u16, end: u16) -> ActionData {
        ActionData { kind: ActionKind::Dialogue { topic: 0x100, looping: false }, alias: 0, start_phase: start, end_phase: end, id: -1 }
    }

    #[test]
    fn two_phases_of_dialogue_then_the_end() {
        let data = SceneData { form: 1, quest: 2, flags: 0, phases: vec![PhaseData::default(); 2], actions: vec![talk(0, 0), talk(1, 1)], actors: vec![] };
        let mut w = World { events: vec![], false_conds: BTreeSet::new(), said_after: 3, polls: vec![0; 2], started: vec![], menu: false };
        let run = run_until_stopped(&data, &mut w, 100);
        assert!(!run.playing);
        let ev: Vec<Fragment> = w.events.iter().copied().fold(vec![], |mut v, f| {
            if v.last() != Some(&f) {
                v.push(f)
            }
            v
        });
        assert_eq!(ev, vec![Fragment::Begin, Fragment::Phase(0, false), Fragment::Phase(0, true), Fragment::Phase(1, false), Fragment::Phase(1, true), Fragment::End]);
        assert_eq!(w.started, vec![0, 1], "phase 0's line, then phase 1's");
    }

    #[test]
    fn a_phase_whose_start_conditions_fail_is_skipped() {
        let data = SceneData { form: 1, quest: 2, flags: 0, phases: vec![PhaseData::default(); 2], actions: vec![talk(0, 0), talk(1, 1)], actors: vec![] };
        let mut w = World { events: vec![], false_conds: [Cond::PhaseStart(0)].into(), said_after: 1, polls: vec![0; 2], started: vec![], menu: false };
        run_until_stopped(&data, &mut w, 100);
        assert!(!w.events.contains(&Fragment::Phase(0, false)));
        assert_eq!(w.started, vec![1]);
    }

    #[test]
    fn completion_conditions_rule_over_actions_and_timers_count_seconds() {
        // phase 0 ends on its completion conditions only; phase 1 is a 1-second timer
        let data = SceneData {
            form: 1,
            quest: 2,
            flags: 0,
            phases: vec![PhaseData { has_completion: true }, PhaseData::default()],
            actions: vec![talk(0, 0), ActionData { kind: ActionKind::Timer { seconds: 1.0 }, alias: -1, start_phase: 1, end_phase: 1, id: -1 }],
            actors: vec![],
        };
        let mut w = World { events: vec![], false_conds: [Cond::PhaseEnd(0)].into(), said_after: 1, polls: vec![0; 2], started: vec![], menu: false };
        let run = run_until_stopped(&data, &mut w, 50);
        assert!(run.playing && run.phase == 0, "the line is said but the completion conditions hold the phase");
        w.false_conds.clear();
        let mut run = run;
        let mut frames = 0;
        while run.playing && frames < 100 {
            frame(&mut run, &data, &mut w);
            frames += 1;
        }
        assert!(!run.playing);
        assert!(frames >= 10, "the timer needs ten frames of 0.1 s: {frames}");
    }

    #[test]
    fn repeat_while_true_starts_again() {
        let data = SceneData { form: 1, quest: 2, flags: flag::REPEAT_WHILE_TRUE, phases: vec![PhaseData::default()], actions: vec![talk(0, 0)], actors: vec![] };
        let mut w = World { events: vec![], false_conds: BTreeSet::new(), said_after: 1, polls: vec![0; 1], started: vec![], menu: false };
        let run = run_until_stopped(&data, &mut w, 40);
        assert!(run.playing, "conditions true: it keeps going");
        assert!(w.started.len() > 2, "the line again each round: {:?}", w.started);
    }

    /// MQ101KeepIntroSceneA (0x20167, Helgen's keep: Ralof or Hadvar leads the player in) from the export
    /// (scenes.txt, tools/re/scene_export.py; skipped where it is not on this machine): with every condition passing,
    /// packages done when polled and lines said on the second poll, it plays its 35 phases in order and ends.
    #[test]
    fn mq101_keep_intro_plays_through() {
        let Some(text) = crate::ai::test_data("scenes.txt") else { return };
        let (data, conds, frags) = SceneData::parse(0x20167, &text).expect("MQ101KeepIntroSceneA");
        assert_eq!((data.quest, data.phases.len(), data.actions.len()), (0x3372B, 35, 50));
        assert!(data.phases[0].has_completion && conds.lists[&Cond::PhaseEnd(0)].len() == 2);
        assert!(matches!(data.actions[35].kind, ActionKind::Dialogue { topic: 0xF838E, looping: true }), "FNAM 0x10000 loops");
        assert!(matches!(data.actions[4].kind, ActionKind::Timer { seconds } if seconds == 1.0));
        let n = data.actions.len();
        let mut w = World { events: vec![], false_conds: BTreeSet::new(), said_after: 2, polls: vec![0; n], started: vec![], menu: false };
        let mut run = SceneRun::start(&data);
        let mut frames = 0;
        while run.playing && frames < 5000 {
            frame(&mut run, &data, &mut w);
            frames += 1;
        }
        assert!(!run.playing, "the scene ends ({frames} frames, phase {})", run.phase);
        let begins: Vec<usize> = w.events.iter().filter_map(|e| if let Fragment::Phase(p, false) = e { Some(*p) } else { None }).collect();
        assert_eq!(begins, (0..35).collect::<Vec<_>>(), "every phase begins, in order");
        assert_eq!(w.events.last(), Some(&Fragment::End));
        let longest = data.actions.iter().filter_map(|a| if let ActionKind::Timer { seconds } = a.kind { Some(seconds) } else { None }).fold(0.0f32, f32::max);
        assert!(frames as f32 * 0.1 >= longest, "the timers' seconds pass: {frames} frames");
        // the export lists the scene's Papyrus fragments by phase (the server's VM runs them when the events go out)
        assert!(frags.keys().all(|(f, _)| matches!(f, Fragment::Begin | Fragment::End | Fragment::Phase(..))));
        // the same run again is the same (deterministic)
        let mut w2 = World { events: vec![], false_conds: BTreeSet::new(), said_after: 2, polls: vec![0; n], started: vec![], menu: false };
        let mut run2 = SceneRun::start(&data);
        for _ in 0..frames {
            frame(&mut run2, &data, &mut w2);
        }
        assert_eq!((w.events.clone(), w.started.clone()), (w2.events, w2.started));
    }

    #[test]
    fn every_exported_scene_parses() {
        let Some(text) = crate::ai::test_data("scenes.txt") else { return };
        let mut by_form: std::collections::BTreeMap<u32, String> = std::collections::BTreeMap::new();
        for l in text.lines() {
            if let Some(f) = l.split(' ').nth(1).and_then(|f| u32::from_str_radix(f, 16).ok()).filter(|_| l.starts_with('S')) {
                let e = by_form.entry(f).or_default();
                e.push_str(l);
                e.push('\n');
            }
        }
        assert!(by_form.len() > 2000, "{}", by_form.len());
        for (f, lines) in &by_form {
            SceneData::parse(*f, lines).unwrap_or_else(|| panic!("scene {f:08X} does not parse"));
        }
    }

    #[test]
    fn pauses_and_ends() {
        let mut data = SceneData { form: 1, quest: 0, flags: 0, phases: vec![PhaseData::default()], actions: vec![talk(0, 0)], actors: vec![] };
        // the MQ101 keep scene's actors: behaviour 0x10 = pause in dialogue; a second actor: end on combat (bit 3)
        data.actors = vec![SceneActor { alias: 1, flags: 0, behaviour: 0x10 }, SceneActor { alias: 2, flags: 0, behaviour: 0x8 }];
        assert_eq!(behaviour(&data.actors[0], ActorEvent::Dialogue), 1);
        assert_eq!(behaviour(&data.actors[1], ActorEvent::Combat), 2);
        assert_eq!(behaviour(&SceneActor { behaviour: 0x1, ..data.actors[0] }, ActorEvent::Death), 1);
        let mut w = World { events: vec![], false_conds: BTreeSet::new(), said_after: 1000, polls: vec![0; 1], started: vec![], menu: false };
        let mut run = SceneRun::start(&data);
        for _ in 0..3 {
            frame(&mut run, &data, &mut w);
        }
        assert!(run.playing && run.phases[0].started);
        w.menu = true; // the dialogue menu is open
        actor_event(&mut run, &data, 0, ActorEvent::Dialogue, true, &mut w);
        assert!(run.hold && run.paused_dialogue);
        let polls = w.polls[0];
        for _ in 0..5 {
            frame(&mut run, &data, &mut w);
        }
        assert_eq!(w.polls[0], polls, "held: the phase's actions do not run");
        w.menu = false;
        actor_event(&mut run, &data, 0, ActorEvent::Dialogue, false, &mut w);
        assert!(!run.hold);
        frame(&mut run, &data, &mut w);
        assert!(w.polls[0] > polls, "running again");
        actor_event(&mut run, &data, 1, ActorEvent::Combat, true, &mut w);
        assert!(!run.playing, "end on combat: stopped");
    }

    #[test]
    fn readiness() {
        let data = SceneData {
            actors: vec![SceneActor { alias: 1, flags: 0, behaviour: 0 }, SceneActor { alias: 2, flags: 0x2, behaviour: 0x2 }],
            ..Default::default()
        };
        assert!(actors_ready(&data, &[ActorView::Free, ActorView::Free], true).ready);
        assert!(!actors_ready(&data, &[ActorView::InOtherScene { interruptible: false }, ActorView::Free], true).ready);
        let r = actors_ready(&data, &[ActorView::InOtherScene { interruptible: true }, ActorView::InOtherScene { interruptible: false }], true);
        assert!(r.ready && r.interrupt == vec![0], "interrupt the first; the second is optional");
        let r = actors_ready(&data, &[ActorView::Free, ActorView::Gone], true);
        assert!(r.stop, "a gone actor whose death behaviour ends the scene");
        assert!(actors_ready(&data, &[ActorView::Absent, ActorView::Absent], true).ready, "empty aliases do not block");
    }
}
