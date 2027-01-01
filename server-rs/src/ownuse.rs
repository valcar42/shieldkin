//! (r974, 12-23, `SK_USE_SCRIPTS`; docs/design/object-scripts.md section 6) Whose OnActivate a placed activator's is.
//!
//! A player's press on an activator or a piece of furniture is the server's input (playeruse.rs, or a granted claim): the server runs the
//! reference's OnActivate on its VM and every game is told the result (animations and enables as commands, a two-state activator's flip as
//! `act2`, a pillar's face as `rotor`). The PRESSER's engine ran the same script too, from its own copy's state: Bleak Falls' lever
//! (000AA8C3) counted the faces of that one game's pillars and fired its own darts or gate, beside the server's. That is the double run
//! the origin census (tools/re/origin.py) names BOTH.
//!
//! Here: which references the server runs ALONE, read from their scripts (nothing run, nothing named by form), told to every game at its
//! join as `shieldkin.trig use` (the `hold` list's wire). A game drops its own copy's OnActivate for them (client
//! `[Experimental] OwnUseScriptsStop`, SetupRules.h `DropOwnUse`), so the presser's game is what a mate's game always was. The one
//! OnActivate a game still runs is the one the server told it to (a rotor's face: Arbitration.cpp `ActivateAsTold`).
//!
//! Every other reference stays as it was, with its reason (`UseHold`): the shrinking list.

use crate::papyrus::model::Model;
use crate::papyrus::pex::Op;
use crate::papyrus::vm::Vm;
use std::collections::{BTreeMap, BTreeSet};

/// The `use` message: the `hold` list's namespace and wire (storytrig.rs `hold_payloads`).
pub const USE_NAME: &str = "use";

/// (r974, 12-23) default on; 0: off, no list is told: the presser's engine runs its own copy beside the server's.
pub fn on() -> bool {
    std::env::var("SK_USE_SCRIPTS").map_or(true, |v| v.trim() != "0") // (r974, 12-23)
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum UseHold {
    /// the server's alone
    Server,
    /// no script of its own hears OnActivate, or no activator, furniture or (r978) actor (doors, containers, books, items: their own paths)
    NotAUse,
    /// a script the server cannot load
    Unloaded,
    /// a trap's trigger or a trap (traps.md: the game reports the step, the server orders the springing)
    Trap,
    /// its OnActivate calls something the server does not do for the party in place of the presser's game (an item given, a spell cast,
    /// an idle played, a thing placed): the first such call
    Calls(String),
    /// the server has no activate-parent data (world.txt XA lines or --activate-parents): what a press reaches is unknown, nothing is listed
    NoParents,
    /// something the server does not run may activate it, so its own copy is the only one that would hear that
    Reached(u32),
}

impl UseHold {
    pub fn name(&self) -> &'static str {
        match self {
            UseHold::Server => "the server's",
            UseHold::NotAUse => "no OnActivate of an activator",
            UseHold::Unloaded => "no script loaded",
            UseHold::Trap => "traps",
            UseHold::NoParents => "no activate-parent data on the server",
            UseHold::Calls(_) => "a call the server does not make for the presser",
            UseHold::Reached(_) => "activated by something the server does not run",
        }
    }
}

const TRAPS: [&str; 3] = ["traptriggerbase", "traphitbase", "trapbase"];

/// The calls an OnActivate may make and be the server's alone: reads the server's model answers, waits, the VM's own state, and natives
/// whose effect every game is told (sk-papyrus natives.rs MIRRORED and its Activate / SetOpen / Enable bindings). Not here on purpose:
/// anything done to the one who pressed (items, spells, idles, controls) and anything made at run time.
const CARRIED: [&str; 41] = [
    "activate", "playanimation", "playanimationandwait", "playgamebryoanimation", "setanimationvariablebool", "setanimationvariablefloat",
    "enable", "enablenowait", "disable", "disablenowait", "setopen", "blockactivation", "setstage", "setcurrentstageid", "show",
    "gotostate", "getstate", "onbeginstate", "onendstate", "wait", "getplayer", "getlinkedref", "getnthlinkedref", "getopenstate",
    "is3dloaded", "isdisabled", "isenabled", "isactivationblocked", "getitemcount", "isrunning", "getstage", "getstagedone",
    "getcurrentstageid", "iscompleted", "getvalue", "getvalueint", "getreference", "getref", "trace", "traceconditional", "getformid",
];

