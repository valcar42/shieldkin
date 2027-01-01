//! Scene playback on the server's Papyrus runtime: the engine's scene player (sk-sim ai/scene.rs, docs/re/AI.md 16) driven by
//! the quest model and the VM. `Scene.Start` / `Scene.ForceStart` begins a scene, every tick advances every playing scene one
//! frame, and the scene's fragments (the SCEN's VMAD: begin, end, each phase's start and end) run in the VM as the engine runs
//! them; a phase-end fragment is how a scene sets a quest stage (`SF_MQ105EinarthTeachScene` Fragment_5 sets MQ105 56).
//!
//! What the sim does not have, said plainly:
//! - **Package actions never complete.** An NPC's package (walk to a marker, sit) is the sim's motion layer's, which does not
//!   run these actors; a package action reports running until the scene leaves its phases. A phase that ends only when such a
//!   package completes therefore never ends here.
//! - **A line lasts the engine's speech time** (`line_secs`, tools/re/voice_export.py: SkyrimVR.exe 0x1405F1980, the voice file's
//!   length + fGameplayVoiceFilePadding 0.25 s, or with no voice file 0.05 s a character of its text + 0.25 s; summed over the
//!   info's responses). A dialogue action picks the topic's line (the dialogue rules), runs its Begin fragment, and is done with its
//!   End fragment when that time has run. The speaker's voice type is not known here: the export's longest. Without the export
//!   (the model gym, old data) a line is said at once, done the next frame.
//! - The scene's `actors ready` test is "every action's alias has a reference" (the model's fills, stand-ins where nothing fills it).
//!
//! Data: tools/re/scene_export.py (`scenes.txt`).

use super::model::{Model, ModelEnv, PLAYER_REF};
use super::vm::{Handle, Vm};
use sk_sim::ai::conditions::{list_true, Item, Solution};
use sk_sim::ai::dialogue::{self, Dialogue, State as DState};
use sk_sim::ai::scene::{self, ActionKind, ActionRun, ActionStatus, Cond, Fragment, SceneConditions, SceneData, SceneEnv, SceneFragments, SceneRun};
use sk_sim::rng::{stream, Rolls};
use std::collections::BTreeMap;
use std::rc::Rc;

struct Playing {
    data: SceneData,
    conds: BTreeMap<Cond, Vec<Item>>,
    frags: SceneFragments,
    run: SceneRun,
    /// dialogue actions in progress: action -> (the info being said, when it is said: scene time)
    saying: BTreeMap<usize, (u32, f32)>,
    /// package actions run by the package's own rule away from the sim (`ScenePackages::travel`): action -> the walk
    away: BTreeMap<usize, Away>,
    /// (mq-run round 196) ForceGreet package actions run by the server's greet (forcegreet.rs): action -> (its actor, its package,
    /// the actor's `Model::line_ends` when it began); done when that count moves on (the greeting's line ended)
    greeting: BTreeMap<usize, (u32, u32, u64)>,
    /// (mq-run round 232) the actor each of its SX aliases resolved to when it last bound them (begin, or a fill that changed since):
    /// the engine rebinds a playing scene's actors when one of its quest's aliases is forced (0x140384A00 -> 0x140380230 -> 0x140358890)
    bound: Vec<u32>,
    /// (r779) a scene a restore played again from its start (story.rs `restore_scenes`, SK_RESTORE_SCENE_PLAYED): the position
    /// (`frag_pos`) of the last fragment it had run before the save (`Scenes::played_point`); its fragments up to there are not run
    /// again. None: every fragment runs (any scene a script starts)
    played_to: Option<(i32, u8)>,
}

/// (r779) A fragment's place in a scene's run: the begin fragment, then each phase's start and end fragments in phase order, the end
/// fragment last (scene.rs `update`'s order).
fn frag_pos(f: Fragment) -> (i32, u8) {
    match f {
        Fragment::Begin => (-1, 0),
        Fragment::Phase(p, end) => (p as i32, end as u8),
        Fragment::End => (i32::MAX, 0),
    }
}

/// (r779) The quest stages a fragment function sets with a literal (`SetStage(<n>)`), as `stages_set` reads them.
fn literal_stages(vm: &mut Vm, script: &str, function: &str) -> Vec<i32> {
    let Some(sc) = vm.get_script(script) else { return Vec::new() };
    let Some(f) = sc.states.get("").and_then(|fns| fns.get(&function.to_lowercase())) else { return Vec::new() };
    f.code
        .iter()
        .filter(|ins| ins.op == super::pex::Op::CallMethod && ins.args.len() >= 4 && ins.args[0].s().eq_ignore_ascii_case("SetStage"))
        .filter_map(|ins| if let super::pex::Arg::Int(n) = ins.args[3] { Some(n) } else { None })
        .collect()
}

/// A Travel package of a scene action whose actor the server's sim does not run (an alias's actor outside the simulated
/// region): it completes when the actor would have walked there, the distance from where the server knows it is to the
/// destination's edge at NPC_Default_MT's walk (80.1 units/s forward, SE 49024 speed type 0), and the actor is then there.
#[derive(Clone, Debug)]
struct Away {
    actor: u32,
    dest: u32,
    done_at: f32,
    /// where the walk began (space, position) and when (scene time): a walk cut short leaves the actor that far along (`end_action`)
    from: Option<(u32, [f32; 3])>,
    started: f32,
    /// the package seats the actor on `dest` (a SitTarget): done by the server's walk clock, as every away action (r928: no game's report)
    seat: bool,
    /// the package's radius at `dest`
    radius: f32,
    /// (round 128) an Activate package: the reference the actor activates when the walk is done (0: none)
    activate: u32,
    /// (round 146) an Escort package's "Distance to Wait for Follower(s)": the walk's clock stops while no player is within this of
    /// where the walk has the actor (0: not an escort)
    wait: f32,
    /// (round 146) the scene time the escort's clock was last looked at
    ticked: f32,
    /// (mq-run round 248) the escort is standing waiting for its follower (the engine's exec state +0x36): its stop distance has the
    /// hysteresis only while it walks (`escort_near`)
    waiting: bool,
    /// (mq-run round 194, `SK_SCENE_PATROL_WALKS`) a patrol's route walked away from the sim: each node with the walk's length up to it
    /// from `from` and its place (empty: not a patrol, or the old rule: the actor stays where it began until the route's end)
    route: Vec<(u32, [f32; 3], f32)>,
    /// (mq-run round 250, `Model::escort_navmesh`) an escort's walk on the navmesh (`Model::nav_walk`): (space, point, the walk's
    /// length up to it). Empty: the straight line from `from` to `dest`.
    path: Vec<(u32, [f32; 3], f32)>,
    /// (r1158, SK_WALK_ARRIVES) how long the walk has waited for its body, and the scene time that was last looked at (0: not yet)
    held: f32,
    seen: f32,
}

/// (round 128) How near its target an Activate package's walk ends (units): a stated stand-in for the activation reach (the player's
/// fActivatePickLength is 180; the NPC procedure's own reach is not decompiled).
pub const ACTIVATE_REACH: f32 = 150.0;

/// (round 146; mq-run round 245 shared with `Scenes::escort_walks`) Where an escort's walk has its actor at `now`: the straight line
/// from the walk's start toward the destination at the walk's fraction (a destination in another space: its start). None: no walk.
///
/// (mq-run round 250) An escort with a navmesh walk (`Away::path`): that far along the path (a load door on it: the next space).
fn escort_point(model: &Model, a: &Away, now: f32) -> Option<(u32, [f32; 3])> {
    if let Some(&(_, _, total)) = a.path.last() {
        return Some(path_point(&a.path, a.frac(now) * total));
    }
    let (space, p0) = a.from?;
    let at = match model.walk_to(a.actor, a.dest).filter(|&(s, _)| s == space) {
        Some((_, p1)) => {
            let f = a.frac(now);
            [p0[0] + (p1[0] - p0[0]) * f, p0[1] + (p1[1] - p0[1]) * f, p0[2] + (p1[2] - p0[2]) * f]
        }
        None => p0,
    };
    Some((space, at))
}

/// (mq-run round 250) The point `along` units down a walk's path (space, point, the length up to it); past its end, its end.
pub(crate) fn path_point(path: &[(u32, [f32; 3], f32)], along: f32) -> (u32, [f32; 3]) {
    for w in path.windows(2) {
        let ((s0, p0, d0), (s1, p1, d1)) = (w[0], w[1]);
        if along <= d1 {
            if s0 != s1 || d1 <= d0 {
                return (s1, p1); // (a load door: through it)
            }
            let f = ((along - d0) / (d1 - d0)).clamp(0.0, 1.0);
            return (s0, [p0[0] + (p1[0] - p0[0]) * f, p0[1] + (p1[1] - p0[1]) * f, p0[2] + (p1[2] - p0[2]) * f]);
        }
    }
    path.last().map_or((0, [0.0; 3]), |&(s, p, _)| (s, p))
}

/// (mq-run round 250) The length of an escort's path still to walk at `now` (`Away::path`; None: no path, the straight line).
fn path_left(a: &Away, now: f32) -> Option<f32> {
    let total = a.path.last()?.2;
    Some(total * (1.0 - a.frac(now)))
}

/// (mq-run round 248) fAIEscortHysteresisWidth (SkyrimVR.exe setting 0x141E96B30, 50.0; read by the escort's wait test 0x140663D60): added
/// to an escort's wait distance while the escorter is walking.
pub const ESCORT_HYSTERESIS: f32 = 50.0;

