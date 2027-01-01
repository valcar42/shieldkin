//! Port of papyrus/tests/vm_test.cpp: scripts assembled in Skyrim's .pex format (PexWriter) run against a
//! fake world and against the Model with a small world export, checking what real quest fragments rely on.

use super::lower;
use super::model::{Condition, Fragment, Model, StoryEvent};
use super::pex::writer::{b, f, i, id, ins, n, st, PexWriter};
use super::pex::{self, Function, Op, Property, Script, Variable};
use super::vm::{Handle, Loader, NativeCall, NativeResult, Value, Vm, World, T};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

type Files = Rc<RefCell<HashMap<String, Vec<u8>>>>;

fn loader(files: &Files) -> Loader {
    let files = files.clone();
    Box::new(move |name: &str| files.borrow().get(name).cloned())
}

fn native_fn(name: &str, ret: &str, params: &[(&str, &str)], global: bool) -> Function {
    Function {
        name: name.into(),
        return_type: ret.into(),
        params: params.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(),
        is_native: true,
        is_global: global,
        ..Default::default()
    }
}

fn base(name: &str, parent: &str, fns: Vec<Function>) -> Script {
    let mut s = Script { name: name.into(), parent: parent.into(), ..Default::default() };
    for f in fns {
        s.states.entry(String::new()).or_default().insert(lower(&f.name), Rc::new(f));
    }
    s
}

fn put(s: &mut Script, state: &str, f: Function) {
    s.states.entry(state.into()).or_default().insert(lower(&f.name), Rc::new(f));
}

fn locals(v: &[(&str, &str)]) -> Vec<(String, String)> {
    v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

const QUEST: u32 = 0x0003_9645;
const LUCAN: u32 = 0x0001_348A;

/// The fake world of the VM checks: one quest script with plugin-bound properties, natives recording a trace.
#[derive(Default)]
struct FakeWorld {
    trace: Vec<String>,
    stage: i32,
    report: (i32, i32, i32),
}

impl World for FakeWorld {
    fn scripts_on(&mut self, h: Handle) -> Vec<String> {
        if h.form == QUEST && h.alias < 0 {
            vec!["TestQuestScript".into()]
        } else if h.form == 0x99 {
            vec!["AutoScript".into()]
        } else {
            Vec::new()
        }
    }
    fn property_value(&mut self, _: Handle, _: &str, p: &str) -> Option<Value> {
        match lower(p).as_str() {
            "alias_lucan" => Some(Value::obj(Handle { form: QUEST, alias: 0 }, "referencealias")),
            "reward" => Some(Value::int(250)),
            _ => None,
        }
    }
    fn native(&mut self, _: &mut Vm, key: &str, c: &mut NativeCall) -> Option<NativeResult> {
        Some(match key {
            "quest.setobjectivedisplayed" => {
                self.trace.push(format!("objective {}{}", c.args[0].as_int(), if c.args[1].truthy() { " shown" } else { " hidden" }));
                NativeResult::none()
            }
            "quest.setstage" => {
                self.stage = c.args[0].as_int();
                self.trace.push(format!("stage {}", self.stage));
                NativeResult::ret(Value::boolean(true))
            }
            "quest.getstage" => NativeResult::ret(Value::int(self.stage)),
            "referencealias.getreference" => {
                self.trace.push(format!("alias {} of {}", c.self_.h.alias, c.self_.h.form));
                NativeResult::ret(Value::obj(Handle::form(LUCAN), "objectreference"))
            }
            "objectreference.additem" => {
                self.trace.push(format!("additem to {} x{}", c.self_.h.form, c.args[1].as_int()));
                NativeResult::none()
            }
            "utility.wait" => NativeResult { ret: Value::none(), wait: c.args[0].as_float() as f64 },
            "caller.report" => {
                self.report = (c.args[0].as_int(), c.args[1].as_int(), c.args[2].as_int());
                NativeResult::none()
            }
            _ => return None,
        })
    }
}

#[test]
fn vm_runs_fragments() {
    let files: Files = Default::default();
    let mut w = PexWriter::default();
    let mut add = |s: &Script| {
        let bytes = w.write(s);
        files.borrow_mut().insert(lower(&s.name), bytes);
    };
    add(&base("Form", "", vec![]));
    add(&base(
        "Quest",
        "Form",
        vec![
            native_fn("SetStage", "bool", &[("aiStage", "int")], false),
            native_fn("GetStage", "int", &[], false),
            native_fn("SetObjectiveDisplayed", "none", &[("aiObjective", "int"), ("abDisplayed", "bool")], false),
        ],
    ));
    add(&base("Alias", "", vec![]));
    add(&base("ReferenceAlias", "Alias", vec![native_fn("GetReference", "ObjectReference", &[], false)]));
    add(&base("ObjectReference", "Form", vec![native_fn("AddItem", "none", &[("akItem", "Form"), ("aiCount", "int")], false)]));
    add(&base("Utility", "", vec![native_fn("Wait", "none", &[("afSeconds", "float")], true)]));

    // scriptname TestQuestScript extends Quest
    let mut q = Script { name: "TestQuestScript".into(), parent: "Quest".into(), ..Default::default() };
    let var = |name: &str, ty: &str, initial| Variable { name: name.into(), ty: ty.into(), initial };
    q.variables = vec![var("::Alias_Lucan_var", "ReferenceAlias", n()), var("::Reward_var", "int", n()), var("count", "int", i(0)), var("::State", "string", st(""))];
    let auto = |name: &str, ty: &str, v: &str| Property { name: name.into(), ty: ty.into(), is_auto: true, auto_var: v.into(), ..Default::default() };
    q.properties = vec![auto("Alias_Lucan", "ReferenceAlias", "::Alias_Lucan_var"), auto("Reward", "int", "::Reward_var")];
    // Fragment_10: show objective 10, count to 5 in a loop, pay Lucan, wait 2 s, set stage 20
    let frag = Function {
        name: "Fragment_10".into(),
        return_type: "None".into(),
        locals: locals(&[("i", "int"), ("more", "bool"), ("ref", "ObjectReference")]),
        code: vec![
            ins(Op::CallMethod, vec![id("SetObjectiveDisplayed"), id("self"), id("::nonevar"), i(10), b(true)]),
            ins(Op::Assign, vec![id("i"), i(0)]),
            ins(Op::CmpLt, vec![id("more"), id("i"), i(5)]), // 2: loop head
            ins(Op::JmpF, vec![id("more"), i(4)]),           // -> 7
            ins(Op::IAdd, vec![id("count"), id("count"), id("i")]),
            ins(Op::IAdd, vec![id("i"), id("i"), i(1)]),
            ins(Op::Jmp, vec![i(-4)]), // -> 2
            ins(Op::CallMethod, vec![id("GetReference"), id("::Alias_Lucan_var"), id("ref")]), // 7
            ins(Op::CallMethod, vec![id("AddItem"), id("ref"), id("::nonevar"), n(), id("::Reward_var")]),
            ins(Op::CallStatic, vec![id("Utility"), id("Wait"), id("::nonevar"), f(2.0)]),
            ins(Op::CallMethod, vec![id("SetStage"), id("self"), id("::nonevar"), i(20)]),
            ins(Op::Return, vec![n()]),
        ],
        ..Default::default()
    };
    // state dispatch: Greet() returns 1 by default, 2 in state "busy"
    let greet = Function { name: "Greet".into(), return_type: "int".into(), code: vec![ins(Op::Return, vec![i(1)])], ..Default::default() };
    let greet_busy = Function { code: vec![ins(Op::Return, vec![i(2)])], ..greet.clone() };
    let ask = Function {
        name: "Ask".into(),
        return_type: "int".into(),
        locals: locals(&[("r", "int")]),
        code: vec![ins(Op::CallMethod, vec![id("Greet"), id("self"), id("r")]), ins(Op::Return, vec![id("r")])],
        ..Default::default()
    };
    let busy = Function { name: "BeBusy".into(), return_type: "None".into(), code: vec![ins(Op::Assign, vec![id("::State"), st("busy")])], ..Default::default() };
    // GetStage() override that adds 1000 to the native via callparent
    let parent_call = Function {
        name: "GetStage".into(),
        return_type: "int".into(),
        locals: locals(&[("s", "int")]),
        code: vec![ins(Op::CallParent, vec![id("GetStage"), id("s")]), ins(Op::IAdd, vec![id("s"), id("s"), i(1000)]), ins(Op::Return, vec![id("s")])],
        ..Default::default()
    };
    let none_call = Function {
        name: "Broken".into(),
        return_type: "None".into(),
        locals: locals(&[("nothing", "ObjectReference")]),
        code: vec![ins(Op::CallMethod, vec![id("AddItem"), id("nothing"), id("::nonevar"), n(), i(1)])],
        ..Default::default()
    };
    for fun in [frag, greet, ask, busy, parent_call, none_call] {
        put(&mut q, "", fun);
    }
    put(&mut q, "busy", greet_busy);
    add(&q);

    // Round trip: what the writer emits, the loader reads.
    let loaded = pex::load(&files.borrow()["testquestscript"]).expect("pex: assembled script loads back");
    assert!(loaded.states[""].len() == 6 && loaded.states["busy"].len() == 1 && loaded.properties.len() == 2, "pex: functions, states, properties");

    let mut world = FakeWorld { stage: 10, ..Default::default() };
    let mut vm = Vm::new(loader(&files));
    let quest = Handle::form(QUEST);
    assert!(vm.call(&mut world, quest, "TestQuestScript", "Fragment_10", vec![]), "vm: starts a stage fragment on the quest's attached script");
    assert_eq!(world.trace, ["objective 10 shown".to_string(), format!("alias 0 of {QUEST}"), format!("additem to {LUCAN} x250")], "vm: natives run in order, with plugin-bound properties (alias, reward)");
    assert!(!vm.idle() && world.stage == 10, "vm: Utility.Wait suspends the fragment (latent native)");
    vm.tick(&mut world, 1.0);
    assert_eq!(world.stage, 10, "vm: still waiting after 1 s");
    vm.tick(&mut world, 2.5);
    assert!(world.stage == 20 && vm.idle(), "vm: resumes after the wait and finishes (SetStage 20)");

    // State dispatch and callparent, via direct calls whose results land in the quest's variables.
    let mut caller = Script { name: "Caller".into(), ..Default::default() };
    put(
        &mut caller,
        "",
        Function {
            name: "Run".into(),
            return_type: "None".into(),
            params: locals(&[("q", "TestQuestScript")]),
            locals: locals(&[("a", "int"), ("b", "int"), ("c", "int")]),
            code: vec![
                ins(Op::CallMethod, vec![id("Ask"), id("q"), id("a")]),
                ins(Op::CallMethod, vec![id("BeBusy"), id("q"), id("::nonevar")]),
                ins(Op::CallMethod, vec![id("Ask"), id("q"), id("b")]),
                ins(Op::CallMethod, vec![id("GetStage"), id("q"), id("c")]),
                ins(Op::CallStatic, vec![id("Caller"), id("Report"), id("::nonevar"), id("a"), id("b"), id("c")]),
            ],
            ..Default::default()
        },
    );
    put(&mut caller, "", native_fn("Report", "none", &[("a", "int"), ("b", "int"), ("c", "int")], true));
    files.borrow_mut().insert("caller".into(), PexWriter::default().write(&caller));
    vm.call(&mut world, Handle::form(0x777), "Caller", "Run", vec![Value::obj(quest, "testquestscript")]);
    assert!(world.report.0 == 1 && world.report.1 == 2, "vm: state dispatch (Greet() returns 2 once the instance is in state \"busy\")");
    assert_eq!(world.report.2, 1020, "vm: script override + callparent reaches the native (GetStage 20 + 1000)");

    let errs = vm.stats.errors;
    vm.call(&mut world, quest, "TestQuestScript", "Broken", vec![]);
    assert!(
        vm.stats.errors == errs + 1 && vm.errors.last().unwrap().contains("None object (nothing; self 00039645)"),
        "vm: calling a method on None logs an error (naming what was None) and continues (Papyrus semantics)"
    );
    vm.call(&mut world, quest, "TestQuestScript", "Fragment_10", vec![]);
    assert_eq!(vm.stats.unbound, 0, "vm: every native used here is bound (unbound natives are counted for coverage)");
}

// A small world in world_export.py's format: a hold with a town (exterior grid cell + the worldspace's
// persistent cell), two NPCs (one templated), a voice-type list, a parent/child relationship, hostile factions.
const WORLD_TXT: &str = concat!(
    "T 00000100 LCTN\nT 00000101 LCTN\nT 00000102 LCTN\nL 00000101 00000100\nL 00000102 00000000\nK 00000100 00000900\n",
    "K 00000102 00000900\nT 00000200 WRLD\nC 00000300 00000101 00000200 0\nC 00000301 00000000 00000200 0\nC 00000302 00000102 00000000 1\n",
    "T 00000400 REFR\nR 00000400 00000500 00000300 100 100 0 0 0 0 00000000:00000401\n",
    "T 00000401 REFR\nR 00000401 00000500 00000300 900 900 0 0 0 0 00000000:00000402\n",
    "T 00000402 REFR\nR 00000402 00000501 00000301 300 300 0 0 0 0\nRT 00000402 00000600\n",
    "T 00000403 REFR\nR 00000403 00000501 00000301 50000 50000 0 0 0 0\n",
    "T 00000410 ACHR\nR 00000410 00000700 00000300 10 10 0 0 0 0\nT 00000411 ACHR\nR 00000411 00000701 00000300 20 20 0 0 0 0\n",
    "T 00000412 ACHR\nR 00000412 00000703 00000302 0 0 0 0 0 0\n",
    "T 00000700 NPC_\nT 00000701 NPC_\nT 00000702 NPC_\nT 00000703 NPC_\n",
    "N 00000700 5 00000750 00000000 3 00000800 00000000 0\n",    // female, essential, child race, voice 800
    "N 00000701 5 00000000 00000000 2048 00000000 00000702 1\n", // protected; traits from its template (702)
    "N 00000702 9 00000751 00000000 0 00000801 00000000 0\n",    // voice 801
    "N 00000703 9 00000751 00000000 0 00000000 00000000 0\n",    // no voice type
    "T 00000800 VTYP\nT 00000801 VTYP\nT 00000850 FLST\nF 00000850 00000800,00000802\nRC 00000750 4\nRC 00000751 0\n",
    "RL 00000700 00000701 4 00000950\nAT 00000950 1 ParentChild\nNF 00000700 00000960:0\nNF 00000701 00000961:0\n",
    "FR 00000960 00000961:1\nT 00000510 MISC\nV 00000510 25\n",
    "O 0 Test.esm\nT 00000A00 SPEL\nSP 00000700 00000A00\nT 00000B00 SCEN\nT 00000999 QUST\nSQ 00000B00 00000999\n",
    "T 00000960 FACT\nOW 00000400 00000960\n",
);

// A Story Manager tree in quest_catalog.py's bindings format. Script events (SCPT): a branch per keyword
// (GetEventData(GetIsID, K1, keyword)); its quest node tries QA (whose own condition wants R1 to be NPC 701)
// then QB (aliases from R1 and L1). Location changes (CLOC): a quest node for arriving in a hold
// (LocationHasKeyword on the event's L2) starts QD.
const STORY_TXT: &str = concat!(
    "Q 00005200 QA\nSE SCPT\nSC 72 0 0 0 1 00000701 00000000 7 0 12626\nE 0 SCPT R1\n",
    "Q 00005201 QB\nSE SCPT\nE 0 SCPT R1\nE 1 SCPT L1\n",
    "Q 00005202 QC\nSE SCPT\n",
    "Q 00005203 QD\nSE CLOC\nE 0 CLOC L2\n",
    "SM 00005000 E 00000000 00000000 0 SCPT 0 0\n",
    "SM 00005003 B 00005000 00005001 0 - 0 0\nSMC 00005003 576 0 0 0 1 314B0000 00005101 0 0 -1\n", // listed before its previous sibling
    "SM 00005001 B 00005000 00000000 0 - 0 0\nSMC 00005001 576 0 0 0 1 314B0000 00005100 0 0 -1\n",
    "SM 00005002 Q 00005001 00000000 0 - 0 0\nSMQ 00005002 00005200 0\nSMQ 00005002 00005201 0\n",
    "SM 00005004 Q 00005003 00000000 0 - 0 0\nSMQ 00005004 00005202 0\n",
    "SM 00005010 E 00000000 00000000 0 CLOC 0 0\n",
    "SM 00005011 Q 00005010 00000000 0 - 0 0\nSMC 00005011 562 0 0 0 1 00000900 00000000 7 0 12876\nSMQ 00005011 00005203 0\n",
);

/// A file in the temp directory for the loaders, unique to this process.
fn temp_file(name: &str, text: &str) -> String {
    let path = std::env::temp_dir().join(format!("sk_papyrus_rs_{}_{name}", std::process::id()));
    std::fs::write(&path, text).unwrap();
    path.to_string_lossy().into_owned()
}

/// Runs one native through real bytecode: a probe script calls it (a method on `self`, or a global when
/// self is None) and hands the result to a capture native.
struct Probe {
    files: Files,
    w: PexWriter,
    vm: Vm,
    n: i32,
}

impl Probe {
    fn new(m: &mut Model) -> Probe {
        let files: Files = Default::default();
        let mut p = Probe { vm: Vm::new(loader(&files)), files, w: PexWriter::default(), n: 0 };
        // The engine's classes, with the natives these checks call.
        let natives = |fns: &[(&str, &str, bool)]| fns.iter().map(|&(name, ret, global)| native_fn(name, ret, &[], global)).collect::<Vec<_>>();
        p.add(&base(
            "Form",
            "",
            natives(&[("GetGoldValue", "int", false), ("RegisterForLOS", "none", false), ("UnregisterForLOS", "none", false), ("RegisterForSingleUpdateGameTime", "none", false), ("RegisterForUpdateGameTime", "none", false)]),
        ));
        p.add(&base("Utility", "", natives(&[("GetCurrentGameTime", "float", true), ("WaitGameTime", "none", true)])));
        p.add(&base(
            "ObjectReference",
            "Form",
            natives(&[
                ("GetNthLinkedRef", "ObjectReference", false),
                ("AddToMap", "none", false),
                ("PlaceActorAtMe", "Actor", false),
                ("GetEditorLocation", "Location", false),
                ("IsMapMarkerVisible", "bool", false),
                ("GetVoiceType", "VoiceType", false),
                ("GetFactionOwner", "Faction", false),
            ]),
        ));
        p.add(&base(
            "Actor",
            "ObjectReference",
            natives(&[
                ("HasSpell", "bool", false),
                ("AddSpell", "bool", false),
                ("RemoveSpell", "bool", false),
                ("HasFamilyRelationship", "bool", false),
                ("HasParentRelationship", "bool", false),
                ("IsHostileToActor", "bool", false),
                ("IsBleedingOut", "bool", false),
                ("GetActorBase", "ActorBase", false),
            ]),
        ));
        p.add(&base("ActorBase", "Form", natives(&[("GetSex", "int", false)])));
        p.add(&base("Location", "Form", natives(&[("GetRefTypeAliveCount", "int", false)])));
        p.add(&base("Scene", "Form", natives(&[("GetOwningQuest", "Quest", false)])));
        p.add(&base("Keyword", "Form", natives(&[("SendStoryEvent", "none", false)])));
        p.add(&base("Alias", "", vec![]));
        p.add(&base("ReferenceAlias", "Alias", natives(&[("GetReference", "ObjectReference", false)])));
        p.add(&base("Game", "", natives(&[("GetFormFromFile", "Form", true)])));
        p.add(&base("Quest", "Form", vec![]));
        p.add(&base("MiscObject", "Form", vec![]));
        m.bind_natives(&mut p.vm);
        p
    }

    fn add(&mut self, s: &Script) {
        let bytes = self.w.write(s);
        self.files.borrow_mut().insert(lower(&s.name), bytes);
    }

    fn run(&mut self, m: &mut Model, cls: &str, method: &str, self_v: Value, mut args: Vec<Value>) -> Value {
        let name = format!("Probe{}", self.n);
        self.n += 1;
        let mut call = if self_v.is_none() { vec![id(cls), id(method), id("r")] } else { vec![id(method), id("o"), id("r")] };
        let mut params = vec![("o".to_string(), cls.to_string())];
        for k in 0..args.len() {
            params.push((format!("a{k}"), "var".into()));
            call.push(id(&format!("a{k}")));
        }
        let mut s = Script { name: name.clone(), ..Default::default() };
        let op = if self_v.is_none() { Op::CallStatic } else { Op::CallMethod };
        let code = vec![ins(op, call), ins(Op::CallStatic, vec![id(&name), id("Out"), id("::nonevar"), id("r")])];
        put(&mut s, "", Function { name: "Run".into(), return_type: "None".into(), params, locals: locals(&[("r", "var")]), code, ..Default::default() });
        put(&mut s, "", native_fn("Out", "none", &[("v", "var")], true));
        self.add(&s);
        let out = Rc::new(RefCell::new(Value::none()));
        let o = out.clone();
        m.bind(&format!("{name}.Out"), move |_, _, c| {
            *o.borrow_mut() = c.args.first().cloned().unwrap_or_default();
            NativeResult::none()
        });
        args.insert(0, self_v);
        self.vm.call(m, Handle::form(0x777), &name, "Run", args);
        out.take()
    }
}

fn cond(func: u16, p1: u32, p2: u32, value: f32) -> Condition {
    Condition { func, p1, p2, value, ..Default::default() }
}

fn story(ty: &str, forms: &[(&str, u32)]) -> StoryEvent {
    StoryEvent { ty: ty.into(), forms: forms.iter().map(|&(m, f)| (m.to_string(), f)).collect(), values: Default::default() }
}

#[test]
fn model_conditions_natives_and_story() {
    let mut m = Model::default();
    let path = temp_file("world.txt", WORLD_TXT);
    assert!(m.load_world(&path).is_ok(), "model: loads a world export");
    let _ = std::fs::remove_file(&path);
    const Q: u32 = 0x0000_0999;
    m.bindings.entry(Q).or_default().forced_refs.insert(0, 0x411);
    let is = |m: &mut Model, subject: u32, c: Condition| m.evaluate(Q, &[c], subject);
    assert!(is(&mut m, 0x410, cond(426, 0x850, 0, 1.0)) && !is(&mut m, 0x411, cond(426, 0x850, 0, 1.0)) && is(&mut m, 0x411, cond(426, 0x801, 0, 1.0)), "conditions: GetIsVoiceType (a form list, and a voice type inherited from a template)");
    assert!(!is(&mut m, 0x412, cond(426, 0x850, 0, 1.0)) && !m.conditions_unknown.contains_key(&426), "conditions: an NPC without a voice type has none of them");
    {
        let old_path = temp_file("world_old.txt", "T 00000410 ACHR\nR 00000410 00000700 00000300 10 10 0 0 0 0\nN 00000700 5 00000750 00000000 3\n");
        let mut old = Model::default();
        old.load_world(&old_path).unwrap();
        let _ = std::fs::remove_file(&old_path);
        assert!(old.evaluate(Q, &[cond(426, 0x850, 0, 1.0)], 0x410) && old.conditions_unknown[&426] == 1, "conditions: an older export without voice types: unknown (passes, counted)");
    }
    assert!(is(&mut m, 0x410, cond(70, 1, 0, 1.0)) && is(&mut m, 0x411, cond(70, 0, 0, 1.0)), "conditions: GetIsSex");
    assert!(is(&mut m, 0x410, cond(365, 0, 0, 1.0)) && !is(&mut m, 0x411, cond(365, 0, 0, 1.0)), "conditions: IsChild (race flag, through the template)");
    assert!(
        is(&mut m, 0x410, cond(259, 0x411, 0, 1.0)) && is(&mut m, 0x410, cond(261, 0x411, 0, 1.0)) && !is(&mut m, 0x411, cond(261, 0x410, 0, 1.0)) && is(&mut m, 0x411, cond(258, 0x410, 0x950, 1.0)),
        "conditions: HasFamilyRelationship / HasParentRelationship (the parent's side only) / HasAssociationType"
    );
    assert!(
        is(&mut m, 0x410, cond(449, 0x411, 0, 1.0)) && is(&mut m, 0x411, cond(449, 0x410, 0, 1.0)) && is(&mut m, 0x410, cond(449, 0x412, 0, 0.0)),
        "conditions: GetFactionRelation (enemies both ways; no relation is neutral)"
    );
    assert!(is(&mut m, 0x410, cond(354, 0, 0, 1.0)) && is(&mut m, 0x411, cond(476, 0, 0, 1.0)) && !is(&mut m, 0x411, cond(354, 0, 0, 1.0)), "conditions: IsEssential, IsProtected from the plugin's flags");
    m.refs.entry(0x700).or_default().essential = Some(false);
    assert!(!is(&mut m, 0x410, cond(354, 0, 0, 1.0)), "conditions: a script's SetEssential(false) overrides the plugin");
    assert!(
        is(&mut m, 0x101, cond(563, 0x600, 0, 1.0)) && !is(&mut m, 0x102, cond(563, 0x600, 0, 1.0)),
        "conditions: LocationHasRefType sees an exterior persistent reference (placed by the grid cell it stands in)"
    );
    assert!(
        is(&mut m, 0x410, cond(181, 0, 0x900, 1.0)) && !is(&mut m, 0x412, cond(181, 0, 0x900, 1.0)) && is(&mut m, 0x402, cond(180, 0x410, 0x900, 1.0)),
        "conditions: HasSameEditorLocAsRef(Alias) compares the locations the keyword names (the same hold)"
    );
    {
        let qs = m.quests.entry(Q).or_default();
        qs.running = true;
        qs.stage = 20;
        qs.done = [10, 20].into_iter().collect();
    }
    assert!(
        is(&mut m, 0, cond(56, Q, 0, 1.0)) && is(&mut m, 0, cond(58, Q, 0, 20.0)) && is(&mut m, 0, cond(59, Q, 10, 1.0)) && !is(&mut m, 0, cond(59, Q, 30, 1.0)),
        "conditions: GetQuestRunning, GetStage, GetStageDone"
    );

    let mut probe = Probe::new(&mut m);
    let actor = |f: u32| Value::obj(Handle::form(f), "actor");
    let reference = |f: u32| Value::obj(Handle::form(f), "objectreference");
    let form = |f: u32, t: &str| Value::obj(Handle::form(f), t);
    let mut run = |m: &mut Model, cls: &str, method: &str, s: Value, args: Vec<Value>| probe.run(m, cls, method, s, args);
    assert!(
        run(&mut m, "ActorBase", "GetSex", form(0x700, "actorbase"), vec![]).as_int() == 1 && run(&mut m, "ActorBase", "GetSex", form(0x701, "actorbase"), vec![]).as_int() == 0,
        "natives: ActorBase.GetSex (through the template's traits)"
    );
    assert_eq!(run(&mut m, "ObjectReference", "GetNthLinkedRef", reference(0x400), vec![Value::int(2)]).h.form, 0x402, "natives: GetNthLinkedRef follows the link chain");
    assert_eq!(
        run(&mut m, "Location", "GetRefTypeAliveCount", form(0x100, "location"), vec![form(0x600, "locationreftype")]).as_int(),
        1,
        "natives: Location.GetRefTypeAliveCount (a child location's persistent reference counts)"
    );
    assert!(
        run(&mut m, "Game", "GetFormFromFile", Value::none(), vec![Value::int(0x400), Value::str("test.esm")]).h.form == 0x400
            && run(&mut m, "Game", "GetFormFromFile", Value::none(), vec![Value::int(0x400), Value::str("Other.esp")]).is_none(),
        "natives: Game.GetFormFromFile (the export's load order)"
    );
    let spell = form(0xA00, "spell");
    let before = run(&mut m, "Actor", "HasSpell", actor(0x411), vec![spell.clone()]).truthy();
    run(&mut m, "Actor", "AddSpell", actor(0x411), vec![spell.clone()]);
    run(&mut m, "Actor", "RemoveSpell", actor(0x410), vec![spell.clone()]);
    assert!(
        !run(&mut m, "Actor", "HasSpell", actor(0x410), vec![spell.clone()]).truthy()
            && !before
            && run(&mut m, "Actor", "HasSpell", actor(0x411), vec![spell.clone()]).truthy()
            && m.events.last().unwrap().starts_with("cmd Actor.RemoveSpell"),
        "natives: HasSpell = the NPC's spells plus/minus AddSpell/RemoveSpell (still sent as commands)"
    );
    assert!(!run(&mut m, "ObjectReference", "IsMapMarkerVisible", reference(0x402), vec![]).truthy(), "natives: a map marker starts undiscovered");
    run(&mut m, "ObjectReference", "AddToMap", reference(0x402), vec![]);
    assert!(run(&mut m, "ObjectReference", "IsMapMarkerVisible", reference(0x402), vec![]).truthy(), "natives: AddToMap shows it");
    assert!(
        run(&mut m, "Actor", "HasFamilyRelationship", actor(0x410), vec![Value::none()]).truthy()
            && run(&mut m, "Actor", "HasParentRelationship", actor(0x410), vec![actor(0x411)]).truthy()
            && !run(&mut m, "Actor", "HasParentRelationship", actor(0x411), vec![actor(0x410)]).truthy(),
        "natives: HasFamilyRelationship / HasParentRelationship"
    );
    assert!(
        run(&mut m, "Actor", "IsHostileToActor", actor(0x410), vec![actor(0x411)]).truthy() && !run(&mut m, "Actor", "IsHostileToActor", actor(0x410), vec![actor(0x412)]).truthy(),
        "natives: IsHostileToActor (faction relations)"
    );
    assert!(
        run(&mut m, "ObjectReference", "GetVoiceType", actor(0x411), vec![]).h.form == 0x801
            && run(&mut m, "Form", "GetGoldValue", form(0x510, "miscobject"), vec![]).as_int() == 25
            && run(&mut m, "Scene", "GetOwningQuest", form(0xB00, "scene"), vec![]).h.form == 0x999
            && run(&mut m, "ObjectReference", "GetFactionOwner", reference(0x400), vec![]).h.form == 0x960,
        "natives: GetVoiceType, GetGoldValue, Scene.GetOwningQuest, GetFactionOwner from the export"
    );
    run(&mut m, "Form", "RegisterForLOS", form(Q, "quest"), vec![actor(0x410), reference(0x400)]);
    let watching = m.los_watches.len();
    run(&mut m, "Form", "UnregisterForLOS", form(Q, "quest"), vec![actor(0x410), reference(0x400)]);
    assert!(watching == 1 && m.los_watches.is_empty(), "natives: RegisterForLOS records the watch for the simulating game; UnregisterForLOS drops it");
    assert!(!run(&mut m, "Actor", "IsBleedingOut", actor(0x410), vec![]).truthy(), "natives: IsBleedingOut");
    let placed = run(&mut m, "ObjectReference", "PlaceActorAtMe", reference(0x400), vec![form(0x700, "actorbase")]);
    assert!(
        placed.ty == "actor"
            && run(&mut m, "Actor", "GetActorBase", placed.clone(), vec![]).h.form == 0x700
            && run(&mut m, "ObjectReference", "GetEditorLocation", placed.clone(), vec![]).h.form == 0x101,
        "model: a reference made at runtime knows its base object and stands where it was placed"
    );
    // HasRefType 600 OR HasRefType 601 (a trailing OR, as the plugins often have)
    let rt = |p1| Condition { func: 561, value: 1.0, p1, or_next: true, ..Default::default() };
    m.bindings.entry(Q).or_default().conditions.insert(3, vec![rt(0x600), rt(0x601)]);
    assert_eq!(
        run(&mut m, "ReferenceAlias", "GetReference", Value::obj(Handle { form: Q, alias: 3 }, "referencealias"), vec![]).h.form,
        0x402,
        "fills: find matching reference takes its candidates from an OR group of ref types"
    );
    drop(run);
    assert_eq!(probe.vm.stats.unbound, 0, "natives: every native probed here is bound");

    // Another quest's script, reached before that quest ever started: the game has run its OnInit.
    let mut other = Script { name: "OtherQuestScript".into(), parent: "Quest".into(), ..Default::default() };
    other.variables = vec![Variable { name: "::Ready_var".into(), ty: "int".into(), initial: i(0) }];
    put(&mut other, "", Function { name: "OnInit".into(), return_type: "None".into(), code: vec![ins(Op::Assign, vec![id("::Ready_var"), i(7)])], ..Default::default() });
    put(&mut other, "", Function { name: "IsReady".into(), return_type: "int".into(), code: vec![ins(Op::Return, vec![id("::Ready_var")])], ..Default::default() });
    probe.add(&other);
    m.bindings.entry(0x998).or_default().scripts = vec!["OtherQuestScript".into()];
    assert!(
        probe.run(&mut m, "OtherQuestScript", "IsReady", form(0x998, "otherquestscript"), vec![]).as_int() == 7 && !m.quests.entry(0x998).or_default().running,
        "model: a quest script first reached from elsewhere has had its OnInit (the quest itself isn't started)"
    );

    // An array property from the plugin ("Actor[]"): its elements are actors, and each instance has its own copy.
    let mut holder = Script { name: "ArrayHolder".into(), parent: "ObjectReference".into(), ..Default::default() };
    holder.variables = vec![Variable { name: "::Crew_var".into(), ty: "Actor[]".into(), initial: n() }];
    holder.properties = vec![Property { name: "Crew".into(), ty: "Actor[]".into(), is_auto: true, auto_var: "::Crew_var".into(), ..Default::default() }];
    // Crew[0].IsBleedingOut(); Crew[0] = None
    put(
        &mut holder,
        "",
        Function {
            name: "FirstBleeding".into(),
            return_type: "bool".into(),
            locals: locals(&[("a", "Actor"), ("r", "bool")]),
            code: vec![
                ins(Op::ArrayGetElement, vec![id("a"), id("::Crew_var"), i(0)]),
                ins(Op::CallMethod, vec![id("IsBleedingOut"), id("a"), id("r")]),
                ins(Op::ArraySetElement, vec![id("::Crew_var"), i(0), n()]),
                ins(Op::Return, vec![id("r")]),
            ],
            ..Default::default()
        },
    );
    probe.add(&holder);
    let arr = Value::array(vec![Value::obj(Handle::form(0x410), "")]); // as loaded from world.txt: untyped until the property's type applies
    m.world.scripts.insert(0x401, vec!["ArrayHolder".into()]);
    m.world.props.entry(0x401).or_default().entry("arrayholder".into()).or_default().insert("crew".into(), arr.clone());
    let bleeding = probe.run(&mut m, "ArrayHolder", "FirstBleeding", reference(0x401), vec![]); // untyped, the call wouldn't resolve (None)
    assert!(
        bleeding.t == T::Bool && !bleeding.b && arr.arr.as_ref().unwrap().borrow()[0].h.form == 0x410,
        "vm: array property elements take the declared type (Actor), and a script's writes don't touch the plugin's value"
    );

    // ---- The Story Manager ----
    let story_path = temp_file("story.txt", STORY_TXT);
    assert!(
        m.load_bindings(&story_path).is_ok()
            && m.story_nodes.len() == 7
            && m.bindings[&0x5201].event_fills.len() == 2
            && m.bindings[&0x5200].start_conditions.len() == 1
            && m.bindings[&0x5200].start_conditions[0].p3 == 12626,
        "story: the bindings' Story Manager tree, quest events, start conditions and event aliases load"
    );
    let _ = std::fs::remove_file(&story_path);
    let fill = |m: &mut Model, q: u32, a: i32| m.quests.entry(q).or_default().fills.get(&a).copied().unwrap_or(0);
    let running = |m: &mut Model, q: u32| m.quests.entry(q).or_default().running;
    let scpt = story("SCPT", &[("K1", 0x5100), ("R1", 0x410), ("L1", 0x101)]);
    let started = m.send_story_event(&mut probe.vm, &scpt);
    assert!(
        started == [0x5201] && running(&mut m, 0x5201) && !running(&mut m, 0x5200) && fill(&mut m, 0x5201, 0) == 0x410 && fill(&mut m, 0x5201, 1) == 0x101,
        "story: a script event goes down its keyword's branch; QA's own condition refuses it, QB starts with R1/L1 as its aliases"
    );
    assert!(m.send_story_event(&mut probe.vm, &scpt).is_empty(), "story: the same event again starts nothing (QB is running, QA still refuses)");
    assert_eq!(
        m.send_story_event(&mut probe.vm, &story("SCPT", &[("K1", 0x5101)])),
        [0x5202],
        "story: another keyword takes the sibling branch (siblings ordered by their previous-sibling links)"
    );
    assert!(
        m.start_from_story(&mut probe.vm, 0x5203) && fill(&mut m, 0x5203, 0) == 0x100 && m.fills_by_kind["story event"] == 3,
        "story: a cold start through the story event: the player arriving in the first location the tree accepts (a hold)"
    );
    m.quests.remove(&0x5201);
    assert!(
        probe.run(&mut m, "Keyword", "SendStoryEvent", form(0x5100, "keyword"), vec![form(0x102, "location"), actor(0x412)]).is_none()
            && running(&mut m, 0x5201)
            && fill(&mut m, 0x5201, 0) == 0x412
            && fill(&mut m, 0x5201, 1) == 0x102
            && m.story_events_sent.len() == 1,
        "story: Keyword.SendStoryEvent(akLoc, akRef1) from a script dispatches a script event (and is kept for cold starts)"
    );
    assert!(
        m.send_story_event(&mut probe.vm, &story("SCPT", &[("K1", 0x5100), ("R1", 0x411)])) == [0x5200] && fill(&mut m, 0x5200, 0) == 0x411,
        "story: with NPC 701 as R1 (a condition run on the event's data), QA takes the event"
    );
    let stand_in = probe.run(&mut m, "ReferenceAlias", "GetReference", Value::obj(Handle { form: 0x5202, alias: 5 }, "referencealias"), vec![]).h.form; // no fill rule
    let placeholders_before = m.placeholders;
    m.quests.remove(&0x5201);
    m.send_story_event(&mut probe.vm, &story("SCPT", &[("K1", 0x5100), ("R1", stand_in), ("L1", 0x101)]));
    assert!(
        running(&mut m, 0x5201) && fill(&mut m, 0x5201, 0) == stand_in && m.placeholders == placeholders_before + 1,
        "story: a sender's placeholder passed on through an event still counts as a placeholder fill"
    );
    m.quests.remove(&0x5201);
    m.story_events_sent = vec![story("SCPT", &[("K1", 0x5100), ("R1", stand_in), ("L1", 0x101)])];
    assert!(!m.start_from_story(&mut probe.vm, 0x5201), "story: cold starts don't replay events carrying stand-ins");
}

#[test]
fn sort_orders_like_a_sort() {
    // The libc++ port must at least sort: every length through the insertion, partition and ninther paths.
    let mut seed = 12345u32;
    for len in 0..300usize {
        let mut v: Vec<(u32, usize)> = (0..len)
            .map(|k| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                ((seed >> 16) % 7, k)
            })
            .collect();
        super::sort(&mut v, |a, b| a.0 > b.0);
        assert!(v.windows(2).all(|w| w[0].0 >= w[1].0), "sorted descending at length {len}");
        let mut ks: Vec<usize> = v.iter().map(|e| e.1).collect();
        ks.sort();
        assert!(ks.into_iter().eq(0..len), "a permutation at length {len}");
    }
}