/// (r978) What an ACTOR's OnActivate may make besides: the server owns the character, its values and its packages (interiors.rs,
/// serverfoes.rs read them: masterAmbushScript's Variable01 and Aggression).
const CARRIED_ACTOR: [&str; 3] = ["setav", "setactorvalue", "evaluatepackage"];

/// (r978, 12-23) default on; 0: off, an actor's OnActivate (a sleeping draugr's) is left to each game as well.
pub fn actors_on() -> bool {
    std::env::var("SK_USE_ACTORS").map_or(true, |v| v.trim() != "0") // (r978, 12-23)
}

/// (r978, 12-23) A lever over gates alone is the server's, not each game's as well; default on since r981 (0: off, every lever with an
/// activate child counts as a trap's trigger). It was off while Helgen keep's levers 00047CC0 and 00090A06 moved nothing on the server: their
/// base is furniture, whose activate children a player's press did not walk (r981: `Model::over_gates`).
pub fn levers_on() -> bool {
    std::env::var("SK_USE_LEVERS").map_or(true, |v| v.trim() != "0") // (r978, 12-23)
}

/// (r1124, 12-29) A DOOR among a lever's activate children counts as a gate does: the server's walk of the press moves it (r737, the hidden door
/// of Bleak Falls' Sanctum, 00045F3C). Without it pull bar 000460CA was classed a trap's trigger: its activation is blocked in the games, so the
/// base's Activate never told the press, and it was not on the `use` list, so PressFromEvent (r1049) told nothing either: leg 03 on 5da5209e, the
/// bar pulled seven times by two players, the server told never, the exit shut. 0: off, a lever over a door stays a trap's trigger.
pub fn door_levers_on() -> bool {
    std::env::var("SK_USE_DOOR_LEVERS").map_or(true, |v| v.trim() != "0") // (r1124, 12-29)
}

/// The first call `script`'s OnActivate can reach that is not in `CARRIED`: every state's, through its own functions (GotoState's
/// OnBeginState / OnEndState too). None: all carried.
fn uncarried(vm: &mut Vm, script: &str, actor: bool) -> Option<String> {
    let mut chain = Vec::new();
    let mut name = script.to_ascii_lowercase();
    while !name.is_empty() && chain.len() < 8 {
        let Some(sc) = vm.get_script(&name) else { break };
        name = sc.parent.to_ascii_lowercase();
        chain.push(sc);
    }
    let own = |f: &str| chain.iter().any(|sc| sc.states.values().any(|fns| fns.get(f).is_some_and(|x| !x.is_native)));
    let (mut todo, mut read) = (vec!["onactivate".to_string()], BTreeSet::new());
    while let Some(f) = todo.pop() {
        if !read.insert(f.clone()) {
            continue;
        }
        for func in chain.iter().flat_map(|sc| sc.states.values().filter_map(|fns| fns.get(&f))) {
            for ins in &func.code {
                let (m, me) = match ins.op {
                    Op::CallMethod => (ins.args[0].s().to_ascii_lowercase(), ins.args[1].s().eq_ignore_ascii_case("self")),
                    Op::CallParent => (ins.args[0].s().to_ascii_lowercase(), true),
                    Op::CallStatic => (ins.args[1].s().to_ascii_lowercase(), false),
                    _ => continue,
                };
                if me && m == "gotostate" {
                    todo.extend(["onbeginstate".into(), "onendstate".into()]);
                } else if CARRIED.contains(&m.as_str()) || actor && CARRIED_ACTOR.contains(&m.as_str()) {
                    continue;
                } else if me && own(&m) {
                    todo.push(m);
                } else {
                    return Some(m);
                }
            }
        }
    }
    None
}