fn dist3(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

impl Away {
    /// How far along its walk is at `now` (0..1; a walk of no time is done).
    fn frac(&self, now: f32) -> f32 {
        if self.done_at <= self.started {
            return 1.0;
        }
        ((now - self.started) / (self.done_at - self.started)).clamp(0.0, 1.0)
    }

    /// The walk's present leg: (where the leg begins, its destination, how far along it 0..1). A Travel's one leg is `from` to `dest`;
    /// a patrol's (round 194) is the route's leg its walk is on, the walk's length shared out at one pace, so the actor goes through
    /// each node in turn (MQ206BattleScene phase 0: Hakon's Patrol 000CAF6A from his placed spot to 000CAF69 and on, through
    /// MQ206SetStage32's box 000CAF70). None: no walk to show (no `from`).
    fn leg(&self, now: f32) -> Option<((u32, [f32; 3]), u32, f32)> {
        let from = self.from?;
        // (mq-run round 250) an escort on its navmesh path: where the path has it now, none of the straight line to the destination
        if let Some(&(_, _, total)) = self.path.last() {
            return Some((path_point(&self.path, self.frac(now) * total), self.dest, 0.0));
        }
        let total = self.route.last().map_or(0.0, |r| r.2);
        if self.route.is_empty() || total <= 0.0 {
            return Some((from, self.dest, self.frac(now)));
        }
        let along = self.frac(now) * total;
        let (mut at, mut d0) = (from, 0.0f32);
        let n = self.route.len();
        for (k, &(node, pos, d1)) in self.route.iter().enumerate() {
            if along <= d1 || k + 1 == n {
                let f = if d1 > d0 { ((along - d0) / (d1 - d0)).clamp(0.0, 1.0) } else { 1.0 };
                return Some((at, node, f));
            }
            at = (from.0, pos);
            d0 = d1;
        }
        Some((from, self.dest, 1.0))
    }
}

/// NPC_Default_MT 0003580D's forward walk (sk-sim ai/closemove.rs NPC_DEFAULT_MT): Travel walks unless in combat, forced to run,
/// or the package's own speed (PKDT 0x2000, its speed byte) says otherwise (ai/travel.rs `speed`, SE 38378).
pub const WALK: f32 = 80.1;
/// NPC_Default_MT's forward run (movement.txt SPED: 370): a Travel whose package's own speed is run (PKDT 0x2000, byte 6 = 2:
/// MQ101HadvarToKeepMarker1, Hadvar's run into the keep, which the walk stand-in made 4.6 times longer; mq-run round 34).
pub const RUN: f32 = 370.0;
/// A package's preferred speed byte (PKDT +6 with flag 0x2000) as the engine moves it (decompiled, mq-run round 35): 0x140645290 turns
/// the byte into the movement flags (1 jog 0x1000, 2 run 0x80, 3 fast walk 0x2000, else walk 0x40); 0x1405EA010 turns the flags into
/// a speed index (run 2.0, jog 1 + fJogInterpolationBetweenWalkAndRun, fast walk 1 + fFastWalkInterpolationBetweenWalkAndRun, walk
/// 1.0); 0x140870070 maps index 1..2 onto the movement type's walk..run (NPC_Default_MT forward 80.1..370). The two settings are
/// Skyrim.esm's GMSTs (0.65 and 0.15; the executable's defaults 0.5 and 0.25 are overridden).
pub fn package_pace(speed: u8) -> f32 {
    let index = match speed {
        2 => 2.0,
        1 => 1.0 + JOG_INTERPOLATION,
        3 => 1.0 + FAST_WALK_INTERPOLATION,
        _ => 1.0,
    };
    WALK + (index - 1.0) * (RUN - WALK)
}
/// fJogInterpolationBetweenWalkAndRun (Skyrim.esm GMST 0010761C).
pub const JOG_INTERPOLATION: f32 = 0.65;
/// fFastWalkInterpolationBetweenWalkAndRun (Skyrim.esm GMST 0004BE80).
pub const FAST_WALK_INTERPOLATION: f32 = 0.15;

#[derive(Clone)]
pub struct Scenes {
    text: Rc<String>,
    pub dialogue: Option<Rc<Dialogue>>,
    playing: Vec<(u32, Rc<std::cell::RefCell<Option<Playing>>>)>,
    said: DState,
    rolls: u32,
    /// what the scenes did since the host last took it (`take_trace`): a scene began, a phase began, was skipped or ended, a
    /// scene stopped; the server prints it, so a stalled scene says where it stands
    trace: Vec<String>,
    /// scene time (s), and when the playing scenes were last described in the trace (every 20 s: where a long one stands)
    clock: f32,
    described: f32,
    /// how long each info takes to say (seconds; voice_export.py's `L` and `T` lines); empty: a line is said at once
    line_secs: Rc<LineSecs>,
    /// scenes a Start was refused for (their quest not running): said once until one starts
    refused_starts: std::collections::BTreeSet<u32>,
    /// (mq-run round 219) scenes waiting to begin because an actor is in another playing scene: said once per wait
    busy_said: std::collections::BTreeSet<u32>,
    /// (mq-run round 232) each actor's current scene (the engine's `TESObjectREFR` vfunc +0x250 / +0x258, docs/re/AI.md 16): set when a
    /// scene binds its actors (0x140359F80 at the begin, a non-optional actor always, an optional one only when it has no playing scene),
    /// cleared by that scene's stop when it still points there, and by a start test that finds it pointing at a scene no longer playing
    current: BTreeMap<u32, u32>,
    /// (mq-run round 232) scenes a `Scene.ForceStart` started (0x1409A57A0 -> 0x1403583B0): they begin at once, without the start test,
    /// and every one of their actors' current scenes that is playing is stopped
    forced: std::collections::BTreeSet<u32>,
    /// (mq-run round 233) `stages_set` per scene, memoized: the scene text and the fragments' scripts never change, and each parse
    /// reads all of scenes.txt (2.3 MB). The leg replay's setter search asked it for every scene per candidate stage: leg 00 spent
    /// its wall time here.
    stages_memo: std::cell::RefCell<BTreeMap<u32, Rc<Vec<i32>>>>,
    /// (r1122, SK_SCENE_STOP_ENDS_PACKAGES) the actors a stopped scene had on a package: `stop` has no host, the next step ends them there
    ended: Vec<u32>,
    /// (r933) quest -> its Begin on Quest Start scenes, in the file's order (`begin_on_start`): the text read once. Asked once for every
    /// quest that starts, it read the whole text each time: 0.4 of the 0.6 s a new game's start held the server's main loop.
    on_start: Rc<BTreeMap<u32, Vec<u32>>>,
}

/// An info the line export does not list (a newer plugin's): no voice file, 20 characters (the engine's length for a response with no
/// text) at fAIDefaultSpeechMult, plus fGameplayVoiceFilePadding (Skyrim.esm's GMSTs: 0.15 s a character, 0.5 s).
pub const LINE_SECS_UNLISTED: f32 = 20.0 * 0.15 + 0.5;

/// The speech times: per info (`L`: the longest voice type's, or the text's when no voice file), and per (info, voice type) (`T`).
#[derive(Clone, Debug, Default)]
pub struct LineSecs {
    pub any: BTreeMap<u32, f32>,
    pub voiced: BTreeMap<(u32, u32), f32>,
}

impl LineSecs {
    pub fn is_empty(&self) -> bool {
        self.any.is_empty()
    }
    pub fn len(&self) -> usize {
        self.any.len()
    }
    /// The time `info` takes said by a speaker of `voice` (its NPC record's VTCK; 0 unknown): that voice type's own files when the
    /// export has them, else the info's (the longest voice type's, or the text's), else the unlisted info's.
    pub fn secs(&self, info: u32, voice: u32) -> f32 {
        self.voiced.get(&(info, voice)).or_else(|| self.any.get(&info)).copied().unwrap_or(LINE_SECS_UNLISTED)
    }
}

/// voice_export.py's lines: `L <info> <seconds> ...` and `T <info> <voice type>=<seconds> ...`.
pub fn parse_line_secs(text: &str) -> LineSecs {
    let mut out = LineSecs::default();
    for l in text.lines() {
        let mut w = l.split_whitespace();
        let (Some(kind), Some(Ok(info))) = (w.next(), w.next().map(|f| u32::from_str_radix(f, 16))) else { continue };
        match kind {
            "L" => {
                if let Some(Ok(s)) = w.next().map(str::parse::<f32>) {
                    out.any.insert(info, s);
                }
            }
            "T" => {
                for (v, s) in w.filter_map(|p| p.split_once('=')) {
                    if let (Ok(v), Ok(s)) = (u32::from_str_radix(v, 16), s.parse::<f32>()) {
                        out.voiced.insert((info, v), s);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// SCEN FNAM flags: the scene starts when its quest starts; its quest stops when the scene ends (MQGreybeardCallScene 0010EC63,
/// flags 3: the Greybeards' call plays from MQGreybeardCall's start and its end stops the quest, whose Shut Down stage is 200).
pub const BEGIN_ON_QUEST_START: u32 = 0x1;
pub const STOP_QUEST_ON_END: u32 = 0x2;

impl Scenes {
    /// The scenes of `quest` flagged Begin on Quest Start (scenes.txt `S <form> <edid> quest=<q> flags=<f>`).
    /// The quest a scene belongs to (scenes.txt `S <form> <edid> quest=<q>`).
    pub fn quest_of(&self, form: u32) -> Option<u32> {
        let head = format!("S {form:08X} ");
        let l = self.text.lines().find(|l| l.starts_with(&head))?;
        l.split_whitespace().find_map(|w| w.strip_prefix("quest=")).and_then(|q| u32::from_str_radix(q, 16).ok())
    }

    /// (r458) The scene dialogue actions that say `topic` (scenes.txt `SA <scene> <i> dialogue alias=<a> phases=<p>-<q> .. topic=<t>`):
    /// (scene, the speaking actor's alias, its first phase). A scene topic's line (DIAL SNAM SCEN) is said by that alias when the scene
    /// reaches the action, never by a player's Talk.
    pub fn topic_actions(&self, topic: u32) -> Vec<(u32, i32, i32)> {
        let want = format!("topic={topic:08X}");
        let mut out: Vec<(u32, i32, i32)> = self
            .text
            .lines()
            .filter(|l| l.starts_with("SA ") && l.split_whitespace().nth(3) == Some("dialogue") && l.split_whitespace().any(|w| w == want))
            .filter_map(|l| {
                let w: Vec<&str> = l.split_whitespace().collect();
                let scene = u32::from_str_radix(w.get(1)?, 16).ok()?;
                let alias = w.iter().find_map(|x| x.strip_prefix("alias="))?.parse().ok()?;
                let phase = w.iter().find_map(|x| x.strip_prefix("phases="))?.split('-').next()?.parse().ok()?;
                Some((scene, alias, phase))
            })
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Every scene of `quest` (scenes.txt `S <form> <edid> quest=<q>`).
    pub fn of_quest(&self, quest: u32) -> Vec<u32> {
        let want = format!("quest={quest:08X}");
        self.text
            .lines()
            .filter(|l| l.starts_with("S ") && l.split_whitespace().any(|w| w == want))
            .filter_map(|l| l.split_whitespace().nth(1).and_then(|f| u32::from_str_radix(f, 16).ok()))
            .collect()
    }

    /// A scene's flags (scenes.txt `S <form> <edid> quest=<q> flags=<f>`; 0 when the export has none).
    pub fn flags_of(&self, form: u32) -> u32 {
        let head = format!("S {form:08X} ");
        self.text
            .lines()
            .find(|l| l.starts_with(&head))
            .and_then(|l| l.split_whitespace().find_map(|w| w.strip_prefix("flags=")).and_then(|f| u32::from_str_radix(f, 16).ok()))
            .unwrap_or(0)
    }

    pub fn begin_on_start(&self, quest: u32) -> Vec<u32> {
        self.on_start.get(&quest).cloned().unwrap_or_default()
    }

    fn read_on_start(text: &str) -> BTreeMap<u32, Vec<u32>> {
        let hex = |w: &str| u32::from_str_radix(w, 16).ok();
        let mut out: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for l in text.lines().filter(|l| l.starts_with("S ")) {
            let field = |k: &str| l.split_whitespace().find_map(|w| w.strip_prefix(k)).and_then(hex);
            let (Some(form), Some(quest), Some(flags)) = (l.split_whitespace().nth(1).and_then(hex), field("quest="), field("flags=")) else { continue };
            if flags & BEGIN_ON_QUEST_START != 0 {
                out.entry(quest).or_default().push(form);
            }
        }
        out
    }

    pub fn load(path: &std::path::Path, dialogue: Option<Rc<Dialogue>>) -> Option<Scenes> {
        let text = std::fs::read_to_string(path).ok()?;
        Some(Scenes::from_text(Rc::new(text), dialogue))
    }

    pub fn from_text(text: Rc<String>, dialogue: Option<Rc<Dialogue>>) -> Scenes {
        let on_start = Rc::new(Self::read_on_start(&text));
        Scenes { on_start, text, dialogue, playing: Vec::new(), said: DState::default(), rolls: 0, trace: Vec::new(), clock: 0.0, described: 0.0, line_secs: Rc::new(LineSecs::default()), refused_starts: Default::default(), busy_said: Default::default(), current: BTreeMap::new(), forced: Default::default(), stages_memo: Default::default(), ended: Vec::new() }
    }

    /// How long each line takes to say (voice_export.py's file); returns how many infos it lists.
    pub fn set_line_secs(&mut self, text: &str) -> usize {
        self.line_secs = Rc::new(parse_line_secs(text));
        self.line_secs.len()
    }

    pub fn text(&self) -> Rc<String> {
        self.text.clone()
    }

    /// The stages a scene's own fragments set with a literal (`SetStage(<n>)` in its begin, end and phase fragments): what the
    /// scene leads on to. story.rs `restore_scenes`: a scene that sets a stage already done has played that far, not again.
    pub fn stages_set(&self, form: u32, vm: &mut Vm) -> Vec<i32> {
        if let Some(v) = self.stages_memo.borrow().get(&form) {
            return v.as_ref().clone();
        }
        let out = self.stages_set_parsed(form, vm);
        self.stages_memo.borrow_mut().insert(form, Rc::new(out.clone()));
        out
    }

    fn stages_set_parsed(&self, form: u32, vm: &mut Vm) -> Vec<i32> {
        let Some((_, _, frags)) = SceneData::parse(form, &self.text) else { return Vec::new() };
        let mut out = Vec::new();
        for (script, function) in frags.values() {
            let Some(sc) = vm.get_script(script) else { continue };
            let Some(f) = sc.states.get("").and_then(|fns| fns.get(&function.to_lowercase())) else { continue };
            for ins in &f.code {
                if ins.op == super::pex::Op::CallMethod && ins.args.len() >= 4 && ins.args[0].s().eq_ignore_ascii_case("SetStage") {
                    if let super::pex::Arg::Int(n) = ins.args[3] {
                        out.push(n);
                    }
                }
            }
        }
        out
    }

    /// (r779) How far a scene had played before a restore, read from its quest's done stages: in its run's order (`frag_pos`), the last
    /// of its fragments that set stages with a literal whose stages are all `done`, up to the first such fragment with a stage not done
    /// (a fragment that sets no stage counts by where it lies: phase 7's start before phase 7's end). Its position and the stages read;
    /// None when its first stage-setting fragment's stages are not all done (it had played no further than that). A stage set elsewhere
    /// too reads as played here; the ledger keeps no phase (a save does: SK_RUNTIME_RECORD_WINS's record).
    pub fn played_point(&self, form: u32, done: &std::collections::BTreeSet<i32>, vm: &mut Vm) -> Option<((i32, u8), Vec<i32>)> {
        let (_, _, frags) = SceneData::parse(form, &self.text)?;
        let mut sets: Vec<((i32, u8), Vec<i32>)> = frags
            .iter()
            .filter_map(|((kind, _), (script, function))| {
                let st = literal_stages(vm, script, function);
                (!st.is_empty()).then_some((frag_pos(*kind), st))
            })
            .collect();
        sets.sort();
        let (mut point, mut read) = (None, Vec::new());
        for (pos, st) in sets {
            if !st.iter().all(|s| done.contains(s)) {
                break;
            }
            point = Some(pos);
            read.extend(st);
        }
        point.map(|p| (p, read))
    }

    /// (r779) A playing scene's fragments up to `to` (`played_point`) are not run again: the restore played it again from its start, and
    /// the save had them run. False when the scene is not playing.
    pub fn skip_played(&mut self, form: u32, to: (i32, u8)) -> bool {
        let Some(cell) = self.playing.iter().find(|(f, _)| *f == form).map(|(_, p)| p.clone()) else { return false };
        let mut b = cell.borrow_mut();
        let Some(p) = b.as_mut().filter(|p| p.run.playing) else { return false };
        p.played_to = Some(to);
        true
    }

    /// (r520) The phase whose fragment sets each stage with a literal (`stages_set`'s, by where it runs): (stage, phase); -1 for the
    /// scene's begin fragment, i32::MAX for its end. pathsetters.rs `at_phase=`: the generator reads that phase's and the earlier
    /// phases' completion conditions to tell a wait the scene runs alone from one that waits for the party (goal_from_path.py).
    pub fn stage_phases(&self, form: u32, vm: &mut Vm) -> Vec<(i32, i32)> {
        let Some((_, _, frags)) = SceneData::parse(form, &self.text) else { return Vec::new() };
        let mut out = Vec::new();
        for ((kind, p), (script, function)) in frags.iter() {
            let at = match kind {
                sk_sim::ai::scene::Fragment::Begin => -1,
                sk_sim::ai::scene::Fragment::End => i32::MAX,
                sk_sim::ai::scene::Fragment::Phase(..) => *p,
            };
            let Some(sc) = vm.get_script(script) else { continue };
            let Some(f) = sc.states.get("").and_then(|fns| fns.get(&function.to_lowercase())) else { continue };
            for ins in &f.code {
                if ins.op == super::pex::Op::CallMethod && ins.args.len() >= 4 && ins.args[0].s().eq_ignore_ascii_case("SetStage") {
                    if let super::pex::Arg::Int(n) = ins.args[3] {
                        out.push((n, at));
                    }
                }
            }
        }
        out
    }

    /// (mq-run round 243) The aliases a scene casts (its actors, and every action's alias): story.rs `restore_scenes` reads whether
    /// two scenes share an actor.
    pub fn cast_aliases(&self, form: u32) -> Vec<i32> {
        let Some((d, _, _)) = SceneData::parse(form, &self.text) else { return Vec::new() };
        let mut out: Vec<i32> = d.actors.iter().map(|a| a.alias).chain(d.actions.iter().map(|a| a.alias)).filter(|&a| a >= 0).collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    pub fn is_playing(&self, form: u32) -> bool {
        self.playing.iter().any(|(f, p)| *f == form && p.borrow().as_ref().is_some_and(|p| p.run.playing))
    }

    /// The phase a playing scene is in (-1 before its first), or None when it is not playing.
    pub fn phase_of(&self, form: u32) -> Option<i32> {
        self.playing.iter().find(|(f, _)| *f == form).and_then(|(_, p)| p.borrow().as_ref().filter(|p| p.run.playing).map(|p| p.run.phase))
    }

    /// (mq-run round 307) Every scene playing now: (scene, its quest, its phase; -1 before the first), for the games' `shieldkin.scene
    /// playing` fact (server-rs scenestream.rs).
    pub fn playing_phases(&self) -> Vec<(u32, u32, i32)> {
        self.playing.iter().filter_map(|(f, p)| p.borrow().as_ref().filter(|p| p.run.playing).map(|p| (*f, p.data.quest, p.run.phase))).collect()
    }

    /// The scenes' trace since the last call (see `trace`).
    pub fn take_trace(&mut self) -> Vec<String> {
        std::mem::take(&mut self.trace)
    }

    /// Where a playing scene stands: its phase, and each action of that phase (started, done) -- what keeps the phase from
    /// ending. None when it is not playing.
    pub fn describe(&self, form: u32) -> Option<String> {
        let (_, cell) = self.playing.iter().find(|(f, _)| *f == form)?;
        let b = cell.borrow();
        let p = b.as_ref().filter(|p| p.run.playing)?;
        let ph = p.run.phase;
        let mut s = format!("scene {form:08X} phase {ph}/{}", p.data.phases.len());
        if ph >= 0 && (ph as usize) < p.data.phases.len() {
            let pr = p.run.phases[ph as usize];
            s += &format!(" (started {}, waiting {}, completion conditions {})", pr.started, pr.waiting, p.data.phases[ph as usize].has_completion);
        }
        for (i, a) in p.data.actions.iter().enumerate() {
            if (a.start_phase as i32) <= ph && ph <= a.end_phase as i32 {
                let r = p.run.actions[i];
                s += &format!("; action {i} {:?} alias {} phases {}-{} started {} done {}", a.kind, a.alias, a.start_phase, a.end_phase, r.started, r.done);
            }
        }
        Some(s)
    }

    /// The actors on a scene's package walk away from the sim now (`Away`, a Travel or a held package): the walk places them.
    pub fn walkers(&self) -> std::collections::BTreeSet<u32> {
        self.playing.iter().filter_map(|(_, p)| p.borrow().as_ref().map(|p| p.away.values().map(|a| a.actor).collect::<Vec<_>>())).flatten().collect()
    }

    /// (mq-run round 113) The cast the server moves: every playing scene's actors that one of its package actions (any phase) names, as
    /// (the scene's quest, the action's alias, the actor), once each, for as long as the scene plays. The server crate holds them as
    /// puppets on every screen (storyactors.rs `scenes`): a scene's package is the server's to run, so no game's engine runs that actor
    /// meanwhile. Dialogue-only and timer actions take nobody; the player is never taken.
    pub fn scene_cast(&self, model: &Model) -> Vec<(u32, i32, u32)> {
        let mut out: Vec<(u32, i32, u32)> = Vec::new();
        for (_, cell) in &self.playing {
            let b = cell.borrow();
            let Some(p) = b.as_ref().filter(|p| p.run.playing) else { continue };
            if p.data.quest == 0 {
                continue;
            }
            for a in &p.data.actions {
                if !matches!(a.kind, ActionKind::Package { .. }) || a.alias < 0 {
                    continue;
                }
                let actor = model.start_fill(p.data.quest, a.alias);
                if actor == 0 || actor == PLAYER_REF || out.iter().any(|o| o.2 == actor) {
                    continue;
                }
                out.push((p.data.quest, a.alias, actor));
            }
        }
        out
    }

    /// (mq-run round 177, round 183) The cast a playing scene HOLDS now, as the engine holds it: the actors a package action names
    /// whose phase range [start, end] holds the scene's current phase, done or not. A package that has completed (a Travel arrived)
    /// leaves its actor standing on it until the action's range ends; only between its actions (no action of its in range) does an
    /// actor's own alias stack run. RemansWallScene 00016FA7 gives Esbern (alias 52) a package action in every phase 0-28 (his
    /// Travel 00016FCD over 11-19 arrives in 18 and the scene waits in 19 for 280): he stays at the wall, never on his alias's
    /// MQ203EsbernRiverwoodSceneHoldPosition (rounds 169/170). MQ104's war council 00058F93 holds Irileth (alias 34) by her Travel
    /// 000DD04A (19-22) while phase 22 waits for GetStageDone(MQ104, 40) and by 000DD05B over 23-27; she is free once the scene
    /// ends, and her MQ104IrilethToFortExterior runs (alias_walk_end). Round 177 freed an actor once its action was done
    /// (SK_SCENE_HOLD_DONE_FREES=1). `scene_cast` (any phase, for the whole run) is SK_SCENE_HOLD_ANY_PHASE=1. Same shape as `scene_cast`.
    /// (mq-run round 245) The playing scenes' escort walks not yet done (round 146's `Away::wait`): (scene, its quest, actor, the space and point
    /// where the walk has the actor now, its "Distance to Wait for Follower(s)"). Read-only: what a player sees (where the escorter
    /// stands), for a driver that walks the party beside it.
    pub fn escort_walks(&self, model: &Model) -> Vec<(u32, u32, u32, u32, [f32; 3], f32)> {
        let mut out = Vec::new();
        for (form, cell) in &self.playing {
            let b = cell.borrow();
            let Some(p) = b.as_ref().filter(|p| p.run.playing) else { continue };
            for (&i, a) in &p.away {
                if a.wait <= 0.0 || p.run.actions.get(i).is_some_and(|r| r.done) {
                    continue;
                }
                if let Some((space, at)) = escort_point(model, a, self.clock) {
                    out.push((*form, p.data.quest, a.actor, space, at, a.wait));
                }
            }
        }
        out
    }

    pub fn scene_hold_cast(&self, model: &Model) -> Vec<(u32, i32, u32)> {
        let done_frees = std::env::var("SK_SCENE_HOLD_DONE_FREES").is_ok_and(|v| v == "1");
        let mut out: Vec<(u32, i32, u32)> = Vec::new();
        for (_, cell) in &self.playing {
            let b = cell.borrow();
            let Some(p) = b.as_ref().filter(|p| p.run.playing) else { continue };
            if p.data.quest == 0 {
                continue;
            }
            // (round 183) started, before its first phase (-1): its actors are bound (0x140357EC0) and phase 0's actions are next
            let ph = p.run.phase.max(0);
            for (a, r) in p.data.actions.iter().zip(&p.run.actions) {
                if !matches!(a.kind, ActionKind::Package { .. }) || a.alias < 0 || (done_frees && r.done) || !((a.start_phase as i32) <= ph && ph <= a.end_phase as i32) {
                    continue;
                }
                let actor = model.start_fill(p.data.quest, a.alias);
                if actor == 0 || actor == PLAYER_REF || out.iter().any(|o| o.2 == actor) {
                    continue;
                }
                out.push((p.data.quest, a.alias, actor));
            }
        }
        out
    }

    /// Every playing scene's package action that is started and not done: (its actor, the action's packages, in the action's order).
    /// A scene's package action is the actor's package while it runs, ahead of its alias's (the engine's package stack: the scene's
    /// action first). forcegreet.rs reads it: Irileth's MQ102IrilethForcegreetPlayer (000D39C4) is MQ102DragonsreachScene's action 7
    /// (alias 18, phases 1-5), never an alias package (mq-run round 44). `model`: the alias fills (the action's actor).
    pub fn scene_packages(&self, model: &Model) -> Vec<(u32, Vec<u32>)> {
        let mut out: Vec<(u32, Vec<u32>)> = Vec::new();
        for (_, cell) in &self.playing {
            let b = cell.borrow();
            let Some(p) = b.as_ref().filter(|p| p.run.playing) else { continue };
            for (a, r) in p.data.actions.iter().zip(&p.run.actions) {
                let ActionKind::Package { ref packages } = a.kind else { continue };
                if !r.started || r.done || packages.is_empty() || a.alias < 0 || p.data.quest == 0 {
                    continue;
                }
                let actor = model.start_fill(p.data.quest, a.alias);
                if actor == 0 {
                    continue;
                }
                match out.iter_mut().find(|o| o.0 == actor) {
                    Some(o) => {
                        for &x in packages {
                            if !o.1.contains(&x) {
                                o.1.push(x);
                            }
                        }
                    }
                    None => out.push((actor, packages.clone())),
                }
            }
        }
        out
    }

    /// Every playing scene's started, not done package action, one row per package: (the scene's quest, its actor, the package). The
    /// quest is what a package's alias inputs name (`tgt=4,<alias>`: the owning quest's alias). blows.rs reads it (mq-run round 96).
    pub fn scene_package_rows(&self, model: &Model) -> Vec<(u32, u32, u32)> {
        self.package_rows(model, false)
    }

    /// (mq-run round 225) As `scene_package_rows`, but every package action whose phases hold the scene's phase now, done or not: the
    /// engine's package action runs its package until its last phase ends whatever the package's own completion (a UseWeapon with Repeat
    /// Fire keeps shooting; the host's brain reports such a package done at once: MQ101Scene4 phase 11's MQ101ArcherFireLokirPackage
    /// 000F7B57, `done in phase 11` 2 s after it began, batch-1202-1033 leg 00). blows.rs reads it for the attacks.
    pub fn scene_package_span_rows(&self, model: &Model) -> Vec<(u32, u32, u32)> {
        self.package_rows(model, true)
    }

    fn package_rows(&self, model: &Model, span: bool) -> Vec<(u32, u32, u32)> {
        let mut out = Vec::new();
        for (_, cell) in &self.playing {
            let b = cell.borrow();
            let Some(p) = b.as_ref().filter(|p| p.run.playing) else { continue };
            let ph = p.run.phase;
            for (a, r) in p.data.actions.iter().zip(&p.run.actions) {
                let ActionKind::Package { ref packages } = a.kind else { continue };
                let live = if span { ph >= 0 && (a.start_phase as i32) <= ph && ph <= a.end_phase as i32 } else { r.started && !r.done };
                if !live || a.alias < 0 || p.data.quest == 0 {
                    continue;
                }
                let actor = model.start_fill(p.data.quest, a.alias);
                if actor == 0 {
                    continue;
                }
                for &x in packages {
                    if !out.contains(&(p.data.quest, actor, x)) {
                        out.push((p.data.quest, actor, x));
                    }
                }
            }
        }
        out
    }

    /// Each Travel walk away from the sim now: (actor, where it began, its destination reference, how far along: 0..1). Walks with no
    /// start (a held package; a Patrol route before round 194) are left out: they place the actor only at their end.
    pub fn walks(&self) -> Vec<(u32, (u32, [f32; 3]), u32, f32)> {
        let now = self.clock;
        self.playing
            .iter()
            .filter_map(|(_, p)| p.borrow().as_ref().map(|p| p.away.values().filter_map(|a| a.leg(now).map(|(f, d, x)| (a.actor, f, d, x))).filter(|w| w.2 != w.0).collect::<Vec<_>>()))
            .flatten()
            .collect()
    }

    /// (mq-run round 160) The party's trip moved the world clock: every walk a playing scene runs away from the sim (a Travel, an
    /// Activate's walk to its target, a patrol, a held package's time) moves on by `secs` real seconds of the actor's own time, as
    /// `far_walks_jump` moves the alias walks (docs/re/AI.md 22.1: a low-process actor's elapsed game time). An escort's walk is left
    /// alone (it waits for the party, which was on the trip). Returns (scene, actor) per walk moved.
    pub fn jump(&mut self, secs: f32) -> Vec<(u32, u32)> {
        let now = self.clock;
        let mut out = Vec::new();
        if secs <= 0.0 {
            return out;
        }
        for (form, p) in &self.playing {
            if let Some(p) = p.borrow_mut().as_mut() {
                for a in p.away.values_mut().filter(|a| a.wait <= 0.0 && a.done_at > now) {
                    a.started -= secs;
                    a.done_at -= secs;
                    out.push((*form, a.actor));
                }
            }
        }
        out
    }

    /// (mq-run round 306) The playing scenes as the campaign's runtime record keeps them (story.rs `runtime_record`), in their
    /// update order: the scene clock and roll count, each scene's run (phase, flags, each phase's and action's progress), the lines
    /// being said, the server's greets and away walks, the actors it bound; each actor's current scene; the said/used infos.
    /// `restore_record` puts them back exactly. Floats are f32/f64 bits (exact).
    pub fn record(&self) -> Vec<String> {
        let b = |x: bool| x as u8;
        let f = |x: f32| format!("{:08X}", x.to_bits());
        let pt = |o: &Option<(u32, [f32; 3])>| o.map_or("-".to_string(), |(sp, p)| format!("{sp:08X}:{}:{}:{}", f(p[0]), f(p[1]), f(p[2])));
        let pts = |v: &[(u32, [f32; 3], f32)]| if v.is_empty() { "-".to_string() } else { v.iter().map(|(sp, p, l)| format!("{sp:08X}:{}:{}:{}:{}", f(p[0]), f(p[1]), f(p[2]), f(*l))).collect::<Vec<_>>().join(",") };
        let mut out = vec![format!("sceneclock {} {} {}", f(self.clock), f(self.described), self.rolls)];
        for (form, cell) in &self.playing {
            let c = cell.borrow();
            let Some(p) = c.as_ref().filter(|p| p.run.playing) else { continue };
            let r = &p.run;
            out.push(format!("scene {form:08X} {} {} {} {} {} {} {} {} {}", r.phase, b(r.hold), b(r.begin_answered), b(r.stop_requested), b(r.random), b(r.paused_combat), b(r.paused_dialogue), b(r.paused_observe), b(r.actions_done)) + &format!(" {}", b(self.forced.contains(form))));
            for (i, ph) in r.phases.iter().enumerate() {
                if ph.started || ph.waiting || ph.fragment_done {
                    out.push(format!("sphase {form:08X} {i} {} {} {}", b(ph.started), b(ph.waiting), b(ph.fragment_done)));
                }
            }
            for (i, a) in r.actions.iter().enumerate() {
                if a.started || a.done || a.elapsed != 0.0 {
                    out.push(format!("saction {form:08X} {i} {} {} {}", b(a.started), b(a.done), f(a.elapsed)));
                }
            }
            for (i, (info, at)) in &p.saying {
                out.push(format!("saying {form:08X} {i} {info:08X} {}", f(*at)));
            }
            for (i, (actor, pkg, seen)) in &p.greeting {
                out.push(format!("greeting {form:08X} {i} {actor:08X} {pkg:08X} {seen}"));
            }
            for (i, a) in &p.away {
                out.push(format!(
                    "away {form:08X} {i} {:08X} {:08X} {} {} {} {} {} {} {:08X} {} {} {} {} {}",
                    a.actor, a.dest, f(a.done_at), pt(&a.from), f(a.started), b(a.seat), f(a.radius), "-", a.activate, f(a.wait), f(a.ticked), b(a.waiting), pts(&a.route), pts(&a.path)
                ));
            }
            out.push(format!("bound {form:08X} {}", if p.bound.is_empty() { "-".to_string() } else { p.bound.iter().map(|a| format!("{a:08X}")).collect::<Vec<_>>().join(",") }));
        }
        for (actor, scene) in &self.current {
            out.push(format!("current {actor:08X} {scene:08X}"));
        }
        for i in &self.said.said {
            out.push(format!("said {i:08X}"));
        }
        for i in &self.said.used {
            out.push(format!("used {i:08X}"));
        }
        out
    }

    /// (mq-run round 306) No scene playing, none of their bookkeeping, and no fragment run (a restore replacing what a re-read began
    /// with the runtime record: `restore_record`).
    pub fn clear_playing(&mut self, model: &mut Model) {
        for (form, _) in self.playing.drain(..) {
            model.scenes_playing.remove(&form);
        }
        self.current.clear();
        self.forced.clear();
        self.busy_said.clear();
    }

    /// (mq-run round 306) The playing scenes of a runtime record (`record`) put back: every scene playing now is cleared first
    /// (`clear_playing`), each recorded one is started (its data read again) and its run, lines, greets, walks and bound actors set as
    /// recorded. Err names the first line it cannot read (the caller then falls back to the re-read); nothing is half applied on Err.
    pub fn restore_record(&mut self, lines: &[String], model: &mut Model) -> Result<usize, String> {
        fn bit(t: &str) -> Result<bool, String> {
            match t {
                "0" => Ok(false),
                "1" => Ok(true),
                _ => Err(format!("not a flag: {t}")),
            }
        }
        fn hx(t: &str) -> Result<u32, String> {
            u32::from_str_radix(t, 16).map_err(|_| format!("not hex: {t}"))
        }
        fn fl(t: &str) -> Result<f32, String> {
            hx(t).map(f32::from_bits)
        }
        fn ix(t: &str) -> Result<usize, String> {
            t.parse().map_err(|_| format!("not an index: {t}"))
        }
        fn pt(t: &str) -> Result<Option<(u32, [f32; 3])>, String> {
            if t == "-" {
                return Ok(None);
            }
            let v: Vec<&str> = t.split(':').collect();
            let [sp, x, y, z] = v[..] else { return Err(format!("not a place: {t}")) };
            Ok(Some((hx(sp)?, [fl(x)?, fl(y)?, fl(z)?])))
        }
        fn pts(t: &str) -> Result<Vec<(u32, [f32; 3], f32)>, String> {
            if t == "-" {
                return Ok(Vec::new());
            }
            t.split(',')
                .map(|e| {
                    let v: Vec<&str> = e.split(':').collect();
                    let [sp, x, y, z, l] = v[..] else { return Err(format!("not a route point: {e}")) };
                    Ok((hx(sp)?, [fl(x)?, fl(y)?, fl(z)?], fl(l)?))
                })
                .collect()
        }
        // read the whole record first: a bad line changes nothing
        let mut scenes: Vec<(u32, Playing, bool)> = Vec::new();
        let (mut clock, mut current, mut said) = (None, BTreeMap::new(), DState::default());
        for l in lines {
            let t: Vec<&str> = l.split(' ').collect();
            let find = |scenes: &mut Vec<(u32, Playing, bool)>, form: &str| -> Result<usize, String> {
                let form = hx(form)?;
                scenes.iter().position(|(f, _, _)| *f == form).ok_or_else(|| format!("{form:08X} not recorded as playing before this line"))
            };
            let r: Result<(), String> = (|| {
                match t[..] {
                    ["sceneclock", c, d, rolls] => clock = Some((fl(c)?, fl(d)?, rolls.parse::<u32>().map_err(|e| e.to_string())?)),
                    ["scene", form, phase, hold, begin, stop, random, pc, pd, po, done, forced] => {
                        let form = hx(form)?;
                        let (data, conds, frags) = SceneData::parse(form, &self.text).ok_or_else(|| format!("scene {form:08X} not in the scene data"))?;
                        let items = |c: &SceneConditions| -> BTreeMap<Cond, Vec<Item>> {
                            c.lists.iter().map(|(k, v)| (*k, v.iter().filter_map(|f| Item::from_export(&f.iter().map(|s| s.as_str()).collect::<Vec<_>>())).collect())).collect()
                        };
                        let mut run = SceneRun::start(&data);
                        run.phase = phase.parse().map_err(|_| format!("not a phase: {phase}"))?;
                        if run.phase >= data.phases.len() as i32 {
                            return Err(format!("scene {form:08X} has no phase {}", run.phase));
                        }
                        (run.hold, run.begin_answered, run.stop_requested, run.random) = (bit(hold)?, bit(begin)?, bit(stop)?, bit(random)?);
                        (run.paused_combat, run.paused_dialogue, run.paused_observe, run.actions_done) = (bit(pc)?, bit(pd)?, bit(po)?, bit(done)?);
                        let p = Playing { conds: items(&conds), data, frags, run, saying: BTreeMap::new(), away: BTreeMap::new(), greeting: BTreeMap::new(), bound: Vec::new(), played_to: None };
                        scenes.retain(|(f, _, _)| *f != form);
                        scenes.push((form, p, bit(forced)?));
                    }
                    ["sphase", form, i, st, w, fd] => {
                        let k = find(&mut scenes, form)?;
                        let ph = scenes[k].1.run.phases.get_mut(ix(i)?).ok_or("no such phase")?;
                        (ph.started, ph.waiting, ph.fragment_done) = (bit(st)?, bit(w)?, bit(fd)?);
                    }
                    ["saction", form, i, st, d, el] => {
                        let k = find(&mut scenes, form)?;
                        let a = scenes[k].1.run.actions.get_mut(ix(i)?).ok_or("no such action")?;
                        (a.started, a.done, a.elapsed) = (bit(st)?, bit(d)?, fl(el)?);
                    }
                    ["saying", form, i, info, at] => {
                        let k = find(&mut scenes, form)?;
                        scenes[k].1.saying.insert(ix(i)?, (hx(info)?, fl(at)?));
                    }
                    ["greeting", form, i, actor, pkg, seen] => {
                        let k = find(&mut scenes, form)?;
                        scenes[k].1.greeting.insert(ix(i)?, (hx(actor)?, hx(pkg)?, seen.parse().map_err(|_| "not a count")?));
                    }
                    ["away", form, i, actor, dest, done_at, from, started, seat, radius, _, activate, wait, ticked, waiting, route, path] => {
                        let k = find(&mut scenes, form)?;
                        let a = Away {
                            actor: hx(actor)?,
                            dest: hx(dest)?,
                            done_at: fl(done_at)?,
                            from: pt(from)?,
                            started: fl(started)?,
                            seat: bit(seat)?,
                            radius: fl(radius)?,
                            activate: hx(activate)?,
                            wait: fl(wait)?,
                            ticked: fl(ticked)?,
                            waiting: bit(waiting)?,
                            route: pts(route)?,
                            path: pts(path)?,
                            held: 0.0,
                            seen: 0.0,
                        };
                        scenes[k].1.away.insert(ix(i)?, a);
                    }
                    ["bound", form, actors] => {
                        let k = find(&mut scenes, form)?;
                        scenes[k].1.bound = if actors == "-" { Vec::new() } else { actors.split(',').map(hx).collect::<Result<_, _>>()? };
                    }
                    ["current", actor, scene] => {
                        current.insert(hx(actor)?, hx(scene)?);
                    }
                    ["said", info] => {
                        said.said.insert(hx(info)?);
                    }
                    ["used", info] => {
                        said.used.insert(hx(info)?);
                    }
                    _ => return Err("not a scene record line".into()),
                }
                Ok(())
            })();
            r.map_err(|e| format!("{e}: `{l}`"))?;
        }
        let Some((c, d, rolls)) = clock else { return Err("no sceneclock line".into()) };
        self.clear_playing(model);
        (self.clock, self.described, self.rolls) = (c, d, rolls);
        self.current = current;
        said.recent = std::mem::take(&mut self.said.recent); // (the random-conversation stamps are not recorded: OPEN)
        self.said = said;
        let n = scenes.len();
        for (form, p, forced) in scenes {
            if p.run.phase >= 0 {
                model.scenes_playing.insert(form);
            }
            if forced {
                self.forced.insert(form);
            }
            self.trace.push(format!("scene {form:08X}: restored from the runtime record at phase {}", p.run.phase));
            self.playing.push((form, Rc::new(std::cell::RefCell::new(Some(p)))));
        }
        Ok(n)
    }

    pub fn any_playing(&self) -> bool {
        self.playing.iter().any(|(_, p)| p.borrow().as_ref().is_some_and(|p| p.run.playing))
    }

    /// `Scene.Start` / `ForceStart`: a scene already playing keeps playing; a finished one starts again from phase 0.
    pub fn start(&mut self, form: u32) -> bool {
        if self.is_playing(form) {
            return true;
        }
        let Some((data, conds, frags)) = SceneData::parse(form, &self.text) else { return false };
        let items = |c: &SceneConditions| -> BTreeMap<Cond, Vec<Item>> {
            c.lists.iter().map(|(k, v)| (*k, v.iter().filter_map(|f| Item::from_export(&f.iter().map(|s| s.as_str()).collect::<Vec<_>>())).collect())).collect()
        };
        let run = SceneRun::start(&data);
        let p = Playing { conds: items(&conds), data, frags, run, saying: BTreeMap::new(), away: BTreeMap::new(), greeting: BTreeMap::new(), bound: Vec::new(), played_to: None };
        self.playing.retain(|(f, _)| *f != form);
        self.playing.push((form, Rc::new(std::cell::RefCell::new(Some(p)))));
        self.trace.push(format!("scene {form:08X}: started"));
        true
    }

    /// A script's scene command (`Scene.Start`, `Scene.ForceStart`, `Scene.Stop` on `target`): the one place the server and the
    /// model gym both turn the VM's call into playback. True if it was a scene command (the game must not play it too).
    pub fn command(&mut self, native: &str, target: u32, model: &mut Model, vm: &mut Vm) -> bool {
        match native.to_ascii_lowercase().as_str() {
            "scene.start" | "scene.forcestart" => {
                // (mq-run round 56) a scene whose quest is not running does not start (the engine's Start fails): WIDragonKilledScene
                // 00050CE6's end fragment calls Start on itself while its quest runs (the vanilla loop until OnUpdate stops the quest); once
                // the quest had stopped, each start ended at once (phase -1), its end fragment started it again: 10634 starts in leg 4
                match self.quest_of(target) {
                    Some(q) if q != 0 && !self.is_playing(target) && !model.quests.get(&q).is_some_and(|x| x.running) => {
                        if self.refused_starts.insert(target) {
                            self.trace.push(format!("scene {target:08X}: not started: its quest {q:08X} is not running (the engine's Start fails)"));
                        }
                    }
                    _ => {
                        self.refused_starts.remove(&target);
                        let was = self.is_playing(target);
                        if self.start(target) && !was && native.eq_ignore_ascii_case("scene.forcestart") && busy_actors_on() {
                            self.forced.insert(target);
                        }
                    }
                }
                true
            }
            "scene.stop" => {
                self.stop(target, model, vm);
                true
            }
            _ => false,
        }
    }

    /// `Scene.Stop`: every started action ends, the end fragment runs.
    pub fn stop(&mut self, form: u32, model: &mut Model, vm: &mut Vm) {
        if let Some(cell) = self.playing.iter().find(|(f, _)| *f == form).map(|(_, p)| p.clone()) {
            let mut b = cell.borrow_mut();
            if let Some(p) = b.as_mut().filter(|p| p.run.playing) {
                if model.scene_stop_ends_packages {
                    let ph = p.run.phase;
                    for (i, (a, r)) in p.data.actions.iter().zip(&p.run.actions).enumerate() {
                        let now = r.started && a.start_phase as i32 <= ph && ph <= a.end_phase as i32;
                        if now && matches!(a.kind, ActionKind::Package { .. }) && a.alias >= 0 && !p.away.contains_key(&i) && !p.greeting.contains_key(&i) {
                            self.ended.push(model.start_fill(p.data.quest, a.alias));
                        }
                    }
                }
                let mut done = Vec::new();
                let mut env = Env { model, vm, form, conds: &p.conds, frags: &p.frags, quest: p.data.quest, data: &p.data, saying: &mut p.saying, away: &mut p.away, greeting: &mut p.greeting, now: self.clock, line_secs: &self.line_secs, dialogue: self.dialogue.as_deref(), said: &mut self.said, rolls: &mut self.rolls, done: &mut done, packages: None, actors_free: true, played_to: p.played_to };
                scene::stop(&mut p.run, &p.data, &mut env);
                for f in done {
                    p.run.fragment_done(f);
                }
                model.scenes_playing.remove(&form);
                Self::unbind(&mut self.current, form, &p.data, model);
                self.forced.remove(&form);
                self.trace.push(format!("scene {form:08X}: stopped by a script"));
                // (r811, SK_SCENE_WAIT_STOP_END) its party waits end with it: a stopped scene never steps again, so nothing else would
                // (batch-1217-1124: 000D0594's phase 20 wait told `still` with 0 s left for 13 minutes after MQ101DragonAttack 120)
                if model.scene_wait_stop_end {
                    Self::end_party_waits(&mut self.trace, model, form, None);
                }
            }
        }
    }

    /// (r1122) The stopped scenes' packages, ended in the host that runs them (`ScenePackages::end`).
    fn end_stopped(&mut self, packages: &mut Option<&mut (dyn ScenePackages + '_)>) {
        for actor in std::mem::take(&mut self.ended) {
            if let (Some(h), true) = (packages.as_mut(), actor != 0) {
                h.end(actor);
            }
        }
    }

    /// (r811, 12-17, SK_SCENE_WAIT_STOP_END: model.rs `scene_wait_stop_end_on`) The scene `form`'s party waits, but phase `keep`'s, taken
    /// out of `party_waits`; each one that had not ended (`expired`: its end was queued when it ran out) has its end queued in
    /// `party_waits_ended`, why "stopped" (story.rs `party_wait_notices`: told once where it was told, nobody moved).
    fn end_party_waits(trace: &mut Vec<String>, model: &mut Model, form: u32, keep: Option<i32>) {
        let keys: Vec<(u32, i32)> = model.party_waits.keys().filter(|&&(f, ph)| f == form && Some(ph) != keep).copied().collect();
        for key in keys {
            let Some(w) = model.party_waits.remove(&key) else { continue };
            if !w.expired {
                let how = if keep.is_some() { "the scene left the phase" } else { "the scene stopped" };
                trace.push(format!("scene {form:08X}: phase {} party wait over: {how} (SK_SCENE_WAIT_STOP_END)", key.1));
                model.party_waits_ended.push((form, key.1, w, "stopped"));
            }
        }
    }

    /// One frame (`dt` seconds) of every playing scene, in the order they started.
    pub fn update(&mut self, model: &mut Model, vm: &mut Vm, dt: f32) {
        self.update_with(model, vm, dt, None)
    }

    /// `update`, with the host's package runner for the scenes' package actions (the server: the brain runs the actor's
    /// package and says when it completes). Without one a package action runs until the scene leaves its phase.
    /// (r669) The scenes' clock (what `Env::now` reads: the party waits' times).
    pub fn clock(&self) -> f64 {
        self.clock as f64
    }

    pub fn update_with<'p>(&mut self, model: &mut Model, vm: &mut Vm, dt: f32, mut packages: Option<&mut (dyn ScenePackages + 'p)>) {
        self.clock += dt;
        self.end_stopped(&mut packages);
        if self.clock - self.described >= 20.0 {
            self.described = self.clock;
            let forms: Vec<u32> = self.playing.iter().map(|(f, _)| *f).collect();
            let lines: Vec<String> = forms.into_iter().filter_map(|f| self.describe(f)).collect();
            self.trace.extend(lines);
        }
        let cells: Vec<(u32, Rc<std::cell::RefCell<Option<Playing>>>)> = self.playing.clone();
        for (form, cell) in cells.iter().cloned() {
            let mut b = cell.borrow_mut();
            let Some(p) = b.as_mut().filter(|p| p.run.playing) else { continue };
            if !model.scenes_held.is_empty() && model.scenes_held.contains(&(form, p.run.phase)) {
                continue; // (r1121) held still in this phase by the server
            }
            // (round 232) a forced alias rebinds a begun scene's actors (0x140380230 -> 0x140358890 -> 0x140359F80)
            if p.run.phase >= 0 && busy_actors_on() && Self::fills(&p.data, model) != p.bound {
                p.bound = Self::bind(&mut self.current, &cells, form, &p.data, model);
            }
            let (actors_free, interrupt) = if p.run.phase != -1 {
                (true, Vec::new())
            } else if self.forced.remove(&form) {
                // Scene.ForceStart (0x1403583B0): every actor's current scene that is playing is stopped, and the scene begins at once
                let mut stop = Vec::new();
                for actor in Self::fills(&p.data, model) {
                    if let Some(s) = self.current.remove(&actor) {
                        if s != form && Self::flags_if_playing(&cells, s).is_some() && !stop.contains(&s) {
                            stop.push(s);
                        }
                    }
                }
                (true, stop)
            } else {
                Self::start_test(&cells, &mut self.current, form, &p.data, model)
            };
            // the engine stops each interruptible holder as the test meets it (0x14035A2F0), before the scene binds its actors, and whether
            // or not a later actor keeps the scene waiting
            for &other in &interrupt {
                self.stop(other, model, vm);
                self.trace.push(format!("scene {other:08X}: interrupted: scene {form:08X} took its actor"));
            }
            self.end_stopped(&mut packages); // (before this scene puts its own package on the actor)
            if !actors_free {
                if self.busy_said.insert(form) {
                    self.trace.push(format!("scene {form:08X}: waits to begin: an actor is in another playing scene that cannot be interrupted (the engine's start test)"));
                }
            } else {
                self.busy_said.remove(&form);
            }
            let mut done = Vec::new();
            let mut env = Env { model, vm, form, conds: &p.conds, frags: &p.frags, quest: p.data.quest, data: &p.data, saying: &mut p.saying, away: &mut p.away, greeting: &mut p.greeting, now: self.clock, line_secs: &self.line_secs, dialogue: self.dialogue.as_deref(), said: &mut self.said, rolls: &mut self.rolls, done: &mut done, packages: packages.as_deref_mut(), actors_free, played_to: p.played_to };
            env.model.scenes_playing.insert(form);
            let (ph, started) = (p.run.phase, usize::try_from(p.run.phase).ok().and_then(|i| p.run.phases.get(i)).is_some_and(|r| r.started));
            let before: Vec<(bool, bool)> = p.run.actions.iter().map(|r| (r.started, r.done)).collect();
            scene::update(&mut p.run, &p.data, dt, &mut env);
            // A trace line per scene action started and done, on the scene clock (mq-run round 37: where a scene's timing drifts from the
            // engine's, action by action: MQ101Scene4's execution 13-21 s behind the run's engine)
            for (i, (a, r)) in p.data.actions.iter().zip(&p.run.actions).enumerate() {
                let (s0, d0) = before.get(i).copied().unwrap_or((false, false));
                if r.started && !s0 {
                    self.trace.push(format!("scene {form:08X}: action {} ({}) alias {} started in phase {} (scene clock {:.1} s)", a.id, kind_name(&a.kind), a.alias, p.run.phase, self.clock));
                    if let ActionKind::Package { packages } = &a.kind {
                        // (the server's hook for what a package does that no walk shows: MQ105's summoning shouts, phantoms.rs)
                        for pk in packages {
                            model.events.push(format!("scene package {form:08X} {} {pk:08X}", a.alias));
                        }
                    }
                }
                if r.done && !d0 {
                    self.trace.push(format!("scene {form:08X}: action {} ({}) alias {} done in phase {} (scene clock {:.1} s)", a.id, kind_name(&a.kind), a.alias, p.run.phase, self.clock));
                }
            }
            // the VM ran the fragments inside the frame: the engine's "fragment finished" arrives for the next one
            for f in done {
                p.run.fragment_done(f);
            }
            if ph == -1 && p.run.playing && p.run.phase != -1 && busy_actors_on() {
                p.bound = Self::bind(&mut self.current, &cells, form, &p.data, model);
            }
            self.trace.append(&mut model.scene_refusal_lines);
            // (r669) a wait of a phase the scene has left is over
            let now_ph = if p.run.playing { p.run.phase } else { i32::MIN };
            if model.scene_wait_stop_end {
                // (r811, SK_SCENE_WAIT_STOP_END) and its end is told (off: dropped with no end, a game told its `begin` keeps the notice)
                Self::end_party_waits(&mut self.trace, model, form, p.run.playing.then_some(now_ph));
            }
            model.party_waits.retain(|&(f, ph), _| f != form || ph == now_ph);
            if !p.run.playing {
                model.scenes_playing.remove(&form);
                Self::unbind(&mut self.current, form, &p.data, model);
                self.trace.push(format!("scene {form:08X}: stopped (in phase {ph})"));
                if p.data.flags & STOP_QUEST_ON_END != 0 && p.data.quest != 0 {
                    model.quests_to_stop.push(p.data.quest); // (the story stops it: Model::stop_quest, its Shut Down stage)
                }
            } else if p.run.phase != ph {
                self.trace.push(match (ph, started) {
                    (-1, _) => format!("scene {form:08X}: began (scene clock {:.1} s)", self.clock),
                    (_, true) => format!("scene {form:08X}: phase {ph} ended (scene clock {:.1} s)", self.clock),
                    (_, false) => format!("scene {form:08X}: phase {ph} skipped (its start conditions are false; scene clock {:.1} s)", self.clock),
                });
            }
            drop(b);
        }
    }

    /// (mq-run round 219) The engine's start test (0x140357EC0 -> 0x14035A2F0, docs/re/AI.md 16) for scene `form`, not begun: an
    /// actor of its (a filled alias of its quest) whom another playing scene that has begun binds keeps it from beginning unless that
    /// scene is interruptible (flag 0x10: it is stopped, the second value) or the actor is optional (LNAM 0x2). Before, the server's
    /// start test passed always: MQHighHrothgarTraining1Scene 0010C04A began with Arngeir (its alias 5) while MQ204ClearSkiesScene
    /// 0003C1AD (flags 4) held him, walked him to its seat 0010C04B, and 0003C1AD's phase 19 (GetDistance(player) < 1500 on him)
    /// never held: MQ204 sat at 83 (batch-1202-0836/0b861daa, mqrun-10-mq204). `SK_SCENE_BUSY_ACTORS=0`: off (always free).
    fn start_test(cells: &[(u32, Rc<std::cell::RefCell<Option<Playing>>>)], current: &mut BTreeMap<u32, u32>, form: u32, data: &SceneData, model: &mut Model) -> (bool, Vec<u32>) {
        if data.quest == 0 || data.actors.is_empty() || !busy_actors_on() {
            return (true, Vec::new());
        }
        // (round 232) "in another scene" is the actor's current-scene pointer (vfunc +0x250), not any playing scene whose aliases resolve
        // to it now: the last scene to bind the actor holds it, and a pointer at a scene no longer playing (+0xB0 clear) is cleared here
        let mut owners: Vec<u32> = Vec::new();
        let views: Vec<scene::ActorView> = data
            .actors
            .iter()
            .map(|a| {
                // (filled as the engine fills a quest's aliases at its start: the model fills lazily)
                let actor = if a.alias < 0 { 0 } else { model.fill_pub(data.quest, a.alias) };
                if actor == 0 || actor == PLAYER_REF {
                    owners.push(0);
                    return scene::ActorView::Absent;
                }
                match current.get(&actor).copied() {
                    Some(s) if s != form => match Self::flags_if_playing(cells, s) {
                        Some(flags) => {
                            owners.push(s);
                            return scene::ActorView::InOtherScene { interruptible: flags & 0x10 != 0 };
                        }
                        None => {
                            current.remove(&actor);
                        }
                    },
                    _ => {}
                }
                owners.push(0);
                scene::ActorView::Free
            })
            .collect();
        let r = scene::actors_ready(data, &views, true);
        let mut stop: Vec<u32> = r.interrupt.iter().filter_map(|&i| owners.get(i).copied()).filter(|&f| f != 0).collect();
        stop.dedup();
        (r.ready, stop)
    }

    /// The actor each of the scene's SX aliases resolves to now (0: empty, a negative alias, or none).
    fn fills(data: &SceneData, model: &mut Model) -> Vec<u32> {
        if data.quest == 0 {
            return vec![0; data.actors.len()];
        }
        data.actors.iter().map(|a| if a.alias < 0 { 0 } else { model.fill_pub(data.quest, a.alias) }).collect()
    }

    /// A playing scene's flags (None: not playing). The scene being updated is borrowed: it counts as playing with no flags.
    fn flags_if_playing(cells: &[(u32, Rc<std::cell::RefCell<Option<Playing>>>)], s: u32) -> Option<u32> {
        let (_, c) = cells.iter().find(|(f, _)| *f == s)?;
        match c.try_borrow() {
            Ok(b) => b.as_ref().filter(|o| o.run.playing).map(|o| o.data.flags),
            Err(_) => Some(0),
        }
    }

    /// (round 232) The engine's bind (0x140359F80 with 1, at the begin and on a forced alias): each actor's current scene becomes this
    /// one; an optional actor (LNAM 0x2) only when it has none, or that one is not playing. The player is not bound (the server has no
    /// one player; as before, the start test does not test the player).
    fn bind(current: &mut BTreeMap<u32, u32>, cells: &[(u32, Rc<std::cell::RefCell<Option<Playing>>>)], form: u32, data: &SceneData, model: &mut Model) -> Vec<u32> {
        let fills = Self::fills(data, model);
        for (a, &actor) in data.actors.iter().zip(&fills) {
            if actor == 0 || actor == PLAYER_REF {
                continue;
            }
            let held = current.get(&actor).copied().filter(|&s| s != form && Self::flags_if_playing(cells, s).is_some());
            if a.flags & 0x2 == 0 || held.is_none() {
                current.insert(actor, form);
            }
        }
        fills
    }

    /// (round 232) The engine's unbind (0x140359F80 with 0, from the stop 0x1403580E0): an actor whose current scene is this one has
    /// none; one another scene has bound since keeps that one.
    fn unbind(current: &mut BTreeMap<u32, u32>, form: u32, data: &SceneData, model: &mut Model) {
        for actor in Self::fills(data, model) {
            if current.get(&actor) == Some(&form) {
                current.remove(&actor);
            }
        }
        // (a pointer left on an actor the alias no longer names is cleared by the next start test that meets it, as in the engine)
    }
}

/// (mq-run round 219) `SK_SCENE_BUSY_ACTORS=0`: the old always-free start test (and, round 232, no actor bookkeeping or ForceStart rule).
fn busy_actors_on() -> bool {
    !std::env::var("SK_SCENE_BUSY_ACTORS").is_ok_and(|v| v == "0")
}

/// An action's kind for the trace: the package's form for a package (its first), the topic for a line, the seconds for a timer.
fn kind_name(k: &ActionKind) -> String {
    match k {
        ActionKind::Dialogue { topic, .. } => format!("line {topic:08X}"),
        ActionKind::Package { packages } => format!("package {:08X}", packages.first().copied().unwrap_or(0)),
        ActionKind::Timer { seconds } => format!("timer {seconds:.1} s"),
    }
}

struct Env<'a, 'p> {
    model: &'a mut Model,
    vm: &'a mut Vm,
    form: u32,
    quest: u32,
    data: &'a SceneData,
    conds: &'a BTreeMap<Cond, Vec<Item>>,
    frags: &'a SceneFragments,
    saying: &'a mut BTreeMap<usize, (u32, f32)>,
    away: &'a mut BTreeMap<usize, Away>,
    greeting: &'a mut BTreeMap<usize, (u32, u32, u64)>,
    now: f32,
    line_secs: &'a LineSecs,
    dialogue: Option<&'a Dialogue>,
    said: &'a mut DState,
    rolls: &'a mut u32,
    done: &'a mut Vec<Fragment>,
    packages: Option<&'a mut (dyn ScenePackages + 'p)>,
    /// (mq-run round 219) the start test's answer (`Scenes::start_test`): false while an actor is held by another playing scene
    actors_free: bool,
    /// (r779) `Playing::played_to`: the fragments up to there are not run again
    played_to: Option<(i32, u8)>,
}

/// What a scene's package action asks of the host (the server's brain runs the actor's package: Travel, Find, Sit ...).
pub trait ScenePackages {
    /// Put `actor` (a reference) on the first of `packages` that applies; false: the host can't run any of them.
    fn start(&mut self, actor: u32, packages: &[u32]) -> bool;
    /// The space the host's sim runs (its region's cell), when it has one: an actor the story has in another space is away from the
    /// sim, and its scene package runs by the away rules (`travel`, `patrol`, `hold`), never `start` (mq-run round 64, leg 6's MQ106 75:
    /// MQ106AlduinScene 00032DA3 phase 5 waited for good on Delphine's MQ106DelphineToHiding 0004E837, run by the inn's sim, whose tree
    /// failed and started again every tick: she was at the burial mound, not in the inn). None: no such test (every actor `start` takes).
    fn sim_space(&self) -> Option<u32> {
        None
    }
    /// How the actor's scene package is doing.
    fn status(&mut self, actor: u32) -> PackageRun;
    /// The scene is done with it: the actor goes back to its own package.
    fn end(&mut self, actor: u32);
    /// For an actor `start` can't run (the sim does not have it): the first of `packages` that applies, when it is a Travel to
    /// near a reference (PLDT type 0): (package, that reference, its radius). None: none applies, or the first that does is
    /// another procedure, whose completion is the sim's alone (the action then ends, as one with no package that applies).
    fn travel(&mut self, _actor: u32, _packages: &[u32]) -> Option<(u32, u32, f32)> {
        None
    }
    /// For an actor `start` cannot run, whose first applicable package is a non-repeatable Patrol (docs/re/AI.md 17.4): (package,
    /// the patrol's start reference, its radius). The action is done when the walk along the route would be (to the start, then link
    /// by link to the route's end, where the leaf succeeds), and the actor is at its last node. None: no such package.
    fn patrol(&mut self, _actor: u32, _packages: &[u32]) -> Option<(u32, u32, f32)> {
        None
    }
    /// For an actor neither `start` nor `travel` can run, whose first applicable package is another procedure (Alduin's
    /// perch-shout on Helgen's tower, 000B2DC7): how long the action lasts, the actor staying where it is. None: none applies (the
    /// action ends at once). A stated stand-in for the engine's own completion, so a scene's phases do not collapse into one tick
    /// (mq-run round 16-17, leg 0: scene 000AA7DF phases 6-9 ended together and MQ101 140, 150, 160 went out inside 120 ms).
    fn hold(&mut self, _actor: u32, _packages: &[u32]) -> Option<f32> {
        None
    }
    /// (r1125, `Model::scene_repeat_runs`) Whether the package `hold` stands in for never completes in the engine: its procedure tree's
    /// root repeats (PRCB flags bit 0, docs/re/AI.md 4.3). The package, or None.
    fn repeats(&mut self, _actor: u32, _packages: &[u32]) -> Option<u32> {
        None
    }
    /// (mq-run round 98) For a flying actor `start` cannot run, whose first applicable package is a flight grab (a FlightGrab procedure
    /// in its template's Sequence: dunCGAlduinFlightGrabNoCollisionCheckTemplate 000E5011, Patrol -> FlightGrab -> Patrol): the
    /// package, the Sequence's targets in order ((0, reference) or (4, the quest's reference alias)) and the flying pace. The action
    /// is done when the straight flight through them would be (a stand-in: the FlightGrab and flying Patrol procedures are not
    /// decompiled, docs/re/AI.md 22), and the server has the actor along it every frame. None: no such package.
    fn fly(&mut self, _actor: u32, _packages: &[u32]) -> Option<(u32, Vec<(u8, u32)>, f32)> {
        None
    }
    /// (mq-run round 128) For an actor `start` cannot run, whose first applicable package is an Activate (template 00019B2D) on one
    /// placed reference: (package, that reference). The action walks the actor there (the walk's clock, as `travel`) and then the
    /// actor activates it once: OnActivate(actor) on its scripts (host.rs `activated`), done. A stated stand-in for the Activate
    /// procedure (not decompiled): MQ303GuardOpenGate 0004DE4F, the gatekeeper's pull of the trap's lever 0004DE4D (MQ303 40).
    fn activate(&mut self, _actor: u32, _packages: &[u32]) -> Option<(u32, u32)> {
        None
    }
    /// (mq-run round 237) As `activate`, for an Activate package whose target is one of its quest's aliases (`tgt=4,<alias>`):
    /// (package, the alias). The scene resolves the alias to its fill. None: no such package.
    fn activate_alias(&mut self, _actor: u32, _packages: &[u32]) -> Option<(u32, u32)> {
        None
    }
    /// (mq-run round 146) For an actor `start` cannot run, whose first applicable package is an Escort (a procedure Escort in its
    /// template, a Destination near one reference): (package, that reference, its radius, the Distance to Wait for Follower(s)). The
    /// action walks the actor there as `travel` does, its clock stopped while no player is within the wait distance of where the walk
    /// has it (the escort waits for the escorted). None: no such package (`travel`, then `hold`, as before).
    fn escort(&mut self, _actor: u32, _packages: &[u32]) -> Option<(u32, u32, f32, f32)> {
        None
    }
    /// The pace (units a second) of `travel`'s package away from the sim: NPC_Default_MT's forward walk unless the package's own
    /// speed says otherwise (`RUN` for a run).
    fn pace(&mut self, _package: u32) -> f32 {
        WALK
    }
    /// Whether `travel`'s package seats its actor at its end (a SitTarget: the reference `travel` gave is the seat), so a game that owns
    /// the actor says when it is done (`Away::seat`).
    fn sits(&mut self, _package: u32) -> bool {
        false
    }
    /// Before `start`: the scene's quest's alias fills (alias id -> (reference, its space, where the story has it)), for a package whose Place to Travel is a reference
    /// alias (PLDT type 8: MQ203DelphineRiverwoodSceneHoldPosition). The host keeps what it needs.
    fn aliases(&mut self, _packages: &[u32], _fill: &dyn Fn(i32) -> Option<(u32, u32, [f32; 3])>) {}
    /// (mq-run round 196) The conditions of those of `packages` that read a quest alias (run on alias: `Item::run_on` 5). A scene
    /// package's conditions run in the owning quest's context; the host's own check has no quest, so the scene decides these on the
    /// story's model (`Env::decide_conds`) and hands the answers back (`decided`). Empty: none.
    fn alias_conds(&mut self, _packages: &[u32]) -> Vec<(u32, Vec<Item>)> {
        Vec::new()
    }
    /// (round 196) The scene's answers for `alias_conds`' packages (package -> its conditions hold), used in place of the host's own
    /// check until the next call (empty: none).
    fn decided(&mut self, _d: BTreeMap<u32, bool>) {}
    /// (round 196) For an actor `start` cannot run, whose first applicable package is a ForceGreet (a ForceGreet procedure in its
    /// template's tree): that package. The action then runs while the server's greet (forcegreet.rs, which reads a running scene's
    /// package actions) greets a player, and is done when the actor's greeting line ends. None: no such package.
    fn force_greet(&mut self, _actor: u32, _packages: &[u32]) -> Option<u32> {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageRun {
    Running,
    /// its package completed (or the actor is dead or disabled)
    Done,
    /// not on the scene's package any more (the host lost it): the scene starts it again
    Lost,
}

impl Env<'_, '_> {
    /// (mq-run round 196) The conditions of `packages` that read a quest alias, decided in the scene's quest on the story's model
    /// (`ScenePackages::alias_conds`), for `actor`: package -> they hold (an undecidable one is left to the host's own check).
    fn quest_conds(&mut self, actor: u32, packages: &[u32]) -> Option<BTreeMap<u32, bool>> {
        if !self.model.scene_quest_conds || self.quest == 0 {
            return None;
        }
        let conds = self.packages.as_mut()?.alias_conds(packages);
        if conds.is_empty() {
            return None;
        }
        let quest = self.quest;
        let env = ModelEnv::new(self.model);
        let mut rolls = Rolls { seed: 0x5eed_5ce7e, entity: actor, stream: stream::AI, tick: 0, n: 0 };
        let d = conds
            .iter()
            .filter_map(|(pkg, c)| {
                let sol = Solution { subject: actor, quest, package: *pkg, ..Default::default() };
                list_true(c, &sol, &env, &mut rolls).ok().map(|b| (*pkg, b))
            })
            .collect();
        Some(d)
    }

    /// (round 196) Hands `quest_conds`' answers to the host for the action's start; true when it did (cleared after).
    fn decide_conds(&mut self, i: usize, packages: &[u32]) -> bool {
        let actor = self.alias_ref(i);
        let Some(d) = (actor != 0).then(|| self.quest_conds(actor, packages)).flatten() else { return false };
        match self.packages.as_mut() {
            Some(h) => {
                h.decided(d);
                true
            }
            None => false,
        }
    }

    /// An away action's progress (`Away`): the walk's clock, a flight's step, the owner's report of its own engine's walk or seat.
    /// (mq-run round 425) The fragment of a scene action's package walked away from the sim (`Away`: a Travel, Patrol, SitTarget or
    /// Activate of an actor no region's sim runs), as the engine runs it on the actor's package Begin / End / Change and as the sim's own
    /// packages have it (simhost `take_package_events`, Story::package_event). Before, such a walk ran no fragment at all: MS13ArvelRunsScene
    /// 0003A1E4's MS13ArvelStopIgnoreCombat 000561B7 (Begin: Variable01 1, out of SpiderFaction; End: Aggression 3) left Arvel 00039655 a
    /// friendly puppet nobody could fight, so the Golden Claw on him never reached the party (batch-1207-1049 leg 03: MS13 held at 35, no
    /// `its fragment ran` line in the whole run). Only an action with one package: with several, which one the host chose is not kept
    /// here. Not a flight (flyers.rs tells its own) nor a hold's stand-in (`dest == actor`: no package of the server's ran).
    fn away_fragment(&mut self, i: usize, actor: u32, when: super::model::PackageWhen) {
        if actor == 0 || self.model.flying.contains_key(&actor) {
            return;
        }
        let pkg = match self.data.actions[i].kind {
            ActionKind::Package { ref packages } if packages.len() == 1 => packages[0],
            _ => return,
        };
        if self.model.run_package_fragment(self.vm, pkg, when, actor) {
            self.model.events.push(format!("scene {:08X}: {actor:08X}'s package {pkg:08X} {}: its fragment ran (a walk away from the sim)", self.form, when.name()));
        }
    }
    /// (r1158, SK_WALK_ARRIVES) A walk whose body is behind stands still (`Model::walk_waits`), so it ends when the body is there. Waited as long
    /// as the walk should last and `WALK_ALARM_SECS` more: said once, and the clock runs on.
    fn walk_waits_for_body(&mut self, i: usize) {
        let now = self.now;
        let Some(a) = self.away.get_mut(&i).filter(|a| self.model.walk_arrives && a.wait <= 0.0 && a.from.is_some() && a.dest != a.actor) else { return };
        let dt = if a.seen > 0.0 { (now - a.seen).max(0.0) } else { 0.0 };
        a.seen = now;
        let limit = a.done_at - a.started + super::model::WALK_ALARM_SECS;
        if a.held > limit {
            return;
        }
        let Some(lag) = self.model.walk_waits(a.actor, now >= a.done_at) else { return };
        // (its time over: it ends the moment the body is there, so the end stays just ahead of now)
        let by = if now >= a.done_at { now - a.done_at + 0.001 } else { dt };
        a.started += by;
        a.done_at += by;
        a.held += dt;
        if a.held > limit {
            self.model.walk_log.push(format!("story: scene {:08X}: WALK ALARM {:08X}'s walk to {:08X} has waited {:.0} s for its body, {lag:.0} units behind: it ends by its clock (SK_WALK_ARRIVES)", self.form, a.actor, a.dest, a.held));
        }
    }
    fn away_status(&mut self, i: usize) -> ActionStatus {
        // (round 146) an escort's walk waits for the party: its clock stands still while no player is within its wait distance
        if let Some(e) = self.away.get(&i).cloned().filter(|e| e.wait > 0.0 && self.now < e.done_at) {
            let near = self.escort_near(&e);
            let a = self.away.get_mut(&i).expect("the action's walk");
            a.waiting = !near;
            if !near {
                let dt = (self.now - a.ticked).max(0.0);
                a.started += dt;
                a.done_at += dt;
            }
            a.ticked = self.now;
        }
        self.walk_waits_for_body(i);
        let a = self.away[&i].clone();
        // (round 98) a scene flight: the server has the flyer along its route this frame
        self.model.fly_step(a.actor, self.now);
        if self.now < a.done_at {
            return ActionStatus::Running;
        }
        self.away.remove(&i);
        if a.held > 0.5 {
            // (r1158) what the rule added to the walk's own time
            self.model.walk_log.push(format!("story: scene {:08X}: {:08X}'s walk to {:08X} ended after {:.1} s, {:.1} s of them its clock stood still for its body (SK_WALK_ARRIVES)", self.form, a.actor, a.dest, a.done_at - a.started + a.held, a.held));
        }
        // (r1123, SK_TRAVEL_ENDS_IN_RADIUS) moved to another space mid-walk (a script's MoveTo; until its end the story has a walker where its
        // walk began): it stays there, its walk's end does not fetch it back. Leg 13's replay: MQ302 moved Tullius 000198BA to High Hrothgar
        // in the tick his walk at Solitude's map table (scene 000D5175) ended, and the council waited for him there
        if self.model.travel_ends_in_radius && a.from.is_some_and(|f| self.model.ref_place(a.actor).is_some_and(|p| p.0 != f.0)) {
            self.model.walk_ends.remove(&(a.actor, a.dest));
            self.model.events.push(format!("scene {:08X}: {:08X} was moved to another space on its walk to {:08X}: it stays there", self.form, a.actor, a.dest));
            return ActionStatus::Done;
        }
        if a.dest != a.actor {
            // (r1123) a walk restored from a save has no planned end yet
            if let Some(from) = a.from.filter(|_| !a.seat && a.route.is_empty() && !self.model.walk_ends.contains_key(&(a.actor, a.dest))) {
                self.model.plan_walk_end(a.actor, from, a.dest, a.radius);
            }
            self.model.arrive(a.actor, a.dest);
        }
        // (mq-run round 146) a SitTarget ended by the server's walk clock with no owner's seat: the server put the actor there, so the
        // seat's anim object goes down there (round 102's stand-in, which only covered an owner that never seated it). Leg 9
        // (batch-1130-1513): round 113 made MQ203RiverwoodScene's Esbern the server's, his MQ203EsbernToTable ended here, and nothing
        // sent AnimObjectUnequip: MQ203 48 never came and phase 14 held.
        // (r1028, SK_FURN_HEARS_SEATS) and there, not at the walk's start, the furniture hears it (host.rs `seat_arrives`)
        if a.seat && a.dest != a.actor && self.model.furn_hears_seats && super::host::seat_arrives(self.model, self.vm, a.actor, a.dest) {
            self.model.seat_log.push(format!("seat: {:08X} arrives in {:08X} (scene {:08X}'s walk): its OnActivate ran", a.actor, a.dest, self.form));
        }
        if a.seat && a.dest != a.actor && self.model.away_seat_anim {
            let n = super::host::seated(self.model, self.vm, a.actor);
            self.model.events.push(format!("scene {:08X}: {:08X} seated on {:08X} by the server's walk: {n} anim object events", self.form, a.actor, a.dest));
        }
        ActionStatus::Done
    }

    /// (round 146) Whether a player stands within an escort's wait distance of where its walk has the actor now (the straight line
    /// from the walk's start toward the destination at the walk's fraction; a destination in another space: its start).
    ///
    /// (mq-run round 248, `Model::escort_engine_wait`, SK_ESCORT_ENGINE_WAIT=0: the stand-in above) The engine's test, docs/re/AI.md
    /// 17.7 (BGSProcedureEscort 0x1404138B0, the wait test 0x140663D60): the escorter waits for a follower only when the follower is
    /// behind it (the follower's path to the destination is longer than the escorter's) and farther than the wait distance, plus
    /// fAIEscortHysteresisWidth (50) while the escorter is walking (so it stops beyond W + 50 and sets off again within W). A follower
    /// ahead of it never holds it. Co-op: every player is a follower and the nearest one decides (any player near or ahead: it walks);
    /// the path lengths are the straight lines to the destination, as the walk itself is.
    fn escort_near(&self, a: &Away) -> bool {
        let Some((space, at)) = escort_point(self.model, a, self.now) else { return true };
        if !self.model.escort_engine_wait {
            return self.model.party.iter().any(|&(s, p)| s == space && dist3(p, at) <= a.wait);
        }
        let reach = a.wait + if a.waiting { 0.0 } else { ESCORT_HYSTERESIS };
        // (mq-run round 250, `Model::escort_navmesh`) on a navmesh walk the path lengths are the navmesh's: the escorter's is what is
        // left of its path, a follower's its own path to the destination (none found: the straight line)
        if let (Some(left), Some(to)) = (path_left(a, self.now), self.model.ref_place(a.dest)) {
            // (r1123) a path cut at the walk's end: the escorter's way is still to the destination
            let left = left + self.model.walk_ends.get(&(a.actor, a.dest)).map_or(0.0, |w| w.back);
            return self.model.party.iter().any(|&(s, p)| {
                s == space && (dist3(p, at) <= reach || {
                    let lf = self.model.nav_walk((s, p), to).and_then(|w| w.last().map(|l| l.2)).or_else(|| (s == to.0).then(|| dist3(p, to.1)));
                    lf.is_some_and(|lf| lf < left)
                })
            });
        }
        let dest = self.model.ref_place(a.dest).filter(|&(s, _)| s == space).map(|(_, p)| p);
        self.model.party.iter().any(|&(s, p)| s == space && (dist3(p, at) <= reach || dest.is_some_and(|d| dist3(p, d) < dist3(at, d))))
    }

    fn alias_ref(&mut self, i: usize) -> u32 {
        let alias = self.data.actions[i].alias;
        if alias < 0 || self.quest == 0 {
            return 0;
        }
        self.model.fill_pub(self.quest, alias)
    }
}

impl Env<'_, '_> {
    /// A package action's start (`start_action`): the sim's run of it, else its rule away from the sim.
    /// (r1181, SK_DEAD_STAY) Action `i`'s actor is dead.
    fn dead_stays(&mut self, i: usize) -> bool {
        self.model.dead_stay && {
            let actor = self.alias_ref(i);
            self.model.dead_stays(actor)
        }
    }

    fn start_package(&mut self, i: usize, packages: &[u32]) -> bool {
        let actor = self.alias_ref(i);
        match self.packages.as_mut() {
            Some(h) if actor != 0 => {
                let (model, quest) = (&*self.model, self.quest);
                h.aliases(packages, &|a| Some(model.start_fill(quest, a)).filter(|&r| r != 0).and_then(|r| model.ref_place(r).map(|(s, p)| (r, s, p))));
                let in_sim = h.sim_space().is_none_or(|c| self.model.ref_place(actor).is_none_or(|(sp, _)| sp == c));
                if in_sim && h.start(actor, packages) {
                    return true;
                }
                // (mq-run round 196) a ForceGreet: the server's greet (forcegreet.rs) runs it; done when the actor's greeting line ends
                if let Some(pkg) = (self.model.scene_quest_conds && actor != PLAYER_REF).then(|| h.force_greet(actor, packages)).flatten() {
                    let seen = self.model.greet_ends(actor);
                    self.model.events.push(format!("scene {:08X}: {actor:08X} on its ForceGreet {pkg:08X}: runs until its greeting line ends (the server's greet)", self.form));
                    self.greeting.insert(i, (actor, pkg, seen));
                    return true;
                }
                // (not the player: a player's place is its game's pose, never the scene's; not a flyer: flying patrols are not
                // ported, docs/re/AI.md 17.4 -- Alduin's MQ101 tower patrol keeps `hold`'s stand-in)
                let flies = self.model.traits(self.model.base_of(actor)).and_then(|n| sk_sim::races::Races::installed().races.get(&n.race).map(|r| r.edid.contains("Dragon"))).unwrap_or(false);
                if let Some((pkg, targets, speed)) = flies.then(|| h.fly(actor, packages)).flatten().filter(|_| self.model.flight_on) {
                    if let Some((space, p0)) = self.model.ref_place(actor) {
                        let quest = self.quest;
                        let mut path = vec![p0];
                        for (kind, v) in targets {
                            let r = if kind == 4 { self.model.start_fill(quest, v as i32) } else { v };
                            if let Some((s, p)) = (r != 0 && r != actor).then(|| self.model.ref_place(r)).flatten().filter(|&(s, _)| s == space) {
                                let _ = s;
                                path.push(p);
                            }
                        }
                        if path.len() > 1 && speed > 0.0 {
                            let secs = crate::model::path_len(&path) / speed;
                            let f = self.model.flying.entry(actor).or_default();
                            (f.state, f.scene, f.space, f.t0, f.speed) = (2, true, space, self.now, speed);
                            f.path = path.clone();
                            self.model.events.push(format!("scene {:08X}: {actor:08X} flies its {pkg:08X} on the server: {} point(s), {secs:.1} s", self.form, path.len()));
                            self.away.insert(i, Away { actor, dest: actor, done_at: self.now + secs, from: None, started: self.now, seat: false, radius: 0.0, activate: 0, wait: 0.0, ticked: 0.0, waiting: false, route: Vec::new(), path: Vec::new(), held: 0.0, seen: 0.0 });
                            return true;
                        }
                    }
                }
                let walker = actor != PLAYER_REF && !flies;
                if let Some((pkg, start, radius)) = walker.then(|| h.patrol(actor, packages)).flatten() {
                    // the route: the start, its linked reference (default keyword), and so on until a link is missing or a
                    // node repeats (added once more, then the route ends: sk-sim patrol.rs `build`, non-repeatable)
                    let route = sk_sim::ai::patrol::build(start, &|r| self.model.world.refs.get(&r).and_then(|x| x.links.iter().find(|&&(kw, _)| kw == 0)).map(|&(_, t)| t).filter(|&t| t != 0), false);
                    let begin = self.model.ref_place(actor);
                    let mut at = begin;
                    let mut d = 0.0f32;
                    let mut legs = Vec::new();
                    for &n in &route.nodes {
                        let (Some(from), Some(to)) = (at, self.model.ref_place(n)) else { break };
                        let way = if self.model.walk_arrives { self.model.travel_way(from, to).and_then(|w| w.last().map(|l| l.2)) } else { None };
                        d += way.or_else(|| self.model.walk_length(from, to)).unwrap_or(0.0);
                        legs.push((n, to.1, d));
                        at = Some(to);
                    }
                    // (round 194) the route as a walk the story's puppets follow (one space only: a door on the way keeps the
                    // old rule) and the story's trigger boxes see; a walk cut short is left on its leg
                    let one_space = begin.is_some_and(|b| legs.iter().all(|&(n, _, _)| self.model.ref_place(n).is_some_and(|p| p.0 == b.0)));
                    let (walk_from, legs) = if one_space && d > 0.0 { (begin, legs) } else { (None, Vec::new()) };
                    let last = route.nodes.last().copied().unwrap_or(start);
                    let secs = (d - radius).max(0.0) / h.pace(pkg).max(1.0);
                    // (cut short, a route is left where it began: `partway` is a straight line, a route is not)
                    self.away.insert(i, Away { actor, dest: last, done_at: self.now + secs, from: walk_from, started: self.now, seat: false, radius, activate: 0, wait: 0.0, ticked: 0.0, waiting: false, route: legs, path: Vec::new(), held: 0.0, seen: 0.0 });
                    return true;
                }
                // (round 128) an Activate on one placed reference: the walk there, then the actor's activation of it
                // (round 237) or on one of the scene's quest's aliases: its fill (`start_fill`), SK_SCENE_ACTIVATE_ALIAS
                let mut act = (walker && self.model.scene_activate).then(|| h.activate(actor, packages)).flatten();
                if act.is_none() && walker && self.model.scene_activate && self.model.scene_activate_alias {
                    if let Some((pkg, alias)) = h.activate_alias(actor, packages) {
                        let fill = self.model.start_fill(self.quest, alias as i32);
                        self.model.events.push(format!("scene {:08X}: {actor:08X}'s Activate {pkg:08X} targets alias {alias} of {:08X}: {}", self.form, self.quest,
                            if fill == 0 { "no fill: held".to_string() } else { format!("its fill {fill:08X}") }));
                        act = (fill != 0).then_some((pkg, fill));
                    }
                }
                if let Some((pkg, target)) = act {
                    // (an actor the story has nowhere: an alias the export gives no fill, the model's stand-in (MQ301's gatekeeper,
                    // alias 8, FD000000), or a target in another space with no known walk: `hold`'s time, then the activation)
                    let walk = match (self.model.ref_place(actor), self.model.ref_place(target)) {
                        (Some(from), Some(to)) => self.model.walk_length(from, to),
                        _ => None,
                    };
                    let secs = match walk {
                        Some(d) => (d - ACTIVATE_REACH).max(0.0) / h.pace(pkg).max(1.0),
                        None => h.hold(actor, packages).unwrap_or(0.0).max(0.0),
                    };
                    self.model.events.push(format!("scene {:08X}: {actor:08X} on its Activate {pkg:08X}: walks to {target:08X} ({}, {secs:.1} s), then activates it", self.form, walk.map_or("no walk known: held".into(), |d| format!("{d:.0} units"))));
                    self.away.insert(i, Away { actor, dest: actor, done_at: self.now + secs, from: None, started: self.now, seat: false, radius: 0.0, activate: target, wait: 0.0, ticked: 0.0, waiting: false, route: Vec::new(), path: Vec::new(), held: 0.0, seen: 0.0 });
                    return true;
                }
                // (round 146) an Escort: the walk to its destination, waiting for the party (`Away::wait`)
                if let Some((pkg, dest, radius, wait)) = (walker && self.model.scene_escort).then(|| h.escort(actor, packages)).flatten() {
                    if let (Some(from), Some(to)) = (self.model.ref_place(actor), self.model.ref_place(dest)) {
                        if let Some(line) = self.model.walk_length(from, to) {
                            // (mq-run round 250) the walk the engine paths: the navmesh's (`Model::nav_walk`); none found: the straight line
                            let path = self.model.nav_walk(from, to).filter(|p| p.len() > 1).unwrap_or_default();
                            if path.is_empty() && self.model.escort_navmesh {
                                self.model.events.push(format!("scene {:08X}: {actor:08X}'s escort {pkg:08X} to {dest:08X}: no navmesh path ({}): the straight line", self.form,
                                    if self.model.nav_path.is_none() { "no navmesh loaded" } else { "no route on the navmesh" }));
                            }
                            let d = path.last().map_or(line, |l| l.2);
                            let secs = (d - radius).max(0.0) / h.pace(pkg).max(1.0);
                            // (r1123, SK_TRAVEL_ENDS_IN_RADIUS) the path ends where the walk does
                            self.model.plan_walk_end(actor, from, dest, radius);
                            let mut path = path;
                            if let (Some(w), true) = (self.model.walk_ends.get(&(actor, dest)), path.len() > 1) {
                                let stop = (d - w.back).max(0.0);
                                path.retain(|p| p.2 < stop);
                                path.push((w.end.0, w.end.1, stop));
                                if path.len() < 2 {
                                    path.insert(0, (from.0, from.1, 0.0));
                                }
                            }
                            self.model.events.push(format!("scene {:08X}: {actor:08X} escorts the party on {pkg:08X} to {dest:08X} ({d:.0} units{}, {secs:.1} s walking; waits while no player is within {wait:.0})", self.form,
                                if path.is_empty() { String::new() } else { format!(" on the navmesh, {} points; the straight line {line:.0}", path.len()) }));
                            self.away.insert(i, Away { actor, dest, done_at: self.now + secs, from: Some(from), started: self.now, seat: false, radius, activate: 0, wait: wait.max(1.0), ticked: self.now, waiting: false, route: Vec::new(), path, held: 0.0, seen: 0.0 });
                            return true;
                        }
                    }
                }
                let Some((pkg, dest, radius)) = h.travel(actor, packages) else {
                    // (r1125, SK_SCENE_REPEAT_RUNS, batch-1229-1059/38d6ce33 leg 00) a package whose tree repeats never completes: the action
                    // runs until its phases are over (or its scene stops), not `hold`'s 6 s. Alduin's 000D7D77 in Helgen's tower scene
                    // 000D0594 (action 114, phases 17-20: hover and shout by the hole) ended 6 s into it, his alias package sat him
                    // back in the hole 0006CF54, and nobody after the first could jump to the inn. Only where conditions end the
                    // action's last phase: a phase with none waits for its actions and would never end (the 6 s stay there)
                    let ends = self.data.phases.get(self.data.actions[i].end_phase as usize).is_some_and(|p| p.has_completion);
                    let runs_on = if ends && self.model.scene_repeat_runs { h.repeats(actor, packages) } else { None };
                    let secs = match runs_on {
                        Some(pkg) => {
                            self.model.events.push(format!("scene {:08X}: {actor:08X} on its package {pkg:08X}, whose tree repeats: it runs until the scene leaves phase {} (SK_SCENE_REPEAT_RUNS)", self.form, self.data.actions[i].end_phase));
                            f32::INFINITY
                        }
                        None => match h.hold(actor, packages) {
                            Some(secs) => secs,
                            None => return false,
                        },
                    };
                    self.away.insert(i, Away { actor, dest: actor, done_at: self.now + secs.max(0.0), from: None, started: self.now, seat: false, radius: 0.0, activate: 0, wait: 0.0, ticked: 0.0, waiting: false, route: Vec::new(), path: Vec::new(), held: 0.0, seen: 0.0 });
                    return true;
                };
                // (r1028, SK_SCENE_WALK_ON) the walk this one replaces ends after this start in the same pass (`end_action`: the actions go
                // by their order): the actor is as far along as that walk has it NOW (MQ101Scene4: the first prisoner's walk to the block
                // began again where his walk to Marker6 had begun)
                if self.model.scene_walk_on {
                    let under_way = self.away.iter().filter(|(&k, a)| k != i && a.actor == actor && a.dest != a.actor).find_map(|(_, a)| a.leg(self.now));
                    if let Some((at, d, f)) = under_way {
                        self.model.cut_on_way(actor, at, d, f);
                    }
                }
                let (Some(from), Some(to)) = (self.model.ref_place(actor), self.model.ref_place(dest)) else { return false };
                // (another space: through the load doors; none known: the action ends, as one with no package that applies)
                let Some(d) = self.model.walk_length(from, to) else { return false };
                let mut secs = (d - radius).max(0.0) / h.pace(pkg).max(1.0);
                let seat = h.sits(pkg);
                self.model.plan_walk_end(actor, from, dest, if seat { 0.0 } else { radius }); // (r1123, SK_TRAVEL_ENDS_IN_RADIUS)
                if self.model.seat_heard.get(&actor).is_some_and(|&s| s != dest) {
                    self.model.seat_heard.remove(&actor); // (r1028) it walks off: sitting there again is a new arrival
                }
                // (r1158, SK_WALK_ARRIVES) as long as the body's way to where the walk ends (`walk_to`: short of `dest` already, or `dest` itself)
                if self.model.walk_arrives && secs > 0.0 {
                    let planned = self.model.walk_ends.contains_key(&(actor, dest));
                    let end = self.model.walk_to(actor, dest).unwrap_or(to);
                    if let Some(len) = self.model.travel_way(from, end).and_then(|w| w.last().map(|l| l.2)) {
                        let on_way = (len - if planned || seat { 0.0 } else { radius }).max(0.0) / h.pace(pkg).max(1.0);
                        if (on_way - secs).abs() > 1.0 {
                            self.model.walk_log.push(format!("story: scene {:08X}: {actor:08X}'s Travel {pkg:08X} to {dest:08X}: {len:.0} units on its way, {d:.0} on the line: {on_way:.1} s, not {secs:.1} (SK_WALK_ARRIVES)", self.form));
                        }
                        secs = on_way;
                    }
                }
                self.away.insert(i, Away { actor, dest, done_at: self.now + secs, from: Some(from), started: self.now, seat, radius, activate: 0, wait: 0.0, ticked: 0.0, waiting: false, route: Vec::new(), path: Vec::new(), held: 0.0, seen: 0.0 });
                true
            }
            _ => true, // (no host runner: the action runs until its phase ends)
        }
    }
}

impl Env<'_, '_> {
    /// (r669) A phase's end conditions hold for the party (the player read as any member): whether the phase ends now. The story's
    /// player is the party, and a phase that waits on where the player is moves the story on for everybody (MQ303FarengarOdahviingScene
    /// 000E89C0 phase 1: GetInWorldspace(the Great Porch) on the player, then MQ303 15): so the list is read again for each member alone
    /// (the party as that one member, the player's set cell and location that member's), and while it holds for some and not for
    /// every one the phase waits for the others, `scene_party_wait_s` at most (the party gate's patience), and says who is awaited
    /// (`party_waits`, told to every game as the party gate's `gate` line: main.rs). A list that holds for every member, or for none
    /// alone (it does not hang on one member's place: a list on two members' places together), ends at once, as before.
    /// A party of one, or SK_COND_PARTY_PLACE=0 / SK_SCENE_PARTY_WAIT_S=0: ends at once (the old answer).
    fn party_wait(&mut self, ph: i32, items: &[Item]) -> bool {
        let key = (self.form, ph);
        let patience = self.model.party_wait_s;
        if !self.model.party_place || patience <= 0.0 || self.model.party.len() < 2 {
            self.model.party_waits.remove(&key);
            return true;
        }
        let members = self.model.party.clone();
        let ids: Vec<u32> = (0..members.len()).map(|i| self.model.party_ids.get(i).copied().unwrap_or(i as u32 + 1)).collect();
        let saved = (self.model.ref_cell.get(&PLAYER_REF).copied(), self.model.player_location);
        let (mut there, mut awaited, mut place) = (Vec::new(), Vec::new(), None);
        for (i, &(sp, p)) in members.iter().enumerate() {
            self.model.party = vec![(sp, p)];
            if let Some(c) = self.model.cell_at(sp, p).or(Some(sp)) {
                self.model.ref_cell.insert(PLAYER_REF, c);
            }
            self.model.player_location = Some(super::host::location_at(self.model, sp, p));
            let env = ModelEnv::new(self.model);
            let sol = Solution { subject: PLAYER_REF, target: 0, quest: self.quest, package: 0 };
            let mut rolls = Rolls { seed: 0x5CE7E, entity: self.form, stream: stream::AI, tick: 0, n: 0 };
            let alone = list_true(items, &sol, &env, &mut rolls).unwrap_or(false);
            drop(env);
            if alone {
                there.push(ids[i]);
                place.get_or_insert((sp, p));
            } else {
                awaited.push(ids[i]);
            }
        }
        self.model.party = members;
        match saved.0 {
            Some(c) => self.model.ref_cell.insert(PLAYER_REF, c),
            None => self.model.ref_cell.remove(&PLAYER_REF),
        };
        self.model.player_location = saved.1;
        let form = self.form;
        let list = |v: &[u32]| v.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
        // (bench act1-sims, SK_SCENE_WAIT_AT_PLACE; a STAND-IN: model.rs `scene_wait_at_place_on`) a member who stands within the told
        // reach of the wait's place is there: the place his game was told (a wait under way: its own; a new one: the first member's
        // for whom the conditions hold)
        let mut at_place = Vec::new();
        if self.model.party_wait_at_place {
            let told = self.model.party_waits.get(&key).filter(|w| !w.expired).map(|w| w.place).or(place);
            if let Some((sp, c)) = told {
                let members = &self.model.party;
                let near = |id: &u32| {
                    ids.iter().position(|x| x == id).is_some_and(|i| {
                        let (s, p) = members[i];
                        s == sp && ((p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2) + (p[2] - c[2]).powi(2)).sqrt() <= super::model::SCENE_WAIT_PLACE_REACH
                    })
                };
                at_place = awaited.iter().copied().filter(|id| near(id)).collect();
                if !at_place.is_empty() {
                    awaited.retain(|id| !at_place.contains(id));
                    there.extend(at_place.iter().copied());
                    there.sort_unstable();
                }
            }
        }
        // (r761, SK_SCENE_WAIT_REACH) an awaited member past a one-way drop (in the place's space, more than SCENE_WAIT_DROP below it, no
        // walking way to it on the server's navmesh: `Model::past_drop`) cannot come: not awaited
        let (mut beyond, mut beyond_ids) = (Vec::new(), Vec::new());
        if let Some(pl) = place.filter(|_| self.model.party_wait_reach) {
            let members = &self.model.party;
            awaited.retain(|id| {
                let past = ids.iter().position(|x| x == id).and_then(|i| self.model.past_drop(members[i], pl));
                let keep = past.is_none();
                if let Some(why) = past {
                    beyond.push(format!("#{id} {why}"));
                    beyond_ids.push(*id);
                }
                keep
            });
        }
        let past = if beyond.is_empty() { String::new() } else { format!("; not awaited, past a one-way drop: {} (SK_SCENE_WAIT_REACH)", beyond.join("; ")) };
        let near = if at_place.is_empty() { String::new() } else { format!("; at the wait's place, within {:.0} of it: {} (SK_SCENE_WAIT_AT_PLACE)", super::model::SCENE_WAIT_PLACE_REACH, list(&at_place)) };
        let Some(place) = place.filter(|_| !awaited.is_empty()) else {
            // every member there (or the list hangs on no one member's place): the phase ends
            if let Some(mut w) = self.model.party_waits.remove(&key) {
                if !w.expired {
                    let who = if past.is_empty() { "every member is there" } else { "every member who can come is there" };
                    self.model.scene_refusal_lines.push(format!("scene {form:08X}: phase {ph} party wait over: {who} ({:.0} s){past}{near}", self.now as f64 - w.since));
                    // (r761) ended with members past a drop: its end names them awaited, not come (story.rs `party_wait_notices`)
                    let why = if beyond_ids.is_empty() { "there" } else { "beyond" };
                    if !beyond_ids.is_empty() {
                        (w.there, w.awaited) = (there.clone(), beyond_ids.clone());
                    }
                    self.model.party_waits_ended.push((form, ph, w, why));
                }
            } else if !past.is_empty() || !near.is_empty() {
                let held: Vec<u32> = there.iter().copied().filter(|i| !at_place.contains(i)).collect();
                self.model.scene_refusal_lines.push(format!("scene {form:08X}: phase {ph} does not wait for the party: its end conditions hold for {}{past}{near}", list(&held)));
            }
            return true;
        };
        let now = self.now as f64;
        match self.model.party_waits.get_mut(&key) {
            None => {
                self.model.scene_refusal_lines.push(format!(
                    "scene {form:08X}: phase {ph} waits for the party: its end conditions hold for {} and not for {} (awaited; {patience:.0} s at most){past}",
                    list(&there),
                    list(&awaited)
                ));
                self.model.party_waits.insert(key, super::model::PartyWait { since: now, there, awaited, place, expired: false, told: f64::MIN, changed: true });
                false
            }
            Some(w) if w.expired => true,
            Some(w) => {
                if w.awaited != awaited {
                    self.model.scene_refusal_lines.push(format!("scene {form:08X}: phase {ph} party wait: there {}, awaited {}{past}", list(&there), list(&awaited)));
                    (w.there, w.awaited, w.place, w.changed) = (there, awaited, place, true);
                }
                if now - w.since < patience {
                    return false;
                }
                w.expired = true;
                let w = w.clone();
                self.model.scene_refusal_lines.push(format!("scene {form:08X}: phase {ph} party wait over: {patience:.0} s passed, the phase ends without {}", list(&w.awaited)));
                self.model.party_waits_ended.push((form, ph, w, "bound"));
                true
            }
        }
    }
}

impl SceneEnv for Env<'_, '_> {
    fn quest_running(&self) -> bool {
        self.model.quests.get(&self.quest).is_some_and(|q| q.running)
    }
    fn actors_ready(&self) -> bool {
        // (the model fills an alias lazily, with a stand-in where nothing fills it; round 219: an actor another playing scene holds
        // keeps the scene from beginning, `Scenes::start_test`)
        self.actors_free
    }
    fn note_actions(&mut self, data: &SceneData, run: &[ActionRun]) {
        for (a, r) in data.actions.iter().zip(run) {
            if a.id >= 0 {
                self.model.scene_actions.insert((self.form, a.id as u32), r.done);
            }
        }
    }
    fn conditions(&mut self, c: Cond) -> bool {
        let Some(items) = self.conds.get(&c) else { return true };
        // GetVMQuestVariable (629) / GetVMScriptVariable (630) read the scripts' variables as the VM has them now (vm.rs
        // `conditional_var`, the engine's 0x1402E7700). The model's copy was refreshed only for a quest's own scripts at its SetStage,
        // so a reference's never moved: MQ106IntroScene phase 6's defaultOnEnter `::bAllTargetsInTrigger_var` on 000B3A3F read 0
        // with Delphine and the players in the room (mq-run round 55, leg 6). A variable no Conditional script has keeps the model's
        // value (default2stateactivator's isOpen is the server's act2 fact: story.rs `set_two_state`).
        for it in items.iter().filter(|it| it.func == 629 || it.func == 630) {
            let name = it.text.as_str().to_ascii_lowercase();
            if let Some(v) = self.vm.conditional_var(it.p1, &name) {
                self.model.quest_vars.insert((it.p1, name), v);
            }
        }
        let env = ModelEnv::new(self.model);
        let sol = Solution { subject: PLAYER_REF, target: 0, quest: self.quest, package: 0 };
        let mut rolls = Rolls { seed: 0x5CE7E, entity: self.form, stream: stream::AI, tick: 0, n: 0 };
        // an unsupported function is a refusal, not a guess: the condition list is false
        let refused = match list_true(items, &sol, &env, &mut rolls) {
            Ok(true) if matches!(c, Cond::PhaseEnd(_)) => {
                drop(env);
                let Cond::PhaseEnd(ph) = c else { unreachable!() };
                let items = items.clone();
                return self.party_wait(ph as i32, &items);
            }
            Ok(false) if matches!(c, Cond::PhaseEnd(_)) => {
                // (r669) nobody there any more: a party wait begun is over (its patience starts again when one is)
                drop(env);
                let Cond::PhaseEnd(ph) = c else { unreachable!() };
                if let Some(w) = self.model.party_waits.remove(&(self.form, ph as i32)) {
                    if !w.expired {
                        self.model.scene_refusal_lines.push(format!("scene {:08X}: phase {ph} party wait over: nobody is there now", self.form));
                        self.model.party_waits_ended.push((self.form, ph as i32, w, "gone"));
                    }
                }
                return false;
            }
            Ok(v) => return v,
            Err(_) => {
                // (round 418) said once per list, with every function of it the server could not answer here (not in the rules'
                // table, or its data not known to the story: a player fact no game's report reaches a scene with)
                let mut funcs: Vec<u16> = Vec::new();
                for it in items.iter() {
                    let mut r = Rolls { seed: 0x5CE7E, entity: self.form, stream: stream::AI, tick: 0, n: 0 };
                    if let Err(u) = sk_sim::ai::conditions::item_true(it, &sol, &env, &mut r) {
                        if !funcs.contains(&u.func) {
                            funcs.push(u.func);
                        }
                    }
                }
                funcs
            }
        };
        drop(env);
        if self.model.scene_refusals_said.insert((self.form, c)) {
            let list = match c {
                Cond::Scene => "the scene's conditions".to_string(),
                Cond::PhaseStart(p) => format!("phase {p} start conditions"),
                Cond::PhaseEnd(p) => format!("phase {p} end conditions"),
            };
            for f in refused {
                let name = sk_sim::ai::conditions::function_name(f).unwrap_or("?");
                self.model.scene_refusal_lines.push(format!("scene {:08X}: {list} refused: condition function {f} ({name}) is not served here; the list is false", self.form));
            }
        }
        false
    }
    fn fragment(&mut self, f: Fragment) {
        let key = match f {
            Fragment::Begin => (Fragment::Begin, -1),
            Fragment::End => (Fragment::End, -1),
            Fragment::Phase(p, e) => (Fragment::Phase(p, e), p as i32),
        };
        if let Some((script, function)) = self.frags.get(&key).cloned() {
            if self.played_to.is_some_and(|to| frag_pos(f) <= to) {
                // (r779) the restore played the scene again from its start and the save had this fragment run: its effects are the saves'
                // and the ledger's already (a lock it set was released by a stage now done, whose SetStage does nothing again)
                let at = match f {
                    Fragment::Begin => "its begin".to_string(),
                    Fragment::End => "its end".to_string(),
                    Fragment::Phase(p, end) => format!("phase {p}'s {}", if end { "end" } else { "start" }),
                };
                self.model.scene_refusal_lines.push(format!("scene {:08X}: {at} fragment ({script}.{function}) not run again: played before the save (r779)", self.form));
            } else {
                self.vm.call(self.model, Handle::form(self.form), &script, &function, Vec::new());
            }
        }
        self.done.push(f);
    }
    fn actor_busy(&self, _: usize) -> bool {
        false
    }
    fn start_action(&mut self, i: usize) -> bool {
        // (mq-run round 186) an action whose actor's alias is empty (an Optional / No Fill Type alias nothing filled,
        // `Model::empty_when_unfilled`): no actor to put on the package or to say the line, so it ends at once, as the engine's
        // does for an actor that cannot (empty aliases never block a scene, docs/re/AI.md 0x14035A2F0). MQ302's council scene
        // 000D9519 phase 1 has a package action for alias 22 "Balgruuf" (FNAM 0xA4B, no fill: filled by no script in the game).
        let alias = self.data.actions[i].alias;
        if !matches!(self.data.actions[i].kind, ActionKind::Timer { .. })
            && alias >= 0
            && self.quest != 0
            && self.model.empty_when_unfilled(self.quest, alias)
            && self.alias_ref(i) == 0
        {
            return false;
        }
        match self.data.actions[i].kind {
            ActionKind::Dialogue { topic, .. } if topic != 0 => {
                let Some(d) = self.dialogue else { return false };
                let speaker = self.alias_ref(i);
                let env = ModelEnv::new(self.model);
                *self.rolls += 1;
                let mut rolls = Rolls { seed: 0x5CE7E, entity: self.form, stream: stream::AI, tick: *self.rolls as u64, n: 0 };
                let Ok(Some(info)) = dialogue::pick_info(d, topic, speaker, PLAYER_REF, &env, self.said, &mut rolls) else { return false };
                drop(env);
                self.model.run_topic_info(self.vm, info, speaker, false);
                // said when the engine's speech time has run (0x1405F1980), in the speaker's own voice type; no export: at once
                let secs = if self.line_secs.is_empty() { 0.0 } else { self.line_secs.secs(info, self.model.voice_of(speaker)) };
                self.saying.insert(i, (info, self.now + secs));
                true
            }
            ActionKind::Dialogue { .. } => false,
            ActionKind::Package { ref packages } => {
                if self.dead_stays(i) {
                    return false; // (r1181, SK_DEAD_STAY) the engine's update ends a dead actor's package action (docs/re/AI.md 16)
                }
                // (mq-run round 196) the conditions that read a quest alias, decided in the scene's quest for this start
                let packages = packages.clone();
                let decided = self.decide_conds(i, &packages);
                let started = self.start_package(i, &packages);
                // (mq-run round 425) a walk away from the sim begins its package: the Begin fragment (`away_fragment`)
                if let Some(actor) = self.away.get(&i).filter(|a| started && a.dest != a.actor).map(|a| a.actor) {
                    self.away_fragment(i, actor, super::model::PackageWhen::Begin);
                }
                if decided {
                    if let Some(h) = self.packages.as_mut() {
                        h.decided(BTreeMap::new());
                    }
                }
                started
            }
            _ => true,
        }
    }
    fn action_status(&mut self, i: usize) -> ActionStatus {
        match self.data.actions[i].kind {
            ActionKind::Dialogue { .. } => {
                // said when its time has run; its End fragment goes out then
                if let Some(&(info, done_at)) = self.saying.get(&i) {
                    if self.now < done_at {
                        return ActionStatus::Running;
                    }
                    self.saying.remove(&i);
                    let speaker = self.alias_ref(i);
                    self.model.run_topic_info(self.vm, info, speaker, true);
                }
                ActionStatus::Done
            }
            ActionKind::Package { .. } if self.greeting.contains_key(&i) => {
                // (mq-run round 196) the greeting's line ended, or its package's conditions no longer hold (the engine drops it)
                let (actor, pkg, seen) = self.greeting[&i];
                // (round 203: or the server's conversation with it ended, `talk_ends`: a line report naming speaker 0 counts no line)
                let said = self.model.greet_ends(actor) > seen; // (round 294: `greet_ends`, a conversation with a line picked)
                let holds = self.quest_conds(actor, &[pkg]).and_then(|d| d.get(&pkg).copied()).unwrap_or(true);
                if said || !holds {
                    self.greeting.remove(&i);
                    self.model.events.push(format!("scene {:08X}: {actor:08X}'s ForceGreet {pkg:08X} done ({})", self.form, if said { "its greeting line ended" } else { "its conditions no longer hold" }));
                    ActionStatus::Done
                } else {
                    ActionStatus::Running
                }
            }
            ActionKind::Package { .. } if self.away.contains_key(&i) => {
                if self.model.dead_stays(self.away[&i].actor) {
                    self.end_action(i); // (r1181, SK_DEAD_STAY) it died on the way: it stays there, and the action is over
                    return ActionStatus::Done;
                }
                // (round 128) an Activate package's walk done: the actor activates its target (OnActivate(actor) on its scripts)
                let (actor, target) = (self.away[&i].actor, self.away[&i].activate);
                let walk = self.away[&i].dest != actor;
                let st = self.away_status(i);
                if st == ActionStatus::Done && walk {
                    self.away_fragment(i, actor, super::model::PackageWhen::End); // (round 425) the package completed: its End fragment
                }
                if st == ActionStatus::Done && target != 0 {
                    super::host::activate_ref(self.model, self.vm, target, actor);
                    self.model.events.push(format!("scene {:08X}: {actor:08X} activated {target:08X} (its Activate package, the server's stand-in)", self.form));
                }
                st
            }
            ActionKind::Package { ref packages } => {
                let actor = self.alias_ref(i);
                match self.packages.as_mut() {
                    Some(h) if actor != 0 => {
                        // (mq-run round 67) the quest's fills read again while the action runs: a Travel to a reference alias whose
                        // reference was elsewhere at the start, or has moved, is resolved again by the host (simhost `retravel`)
                        let (model, quest) = (&*self.model, self.quest);
                        h.aliases(packages, &|a| Some(model.start_fill(quest, a)).filter(|&r| r != 0).and_then(|r| model.ref_place(r).map(|(s, p)| (r, s, p))));
                        match h.status(actor) {
                            PackageRun::Running => ActionStatus::Running,
                            PackageRun::Done => ActionStatus::Done,
                            PackageRun::Lost => ActionStatus::Restart,
                        }
                    }
                    // a package completes in the host's brain; without one it runs until the phase ends
                    _ => ActionStatus::Running,
                }
            }
            _ => ActionStatus::Running,
        }
    }
    fn end_action(&mut self, i: usize) {
        self.saying.remove(&i);
        if self.greeting.remove(&i).is_some() {
            return; // (round 196) the server's greet ran it: nothing the host holds
        }
        if let Some(a) = self.away.remove(&i) {
            // (round 98) a flight cut short: the flyer stays aloft where it got to (flyers.rs `Aloft` takes it from there)
            if let Some(f) = self.model.flying.get_mut(&a.actor) {
                f.scene = false;
            }
            // left its phase (or its scene stopped) on the way: the engine drops the package action and re-evaluates the actor's
            // package where it stands (docs/re/AI.md 16's package action, 4.4's triggers), so it is as far along as its walk had got;
            // its alias's own packages take it from there (simhost `alias_walks`). Before: dropped where the walk began (mq-run round 37:
            // FortGuard1 left at his placed spot by scene 0004679B's stop, and MQ101Scene4's patrol then took him 47 s).
            // (r1181: one that died on it is where it fell)
            if let (Some((from, dest, f)), true) = (a.leg(self.now), a.dest != a.actor && !(self.model.dead_stays(a.actor) && self.model.fell.contains(&a.actor))) {
                self.model.cut_on_way(a.actor, from, dest, f);
            }
            // (r1123; not the plan of a walk to the same place that has replaced this one already)
            if self.model.walk_ends.get(&(a.actor, a.dest)).is_some_and(|w| Some(w.from) == a.from) {
                self.model.walk_ends.remove(&(a.actor, a.dest));
            }
            if a.dest != a.actor {
                self.away_fragment(i, a.actor, super::model::PackageWhen::Change); // (round 425) left before it completed: Change
            }
            return;
        }
        if matches!(self.data.actions[i].kind, ActionKind::Package { .. }) {
            let actor = self.alias_ref(i);
            if let (Some(h), true) = (self.packages.as_mut(), actor != 0) {
                h.end(actor);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCENE: &str = "S 00000100 TestScene quest=00000002 flags=4\n\
SP 00000100 0 -\n\
SP 00000100 1 -\n\
SPS 00000100 1 00000000000000003a000000020000000500000000000000000000000000ffffffff\n\
SA 00000100 0 timer alias=-1 phases=0-0 flags=0 topic=- seconds=1 packages=-\n";

    fn frames(sc: &mut Scenes, m: &mut Model, vm: &mut Vm, n: usize) {
        for _ in 0..n {
            sc.update(m, vm, 1.0 / 54.0);
        }
    }

    /// mq-run round 56, leg 4 (bfe45c7b batch-1127-0029): WIDragonKilledScene 00050CE6's end fragment calls Start on itself (the vanilla
    /// loop while WIDragonKilled runs); after its OnUpdate stopped the quest the server started it 10634 times, each ending at once. A
    /// Scene.Start whose quest is not running starts nothing (old code: started, and stopped in phase -1 the next frame).
    #[test]
    fn a_scene_whose_quest_is_not_running_is_not_started_by_a_script() {
        let mut m = Model::default();
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(SCENE.to_string()), None);
        for _ in 0..20 {
            assert!(sc.command("Scene.Start", 0x100, &mut m, &mut vm), "a scene command");
            frames(&mut sc, &mut m, &mut vm, 2);
        }
        let starts = sc.take_trace().iter().filter(|l| l.ends_with(": started")).count();
        assert_eq!(starts, 0, "its quest is not running: no start");
        m.quests.entry(2).or_default().running = true;
        assert!(sc.command("Scene.Start", 0x100, &mut m, &mut vm));
        assert!(sc.is_playing(0x100), "its quest running: it starts");
    }

    #[test]
    fn a_scene_plays_its_timer_and_stops_when_its_phases_are_done() {
        let mut m = Model::default();
        m.quests.entry(2).or_default().running = true;
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(SCENE.to_string()), None);
        assert!(sc.start(0x100));
        assert!(sc.is_playing(0x100));
        frames(&mut sc, &mut m, &mut vm, 40);
        assert!(sc.is_playing(0x100), "the timer (1 s = 54 frames) has not run out");
        frames(&mut sc, &mut m, &mut vm, 60);
        assert!(!sc.is_playing(0x100), "phase 1's start condition (GetStage >= 5) fails: skipped, and the scene ends");
        assert!(!sc.start(0x999), "a scene the export does not have does not start");
    }

    /// (round 418) MQ105BorriTeachScene 0002F7AF phase 6's start list as scenes.txt has it ("If not good weather, Arngeir clears it"):
    /// IsPleasant == 0 AND (GetLineOfSight(player) == 0 OR GetDistance(player) >= 1500), the last two run on alias 33 (Arngeir).
    /// GetLineOfSight (27) is not served and the scene's env has no sky, so the list is refused (false) and the phase skipped; before
    /// this round nothing said why. The refusal is said once per list and function, however many frames ask; a list the server
    /// serves says nothing.
    const REFUSED_START: &str = "S 00000100 TestScene quest=00000002 flags=4\n\
SP 00000100 0 -\n\
SPE 00000100 0 00000000000080403a000000020000000000000000000000000000000000ffffffff\n\
SPS 00000100 0 00000000000000000a014d3000000000000000000000000000000000ffffffff\n\
SPS 00000100 0 01000000000000001b0000001400000000000000050000000000000021000000\n\
SPS 00000100 0 610000000080bb44010000001400000000000000050000000000000021000000\n\
SP 00000100 1 -\n\
SA 00000100 0 timer alias=-1 phases=1-1 flags=0 topic=- seconds=1 packages=- id=1\n";

    #[test]
    fn round418_a_refused_condition_list_is_said_once_with_its_function() {
        let mut m = Model::default();
        m.quests.entry(2).or_default().running = true;
        m.quests.get_mut(&2).unwrap().fills.insert(33, 0xA00);
        Rc::make_mut(&mut m.world.cells).insert(0xC1, crate::model::CellData { interior: true, ..Default::default() });
        Rc::make_mut(&mut m.world.types).insert(0xA00, "ACHR".into());
        Rc::make_mut(&mut m.world.refs).insert(0xA00, crate::model::Ref { cell: 0xC1, pos: [0.0, 0.0, 0.0], ..Default::default() });
        m.party = vec![(0xC1, [100.0, 0.0, 0.0])];
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(REFUSED_START.to_string()), None);
        assert!(sc.start(0x100));
        frames(&mut sc, &mut m, &mut vm, 30);
        let said: Vec<String> = sc.take_trace().into_iter().filter(|l| l.contains("refused")).collect();
        assert_eq!(said.len(), 2, "one line per refused function of the list, once: {said:#?}");
        assert!(said.iter().any(|l| l.contains("scene 00000100: phase 0 start conditions refused") && l.contains("27 (GetLineOfSight)")), "{said:#?}");
        assert!(said.iter().any(|l| l.contains("266 (IsPleasant)")), "{said:#?}");
        // the scene runs again and its list is refused again: not said twice
        frames(&mut sc, &mut m, &mut vm, 120);
        assert!(!sc.is_playing(0x100));
        assert!(sc.start(0x100));
        frames(&mut sc, &mut m, &mut vm, 30);
        let again = sc.take_trace();
        assert!(again.iter().any(|l| l.contains("phase 0 skipped")), "asked again: {again:#?}");
        assert!(!again.iter().any(|l| l.contains("refused")), "not said again");
        // a list the server serves (SCENE's GetStage) says nothing
        let mut ok = Scenes::from_text(Rc::new(SCENE.to_string()), None);
        assert!(ok.start(0x100));
        frames(&mut ok, &mut m, &mut vm, 120);
        assert!(!ok.take_trace().iter().any(|l| l.contains("refused")));
    }

    /// mq-run round 219 (batch-1202-0836/0b861daa, mqrun-10-mq204): MQHighHrothgarTraining1Scene 0010C04A (quest 0010C045, flags 0x13)
    /// began with Arngeir in its alias 5 while MQ204ClearSkiesScene 0003C1AD (flags 4, not interruptible) held him in its alias 0; the
    /// engine's start test keeps it waiting until the first scene ends. A holder with flag 0x10 is stopped and the actor taken.
    fn two_scenes(holder_flags: u32) -> String {
        format!(
            "S 00000100 Holder quest=00000002 flags={holder_flags:x}\n\
SP 00000100 0 -\n\
SA 00000100 0 timer alias=0 phases=0-0 flags=0 topic=- seconds=3 packages=-\n\
SX 00000100 0 alias=0 flags=0 behaviour=54\n\
S 00000200 Taker quest=00000003 flags=13\n\
SP 00000200 0 -\n\
SA 00000200 0 timer alias=5 phases=0-0 flags=0 topic=- seconds=30 packages=-\n\
SX 00000200 0 alias=5 flags=0 behaviour=5A\n"
        )
    }

    fn two_scenes_model() -> Model {
        let mut m = Model::default();
        for q in [2u32, 3] {
            m.quests.entry(q).or_default().running = true;
        }
        m.quests.get_mut(&2).unwrap().fills.insert(0, 0x886B3);
        m.quests.get_mut(&3).unwrap().fills.insert(5, 0x886B3);
        m
    }

    #[test]
    fn round219_a_scene_waits_to_begin_while_its_actor_is_in_another_playing_scene() {
        let mut m = two_scenes_model();
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(two_scenes(4)), None);
        assert!(sc.start(0x100));
        frames(&mut sc, &mut m, &mut vm, 5);
        assert_eq!(sc.phase_of(0x100), Some(0), "the holder began");
        assert!(sc.start(0x200));
        frames(&mut sc, &mut m, &mut vm, 54);
        assert_eq!(sc.phase_of(0x200), Some(-1), "Arngeir is in the holder (not interruptible): the taker waits");
        assert!(sc.take_trace().iter().any(|l| l.contains("00000200: waits to begin")));
        frames(&mut sc, &mut m, &mut vm, 54 * 3);
        assert!(!sc.is_playing(0x100), "the holder's timer ran out: it ended");
        assert_eq!(sc.phase_of(0x200), Some(0), "the actor is free: the taker begins");

        // an interruptible holder (flag 0x10) is stopped for the taker
        let mut m = two_scenes_model();
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(two_scenes(0x14)), None);
        assert!(sc.start(0x100));
        frames(&mut sc, &mut m, &mut vm, 5);
        assert!(sc.start(0x200));
        frames(&mut sc, &mut m, &mut vm, 5);
        assert_eq!(sc.phase_of(0x200), Some(0), "the taker began");
        assert!(!sc.is_playing(0x100), "the interruptible holder was stopped for it");

        round232_the_actor_s_current_scene_pointer();

        // (one test: the switch is the process's environment)
        std::env::set_var("SK_SCENE_BUSY_ACTORS", "0");
        let mut m = two_scenes_model();
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(two_scenes(4)), None);
        assert!(sc.start(0x100));
        frames(&mut sc, &mut m, &mut vm, 5);
        assert!(sc.start(0x200));
        frames(&mut sc, &mut m, &mut vm, 5);
        std::env::remove_var("SK_SCENE_BUSY_ACTORS");
        assert_eq!(sc.phase_of(0x200), Some(0), "switch off: the old start test (always free)");
        assert!(sc.is_playing(0x100));
    }

    /// (mq-run round 232, run inside the round 219 test: the switch is the process's environment) The engine's actor bookkeeping
    /// (0x14035A2F0 / 0x140359F80 / 0x1403583B0, docs/re/AI.md 16): "in a scene" is the actor's current-scene pointer, set by the
    /// last bind and cleared by that scene's stop; ForceStart stops the holder, interruptible or not, and begins at once.
    fn round232_the_actor_s_current_scene_pointer() {
        // ForceStart takes the actor from a holder that is not interruptible
        let mut m = two_scenes_model();
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(two_scenes(4)), None);
        assert!(sc.start(0x100));
        frames(&mut sc, &mut m, &mut vm, 5);
        assert!(sc.command("Scene.ForceStart", 0x200, &mut m, &mut vm));
        frames(&mut sc, &mut m, &mut vm, 2);
        assert_eq!(sc.phase_of(0x200), Some(0), "ForceStart begins at once");
        assert!(!sc.is_playing(0x100), "ForceStart stopped the actor's current scene");

        // the holder's alias is forced onto another actor while it plays: the engine rebinds (the new actor is the holder's) and the
        // old actor keeps its pointer while the holder plays, so a scene wanting him still waits (the old server test let it begin)
        let mut m = two_scenes_model();
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(two_scenes(4)), None);
        assert!(sc.start(0x100));
        frames(&mut sc, &mut m, &mut vm, 5);
        m.quests.get_mut(&2).unwrap().fills.insert(0, 0x1B131);
        frames(&mut sc, &mut m, &mut vm, 2);
        assert_eq!(sc.current.get(&0x1B131), Some(&0x100), "the forced alias's actor is bound");
        assert!(sc.start(0x200));
        frames(&mut sc, &mut m, &mut vm, 5);
        assert_eq!(sc.phase_of(0x200), Some(-1), "the old actor's pointer is still the playing holder");
        frames(&mut sc, &mut m, &mut vm, 54 * 3);
        assert!(!sc.is_playing(0x100));
        assert_eq!(sc.phase_of(0x200), Some(0), "the holder ended: the stale pointer is cleared by the test and the taker begins");
        assert_eq!(sc.current.get(&0x886B3), Some(&0x200));
    }

    /// MQ101KeepIntroSceneA's phases end on IsSceneActionComplete (550, 0x1402F07D0): the action is named by its INAM (`id=`),
    /// not its place in the list. Before the server answered 550 it was refused, the list false, and such a phase never ended:
    /// 181 of the main quest's scene condition items are this function.
    const BY_ACTION: &str = "S 00000100 TestScene quest=00000002 flags=4\n\
SP 00000100 0 -\n\
SPE 00000100 0 000000000000803f260200000001000007000000000000000000000000000000ffffffff\n\
SP 00000100 1 -\n\
SA 00000100 0 timer alias=-1 phases=0-1 flags=0 topic=- seconds=1 packages=- id=7\n\
SA 00000100 1 timer alias=-1 phases=1-1 flags=0 topic=- seconds=5 packages=- id=8\n";

    #[test]
    fn a_phase_ends_when_the_action_its_conditions_name_is_complete() {
        let mut m = Model::default();
        m.quests.entry(2).or_default().running = true;
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(BY_ACTION.to_string()), None);
        assert!(sc.start(0x100));
        frames(&mut sc, &mut m, &mut vm, 30);
        assert_eq!(sc.phase_of(0x100), Some(0), "action 7's timer (1 s) has not run out");
        assert!(m.scenes_playing.contains(&0x100), "IsScenePlaying reads the server's scenes");
        assert_eq!(m.scene_actions.get(&(0x100, 7)), Some(&false));
        frames(&mut sc, &mut m, &mut vm, 40);
        assert_eq!(sc.phase_of(0x100), Some(1), "action 7 done: phase 0's IsSceneActionComplete(scene, 7) holds and it ended");
        assert_eq!(m.scene_actions.get(&(0x100, 7)), Some(&true));
        frames(&mut sc, &mut m, &mut vm, 54 * 6);
        assert!(!sc.is_playing(0x100));
        assert!(!m.scenes_playing.contains(&0x100));
        let env = crate::model::ModelEnv::new(&mut m);
        use sk_sim::ai::conditions::CondEnv;
        assert_eq!(env.scene_action_complete(0x100, 8), Some(true), "a stopped scene keeps its actions' states");
        assert_eq!(env.scene_action_complete(0x100, 9), Some(false), "no such action: not complete");
    }

    /// MQ203RiverwoodScene 00037BDF phase 0's completion: Player.GetInSameCell(alias 44) and (alias 52), run on reference 0x14
    /// with the alias flag. The server's player is the party: the model has no cell for 0x14, so the item was false and the
    /// phase sat 25 min with the party in the inn (mq-run round 18, leg 9, batch-1122-1408).
    const SAME_CELL: &str = "S 00000100 TestScene quest=00000002 flags=4\n\
SP 00000100 0 -\n\
SPE 00000100 0 020000000000803f2000000000000000000000000200000014000000ffffffff\n\
SP 00000100 1 -\n\
SA 00000100 0 timer alias=-1 phases=1-1 flags=0 topic=- seconds=1 packages=- id=1\n";

    #[test]
    fn the_player_in_the_same_cell_is_any_of_the_party() {
        let mut m = Model::default();
        m.quests.entry(2).or_default().running = true;
        m.quests.get_mut(&2).unwrap().fills.insert(0, 0xA00);
        Rc::make_mut(&mut m.world.cells).insert(0xC1, crate::model::CellData { interior: true, ..Default::default() });
        Rc::make_mut(&mut m.world.cells).insert(0xC2, crate::model::CellData { interior: true, ..Default::default() });
        Rc::make_mut(&mut m.world.types).insert(0xA00, "ACHR".into());
        Rc::make_mut(&mut m.world.refs).insert(0xA00, crate::model::Ref { cell: 0xC1, pos: [0.0, 0.0, 0.0], ..Default::default() });
        m.party = vec![(0xC2, [0.0; 3]), (0xC2, [10.0, 0.0, 0.0])];
        m.party_wait_s = 0.0; // (r669: the reading alone; with the party wait the phase waits for the other two: r669_* tests)
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(SAME_CELL.to_string()), None);
        assert!(sc.start(0x100));
        frames(&mut sc, &mut m, &mut vm, 30);
        assert_eq!(sc.phase_of(0x100), Some(0), "nobody of the party is in the actor's cell: phase 0 holds");
        m.party.push((0xC1, [5.0, 5.0, 0.0]));
        frames(&mut sc, &mut m, &mut vm, 10);
        assert_eq!(sc.phase_of(0x100), Some(1), "one of the party walked into the actor's cell: Player.GetInSameCell holds");
    }

    /// (r669) MQ303FarengarOdahviingScene 000E89C0 phase 1's end as scenes.txt has it: GetInWorldspace(00046033, the Great Porch) == 1
    /// run on reference 0x14 (the player); here phase 0's, then MQ303 15 at the scene's end. Leg 14 on build 421 (batch-1212-0612):
    /// one member on the porch, two inside Dragonsreach, the phase held to the end of the leg.
    const PORCH_WAIT: &str = "S 00000100 TestScene quest=00000002 flags=4\n\
SP 00000100 0 -\n\
SPE 00000100 0 000000000000803f3601000033600400000000000200000014000000ffffffff\n\
SP 00000100 1 -\n\
SA 00000100 0 timer alias=-1 phases=1-1 flags=0 topic=- seconds=1 packages=- id=1\n";
    const PORCH_WS: u32 = 0x0004_6033;
    const DRAGONSREACH: u32 = 0x0001_65A3;

    /// The party as leg 14 had it from 06:19: member 1 on the porch, 2 and 3 inside Dragonsreach; the player's set cell the last
    /// mover's (main.rs `player_place`: a member inside crossed a 4096-unit square last).
    fn porch_model() -> Model {
        let mut m = Model::default();
        m.quests.entry(2).or_default().running = true;
        Rc::make_mut(&mut m.world.cells).insert(DRAGONSREACH, crate::model::CellData { interior: true, ..Default::default() });
        Rc::make_mut(&mut m.world.cells).insert(0x0004_603F, crate::model::CellData { world: PORCH_WS, ..Default::default() });
        Rc::make_mut(&mut m.world.types).insert(PORCH_WS, "WRLD".into());
        m.party = vec![(PORCH_WS, [29184.0, 2672.0, -16.0]), (DRAGONSREACH, [0.0, 0.0, 0.0]), (DRAGONSREACH, [100.0, 0.0, 0.0])];
        m.party_ids = vec![1, 2, 3];
        m.ref_cell.insert(PLAYER_REF, DRAGONSREACH);
        m.party_place = true;
        m
    }

    #[test]
    fn r669_get_in_worldspace_on_the_player_reads_every_member_not_the_last_mover() {
        for on in [false, true] {
            let mut m = porch_model();
            m.party_place = on; // (SK_COND_PARTY_PLACE=0: the old reading)
            m.party_wait_s = 0.0; // (no wait: the reading alone)
            let mut vm = Vm::new(Box::new(|_: &str| None));
            let mut sc = Scenes::from_text(Rc::new(PORCH_WAIT.to_string()), None);
            assert!(sc.start(0x100));
            frames(&mut sc, &mut m, &mut vm, 30);
            let want = if on { Some(1) } else { Some(0) };
            assert_eq!(sc.phase_of(0x100), want, "on={on}: old: the last mover's cell (inside) is read and the phase holds; new: a member on the porch ends it");
        }
    }

    /// (bench act1-sims) MS13LeverScene 0003AC45 phase 1's end in its shape: GetDistance(the player) < 3000 run on a reference (there:
    /// the quest's alias 0, the bandit at the lever). The places are the ones of sim-1225-223708 (build 468, section-03-mq103-90-180).
    const LEVER_WAIT: &str = "S 00000100 TestScene quest=00000002 flags=4\n\
SP 00000100 0 -\n\
SPE 00000100 0 8000000000803b45010000001400000000000000020000000002000000000000\n\
SP 00000100 1 -\n\
SA 00000100 0 timer alias=-1 phases=1-1 flags=0 topic=- seconds=1 packages=- id=1\n";
    const TEMPLE: u32 = 0x0003_71DE;

    fn lever_model(host: [f32; 3]) -> Model {
        let mut m = Model::default();
        m.quests.entry(2).or_default().running = true;
        Rc::make_mut(&mut m.world.cells).insert(TEMPLE, crate::model::CellData { interior: true, ..Default::default() });
        m.ref_pos.insert(0x200, [4607.0, 1455.0, -521.0]);
        m.ref_cell.insert(0x200, TEMPLE);
        m.party = vec![(TEMPLE, host), (TEMPLE, [1641.0, 1115.0, -265.0]), (TEMPLE, [1654.0, 1009.0, -311.0])];
        m.party_ids = vec![1, 2, 3];
        m.ref_cell.insert(PLAYER_REF, TEMPLE);
        m.party_place = true;
        m.party_wait_s = 45.0;
        m.party_wait_reach = false;
        m
    }

    /// The fault and the rule, off beside on. The host stands 162 units from the place his game was told (two mates 2,986 and 2,960
    /// from the bandit) and 3,069 from the bandit. Off: awaited to the 45 s bound, as the sim's server.log has it. On: he is there,
    /// no wait begins and the phase ends in the first frames. Counted in the scene's own frames, no wall clock.
    #[test]
    fn bench_act1_sims_a_member_at_the_waits_place_is_there_and_the_phase_does_not_run_to_its_bound() {
        for on in [false, true] {
            let mut m = lever_model([1560.0, 1104.0, -405.0]);
            m.party_wait_at_place = on;
            let mut vm = Vm::new(Box::new(|_: &str| None));
            let mut sc = Scenes::from_text(Rc::new(LEVER_WAIT.to_string()), None);
            assert!(sc.start(0x100));
            frames(&mut sc, &mut m, &mut vm, 10);
            let said = sc.take_trace();
            if on {
                assert_eq!(sc.phase_of(0x100), Some(1), "on: the host is at the place told: the phase ends; {said:#?}");
                assert!(m.party_waits.is_empty() && m.party_waits_ended.is_empty(), "on: no wait was begun, so none is told and none ended");
                assert!(
                    said.iter().any(|l| l == "scene 00000100: phase 0 does not wait for the party: its end conditions hold for 2,3; at the wait's place, within 512 of it: 1 (SK_SCENE_WAIT_AT_PLACE)"),
                    "{said:#?}"
                );
                continue;
            }
            assert_eq!(sc.phase_of(0x100), Some(0), "off: the phase waits for the host");
            assert!(said.iter().any(|l| l == "scene 00000100: phase 0 waits for the party: its end conditions hold for 2,3 and not for 1 (awaited; 45 s at most)"), "{said:#?}");
            let w = m.party_waits[&(0x100, 0)].clone();
            assert_eq!((w.awaited.clone(), w.place), (vec![1], (TEMPLE, [1641.0, 1115.0, -265.0])), "the place told is the first mate's, 162 from the host");
            // the fault: he stays where his pilot says "arrived", and the wait runs out
            let mut n = 10;
            while sc.phase_of(0x100) == Some(0) && n < 54 * 60 {
                frames(&mut sc, &mut m, &mut vm, 54);
                n += 54;
            }
            let said = sc.take_trace();
            assert!(said.iter().any(|l| l == "scene 00000100: phase 0 party wait over: 45 s passed, the phase ends without 1"), "off: the bound ends it; {said:#?}");
            assert_eq!(m.party_waits_ended.last().map(|e| e.3), Some("bound"));
        }
    }

    /// On, a member far from the place is awaited as before, and is there when he has come within the reach: the wait he was told
    /// ends "every member is there" and names him. One step outside the reach he is still awaited.
    #[test]
    fn bench_act1_sims_a_far_member_is_awaited_until_he_comes_within_the_reach_of_the_place() {
        let mut m = lever_model([400.0, 1104.0, -265.0]);
        m.party_wait_at_place = true;
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(LEVER_WAIT.to_string()), None);
        assert!(sc.start(0x100));
        frames(&mut sc, &mut m, &mut vm, 54);
        assert_eq!(sc.phase_of(0x100), Some(0), "1,241 from the place: awaited");
        assert_eq!(m.party_waits[&(0x100, 0)].awaited, vec![1]);
        m.party[0].1 = [1641.0 - 513.0, 1115.0, -265.0];
        frames(&mut sc, &mut m, &mut vm, 54);
        assert_eq!(sc.phase_of(0x100), Some(0), "513 from the place (3,496 from the bandit): one unit outside the reach, still awaited");
        m.party[0].1 = [1641.0 - 511.0, 1115.0, -265.0];
        frames(&mut sc, &mut m, &mut vm, 54);
        assert_eq!(sc.phase_of(0x100), Some(1), "511 from the place: there, the phase ends");
        let said = sc.take_trace();
        assert!(said.iter().any(|l| l.starts_with("scene 00000100: phase 0 party wait over: every member is there (") && l.ends_with("; at the wait's place, within 512 of it: 1 (SK_SCENE_WAIT_AT_PLACE)")), "{said:#?}");
        assert_eq!(m.party_waits_ended.last().map(|e| (e.2.awaited.clone(), e.3)), Some((vec![1], "there")), "the end names him come (story.rs party_wait_notices: `in`)");
        // another space is never "at the place", however near the numbers
        let mut m = lever_model([1560.0, 1104.0, -405.0]);
        m.party_wait_at_place = true;
        m.party[0].0 = 0x3C;
        let mut sc = Scenes::from_text(Rc::new(LEVER_WAIT.to_string()), None);
        assert!(sc.start(0x100));
        frames(&mut sc, &mut m, &mut vm, 54);
        assert_eq!(m.party_waits[&(0x100, 0)].awaited, vec![1], "a member in another space is awaited");
    }

    #[test]
    fn r669_a_phase_on_where_the_player_is_waits_for_the_party_and_names_the_awaited() {
        let mut m = porch_model();
        m.party_wait_s = 45.0;
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(PORCH_WAIT.to_string()), None);
        assert!(sc.start(0x100));
        frames(&mut sc, &mut m, &mut vm, 54 * 5);
        assert_eq!(sc.phase_of(0x100), Some(0), "member 1 on the porch, 2 and 3 inside: the phase waits");
        let w = m.party_waits.get(&(0x100, 0)).expect("a party wait");
        assert_eq!((w.there.clone(), w.awaited.clone(), w.place.0), (vec![1], vec![2, 3], PORCH_WS));
        let said = sc.take_trace();
        assert!(said.iter().any(|l| l == "scene 00000100: phase 0 waits for the party: its end conditions hold for 1 and not for 2,3 (awaited; 45 s at most)"), "{said:#?}");
        // 2 comes out: still waiting for 3
        m.party[1] = (PORCH_WS, [29300.0, 2672.0, -16.0]);
        frames(&mut sc, &mut m, &mut vm, 54);
        assert_eq!(sc.phase_of(0x100), Some(0));
        assert_eq!(m.party_waits[&(0x100, 0)].awaited, vec![3]);
        // 3 comes out: the phase ends, the wait is over
        m.party[2] = (PORCH_WS, [29400.0, 2672.0, -16.0]);
        frames(&mut sc, &mut m, &mut vm, 54);
        assert_eq!(sc.phase_of(0x100), Some(1), "every member on the porch: the phase ends");
        assert!(m.party_waits.is_empty());
        let said = sc.take_trace();
        assert!(said.iter().any(|l| l.starts_with("scene 00000100: phase 0 party wait over: every member is there")), "{said:#?}");
        assert_eq!(m.party_waits_ended.len(), 1);
    }

    #[test]
    fn r669_the_party_wait_is_bounded_and_ends_the_phase_without_the_awaited() {
        let mut m = porch_model();
        m.party_wait_s = 45.0;
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(PORCH_WAIT.to_string()), None);
        assert!(sc.start(0x100));
        frames(&mut sc, &mut m, &mut vm, 54 * 44);
        assert_eq!(sc.phase_of(0x100), Some(0), "44 s: still waiting");
        frames(&mut sc, &mut m, &mut vm, 54 * 2);
        assert_eq!(sc.phase_of(0x100), Some(1), "45 s: the patience ran out, the phase ended");
        let said = sc.take_trace();
        assert!(said.iter().any(|l| l == "scene 00000100: phase 0 party wait over: 45 s passed, the phase ends without 2,3"), "{said:#?}");
        // a party of one, or nobody there alone (the list hangs on no member's place), ends at once
        let mut m = porch_model();
        m.party.truncate(1);
        let mut sc = Scenes::from_text(Rc::new(PORCH_WAIT.to_string()), None);
        assert!(sc.start(0x100));
        frames(&mut sc, &mut m, &mut vm, 10);
        assert_eq!(sc.phase_of(0x100), Some(1), "a party of one: no wait");
    }

    /// (r761) MQ101DragonAttackScene1 000D0594 phase 20's end kind: the player within 512 of Ralof on Helgen's tower top (here
    /// GetDistance(0xA00) <= 512 run on the player). batch-1216-0129: the host (#3) and Freya (#2) beside him, Bjorn (#1) had taken the
    /// route's jump down onto the inn's roof (15598,-83407,8850: 210 below, no navmesh within a route's reach under him).
    fn tower_wait() -> String {
        // (CTDA: "<=" 512.0, function 1 GetDistance, param 00000A00, run on the reference 0x14: the player)
        "S 00000100 TestScene quest=00000002 flags=4\nSP 00000100 0 -\n\
SPE 00000100 0 a00000000000004401000000000a0000000000000200000014000000ffffffff\nSP 00000100 1 -\n\
SA 00000100 0 timer alias=-1 phases=1-1 flags=0 topic=- seconds=1 packages=- id=1\n"
            .to_string()
    }
    const TOWER_TOP: [f32; 3] = [14961.0, -83324.0, 9060.0];
    const BJORN_ROOF: [f32; 3] = [15598.0, -83407.0, 8850.0];

    /// The run's party (ids as the server numbered them) and a walking reach that answers `roof` for any spot below 9000 (the inn) and
    /// a way for the tower top (`calls` counts the asks).
    fn tower_model(roof: Option<bool>, calls: Rc<std::cell::Cell<u32>>) -> Model {
        let mut m = Model::default();
        m.quests.entry(2).or_default().running = true;
        Rc::make_mut(&mut m.world.cells).insert(0xE1, crate::model::CellData { world: 0x3C, ..Default::default() });
        Rc::make_mut(&mut m.world.types).insert(0xA00, "ACHR".into());
        Rc::make_mut(&mut m.world.refs).insert(0xA00, crate::model::Ref { cell: 0xE1, pos: TOWER_TOP, ..Default::default() });
        m.refs.entry(0xA00).or_default().enabled = true;
        m.party = vec![(0x3C, [14966.0, -83342.0, 9061.0]), (0x3C, [14977.0, -83342.0, 9061.0]), (0x3C, BJORN_ROOF)];
        m.party_ids = vec![3, 2, 1];
        m.party_place = true;
        m.party_wait_s = 45.0;
        m.nav_reach = Some(Rc::new(move |w, c, from, to| {
            calls.set(calls.get() + 1);
            assert_eq!((w, c, to[2]), (0x3C, 0, 9061.0), "asked in the place's worldspace, to the first member there");
            if from[2] < 9000.0 { roof } else { Some(true) }
        }));
        m
    }

    #[test]
    fn r761_a_member_past_a_one_way_drop_is_not_awaited_by_a_scene_wait() {
        for reach in [false, true] {
            let calls = Rc::new(std::cell::Cell::new(0));
            let mut m = tower_model(Some(false), calls.clone());
            m.party_wait_reach = reach; // (SK_SCENE_WAIT_REACH)
            let mut vm = Vm::new(Box::new(|_: &str| None));
            let mut sc = Scenes::from_text(Rc::new(tower_wait()), None);
            assert!(sc.start(0x100));
            frames(&mut sc, &mut m, &mut vm, 54);
            let said = sc.take_trace();
            if !reach {
                assert_eq!(sc.phase_of(0x100), Some(0), "off (the run): the phase waits for Bjorn back up the drop");
                let w = m.party_waits.get(&(0x100, 0)).expect("a party wait");
                assert_eq!((w.there.clone(), w.awaited.clone()), (vec![3, 2], vec![1]), "server.log 5659: holds for 2,3 and not for 1");
                assert_eq!(calls.get(), 0, "off: the navmesh is never asked");
            } else {
                assert_eq!(sc.phase_of(0x100), Some(1), "on: Bjorn cannot come back up; everyone who can is there: the phase ends");
                assert!(m.party_waits.is_empty() && m.party_waits_ended.is_empty(), "no wait, nothing to tell: {:?}", m.party_waits);
                assert!(
                    said.iter().any(|l| l == "scene 00000100: phase 0 does not wait for the party: its end conditions hold for 3,2; not awaited, past a one-way drop: #1 211 below the place, no walking way to it on the navmesh from (15598,-83407,8850) (SK_SCENE_WAIT_REACH)"),
                    "{said:#?}"
                );
            }
        }
    }

    #[test]
    fn r761_a_drop_is_judged_only_in_the_same_space_far_below_with_no_way_known() {
        let ends = |roof: Option<bool>, bjorn: (u32, [f32; 3])| {
            let calls = Rc::new(std::cell::Cell::new(0));
            let mut m = tower_model(roof, calls.clone());
            m.party_wait_reach = true;
            m.party[2] = bjorn;
            let mut vm = Vm::new(Box::new(|_: &str| None));
            let mut sc = Scenes::from_text(Rc::new(tower_wait()), None);
            assert!(sc.start(0x100));
            frames(&mut sc, &mut m, &mut vm, 54);
            (sc.phase_of(0x100), m.party_waits.get(&(0x100, 0)).map(|w| w.awaited.clone()), calls.get())
        };
        // a walking way known, or no answer (no navmesh under the place, an island too large): awaited as before
        assert_eq!(ends(Some(true), (0x3C, BJORN_ROOF)).0, Some(0), "a walking way from him: he can come, the phase waits");
        assert_eq!(ends(None, (0x3C, BJORN_ROOF)).1, Some(vec![1]), "no answer from the navmesh: awaited as before");
        // not far enough below (a jump and a step climb it): never asked
        let r = ends(Some(false), (0x3C, [15598.0, -83407.0, 9061.0 - crate::model::SCENE_WAIT_DROP]));
        assert_eq!((r.0, r.1.clone(), r.2), (Some(0), Some(vec![1]), 0), "150 below: not a drop, awaited, the navmesh not asked");
        // another space (a load door may lead to the place): never judged
        let r = ends(Some(false), (0x0001_65A3, [0.0, 0.0, 0.0]));
        assert_eq!((r.0, r.1.clone(), r.2), (Some(0), Some(vec![1]), 0), "in an interior: awaited, the navmesh not asked");
        // the drop ruled out for one of two awaited: the wait goes on for the other, and names only them
        let calls = Rc::new(std::cell::Cell::new(0));
        let mut m = tower_model(Some(false), calls);
        m.party_wait_reach = true;
        m.party[1] = (0x3C, [15200.0, -82700.0, 9061.0]); // (Freya 800 away on the tower's level: she can walk back)
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(tower_wait()), None);
        assert!(sc.start(0x100));
        frames(&mut sc, &mut m, &mut vm, 54);
        assert_eq!(sc.phase_of(0x100), Some(0));
        assert_eq!(m.party_waits[&(0x100, 0)].awaited, vec![2], "Freya awaited, Bjorn (past the drop) not");
        let said = sc.take_trace();
        assert!(said.iter().any(|l| l.starts_with("scene 00000100: phase 0 waits for the party: its end conditions hold for 3 and not for 2 (awaited; 45 s at most); not awaited, past a one-way drop: #1 211 below")), "{said:#?}");
        // Freya comes: everyone who can come is there
        m.party[1] = (0x3C, [14977.0, -83342.0, 9061.0]);
        frames(&mut sc, &mut m, &mut vm, 54);
        assert_eq!(sc.phase_of(0x100), Some(1));
        let said = sc.take_trace();
        assert!(said.iter().any(|l| l.starts_with("scene 00000100: phase 0 party wait over: every member who can come is there")), "{said:#?}");
        let (f, ph, w, why) = m.party_waits_ended.last().cloned().expect("the wait's end, for its notice");
        assert_eq!((f, ph, w.there, w.awaited, why), (0x100, 0, vec![3, 2], vec![1], "beyond"), "its end names Bjorn awaited (not come), Freya in");
    }

    /// (r811, 12-17, SK_SCENE_WAIT_STOP_END) nav-helgen-party-gate, batch-1217-1124/ae13a63e: the tower scene's phase wait (000D0594
    /// phase 20, server.log 5756 `there 3, awaited 1,2`) was under way when the inn's box 000CD6AC fired and MQ101DragonAttack 120's
    /// fragment stopped the scene (5877 `stopped by a script`). The wait stayed: told `still ... 0.0 3 1,2` to every game for the rest of
    /// the run (5918 on), the host held in it and Freya and Bjorn walked back to the tower top, no MQ101 180.
    #[test]
    fn r811_a_scene_stopped_by_a_script_ends_its_party_wait() {
        for on in [false, true] {
            let mut m = tower_model(Some(false), Rc::new(std::cell::Cell::new(0)));
            m.scene_wait_stop_end = on;
            let mut vm = Vm::new(Box::new(|_: &str| None));
            let mut sc = Scenes::from_text(Rc::new(tower_wait()), None);
            assert!(sc.start(0x100));
            frames(&mut sc, &mut m, &mut vm, 54);
            assert_eq!(sc.phase_of(0x100), Some(0), "on={on}: the host and Freya on the top, Bjorn on the inn's roof: the phase waits");
            assert_eq!(m.party_waits[&(0x100, 0)].awaited, vec![1]);
            sc.take_trace();
            // the inn's box fires: its stage's fragment stops the scene (Scene.Stop), then the party moves on below
            assert!(sc.command("Scene.Stop", 0x100, &mut m, &mut vm));
            m.party = vec![(0x3C, BJORN_ROOF); 3];
            frames(&mut sc, &mut m, &mut vm, 54 * 60);
            let said = sc.take_trace();
            assert!(said.iter().any(|l| l == "scene 00000100: stopped by a script"), "{said:#?}");
            if !on {
                // (the run) a minute on, past the 45 s bound: the wait is still there to be told, and never ends
                let w = m.party_waits.get(&(0x100, 0)).expect("off: the stopped scene's wait stays");
                assert_eq!((w.awaited.clone(), w.expired), (vec![1], false));
                assert!(m.party_waits_ended.is_empty(), "off: no end for it");
            } else {
                assert!(m.party_waits.is_empty(), "on: the stopped scene has no wait left to tell: {:?}", m.party_waits);
                let ends: Vec<_> = m.party_waits_ended.iter().map(|(f, ph, w, why)| (*f, *ph, w.there.clone(), w.awaited.clone(), *why)).collect();
                assert_eq!(ends, vec![(0x100, 0, vec![3, 2], vec![1], "stopped")], "on: its end once, as it stood (nobody came, nobody moved)");
                assert!(said.iter().any(|l| l == "scene 00000100: phase 0 party wait over: the scene stopped (SK_SCENE_WAIT_STOP_END)"), "{said:#?}");
            }
        }
    }

    /// (r811, SK_SCENE_WAIT_STOP_END) The other way a scene stops: its own step (here its quest stopped under it). Off, the step's
    /// `retain` drops the left phase's wait with no end, so a game told `begin` keeps the notice; on, its end is queued once.
    #[test]
    fn r811_a_scene_that_stops_in_its_step_ends_its_party_wait_once() {
        for on in [false, true] {
            let mut m = tower_model(Some(false), Rc::new(std::cell::Cell::new(0)));
            m.scene_wait_stop_end = on;
            let mut vm = Vm::new(Box::new(|_: &str| None));
            let mut sc = Scenes::from_text(Rc::new(tower_wait()), None);
            assert!(sc.start(0x100));
            frames(&mut sc, &mut m, &mut vm, 54);
            assert!(m.party_waits.contains_key(&(0x100, 0)), "on={on}");
            m.quests.get_mut(&2).unwrap().running = false;
            frames(&mut sc, &mut m, &mut vm, 54);
            assert_eq!(sc.phase_of(0x100), None, "on={on}: its quest stopped, the scene with it");
            assert!(m.party_waits.is_empty(), "on={on}: the step dropped the wait");
            let whys: Vec<_> = m.party_waits_ended.iter().map(|(f, ph, _, why)| (*f, *ph, *why)).collect();
            assert_eq!(whys, if on { vec![(0x100, 0, "stopped")] } else { vec![] }, "on={on}");
        }
    }

    /// (mq-run round 164) MQ203RemansWallScene 00016FA7 phase 5's end, "Wait for player to be close": GetDistance(alias 65, the
    /// player's alias) < 1000 run on alias 52 (Esbern), the CTDA bytes as scenes.txt has them. Leg 09: the party stood beside Esbern
    /// for 1500 s and the phase held (260 refused).
    const NEAR_PLAYER: &str = "S 00000100 TestScene quest=00000002 flags=4\n\
SP 00000100 0 -\n\
SPE 00000100 0 8200000000007a44010000004100000000000000050000000000000034000000\n\
SP 00000100 1 -\n\
SA 00000100 0 timer alias=-1 phases=1-1 flags=0 topic=- seconds=1 packages=- id=1\n";

    #[test]
    fn round164_a_phase_waiting_for_the_player_near_an_alias_ends_when_one_of_the_party_is() {
        // (the player's alias as MQ203 has it: "unique actor: Player", ALUA 00000007, `U 65 00000007`; the world loaded, which
        // indexes each NPC base's one actor: the old code had none for the Player base, so the alias held nothing)
        let dir = std::env::temp_dir().join(format!("sk-round164-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wt = dir.join("world.txt");
        std::fs::write(&wt, "").unwrap();
        let mut m = Model::default();
        m.load_world(wt.to_str().unwrap()).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        m.bindings.entry(2).or_default().unique_actors.insert(65, crate::model::PLAYER_BASE);
        m.quests.entry(2).or_default().running = true;
        m.quests.get_mut(&2).unwrap().fills.insert(52, 0xA00);
        std::rc::Rc::make_mut(&mut m.world.cells).insert(0xC1, crate::model::CellData { interior: true, ..Default::default() });
        Rc::make_mut(&mut m.world.types).insert(0xA00, "ACHR".into());
        Rc::make_mut(&mut m.world.refs).insert(0xA00, crate::model::Ref { cell: 0xC1, pos: [0.0, 0.0, 0.0], ..Default::default() });
        m.refs.entry(0xA00).or_default().enabled = true;
        m.party = vec![(0xC1, [3000.0, 0.0, 0.0])];
        m.party_wait_s = 0.0; // (r669: the reading alone; the party wait would hold the phase 45 s for the member away: r669_* tests)
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(NEAR_PLAYER.to_string()), None);
        assert!(sc.start(0x100));
        frames(&mut sc, &mut m, &mut vm, 30);
        assert_eq!(sc.phase_of(0x100), Some(0), "the party 3000 away: phase 0 holds");
        m.party.push((0xC1, [200.0, 0.0, 0.0]));
        frames(&mut sc, &mut m, &mut vm, 10);
        assert_eq!(sc.phase_of(0x100), Some(1), "one of the party within 1000 of the alias's actor: the phase ends");
    }

    /// MQ203RiverwoodScene 00037BDF phase 0's fifth item: HasLoaded3D run on alias 52 (Esbern; run-on 5 = a quest alias). The server's
    /// model refused an NPC's 3D (only the player's was known), so the conditions never held and the phase sat at 0 with the whole party
    /// in the inn beside Delphine and Esbern (mq-run round 84: leg 9 and mqrun-09s, 18c47636, batch-1128-2207). Now an NPC's 3D is
    /// loaded when a party member is in its interior (or within two exterior cells of it in its worldspace); disabled, it has none.
    const LOADED_3D: &str = "S 00000100 TestScene quest=00000002 flags=4\n\
SP 00000100 0 -\n\
SPE 00000100 0 020000000000803f2000000000000000000000000200000014000000ffffffff\n\
SPE 00000100 0 000000000000803f2b0200000000000000000000050000000000000000000000\n\
SP 00000100 1 -\n\
SA 00000100 0 timer alias=-1 phases=1-1 flags=0 topic=- seconds=1 packages=- id=1\n";

    #[test]
    fn an_npcs_3d_is_loaded_where_one_of_the_party_is_with_it() {
        let mut m = Model::default();
        m.quests.entry(2).or_default().running = true;
        m.quests.get_mut(&2).unwrap().fills.insert(0, 0xA00);
        Rc::make_mut(&mut m.world.cells).insert(0xC1, crate::model::CellData { interior: true, ..Default::default() });
        Rc::make_mut(&mut m.world.cells).insert(0xC2, crate::model::CellData { interior: true, ..Default::default() });
        Rc::make_mut(&mut m.world.types).insert(0xA00, "ACHR".into());
        Rc::make_mut(&mut m.world.refs).insert(0xA00, crate::model::Ref { cell: 0xC1, pos: [0.0, 0.0, 0.0], ..Default::default() });
        m.refs.entry(0xA00).or_default().enabled = true;
        m.party = vec![(0xC2, [0.0; 3])];
        m.party_wait_s = 0.0; // (r669: the reading alone; the party wait would hold the phase 45 s for the member away: r669_* tests)
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(LOADED_3D.to_string()), None);
        assert!(sc.start(0x100));
        frames(&mut sc, &mut m, &mut vm, 30);
        assert_eq!(sc.phase_of(0x100), Some(0), "nobody of the party is in its cell: phase 0 holds");
        assert_eq!(m.npc_loaded_3d(0xA00), Some(false));
        m.party.push((0xC1, [5.0, 5.0, 0.0]));
        assert_eq!(m.npc_loaded_3d(0xA00), Some(true), "a party member in its interior: its 3D is loaded");
        frames(&mut sc, &mut m, &mut vm, 10);
        assert_eq!(sc.phase_of(0x100), Some(1), "GetInSameCell and HasLoaded3D on the alias both hold: phase 0 ended (old code: refused, held)");
        m.refs.get_mut(&0xA00).unwrap().enabled = false;
        assert_eq!(m.npc_loaded_3d(0xA00), Some(false), "a disabled actor has no 3D");
        assert_eq!(m.npc_loaded_3d(0xBBB), None, "a reference the server cannot place: not known (refused)");
        // an exterior: within two cells of a party member in its worldspace, not past that
        Rc::make_mut(&mut m.world.cells).insert(0xE1, crate::model::CellData { world: 0x3C, ..Default::default() });
        Rc::make_mut(&mut m.world.refs).insert(0xA01, crate::model::Ref { cell: 0xE1, pos: [1000.0, 1000.0, 0.0], ..Default::default() });
        m.refs.entry(0xA01).or_default().enabled = true;
        m.party = vec![(0x3C, [1000.0 + 2.5 * 4096.0, 1000.0, 0.0])];
        assert_eq!(m.npc_loaded_3d(0xA01), Some(true));
        m.party = vec![(0x3C, [1000.0 + 4.0 * 4096.0, 1000.0, 0.0])];
        assert_eq!(m.npc_loaded_3d(0xA01), Some(false));
    }

    /// A Travel the sim does not run (the actor is not the region's): done when the walk there would be, then the actor is there
    /// for the story's conditions and every game is told (`ObjectReference.MoveTo`); never at once.
    const WALK_SCENE: &str = "S 00000100 TestScene quest=00000002 flags=4\n\
SP 00000100 0 -\n\
SA 00000100 0 package alias=0 phases=0-0 flags=0 topic=- seconds=- packages=00000AAA id=1\n";

    struct AwayHost;
    impl ScenePackages for AwayHost {
        fn start(&mut self, _: u32, _: &[u32]) -> bool {
            false
        }
        fn status(&mut self, _: u32) -> PackageRun {
            PackageRun::Lost
        }
        fn end(&mut self, _: u32) {}
        fn travel(&mut self, _: u32, packages: &[u32]) -> Option<(u32, u32, f32)> {
            (packages == [0xAAA]).then_some((0xAAA, 0xD00, 100.0))
        }
    }

    /// (r1122, 12-29, SK_SCENE_STOP_ENDS_PACKAGES) leg 06, batch-1229-1213: 0003528F was stopped by a script while the inn's sim had
    /// Delphine on its package 00021404; the sim was never told, and held her in the inn.
    #[test]
    fn r1122_a_scene_stopped_by_a_script_ends_its_package_in_the_sim() {
        struct Sim(Vec<u32>, Vec<u32>);
        impl ScenePackages for Sim {
            fn start(&mut self, actor: u32, _: &[u32]) -> bool {
                self.0.push(actor);
                true
            }
            fn status(&mut self, _: u32) -> PackageRun {
                PackageRun::Running
            }
            fn end(&mut self, actor: u32) {
                self.1.push(actor);
            }
        }
        for on in [false, true] {
            let mut m = sit_model();
            m.scene_stop_ends_packages = on;
            let mut vm = Vm::new(Box::new(|_: &str| None));
            let text = "S 00000100 T quest=00000002 flags=0\nSP 00000100 0 -\nSA 00000100 0 package alias=0 phases=0-0 flags=0 topic=- seconds=- packages=00000AAA id=1\n";
            let mut sc = Scenes::from_text(Rc::new(text.to_string()), None);
            assert!(sc.start(0x100));
            let mut sim = Sim(vec![], vec![]);
            for _ in 0..10 {
                sc.update_with(&mut m, &mut vm, 0.1, Some(&mut sim));
            }
            assert_eq!((sim.0.clone(), sim.1.clone()), (vec![0xA00], vec![]), "on={on}: the sim runs it");
            assert!(sc.command("Scene.Stop", 0x100, &mut m, &mut vm));
            for _ in 0..3 {
                sc.update_with(&mut m, &mut vm, 0.1, Some(&mut sim));
            }
            assert_eq!(sim.1, if on { vec![0xA00] } else { vec![] }, "on={on}: ended once; off, the sim never hears it (the fault)");
        }
    }

    /// The same Travel whose package's own speed is run (PKDT 0x2000, byte 6 = 2: MQ101HadvarToKeepMarker1).
    struct RunHost;
    impl ScenePackages for RunHost {
        fn start(&mut self, _: u32, _: &[u32]) -> bool {
            false
        }
        fn status(&mut self, _: u32) -> PackageRun {
            PackageRun::Lost
        }
        fn end(&mut self, _: u32) {}
        fn travel(&mut self, _: u32, packages: &[u32]) -> Option<(u32, u32, f32)> {
            (packages == [0xAAA]).then_some((0xAAA, 0xD00, 100.0))
        }
        fn pace(&mut self, package: u32) -> f32 {
            if package == 0xAAA { RUN } else { WALK }
        }
    }

    /// A SitTarget away from the sim (MQ101PrisonerToChoppingBlock: the seat 0xD00 is the headsman's block).
    struct SitHost;
    impl ScenePackages for SitHost {
        fn start(&mut self, _: u32, _: &[u32]) -> bool {
            false
        }
        fn status(&mut self, _: u32) -> PackageRun {
            PackageRun::Lost
        }
        fn end(&mut self, _: u32) {}
        fn travel(&mut self, _: u32, packages: &[u32]) -> Option<(u32, u32, f32)> {
            (packages == [0xAAA]).then_some((0xAAA, 0xD00, 0.0))
        }
        fn sits(&mut self, package: u32) -> bool {
            package == 0xAAA
        }
    }

    fn sit_model() -> Model {
        let mut m = Model::default();
        m.quests.entry(2).or_default().running = true;
        m.quests.get_mut(&2).unwrap().fills.insert(0, 0xA00);
        Rc::make_mut(&mut m.world.cells).insert(0xC1, crate::model::CellData { interior: true, ..Default::default() });
        Rc::make_mut(&mut m.world.refs).insert(0xA00, crate::model::Ref { cell: 0xC1, pos: [0.0, 0.0, 0.0], ..Default::default() });
        Rc::make_mut(&mut m.world.refs).insert(0xD00, crate::model::Ref { cell: 0xC1, pos: [400.0, 0.0, 0.0], ..Default::default() });
        m
    }

    #[test]
    fn round146_leg9_a_sit_the_servers_walk_ends_puts_its_anim_object_down() {
        // mq-run round 146 (leg 9, batch-1130-1513/285677df): round 113 made MQ203RiverwoodScene's Esbern the server's; phase 13's
        // MQ203EsbernToTable (a SitTarget) ended by the server's walk clock, and round 102's stand-in (an owner that never seats him)
        // never ran: no AnimObjectUnequip, MQ203 48 never came, phase 14 held 360 s. Old code: 0 events.
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let run = |m: &mut Model, sc: &mut Scenes, vm: &mut Vm, secs: f32| {
            for _ in 0..(54.0 * secs) as usize {
                sc.update_with(m, vm, 1.0 / 54.0, Some(&mut SitHost));
            }
        };
        let put_down = |m: &Model| m.events.iter().filter(|e| e.starts_with("anim AnimObjectUnequip from 00000A00")).count();
        let watched = |scene_actors: bool, on: bool| {
            let mut m = sit_model();
            m.scene_actors = scene_actors;
            m.away_seat_anim = on;
            m.anim_watches.push(crate::model::AnimWatch { h: Handle::form(2), source: 0xA00, event: "AnimObjectUnequip".into() });
            m
        };
        // whatever round 113's switch says: done by the walk (~5 s), put down once
        for scene_actors in [true, false] {
            let mut m = watched(scene_actors, true);
            let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
            sc.start(0x100);
            run(&mut m, &mut sc, &mut vm, 3.0);
            assert!(sc.is_playing(0x100) && put_down(&m) == 0, "walking: nothing yet");
            run(&mut m, &mut sc, &mut vm, 4.0);
            assert!(!sc.is_playing(0x100), "done by the server's walk");
            assert_eq!(put_down(&m), 1, "scene_actors {scene_actors}: the seat's anim object put down by the server: {:?}", m.events);
        }
        // SK_AWAY_SEAT_ANIM=0: the run's failure (nothing put down)
        let mut m = watched(true, false);
        let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
        sc.start(0x100);
        run(&mut m, &mut sc, &mut vm, 7.0);
        assert!(!sc.is_playing(0x100));
        assert_eq!(put_down(&m), 0);
    }

    #[test]
    fn r1028_the_seat_is_heard_at_the_walks_end_once() {
        let mut vm = Vm::new(Box::new(|_: &str| None));
        for on in [true, false] {
            let mut m = sit_model();
            m.furn_hears_seats = on;
            let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
            sc.start(0x100);
            for _ in 0..(54 * 3) {
                sc.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut SitHost));
            }
            assert!(m.seat_heard.is_empty(), "walking: it has not arrived");
            for _ in 0..(54 * 4) {
                sc.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut SitHost));
            }
            assert!(!sc.is_playing(0x100));
            assert_eq!(m.seat_heard.get(&0xA00).copied(), on.then_some(0xD00), "SK_FURN_HEARS_SEATS {on}");
            assert_eq!(m.seat_log.iter().filter(|e| e.starts_with("seat: 00000A00 arrives in 00000D00")).count(), on as usize);
        }
    }

    /// (r1181, SK_DEAD_STAY) A dead actor is walked by no scene, and one that dies on the way stays: at the place its death gave, else as far
    /// along as it was; its action is over at once, so the scene goes on. Off: it is walked to the end. A resurrected one walks.
    #[test]
    fn r1181_a_scene_walks_no_dead_actor() {
        let mut vm = Vm::new(Box::new(|_: &str| None));
        for on in [true, false] {
            // (dead from the start, dies at 2 s, dies at 2 s where its body was, resurrected before the scene)
            for (dead, dies, body, raised) in [(true, false, false, false), (false, true, false, false), (false, true, true, false), (true, false, false, true)] {
                let mut m = sit_model();
                m.dead_stay = on;
                let (from, end) = (m.ref_place(0xA00).unwrap(), m.ref_place(0xD00).unwrap());
                m.refs.entry(0xA00).or_default().dead = dead && !raised;
                let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
                sc.start(0x100);
                let run = |m: &mut Model, sc: &mut Scenes, vm: &mut Vm, secs: usize| (0..54 * secs).for_each(|_| sc.update_with(m, vm, 1.0 / 54.0, Some(&mut WalkHost)));
                run(&mut m, &mut sc, &mut vm, 2);
                assert_eq!(sc.is_playing(0x100), !(on && dead && !raised), "on {on}: a dead one's walk is over at once");
                let lies = [from.1[0] + 7.0, from.1[1] + 9.0, from.1[2]];
                if dies {
                    m.refs.entry(0xA00).or_default().dead = true;
                    if body {
                        m.fell_at(0xA00, from.0, lies);
                    }
                    run(&mut m, &mut sc, &mut vm, 1);
                    assert_eq!(sc.is_playing(0x100), !on, "on {on}: its death ends the action");
                }
                run(&mut m, &mut sc, &mut vm, 9);
                assert!(!sc.is_playing(0x100));
                let at = m.ref_place(0xA00).unwrap();
                let (gone, whole) = (dist3(at.1, from.1), dist3(end.1, from.1));
                match (on && !raised, dead, body) {
                    (true, true, _) => assert_eq!(at, from, "not moved"),
                    (true, _, true) => assert_eq!(at.1, lies, "where it fell"),
                    (true, ..) => assert!(gone > 0.1 * whole && gone < 0.7 * whole, "part of the way: {gone} of {whole}"),
                    _ => assert!(gone > 0.7 * whole, "on {on}: walked to the end, short of it by its radius and the room it keeps: {at:?}"),
                }
            }
        }
    }

    /// Two Travels of one actor: 0xBBB to 0xE00 (phase 0), then 0xAAA to 0xD00 (phase 1), the later one the earlier in the scene's list.
    struct TwoWalks;
    impl ScenePackages for TwoWalks {
        fn start(&mut self, _: u32, _: &[u32]) -> bool {
            false
        }
        fn status(&mut self, _: u32) -> PackageRun {
            PackageRun::Lost
        }
        fn end(&mut self, _: u32) {}
        fn travel(&mut self, _: u32, packages: &[u32]) -> Option<(u32, u32, f32)> {
            Some((packages[0], if packages[0] == 0xAAA { 0xD00 } else { 0xE00 }, 0.0))
        }
    }

    #[test]
    fn r1028_a_walk_that_replaces_one_under_way_goes_on_from_where_that_one_has_the_actor() {
        // MQ101Scene4: the first prisoner's SitTarget (action 41, phases 37-38) starts before his Travel to Marker6 (action 144, phases
        // 6-36, later in the list) ends, in one pass: his walk to the block began again where the Travel had begun (185 s, not 80)
        let text = "S 00000100 TestScene quest=00000002 flags=4\n\
SP 00000100 0 -\n\
SP 00000100 1 -\n\
SA 00000100 0 package alias=0 phases=1-1 flags=0 topic=- seconds=- packages=00000AAA id=1\n\
SA 00000100 1 package alias=0 phases=0-0 flags=0 topic=- seconds=- packages=00000BBB id=2\n\
SA 00000100 2 timer alias=0 phases=0-0 flags=0 topic=- seconds=2 packages=- id=3\n\
SPE 00000100 0 000000000000803f2602000000010000030000000000000000000000ffffffff\n"; // (phase 0 ends as its timer does, as phase 36 there)
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let secs = |on: bool, vm: &mut Vm| {
            let mut m = sit_model();
            m.scene_walk_on = on;
            Rc::make_mut(&mut m.world.refs).insert(0xE00, crate::model::Ref { cell: 0xC1, pos: [400.0, 0.0, 0.0], ..Default::default() });
            Rc::make_mut(&mut m.world.refs).get_mut(&0xD00).unwrap().pos = [800.0, 0.0, 0.0];
            let mut sc = Scenes::from_text(Rc::new(text.to_string()), None);
            sc.start(0x100);
            let n = (0..54 * 60).find(|_| {
                sc.update_with(&mut m, vm, 1.0 / 54.0, Some(&mut TwoWalks));
                !sc.is_playing(0x100)
            });
            n.map(|n| n as f32 / 54.0)
        };
        let (off, on) = (secs(false, &mut vm).unwrap(), secs(true, &mut vm).unwrap());
        println!("off {off:.1} s, on {on:.1} s");
        assert!((on - 800.0 / WALK).abs() < 1.0, "one way of 800 units, walked once: {on} s");
        assert!(off > on + 1.5, "SK_SCENE_WALK_ON=0: RED as before, the first walk's seconds are lost: {off} s");
    }

    struct EscortHost;
    impl ScenePackages for EscortHost {
        fn start(&mut self, _: u32, _: &[u32]) -> bool {
            false
        }
        fn status(&mut self, _: u32) -> PackageRun {
            PackageRun::Lost
        }
        fn end(&mut self, _: u32) {}
        fn escort(&mut self, _: u32, packages: &[u32]) -> Option<(u32, u32, f32, f32)> {
            (packages == [0xAAA]).then_some((0xAAA, 0xD00, 0.0, 512.0))
        }
        fn hold(&mut self, _: u32, _: &[u32]) -> Option<f32> {
            Some(6.0)
        }
    }

    #[test]
    fn round146_leg0_an_escort_walks_to_its_destination_waiting_for_the_party() {
        // mq-run round 146 (leg 0, batch-1130-1626/f4766bda, MQ101 160): MQ101DragonAttackScene1 phase 11's dunCGRalofToTowerMarker01a
        // (Escort 00023B73: Ralof leads the player up Helgen's tower to 000B2383, waiting within 512) on the server's Ralof was `hold`'s
        // 6 s stand-in: Ralof stood at the stair's foot for 10 minutes and the party stood beside him (the compass marks him). Now the
        // escort walks him there, its clock stopped while no player is near where the walk has him.
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let run = |m: &mut Model, sc: &mut Scenes, vm: &mut Vm, secs: f32| {
            for _ in 0..(54.0 * secs) as usize {
                sc.update_with(m, vm, 1.0 / 54.0, Some(&mut EscortHost));
            }
        };
        let at_dest = |m: &Model| m.ref_place(0xA00).is_some_and(|(_, p)| (p[0] - 400.0).abs() < 1.0);
        // the party beside him: the walk (400 units, ~5 s) and he is at the destination
        let mut m = sit_model();
        m.scene_actors = true;
        m.party = vec![(0xC1, [0.0, 50.0, 0.0])];
        let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
        sc.start(0x100);
        run(&mut m, &mut sc, &mut vm, 3.0);
        assert!(sc.is_playing(0x100), "walking");
        run(&mut m, &mut sc, &mut vm, 3.0);
        assert!(!sc.is_playing(0x100) && at_dest(&m), "escorted there: {:?}", m.events);
        // nobody within 512: he waits (the clock stands), and goes on once a player comes
        let mut m = sit_model();
        m.scene_actors = true;
        m.party = vec![(0xC1, [-2000.0, 0.0, 0.0])];
        sc.start(0x100);
        run(&mut m, &mut sc, &mut vm, 20.0);
        assert!(sc.is_playing(0x100) && !at_dest(&m), "waiting for the party");
        // (mq-run round 245) the waiting walk is listed where it has the actor (its start: the clock stood), with its wait distance
        let w = sc.escort_walks(&m);
        assert_eq!(w.len(), 1, "one escort walk: {w:?}");
        assert_eq!((w[0].0, w[0].2, w[0].3, w[0].5), (0x100, 0xA00, 0xC1, 512.0), "{w:?}");
        assert!(w[0].4[0].abs() < 1.0 && w[0].4[1].abs() < 1.0, "it stands at its start while no one comes: {w:?}");
        m.party = vec![(0xC1, [100.0, 0.0, 0.0])];
        run(&mut m, &mut sc, &mut vm, 6.0);
        assert!(!sc.is_playing(0x100) && at_dest(&m), "the party came: escorted there");
        // SK_SCENE_ESCORT=0: `hold`'s 6 s stand-in, the actor left where he stood (the run's failure)
        let mut m = sit_model();
        m.scene_actors = true;
        m.scene_escort = false;
        m.party = vec![(0xC1, [0.0, 50.0, 0.0])];
        sc.start(0x100);
        run(&mut m, &mut sc, &mut vm, 7.0);
        assert!(!sc.is_playing(0x100) && !at_dest(&m), "off: held 6 s, not walked");
    }

    #[test]
    fn round248_the_escorts_wait_is_the_engines_a_follower_ahead_never_holds_it_and_the_hysteresis() {
        // docs/re/AI.md 17.7 (BGSProcedureEscort 0x1404138B0, the wait test 0x140663D60): the escorter waits only for a follower behind
        // it and beyond W (+50 fAIEscortHysteresisWidth while it walks). Escort to 0xD00 (400,0,0) from (0,0,0), W 512.
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let run = |m: &mut Model, sc: &mut Scenes, vm: &mut Vm, secs: f32| {
            for _ in 0..(54.0 * secs) as usize {
                sc.update_with(m, vm, 1.0 / 54.0, Some(&mut EscortHost));
            }
        };
        let at_dest = |m: &Model| m.ref_place(0xA00).is_some_and(|(_, p)| (p[0] - 400.0).abs() < 1.0);
        let walked = |sc: &Scenes, m: &Model| sc.escort_walks(m).first().map_or(f32::MAX, |w| w.4[0]);
        for engine in [true, false] {
            // a player 600 away but ahead of him (200 from the destination): the engine walks on; the stand-in waits for him to come back
            let mut m = sit_model();
            m.scene_actors = true;
            m.escort_engine_wait = engine;
            m.party = vec![(0xC1, [600.0, 0.0, 0.0])];
            let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
            sc.start(0x100);
            run(&mut m, &mut sc, &mut vm, 8.0);
            assert_eq!(!sc.is_playing(0x100) && at_dest(&m), engine, "engine {engine}: a follower ahead");
            // a player 540 behind (between W and W + 50): walking, the engine's hysteresis lets him set off; the stand-in never does
            let mut m = sit_model();
            m.scene_actors = true;
            m.escort_engine_wait = engine;
            m.party = vec![(0xC1, [-540.0, 0.0, 0.0])];
            let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
            sc.start(0x100);
            run(&mut m, &mut sc, &mut vm, 3.0);
            let x = walked(&sc, &m);
            assert!(sc.is_playing(0x100), "engine {engine}: he waits once the follower is beyond W + 50");
            if engine {
                assert!(x > 1.0 && x < 30.0, "set off, stopped by ~22 units (562 from the follower): {x}");
            } else {
                assert!(x.abs() < 1.0, "the stand-in: never set off: {x}");
            }
            // stopped, the follower at 540 (beyond W, within W + 50 of where he stands) does not start him again; at 500 it does
            let held = walked(&sc, &m);
            m.party = vec![(0xC1, [held - 540.0, 0.0, 0.0])];
            run(&mut m, &mut sc, &mut vm, 2.0);
            assert!((walked(&sc, &m) - held).abs() < 0.5, "engine {engine}: stopped, W without the hysteresis holds him");
            m.party = vec![(0xC1, [held - 500.0, 0.0, 0.0])];
            run(&mut m, &mut sc, &mut vm, 1.0);
            assert!(walked(&sc, &m) > held + 1.0, "engine {engine}: within W, he walks on");
        }
    }

    /// (mq-run round 250) Interior cell 0xC1 with a wall along x = 200 from y = -inf to y = 300: a path between its sides goes round
    /// the wall's end (200, 300); on one side, straight. Elsewhere no navmesh.
    fn wall_nav() -> crate::model::NavPath {
        Rc::new(|w: u32, c: u32, a: [f32; 3], b: [f32; 3]| {
            ((w, c) == (0, 0xC1)).then(|| if (a[0] < 200.0) != (b[0] < 200.0) { vec![a, [200.0, 300.0, 0.0], b] } else { vec![a, b] })
        })
    }

    #[test]
    fn round250_an_escort_walks_the_navmesh_path_round_a_wall_and_waits_by_path_length() {
        // mq-run round 250: KeepScene2A's Hadvar escort (000B965E) walked a straight line through the keep's walls and never went
        // through trigger 000F778E (MQ101 368). The escort now walks the navmesh path (`Model::nav_walk`) at its pace, and the wait
        // test's "behind on the path" (docs/re/AI.md 17.7: both actors' Pathing lengths to the destination) is the path's.
        // Escort 0xA00 from (0,0,0) to 0xD00 (400,0,0), W 512; round the wall, (0,0)->(200,300)->(400,0) is 721 units.
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let run = |m: &mut Model, sc: &mut Scenes, vm: &mut Vm, secs: f32| {
            for _ in 0..(54.0 * secs) as usize {
                sc.update_with(m, vm, 1.0 / 54.0, Some(&mut EscortHost));
            }
        };
        let at_dest = |m: &Model| m.ref_place(0xA00).is_some_and(|(_, p)| (p[0] - 400.0).abs() < 1.0);
        let point = |sc: &Scenes, m: &Model| sc.escort_walks(m).first().map(|w| w.4);
        let model = |nav: bool, party: [f32; 3]| {
            let mut m = sit_model();
            m.scene_actors = true;
            m.escort_navmesh = nav;
            m.nav_path = Some(wall_nav());
            m.party = vec![(0xC1, party)];
            m
        };
        // the party beside the walk (a player 30 units off where it has him): round the wall's end, 721 units at 80.1 a second
        let mut m = model(true, [0.0, 0.0, 0.0]);
        let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
        sc.start(0x100);
        let mut seen_bend = false;
        for _ in 0..(54 * 7) {
            if let Some(p) = point(&sc, &m) {
                seen_bend |= p[1] > 150.0;
                m.party = vec![(0xC1, [p[0], p[1] - 30.0, 0.0])];
            }
            sc.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut EscortHost));
        }
        assert!(seen_bend, "the walk went round the wall (y > 150): {:?}", m.events);
        assert!(sc.is_playing(0x100), "721 units take ~9 s, not the straight line's 5 s");
        let p = point(&sc, &m).expect("walking");
        assert!(p[0] > 250.0 && p[1] > 100.0 && p[1] < 250.0, "~7 s in: past the wall's end (200, 300) on the way down: {p:?}");
        run(&mut m, &mut sc, &mut vm, 3.0);
        assert!(!sc.is_playing(0x100) && at_dest(&m), "escorted there: {:?}", m.events);
        assert!(m.events.iter().any(|e| e.contains("721 units on the navmesh")), "the walk's length is the path's: {:?}", m.events);
        // the wait test by path length, the destination moved to (2000,0,0) (path 361 + 1825 = 2185; the line 2000): a follower at
        // (199,-700) is 728 from him (beyond W + 50) and 1932 from the destination in a line (nearer than his 2000: ahead by the line),
        // but its path is round the wall's end (1000 + 1825 = 2825, longer than his 2185): behind on the path, so he waits for it
        for nav in [true, false] {
            let mut m = model(nav, [199.0, -700.0, 0.0]);
            Rc::make_mut(&mut m.world.refs).insert(0xD00, crate::model::Ref { cell: 0xC1, pos: [2000.0, 0.0, 0.0], ..Default::default() });
            let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
            sc.start(0x100);
            run(&mut m, &mut sc, &mut vm, 3.0);
            let p = point(&sc, &m).expect("walking");
            if nav {
                assert!(p[0].abs() < 1.0 && p[1].abs() < 1.0, "on: the follower is behind on the path: he waits at his start: {p:?}");
                // a follower ahead on the path (the destination's side, 200 from it, 1800 from him) lets him walk, round the wall
                m.party = vec![(0xC1, [1800.0, 0.0, 0.0])];
                run(&mut m, &mut sc, &mut vm, 2.0);
                let q = point(&sc, &m).expect("walking");
                assert!(q[1] > 50.0, "on: a follower ahead on the path: he walks, round the wall: {q:?}");
            } else {
                // (it sets off along the line, and stops once its own line to the destination is shorter than the follower's, ~68 in)
                assert!(p[0] > 30.0 && p[1].abs() < 1.0, "off: the straight line, the follower ahead by the line: walked: {p:?}");
            }
        }
        // the fallback: no path (a cell the navmesh does not cover) -- the straight line, said once
        let mut m = model(true, [0.0, 50.0, 0.0]);
        m.nav_path = Some(Rc::new(|_, _, _, _| None));
        let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
        sc.start(0x100);
        run(&mut m, &mut sc, &mut vm, 3.0);
        let p = point(&sc, &m).expect("walking");
        assert!(p[0] > 100.0 && p[1].abs() < 1.0, "no path: the straight line: {p:?}");
        assert_eq!(m.events.iter().filter(|e| e.contains("no navmesh path (no route on the navmesh): the straight line")).count(), 1, "{:?}", m.events);
        run(&mut m, &mut sc, &mut vm, 3.0);
        assert!(!sc.is_playing(0x100) && at_dest(&m), "escorted there on the line");
    }

    /// (r1158, SK_WALK_ARRIVES) with no body to wait for, a scene's Travel lasts as long as the way its actor's body would walk: round
    /// `wall_nav`'s wall 721 units, less the radius 64, at 80.1 a second 8.2 s; on the line (off, and with no way known) 4.2 s.
    #[test]
    fn r1158_a_travel_lasts_as_long_as_its_way() {
        let mut vm = Vm::new(Box::new(|_: &str| None));
        for (on, way) in [(true, true), (false, true), (true, false)] {
            let mut m = sit_model();
            m.travel_ends_in_radius = false;
            m.walk_arrives = on;
            m.walk_way = Some(if way { wall_nav() } else { Rc::new(|_, _, _, _| None) });
            let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
            sc.start(0x100);
            let mut ended = 0;
            for k in 1..=(54 * 12) {
                sc.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut WalkHost));
                if ended == 0 && !sc.is_playing(0x100) {
                    ended = k;
                }
            }
            let secs = ended as f32 / 54.0;
            let want = if on && way { 8.2 } else { 4.2 };
            assert!((secs - want).abs() < 0.3, "on {on}, a way {way}: {secs} s, not {want}");
        }
    }

    /// (r1158, SK_WALK_ARRIVES) A scene's walk ends when its body is there: a body 700 behind stops the walk's clock, one 200 short of the end
    /// keeps it from ending, one 40 short is there. A body that never comes: the alarm, once, and the clock ends it. Off: 4.2 s, wherever it is.
    #[test]
    fn r1158_a_walk_waits_for_its_body() {
        let mut vm = Vm::new(Box::new(|_: &str| None));
        for on in [true, false] {
            let run = |vm: &mut Vm, lag: &dyn Fn(f32) -> f32| {
                let mut m = sit_model();
                m.walk_arrives = on;
                m.walk_way = Some(Rc::new(|_, _, _, _| None));
                let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
                sc.start(0x100);
                let mut t = 0.0;
                while t < 60.0 && (t < 1.0 || sc.is_playing(0x100)) {
                    t += 1.0 / 54.0;
                    m.walk_lag.insert(0xA00, lag(t));
                    sc.update_with(&mut m, vm, 1.0 / 54.0, Some(&mut WalkHost));
                }
                (t, m.walk_log.iter().filter(|e| e.contains("WALK ALARM")).count())
            };
            let close = |got: (f32, usize), want: f32, alarms: usize, what: &str| assert!((got.0 - want).abs() < 0.3 && got.1 == alarms, "on {on}, {what}: {got:?}, not {want} s, {alarms} alarms");
            close(run(&mut vm, &|_| 40.0), 4.2, 0, "a body close behind");
            close(run(&mut vm, &|t| if (1.0..4.0).contains(&t) { 700.0 } else { 40.0 }), if on { 7.2 } else { 4.2 }, 0, "a body held up 3 s on the way");
            close(run(&mut vm, &|t| if t < 9.0 { 200.0 } else { 40.0 }), if on { 9.0 } else { 4.2 }, 0, "a body there at 9 s");
            close(run(&mut vm, &|_| 200.0), if on { 18.4 } else { 4.2 }, on as usize, "a body that never comes");
        }
    }

    /// (r1158, SK_SCENE_CUT_ON_WAY) a scene stopped with its actor on the way leaves him on it: 2 s in, 160 units up the wall's near side toward
    /// (200, 300), not on the line through the wall. With no way known he is where he began, for his body stood there. Off: on the line.
    #[test]
    fn r1158_a_stopped_scene_leaves_its_walker_on_his_way() {
        let mut vm = Vm::new(Box::new(|_: &str| None));
        for (on, way) in [(true, true), (true, false), (false, true)] {
            let mut m = sit_model();
            m.travel_ends_in_radius = false;
            m.walk_arrives = true;
            m.scene_cut_on_way = on;
            m.walk_way = Some(if way { wall_nav() } else { Rc::new(|_, _, _, _| None) });
            let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
            sc.start(0x100);
            for _ in 0..(54 * 2) {
                sc.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut WalkHost));
            }
            assert!(sc.is_playing(0x100));
            sc.stop(0x100, &mut m, &mut vm);
            let p = m.ref_place(0xA00).unwrap().1;
            let gone = (p[0] * p[0] + p[1] * p[1]).sqrt();
            match (on, way) {
                (true, true) => assert!((p[1] - p[0] * 1.5).abs() < 1.0 && gone > 140.0 && gone < 200.0, "on his way: {p:?}"),
                (true, false) => assert!(gone < 1.0, "no way: where he began: {p:?}"),
                _ => assert!(p[1].abs() < 0.1 && p[0] > 50.0, "off: on the line: {p:?}"),
            }
        }
    }

    /// (r1123, SK_TRAVEL_ENDS_IN_RADIUS) an actor a script moved to another space mid-walk is not fetched back by its walk's end (leg 13:
    /// Tullius 000198BA, moved to High Hrothgar while he walked round Solitude's map table). Off: it was.
    #[test]
    fn r1123_a_walks_end_does_not_fetch_back_an_actor_moved_to_another_space() {
        for on in [false, true] {
            let mut vm = Vm::new(Box::new(|_: &str| None));
            let mut m = sit_model();
            m.travel_ends_in_radius = on;
            Rc::make_mut(&mut m.world.cells).insert(0xC2, crate::model::CellData { interior: true, ..Default::default() });
            let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
            sc.start(0x100);
            let mut run = |m: &mut Model, sc: &mut Scenes, secs: f32| {
                for _ in 0..(54.0 * secs) as usize {
                    sc.update_with(m, &mut vm, 1.0 / 54.0, Some(&mut WalkHost));
                }
            };
            run(&mut m, &mut sc, 2.0);
            assert!(sc.is_playing(0x100) && m.place_in(0xA00, 0xC2, [5.0, 6.0, 7.0]), "walking, then moved");
            run(&mut m, &mut sc, 10.0);
            assert!(!sc.is_playing(0x100), "the action ends by its clock either way");
            assert_eq!(m.ref_place(0xA00).unwrap().0, if on { 0xC2 } else { 0xC1 });
            assert_eq!(m.commands.iter().any(|c| c.native == "ObjectReference.MoveTo" && c.target == 0xA00), !on, "and no game is told to");
        }
    }

    struct WalkHost;
    impl ScenePackages for WalkHost {
        fn start(&mut self, _: u32, _: &[u32]) -> bool {
            false
        }
        fn status(&mut self, _: u32) -> PackageRun {
            PackageRun::Lost
        }
        fn end(&mut self, _: u32) {}
        fn travel(&mut self, _: u32, packages: &[u32]) -> Option<(u32, u32, f32)> {
            (packages == [0xAAA]).then_some((0xAAA, 0xD00, 64.0))
        }
    }

    /// (r928; rows scenes::travel::owner-travel and scenes::sit::owner-seat-anim removed) No game's report holds or ends a scene's
    /// Travel or SitTarget: both end by the server's walk clock (400 units, ~5 s) with its MoveTo to every game, whatever
    /// `scene_actors` says; the model holds no report of an actor's place or seat to ask. The old code with `scene_actors` off waited for the owner game's report: at the destination
    /// (done at once), or walk + 60 s (mq-run rounds 53, 54, 102, 111; leg 9, 591c3c0e: a minute for each package on Esbern).
    #[test]
    fn r928_no_games_report_holds_or_ends_a_scenes_travel_or_seat() {
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let moved = |m: &Model| m.commands.iter().any(|c| c.native == "ObjectReference.MoveTo" && c.target == 0xA00);
        {
            for (seat, scene_actors) in [(false, true), (false, false), (true, true), (true, false)] {
                let what = format!("seat {seat}, scene_actors {scene_actors}");
                let mut m = sit_model();
                m.scene_actors = scene_actors;
                let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
                sc.start(0x100);
                let mut run = |m: &mut Model, sc: &mut Scenes, secs: f32| {
                    for _ in 0..(54.0 * secs) as usize {
                        let mut sit = SitHost;
                        let mut walk = WalkHost;
                        let h: &mut dyn ScenePackages = if seat { &mut sit } else { &mut walk };
                        sc.update_with(m, &mut vm, 1.0 / 54.0, Some(h));
                    }
                };
                run(&mut m, &mut sc, 2.0);
                assert!(sc.is_playing(0x100) && !moved(&m), "{what}: 2 s in, the server's walk is not done");
                run(&mut m, &mut sc, 4.0);
                assert!(!sc.is_playing(0x100), "{what}: the walk's clock ends it");
                assert!(moved(&m), "{what}: every game is told the server's place");
                assert_eq!(m.ref_place(0xA00).map(|p| p.1[0]), Some(if seat { 400.0 } else { 300.0 }), "{what}: the server has him at the seat, or the Travel's arrival radius (64, at least 100) short of its place (r1123)");
            }
        }
    }

    #[test]
    fn a_travel_away_from_the_sim_at_its_packages_run_takes_the_run() {
        // round 34's replay: Hadvar's run into the keep (MQ101HadvarToKeepMarker1, speed run) was walked at 80.1 a second, and
        // MQ101KeepIntroSceneA's 240 / 255 came 124 s after every game's. 800 units at NPC_Default_MT's run (370): ~2.2 s.
        let mut m = Model::default();
        m.quests.entry(2).or_default().running = true;
        m.quests.get_mut(&2).unwrap().fills.insert(0, 0xA00);
        Rc::make_mut(&mut m.world.cells).insert(0xC1, crate::model::CellData { interior: true, ..Default::default() });
        Rc::make_mut(&mut m.world.refs).insert(0xA00, crate::model::Ref { cell: 0xC1, pos: [0.0, 0.0, 0.0], ..Default::default() });
        Rc::make_mut(&mut m.world.refs).insert(0xD00, crate::model::Ref { cell: 0xC1, pos: [901.0, 0.0, 0.0], ..Default::default() });
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
        sc.start(0x100);
        for _ in 0..(54 * 3) {
            sc.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut RunHost));
        }
        assert!(!sc.is_playing(0x100), "the run took ~2.2 s (the walk would take ~10 s)");
        assert_eq!(m.ref_place(0xA00), Some((0xC1, [801.0, 0.0, 0.0])), "its Location's radius (100) short of it (r1123)");
    }

    /// (round 128) A host whose package for the action is an Activate of 0xD00 (MQ303GuardOpenGate's pull of the trap lever).
    struct ActHost;
    impl ScenePackages for ActHost {
        fn start(&mut self, _: u32, _: &[u32]) -> bool {
            false
        }
        fn status(&mut self, _: u32) -> PackageRun {
            PackageRun::Lost
        }
        fn end(&mut self, _: u32) {}
        fn activate(&mut self, _: u32, packages: &[u32]) -> Option<(u32, u32)> {
            (packages == [0xAAA]).then_some((0xAAA, 0xD00))
        }
    }

    #[test]
    fn an_activate_away_from_the_sim_walks_to_its_target_then_activates_it() {
        for on in [true, false] {
            let mut m = Model::default();
            m.scene_activate = on;
            m.quests.entry(2).or_default().running = true;
            m.quests.get_mut(&2).unwrap().fills.insert(0, 0xA00);
            Rc::make_mut(&mut m.world.cells).insert(0xC1, crate::model::CellData { interior: true, ..Default::default() });
            Rc::make_mut(&mut m.world.refs).insert(0xA00, crate::model::Ref { cell: 0xC1, pos: [0.0, 0.0, 0.0], ..Default::default() });
            Rc::make_mut(&mut m.world.refs).insert(0xD00, crate::model::Ref { cell: 0xC1, pos: [901.0, 0.0, 0.0], ..Default::default() });
            let mut vm = Vm::new(Box::new(|_: &str| None));
            let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
            sc.start(0x100);
            // (901 - ACTIVATE_REACH 150) at 80.1 a second: ~9.4 s
            for _ in 0..(54 * 8) {
                sc.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut ActHost));
            }
            let fired = |m: &Model| m.events.iter().any(|e| e.contains("activated 00000D00"));
            if on {
                assert!(sc.is_playing(0x100) && !fired(&m), "still walking at 8 s");
                for _ in 0..(54 * 3) {
                    sc.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut ActHost));
                }
                assert!(fired(&m), "activated at the walk's end: {:?}", m.events);
                assert!(!sc.is_playing(0x100), "the action done, the scene ends");
                assert_eq!(m.ref_place(0xA00), Some((0xC1, [0.0, 0.0, 0.0])), "no MoveTo onto the target");
            } else {
                assert!(!fired(&m), "off: no activation (the action ends as one with no package that applies)");
            }
        }
    }

    /// (round 237) An Activate package whose target is a quest alias (MQ101HadvarOpenGate 000BAC0D: `tgt=4,38`).
    struct AliasActHost;
    impl ScenePackages for AliasActHost {
        fn start(&mut self, _: u32, _: &[u32]) -> bool {
            false
        }
        fn status(&mut self, _: u32) -> PackageRun {
            PackageRun::Lost
        }
        fn end(&mut self, _: u32) {}
        fn activate_alias(&mut self, _: u32, packages: &[u32]) -> Option<(u32, u32)> {
            (packages == [0xAAA]).then_some((0xAAA, 5))
        }
    }

    #[test]
    fn round237_an_activate_on_an_alias_activates_its_fill_and_its_activate_children() {
        // mq-run round 237, leg 00c: Hadvar's MQ101HadvarOpenGate pulls alias 56 (the chain 00090A06), whose activate child is the
        // gate 00090A05 (default2StateActivator): the engine's ActivateRef activates the children first (ActivateRefChildren
        // 0x1402BA430), the gate flips open, and MQ101KeepIntroSceneA's phase 15 (the gate's isOpen == 1) ends. Here: alias 5 fills
        // 0xD00, its child 0xE00 (a shut gate) and 0xE00's child 0xF00 (placed open, doOnce) flip.
        for (alias_on, kids_on) in [(true, true), (false, true), (true, false)] {
            let mut m = Model::default();
            m.scene_activate = true;
            m.scene_activate_alias = alias_on;
            m.activate_children = kids_on;
            m.quests.entry(2).or_default().running = true;
            m.quests.get_mut(&2).unwrap().fills.insert(0, 0xA00);
            m.quests.get_mut(&2).unwrap().fills.insert(5, 0xD00);
            Rc::make_mut(&mut m.world.cells).insert(0xC1, crate::model::CellData { interior: true, ..Default::default() });
            for (r, x) in [(0xA00u32, 0.0f32), (0xD00, 901.0), (0xE00, 1000.0), (0xF00, 1100.0)] {
                Rc::make_mut(&mut m.world.refs).insert(r, crate::model::Ref { cell: 0xC1, pos: [x, 0.0, 0.0], ..Default::default() });
            }
            m.world.activate_parents.insert(0xE00, vec![0xD00]);
            m.world.activate_parents.insert(0xF00, vec![0xE00]);
            m.world.scripts.insert(0xE00, vec!["default2StateActivator".into()]);
            m.world.scripts.insert(0xF00, vec!["default2StateActivator".into()]);
            let mut props = BTreeMap::new();
            props.insert("isopen".to_string(), crate::vm::Value::boolean(true));
            props.insert("doonce".to_string(), crate::vm::Value::boolean(true));
            m.world.props.entry(0xF00).or_default().insert("default2stateactivator".into(), props);
            let mut vm = Vm::new(Box::new(|_: &str| None));
            let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
            sc.start(0x100);
            for _ in 0..(54 * 12) {
                sc.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut AliasActHost));
            }
            let fired = m.events.iter().any(|e| e.contains("activated 00000D00"));
            let open = |m: &Model, r: u32| m.quest_vars.get(&(r, "::isopen_var".to_string())).copied();
            if !alias_on {
                assert!(!fired, "alias targets off: nothing activated");
                assert!(m.act2_flips.is_empty());
                continue;
            }
            assert!(fired, "the alias's fill activated: {:?}", m.events);
            if kids_on {
                assert_eq!(open(&m, 0xE00), Some(1.0), "the shut gate child opens");
                assert_eq!(open(&m, 0xF00), Some(0.0), "the grandchild, placed open, shuts");
                assert_eq!(m.act2_flips, vec![(0xF00, false, 0xE00), (0xE00, true, 0xD00)], "the child's children first (the engine's order)");
                // a second activation: the gate flips back; the doOnce grandchild stays
                m.act2_flips.clear();
                crate::host::activate_ref(&mut m, &mut vm, 0xD00, 0xA00);
                assert_eq!(open(&m, 0xE00), Some(0.0));
                assert_eq!(open(&m, 0xF00), Some(0.0), "doOnce: activated once only");
                assert_eq!(m.act2_flips, vec![(0xE00, false, 0xD00)]);
            } else {
                assert_eq!(open(&m, 0xE00), None, "children off: the target's own OnActivate only");
                assert!(m.act2_flips.is_empty());
            }
        }
    }

    #[test]
    fn round160_a_party_trip_moves_a_scenes_walk_away_from_the_sim_on() {
        // mq-run round 160, leg 09: MQ203RemansWallScene's phase 4 held on Delphine's MQ203DelphineLightRightSconce (an Activate,
        // ~92 000 units from where the story had her) while the party's trips moved the clock hours on: her walk kept its own clock.
        // A trip of 8 s of the actor's time ends a 9.4 s walk 1 s in; without `jump` it is still walking.
        for jump in [true, false] {
            let mut m = Model::default();
            m.scene_activate = true;
            m.quests.entry(2).or_default().running = true;
            m.quests.get_mut(&2).unwrap().fills.insert(0, 0xA00);
            Rc::make_mut(&mut m.world.cells).insert(0xC1, crate::model::CellData { interior: true, ..Default::default() });
            Rc::make_mut(&mut m.world.refs).insert(0xA00, crate::model::Ref { cell: 0xC1, pos: [0.0, 0.0, 0.0], ..Default::default() });
            Rc::make_mut(&mut m.world.refs).insert(0xD00, crate::model::Ref { cell: 0xC1, pos: [901.0, 0.0, 0.0], ..Default::default() });
            let mut vm = Vm::new(Box::new(|_: &str| None));
            let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
            sc.start(0x100);
            for _ in 0..54 {
                sc.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut ActHost));
            }
            if jump {
                assert_eq!(sc.jump(8.0), vec![(0x100, 0xA00)], "the walk moved on");
            }
            for _ in 0..27 {
                sc.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut ActHost));
            }
            let fired = m.events.iter().any(|e| e.contains("activated 00000D00"));
            assert_eq!(fired, jump, "the trip's time ends the walk ({jump})");
        }
    }

    /// A host whose package for the action is another procedure (Alduin's perch-shout): `travel` has none, `hold` keeps it 6 s.
    struct HoldHost;
    impl ScenePackages for HoldHost {
        fn start(&mut self, _: u32, _: &[u32]) -> bool {
            false
        }
        fn status(&mut self, _: u32) -> PackageRun {
            PackageRun::Lost
        }
        fn end(&mut self, _: u32) {}
        fn hold(&mut self, _: u32, packages: &[u32]) -> Option<f32> {
            (packages == [0xAAA]).then_some(6.0)
        }
    }

    /// The inn's sim (space 0xC1): `start` takes any actor it drives, and its tree for the package never completes (MQ106DelphineToHiding
    /// 0004E837 run in the inn while Delphine was at the burial mound: `its tree failed; it starts again`). Its hold is 6 s.
    struct InnHost {
        started: u32,
    }
    impl ScenePackages for InnHost {
        fn sim_space(&self) -> Option<u32> {
            Some(0xC1)
        }
        fn start(&mut self, _: u32, _: &[u32]) -> bool {
            self.started += 1;
            true
        }
        fn status(&mut self, _: u32) -> PackageRun {
            PackageRun::Running
        }
        fn end(&mut self, _: u32) {}
        fn hold(&mut self, _: u32, packages: &[u32]) -> Option<f32> {
            (packages == [0xAAA]).then_some(6.0)
        }
    }

    #[test]
    fn a_package_action_for_an_actor_the_story_has_outside_the_sims_space_runs_away_from_it() {
        // mq-run round 64, leg 6 (batch-1127-2005): MQ106AlduinScene 00032DA3 phase 5 waited to the cap on Delphine's package, which the
        // inn's sim ran while the story had her at the mound in Tamriel
        let play = |space: u32| {
            let mut m = Model::default();
            m.quests.entry(2).or_default().running = true;
            m.quests.get_mut(&2).unwrap().fills.insert(0, 0xA00);
            Rc::make_mut(&mut m.world.cells).insert(0xC1, crate::model::CellData { interior: true, ..Default::default() });
            Rc::make_mut(&mut m.world.cells).insert(0xC2, crate::model::CellData { interior: true, ..Default::default() });
            Rc::make_mut(&mut m.world.refs).insert(0xA00, crate::model::Ref { cell: space, pos: [0.0, 0.0, 0.0], ..Default::default() });
            let mut vm = Vm::new(Box::new(|_: &str| None));
            let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
            sc.start(0x100);
            let mut host = InnHost { started: 0 };
            for _ in 0..(54 * 8) {
                sc.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut host));
            }
            (host.started, sc.is_playing(0x100))
        };
        // in the sim's space: the sim runs it (and, its tree never completing, the scene waits, as the sim says)
        let (started, playing) = play(0xC1);
        assert!(started >= 1 && playing, "in the inn the sim's package runs the action");
        // in another space: never the sim's; the away rule's hold ends it
        let (started, playing) = play(0xC2);
        assert_eq!(started, 0, "the sim never takes an actor the story has elsewhere");
        assert!(!playing, "the hold's 6 s passed: the action and the phase are done");
    }

    #[test]
    fn a_package_action_away_from_the_sim_that_is_not_a_travel_lasts_its_hold_not_one_tick() {
        // mq-run round 17, leg 0: scene 000AA7DF phase 9 waits for Alduin's package action; ended at once, MQ101 140 (a 3 s fade)
        // and 150 (the move) went out within 120 ms. Held, the phase lasts the stand-in, longer than the fade.
        let mut m = Model::default();
        m.quests.entry(2).or_default().running = true;
        m.quests.get_mut(&2).unwrap().fills.insert(0, 0xA00);
        Rc::make_mut(&mut m.world.cells).insert(0xC1, crate::model::CellData { interior: true, ..Default::default() });
        Rc::make_mut(&mut m.world.refs).insert(0xA00, crate::model::Ref { cell: 0xC1, pos: [0.0, 0.0, 0.0], ..Default::default() });
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
        sc.start(0x100);
        let mut host = HoldHost;
        for _ in 0..(54 * 5) {
            sc.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut host));
        }
        assert!(sc.is_playing(0x100), "5 s in: the action still holds (it ended at once before)");
        for _ in 0..(54 * 2) {
            sc.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut host));
        }
        assert!(!sc.is_playing(0x100), "past 6 s: done, the phase with it");
        assert!(m.commands.is_empty(), "the actor is not moved (it stays where it is)");
        // a host with no hold (no package applies, or --no-scene-walks): the action ends at once, as before
        let mut sc2 = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
        sc2.start(0x100);
        struct NoHost;
        impl ScenePackages for NoHost {
            fn start(&mut self, _: u32, _: &[u32]) -> bool {
                false
            }
            fn status(&mut self, _: u32) -> PackageRun {
                PackageRun::Lost
            }
            fn end(&mut self, _: u32) {}
        }
        for _ in 0..27 {
            sc2.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut NoHost));
        }
        assert!(!sc2.is_playing(0x100), "no hold: over within half a second");
    }

    /// A non-repeatable Patrol away from the sim (mq-run round 37, MQ101CaptainPatroltoMarker7): done when the walk along its route would
    /// be (to the start, then link by link to its end), and the actor is at the last node. Old code: held 6 s, the actor left where it was.
    #[test]
    fn a_patrol_away_from_the_sim_walks_its_route_to_the_end() {
        struct PatrolHost;
        impl ScenePackages for PatrolHost {
            fn start(&mut self, _: u32, _: &[u32]) -> bool {
                false
            }
            fn status(&mut self, _: u32) -> PackageRun {
                PackageRun::Lost
            }
            fn end(&mut self, _: u32) {}
            fn patrol(&mut self, _: u32, packages: &[u32]) -> Option<(u32, u32, f32)> {
                (packages == [0xAAA]).then_some((0xAAA, 0xD00, 0.0))
            }
        }
        let mut m = Model::default();
        m.quests.entry(2).or_default().running = true;
        m.quests.get_mut(&2).unwrap().fills.insert(0, 0xA00);
        Rc::make_mut(&mut m.world.cells).insert(0xC1, crate::model::CellData { interior: true, ..Default::default() });
        let refs = Rc::make_mut(&mut m.world.refs);
        refs.insert(0xA00, crate::model::Ref { cell: 0xC1, pos: [0.0, 0.0, 0.0], ..Default::default() });
        // the route: D00 -> D01 -> D02 (no link: the end); 400 + 400 + 400 = 1200 units at 80.1 a second: ~15 s
        refs.insert(0xD00, crate::model::Ref { cell: 0xC1, pos: [400.0, 0.0, 0.0], links: vec![(0, 0xD01)], ..Default::default() });
        refs.insert(0xD01, crate::model::Ref { cell: 0xC1, pos: [800.0, 0.0, 0.0], links: vec![(0, 0xD02)], ..Default::default() });
        refs.insert(0xD02, crate::model::Ref { cell: 0xC1, pos: [1200.0, 0.0, 0.0], ..Default::default() });
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
        sc.start(0x100);
        let mut host = PatrolHost;
        for _ in 0..(54 * 14) {
            sc.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut host));
        }
        assert!(sc.is_playing(0x100), "still on its route at 14 s");
        for _ in 0..(54 * 2) {
            sc.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut host));
        }
        assert!(!sc.is_playing(0x100), "the route took ~15 s: done");
        assert_eq!(m.ref_place(0xA00), Some((0xC1, [1200.0, 0.0, 0.0])), "the actor is at the route's last node");
    }

    #[test]
    fn a_travel_cut_short_leaves_the_actor_where_its_walk_had_got_to() {
        // mq-run round 38 (scene 0004679B's stop cut FortGuard1's Travel to Marker5): a script stops the scene 5 s into a ~10 s walk; the
        // engine re-evaluates the actor's package where it stands (docs/re/AI.md 16, 4.4), so the server has it half way, on the line to
        // the destination; nothing is sent. Old code: left where the walk began (0, 0, 0).
        let mut m = Model::default();
        m.quests.entry(2).or_default().running = true;
        m.quests.get_mut(&2).unwrap().fills.insert(0, 0xA00);
        Rc::make_mut(&mut m.world.cells).insert(0xC1, crate::model::CellData { interior: true, ..Default::default() });
        Rc::make_mut(&mut m.world.refs).insert(0xA00, crate::model::Ref { cell: 0xC1, pos: [0.0, 0.0, 0.0], ..Default::default() });
        Rc::make_mut(&mut m.world.refs).insert(0xD00, crate::model::Ref { cell: 0xC1, pos: [901.0, 0.0, 0.0], ..Default::default() });
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
        sc.start(0x100);
        let mut host = AwayHost;
        for _ in 0..(54 * 5) {
            sc.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut host));
        }
        assert!(sc.is_playing(0x100), "walking at 5 s");
        sc.stop(0x100, &mut m, &mut vm);
        let (space, p) = m.ref_place(0xA00).expect("its place");
        // 801 units' walk at 80.1 a second (~10 s): ~50% of the 801 to where it ends (r1123: the radius, 100, short of the 901)
        assert!(space == 0xC1 && (p[0] - 400.0).abs() < 40.0 && p[1].abs() < 1.0, "half way: {p:?} (old code: 0)");
        assert!(m.commands.is_empty(), "the server's own knowledge: no MoveTo");
    }

    #[test]
    fn a_travel_away_from_the_sim_completes_after_its_walk() {
        let mut m = Model::default();
        m.quests.entry(2).or_default().running = true;
        m.quests.get_mut(&2).unwrap().fills.insert(0, 0xA00);
        Rc::make_mut(&mut m.world.cells).insert(0xC1, crate::model::CellData { interior: true, ..Default::default() });
        Rc::make_mut(&mut m.world.cells).insert(0xC2, crate::model::CellData { interior: true, ..Default::default() });
        Rc::make_mut(&mut m.world.refs).insert(0xA00, crate::model::Ref { cell: 0xC1, pos: [0.0, 0.0, 0.0], ..Default::default() });
        Rc::make_mut(&mut m.world.refs).insert(0xD00, crate::model::Ref { cell: 0xC1, pos: [901.0, 0.0, 0.0], ..Default::default() });
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
        sc.start(0x100);
        let mut host = AwayHost;
        // 900 - 100 (the destination's radius) = 800 units at 80.1 a second: ~10 s
        for _ in 0..(54 * 9) {
            sc.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut host));
        }
        assert!(sc.is_playing(0x100), "still walking at 9 s");
        assert!(m.commands.is_empty(), "nobody is moved before the walk is done");
        for _ in 0..(54 * 2) {
            sc.update_with(&mut m, &mut vm, 1.0 / 54.0, Some(&mut host));
        }
        assert!(!sc.is_playing(0x100), "the walk took ~10 s: the action is done and the phase with it");
        assert_eq!(m.ref_place(0xA00), Some((0xC1, [801.0, 0.0, 0.0])), "the story's conditions read the actor where its walk ends, the radius (100) short of the destination (r1123)");
        assert!(m.commands.iter().any(|c| c.native == "ObjectReference.MoveTo" && c.target == 0xA00), "every game is told where it is");
        // another space: the straight line can't measure a walk through a load door; the action ends (no package that applies)
        let mut m2 = m.clone();
        m2.ref_pos.clear();
        m2.ref_cell.clear();
        Rc::make_mut(&mut m2.world.refs).get_mut(&0xD00).unwrap().cell = 0xC2;
        m2.commands.clear();
        sc.start(0x100);
        sc.update_with(&mut m2, &mut vm, 1.0 / 54.0, Some(&mut host));
        sc.update_with(&mut m2, &mut vm, 1.0 / 54.0, Some(&mut host));
        sc.update_with(&mut m2, &mut vm, 1.0 / 54.0, Some(&mut host));
        assert!(m2.commands.is_empty(), "no MoveTo for a walk the server can't measure");
        // through a load door (load_doors.txt): to the door (100), out the other side at 0, on to the destination (901) less its
        // radius: 901 units, ~11.2 s
        let mut m3 = m2.clone();
        Rc::make_mut(&mut m3.world.refs).insert(0xE01, crate::model::Ref { cell: 0xC2, pos: [0.0, 0.0, 0.0], ..Default::default() });
        assert_eq!(m3.load_doors("LD 00000E00 000000C1 100 0 0 00000E01 0 0 0\n"), 1);
        let mut sc3 = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
        sc3.start(0x100);
        for _ in 0..(54 * 10) {
            sc3.update_with(&mut m3, &mut vm, 1.0 / 54.0, Some(&mut host));
        }
        assert!(m3.commands.is_empty(), "still on the way at 10 s");
        for _ in 0..(54 * 2) {
            sc3.update_with(&mut m3, &mut vm, 1.0 / 54.0, Some(&mut host));
        }
        assert_eq!(m3.ref_place(0xA00), Some((0xC2, [801.0, 0.0, 0.0])), "through the door, to the radius (100) short of the destination (r1123)");
    }

    /// (r627) A CREATED actor (an alias's Create Reference: no placement in the export) walks a scene's Travel from where it was made,
    /// through a load door, like a placed one. MQ201EscapeScene's EnterRoom travels: the escape guards FD0000E0 / FD0000E1 made at
    /// alias 77's marker in the barracks walk down to the dungeon. Before r627 `Model::ref_place` had no place for a created reference,
    /// the action ended at once and the guard stayed at its marker in the other cell (`created_place` off: that gap, asserted below).
    #[test]
    fn a_created_actor_walks_a_scenes_travel_from_where_it_was_made_through_a_door() {
        const GUARD: u32 = 0xFD00_00E0;
        let build = |on: bool| {
            let mut m = Model::default();
            m.created_place = on;
            m.quests.entry(2).or_default().running = true;
            m.quests.get_mut(&2).unwrap().fills.insert(0, GUARD);
            Rc::make_mut(&mut m.world.cells).insert(0xC1, crate::model::CellData { interior: true, ..Default::default() });
            Rc::make_mut(&mut m.world.cells).insert(0xC2, crate::model::CellData { interior: true, ..Default::default() });
            // the create-at marker in the barracks (C1), the destination in the dungeon (C2), the door between
            Rc::make_mut(&mut m.world.refs).insert(0xA77, crate::model::Ref { cell: 0xC1, pos: [0.0, 0.0, 0.0], ..Default::default() });
            Rc::make_mut(&mut m.world.refs).insert(0xD00, crate::model::Ref { cell: 0xC2, pos: [901.0, 0.0, 0.0], ..Default::default() });
            Rc::make_mut(&mut m.world.refs).insert(0xE01, crate::model::Ref { cell: 0xC2, pos: [0.0, 0.0, 0.0], ..Default::default() });
            assert_eq!(m.load_doors("LD 00000E00 000000C1 100 0 0 00000E01 0 0 0\n"), 1);
            m.created.insert(GUARD, crate::model::Created { base: 0x683A5, at: 0xA77, quest: 2, at_alias: -1 });
            m.refs.entry(GUARD).or_default().enabled = true;
            m
        };
        let run = |m: &mut Model| {
            let mut vm = Vm::new(Box::new(|_: &str| None));
            let mut sc = Scenes::from_text(Rc::new(WALK_SCENE.to_string()), None);
            sc.start(0x100);
            let mut host = AwayHost;
            for _ in 0..(54 * 14) {
                sc.update_with(m, &mut vm, 1.0 / 54.0, Some(&mut host));
            }
            sc.is_playing(0x100)
        };
        let mut m = build(true);
        assert_eq!(m.ref_place(GUARD), Some((0xC1, [0.0, 0.0, 0.0])), "made at its marker: the server knows where it stands");
        assert!(!run(&mut m), "the walk (~11 s) is done");
        assert_eq!(m.ref_place(GUARD), Some((0xC2, [801.0, 0.0, 0.0])), "through the door, to the radius (100) short of the destination (r1123)");
        assert!(m.commands.iter().any(|c| c.native == "ObjectReference.MoveTo" && c.target == GUARD), "every game is told where it is");
        let mut off = build(false);
        assert_eq!(off.ref_place(GUARD), None, "off: the old gap (no place for a created reference)");
        run(&mut off);
        assert!(off.commands.is_empty(), "off: the action ended with the guard left at its marker");
    }

    #[test]
    fn the_story_reads_a_live_actor_where_its_owner_has_it() {
        // MQ104FortAttackScene phase 6: GetDistance(dragon, FortCenterMarker) < 8000. Mirmulnir's record places him in the sky 24 km
        // south; the games had him at the tower and the phase never ended (mq-run round 9, leg 4)
        let mut m = Model::default();
        Rc::make_mut(&mut m.world.cells).insert(0xC3, crate::model::CellData { interior: false, world: 0x3C, ..Default::default() });
        Rc::make_mut(&mut m.world.cells).insert(0xC4, crate::model::CellData { interior: true, ..Default::default() });
        Rc::make_mut(&mut m.world.refs).insert(0x5A6CA, crate::model::Ref { cell: 0xC3, pos: [7795.6, -37461.7, 5697.3], ..Default::default() });
        Rc::make_mut(&mut m.world.refs).insert(0xD907C, crate::model::Ref { cell: 0xC3, pos: [459.5, -14631.4, -5003.1], ..Default::default() });
        Rc::make_mut(&mut m.world.refs).insert(0xB00, crate::model::Ref { cell: 0xC4, pos: [0.0, 0.0, 0.0], ..Default::default() });
        let d = |m: &Model, a: u32, b: u32| {
            let (p, q) = (m.ref_place(a).unwrap().1, m.ref_place(b).unwrap().1);
            ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt()
        };
        assert!(d(&m, 0x5A6CA, 0xD907C) > 8000.0, "at its placement the dragon is far from the fort");
        // the owner's report: at the tower, in Tamriel; and an actor reported in another space than the story's stays put
        let n = m.set_server_bodies(&[(0x5A6CA, 0x3C, [883.0, -17761.0, -5498.0]), (0xB00, 0x3C, [5.0, 5.0, 5.0]), (0xD907C, 0, [1.0, 1.0, 1.0])]);
        assert_eq!(n, 1);
        assert!(d(&m, 0x5A6CA, 0xD907C) < 8000.0, "the story reads him where the games have him");
        assert_eq!(m.ref_place(0xB00), Some((0xC4, [0.0, 0.0, 0.0])), "a space change is the story's own, not a report's");
    }

    /// A dialogue action is done when the engine would have said the line (SkyrimVR.exe 0x1405F1980: the voice file's length plus
    /// 0.25 s), not the next frame: the execution scene's lines (MQ101 84/85/90/100) ended at once on the server, so its phases
    /// raced ahead of every game's or waited on the host's report (mq-run round 34).
    const LINE_SCENE: &str = "S 00000100 TestScene quest=00000002 flags=4\n\
SP 00000100 0 -\n\
SA 00000100 0 dialogue alias=0 phases=0-0 flags=0 topic=00000300 seconds=- packages=- id=1\n";
    const LINE_DIALOGUE: &str = "Q 00000002 TestQuest flags=0 priority=0\n\
D 00000300 T quest=00000002 branch=00000000 cat=0 subtype=0 snam=CUST flags=0 priority=50\n\
I 00000301 00000300 flags=0 reset=0 shared=00000000 choices=- deleted=0 responses=1\n";

    #[test]
    fn a_packages_speed_byte_moves_at_the_engines_pace() {
        // 0x140645290 -> 0x1405EA010 -> 0x140870070 with Skyrim.esm's interpolations (jog 0.65, fast walk 0.15)
        assert_eq!(package_pace(0), WALK);
        assert_eq!(package_pace(2), RUN);
        assert!((package_pace(1) - 268.535).abs() < 0.01, "jog {}", package_pace(1));
        assert!((package_pace(3) - 123.585).abs() < 0.01, "fast walk {} (old code: the walk, 80.1)", package_pace(3));
        let ls = parse_line_secs("L 00000301 3.200 voice=3.200 text=1.250 responses=1 types=2\nT 00000301 00000C00=1.100 00000C01=3.200\n");
        assert_eq!(ls.secs(0x301, 0xC00), 1.1);
        assert_eq!(ls.secs(0x301, 0xD00), 3.2, "a voice type with no file of its own: the info's");
        assert_eq!(ls.secs(0x999, 0), LINE_SECS_UNLISTED);
    }

    #[test]
    fn a_scenes_line_lasts_the_engines_speech_time() {
        let d = Rc::new(Dialogue::parse(LINE_DIALOGUE).unwrap());
        let setup = || {
            let mut m = Model::default();
            m.quests.entry(2).or_default().running = true;
            m.quests.get_mut(&2).unwrap().fills.insert(0, 0xA00);
            m
        };
        // the export: info 00000301 takes 3.2 s (a 2.95 s voice file + 0.25)
        let mut m = setup();
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(LINE_SCENE.to_string()), Some(d.clone()));
        assert_eq!(sc.set_line_secs("# voice_export.py\nL 00000301 3.200 voice=3.200 text=1.250 responses=1 types=1\n"), 1);
        assert!(sc.start(0x100));
        frames(&mut sc, &mut m, &mut vm, 54 * 3);
        assert!(sc.is_playing(0x100), "3 s in: the line is still being said");
        assert_eq!(m.scene_actions.get(&(0x100, 1)), Some(&false), "IsSceneActionComplete is false while it is said");
        frames(&mut sc, &mut m, &mut vm, 30);
        assert!(!sc.is_playing(0x100), "past 3.2 s: said, the phase and the scene end");
        assert_eq!(m.scene_actions.get(&(0x100, 1)), Some(&true));
        // the speaker's own voice type (its NPC record's VTCK): 0xA00 is an ACHR of NPC 0xB00, voice type 0xC00, whose file is 1.1 s
        let mut m = setup();
        let mut refs = BTreeMap::new();
        refs.insert(0xA00, crate::model::Ref { base: 0xB00, ..Default::default() });
        m.world.refs = Rc::new(refs);
        m.world.npcs.insert(0xB00, crate::model::Npc { voice: 0xC00, ..crate::model::Npc::default() });
        let mut sc = Scenes::from_text(Rc::new(LINE_SCENE.to_string()), Some(d.clone()));
        sc.set_line_secs("L 00000301 3.200 voice=3.200 text=1.250 responses=1 types=2\nT 00000301 00000C00=1.100 00000C01=3.200\n");
        sc.start(0x100);
        frames(&mut sc, &mut m, &mut vm, 54 + 30);
        assert!(!sc.is_playing(0x100), "past 1.1 s: said in the speaker's voice type (old code: the longest type's 3.2 s)");
        // an info the export does not list: the engine's no-voice time for 20 characters (20 x 0.15 + 0.5 = 3.5 s, Skyrim.esm's GMSTs)
        let mut m = setup();
        let mut sc = Scenes::from_text(Rc::new(LINE_SCENE.to_string()), Some(d.clone()));
        sc.set_line_secs("L 00000999 9.000 voice=9.000 text=1.250 responses=1 types=1\n");
        sc.start(0x100);
        frames(&mut sc, &mut m, &mut vm, 54 * 3);
        assert!(sc.is_playing(0x100), "3 s in: still said");
        frames(&mut sc, &mut m, &mut vm, 40);
        assert!(!sc.is_playing(0x100), "past 3.5 s: said");
        // no export (the model gym): said at once, as before
        let mut m = setup();
        let mut sc = Scenes::from_text(Rc::new(LINE_SCENE.to_string()), Some(d));
        sc.start(0x100);
        frames(&mut sc, &mut m, &mut vm, 12);
        assert!(!sc.is_playing(0x100), "no speech times: done within a few frames (0.2 s)");
    }

    #[test]
    fn a_scene_stops_with_its_quest() {
        let mut m = Model::default();
        m.quests.entry(2).or_default().running = true;
        let mut vm = Vm::new(Box::new(|_: &str| None));
        let mut sc = Scenes::from_text(Rc::new(SCENE.to_string()), None);
        sc.start(0x100);
        frames(&mut sc, &mut m, &mut vm, 5);
        m.quests.get_mut(&2).unwrap().running = false;
        frames(&mut sc, &mut m, &mut vm, 2);
        assert!(!sc.is_playing(0x100));
    }
}