#[test]
fn game_time_is_the_world_clock_and_game_timers_follow_its_jumps() {
    use super::vm::GameClock;
    let mut m = Model::default();
    let mut p = Probe::new(&mut m);
    let quest = || Value::obj(Handle::form(0x999), "quest");
    p.vm.set_game_clock(GameClock { days: 100.25, at: 0.0, scale: 20.0 });
    p.vm.tick(&mut m, 0.0);
    assert!((p.run(&mut m, "Utility", "GetCurrentGameTime", Value::none(), vec![]).as_float() - 100.25).abs() < 1e-4, "GetCurrentGameTime is the shared clock's days passed");
    // 60 s on at timescale 20 is 20 game minutes
    p.vm.tick(&mut m, 60.0);
    let g = p.run(&mut m, "Utility", "GetCurrentGameTime", Value::none(), vec![]).as_float() as f64;
    assert!((g - (100.25 + 1200.0 / 86400.0)).abs() < 1e-3, "{g}");
    // a game-time timer is due in game days, on the world clock
    p.run(&mut m, "Form", "RegisterForSingleUpdateGameTime", quest(), vec![Value::float(1.0)]);
    assert!(m.timers.len() == 1 && m.timers[0].game && (m.timers[0].due - (100.25 + 1200.0 / 86400.0 + 1.0 / 24.0)).abs() < 1e-3, "the timer is due an hour of game time from now");
    m.tick(&mut p.vm, 61.0);
    assert_eq!(m.timers.len(), 1, "not due yet");
    // the shared clock jumps (a rest, a fast travel): the timer fires at once, though little real time has passed
    p.vm.set_game_clock(GameClock { days: 100.32, at: 62.0, scale: 20.0 });
    p.vm.tick(&mut m, 62.0);
    m.tick(&mut p.vm, 62.0);
    assert!(m.timers.is_empty(), "a rest past its due time fires a game-time timer");
    // WaitGameTime ends when the shared clock reaches it: two game hours, however the clock gets there
    p.vm.set_game_clock(GameClock { days: 100.32, at: 62.0, scale: 20.0 });
    p.vm.tick(&mut m, 62.0);
    p.run(&mut m, "Utility", "WaitGameTime", Value::none(), vec![Value::float(2.0)]);
    assert!(!p.vm.idle(), "WaitGameTime suspends the script");
    p.vm.tick(&mut m, 70.0);
    assert!(!p.vm.idle(), "8 s of real time is not two game hours");
    p.vm.set_game_clock(GameClock { days: 100.32 + 0.1, at: 70.0, scale: 20.0 });
    p.vm.tick(&mut m, 71.0);
    assert!(p.vm.idle(), "a rest of 2.4 hours wakes it");
    // the timescale is the clock's, not a constant 20
    p.vm.set_game_clock(GameClock { days: 100.32, at: 62.0, scale: 40.0 });
    p.vm.tick(&mut m, 72.0);
    let g = p.run(&mut m, "Utility", "GetCurrentGameTime", Value::none(), vec![]).as_float() as f64;
    assert!((g - (100.32 + 400.0 / 86400.0)).abs() < 1e-3, "{g}");
    p.run(&mut m, "Form", "RegisterForUpdateGameTime", quest(), vec![Value::float(2.0)]);
    assert!((m.timers[0].interval - 2.0 / 24.0).abs() < 1e-9 && m.timers[0].game, "a repeating one repeats every two game hours");
}