#[derive(Clone)]
struct Facts {
    loaded: bool,
    trap: bool,
    /// a trap's trigger, not a trap or its hit volume
    trigger: bool,
    hears: bool,
    uncarried: Option<String>,
}

/// The reads shared by a whole classification.
#[derive(Default)]
pub struct Cache {
    scripts: BTreeMap<String, Facts>,
    /// a reference -> its activate children
    parents: Option<BTreeMap<u32, Vec<u32>>>,
    /// a reference -> the references whose script properties name it
    named_by: Option<BTreeMap<u32, Vec<u32>>>,
}

fn facts(vm: &mut Vm, cache: &mut Cache, script: &str) -> Facts {
    let key = script.to_ascii_lowercase();
    if let Some(f) = cache.scripts.get(&key) {
        return f.clone();
    }
    let loaded = vm.get_script(&key).is_some();
    let trap = loaded && TRAPS.iter().any(|t| vm.extends(&key, t));
    let trigger = trap && vm.extends(&key, "traptriggerbase");
    let hears = loaded && {
        let (mut n, mut found, mut deep) = (key.clone(), false, 0);
        while let Some(sc) = vm.get_script(&n).filter(|_| deep < 8 && n != "objectreference") {
            found |= sc.states.values().any(|fns| fns.get("onactivate").is_some_and(|f| !f.code.is_empty()));
            (n, deep) = (sc.parent.to_ascii_lowercase(), deep + 1);
        }
        found
    };
    let vm_actor = loaded && vm.extends(&key, "actor");
    let f = Facts { loaded, trap, trigger, hears, uncarried: if hears { uncarried(vm, &key, vm_actor) } else { None } };
    cache.scripts.insert(key, f.clone());
    f
}

