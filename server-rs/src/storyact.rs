//! What a story stage's lever pull drives, as the server's own facts (docs/design/state-pipeline.md §5, docs/coop-hazards/MQ.md class 7).
//!
//! A quest alias with `defaultSetStageAliasScript` (TriggerType 0, OnActivate) sets its stage when its reference is activated. The
//! engine also activates that reference's activate children (XAPR), and a two-state activator child (`default2StateActivator` and its
//! kin: a gate, a portcullis, a bridge) flips from its starting state. Helgen Keep: Hadvar pulls KeepLever2 (MQ101 alias 133, ref
//! 00047CC0) for stage 268; its children are the MQ101 gate 000B35AF and the post-MQ101 portcullis 000F823A. That pull happened in one
//! game only (where Hadvar's AI ran), so that game's save has the portcullis open and the others' have it shut, and with no fact in the
//! ledger every game showed its own save (batch-1109-0314: the host open, Bjorn and Freya pushing against it for the whole cap).
//!
//! The server is the authority: a stage it has (set now, or done in the campaign's ledger) is the lever's pull, so the server sets the
//! children's `act2` facts itself (`Pipe::set_authority`): ledgered, replayed to every game on join, shown from the first frame.
//! The rules come from the game data the story already loads: bindings.txt (alias scripts and their forced references) and world.txt
//! (scripts, their `isOpen` property, and the XA activate-parent lines).

use crate::papyrus::model::Model;
use std::collections::BTreeMap;

/// The scripts whose OnActivate flips a two-state activator (Quests.cpp `TwoStateOpen` binds the same three).
pub const TWO_STATE: [&str; 3] = crate::papyrus::model::TWO_STATE;
/// The alias script that sets its `stage` when its reference is activated (TriggerType 0).
pub const SET_STAGE_ON_ACTIVATE: &str = "defaultsetstagealiasscript";
/// The reference script that does the same for the reference it is on: its state `waitingForPlayer`'s OnActivate sets `myQuest`'s `stage`
/// once and goes to `hasBeenTriggered` (defaultsetstageactscript.pex).
pub const SET_STAGE_ACT: &str = "defaultsetstageactscript";

/// `SK_RESTORE_REF_LEVERS`: a restore tells what the levers with a script of their own drive (`Rules::at_restore`), not only the levers
/// a quest alias names. Leg 00's section 485-550 starts at MQ101 490 with Helgen Keep's bridge 000945B8 raised in every save and lowered
/// on the server, and no game was told: its lever 000945B9 carries `defaultSetStageActSCRIPT`, and no alias of MQ101 names it.
fn restore_ref_levers_on() -> bool {
    std::env::var("SK_RESTORE_REF_LEVERS").map_or(true, |v| v.trim() != "0") // (bench gate-gone-server, 12-28) default on; 0: the aliases' levers only, as before
}

/// (mq-run round 324, `SK_ACT2_VM_OWNS`) A two-state activator the server's VM flipped by a script's own `Activate` (sk-papyrus
/// `Model::script_activates_two_state`; the pillar puzzle's lever and pillars on Bleak Falls Barrow's gate 0003B9F1,
/// docs/re/INTERACTION.md section 14): the server tells every game the new state as its own fact, by both paths a game may take a
/// two-state activator's state from -- the state pipeline's `act2` (`Pipe::set_vm_owned`: ledgered, replayed on join) and the legacy
/// world `SetOpen` (`Shared::set_by_vm`: held, replayed on join; the games whose `[Experimental] StatePipeAct2` is 0 use this one).
/// The same value by both is the same state: setting it twice changes nothing. From now on the reference is VM-driven in both: a
/// game's report of another value with no player's use behind it goes back to that game alone.
/// Returns the pipeline's sets (for everyone), the world `SetOpen` to send every game, and a line for the log.
pub fn vm_flip(pipe: Option<&mut crate::statepipe::Pipe>, shared: &mut crate::world::Shared, subject: u32, open: bool, now: f64, cell: u32, space: u32) -> (Vec<crate::statepipe::Out>, Vec<u8>, String) {
    let (outs, line) = pipe.map(|p| p.set_vm_owned(subject, open as i32, now, cell, space)).unwrap_or_default();
    let legacy = shared.set_by_vm(subject, open, now);
    (outs, legacy, line)
}