#[test]
fn conditional_variables_for_get_vm_quest_variable() {
    // GetVMQuestVariable reads only Conditional scripts (SkyrimVR.exe 0x1402E7700, docs/re/AI.md 9.4)
    let files: Files = Default::default();
    let mut w = PexWriter::default();
    let mut add = |s: &Script| {
        let bytes = w.write(s);
        files.borrow_mut().insert(lower(&s.name), bytes);
    };
    add(&base("Form", "", vec![]));
    add(&base("Quest", "Form", vec![]));
    let var = |name: &str, ty: &str, initial| Variable { name: name.into(), ty: ty.into(), initial };
    let touch = Function { name: "Touch".into(), return_type: "None".into(), code: vec![ins(Op::Return, vec![n()])], ..Default::default() };
    let mut c = Script { name: "CondScript".into(), parent: "Quest".into(), conditional: true, ..Default::default() };
    c.variables = vec![var("::Count_var", "int", i(7)), var("::Done_var", "bool", b(true)), var("::Rate_var", "float", f(0.5)), var("::Name_var", "string", st("x"))];
    put(&mut c, "", touch.clone());
    let mut p = Script { name: "PlainScript".into(), parent: "Quest".into(), ..Default::default() };
    p.variables = vec![var("::Count_var", "int", i(99)), var("::Other_var", "int", i(3))];
    put(&mut p, "", touch);
    add(&c);
    add(&p);
    assert!(pex::load(&files.borrow()["condscript"]).unwrap().conditional, "pex: the Conditional user flag round-trips");
    assert!(!pex::load(&files.borrow()["plainscript"]).unwrap().conditional);
    let mut world = FakeWorld::default();
    let mut vm = Vm::new(loader(&files));
    let quest = Handle::form(QUEST);
    assert!(vm.call(&mut world, quest, "CondScript", "Touch", vec![]));
    assert!(vm.call(&mut world, quest, "PlainScript", "Touch", vec![]));
    assert_eq!(vm.conditional_var(QUEST, "::Count_var"), Some(7.0), "the Conditional script's value, not the plain one's 99");
    assert_eq!(vm.conditional_var(QUEST, "::done_var"), Some(1.0), "bool as 1");
    assert_eq!(vm.conditional_var(QUEST, "::rate_var"), Some(0.5));
    assert_eq!(vm.conditional_var(QUEST, "::name_var"), Some(0.0), "found, not numeric: 0");
    assert_eq!(vm.conditional_var(QUEST, "::other_var"), None, "only in a plain script");
    let qv = vm.quest_vars(QUEST);
    assert!(qv.iter().any(|(n, v)| n == "::count_var" && *v == 7.0) && !qv.iter().any(|(n, _)| n == "::other_var"));
}

/// (round 468, one clock) `quest_vars` must not depend on the order a HashMap happens to iterate: two Conditional scripts on one
/// quest that both declare `::Count_var` (7 and 5) give the value `conditional_var` reads (the first by script name, 7) in every
/// VM, whatever order the instances were made in. Each `HashMap::new` in a process is seeded differently, so 32 fresh VMs
/// (instances made in rotated orders) cover many iteration orders in one run. Failed before the fix: story.rs copies the list
/// into the model's map, the last of a name wins, and that was whichever instance the map visited last.
#[test]
fn quest_vars_do_not_depend_on_map_order() {
    let files: Files = Default::default();
    let mut w = PexWriter::default();
    let mut add = |s: &Script| {
        let bytes = w.write(s);
        files.borrow_mut().insert(lower(&s.name), bytes);
    };
    add(&base("Form", "", vec![]));
    add(&base("Quest", "Form", vec![]));
    let var = |name: &str, ty: &str, initial| Variable { name: name.into(), ty: ty.into(), initial };
    let touch = Function { name: "Touch".into(), return_type: "None".into(), code: vec![ins(Op::Return, vec![n()])], ..Default::default() };
    let names: Vec<String> = (0..8).map(|k| format!("Cond{}", (b'A' + k) as char)).collect();
    for (k, name) in names.iter().enumerate() {
        let mut c = Script { name: name.clone(), parent: "Quest".into(), conditional: true, ..Default::default() };
        let count = if k == 0 { 7 } else { 7 - k as i32 };
        c.variables = vec![var("::Count_var", "int", i(count)), var(&format!("::Own{k}_var"), "int", i(k as i32))];
        put(&mut c, "", touch.clone());
        add(&c);
    }
    let mut runs: Vec<Vec<(String, f32)>> = Vec::new();
    for r in 0..32 {
        let mut world = FakeWorld::default();
        let mut vm = Vm::new(loader(&files));
        for k in 0..names.len() {
            assert!(vm.call(&mut world, Handle::form(QUEST), &names[(k + r) % names.len()], "Touch", vec![]));
        }
        let qv = vm.quest_vars(QUEST);
        // (story.rs `seed_quest_vars`: the list goes into a map, the last of a name wins)
        let as_story: std::collections::BTreeMap<String, f32> = qv.iter().cloned().collect();
        assert_eq!(as_story.get("::count_var").copied(), vm.conditional_var(QUEST, "::Count_var"), "run {r}: the story's copy reads as GetVMQuestVariable does");
        assert_eq!(as_story.get("::count_var").copied(), Some(7.0), "run {r}");
        runs.push(qv);
    }
    assert!(runs.windows(2).all(|p| p[0] == p[1]), "quest_vars differ between VMs: {:?} vs {:?}", runs[0], runs.iter().find(|x| **x != runs[0]));
}

#[test]
fn topic_info_fragment_advances_the_quest() {
    // MQ106DelphineIntroA0's line 0x000C65A2 (Skyrim.esm): its Begin fragment TIF__000C65A2.Fragment_0 is
    //   akSpeaker = akSpeakerRef as Actor; GetOwningQuest().SetStage(30)
    // assembled here instruction for instruction (pex.py dis of the game's script), run through the TopicInfo event
    // the engine sends when the line starts (docs/re/AI.md 14.7).
    const MQ106: u32 = 0x0003_2926;
    const INFO: u32 = 0x000C_65A2;
    const DELPHINE: u32 = 0x0001_3485;
    let files: Files = Default::default();
    let mut w = PexWriter::default();
    let mut add = |s: &Script| {
        let bytes = w.write(s);
        files.borrow_mut().insert(lower(&s.name), bytes);
    };
    add(&base("Form", "", vec![]));
    add(&base("ObjectReference", "Form", vec![]));
    add(&base("Actor", "ObjectReference", vec![]));
    add(&base("Quest", "Form", vec![native_fn("SetStage", "bool", &[("aiStage", "int")], false)]));
    add(&base("TopicInfo", "Form", vec![native_fn("GetOwningQuest", "Quest", &[], false)]));
    let mut tif = Script { name: "TIF__000C65A2".into(), parent: "TopicInfo".into(), ..Default::default() };
    put(
        &mut tif,
        "",
        Function {
            name: "Fragment_0".into(),
            return_type: "None".into(),
            params: vec![("akSpeakerRef".into(), "ObjectReference".into())],
            locals: locals(&[("::temp0", "Actor"), ("akSpeaker", "Actor"), ("::temp1", "Quest"), ("::temp2", "bool")]),
            code: vec![
                ins(Op::Cast, vec![id("::temp0"), id("akSpeakerRef")]),
                ins(Op::Assign, vec![id("akSpeaker"), id("::temp0")]),
                ins(Op::CallMethod, vec![id("GetOwningQuest"), id("self"), id("::temp1")]),
                ins(Op::CallMethod, vec![id("SetStage"), id("::temp1"), id("::temp2"), i(30)]),
            ],
            ..Default::default()
        },
    );
    add(&tif);
    let mut m = Model::default();
    let world = temp_file("dlg_world.txt", "T 00013485 ACHR\nT 00032926 QUST\n");
    m.load_world(&world).unwrap();
    let _ = std::fs::remove_file(&world);
    // dialogue_export.py's lines for the topic and the info
    let dlg = temp_file(
        "dialogue.txt",
        "D 000C6599 MQ106DelphineIntroA0 quest=00032926 branch=0003292D cat=0 subtype=0 snam=CUST flags=0 priority=50\n\
         I 000C65A2 000C6599 flags=1 reset=0 shared=00000000 choices=- deleted=0 responses=1\n\
         IC 000C65A2 000000000000803f4800000078340100000000000000000000000000ffffffff\n\
         IF 000C65A2 TIF__000C65A2 begin=Fragment_0 end=-\n\
         S 000C65A2 TIF__000C65A2\n",
    );
    m.load_dialogue(&dlg).unwrap();
    let _ = std::fs::remove_file(&dlg);
    let mut vm = Vm::new(loader(&files));
    m.bind_natives(&mut vm);
    assert!(!m.run_topic_info(&mut vm, INFO, DELPHINE, true), "no End fragment");
    assert!(m.run_topic_info(&mut vm, INFO, DELPHINE, false), "the Begin fragment runs");
    assert_eq!(m.quests.get(&MQ106).map(|q| q.stage), Some(30), "GetOwningQuest() is MQ106; SetStage(30)");
    assert!(m.events.iter().any(|e| e == "topicinfo 000C65A2 begin 00013485"));
    // who set it (round 14: MQ106 25 was set on the server with no line naming the setter): the stage's timeline line names the
    // script function whose SetStage it was; a stage the server runs itself names none
    let line = m.events.iter().find(|e| e.starts_with("stage ")).cloned().unwrap_or_default();
    assert!(line.ends_with(" 30 by tif__000c65a2.Fragment_0") || line.ends_with(" 30 by TIF__000C65A2.Fragment_0"), "{line}");
    assert!(vm.native_caller().is_none(), "no native runs now");
    m.set_stage(&mut vm, MQ106, 40);
    assert!(m.events.iter().any(|e| e.starts_with("stage ") && e.ends_with(" 40")), "the server's own: no `by`: {:?}", m.events);
}

#[test]
fn an_instance_starts_in_its_scripts_auto_state_so_its_handlers_there_run() {
    // `auto state waiting` holding OnPing, as defaultSetStageTrigSCRIPT keeps onTriggerEnter in waitingforplayer: the engine
    // starts every instance in its auto state; an instance left in "" never hears the event.
    let files: Files = Default::default();
    let mut w = PexWriter::default();
    let mut caller = Script { name: "Caller".into(), ..Default::default() };
    put(&mut caller, "", native_fn("Report", "none", &[("a", "int"), ("b", "int"), ("c", "int")], true));
    files.borrow_mut().insert("caller".into(), w.write(&caller));
    let mut a = Script { name: "AutoScript".into(), auto_state: "waiting".into(), ..Default::default() };
    put(
        &mut a,
        "waiting",
        Function { name: "OnPing".into(), return_type: "None".into(), code: vec![ins(Op::CallStatic, vec![id("Caller"), id("Report"), id("::nonevar"), i(7), i(0), i(0)])], ..Default::default() },
    );
    files.borrow_mut().insert("autoscript".into(), w.write(&a));
    for (on, want) in [(true, 7), (false, 0)] {
        let mut world = FakeWorld::default();
        let mut vm = Vm::new(loader(&files));
        vm.auto_states = on;
        vm.send_event(&mut world, Handle::form(0x99), "OnPing", vec![]);
        assert_eq!(world.report.0, want, "auto_states {on}");
    }
    // the runtime the server and the gym load turns it on
    let mut m = Model::default();
    assert!(super::runtime::vm_over(&mut m, std::path::Path::new("/nonexistent")).auto_states);
}

/// The server's dialogue rules over the game's own data (the cache tools/re builds; skipped without it): talking to an NPC must
/// be served, not refused for a condition function the rules don't run. The NPC runs `pkg` (its interrupt flags: the export's).
/// Every start-game-enabled quest runs, as in the game (the server's own start leaves out the quests it can't serve; a game's
/// save brings them back). Returns the first function that is not served, with the record it gates.
fn talk_in_the_game(npc: u32, pkg: Option<sk_sim::ai::conditions::RunningPackage>) -> Option<Result<Vec<sk_sim::ai::talk::Out>, sk_sim::ai::conditions::Unsupported>> {
    talk_at_stage(npc, Some(pkg), &[])
}

/// The NPC's first package in the export (its N line), with the P line's type and interrupt flags: what its game would report
/// when it stands at its place.
fn first_package(dir: &std::path::Path, base: u32) -> Option<sk_sim::ai::conditions::RunningPackage> {
    let text = std::fs::read_to_string(dir.join("packages.txt")).ok()?;
    sk_sim::packages::first_listed(&text, Some(&[base])).remove(&base)
}

/// As talk_in_the_game, with quests at stages (each one running at that stage, as the scene's console fixture sets). `pkg` None:
/// the NPC's first package in the export.
fn talk_at_stage(npc: u32, pkg: Option<Option<sk_sim::ai::conditions::RunningPackage>>, stages: &[(u32, i32)]) -> Option<Result<Vec<sk_sim::ai::talk::Out>, sk_sim::ai::conditions::Unsupported>> {
    use sk_sim::ai::dialogue::{Dialogue, GameDate, Teller};
    use sk_sim::ai::talk::{Ctx, Talks, Who};
    let dir = std::path::Path::new(&std::env::var("HOME").ok()?).join(".cache/sk-allq/catalog");
    let text = std::fs::read_to_string(dir.join("dialogue.txt")).ok()?;
    if !dir.join("bindings.txt").exists() {
        return None;
    }
    let (mut m, _vm) = super::runtime::load(&dir).ok()?;
    let d = Dialogue::parse(&text).ok()?;
    for (&q, dq) in &d.quests {
        if dq.flags & 1 != 0 {
            m.quests.entry(q).or_default().running = true;
        }
    }
    for &(q, st) in stages {
        let e = m.quests.entry(q).or_default();
        e.running = true;
        e.stage = st;
        e.done.insert(st);
    }
    let pkg = match pkg {
        Some(p) => p,
        None => first_package(&dir, m.base_of(npc)),
    };
    m.running_packages.insert(npc, pkg);
    let running: Vec<u32> = m.quests.iter().filter(|(_, q)| q.running).map(|(&f, _)| f).collect();
    let mut teller = Teller::default();
    teller.update(&d, &[], &running);
    let mut env = super::model::ModelEnv::new(&mut m);
    // the server's detection: the NPC talking to the player sees it (level 3: the detection system's "seen")
    env.detection_of_player.insert(npc, 3);
    // the asking game's player: not arrested, weapon sheathed, no magic effects
    env.player_facts.insert(1, super::model::PlayerFacts { arrested: Some(false), weapon_state: Some(0), effect_keywords: Some(Vec::new()), worn_keywords: Some(Vec::new()), disease: Some(false), spell_keywords: Some(Default::default()), ..Default::default() });
    env.asker.set(1);
    let cx = Ctx { d: &d, teller: &teller, env: &env, now: GameDate::from_days((201, 7, 17), 0.0), on_fragment: None };
    let who = Who { pid: "p".into(), conn: 1, player_ref: super::model::PLAYER_REF };
    let mut rolls = sk_sim::rng::Rolls { seed: 1, entity: 0x0D1A_0000, stream: sk_sim::rng::stream::AI, tick: 1, n: 0 };
    Some(Talks::default().talk(&cx, &who, 1, npc, &mut rolls))
}

#[test]
fn the_gym_scenes_talks_are_served() {
    // (scene, NPC ref, quest stages the scene's console fixture sets)
    let scenes: &[(&str, u32, &[(u32, i32)])] = &[
        ("race-talk / act-human-npc-talks", 0x13485, &[]),
        ("stall-mq103-180-talk", 0x1A67E, &[(0xD0800, 180)]),
        ("stall-mq104-200-talk", 0x886B3, &[(0x2610C, 200)]),
        ("stall-mq105-55-talk", 0x886B3, &[(0x242BA, 55)]),
        ("stall-mq106-25-talk", 0x13485, &[(0x32926, 25)]),
        ("stall-mq106-40-talk", 0x13485, &[(0x32926, 40)]),
        ("stall-mq106-160-talk", 0x13485, &[(0x32926, 160)]),
        ("stall-mq201-40-talk", 0x33F46, &[(0x35D5F, 40)]),
        ("stall-mq202-10-talk", 0x20545, &[(0x36191, 10)]),
        ("stall-mq202-130-talk", 0x19DFD, &[(0x36191, 130)]),
        ("stall-mq204-135-talk", 0x3C57D, &[(0x2D515, 135)]),
    ];
    let mut refused = Vec::new();
    for &(scene, npc, stages) in scenes {
        let Some(r) = talk_at_stage(npc, None, stages) else { return };
        match r {
            Ok(outs) if outs.iter().any(|o| matches!(o, sk_sim::ai::talk::Out::Line { .. })) => {}
            Ok(outs) => refused.push(format!("{scene}: {npc:08X} says nothing: {outs:?}")),
            Err(u) => refused.push(format!("{scene}: {:08X} function {} ({}) in {:08X}", npc, u.func, sk_sim::ai::conditions::function_name(u.func).unwrap_or("?"), u.form)),
        }
    }
    assert!(refused.is_empty(), "{refused:#?}");
}

/// MG01's magic line (INFO 0006FEE9, shared 0006FEC4; dialogue-line after the party's vote): on the player (run on the target),
/// IsWeaponMagicOut and SpellHasKeyword(left or right hand, 0001CEAD). The server decides it from the player's game's `sk=` and
/// `ws=` facts, no longer refused (function 596 was not served: the line was intermittently wrong or missing).
#[test]
fn mg01s_magic_line_reads_the_players_spell_in_hand() {
    use sk_sim::ai::conditions::{list_true, Solution, Unsupported};
    let Some(dir) = std::env::var("HOME").ok().map(|h| std::path::Path::new(&h).join(".cache/sk-allq/catalog")) else { return };
    let Ok(text) = std::fs::read_to_string(dir.join("dialogue.txt")) else { return };
    if !dir.join("bindings.txt").exists() {
        return;
    }
    let Ok((mut m, _vm)) = super::runtime::load(&dir) else { return };
    let d = sk_sim::ai::dialogue::Dialogue::parse(&text).unwrap();
    let info = d.infos.get(&0x6FEE9).expect("INFO 0006FEE9");
    let spells: Vec<&sk_sim::ai::conditions::Item> = info.conds.iter().filter(|c| c.func == 596).collect();
    assert_eq!(spells.iter().map(|c| (c.p1, c.p2, c.run_on)).collect::<Vec<_>>(), vec![(0, 0x1CEAD, 1), (1, 0x1CEAD, 1)], "the line's two SpellHasKeyword items");
    let orgnar = 0x13486;
    let mut env = super::model::ModelEnv::new(&mut m);
    env.asker.set(1);
    let sol = Solution { subject: orgnar, target: super::model::PLAYER_REF, ..Default::default() };
    let mut rolls = sk_sim::rng::Rolls { seed: 1, entity: 1, stream: sk_sim::rng::stream::AI, tick: 1, n: 0 };
    let only = |v: Vec<&sk_sim::ai::conditions::Item>| v.into_iter().cloned().collect::<Vec<_>>();
    // the spell items alone (left OR right)
    let list = only(spells.clone());
    let facts = |sk: [Vec<u32>; 4]| super::model::PlayerFacts { weapon_state: Some(3), spell_keywords: Some(sk), ..Default::default() };
    // no `sk=` reported: unknown, refused
    env.player_facts.insert(1, super::model::PlayerFacts { weapon_state: Some(3), ..Default::default() });
    assert_eq!(list_true(&list, &sol, &env, &mut rolls).map_err(|u: Unsupported| u.func), Err(596));
    env.player_facts.insert(1, facts([vec![], vec![0x1CEAD], vec![], vec![]]));
    assert_eq!(list_true(&list, &sol, &env, &mut rolls), Ok(true), "the right hand's spell has it");
    env.player_facts.insert(1, facts([vec![0x1CEAD], vec![], vec![], vec![]]));
    assert_eq!(list_true(&list, &sol, &env, &mut rolls), Ok(true), "the left hand's spell has it");
    env.player_facts.insert(1, facts([vec![], vec![], vec![0x1CEAD], vec![]]));
    assert_eq!(list_true(&list, &sol, &env, &mut rolls), Ok(false), "a power's keyword is not a hand's");
    // the whole info's conditions never hang on 596 now
    let all = info.conds.clone();
    assert!(list_true(&all, &sol, &env, &mut rolls).map_err(|u| u.func) != Err(596));
}

#[test]
fn orgnars_greeting_is_served() {
    // Orgnar 00013486 on OrgnarWorkInn0x24 (interrupt flags FEFF: world interactions allowed)
    let pkg = sk_sim::ai::conditions::RunningPackage { form: 0xB0D13, interrupt_flags: 0xFEFF, kind: 18, template: 0x604EE };
    let Some(r) = talk_in_the_game(0x13486, Some(pkg)) else { return };
    match r {
        Ok(outs) => assert!(outs.iter().any(|o| matches!(o, sk_sim::ai::talk::Out::Line { .. } | sk_sim::ai::talk::Out::Menu { .. })), "{outs:?}"),
        Err(u) => panic!("not served: function {} ({}) in {:08X}", u.func, sk_sim::ai::conditions::function_name(u.func).unwrap_or("?"), u.form),
    }
}