/// (story.rs `Story::use_hold`) The class of the placed reference `r`. `boxed`: a trigger volume this server tests.
pub fn hold(model: &Model, vm: &mut Vm, r: u32, boxed: &dyn Fn(u32) -> bool, cache: &mut Cache) -> UseHold {
    let w = &model.world;
    let names = |f: u32| -> Vec<String> {
        let base = w.refs.get(&f).map_or(0, |x| x.base);
        [f, base].iter().flat_map(|o| w.scripts.get(o).cloned().unwrap_or_default()).collect()
    };
    let kind = |f: u32| w.refs.get(&f).and_then(|x| w.types.get(&x.base)).map_or("", String::as_str);
    let actor = kind(r) == "NPC_";
    if !matches!(kind(r), "ACTI" | "FURN") && !(actor && actors_on()) {
        return UseHold::NotAUse;
    }
    let all: Vec<Facts> = names(r).iter().map(|n| facts(vm, cache, n)).collect();
    if !all.iter().any(|f| f.hears) {
        return if all.iter().any(|f| !f.loaded) { UseHold::Unloaded } else { UseHold::NotAUse };
    }
    if all.iter().any(|f| !f.loaded) {
        return UseHold::Unloaded;
    }
    if w.activate_parents.is_empty() {
        return UseHold::NoParents;
    }
    // (a trap TRIGGER's script on something no body steps into and with no activate child springs nothing: Bleak Falls' pillar lever, whose base
    // carries TrapLever beside its own defaultPillarPuzzleLever)
    // (r978, SK_USE_LEVERS) nor does a lever, a pull bar or a chain whose every activate child is a scripted activator that is no trap (a gate,
    // a wall, a bridge): the server's walk runs them all (`Model::server_activates`), and no trap waits for a game's report of it
    let parents = cache.parents.get_or_insert_with(|| {
        let mut m: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for (&child, ps) in &w.activate_parents {
            for &p in ps {
                m.entry(p).or_default().push(child);
            }
        }
        m
    });
    let children = parents.get(&r).cloned().unwrap_or_default();
    let gates_only = levers_on()
        && (kind(r) == "ACTI" || model.over_gates(r))
        && children.iter().all(|&c| {
            let fs: Vec<Facts> = names(c).iter().map(|n| facts(vm, cache, n)).collect();
            // (r1124) a door needs no script to move; one whose own OnActivate does more than the server carries is still the games'
            let door = kind(c) == "DOOR" && door_levers_on() && fs.iter().all(|f| f.uncarried.is_none());
            (door || kind(c) == "ACTI" && !fs.is_empty()) && fs.iter().all(|f| f.loaded && !f.trap)
        });
    let springs = boxed(r) || !children.is_empty() && !gates_only;
    if all.iter().any(|f| f.trap && (springs || !f.trigger)) {
        return UseHold::Trap;
    }
    if let Some(m) = all.iter().find_map(|f| f.uncarried.clone()) {
        return UseHold::Calls(m);
    }
    // its activate parents: the server walks an activator's children only (`Model::server_activates`), and a trap's step is a game's
    for &p in w.activate_parents.get(&r).map_or(&[][..], Vec::as_slice) {
        let scripts: Vec<Facts> = names(p).iter().map(|n| facts(vm, cache, n)).collect();
        let entered = names(p).iter().any(|n| vm.get_script(n).is_some_and(|sc| sc.states.values().any(|fns| fns.contains_key("ontriggerenter"))));
        // (r978) a lever that is the server's alone is as any activator
        let lever = levers_on() && !boxed(p) && scripts.iter().all(|f| f.loaded && (!f.trap || f.trigger)) && scripts.iter().any(|f| f.trigger) && hold(model, vm, p, boxed, cache) == UseHold::Server;
        if lever {
            continue;
        }
        if kind(p) != "ACTI" || scripts.iter().any(|f| f.trap || !f.loaded) || (entered && !boxed(p) && !scripts.iter().any(|f| f.hears)) {
            return UseHold::Reached(p);
        }
    }
    // a script that names it: a trap's runs in the games; a script's Activate on furniture is still every game's command (natives.rs)
    let named = cache.named_by.get_or_insert_with(|| {
        let mut m: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for (&owner, scripts) in &w.props {
            for v in scripts.values().flat_map(|p| p.values()) {
                if v.h.form != 0 && v.h.form != owner && w.refs.contains_key(&v.h.form) && w.refs.contains_key(&owner) {
                    m.entry(v.h.form).or_default().push(owner);
                }
            }
        }
        m
    });
    let by = named.get(&r).cloned().unwrap_or_default();
    for o in by {
        let trap = names(o).iter().any(|n| facts(vm, cache, n).trap);
        let activates = names(o).iter().any(|n| {
            vm.get_script(n).is_some_and(|sc| sc.states.values().flat_map(|fns| fns.values()).flat_map(|f| f.code.iter()).any(|i| i.op == Op::CallMethod && i.args[0].s().eq_ignore_ascii_case("activate")))
        });
        // (a script's Activate on an actor is a command to every game too: `Model::server_activates` is for activators)
        if activates && (trap || kind(r) == "FURN") {
            return UseHold::Reached(o);
        }
    }
    UseHold::Server
}

/// Every placed activator and furniture with a script, classed: the server's alone, and how many of the rest each reason keeps
/// ("no OnActivate" not counted).
pub fn server_alone(forms: &[u32], mut class: impl FnMut(u32) -> UseHold) -> (Vec<u32>, BTreeMap<&'static str, usize>) {
    let (mut alone, mut kept) = (Vec::new(), BTreeMap::new());
    for &f in forms {
        match class(f) {
            UseHold::Server => alone.push(f),
            UseHold::NotAUse => {}
            h => *kept.entry(h.name()).or_insert(0) += 1,
        }
    }
    (alone, kept)
}