/// (mq-run round 109) Puzzles a done stage proves solved: (quest, stage, the puzzle's script, its property naming the two-state activator it
/// drives). A solved puzzle activates that activator once (dunKarthspirePillarPuzzle.rotatePillar: all three pillars at state 2 ->
/// `drawBridge.Activate`), so it is left at the opposite of its placed start. Karthspire: the pillars 0008E900-02 (base 0006D38A, its
/// `drawBridge` 0004EFBA, a default2StateActivator placed `isOpen` 1); MQ203 140 is set by the trigger 0001312F at (130347,-2033,3160),
/// west of the bridge (133208,-2498,2331) on the way to the temple door 00013124, so a campaign past 140 crossed the bridge, and the
/// puzzle was solved. The stage is a stand-in read from the triggers' and the bridge's places (world.txt), not a rule of the game's: the
/// game keeps the bridge's state in the save only. A seed made by stage walks never solved it: leg 12 (batch-1129-1336/74703597) walked
/// in and out of Karthspire for 18 minutes at the raised bridge. SK_SOLVED_PUZZLES=0: off.
pub const SOLVED_BY: [(u32, u16, &str, &str); 1] = [(0x36192, 140, "dunkarthspirepillarpuzzle", "drawbridge")];

/// One driven reference: `act2` value (1 open) once the stage is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Effect {
    pub subject: u32,
    pub value: i32,
    pub lever: u32,
}

/// (quest, stage) -> what that stage's lever pull leaves its children at.
#[derive(Debug, Default, Clone)]
pub struct Rules {
    pub by_stage: BTreeMap<(u32, u16), Vec<Effect>>,
    /// The levers that carry the script themselves (`SET_STAGE_ACT`), for a restore only: a pull in play is an activation, which the
    /// server runs with the lever's children (host.rs `activate_ref`), so a stage set in play pulls nothing here a second time.
    pub restore_only: BTreeMap<(u32, u16), Vec<Effect>>,
}

impl Rules {
    /// Builds the rules from plain inputs (testable): every (quest, stage, lever) an OnActivate alias script names, the activate
    /// children of every reference, and each reference's two-state starting state (None: not a two-state activator).
    pub fn build(levers: &[(u32, u16, u32)], children: &BTreeMap<u32, Vec<u32>>, two_state_start: &dyn Fn(u32) -> Option<bool>) -> Rules {
        let mut by_stage: BTreeMap<(u32, u16), Vec<Effect>> = BTreeMap::new();
        for &(quest, stage, lever) in levers {
            for &kid in children.get(&lever).map(Vec::as_slice).unwrap_or(&[]) {
                if let Some(start) = two_state_start(kid) {
                    let v = by_stage.entry((quest, stage)).or_default();
                    if !v.iter().any(|e| e.subject == kid) {
                        v.push(Effect { subject: kid, value: (!start) as i32, lever });
                    }
                }
            }
        }
        Rules { by_stage, restore_only: BTreeMap::new() }
    }