/// The stall scenes' console pre-state over the game's own scripts (the cache tools/re builds; skipped without it): what the
/// quest's fragments enable when the scene's `setstage` lines run, in order. The beat's target must be among them, or no
/// game ever shows it and the scene fails whatever the bots do.
fn enabled_by_stages(quest: u32, stages: &[i32]) -> Option<Vec<u32>> {
    let dir = std::path::Path::new(&std::env::var("HOME").ok()?).join(".cache/sk-allq/catalog");
    if !dir.join("bindings.txt").exists() {
        return None;
    }
    let (mut m, mut vm) = super::runtime::load(&dir).ok()?;
    m.start(&mut vm, quest);
    for &s in stages {
        m.set_stage(&mut vm, quest, s);
    }
    vm.tick(&mut m, 1.0);
    Some(m.commands.iter().filter(|c| c.native.eq_ignore_ascii_case("ObjectReference.Enable")).map(|c| c.target).collect())
}

#[test]
fn stall_mq204_81_pre_state_enables_the_third_word() {
    // MQ204 82 is set by trigger 000B39C6 (defaultSetStageTrigSCRIPT, prerequisite 81): the WordTrigger the third word's effect
    // 000B39C5 (Alias_WordClearSkies3, FXGreybeardShoutScript) enables after it plays on load. Stage 72's fragment enables that
    // effect; a console `setstage 81` alone never runs 72 (gym batch-1108-1844: stall-mq204-81-activate, no stage in any game).
    let Some(only_81) = enabled_by_stages(0x2D515, &[81]) else { return };
    assert!(!only_81.contains(&0xB39C5), "{only_81:08X?}");
    let with_72 = enabled_by_stages(0x2D515, &[72, 81]).unwrap();
    assert!(with_72.contains(&0xB39C5), "the scene's pre-state (setstage 72, then 81) enables the third word's effect: {with_72:08X?}");
}

/// The catalog's own scripts (skipped without the cache), `quest` started and `stages` set in order, as a stall scene's console pre-state.
fn catalog_at(quest: u32, stages: &[i32]) -> Option<(Model, Vm)> {
    let dir = std::path::Path::new(&std::env::var("HOME").ok()?).join(".cache/sk-allq/catalog");
    if !dir.join("bindings.txt").exists() {
        return None;
    }
    let (mut m, mut vm) = super::runtime::load(&dir).ok()?;
    m.start(&mut vm, quest);
    for &s in stages {
        m.set_stage(&mut vm, quest, s);
    }
    vm.tick(&mut m, 1.0);
    Some((m, vm))
}

fn stage_of(m: &Model, quest: u32) -> i32 {
    m.quests.get(&quest).map_or(-1, |q| q.stage)
}

fn the_player() -> Value {
    Value::obj(Handle::form(0x14), "ObjectReference")
}

#[test]
fn stall_mq204_86_stage_90_is_clear_skies_on_a_fog_wall_not_a_walk() {
    // MQ204 90 has no trigger and no fragment of 86 leading to it: MQ204ShoutTrigger (the fog walls, ACTI 0009700F) sets it in
    // setFogState(false), which MQShoutTrigger's OnHit (auto state WaitingForTrigger) runs for a spell source. So the beat is a Clear
    // Skies at the first wall, 00094CCF; walking up to it (the old goal: qMQ204ay's 423-811 s with no stage) only casts the fog's
    // spell on the player (OnTriggerEnter).
    const MQ204: u32 = 0x2D515;
    let Some((mut m, mut vm)) = catalog_at(MQ204, &[86]) else { return };
    assert_eq!(stage_of(&m, MQ204), 86);
    vm.send_event(&mut m, Handle::form(0x94CCF), "OnTriggerEnter", vec![the_player()]);
    vm.tick(&mut m, 2.0);
    assert_eq!(stage_of(&m, MQ204), 86, "walking into the fog sets nothing");
    // OnHit(akAggressor = the player, akSource = VoiceClearSkies1 0003F50B, no projectile, four false flags): the host's Struck
    let f = Value::boolean(false);
    let hit = vec![the_player(), Value::obj(Handle::form(0x3F50B), "Form"), Value::none(), f.clone(), f.clone(), f.clone(), f];
    vm.send_event(&mut m, Handle::form(0x94CCF), "OnHit", hit);
    vm.tick(&mut m, 3.0);
    assert_eq!(stage_of(&m, MQ204), 90, "Clear Skies on the fog wall sets MQ204 90");
    assert!(m.commands.iter().any(|c| c.native.eq_ignore_ascii_case("ObjectReference.Disable") && c.target == 0x94CCF), "the wall's fog goes off");
}

#[test]
fn stall_mq202_65_stage_70_is_the_guards_combat_state_once() {
    // MQ202 70: defaultSetStageAliasScript's OnCombatStateChanged on the Thalmor embassy's guards (aliases 63, 64, 65): the party's first
    // blow on one puts it in combat with the player (host.rs combat_state_changed, from main.rs `on_hit` through story.rs `party_blow`).
    // The state changes once: a second blow sends nothing, and IsInCombat reads it.
    const MQ202: u32 = 0x36191;
    // (coordinator, 12-23) the pre-state is the game's own order: 60 before 65. The ambushers (Alias_FlagonAmbush1-3, aliases 63-65) are
    // placed initially disabled and only MQ202 60's Fragment_41 enables them (server-rs/tests/mq202_disabled_ambusher.rs), and a
    // disabled actor hears no combat event (host.rs `disabled_hears_nothing`). With stages [10, 65] alone the guard stayed disabled:
    // the data before the 23 Dec refresh did not carry that, so the old pre-state passed on a guard the game would not have enabled.
    let Some((mut m, mut vm)) = catalog_at(MQ202, &[10, 60, 65]) else { return };
    let guard = m.fill_pub(MQ202, 63);
    assert!(m.is_enabled(guard), "MQ202 60's fragment has enabled the ambusher");
    assert_ne!(guard, 0, "alias 63 has its guard");
    assert!(super::host::combat_state_changed(&mut m, &mut vm, guard, 0x14, 1));
    vm.tick(&mut m, 2.0);
    assert_eq!(stage_of(&m, MQ202), 70, "the guard in combat with the player sets MQ202 70");
    assert!(m.combat.contains(&guard));
    assert!(!super::host::combat_state_changed(&mut m, &mut vm, guard, 0x14, 1), "already in combat: no second event");
}

#[test]
fn stall_mq105_130_stage_140_is_the_success_trigger_behind_the_sprint_gate() {
    // MQ105 130's fragment starts SprintTrialScene 0002F7B7 and enables the start trigger 0003FB00 (MQ105SprintTriggerScript): the
    // player standing in it lets the scene go on; phase 3 opens the gate 0003FAFB and enables the success trigger 0003FB02
    // (OpenSprintTrialGate), 0.7 s later phase 4 closes it. 0003FB02 (defaultSetStageTrigSCRIPT, stage 140, prerequisite 130) sets
    // 140 for a player who gets inside: m9h4's console move past the gate never was.
    const MQ105: u32 = 0x242BA;
    let Some((mut m, mut vm)) = catalog_at(MQ105, &[130]) else { return };
    assert_eq!(stage_of(&m, MQ105), 130);
    assert!(m.commands.iter().any(|c| c.native.eq_ignore_ascii_case("ObjectReference.Enable") && c.target == 0x3FB00), "130 enables the trial's start trigger");
    vm.send_event(&mut m, Handle::form(0x3FB02), "OnTriggerEnter", vec![the_player()]);
    vm.tick(&mut m, 2.0);
    assert_eq!(stage_of(&m, MQ105), 140, "the success trigger sets MQ105 140");
    // the trial not begun (130 not done): the same trigger sets nothing
    let (mut m2, mut vm2) = catalog_at(MQ105, &[120]).unwrap();
    vm2.send_event(&mut m2, Handle::form(0x3FB02), "OnTriggerEnter", vec![the_player()]);
    vm2.tick(&mut m2, 2.0);
    assert_ne!(stage_of(&m2, MQ105), 140);
}

#[test]
fn round152_mq105_250_enables_the_word_wall_fx_whose_end_enables_255s_box() {
    // mq-run round 152, leg 05c's MQ105 255: its box 000C437E (defaultsetStageTrigSCRIPT, prereq 250) starts disabled with no enable
    // parent. 250's Fragment_79 enables Alias_WulfgarWord's 000C437C (FXGreybeardShoutScript, auto state "waiting"); the engine loads
    // its 3D in the party's cell, so its OnLoad plays "Play" and registers its own "End"; on "End" (state "playing") it waits 3 s and
    // enables the WordTrigger 000C437E. Before: no OnLoad on the server (a reference's own OnLoad was the games'), the box stayed off.
    const MQ105: u32 = 0x242BA;
    const FX: u32 = 0xC437C;
    const BOX: u32 = 0xC437E;
    let run = |loads: bool, near: bool| -> Option<bool> {
        let (mut m, mut vm) = catalog_at(MQ105, &[245])?;
        if !loads {
            m.enable_loads = None;
        }
        let (space, pos) = m.ref_place(FX)?;
        m.party = vec![if near { (space, [pos[0] + 300.0, pos[1], pos[2]]) } else { (0x3C, [0.0, 0.0, 0.0]) }];
        assert!(!m.is_enabled(FX) && !m.is_enabled(BOX), "both start disabled");
        m.set_stage(&mut vm, MQ105, 250);
        for t in 2..=12 {
            vm.tick(&mut m, t as f64);
            super::host::anim_tick(&mut m, &mut vm);
        }
        assert!(m.is_enabled(FX), "250 enables the FX");
        Some(m.is_enabled(BOX))
    };
    let Some(on) = run(true, true) else { return };
    assert!(on, "the FX's OnLoad -> Play -> End enables the word's trigger box");
    assert_eq!(run(true, false), Some(false), "nobody near: its 3D never loads, no OnLoad");
    assert_eq!(run(false, true), Some(false), "SK_ENABLE_LOADS=0: as before, the box stays off");
    // mq-run round 153 (leg 05c): 250 is set while the party is elsewhere; the FX's 3D loads when they arrive, its OnLoad sent once
    let (mut m, mut vm) = catalog_at(MQ105, &[245]).unwrap();
    let (space, pos) = m.ref_place(FX).unwrap();
    m.party = vec![(0x3C, [0.0, 0.0, 0.0])];
    m.set_stage(&mut vm, MQ105, 250);
    for t in 2..=12 {
        vm.tick(&mut m, t as f64);
        super::host::anim_tick(&mut m, &mut vm);
    }
    let loads = |m: &Model| m.events.iter().filter(|e| e.starts_with("load 000C437C")).count();
    assert!(m.is_enabled(FX) && !m.is_enabled(BOX), "enabled far away: no OnLoad yet, the box off");
    assert_eq!(loads(&m), 0);
    m.party = vec![(space, [pos[0] + 300.0, pos[1], pos[2]])];
    for t in 13..=30 {
        vm.tick(&mut m, t as f64);
        super::host::anim_tick(&mut m, &mut vm);
    }
    assert!(m.is_enabled(BOX), "the party arrived: the FX's OnLoad -> Play -> End enables the box");
    assert_eq!(loads(&m), 1, "its OnLoad once, not again on later ticks");
}

#[test]
fn stall_mq204_135_stage_140_is_fire_breath_on_paarthurnax_not_a_talk() {
    // MQ204 140: MQ204PaarthurnaxScript (Paarthurnax 0003C57D's alias) OnMagicEffectApply(akCaster = the player, akEffect =
    // FireBreathEffect1..3, VoiceFireBreathEffect1 00020E16 the first word's): with 120 done, 140 (before it, 110). The player
    // shouts Yol at him; no line of his sets it (qMQ204ayy's !activate talked and stalled). The server's shouts (voice.rs) send
    // OnMagicEffectApply for the words the sim ports (sk-sim combat/shouts.rs DEFS, Fire Breath among them: voice.rs's
    // mq204_fire_breath_on_paarthurnax test).
    const MQ204: u32 = 0x2D515;
    let Some((mut m, mut vm)) = catalog_at(MQ204, &[120, 135]) else { return };
    // (alias 4, Paarthurnax: bindings.txt `A 4 MQ204PaarthurnaxScript` under MQ204)
    assert!(m.bindings.get(&MQ204).is_some_and(|b| b.alias_scripts.get(&4).is_some_and(|s| s.iter().any(|x| x.eq_ignore_ascii_case("MQ204PaarthurnaxScript")))));
    let h = Handle { form: MQ204, alias: 4 };
    vm.send_event(&mut m, h, "OnActivate", vec![the_player()]);
    vm.tick(&mut m, 2.0);
    assert_eq!(stage_of(&m, MQ204), 135, "using him sets nothing");
    vm.send_event(&mut m, h, "OnMagicEffectApply", vec![the_player(), Value::obj(Handle::form(0x20E16), "MagicEffect")]);
    vm.tick(&mut m, 3.0);
    assert_eq!(stage_of(&m, MQ204), 140, "Fire Breath on Paarthurnax sets MQ204 140");
}

/// The remaining main-quest gates (docs/re/AI.md 14.11): GetMapMarkerVisible from the asking game's map (`mk=`) and the server's AddToMap,
/// GetIsCurrentWeather / IsPleasant from its sky (`wx=`), GetActorValuePercent of Health from the server's combat pool, GetPCIsSex /
/// GetPCIsRace from its body (pstate's race and sex). Unreported: refused, never guessed.
#[test]
fn the_remaining_gates_read_the_asking_game() {
    use sk_sim::ai::conditions::{item_true, Item, SkyState, Solution};
    use std::collections::BTreeMap;
    let mut m = super::model::Model::default();
    let mut types = BTreeMap::new();
    for (f, t) in [(0x162CE, "REFR"), (0x81A, "WTHR"), (0x12F89, "WTHR"), (0x500, "FLST"), (0x13486, "ACHR")] {
        types.insert(f, t.to_string());
    }
    m.world.types = std::rc::Rc::new(types);
    m.world.lists.insert(0x500, vec![0x12F89, 0x81A]);
    let it = |func: u16, op: u8, v: f32, p1: u32, run_on: u32, reference: u32| Item { op_flags: op << 5, value_bits: v.to_bits(), func, p1, p2: 0, run_on, reference, p3: -1, text: Default::default() };
    let marker = it(491, 4, 2.0, 0, 2, 0x162CE); // GetMapMarkerVisible < 2 on the Riverwood marker (MQ102A)
    let sol = Solution { subject: 0x13486, target: super::model::PLAYER_REF, ..Default::default() };
    let mut rolls = sk_sim::rng::Rolls { seed: 1, entity: 1, stream: sk_sim::rng::stream::AI, tick: 1, n: 0 };
    {
        let mut env = super::model::ModelEnv::new(&mut m);
        env.asker.set(2);
        assert_eq!(item_true(&marker, &sol, &env, &mut rolls).map_err(|u| u.func), Err(491), "no map reported: refused");
        env.player_facts.insert(2, super::model::PlayerFacts { map_markers: Some(BTreeMap::new()), ..Default::default() });
        assert_eq!(item_true(&marker, &sol, &env, &mut rolls), Ok(true), "a marker the map does not show: 0");
        env.player_facts.insert(2, super::model::PlayerFacts { map_markers: Some(BTreeMap::from([(0x162CE, 1)])), ..Default::default() });
        assert_eq!(item_true(&marker, &sol, &env, &mut rolls), Ok(true), "visible only: 1");
        env.player_facts.insert(2, super::model::PlayerFacts { map_markers: Some(BTreeMap::from([(0x162CE, 3)])), ..Default::default() });
        assert_eq!(item_true(&marker, &sol, &env, &mut rolls), Ok(false), "visible and travel: 2");
        env.player_facts.insert(2, super::model::PlayerFacts { map_markers: Some(BTreeMap::from([(0x162CE, 2)])), ..Default::default() });
        assert_eq!(item_true(&marker, &sol, &env, &mut rolls), Ok(true), "travel without visible: 0 (the visible bit gates both)");
    }
    // the server's own AddToMap(true) shows it with travel before the game reports
    m.refs.entry(0x162CE).or_default().on_map = true;
    m.refs.entry(0x162CE).or_default().fast_travel = true;
    {
        let mut env = super::model::ModelEnv::new(&mut m);
        env.asker.set(2);
        env.player_facts.insert(2, super::model::PlayerFacts { map_markers: Some(BTreeMap::new()), ..Default::default() });
        assert_eq!(item_true(&marker, &sol, &env, &mut rolls), Ok(false));
        // the sky
        let weather = it(149, 0, 1.0, 0x81A, 0, 0);
        let in_list = it(149, 0, 1.0, 0x500, 0, 0);
        let pleasant = it(266, 3, 0.5, 0, 0, 0);
        assert_eq!(item_true(&weather, &sol, &env, &mut rolls).map_err(|u| u.func), Err(149));
        assert_eq!(item_true(&pleasant, &sol, &env, &mut rolls).map_err(|u| u.func), Err(266));
        let sky = |current, cf, last, lf, pct| super::model::PlayerFacts { sky: Some(SkyState { current, current_flags: cf, last, last_flags: lf, pct }), ..Default::default() };
        env.player_facts.insert(2, sky(0x81A, 1, 0x12F89, 4, 0.25));
        assert_eq!(item_true(&weather, &sol, &env, &mut rolls), Ok(true));
        assert_eq!(item_true(&in_list, &sol, &env, &mut rolls), Ok(true), "a FLST holding the current weather");
        assert_eq!(item_true(&pleasant, &sol, &env, &mut rolls), Ok(false), "0.25 of a pleasant weather, 0.75 of a rainy one");
        env.player_facts.insert(2, sky(0x12F89, 4, 0x81A, 1, 0.25));
        assert_eq!(item_true(&weather, &sol, &env, &mut rolls), Ok(false));
        assert_eq!(item_true(&pleasant, &sol, &env, &mut rolls), Ok(true), "0.75 of the last (pleasant) weather");
        env.player_facts.insert(2, sky(0, 0, 0, 0, 1.0));
        assert_eq!(item_true(&in_list, &sol, &env, &mut rolls), Ok(false), "no current weather: 0");
        // Health percent of an NPC the server's combat holds; another's is refused
        let hurt = it(640, 4, 0.5, 24, 0, 0);
        assert_eq!(item_true(&hurt, &sol, &env, &mut rolls).map_err(|u| u.func), Err(640));
        env.health.insert(0x13486, (40.0, 100.0));
        assert_eq!(item_true(&hurt, &sol, &env, &mut rolls), Ok(true));
        env.health.insert(0x13486, (60.0, 100.0));
        assert_eq!(item_true(&hurt, &sol, &env, &mut rolls), Ok(false));
        env.health.insert(0x13486, (0.0, 0.0));
        assert_eq!(item_true(&hurt, &sol, &env, &mut rolls), Ok(false), "a maximum of 0: 1");
        // the player's body is its game's
        let female = it(131, 0, 1.0, 1, 0, 0);
        env.player_facts.insert(2, super::model::PlayerFacts { body: Some((0x13746, true)), ..Default::default() });
        assert_eq!(item_true(&female, &sol, &env, &mut rolls), Ok(true));
        env.player_facts.insert(2, super::model::PlayerFacts { body: Some((0x13746, false)), ..Default::default() });
        assert_eq!(item_true(&female, &sol, &env, &mut rolls), Ok(false));
    }
}

/// A held stage (the server's story decisions, story.rs `hold_decisions`) is not a script's to set: the script's SetStage notes the
/// ask and sets nothing; the authoritative `set_stage` sets it; once done, a script's repeat asks nothing.
#[test]
fn a_script_asks_for_a_held_stage_and_never_sets_it() {
    let files: Files = Default::default();
    let mut vm = Vm::new(loader(&files));
    let mut m = Model::default();
    const Q: u32 = 0x0003_372B;
    m.held_stages.insert((Q, 210));
    m.held_stages.insert((Q, 220));
    assert!(!m.script_set_stage(&mut vm, Q, 210), "held: a script's SetStage of a held stage is refused");
    assert!(m.held_asked == vec![(Q, 210)] && !m.quests.get(&Q).is_some_and(|q| q.done.contains(&210)), "held: the ask is noted and the stage is not done");
    assert!(m.script_set_stage(&mut vm, Q, 195) && m.quests[&Q].done.contains(&195), "held: any other stage is the script's to set");
    assert!(m.set_stage(&mut vm, Q, 220) && m.quests[&Q].done.contains(&220), "held: the party's pick is set by the authority");
    m.held_asked.clear();
    assert!(!m.script_set_stage(&mut vm, Q, 220) && m.held_asked.is_empty(), "held: a done stage asks nothing again");
    assert!(!m.script_set_stage(&mut vm, Q, 210) && m.held_asked == vec![(Q, 210)] && !m.quests[&Q].done.contains(&210), "held: the other option stays the caller's to refuse");
}

/// MQ101 140 fades every player to black over 3 s and holds it (VR's FadeOutGameRemain); 150's PlayerDelayedMoveTo moves them off
/// the chopping block. On the server 140, 150 and 160 run in one burst (scene 000AA7DF's phase 9 waits for Alduin's package, which
/// the server does not run), and a game whose move's load ended inside the fade stayed black and frozen (batch-1122-1002: all
/// three players stood at the block for 10 min). The move waits until the fade is fully black, and the script then goes on.
#[test]
fn a_player_move_waits_for_the_fade_to_black_a_script_started() {
    let files: Files = Default::default();
    let mut w = PexWriter::default();
    let mut add = |s: &Script| {
        let bytes = w.write(s);
        files.borrow_mut().insert(lower(&s.name), bytes);
    };
    let g = |name: &str| native_fn(name, "none", &[], true);
    add(&base("Form", "", vec![]));
    add(&base("Quest", "Form", vec![]));
    add(&base("Game", "", vec![g("FadeOutGameRemain"), g("FadeOutGame"), g("PlayerDelayedMoveTo"), g("EnablePlayerControls")]));
    let mut q = Script { name: "TestFadeScript".into(), parent: "Quest".into(), ..Default::default() };
    let call = |m: &str, args: Vec<pex::Arg>| {
        let mut a = vec![id("game"), id(m), id("::nonevar")];
        a.extend(args);
        ins(Op::CallStatic, a)
    };
    let frag = |name: &str, code: Vec<pex::Instruction>| Function { name: name.into(), return_type: "None".into(), code, ..Default::default() };
    put(&mut q, "", frag("Fragment_140", vec![call("FadeOutGameRemain", vec![b(true), b(true), f(0.0), f(3.0)])]));
    put(&mut q, "", frag("Fragment_150", vec![call("PlayerDelayedMoveTo", vec![n()]), call("EnablePlayerControls", vec![])]));
    put(&mut q, "", frag("Fragment_FadeIn", vec![call("FadeOutGame", vec![b(false), b(true), f(1.0), f(1.0)])]));
    add(&q);
    let mut m = Model::default();
    let mut vm = Vm::new(loader(&files));
    m.bind_natives(&mut vm);
    let natives = |m: &Model| m.commands.iter().map(|c| c.native.clone()).collect::<Vec<_>>();
    let quest = Handle::form(0x0003_372B);
    vm.tick(&mut m, 10.0);
    assert!(vm.call(&mut m, quest, "TestFadeScript", "Fragment_150", vec![]));
    assert_eq!(natives(&m), ["Game.PlayerDelayedMoveTo", "Game.EnablePlayerControls"], "no fade going: the move is at once");
    m.commands.clear();

    // the burst: 140's fade, then 150's move in the same tick
    assert!(vm.call(&mut m, quest, "TestFadeScript", "Fragment_140", vec![]));
    assert!(vm.call(&mut m, quest, "TestFadeScript", "Fragment_150", vec![]));
    assert_eq!(natives(&m), ["Game.FadeOutGameRemain"], "the move waits while the screen is still fading out");
    vm.tick(&mut m, 12.0);
    assert_eq!(natives(&m).len(), 1, "2 s into a 3 s fade: still waiting");
    vm.tick(&mut m, 13.05);
    assert_eq!(natives(&m), ["Game.FadeOutGameRemain", "Game.PlayerDelayedMoveTo", "Game.EnablePlayerControls"], "fully black: the move goes, once, and the script goes on");
    assert!(vm.idle(), "the fragment finished");
    m.commands.clear();

    // a fade in clears it: a later move is at once
    assert!(vm.call(&mut m, quest, "TestFadeScript", "Fragment_140", vec![]));
    assert!(vm.call(&mut m, quest, "TestFadeScript", "Fragment_FadeIn", vec![]));
    assert!(vm.call(&mut m, quest, "TestFadeScript", "Fragment_150", vec![]));
    assert_eq!(
        natives(&m),
        ["Game.FadeOutGameRemain", "Game.FadeOutGame", "Game.PlayerDelayedMoveTo", "Game.EnablePlayerControls"],
        "faded back in: nothing to wait for"
    );
    m.commands.clear();

    // a fade that asks for minutes (or never ends) holds the move at most FADE_HOLD_MAX, never for good
    let mut q2 = Script { name: "TestLongFadeScript".into(), parent: "Quest".into(), ..Default::default() };
    put(&mut q2, "", frag("Fragment_Long", vec![call("FadeOutGameRemain", vec![b(true), b(true), f(0.0), f(600.0)])]));
    put(&mut q2, "", frag("Fragment_Move", vec![call("PlayerDelayedMoveTo", vec![n()])]));
    add(&q2);
    let mut m = Model::default();
    let mut vm = Vm::new(loader(&files));
    m.bind_natives(&mut vm);
    vm.tick(&mut m, 100.0);
    assert!(vm.call(&mut m, quest, "TestLongFadeScript", "Fragment_Long", vec![]));
    assert!(vm.call(&mut m, quest, "TestLongFadeScript", "Fragment_Move", vec![]));
    vm.tick(&mut m, 100.0 + crate::natives::FADE_HOLD_MAX - 0.5);
    assert_eq!(natives(&m), ["Game.FadeOutGameRemain"], "inside the cap: still waiting");
    vm.tick(&mut m, 100.0 + crate::natives::FADE_HOLD_MAX + 0.05);
    assert_eq!(natives(&m), ["Game.FadeOutGameRemain", "Game.PlayerDelayedMoveTo"], "the cap: the move goes though the fade asked for 600 s");
}

#[test]
fn stall_mq203_40_esbern_seated_at_the_table_puts_the_book_down_and_sets_48() {
    // MQ203 40 (Fragment_52) registers MQ203QuestScript for Esbern's (alias Esbern) "AnimObjectUnequip"; MQ203RiverwoodScene phase 14
    // ("Carries book to table, puts it down") seats him on 00036366 (MQ203EsbernToTable); OnAnimationEvent sets 48. Esbern is a puppet
    // in every game: the mq-run rehearsal named 48 a stage with no server setter (round 50). host.rs `seated` is the stand-in.
    const MQ203: u32 = 0x36192;
    let Some((mut m, mut vm)) = catalog_at(MQ203, &[10, 40]) else { return };
    let watch = m.anim_watches.iter().find(|w| w.event.eq_ignore_ascii_case("AnimObjectUnequip")).map(|w| w.source);
    let Some(esbern) = watch else { panic!("40 registers an AnimObjectUnequip watch: {:?}", m.anim_watches.iter().map(|w| &w.event).collect::<Vec<_>>()) };
    assert_eq!(super::host::seated(&mut m, &mut vm, 0x13485), 0, "another actor seated: nothing");
    assert_ne!(stage_of(&m, MQ203), 48);
    assert_eq!(super::host::seated(&mut m, &mut vm, esbern), 1, "Esbern seated: one AnimObjectUnequip");
    vm.tick(&mut m, 2.0);
    assert_eq!(stage_of(&m, MQ203), 48, "his book put down sets MQ203 48");
    assert_eq!(super::host::seated(&mut m, &mut vm, esbern), 0, "once: the script unregistered");
}

#[test]
fn stall_mq101_85_the_servers_decapitate_reaches_the_quests_watch_once() {
    // mq-run round 52 (c32594f3 leg 0): MQ101Scene4 phase 41 "Wait for 1st prisoner to die" held for ten minutes; the engine's paired
    // idle on the headsman's block (ExecutionerChoppingBlock) is what kills him, and no game played it. The server's stand-in
    // (execution.rs) sends "Decapitate" from the prisoner (alias StormcloakPrisoner01) before it ledgers his death: the watch MQ101
    // registers hears it once.
    const MQ101: u32 = 0x3372B;
    let Some((mut m, mut vm)) = catalog_at(MQ101, &[10, 80, 82, 85]) else { return };
    let Some(prisoner) = m.anim_watches.iter().find(|w| w.event.eq_ignore_ascii_case("Decapitate")).map(|w| w.source) else {
        panic!("85 registers the prisoner's Decapitate: {:?}", m.anim_watches.iter().map(|w| &w.event).collect::<Vec<_>>())
    };
    assert_eq!(prisoner, 0x654ED, "the Stormcloak Soldier, the first prisoner");
    assert_eq!(super::host::anim_event(&mut m, &mut vm, 0x654F7, "Decapitate"), 0, "the headsman's: nobody watches it");
    assert_eq!(super::host::anim_event(&mut m, &mut vm, prisoner, "Decapitate"), 1);
    vm.tick(&mut m, 3.0);
    assert_eq!(super::host::anim_event(&mut m, &mut vm, prisoner, "Decapitate"), 0, "once: the script unregistered");
}

#[test]
fn stall_mq101_42_the_drivers_exit_idle_ends_and_sets_45() {
    // MQ101 42's fragment (Fragment_199) runs MQ101QuestScript.ExitCart(Alias_ImperialSoldier02 = alias 17, seat 5): it registers the
    // alias for "ExitCartEnd" on the driver and plays IdleCartDriverExit (0007592F, clip 5.67 s). The alias's MQ101CartRiderScript
    // OnAnimationEvent counts the exit and sets 45 (stageOnExit), which scene 0004679B phase 9 waits for (GetStageDone MQ101 45).
    // batch-1122-1958: the riders are puppets in every game, no game sent the event, the scene held at phase 9 for 13 min.
    const MQ101: u32 = 0x3372B;
    let Some((mut m, mut vm)) = catalog_at(MQ101, &[10, 42]) else { return };
    if sk_sim::idles::Idles::installed().idles.get(&0x7592F).and_then(|i| i.clip_secs).is_none() {
        return; // (no idles.txt on this machine)
    }
    let driver = m.fill_pub(MQ101, 17);
    assert_ne!(driver, 0, "alias 17 has the driver");
    assert!(m.anim_watches.iter().any(|w| w.source == driver && w.event == "ExitCartEnd"), "42 registers the driver's ExitCartEnd");
    assert!(m.idle_ends.iter().any(|e| e.actor == driver && e.idle == 0x7592F), "42 plays the driver's exit idle");
    vm.tick(&mut m, 3.0);
    assert_eq!(super::host::anim_tick(&mut m, &mut vm), 0, "not before the clip ends");
    assert_ne!(stage_of(&m, MQ101), 45);
    vm.tick(&mut m, 7.0);
    assert_eq!(super::host::anim_tick(&mut m, &mut vm), 1, "the clip ended: one ExitCartEnd");
    vm.tick(&mut m, 7.5);
    assert_eq!(stage_of(&m, MQ101), 45, "the driver's exit sets MQ101 45");
    vm.tick(&mut m, 20.0);
    assert_eq!(super::host::anim_tick(&mut m, &mut vm), 0, "once: the script unregistered");
}

#[test]
fn stall_mq101_50_the_prisoners_exit_idles_end_and_set_52() {
    // mq-run round 48: MQ101 52's setter (it was "none mined") is MQ101QuestScript.IncrementExitCartCount(52), called by
    // MQ101CartRiderScript's OnAnimationEvent("ExitCartEnd") on aliases 42 (StormcloakPrisoner02, seat 2: IdleCartPassengerBExit
    // 0007592C, 11 s) and 44 (StormcloakPrisoner04, seat 1: IdleCartPassengerAExit 0001C0BF, 8.5 s), both registered and played by
    // stage 50's fragment (Fragment_179, ExitCart). 3edfec40 leg 0: 52 first reached by the host's report.
    const MQ101: u32 = 0x3372B;
    let Some((mut m, mut vm)) = catalog_at(MQ101, &[10, 50]) else { return };
    let done52 = |m: &Model| m.quests.get(&MQ101).is_some_and(|q| q.done.contains(&52));
    if sk_sim::idles::Idles::installed().idles.get(&0x7592C).and_then(|i| i.clip_secs).is_none() {
        return; // (no idles.txt on this machine)
    }
    let (p2, p4) = (m.fill_pub(MQ101, 42), m.fill_pub(MQ101, 44));
    assert!(p2 != 0 && p4 != 0, "aliases 42 and 44 filled: {p2:08X} {p4:08X}");
    for p in [p2, p4] {
        assert!(m.anim_watches.iter().any(|w| w.source == p && w.event == "ExitCartEnd"), "50 registers {p:08X}'s ExitCartEnd");
        assert!(m.idle_ends.iter().any(|e| e.actor == p), "50 plays {p:08X}'s exit idle: {:08X?}", m.idle_ends.iter().map(|e| (e.actor, e.idle)).collect::<Vec<_>>());
    }
    let mut sent = 0;
    for t in 1..=30 {
        vm.tick(&mut m, t as f64);
        sent += super::host::anim_tick(&mut m, &mut vm);
        vm.tick(&mut m, t as f64 + 0.5);
        if t == 9 {
            assert!(!done52(&m), "one exit is not both");
        }
    }
    assert!(sent >= 4, "four exits ended: {sent}");
    assert!(done52(&m), "both stage-52 riders out: MQ101 52 on the server ({:?})",
        m.events.iter().filter(|e| e.contains("anim") || e.contains("SetStage") || e.contains("rror")).collect::<Vec<_>>());
}

#[test]
fn a_location_change_is_the_story_managers_cloc_event() {
    // mq-run round 20: the server sent a player's location change only as OnLocationChange; the engine also sends the Story
    // Manager's Change Location event, which starts quests (batch-1123-0009 leg 1: Favor013, Favor017, Favor110, Favor204 at Whiterun,
    // batch-1122-2335 leg 4: MS08ArgueQuest, all first set by a game's report). Now its CLOC too (host.rs location_change).
    // Not yet: MS08ArgueQuest itself (node 00055BFF under 00090028) does not start here (inferred: a node condition or the branch's
    // pick differs; open).
    let Some((mut m, mut vm)) = catalog_at(0x0002_610C, &[10, 40]) else { return };
    let favors = |m: &Model| m.events.iter().any(|e| e.starts_with("storyevent CLOC 00018A56") && e.contains("Favor013"));
    super::host::location_change(&mut m, &mut vm, 0, 0x0001_7E64);
    assert!(!favors(&m), "another location starts nothing of Whiterun's");
    super::host::location_change(&mut m, &mut vm, 0x0001_7E64, 0x0001_8A56);
    vm.tick(&mut m, 3.0);
    assert!(favors(&m), "entering Whiterun (00018A56) is a CLOC that starts its favours: {:?}", m.events.iter().filter(|e| e.contains("storyevent")).collect::<Vec<_>>());
    let n = m.events.len();
    super::host::location_change(&mut m, &mut vm, 0x0001_8A56, 0x0001_8A56);
    assert!(!m.events[n..].iter().any(|e| e.starts_with("storyevent CLOC")), "no change, no event");
}

#[test]
fn stall_leg1_a_favour_left_unaccepted_times_out_on_the_servers_game_clock_and_sets_200() {
    // mq-run round 25 (batch-1123-2018 leg 1): Favor013, Favor017, Favor110 and Favor204 200 were first set by a game's report. The
    // favours start on the server (CLOC into Whiterun, round 20); 0's fragment runs FavorChangeLocationQuestScript.FavorStartUp
    // (RegisterForUpdateGameTime 0.2 game hours); OnUpdateGameTime counts the game hours the player is not IsInLocation(the favour's
    // location) down from pFavorTimeLeft and sets 200 at 0. The server's copy never got there.
    use super::vm::GameClock;
    let Some((mut m, mut vm)) = catalog_at(0x0002_610C, &[10, 40]) else { return };
    const FAVOR013: u32 = 0x000C_A209;
    m.startup_stage.insert(FAVOR013, 0); // (startup.txt, the gym's story-data: `Q 000CA209 / U 0`; the Mac's catalogue predates its U lines)
    let step = |m: &mut Model, vm: &mut Vm, days: f64, at: f64| {
        vm.set_game_clock(GameClock { days, at, scale: 20.0 });
        vm.tick(m, at);
        m.tick(vm, at);
    };
    step(&mut m, &mut vm, 10.0, 0.0);
    super::host::location_change(&mut m, &mut vm, 0x0001_7E64, 0x0001_8A56);
    step(&mut m, &mut vm, 10.0, 1.0);
    assert_eq!(stage_of(&m, FAVOR013), 0, "entering Whiterun starts Favor013 at 0");
    assert!(m.timers.iter().any(|t| t.game && t.h.form == FAVOR013), "0's fragment registered its game-time update: {:?} {:?}", m.events.iter().filter(|e| e.contains("Favor013") || e.contains("rror")).collect::<Vec<_>>(), vm.stats.unbound_by_name.iter().filter(|(k, _)| k.contains("Favor") || k.contains("GameTime")).collect::<Vec<_>>());
    // four game hours in Whiterun: the favour waits
    for i in 1..=40 {
        step(&mut m, &mut vm, 10.0 + i as f64 * 0.1 / 24.0, 1.0 + i as f64 * 6.0);
    }
    assert_eq!(stage_of(&m, FAVOR013), 0, "in its location the favour does not time out: {:?}", m.events.iter().filter(|e| e.contains("Favor013") || e.contains("rror")).collect::<Vec<_>>());
    // the party leaves Whiterun for the wilds and up to three game days pass
    super::host::location_change(&mut m, &mut vm, 0x0001_8A56, 0);
    for i in 1..=400 {
        step(&mut m, &mut vm, 10.2 + i as f64 * 0.2 / 24.0, 300.0 + i as f64 * 20.0);
        if stage_of(&m, FAVOR013) == 200 {
            break;
        }
    }
    let unbound: Vec<_> = vm.stats.unbound_by_name.iter().filter(|(k, _)| k.contains("Location")).collect();
    assert_eq!(stage_of(&m, FAVOR013), 200, "away from its location the favour times out: 200 (unbound: {unbound:?})");
}

#[test]
fn mq303_the_portal_closes_on_the_seals_done_so_240_opens_it_and_takes_the_staff() {
    // mq-run round 132: MQ303 200's Fragment_18 closes the Skuldafn portal (FXSkuldafnPortal 00027ACC, OpenPortal(priest, false,
    // false)): it disables the slot's staff, registers for the Seal 000E6C66's "Done" and stays "busy". OnAnimationEvent("Done") ->
    // ClosePortal (MyDoor 000E2D48 off, Utility.Wait 3.3) -> "waiting". 240's Fragment_20 OpenPortal(player, true, false) polls
    // "busy" each second; once open, it takes the staff 0004DE5B from the player (RemoveItem) and enables MyDoor. Before: no "Done"
    // on the server, "busy" for good, and 240 did nothing there.
    const MQ303: u32 = 0x46EF0;
    const SEAL: u32 = 0xE6C66;
    const DOOR: u32 = 0xE2D48;
    let Some((mut m, mut vm)) = catalog_at(MQ303, &[5, 10, 200]) else { return };
    assert!(m.anim_watches.iter().any(|w| w.source == SEAL && w.event.eq_ignore_ascii_case("done")), "200 registers the Seal's Done");
    assert!(m.idle_ends.iter().any(|e| e.actor == SEAL && e.idle == 0), "the Seal's graph is due to finish");
    let natives = |m: &Model| m.commands.iter().map(|c| format!("{} {:08X}", c.native, c.target)).collect::<Vec<_>>();
    let mut sent = 0;
    for t in 2..=8 {
        vm.tick(&mut m, t as f64);
        sent += super::host::anim_tick(&mut m, &mut vm);
    }
    assert_eq!(sent, 1, "one Done");
    assert!(m.commands.iter().any(|c| c.native.eq_ignore_ascii_case("ObjectReference.Disable") && c.target == DOOR), "ClosePortal disables MyDoor: {:?}", natives(&m));
    assert!(!m.is_enabled(DOOR), "the door is off once closed");
    m.commands.clear();
    m.set_stage(&mut vm, MQ303, 240);
    for t in 9..=14 {
        vm.tick(&mut m, t as f64);
        super::host::anim_tick(&mut m, &mut vm);
    }
    assert!(m.commands.iter().any(|c| c.native.eq_ignore_ascii_case("ObjectReference.RemoveItem") && c.target == super::model::PLAYER_REF), "240 takes the staff from the player: {:?}", natives(&m));
    assert!(m.is_enabled(DOOR), "240 opens the portal: MyDoor on");
}