    pub fn from_model(m: &Model) -> Rules {
        let mut levers = Vec::new();
        for (&quest, b) in &m.bindings {
            for (alias, scripts) in &b.alias_scripts {
                if !scripts.iter().any(|s| s.eq_ignore_ascii_case(SET_STAGE_ON_ACTIVATE)) {
                    continue;
                }
                let props = b.alias_props.get(alias).and_then(|p| p.get(SET_STAGE_ON_ACTIVATE));
                let int = |name: &str| props.and_then(|p| p.get(name)).map(|v| v.as_int());
                // (TriggerType 0 = OnActivate, the script's default; the others are deaths, hits, triggers, books)
                let (Some(stage), Some(&lever)) = (int("stage"), b.forced_refs.get(alias)) else { continue };
                if int("triggertype").unwrap_or(0) != 0 || !(0..=u16::MAX as i32).contains(&stage) {
                    continue;
                }
                levers.push((quest, stage as u16, lever));
            }
        }
        let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for (&kid, parents) in &m.world.activate_parents {
            for &p in parents {
                children.entry(p).or_default().push(kid);
            }
        }
        let w = &m.world;
        // (round 237: the model's, which the server's own activations read too)
        let two_state = |r: u32| m.two_state_start(r);
        let mut rules = Rules::build(&levers, &children, &two_state);
        if std::env::var("SK_SOLVED_PUZZLES").map_or(true, |v| v != "0") {
            // (the puzzle's script on a reference or its base; its property's object is the driven activator)
            let mut solved = Vec::new();
            for &(quest, stage, script, prop) in &SOLVED_BY {
                for (&f, ss) in &w.scripts {
                    if !ss.iter().any(|s| s.eq_ignore_ascii_case(script)) {
                        continue;
                    }
                    // (the reference's own property, else its base's: Karthspire's pillars carry initialState / pillarX, their base
                    // 0006D38A the drawBridge)
                    let base = w.refs.get(&f).map_or(0, |x| x.base);
                    let Some(v) = [f, base].iter().find_map(|g| w.props.get(g).and_then(|p| p.get(script)).and_then(|p| p.get(prop))) else { continue };
                    if v.h.form != 0 {
                        solved.push((quest, stage, f, v.h.form));
                    }
                }
            }
            rules.add_solved(&solved, &two_state);
        }
        if restore_ref_levers_on() {
            rules.restore_only = Rules::build(&ref_levers(m), &children, &two_state).by_stage;
        }
        rules
    }

    /// Adds (quest, stage, the puzzle's reference or base, the activator it drives): the activator left at the opposite of its start.
    pub fn add_solved(&mut self, solved: &[(u32, u16, u32, u32)], two_state_start: &dyn Fn(u32) -> Option<bool>) {
        for &(quest, stage, puzzle, subject) in solved {
            let Some(start) = two_state_start(subject) else { continue };
            let v = self.by_stage.entry((quest, stage)).or_default();
            if !v.iter().any(|e| e.subject == subject) {
                v.push(Effect { subject, value: (!start) as i32, lever: puzzle });
            }
        }
    }

    /// What a restore tells: every stage's rules, the levers' own scripts' with them. Where both name a stage, the alias's come first
    /// (a reference both drive is then a fact already, and kept).
    pub fn at_restore(&self) -> impl Iterator<Item = (&(u32, u16), &Vec<Effect>)> {
        self.by_stage.iter().chain(&self.restore_only)
    }