/// mq-run round 157 (leg 09, MQ203 260): Esbern's walk from the Sleeping Giant to Karthspire was cut by a scene; a walk through load
/// doors cut short left him where it started (the inn), and every later scene Travel was timed from there. With
/// `Model::partway_doors` (SK_PARTWAY_DOORS, default on) he is as far along the route through the doors as the walk had got.
#[test]
fn round157_a_walk_through_a_door_cut_short_leaves_the_actor_along_its_route() {
    use super::model::CellData;
    const INN: u32 = 0x100;
    const TAMRIEL: u32 = 0x3C;
    const ESBERN: u32 = 0x19DFD;
    let setup = |on: bool| {
        let mut m = Model::default();
        m.partway_doors = on;
        Rc::make_mut(&mut m.world.cells).insert(INN, CellData { interior: true, ..Default::default() });
        Rc::make_mut(&mut m.world.cells).insert(0x200, CellData { world: TAMRIEL, grid: Some((0, 0)), ..Default::default() });
        Rc::make_mut(&mut m.world.cells).insert(0x201, CellData { world: TAMRIEL, grid: Some((1, 0)), ..Default::default() });
        // the inn's door at (0, 0, 0) puts the walker outside at (100, 0, 0)
        m.doors = Rc::new(vec![(INN, [0.0, 0.0, 0.0], TAMRIEL, [100.0, 0.0, 0.0])]);
        assert!(m.place_in(ESBERN, INN, [-1000.0, 0.0, 0.0]));
        m
    };
    let (from, to) = ((INN, [-1000.0, 0.0, 0.0]), (TAMRIEL, [10100.0, 0.0, 0.0]));
    let mut m = setup(true);
    assert_eq!(m.walk_length(from, to), Some(11000.0), "1000 to the door, 10000 outside");
    // half its time: 5500 of 11000, 4500 past the door outside
    assert_eq!(m.partway_to(ESBERN, from, to, 0.5), Some([4600.0, 0.0, 0.0]));
    assert_eq!(m.ref_place(ESBERN), Some((TAMRIEL, [4600.0, 0.0, 0.0])), "outside, along the road");
    // a twentieth: still in the inn, on the way to its door
    let mut m = setup(true);
    m.partway_to(ESBERN, from, to, 0.05);
    assert_eq!(m.ref_place(ESBERN), Some((INN, [-450.0, 0.0, 0.0])));
    // past the known grid: the worldspace's nearest known cell holds it, at the route's position
    let mut m = setup(true);
    m.partway_to(ESBERN, from, to, 1.0);
    assert_eq!(m.ref_place(ESBERN), Some((TAMRIEL, [10100.0, 0.0, 0.0])));
    // SK_PARTWAY_DOORS=0: as before, left where it started
    let mut m = setup(false);
    assert_eq!(m.partway_to(ESBERN, from, to, 0.5), None);
    assert_eq!(m.ref_place(ESBERN), Some((INN, [-1000.0, 0.0, 0.0])));
}

/// mq-run round 168: a cell load finds its scripted references by an index (host.rs `ScriptedIndex`), not by placing every scripted
/// reference in the world. The same references, in the same (ascending) order, as the full scan, whatever changed between loads: a
/// MoveTo (`place_in`), a move the server knows only the position of (`ref_pos`), a placed reference's new position, a cell turned
/// interior, a new `cell_scripted`, a model cloned and then changed (the original keeps its own answers), the world's refs replaced.
#[test]
fn round168_a_cell_load_reaches_the_full_scans_references_in_order_after_every_change() {
    use super::host::{cell_load_refs, scripted_inside_scan};
    use super::model::{CellData, Ref};
    use std::collections::BTreeMap;
    const INN: u32 = 0x100;
    const TAMRIEL: u32 = 0x3C;
    let mut m = Model::default();
    Rc::make_mut(&mut m.world.cells).insert(INN, CellData { interior: true, ..Default::default() });
    Rc::make_mut(&mut m.world.cells).insert(0x200, CellData { world: TAMRIEL, grid: Some((0, 0)), ..Default::default() });
    Rc::make_mut(&mut m.world.cells).insert(0x201, CellData { world: TAMRIEL, grid: Some((1, 0)), ..Default::default() });
    let refs = Rc::make_mut(&mut m.world.refs);
    refs.insert(0xA03, Ref { cell: 0x200, pos: [100.0, 100.0, 0.0], ..Default::default() });
    // (placed in cell 0x200 but at grid square (1, 0): the square is the position's, as `ref_place` has it)
    refs.insert(0xA01, Ref { cell: 0x200, pos: [5000.0, 0.0, 0.0], ..Default::default() });
    refs.insert(0xA02, Ref { cell: INN, pos: [0.0, 0.0, 0.0], ..Default::default() });
    refs.insert(0xA04, Ref { cell: 0x201, pos: [4500.0, 10.0, 0.0], ..Default::default() });
    m.world.cell_scripted = Rc::new(BTreeMap::from([(0x200, vec![0xA01, 0xA03]), (0x201, vec![0xA04]), (INN, vec![0xA02])]));
    let check = |m: &mut Model, space: u32, grid: Option<(i32, i32)>, want: &[u32]| {
        let scan: Vec<u32> = scripted_inside_scan(m, space, grid).into_iter().collect();
        let got = cell_load_refs(m, space, grid);
        assert_eq!(got, scan, "{space:X} {grid:?}: the index's references are the full scan's");
        assert_eq!(got, want, "{space:X} {grid:?}");
    };
    check(&mut m, TAMRIEL, Some((0, 0)), &[0xA03]);
    check(&mut m, TAMRIEL, Some((1, 0)), &[0xA01, 0xA04]);
    check(&mut m, INN, None, &[0xA02]);
    // a MoveTo out of the inn
    assert!(m.place_in(0xA02, TAMRIEL, [200.0, 0.0, 0.0]));
    check(&mut m, TAMRIEL, Some((0, 0)), &[0xA02, 0xA03]);
    check(&mut m, INN, None, &[]);
    // a position the server moved it to, its cell the placed one
    m.ref_pos.insert(0xA01, [100.0, 200.0, 0.0]);
    check(&mut m, TAMRIEL, Some((0, 0)), &[0xA01, 0xA02, 0xA03]);
    check(&mut m, TAMRIEL, Some((1, 0)), &[0xA04]);
    // a placed reference's new position (the world's refs changed in place)
    Rc::make_mut(&mut m.world.refs).get_mut(&0xA03).unwrap().pos = [9000.0, 0.0, 0.0];
    check(&mut m, TAMRIEL, Some((0, 0)), &[0xA01, 0xA02]);
    check(&mut m, TAMRIEL, Some((2, 0)), &[0xA03]);
    // a cell turned interior: its references are in it, not in the worldspace
    Rc::make_mut(&mut m.world.cells).insert(0x201, CellData { interior: true, ..Default::default() });
    check(&mut m, TAMRIEL, Some((1, 0)), &[]);
    check(&mut m, 0x201, None, &[0xA04]);
    // a model cloned (the gym's runs from one loaded world), then the clone's world changed: each answers for its own world
    let mut c = m.clone();
    Rc::make_mut(&mut c.world.refs).insert(0xA05, Ref { cell: INN, pos: [0.0, 0.0, 0.0], ..Default::default() });
    let mut more = (*c.world.cell_scripted).clone();
    more.entry(INN).or_default().push(0xA05);
    c.world.cell_scripted = Rc::new(more);
    check(&mut c, INN, None, &[0xA05]);
    check(&mut m, INN, None, &[]);
    // the world's refs replaced whole
    c.world.refs = Rc::new(BTreeMap::from([(0xA04, Ref { cell: INN, pos: [0.0, 0.0, 0.0], ..Default::default() })]));
    check(&mut c, INN, None, &[0xA04]);
    check(&mut c, 0x201, None, &[]);
}

/// mq-run round 171: GetDeadCount's kept counts are the walk over the references' states, also after the model changes through
/// the environment (a kill and a revive in a fragment run by `with_model`, an alias fill), and for a base with none dead.
#[test]
fn round171_get_dead_count_kept_by_the_environment_is_the_walk_after_every_change() {
    use sk_sim::ai::conditions::CondEnv;
    let mut m = Model::default();
    let refs = Rc::make_mut(&mut m.world.refs);
    for (r, base) in [(0xA01, 0xB1), (0xA02, 0xB1), (0xA03, 0xB2), (0xA04, 0xB1)] {
        refs.insert(r, super::model::Ref { base, ..Default::default() });
    }
    m.refs.entry(0xA01).or_default().dead = true;
    m.refs.entry(0xA03).or_default().dead = true;
    let walk = |m: &Model, base: u32| m.refs.iter().filter(|(&r, st)| st.dead && m.base_of(r) == base).count() as i32;
    let env = super::model::ModelEnv::new(&mut m);
    let check = |env: &super::model::ModelEnv, want: [i32; 3]| {
        let got = [env.dead_count(0xB1), env.dead_count(0xB2), env.dead_count(0xB3)];
        assert_eq!(got, want);
    };
    check(&env, [1, 1, 0]);
    env.with_model(|m| m.refs.entry(0xA02).or_default().dead = true);
    check(&env, [2, 1, 0]);
    env.with_model(|m| m.refs.entry(0xA03).or_default().dead = false);
    check(&env, [2, 0, 0]);
    // asked twice with nothing between: the same
    assert_eq!(env.dead_count(0xB1), 2);
    env.alias_ref(0x5555, 0);
    env.with_model(|m| m.refs.entry(0xA04).or_default().dead = true);
    check(&env, [3, 0, 0]);
    drop(env);
    // the hand counts above are the old walk's
    assert_eq!([walk(&m, 0xB1), walk(&m, 0xB2), walk(&m, 0xB3)], [3, 0, 0]);
}

#[test]
fn an_item_alias_created_in_a_location_ref_types_actor_is_made_at_the_start_in_that_actors_inventory() {
    // mq-run round 173, MQ103's shape: alias 1 the barrow (LL), alias 2 "the barrow's boss" (RR: the actor in it with location ref
    // type F00D), alias 18 the Dragonstone created In alias 2's inventory (ALCA flag 0x8000: `N .. in`), with a script of its own
    // (defaultSetStageAliasScript OnContainerChanged) that no script asks for: the engine makes it at the quest's start.
    let world = temp_file(
        "r173_world.txt",
        "T 00000100 LCTN\nT 00000101 LCTN\nL 00000101 00000100\nC 00000300 00000101 00000000 1\nC 00000301 00000000 00000000 1\n\
         T 00000700 NPC_\nT 00000510 MISC\n\
         T 0000040F ACHR\nR 0000040F 00000700 00000301 10 10 0 0 0 0\nRT 0000040F 0000F00D\n\
         T 00000410 ACHR\nR 00000410 00000700 00000300 10 10 0 0 0 0\nRT 00000410 0000F00D\n",
    );
    let binds = temp_file(
        "r173_binds.txt",
        "Q 00009000 QT\nLL 1 00000100\nLK 1\nRR 2 1 0000F00D\nN 18 00000510 2 in\nA 18 defaultSetStageAliasScript\nN 19 00000510 2\nA 19 defaultSetStageAliasScript\n",
    );
    let mut m = Model::default();
    m.load_world(&world).unwrap();
    m.load_bindings(&binds).unwrap();
    let _ = std::fs::remove_file(&world);
    let _ = std::fs::remove_file(&binds);
    assert!(m.bindings[&0x9000].create_in.contains(&18) && !m.bindings[&0x9000].create_in.contains(&19), "`in` loads (ALCA's In flag)");
    m.quests.entry(0x9000).or_default().running = true;
    assert_eq!(m.fill_created_items(), 2, "both scripted created items are made at the start, unasked");
    let fills = m.quests[&0x9000].fills.clone();
    let (stone, other) = (fills[&18], fills[&19]);
    assert!(stone != 0 && other != 0 && stone != other);
    assert_eq!(m.container_of(stone), Some(0x410), "made In the boss's inventory: the actor of that ref type in the alias's location (not 40F, outside it)");
    assert_eq!(m.quests[&0x9000].fills.get(&2).copied(), Some(0x410), "alias 2 by its location ref type");
    assert_eq!(m.container_of(other), None, "an item made At a reference has no container");
    assert_eq!(m.fill_created_items(), 0, "once each");
    // (round 176) a script's AddItem of the reference moves it (MQ303 200's Fragment_18: the staff made at a marker, AddItem'd to Nahkriin)
    m.refs.entry(0x40F).or_default().items.insert(other, 1);
    assert_eq!(m.container_of(other), Some(0x40F), "an item a script AddItem'd is in that inventory");
    m.refs.entry(0x40F).or_default().items.insert(stone, 1);
    m.refs.entry(0x410).or_default().items.insert(stone, 0);
    assert_eq!(m.container_of(stone), Some(0x40F), "and it left the one it was made In");
    // (r1039) the one walk for many items finds each its own holder: the lowest that has one, as asked alone; a base item is nobody's here
    m.refs.entry(0x410).or_default().items.insert(other, 2);
    m.refs.entry(0x40F).or_default().items.insert(0x510, 3);
    let held = m.created_holders();
    assert_eq!(held.into_iter().collect::<Vec<_>>(), {
        let mut v = vec![(stone, 0x40F), (other, 0x40F)];
        v.sort();
        v
    });
    for r in [stone, other] {
        let h = m.created_holders().get(&r).copied();
        assert_eq!(m.container_given(r, h), m.container_of(r));
    }
}

/// (mq-run round 176) A quest condition on where the player is -- MQ103 180's log entry, GetInCell BleakFallsBarrow02 (000371DD) on
/// the player, whose Fragment_87 enables the way out -- reads where the party is: the player has no placement, and before it read
/// only a placement's cell (always false). The player is the party: one member in the cell is enough, whichever moved last.
#[test]
fn a_quest_condition_on_the_players_cell_holds_when_a_party_member_is_in_it() {
    use super::model::{CellData, PLAYER_REF};
    const Q: u32 = 0x0000_0999;
    const BARROW: u32 = 0x0003_71DD;
    const TAMRIEL: u32 = 0x0000_003C;
    const OUTSIDE: u32 = 0x0000_9001;
    let mut m = Model::default();
    std::rc::Rc::make_mut(&mut m.world.cells).insert(BARROW, CellData { location: 0, world: 0, interior: true, grid: None, persistent: false });
    std::rc::Rc::make_mut(&mut m.world.cells).insert(OUTSIDE, CellData { location: 0, world: TAMRIEL, interior: false, grid: Some((2, -3)), persistent: false });
    let in_cell = |m: &mut Model, c: u32| m.evaluate(Q, &[cond(67, c, 0, 1.0)], PLAYER_REF);
    assert!(!in_cell(&mut m, BARROW), "nobody anywhere: not in the cell");
    m.party = vec![(BARROW, [0.0, 0.0, 0.0])];
    assert!(in_cell(&mut m, BARROW), "the party in the barrow: the player is in it");
    m.party.push((TAMRIEL, [2.5 * 4096.0, -2.5 * 4096.0, 0.0]));
    m.ref_cell.insert(PLAYER_REF, OUTSIDE); // (the last mover went outside: main.rs `player_place`)
    assert!(in_cell(&mut m, BARROW) && in_cell(&mut m, OUTSIDE), "one member in each: the player is in both");
    assert!(m.evaluate(Q, &[cond(310, TAMRIEL, 0, 1.0)], PLAYER_REF), "GetInWorldspace: the member outside is in Tamriel");
    m.party.truncate(1);
    m.ref_cell.clear();
    assert!(!in_cell(&mut m, OUTSIDE), "nobody outside: not in the exterior cell");
    m.ref_cell.insert(0x0000_0500, BARROW);
    assert!(m.evaluate(Q, &[cond(67, BARROW, 0, 1.0)], 0x0000_0500), "a reference the server moved: its cell is where it was moved");
}

#[test]
fn an_optional_alias_that_fails_to_fill_is_empty_not_a_stand_in() {
    // mq-run round 186: the engine fills an alias at the quest's start; one that finds nothing stops the start unless it is Optional
    // (FNAM 0x2) or No Fill Type (0x800), and then it is empty (None) and the scripts' own `if Alias.GetReference()` guards skip it.
    // DLC1VampireTurn's NewVampire1-5 (`AL n 2 none`) are filled only by script; a stand-in made CompleteChange's IsInLocation a
    // None call. The catalogue's `AL <alias> <flags> <fill type>` lines (quest_catalog.py) carry the flags; no line: a stand-in still.
    let binds = temp_file(
        "r186_binds.txt",
        "Q 00009100 QV\n\
         AL 0 2 none\n\
         AL 1 800 none\n\
         U 2 00000777\nAL 2 2 unique_actor\n\
         U 3 00000777\nAL 3 241 unique_actor\n\
         AL 4 2 near_alias\n\
         L 5 00000400\nAL 5 2 forced\n\
         C 7 71 0 0 0 1 00050920 00000000 0 0 -1\nAL 7 22 conditions\n\
         LA 8 6 0\nLK 8\nAL 8 2 from_alias\n",
    );
    let mut m = Model::default();
    m.load_bindings(&binds).unwrap();
    let _ = std::fs::remove_file(&binds);
    assert_eq!(m.bindings[&0x9100].alias_info.get(&0), Some(&(0x2, "none".to_string())), "AL loads: flags and fill type");
    m.empty_optional_aliases = true;
    let q = 0x9100;
    assert_eq!(m.fill_pub(q, 0), 0, "optional, no fill data (filled by script only): empty");
    assert_eq!(m.fill_pub(q, 1), 0, "No Fill Type: empty");
    assert_eq!(m.fill_pub(q, 2), 0, "optional unique actor with no placed actor: empty (the engine's optional-fail)");
    assert_eq!(m.empty_optional, 3);
    let stand_in = m.fill_pub(q, 3);
    assert!(stand_in != 0 && m.placeholder_refs.contains(&stand_in), "not optional: a stand-in (the engine would not start the quest)");
    assert!(m.fill_pub(q, 4) != 0, "a near-alias fill the server does not run yet keeps its stand-in");
    assert_eq!(m.fill_pub(q, 5), 0x400, "a forced ref fills as before");
    assert!(m.fill_pub(q, 6) != 0, "no AL line (an older catalogue): a stand-in as before");
    assert!(m.fill_pub(q, 7) != 0, "find-matching in the loaded area (0x20): the server cannot know the loaded area, a stand-in");
    assert!(m.fill_pub(q, 8) != 0, "a location from an alias holding a stand-in: not judged empty, a stand-in");
    assert_eq!(m.fill_pub(q, 0), 0, "asked again: still empty, not re-tried into a stand-in");
    // through bytecode: GetReference on the empty alias returns None
    let mut probe = Probe::new(&mut m);
    let v = probe.run(&mut m, "ReferenceAlias", "GetReference", Value::obj(Handle { form: q, alias: 0 }, "referencealias"), vec![]);
    assert!(v.is_none(), "GetReference on an empty optional alias is None");
    // a script's ForceRefTo fills it; Clear empties it again
    m.quests.get_mut(&q).unwrap().fills.insert(0, 0x410);
    assert_eq!(m.fill_pub(q, 0), 0x410, "ForceRefTo fills it");
    m.quests.get_mut(&q).unwrap().fills.remove(&0);
    assert_eq!(m.fill_pub(q, 0), 0, "cleared: empty again");
    // SK_ALIAS_EMPTY_OPTIONAL=0: the stand-in as before
    let mut off = Model::default();
    off.empty_optional_aliases = false;
    off.bindings = m.bindings.clone();
    assert!(off.fill_pub(q, 1) != 0 && off.empty_optional == 0, "switch off: a stand-in");
}

/// (mq-run round 302) `Model::restore_fragment_state` returns what the re-read did beyond the state it keeps (`FragmentReread`): MQ301
/// 120's Fragment_12 starts MQ301DragonAttackScene 00046EF5 two calls deep (StartDragonAttackScene -> AdvanceDragonAttackScene(1) ->
/// Scene.Start) and registers the quest for OnUpdate every 5 s. The model itself still keeps only the aliases and the variables (the old
/// behaviour, which `Story::restore` keeps with SK_RESTORE_FRAGMENT_RUNTIME=0 by discarding the returned scenes and registrations).
#[test]
fn a_restores_fragment_reread_returns_its_nested_scene_start_and_its_update_registration() {
    const MQ301: u32 = 0x0004_4C56;
    const TRAP_SCENE: u32 = 0x0004_6EF5;
    let dir = match std::env::var("HOME") {
        Ok(h) => std::path::Path::new(&h).join(".cache/sk-allq/catalog"),
        Err(_) => return,
    };
    if !dir.join("bindings.txt").exists() {
        return;
    }
    let (mut m, mut vm) = super::runtime::load(&dir).expect("the catalog loads");
    m.run_fragments = false;
    m.start(&mut vm, MQ301);
    for s in [10, 15, 18, 20, 21, 22, 25, 27, 30, 40, 50, 70, 120] {
        m.set_stage(&mut vm, MQ301, s);
    }
    m.run_fragments = true;
    m.commands.clear();
    let had = m.timers.len();
    let r = m.restore_fragment_state(&mut vm, &[(MQ301, 120)]);
    assert!(r.lines.iter().any(|l| l.contains("Fragment_12 re-read")), "120's fragment re-read: {:?}", r.lines);
    assert!(r.scenes.iter().any(|&(s, q, st, start)| s == TRAP_SCENE && q == MQ301 && st == 120 && start), "the nested scene start returned: {:?}", r.scenes);
    assert!(
        r.timers.iter().any(|t| t.h.form == MQ301 && t.event.eq_ignore_ascii_case("OnUpdate") && (t.interval - 5.0).abs() < 1e-3),
        "120's RegisterForUpdate(5) returned: {:?}",
        r.timers
    );
    assert_eq!(m.timers.len(), had, "the model keeps no registration itself (the caller decides)");
    assert!(m.commands.is_empty(), "the re-read's commands are discarded");
    assert_eq!(vm.quest_vars(MQ301).iter().find(|(n, _)| n.to_ascii_lowercase().contains("dragonattackstage")).map(|v| v.1), Some(1.0), "the variable kept: DAS 1");
}

/// (round 459) Every writer of what main.rs's `tick_fights` reads from the story (the references' factions and actor values, the
/// faction reactions) renews `Model::live_gen`: the server rebuilds its live map only on a new stamp, so a writer that kept the old one
/// would leave the fights on stale factions (with SK_PASS_VERIFY=1 the server panics instead: fights.rs `story_live_at`).
#[test]
fn round459_every_live_writer_renews_live_gen() {
    let files: Files = Default::default();
    let mut vm = Vm::new(loader(&files));
    let mut m = Model::default();
    m.bind_natives(&mut vm);
    let actor = Value::obj(Handle::form(0x14000), "Actor");
    let fac = Value::obj(Handle::form(0x5000), "Faction");
    let other = Value::obj(Handle::form(0x5001), "Faction");
    let aggression = || vec![Value::str("Aggression"), Value::float(1.0)];
    let mut calls: Vec<(&str, Value, Vec<Value>)> = vec![
        ("Actor.AddToFaction", actor.clone(), vec![fac.clone()]),
        ("Actor.RemoveFromFaction", actor.clone(), vec![fac.clone()]),
        ("Actor.SetFactionRank", actor.clone(), vec![fac.clone(), Value::int(2)]),
        ("Actor.ModFactionRank", actor.clone(), vec![fac.clone(), Value::int(1)]),
        ("Faction.SetEnemy", fac.clone(), vec![other.clone()]),
        ("Faction.SetAlly", fac.clone(), vec![other.clone()]),
        ("ObjectReference.Delete", actor.clone(), vec![]),
    ];
    for n in ["SetAV", "SetActorValue", "ForceAV", "ForceActorValue", "ModAV", "ModActorValue", "RestoreAV", "RestoreActorValue", "DamageAV", "DamageActorValue"] {
        calls.push((Box::leak(format!("Actor.{n}").into_boxed_str()), actor.clone(), aggression()));
    }
    for (key, self_, args) in calls {
        let before = m.live_gen();
        let f = m.natives.get(&lower(key)).unwrap_or_else(|| panic!("{key} is bound")).clone();
        let (cls, method) = key.split_once('.').expect("Class.Method");
        f(&mut m, &mut vm, &mut NativeCall { cls: cls.into(), method: method.into(), self_, args });
        assert_ne!(m.live_gen(), before, "{key} renews live_gen");
    }
    assert_ne!(Model::default().live_gen(), Model::default().live_gen(), "two models never share a stamp");
}

/// (round 459) host.rs `alias_index` (one walk for every reference, which `cell_load_except` uses) gives each reference exactly
/// `alias_handles`' list, in its order: fills, forced references not filled, unique actors neither; running quests only.
#[test]
fn round459_alias_index_is_alias_handles() {
    let mut m = Model::default();
    for (q, running) in [(0x100u32, true), (0x200, true), (0x300, false)] {
        let qs = m.quests.entry(q).or_default();
        qs.running = running;
        qs.fills.insert(0, 0xA1);
        qs.fills.insert(3, 0xA2);
        let b = m.bindings.entry(q).or_default();
        b.forced_refs.insert(3, 0xA3); // (filled: the fill wins)
        b.forced_refs.insert(5, 0xA1);
        b.unique_actors.insert(6, 0xB0);
        b.unique_actors.insert(5, 0xB0); // (forced: not the unique actor's)
    }
    m.placed_by_base.insert(0xB0, 0xA2);
    let ix = crate::host::alias_index(&m);
    for r in [0xA1u32, 0xA2, 0xA3, 0xA4] {
        assert_eq!(ix.get(&r).cloned().unwrap_or_default(), crate::host::alias_handles(&m, r), "{r:X}");
    }
    assert_eq!(ix.get(&0xA1).map(Vec::len), Some(4), "two running quests' fill 0 and forced 5");
}

/// (r467) Three aliases filled as "<Location>'s <Ref Type>" from the same location and ref type (MQ103's RiverwoodGuard01-03, 55/57/58:
/// RR n 56 0001DA51) take three different references, as the engine's fill skips a reference another alias of the quest holds (unless
/// the alias allows reuse in the quest, ALFL 0x08). Before, each took the first candidate: one soldier in all three aliases (leg 03,
/// diag-leg03-1208: `000D0800 alias 55/57/58: the server's world had 0001B74F`).
#[test]
fn location_ref_type_fills_are_distinct_within_a_quest() {
    let world = temp_file(
        "r467_world.txt",
        "T 00000100 LCTN\nC 00000300 00000100 00000000 1\nT 00000700 NPC_\n\
         T 0000040F ACHR\nR 0000040F 00000700 00000300 10 10 0 0 0 0\nRT 0000040F 0000F00D\n\
         T 00000410 ACHR\nR 00000410 00000700 00000300 20 20 0 0 0 0\nRT 00000410 0000F00D\n\
         T 00000411 ACHR\nR 00000411 00000700 00000300 30 30 0 0 0 0\nRT 00000411 0000F00D\n",
    );
    let binds = temp_file("r467_binds.txt", "Q 00009400 QG\nLL 1 00000100\nLK 1\nRR 2 1 0000F00D\nRR 3 1 0000F00D\nRR 4 1 0000F00D\nRR 5 1 0000F00D\nAL 5 8 location_ref\n");
    let mut m = Model::default();
    m.load_world(&world).unwrap();
    m.load_bindings(&binds).unwrap();
    let _ = std::fs::remove_file(&world);
    let _ = std::fs::remove_file(&binds);
    let q = 0x9400;
    let got: Vec<u32> = [2, 3, 4].iter().map(|&a| m.fill_pub(q, a)).collect();
    let mut uniq = got.clone();
    uniq.sort();
    uniq.dedup();
    assert_eq!(uniq.len(), 3, "three guards for three aliases, not one in all: {got:08X?}");
    assert!(got.iter().all(|r| [0x40F, 0x410, 0x411].contains(r)), "each is one of the location's guards: {got:08X?}");
    assert!([0x40F, 0x410, 0x411].contains(&m.fill_pub(q, 5)), "an alias that allows reuse in the quest (ALFL 0x08) may take a held one");
}

/// (round 526) GetInFaction (71) / GetFactionRank (73) for the region sim's package conditions (`Model::faction_rank_known`): the
/// base record's factions with their ranks (world.txt NF), a faction template's (N's template with "use factions"), the server's own
/// VM changes (AddToFaction / RemoveFromFaction / SetFactionRank) over them; an actor with no NPC record: a named miss, never a guess.
#[test]
fn round526_faction_rank_known_base_record_and_vm_changes() {
    use super::model::{Npc, Ref};
    let files: Files = Default::default();
    let mut vm = Vm::new(loader(&files));
    let mut m = Model::default();
    m.bind_natives(&mut vm);
    let (actor, base, tmpl_actor, tmpl_base, tmpl) = (0x1A679u32, 0x1434Cu32, 0x1A700u32, 0x14400u32, 0x14401u32);
    let (fac, other) = (0x267EAu32, 0x5001u32);
    Rc::make_mut(&mut m.world.refs).insert(actor, Ref { base, ..Default::default() });
    Rc::make_mut(&mut m.world.refs).insert(tmpl_actor, Ref { base: tmpl_base, ..Default::default() });
    m.world.npcs.insert(base, Npc::default());
    m.world.npc_factions.insert(base, vec![(fac, 2), (0xE8261, 0)]);
    // a base that takes its factions from its template (ACBS template flag 0x04, "use factions"): the template's list counts
    m.world.npcs.insert(tmpl_base, Npc { tmpl, tmpl_flags: 0x04, ..Npc::default() });
    m.world.npc_factions.insert(tmpl_base, vec![(other, 1)]);
    m.world.npcs.insert(tmpl, Npc::default());
    m.world.npc_factions.insert(tmpl, vec![(fac, 3)]);
    assert_eq!(m.faction_rank_known(actor, fac), Ok(2), "the base record's faction, its rank");
    assert_eq!(m.faction_rank_known(actor, other), Ok(-1), "not in it: -1");
    assert_eq!(m.faction_rank_known(tmpl_actor, fac), Ok(3), "the faction template's list");
    assert_eq!(m.faction_rank_known(tmpl_actor, other), Ok(-1), "its own list is not read when the template supplies the factions");
    let call = |m: &mut Model, vm: &mut Vm, key: &str, args: Vec<Value>| {
        let f = m.natives.get(&lower(key)).unwrap_or_else(|| panic!("{key} is bound")).clone();
        let (cls, method) = key.split_once('.').expect("Class.Method");
        f(m, vm, &mut NativeCall { cls: cls.into(), method: method.into(), self_: Value::obj(Handle::form(actor), "Actor"), args });
    };
    call(&mut m, &mut vm, "Actor.AddToFaction", vec![Value::obj(Handle::form(other), "Faction")]);
    assert_eq!(m.faction_rank_known(actor, other), Ok(0), "the VM's AddToFaction: in it, rank 0");
    call(&mut m, &mut vm, "Actor.SetFactionRank", vec![Value::obj(Handle::form(other), "Faction"), Value::int(4)]);
    assert_eq!(m.faction_rank_known(actor, other), Ok(4), "SetFactionRank");
    call(&mut m, &mut vm, "Actor.RemoveFromFaction", vec![Value::obj(Handle::form(fac), "Faction")]);
    assert_eq!(m.faction_rank_known(actor, fac), Ok(-1), "RemoveFromFaction takes the base record's faction away");
    let err = m.faction_rank_known(0x99999, fac).expect_err("no NPC record: unknown");
    assert!(err.contains("faction"), "{err}");
    // a template that is not an NPC record (a leveled list): unknown, not the base's own list
    m.world.npcs.insert(tmpl_base, Npc { tmpl: 0x77777, tmpl_flags: 0x04, ..Npc::default() });
    assert!(m.faction_rank_known(tmpl_actor, fac).is_err(), "a leveled faction template: unknown");
}

/// (r588) GetActorValue (14) for the region sim's package conditions (`Model::actor_value_known`): Variable01..Variable10 (68..77),
/// which no NPC record carries (base 0) and only scripts set: the server's own VM's SetActorValue / ModActorValue / ForceActorValue /
/// DamageActorValue over 0. MQ201PartyScript.OnUpdate sets Variable01 0 on every guest, then 1 on iMaxGuestHellos random ones, for
/// MQ201GuestPartySandboxHello 000FEAA4 (GetActorValue Variable01 == 1). Any other value (health in a fight, a skill's current value
/// with its enchantments, the engine's WaitingForPlayer) or an actor with no NPC record: a named miss, never a guess.
#[test]
fn r588_actor_value_known_script_variables_only() {
    use super::model::{Npc, Ref};
    let files: Files = Default::default();
    let mut vm = Vm::new(loader(&files));
    let mut m = Model::default();
    m.bind_natives(&mut vm);
    let (guest, base) = (0x19DD1u32, 0x13BB8u32);
    Rc::make_mut(&mut m.world.refs).insert(guest, Ref { base, ..Default::default() });
    m.world.npcs.insert(base, Npc::default());
    assert_eq!(m.actor_value_known(guest, 68), Ok(0.0), "Variable01 untouched: the record's 0");
    assert_eq!(m.actor_value_known(guest, 77), Ok(0.0), "Variable10 untouched: 0");
    let call = |m: &mut Model, vm: &mut Vm, key: &str, args: Vec<Value>| {
        let f = m.natives.get(&lower(key)).unwrap_or_else(|| panic!("{key} is bound")).clone();
        let (cls, method) = key.split_once('.').expect("Class.Method");
        f(m, vm, &mut NativeCall { cls: cls.into(), method: method.into(), self_: Value::obj(Handle::form(guest), "Actor"), args });
    };
    call(&mut m, &mut vm, "Actor.SetActorValue", vec![Value::str("variable01"), Value::float(1.0)]);
    assert_eq!(m.actor_value_known(guest, 68), Ok(1.0), "the VM's SetActorValue");
    call(&mut m, &mut vm, "Actor.ModAV", vec![Value::str("Variable03"), Value::float(2.0)]);
    assert_eq!(m.actor_value_known(guest, 70), Ok(2.0), "ModAV over 0, its name in any case");
    for av in [24u32, 6, 95, 0] {
        assert!(m.actor_value_known(guest, av).is_err(), "actor value {av}: not one the server holds honestly");
    }
    let err = m.actor_value_known(0x99999, 68).expect_err("no NPC record: unknown");
    assert!(err.contains("actor value"), "{err}");
}

/// (r542) A condition run on a quest alias (CTDA run-on 5, the alias in parameter 3) is read on the reference that fills that
/// alias, in the condition's quest. Before, every run-on-alias condition passed as unknown and was not even counted: MQ302 100's
/// two log entries (GetInFaction(CWSonsFaction) on the Player alias 43, == 0 and == 1, exclusive) both passed and both fragments
/// (140, 148) ran. An empty alias, or one holding a stand-in, stays unknown (passes, counted): never a guess.
#[test]
fn a_condition_run_on_a_quest_alias_reads_the_alias_reference() {
    use super::model::{Npc, Ref, PLAYER_REF};
    let (q, sons) = (0x45923u32, 0x2BF9Bu32);
    let mut m = Model::default();
    Rc::make_mut(&mut m.world.refs).insert(PLAYER_REF, Ref { base: 7, ..Default::default() });
    m.world.npcs.insert(7, Npc::default());
    m.quests.entry(q).or_default().fills.insert(43, PLAYER_REF);
    let on_alias = |alias: i32, value: f32| Condition { func: 71, p1: sons, value, run_on: 5, p3: alias, ..Default::default() };
    assert!(m.evaluate(q, &[on_alias(43, 0.0)], PLAYER_REF), "not a Stormcloak: entry 0 (== 0) passes");
    assert!(!m.evaluate(q, &[on_alias(43, 1.0)], PLAYER_REF), "not a Stormcloak: entry 1 (== 1) does not");
    assert_eq!(m.condition_unknown_why(q, &on_alias(43, 1.0), PLAYER_REF, None), None, "known");
    m.refs.entry(PLAYER_REF).or_default().factions.insert(sons, 0);
    assert!(m.evaluate(q, &[on_alias(43, 1.0)], PLAYER_REF) && !m.evaluate(q, &[on_alias(43, 0.0)], PLAYER_REF), "joined: the other entry");
    // an empty alias: unknown, passes and is counted
    m.quests.get_mut(&q).unwrap().unfillable.insert(44);
    let before = m.conditions_unknown.get(&71).copied().unwrap_or(0);
    assert!(m.evaluate(q, &[on_alias(44, 1.0)], PLAYER_REF), "an empty alias: unknown (passes)");
    assert_eq!(m.conditions_unknown.get(&71).copied().unwrap_or(0), before + 1, "and counted");
    assert_eq!(m.condition_unknown_why(q, &on_alias(44, 1.0), PLAYER_REF, None), Some("alias_empty"));
}

/// r544: GetDeadCount (84) on a stage log entry or an alias fill is served from the server's own record of deaths (the references'
/// `dead` flags counted per base, the one walk ModelEnv's dialogue conditions read), not passed as unknown: MQ304 5's entries 3-6
/// (`GetDeadCount(<hero>) >= 1`) and MQ302 alias 52's fill. False with no death, true once the server has one of the base dead,
/// false again after a resurrection; a reference of another base counts for its own base only.
#[test]
fn r544_get_dead_count_on_a_stage_entry_is_the_servers_deaths_of_the_base() {
    use super::model::PLAYER_REF;
    use sk_sim::ai::conditions::CondEnv;
    const Q: u32 = 0x46EF1;
    let mut m = Model::default();
    let refs = Rc::make_mut(&mut m.world.refs);
    for (r, base) in [(0xA01, 0xB1), (0xA02, 0xB1), (0xA03, 0xB2)] {
        refs.insert(r, super::model::Ref { base, ..Default::default() });
    }
    let dead_count_ge_1 = |base: u32| Condition { func: 84, op: 3, p1: base, value: 1.0, ..Default::default() };
    let before = m.conditions_unknown.get(&84).copied().unwrap_or(0);
    assert_eq!(m.condition_unknown_why(Q, &dead_count_ge_1(0xB1), PLAYER_REF, None), None, "GetDeadCount is known");
    assert!(!m.evaluate(Q, &[dead_count_ge_1(0xB1)], PLAYER_REF), "no death of the base: the entry does not pass");
    m.refs.entry(0xA03).or_default().dead = true;
    assert!(!m.evaluate(Q, &[dead_count_ge_1(0xB1)], PLAYER_REF), "another base's death does not count");
    m.refs.entry(0xA02).or_default().dead = true;
    assert!(m.evaluate(Q, &[dead_count_ge_1(0xB1)], PLAYER_REF), "the server has one of the base dead: the entry passes");
    assert!(!m.evaluate(Q, &[Condition { value: 2.0, ..dead_count_ge_1(0xB1) }], PLAYER_REF), "one dead, not two");
    assert_eq!(m.conditions_unknown.get(&84).copied().unwrap_or(0), before, "never counted unknown");
    // the dialogue's answer (ModelEnv) is the same count
    assert_eq!(super::model::ModelEnv::new(&mut m).dead_count(0xB1), 1);
    m.refs.entry(0xA02).or_default().dead = false;
    assert!(!m.evaluate(Q, &[dead_count_ge_1(0xB1)], PLAYER_REF), "resurrected: none dead again");
}

/// (r633) A latent wait always yields to a later tick: a loop on `Utility.Wait(0)` (WordWallTriggerScript.onUpdate's `while
/// iInTrigger > 0 && !wordLearned ... Utility.Wait(0)`) runs one pass per tick, as the engine's latent natives suspend the stack to a
/// later frame. Before, a wait of 0 ran on in the same tick and the loop spun to the instruction budget (the thread stopped).
#[test]
fn r633_a_wait_of_zero_yields_to_the_next_tick() {
    if !crate::vm::wait_yields() {
        return; // SK_VM_WAIT_YIELDS=0: the old behaviour (seen: the thread is stopped by the budget)
    }
    let files: Files = Default::default();
    let mut w = PexWriter::default();
    let mut add = |s: &Script| {
        let bytes = w.write(s);
        files.borrow_mut().insert(lower(&s.name), bytes);
    };
    add(&base("Form", "", vec![]));
    add(&base("Quest", "Form", vec![native_fn("SetStage", "bool", &[("aiStage", "int")], false)]));
    add(&base("Utility", "", vec![native_fn("Wait", "none", &[("afSeconds", "float")], true)]));
    let mut q = Script { name: "TestQuestScript".into(), parent: "Quest".into(), ..Default::default() };
    q.variables = vec![Variable { name: "count".into(), ty: "int".into(), initial: i(0) }];
    // Loop(): while count < 5: count += 1; Utility.Wait(0) -- then SetStage(20)
    let lp = Function {
        name: "Loop".into(),
        return_type: "None".into(),
        locals: locals(&[("more", "bool")]),
        code: vec![
            ins(Op::CmpLt, vec![id("more"), id("count"), i(5)]), // 0: loop head
            ins(Op::JmpF, vec![id("more"), i(4)]),               // -> 5
            ins(Op::IAdd, vec![id("count"), id("count"), i(1)]),
            ins(Op::CallStatic, vec![id("Utility"), id("Wait"), id("::nonevar"), f(0.0)]),
            ins(Op::Jmp, vec![i(-4)]), // -> 0
            ins(Op::CallMethod, vec![id("SetStage"), id("self"), id("::nonevar"), i(20)]),
            ins(Op::Return, vec![n()]),
        ],
        ..Default::default()
    };
    put(&mut q, "", lp);
    add(&q);
    let mut world = FakeWorld { stage: 10, ..Default::default() };
    let mut vm = Vm::new(loader(&files));
    vm.tick(&mut world, 1.0);
    assert!(vm.call(&mut world, Handle::form(QUEST), "TestQuestScript", "Loop", vec![]));
    assert!(!vm.idle() && world.stage == 10, "the first Wait(0) suspends the thread");
    for k in 1..=4 {
        vm.tick(&mut world, 1.0 + k as f64 * 0.02);
        assert!(!vm.idle() && world.stage == 10, "pass {k}: one pass per tick");
    }
    vm.tick(&mut world, 1.2);
    assert!(vm.idle() && world.stage == 20, "the loop ends on its fifth tick and runs on: {:?}", world.trace);
    vm.tick(&mut world, 1.2);
}

/// `strtof` as it was before r684: a walk over the string's characters, collected into new strings (three allocations a call). The
/// reference the byte walk `super::strtof` is held to (r721: the byte walk is the only path; this walk lives on here alone).
fn strtof_reference(s: &str) -> f32 {
    let b: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < b.len() && matches!(b[i], ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r') {
        i += 1;
    }
    let start = i;
    if i < b.len() && (b[i] == '-' || b[i] == '+') {
        i += 1;
    }
    let neg = start < b.len() && b[start] == '-';
    let rest: String = b[i..].iter().collect::<String>().to_ascii_lowercase();
    if rest.starts_with("inf") {
        return if neg { f32::NEG_INFINITY } else { f32::INFINITY };
    }
    if rest.starts_with("nan") {
        return f32::NAN;
    }
    let mut digits = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < b.len() && b[i] == '.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return 0.0;
    }
    if i < b.len() && (b[i] == 'e' || b[i] == 'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == '-' || b[j] == '+') {
            j += 1;
        }
        if j < b.len() && b[j].is_ascii_digit() {
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            i = j;
        }
    }
    let text: String = b[start..i].iter().collect();
    text.parse::<f32>().unwrap_or(0.0)
}