    /// The alias levers' and puzzles' rules only: what a stage set in play pulls (`of`).
    pub fn len(&self) -> usize {
        self.by_stage.values().map(Vec::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.by_stage.is_empty()
    }

    pub fn of(&self, quest: u32, stage: u16) -> &[Effect] {
        self.by_stage.get(&(quest, stage)).map(Vec::as_slice).unwrap_or(&[])
    }
}

/// (quest, stage, lever) of every placed reference with `SET_STAGE_ACT` on itself.
fn ref_levers(m: &Model) -> Vec<(u32, u16, u32)> {
    let w = &m.world;
    let of = |&lever: &u32| {
        let p = w.props.get(&lever)?.get(SET_STAGE_ACT)?;
        let quest = p.get("myquest")?.h.form;
        let stage = u16::try_from(p.get("stage")?.as_int()).ok()?;
        (quest != 0 && w.refs.contains_key(&lever)).then_some((quest, stage, lever))
    };
    w.scripts.iter().filter(|(_, ss)| ss.iter().any(|s| s.eq_ignore_ascii_case(SET_STAGE_ACT))).filter_map(|(r, _)| of(r)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MQ101: u32 = 0x3372B;

    fn keep() -> Rules {
        // KeepLever1 (alias 56, 00090A06) at 265 drives 00090A05 and 000F823B; KeepLever2 (alias 133, 00047CC0) at 268 drives
        // 000B35AF and 000F823A (world.txt XA, bindings.txt AP/L); a non-two-state child (a door) is not ours
        let levers = [(MQ101, 265, 0x90A06), (MQ101, 268, 0x47CC0)];
        let children = BTreeMap::from([(0x90A06, vec![0x90A05, 0xF823B]), (0x47CC0, vec![0xB35AF, 0xF823A, 0x5DF95])]);
        Rules::build(&levers, &children, &|r| (r != 0x5DF95).then_some(false))
    }

    #[test]
    fn a_levers_stage_opens_its_two_state_children_and_nothing_else() {
        let r = keep();
        let subjects = |q, s| r.of(q, s).iter().map(|e| (e.subject, e.value)).collect::<Vec<_>>();
        assert_eq!(subjects(MQ101, 268), vec![(0xB35AF, 1), (0xF823A, 1)], "the gate and the portcullis open; the door is not a two-state activator");
        assert_eq!(subjects(MQ101, 265), vec![(0x90A05, 1), (0xF823B, 1)]);
        assert!(r.of(MQ101, 270).is_empty() && r.of(0x1234, 268).is_empty());
        assert_eq!(r.len(), 4);
    }

    #[test]
    fn a_solved_puzzle_leaves_its_activator_opposite_its_start_once() {
        // Karthspire: the pillars' base 0006D38A drives the bridge 0004EFBA, placed isOpen 1: MQ203 140 leaves it at 0
        let mut r = Rules::default();
        let start = |f: u32| (f == 0x4EFBA).then_some(true);
        r.add_solved(&[(0x36192, 140, 0x6D38A, 0x4EFBA), (0x36192, 140, 0x8E900, 0x4EFBA), (0x36192, 140, 0x8E900, 0x1234)], &start);
        assert_eq!(r.of(0x36192, 140), &[Effect { subject: 0x4EFBA, value: 0, lever: 0x6D38A }], "one effect; a non-two-state subject is none");
        assert!(r.of(0x36192, 120).is_empty());
    }

    #[test]
    fn a_child_that_starts_open_is_shut_by_the_pull() {
        let r = Rules::build(&[(1, 10, 0xA)], &BTreeMap::from([(0xA, vec![0xB])]), &|_| Some(true));
        assert_eq!(r.of(1, 10), &[Effect { subject: 0xB, value: 0, lever: 0xA }]);
    }

    #[test]
    fn from_the_loaded_data_only_on_activate_aliases_with_a_forced_reference() {
        use crate::papyrus::model::QuestBinding;
        use crate::papyrus::vm::Value;
        let mut m = Model::default();
        let alias = |b: &mut QuestBinding, a: i32, stage: i32, trigger: i32, forced: Option<u32>| {
            b.alias_scripts.entry(a).or_default().push("defaultSetStageAliasScript".into());
            let p = b.alias_props.entry(a).or_default().entry(SET_STAGE_ON_ACTIVATE.into()).or_default();
            p.insert("stage".into(), Value::int(stage));
            p.insert("triggertype".into(), Value::int(trigger));
            if let Some(f) = forced {
                b.forced_refs.insert(a, f);
            }
        };
        let mut b = QuestBinding::default();
        alias(&mut b, 133, 268, 0, Some(0x47CC0));
        alias(&mut b, 7, 300, 3, Some(0x111)); // an OnTriggerEnter: its trigger box has no children to flip
        alias(&mut b, 8, 310, 0, None); // filled at run time: no fixed reference
        m.bindings.insert(MQ101, b);
        m.world.activate_parents.insert(0xF823A, vec![0x47CC0]);
        m.world.activate_parents.insert(0x222, vec![0x111]);
        m.world.scripts.insert(0xF823A, vec!["default2StateActivator".into()]);
        m.world.scripts.insert(0x222, vec!["default2StateActivator".into()]);
        let r = Rules::from_model(&m);
        assert_eq!(r.of(MQ101, 268), &[Effect { subject: 0xF823A, value: 1, lever: 0x47CC0 }]);
        assert_eq!(r.len(), 1);
    }

    /// (bench gate-gone-server) A lever that carries the script itself is a rule for a restore, and none for a stage set in play.
    #[test]
    fn a_lever_with_the_script_on_itself_is_told_at_a_restore_only() {
        use crate::papyrus::model::Ref;
        use crate::papyrus::vm::{Handle, Value};
        let mut m = Model::default();
        let mut lever = |f: u32, quest: u32, stage: i32, placed: bool| {
            m.world.scripts.insert(f, vec!["defaultSetStageActSCRIPT".into()]);
            let p = m.world.props.entry(f).or_default().entry(SET_STAGE_ACT.into()).or_default();
            p.insert("stage".into(), Value::int(stage));
            p.insert("myquest".into(), Value::obj(Handle::form(quest), "quest"));
            if placed {
                std::rc::Rc::make_mut(&mut m.world.refs).insert(f, Ref::default());
            }
        };
        lever(0x945B9, MQ101, 490, true);
        lever(0x333, MQ101, 500, false); // a base, not a reference
        lever(0x444, 0, 510, true); // no quest
        lever(0x555, MQ101, -1, true); // no stage
        for (kid, parent) in [(0x945B8, 0x945B9), (0x1, 0x333), (0x2, 0x444), (0x3, 0x555)] {
            m.world.activate_parents.insert(kid, vec![parent]);
            m.world.scripts.insert(kid, vec!["default2StateActivator".into()]);
            m.world.props.entry(kid).or_default().entry("default2stateactivator".into()).or_default().insert("isopen".into(), Value::boolean(true));
        }
        let r = Rules::from_model(&m);
        assert!(r.is_empty() && r.of(MQ101, 490).is_empty(), "nothing for a stage set in play");
        let told: Vec<_> = r.at_restore().collect();
        assert_eq!(told, [(&(MQ101, 490), &vec![Effect { subject: 0x945B8, value: 0, lever: 0x945B9 }])], "the bridge down");
    }

    /// The same from the game's data: Helgen Keep's bridge at MQ101 490, and nothing else of the main quest's.
    #[test]
    fn the_keeps_bridge_is_the_main_quests_only_lever_of_its_own_script() {
        use crate::story::Story;
        use std::path::Path;
        let here = std::env::var("SK_CATALOG").ok().filter(|d| Path::new(d).join("world.txt").exists());
        let Some(dir) = crate::proofinputs::or_not_checked(here, "no catalogue (SK_CATALOG)") else { return };
        let mut s = Story::load(Path::new(&dir)).expect("the story loads");
        s.add_activate_parents("XA 000945B8 000945B9\n"); // (a catalogue made before the XA lines gets them so, as the server does)
        let r = s.activation_rules();
        println!("told at a restore only: {:X?}", r.restore_only);
        assert_eq!(r.restore_only.get(&(MQ101, 490)), Some(&vec![Effect { subject: 0x945B8, value: 0, lever: 0x945B9 }]));
        assert!(r.of(MQ101, 490).is_empty());
        let main: Vec<_> = r.restore_only.keys().filter(|k| s.name(k.0).to_ascii_uppercase().starts_with("MQ")).collect();
        assert_eq!(main, [&(MQ101, 490)]);
    }

    /// mq-run round 324 (`SK_ACT2_VM_OWNS`): batch-1204-2046's sequence at Bleak Falls Barrow, with the real catalogue and scripts, the
    /// server's VM, pipeline and world store together (main.rs `act2_flips` runs `vm_flip` for each flip). All pillars on their solve
    /// faces and the lever pulled: the VM opens gate 0003B9F1 and every game is told open, by both paths. Pillar 000AA8CB turned off
    /// its solve face: the VM shuts the gate and every game is told shut, by the server. A game then reporting "open" with no
    /// player's use behind it is corrected (it alone is sent "shut"; logged once), never relayed; a joining game's replay carries
    /// "shut" by both paths. Off: no flip, nothing VM-driven, and a game's report is relayed to the others as before.
    #[test]
    fn r324_the_vm_opens_and_shuts_the_pillar_gate_and_tells_every_game() {
        use crate::statepipe::{Ctx, Pipe};
        use crate::world::{self, Shared, Verdict};
        let Some(dir) = std::env::var("SK_CATALOG").ok().or_else(|| std::env::var("SK_GAMEDATA_CACHE").ok()) else { return };
        const CELL: u32 = 0x000371DE;
        const LEVER: u32 = 0x000AA8C3;
        const GATE: u32 = 0x0003B9F1;
        const PILLARS: [(u32, usize); 3] = [(0x000AA8CB, 2), (0x000AA8CC, 2), (0x000AA8CD, 1)];
        let chg = |v: i32, cause: char, oseq: u32| format!("act2 {GATE:08X} {v} {cause} 00000000 {CELL:08X} {CELL:08X} {oseq}");
        let payload = |b: &[u8]| world::decode(b).map(|e| (e.sender, e.name, e.payload)).unwrap();
        for on in [true, false] {
            let Ok(mut s) = crate::story::Story::load(std::path::Path::new(&dir)) else { return };
            if s.model().two_state_start(GATE).is_none() {
                return;
            }
            s.model_mut().act2_vm_owns = on;
            let (mut pipe, mut shared) = (Pipe::open(None, 1), Shared::open(None));
            shared.one_pull = true;
            // main.rs `act2_flips`: each of the story's flips, VM-driven ones through `vm_flip`
            let mut flips = |s: &mut crate::story::Story, pipe: &mut Pipe, shared: &mut Shared, now: f64| {
                let mut told = Vec::new();
                for (subject, open, _) in s.take_act2_flips() {
                    assert!(s.model().act2_vm_driven.contains(&subject));
                    let (cell, space) = s.place_of(subject);
                    told.push(vm_flip(Some(pipe), shared, subject, open, now, cell, space));
                }
                told
            };
            let mut heard = std::collections::BTreeSet::new();
            s.cell_loaded(CELL, None, &mut heard, 1.0);
            let mut t = 2.0;
            for (pillar, turns) in PILLARS {
                for _ in 0..turns {
                    s.activated(pillar, t);
                    t += 3.0;
                }
            }
            assert!(flips(&mut s, &mut pipe, &mut shared, t).is_empty());
            s.activated(LEVER, t);
            let told = flips(&mut s, &mut pipe, &mut shared, t);
            if !on {
                assert!(told.is_empty() && !shared.vm_owns(GATE) && !pipe.vm_owns(GATE), "off: the server sets nothing");
                assert!(pipe.get(0, "act2", GATE).is_none());
                assert_eq!(shared.on_event(&world::encode(1, "SetOpen", &format!("{GATE:08X} 1 0")), t + 1.0), Verdict::RelayOthers, "off: a game's word is the gate's state, as before");
                s.activated(PILLARS[0].0, t + 3.0);
                assert!(flips(&mut s, &mut pipe, &mut shared, t + 3.0).is_empty(), "off: the pillar shuts nothing on the server");
                println!("r324 storyact: the whole sequence checked against the real catalogue (switch off)");
                continue;
            }
            // the lever: open, to every game, by the pipeline and by the world path
            assert_eq!(told.len(), 1, "one flip");
            let (outs, legacy, line) = &told[0];
            assert_eq!(outs.len(), 1);
            assert!(outs[0].to.is_none() && outs[0].name == "set" && outs[0].payload.starts_with(&format!("act2 {GATE:08X} 1 a ")), "{}", outs[0].payload);
            assert_eq!(payload(legacy), (0, "SetOpen".to_string(), format!("{GATE:08X} 1")));
            assert!(!line.is_empty());
            assert!(shared.vm_owns(GATE) && pipe.vm_owns(GATE));
            // the puller's own engine opened it too and says so: what the server holds, not news
            assert_eq!(shared.on_event(&world::encode(1, "SetOpen", &format!("{GATE:08X} 1 0")), t + 0.5), Verdict::Same);
            pipe.on_change(1, &chg(1, 's', 1), t + 0.5, Ctx::default());
            assert_eq!(pipe.get(0, "act2", GATE).map(|e| e.value), Some(1));
            // pillar 000AA8CB off its solve face 30 s later: shut, to every game, by the server
            t += 30.0;
            s.activated(PILLARS[0].0, t);
            let told = flips(&mut s, &mut pipe, &mut shared, t);
            assert_eq!(told.len(), 1, "the pillar's turn shuts the gate");
            let (outs, legacy, _) = &told[0];
            assert!(outs.len() == 1 && outs[0].to.is_none() && outs[0].payload.starts_with(&format!("act2 {GATE:08X} 0 a ")), "{outs:?}");
            assert_eq!(payload(legacy), (0, "SetOpen".to_string(), format!("{GATE:08X} 0")));
            assert_eq!(s.script_var(GATE, "::isopen_var"), Some(0.0), "the story's conditions read it shut");
            // a game whose own gate still stands open says so, with no player's use behind it, long after any hold: corrected, not relayed
            let late = t + 300.0;
            // (r935: r918's SK_REFUSAL_ANSWERED_ONCE) the ledger's `set` goes with the first refusal, not with the same claim said again a second
            // later, and again once REFUSAL_REANSWER s have passed: a game that never took it is still put back
            let again = crate::statepipe::REFUSAL_REANSWER as u32 + 1;
            for (k, first, set) in [(0, true, true), (1, false, false), (again, false, true)] {
                match shared.on_event(&world::encode(3, "SetOpen", &format!("{GATE:08X} 1 0")), late + k as f64) {
                    Verdict::VmCorrect(held, f) => {
                        assert_eq!(payload(&held), (0, "SetOpen".to_string(), format!("{GATE:08X} 0")), "the sender is sent the server's state");
                        assert_eq!(f, first, "logged once for this reference and value");
                    }
                    v => panic!("not corrected: {v:?}"),
                }
                let (outs, line) = pipe.on_change(3, &chg(1, 's', 7 + k), late + k as f64, Ctx::default());
                assert!(!outs.is_empty() && outs.iter().all(|o| o.to == Some(3)), "to the reporter alone: {outs:?}");
                assert!(outs.iter().any(|o| o.name == "deny"), "{outs:?}");
                assert_eq!(outs.iter().any(|o| o.name == "set" && o.payload.starts_with(&format!("act2 {GATE:08X} 0 "))), set, "after {k} s: {outs:?}");
                assert_eq!(line.is_empty(), !first, "logged once: {line}");
            }
            assert_eq!(shared.vm_corrected, 3);
            assert_eq!(pipe.get(0, "act2", GATE).map(|e| e.value), Some(0), "the ledger keeps the server's");
            assert_eq!(pipe.authority_over("act2", GATE, 1, '0', late), Some(0), "the world path's check: put back whenever it comes");
            assert_eq!(pipe.authority_over("act2", GATE, 1, 'p', late), None, "a player's own use after the hold: arbitrated as before");
            assert_eq!(pipe.authority_over("act2", GATE, 0, '0', late), None, "the same value: nothing to correct");
            // a game joining now is told shut, by both paths
            assert!(pipe.replay().iter().any(|o| o.payload.starts_with(&format!("act2 {GATE:08X} 0 "))));
            assert!(shared.replay().any(|b| payload(b) == (0, "SetOpen".to_string(), format!("{GATE:08X} 0"))));
            // a player's own use of it (cause p) is not this rule's: the world path takes it as any other
            assert_eq!(shared.on_event(&world::encode(2, "SetOpen", &format!("{GATE:08X} 1 p")), late + 10.0), Verdict::RelayOthers);
            println!("r324 storyact: the whole sequence checked against the real catalogue (switch on)");
        }
    }
}