/// (r684; r721: the only path) `strtof`, the byte walk, is the old character walk (`strtof_reference`) bit for bit: the edge cases,
/// numbers as world.txt writes them, and 200 000 strings drawn from the characters a number is made of (and some that end one:
/// letters, a Unicode minus, a non-ASCII digit).
#[test]
fn strtof_is_bit_identical_to_the_reference() {
    let same = |s: &str| {
        let (a, b) = (strtof_reference(s), super::strtof(s));
        assert!(a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan()), "{s:?}: reference {a:?} ({:08X}), strtof {b:?} ({:08X})", a.to_bits(), b.to_bits());
    };
    for s in [
        "", " ", "1", "-1", "+1", "1.5", ".5", "-.5", "5.", "-5.", ".", "-.", "+.", "1e3", "1e", "1e+", "1E-3x", "1e-", "e5", "-e5", "inf", "-Infinity",
        "+INF", "infinite", "in", "nan", "NaN", "-nan(0x1)", "  \t\n12.5abc", "\x0b\x0c\r-7.25", "0x1A", "1.17549435e-38", "1.4e-45", "1e-46", "3.4028235e38",
        "3.4028236e38", "1e39", "-1e39", "-0", "-0.0", "\u{2212}1", "1\u{663}", "\u{e9}1", " \u{a0}1", "12345678901234567890", "0.1000000000000000055511151231257827",
        "16777217", "0.30000001192092896", "123.456 789", "1,5", "--1", "+-1", "1..2", "1.2.3", "1e5e6", "00001.25000", "-1219.6284", "0.000000", "4294967295",
    ] {
        same(s);
    }
    let alphabet: Vec<char> = "0123456789.-+eE \tinfaINFAx,\u{2212}\u{663}\u{e9}".chars().collect();
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    for _ in 0..200_000 {
        let n = (next() % 14) as usize;
        let s: String = (0..n).map(|_| alphabet[(next() % alphabet.len() as u64) as usize]).collect();
        same(&s);
    }
    // numbers as world.txt writes positions and angles: up to 6 decimals, signed, wide range
    for _ in 0..200_000 {
        let v = (next() % 2_000_000_001) as i64 - 1_000_000_000;
        let d = (next() % 7) as usize;
        same(&format!("{:.*}", d, v as f64 / 1000.0));
    }
}

/// (bench world-encounters, 12-23, `SK_SM_CREATED_ACTORS`) A world encounter as the catalogue writes one (WE05's shape): the trigger is the story event's R1
/// (alias 1), the travel markers (aliases 9 and 10) are the references linked to the trigger that have the marker's ref type, and the
/// actors (16, 17, 18) are created at the markers. No script of the quest ever asks for an actor alias.
fn we_encounter() -> Model {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed); // (tests run side by side: a file each)
    let world = temp_file(
        &format!("we_world{n}.txt"),
        concat!(
            "T 00000200 WRLD\nC 00000300 00000000 00000200 0\n",
            "T 00000400 REFR\nR 00000400 00000500 00000300 100 100 0 0 0 0\n", // a trigger with two travel markers
            "T 00000401 REFR\nR 00000401 00000501 00000300 300 400 5 0 0 0 00000000:00000400\nRT 00000401 00000600\n",
            "T 00000402 REFR\nR 00000402 00000501 00000300 700 800 9 0 0 0 00000000:00000400\nRT 00000402 00000600\n",
            "T 00000403 REFR\nR 00000403 00000501 00000300 900 900 0 0 0 0 00000000:00000400\nRT 00000403 00000601\n", // another type
            "T 00000410 REFR\nR 00000410 00000500 00000300 5000 5000 0 0 0 0\n", // a trigger whose only marker is of another type
            "T 00000411 REFR\nR 00000411 00000501 00000300 5100 5100 0 0 0 0 00000000:00000410\nRT 00000411 00000601\n",
            "T 00000700 NPC_\nT 00000701 NPC_\nT 00000702 LVLN\n",
        ),
    );
    let binds = temp_file(
        &format!("we_binds{n}.txt"),
        concat!(
            "Q 00009700 WEtest\nSE SCPT\nE 1 SCPT R1\nAL 1 0 event\n",
            "C 9 650 0 0 1 1 00000001 00000000 0 0 -1\nC 9 561 0 0 0 1 00000600 00000000 0 0 -1\nAL 9 0 near_alias\n",
            "C 10 650 0 0 1 1 00000001 00000000 0 0 -1\nC 10 561 0 0 0 1 00000600 00000000 0 0 -1\nAL 10 0 near_alias\n",
            "N 16 00000700 9\nAL 16 0 create\nN 17 00000701 10\nAL 17 8000 create\nN 18 00000702 9\nAL 18 0 create\n",
            "SM 00009000 E 00000000 00000000 0 SCPT 0 0\nSM 00009001 Q 00009000 00000000 0 - 0 0\nSMQ 00009001 00009700 0\n",
        ),
    );
    let mut m = Model::default();
    m.load_world(&world).unwrap();
    m.load_bindings(&binds).unwrap();
    let _ = (std::fs::remove_file(&world), std::fs::remove_file(&binds));
    m
}

#[test]
fn we_a_quest_the_story_manager_starts_gets_its_created_actors_at_their_markers() {
    const Q: u32 = 0x9700;
    let actors = |m: &Model| -> Vec<(i32, u32)> { m.quests[&Q].fills.iter().filter(|(_, &r)| m.created_actor(r).is_some()).map(|(&a, &r)| (a, r)).collect() };
    // on: both NPC_ actors exist as the quest starts, each at its own marker; the leveled one is not made here
    let mut m = we_encounter();
    m.sm_created_actors = true;
    let mut probe = Probe::new(&mut m);
    assert_eq!(m.send_story_event(&mut probe.vm, &story("SCPT", &[("R1", 0x400)])), [Q], "the event starts the encounter");
    let made = actors(&m);
    assert_eq!(made.iter().map(|x| x.0).collect::<Vec<_>>(), [16, 17], "on: the two created NPC aliases are filled at the start");
    assert_eq!((m.quests[&Q].fills[&9], m.quests[&Q].fills[&10]), (0x401, 0x402), "the markers: linked to the trigger, of the type, one each");
    assert_eq!(m.created_place(made[0].1), Some((0x200, [300.0, 400.0, 5.0])), "alias 16 stands at marker 9's reference");
    assert_eq!(m.created_place(made[1].1), Some((0x200, [700.0, 800.0, 9.0])), "alias 17 stands at marker 10's reference");
    assert!(m.is_enabled(made[0].1) && !m.is_enabled(made[1].1), "Initially Disabled (FNAM 0x8000) starts off, the other on");
    assert!(!m.quests[&Q].fills.contains_key(&18), "a leveled base is not made at the start");
    assert!(m.placeholder_refs.is_empty(), "no stand-in was made for any of it");
    // off: as before, the quest runs with no actor until a script asks
    let mut m = we_encounter();
    m.sm_created_actors = false;
    let mut probe = Probe::new(&mut m);
    assert_eq!(m.send_story_event(&mut probe.vm, &story("SCPT", &[("R1", 0x400)])), [Q]);
    assert!(actors(&m).is_empty() && !m.quests[&Q].fills.contains_key(&9), "off: no actor and no marker fill at the start, as before");
    // on, at a trigger with no marker of the wanted type: the quest starts all the same (which quests start is not this rule's), its
    // markers find nothing and no actor is made
    let mut m = we_encounter();
    m.sm_created_actors = true;
    let mut probe = Probe::new(&mut m);
    assert_eq!(m.send_story_event(&mut probe.vm, &story("SCPT", &[("R1", 0x410)])), [Q], "the start is unchanged");
    assert!(actors(&m).is_empty() && m.placeholder_refs.is_empty(), "no marker: no actor, and no stand-in marker either");
    let later = m.fill_pub(Q, 9);
    assert!(m.placeholder_refs.contains(&later), "a script that asks for the marker later gets the stand-in it got before");
}

/// (r1025, SK_CREATED_AT_START) `we_encounter`'s quest with markers no event names (forced, as MQ101's 46 and MQ104's 37 are): alias 16 is
/// created at marker 9, alias 17 at marker 10 and Initially Disabled, 18 is a leveled base. Nothing ever asks for any of them.
fn created_cast_quest(on: bool) -> Model {
    let mut m = we_encounter();
    m.created_at_start = on;
    let b = m.bindings.get_mut(&0x9700).unwrap();
    b.event_fills.clear();
    b.conditions.clear();
    b.forced_refs.extend([(9, 0x401), (10, 0x402)]);
    m
}

fn made_in(m: &Model, q: u32) -> Vec<(i32, u32)> {
    m.quests[&q].fills.iter().filter(|(_, &r)| m.created_actor(r).is_some()).map(|(&a, &r)| (a, r)).collect()
}

#[test]
fn r1025_a_quest_has_its_created_actors_whatever_starts_it() {
    const Q: u32 = 0x9700;
    type Start = fn(&mut Model, &mut Vm);
    let starts: [(&str, Start); 3] = [
        ("a script's Start", |m, vm| assert!(m.start(vm, Q))),
        ("a stage", |m, vm| assert!(m.set_stage(vm, Q, 10))),
        ("a seed", |m, vm| m.seed_quest(vm, Q, true, false, false, &[10])),
    ];
    for (what, start) in starts {
        let mut m = created_cast_quest(true);
        let mut probe = Probe::new(&mut m);
        start(&mut m, &mut probe.vm);
        let made = made_in(&m, Q);
        assert_eq!(made.iter().map(|x| x.0).collect::<Vec<_>>(), [16, 17], "{what}: both, unasked; the leveled one is left to its first ask");
        assert_eq!(m.created_place(made[0].1), Some((0x200, [300.0, 400.0, 5.0])), "{what}: alias 16 stands at its marker");
        assert!(m.is_enabled(made[0].1) && !m.is_enabled(made[1].1), "{what}: Initially Disabled starts off, the other on");
        assert_eq!(m.create_missing_actors(), 0, "{what}: once each");
        // off: today's first ask, enabled whatever the record says
        let mut m = created_cast_quest(false);
        let mut probe = Probe::new(&mut m);
        start(&mut m, &mut probe.vm);
        assert!(made_in(&m, Q).is_empty(), "{what}, off: nobody until something asks");
        assert_eq!(m.create_missing_actors(), 0, "{what}, off: the restore makes nobody either");
        let r = m.fill_pub(Q, 17);
        assert!(m.created_actor(r).is_some() && m.is_enabled(r), "{what}, off: made on first ask, enabled");
    }
}

/// (r1037) A run, its record, and a new run that fills in another order: each alias's character has the number it had, and nothing new has it.
#[test]
fn r1037_a_character_has_its_number_again_whatever_fills_first() {
    const Q: u32 = 0x9700;
    let run = |order: &[i32], kept: Option<&[(u32, u32, i32)]>| {
        let mut m = created_cast_quest(false);
        if let Some(k) = kept {
            m.keep_numbers(k, 0xFD00_0050); // (0x50: the highest number the ledger names)
        }
        m.quests.entry(Q).or_default().running = true;
        order.iter().for_each(|&a| {
            m.fill_pub(Q, a);
        });
        m
    };
    let of = |m: &Model, a: i32| m.quests[&Q].fills[&a];
    let first = run(&[16, 17], None);
    let made = [(of(&first, 16), Q, 16), (of(&first, 17), Q, 17)];
    let off = run(&[17, 16], None);
    assert_eq!((of(&off, 16), of(&off, 17)), (made[1].0, made[0].0), "RED as before: the two have each other's number");
    let mut m = run(&[17, 16], Some(&made));
    assert_eq!((of(&m, 16), of(&m, 17)), (made[0].0, made[1].0), "each has its own");
    assert_eq!(m.create_at(0x301, 0x401, 0), 0xFD00_0051, "anything new is numbered above what the campaign's files name");
    // a quest the restore stops and starts again: the character has the number again, not the first one's state
    m.refs.entry(made[0].0).or_default().dead = true;
    m.quests.get_mut(&Q).unwrap().fills.clear();
    assert_eq!(m.fill_pub(Q, 16), made[0].0);
    assert!(!m.refs.get(&made[0].0).is_some_and(|r| r.dead));
    // the restore is over: a refill is a new character
    m.end_kept_numbers();
    m.quests.get_mut(&Q).unwrap().fills.clear();
    assert_eq!(m.fill_pub(Q, 16), 0xFD00_0052);
}

#[test]
fn r1025_the_story_managers_start_keeps_its_own_switch() {
    let mut m = we_encounter();
    (m.sm_created_actors, m.created_at_start) = (false, true);
    let mut probe = Probe::new(&mut m);
    assert_eq!(m.send_story_event(&mut probe.vm, &story("SCPT", &[("R1", 0x400)])), [0x9700]);
    assert!(made_in(&m, 0x9700).is_empty(), "SK_SM_CREATED_ACTORS=0: the Story Manager's start makes nobody, as before");
}

#[test]
fn r1025_a_restored_quest_makes_the_ones_whose_marker_came_late() {
    const Q: u32 = 0x9700;
    let mut m = created_cast_quest(true);
    m.bindings.get_mut(&Q).unwrap().forced_refs.remove(&9);
    let mut probe = Probe::new(&mut m);
    m.start(&mut probe.vm, Q);
    assert_eq!(made_in(&m, Q).iter().map(|x| x.0).collect::<Vec<_>>(), [17], "marker 9 finds nobody: its actor is not made, and no stand-in");
    assert!(m.placeholder_refs.is_empty());
    let q = m.quests.get_mut(&Q).unwrap();
    q.unfillable.remove(&9);
    q.fills.insert(9, 0x401); // (story.rs `apply_server_world_fills`: the checkpoint's own fill)
    assert_eq!(m.create_missing_actors(), 1);
    assert_eq!(made_in(&m, Q).iter().map(|x| x.0).collect::<Vec<_>>(), [16, 17]);
}

/// The done stages' fragments' MoveTo and Kill land on the remade actors; those of a fragment whose stage entry fails do not.
#[test]
fn r1025_a_restores_reread_moves_and_kills_the_remade_actors() {
    const Q: u32 = 0x9700;
    let run = |on: bool, passes: bool| {
        let mut m = created_cast_quest(on);
        std::rc::Rc::make_mut(&mut m.world.cells).get_mut(&0x300).unwrap().grid = Some((0, 0)); // (a MoveTo needs the cell its place is in)
        m.bindings.get_mut(&Q).unwrap().fragments = [(10, "Fragment_1"), (20, "Fragment_2")].map(|(stage, f)| Fragment { stage, script: "QF_Cast".into(), function: f.into() }).to_vec();
        // stage 20's log entry: GetIsID on the player, which is no 00000700: passes at 0, fails at 1
        m.fragment_entry.insert((Q, "fragment_2".into()), 0);
        let c = Condition { func: 72, p1: 0x700, value: if passes { 0.0 } else { 1.0 }, ..Default::default() };
        m.stage_entries.insert((Q, 20), vec![vec![c]]);
        let mut probe = Probe::new(&mut m);
        probe.add(&base("ObjectReference", "Form", vec![native_fn("MoveTo", "none", &[("akTarget", "ObjectReference")], false)]));
        probe.add(&base("Actor", "ObjectReference", vec![native_fn("Kill", "none", &[], false)]));
        let mut s = Script { name: "QF_Cast".into(), ..Default::default() };
        for n in ["Guard", "Mark"] {
            put(&mut s, "", native_fn(n, "Actor", &[], true));
        }
        let get = |n: &str, to: &str| ins(Op::CallStatic, vec![id("QF_Cast"), id(n), id(to)]);
        let vars = || locals(&[("g", "Actor"), ("k", "Actor")]);
        let moves = vec![get("Guard", "g"), get("Mark", "k"), ins(Op::CallMethod, vec![id("MoveTo"), id("g"), id("::nonevar"), id("k")])];
        let kills = vec![get("Guard", "g"), ins(Op::CallMethod, vec![id("Kill"), id("g"), id("::nonevar")])];
        for (n, code) in [("Fragment_1", moves), ("Fragment_2", kills)] {
            put(&mut s, "", Function { name: n.into(), return_type: "None".into(), locals: vars(), code, ..Default::default() });
        }
        probe.add(&s);
        m.bind("QF_Cast.Guard", |m, _, _| NativeResult::ret(Value::obj(Handle::form(m.fill_pub(Q, 16)), "Actor")));
        m.bind("QF_Cast.Mark", |_, _, _| NativeResult::ret(Value::obj(Handle::form(0x402), "ObjectReference")));
        m.run_fragments = false;
        m.set_stage(&mut probe.vm, Q, 10);
        m.set_stage(&mut probe.vm, Q, 20);
        m.run_fragments = true;
        let before = made_in(&m, Q);
        let r = m.restore_fragment_state(&mut probe.vm, &[(Q, 10), (Q, 20)]);
        assert_eq!(made_in(&m, Q), before, "the same actors, not made again: {:?}", r.lines);
        let guard = m.fill_pub(Q, 16);
        (m.created_place(guard).map(|p| p.1), m.refs.get(&guard).is_some_and(|x| x.dead), r.lines)
    };
    let (at, dead, lines) = run(true, true);
    assert_eq!((at, dead), (Some([700.0, 800.0, 9.0]), true), "moved to marker 10 by stage 10's fragment, killed by stage 20's: {lines:?}");
    let (at, dead, lines) = run(true, false);
    assert_eq!((at, dead), (Some([700.0, 800.0, 9.0]), false), "stage 20's entry fails: it killed nobody: {lines:?}");
    let (at, dead, lines) = run(false, true);
    assert_eq!((at, dead), (Some([300.0, 400.0, 5.0]), false), "off: the restore keeps nothing of them, as before: {lines:?}");
    assert!(lines.is_empty(), "off: neither fragment is re-read: {lines:?}");
}

/// (r1039) `runtime_alias_actors` (one walk of the running quests' fills) is `runtime_alias_actor` of every reference: the lowest quest and
/// alias that hold it, running quests only, created NPCs only.
#[test]
fn r1039_the_created_actors_by_one_walk_are_each_ones_own_answer() {
    let world = temp_file("r1039_world.txt", "T 00000700 NPC_\nT 00000510 MISC\n");
    let mut m = Model::default();
    m.load_world(&world).unwrap();
    let _ = std::fs::remove_file(&world);
    let made = |base| crate::model::Created { base, at: 0, quest: 0, at_alias: -1 };
    for (r, base) in [(0xFD00_0001, 0x700), (0xFD00_0002, 0x700), (0xFD00_0003, 0x510), (0xFD00_0004, 0x700)] {
        m.created.insert(r, made(base));
    }
    for (q, running, fills) in [(0x9000u32, false, vec![(1, 0xFD00_0001u32)]), (0x9001, true, vec![(5, 0xFD00_0001), (4, 0xFD00_0001), (6, 0xFD00_0003)]), (0x9002, true, vec![(0, 0xFD00_0001), (2, 0xFD00_0002), (3, 0x1234)])] {
        let e = m.quests.entry(q).or_default();
        e.running = running;
        e.fills.extend(fills);
    }
    let got = m.runtime_alias_actors(|r| r >= 0xFD00_0000);
    assert_eq!(got, vec![(0xFD00_0001, 0x9001, 4), (0xFD00_0002, 0x9002, 2)]);
    for r in [0xFD00_0001, 0xFD00_0002, 0xFD00_0003, 0xFD00_0004, 0x1234] {
        assert_eq!(m.runtime_alias_actor(r), got.iter().find(|x| x.0 == r).map(|x| (x.1, x.2)), "{r:08X}");
    }
}

/// (r1039) The runtime record's text of each kind of value, as it was before it was written into one buffer (each read back too).
#[test]
fn r1039_encoded_values_keep_their_text() {
    use crate::vm::{decode_value, encode_value, Value, T};
    let arr = |items: Option<Vec<Value>>| Value { t: T::Array, ty: "int".into(), arr: items.map(|v| std::rc::Rc::new(std::cell::RefCell::new(v))), ..Value::default() };
    let str_ = |s: &str| Value { t: T::Str, s: s.into(), ..Value::default() };
    let obj = Value { t: T::Object, h: crate::vm::Handle { form: 0x9A7F, alias: -1 }, ty: "actor".into(), ..Value::default() };
    let int = |i| Value { t: T::Int, i, ..Value::default() };
    for (v, text) in [
        (Value::default(), "n"),
        (int(-5), "i:-5"),
        (Value { t: T::Float, f: 1.5, ..Value::default() }, "f:3FC00000"),
        (Value { t: T::Bool, b: true, ..Value::default() }, "b:1"),
        (Value { t: T::Bool, ..Value::default() }, "b:0"),
        (str_("a B,\u{e9}-1._"), "s:a%20B%2C%C3%A9-1._"),
        (obj.clone(), "o:00009A7F:-1:actor"),
        (arr(None), "a:int:-1"),
        (arr(Some(vec![])), "a:int:0"),
        (arr(Some(vec![int(1), str_("x y"), obj])), "a:int:3,i:1,s:x%20y,o:00009A7F:-1:actor"),
    ] {
        assert_eq!(encode_value(&v), text);
        assert_eq!(decode_value(text).map(|v| encode_value(&v)).as_deref(), Some(text));
    }
}
