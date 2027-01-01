//! (r975, 12-23, `SK_OWN_EVENTS`; docs/design/object-scripts.md section 7) An event the server's VM runs for a placed reference is run by no
//! game: ownuse.rs's rule for OnActivate, carried to the events that are not a press.
//!
//! Each family below is an event the server itself sends every reference named here, whoever caused it: a death from the one death ledger
//! (story.rs `died`), a fight's start and end (`combat_changed`), a destructible's stage from the ledger's `dest` fact (`destruction_changed`), a
//! placed book's read (a press: playeruse.rs), a cell's unload for the references that heard its load (`cell_unloaded`). Every game's engine
//! raised the same event on its own copy, so N games and the server each ran the handler. The server tells each game, at its join, the
//! references of each family (`shieldkin.trig ev-<family>`, the `hold` list's wire); the game's VM drops the event for them (client
//! `[Experimental] OwnEventScriptsStop`, SetupRules.h `DropOwnEvent`).
//!
//! A reference is listed only if everything its handler does is carried: every native it reaches is one the server's VM knows, and a thing
//! it places is an explosion or a hazard (told to every game as the script's own PlaceAtMe: `Model::place_told`). The rest stay, with
//! their reason (`Keep`). An unload that works on its own copy (r978, `own_copys`: a trap's `isLoaded`, a spawner's loop, a registration) is each
//! game's for its own copy and the server's for the server's: a game leaves a cell with its player, the server with the last. Not families, because the server never sends them to a thing: OnHit and OnMagicEffectApply reach actors, the
//! shouts' walls and duels only (story.rs `struck`, `party_blow`, `effects_applied`): an actor's OnHit is a family, a thing's is each game's.

use crate::papyrus::model::Model;
use crate::papyrus::pex::{Arg, Function, Op, Script};
use crate::papyrus::length_of;
use crate::papyrus::vm::Vm;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Family {
    Death,
    Combat,
    Dest,
    Read,
    Unload,
    Hit,
}

impl Family {
    pub const ALL: [Family; 6] = [Family::Death, Family::Combat, Family::Dest, Family::Read, Family::Unload, Family::Hit];

    /// The name on the wire and in `SK_OWN_EVENTS` (client SetupRules.h `FamilyOf` has the same table).
    pub fn name(self) -> &'static str {
        match self {
            Family::Death => "death",
            Family::Combat => "combat",
            Family::Dest => "dest",
            Family::Read => "read",
            Family::Unload => "unload",
            Family::Hit => "hit",
        }
    }

    pub fn wire(self) -> String {
        format!("ev-{}", self.name())
    }

    pub fn events(self) -> &'static [&'static str] {
        match self {
            Family::Death => &["ondeath", "ondying"],
            Family::Combat => &["oncombatstatechanged"],
            Family::Dest => &["ondestructionstagechanged"],
            Family::Read => &["onread"],
            Family::Unload => &["onunload", "oncelldetach"],
            Family::Hit => &["onhit"],
        }
    }

    /// Whether the server sends the family's events to a placed reference of this base type.
    fn sent_to(self, kind: &str) -> bool {
        match self {
            Family::Death | Family::Combat | Family::Hit => kind == "NPC_",
            Family::Read => kind == "BOOK",
            Family::Dest => kind != "NPC_",
            Family::Unload => true,
        }
    }
}

/// (r975, 12-23) The families told: unset, all; else a comma list of names (`death,read`); `0` or empty, none (each game runs its own copy too).
pub fn families() -> Vec<Family> {
    parse_families(std::env::var("SK_OWN_EVENTS").ok().as_deref()) // (r975, 12-23)
}

pub fn parse_families(v: Option<&str>) -> Vec<Family> {
    match v {
        None => Family::ALL.to_vec(),
        Some(s) => Family::ALL.into_iter().filter(|f| s.split(',').any(|t| t.trim().eq_ignore_ascii_case(f.name()))).collect(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Keep {
    /// the server's alone
    Server,
    /// no script of its own hears the family, or the server does not send it to this kind of thing
    NotHeard,
    /// a script the server cannot load
    Unloaded,
    /// the handler reaches a native the server's VM does not know: the first such
    Unknown(String),
    /// the handler works on the one player whose game it is (a camera's effect, a sound held by that game): the first such call
    Local(String),
    /// (r978, `Family::Unload`) the handler works on its own copy of the reference, which leaves with that game's own player and not with the
    /// party's last: a variable its other functions read, a registration of its own, its 3D's motion: the first such
    Own(String),
    /// it reads what struck (the weapon, the spell, the power, sneak, bash or blocked flag), which the server's OnHit does not carry
    Blow(String),
    /// it places something that is no explosion or hazard: no game is told of it
    Places,
}

impl Keep {
    pub fn name(&self) -> &'static str {
        match self {
            Keep::Server => "the server's",
            Keep::NotHeard => "not heard",
            Keep::Unloaded => "no script loaded",
            Keep::Unknown(_) => "a native the server's VM does not know",
            Keep::Local(_) => "for the one player whose game it is",
            Keep::Own(_) => "its own copy's (a variable, a registration, its 3D)",
            Keep::Blow(_) => "reads what struck, which the server's OnHit lacks",
            Keep::Places => "places a thing no game is told of",
        }
    }
}

struct Read {
    keep: Option<Keep>,
    heard: bool,
    /// (r981) it makes a call every game must show the same result of (`shared_call`)
    shared: bool,
}

/// (r981, `box_read`) Does calling `m` on a value of the type `ty` change what every game shows: a quest or a scene, an enable, a place, a
/// fight, an actor's values and packages, a thing placed? (A camera's effect or a sound stopped is not one: `Keep::Local`.)
fn shared_call(ty: &str, m: &str) -> bool {
    match m {
        "start" | "stop" => ty.eq_ignore_ascii_case("scene") || ty.eq_ignore_ascii_case("quest"),
        _ => matches!(
            m,
            "sendstoryevent" | "sendstoryeventandwait" | "setstage" | "setcurrentstageid" | "enable" | "enablenowait" | "disable" | "disablenowait" | "delete" | "moveto" | "startcombat" | "stopcombat" | "setav" | "setactorvalue" | "evaluatepackage" | "placeatme"
        ),
    }
}

/// (r1065) Any one engine event of a quest's, an alias's or an effect's `script`: None, no handler with code; else the first reason the server's
/// own run of it is not the whole of it (None: it is).
pub fn handler_read(model: &Model, vm: &mut Vm, script: &str, event: &str) -> Option<Option<Keep>> {
    let r = read_events(model, vm, script, &[event], Mode::Story, &|_| true);
    r.heard.then_some(r.keep)
}

/// (r981, 12-23, `SK_HOLD_SHARED_BOXES`, story.rs `trigger_hold_in`) A trigger box's OnTriggerEnter / OnTriggerLeave in `script`, and the
/// OnUpdate they register for: (whether it makes a shared call, the first reason the server cannot carry it). None: it hears neither.
pub fn box_read(model: &Model, vm: &mut Vm, script: &str, place_ok: &dyn Fn(&str) -> bool) -> Option<(bool, Option<Keep>)> {
    let r = read_events(model, vm, script, &["ontriggerenter", "ontriggerleave"], Mode::Box, place_ok);
    r.heard.then_some((r.shared, r.keep))
}

fn chain_of(vm: &mut Vm, script: &str) -> Vec<Rc<Script>> {
    let (mut chain, mut name) = (Vec::new(), script.to_ascii_lowercase());
    while !name.is_empty() && chain.len() < 12 {
        let Some(sc) = vm.get_script(&name) else { break };
        name = sc.parent.to_ascii_lowercase();
        chain.push(sc);
    }
    chain
}

/// What the handlers of `events` in `script` reach, every state's, through the script's own functions.
fn read(model: &Model, vm: &mut Vm, script: &str, fam: Family, place_ok: &dyn Fn(&str) -> bool) -> Read {
    read_events(model, vm, script, fam.events(), if fam == Family::Unload { Mode::Unload } else { Mode::Once }, place_ok)
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Once,
    /// what works on its own copy stays each copy's (`own_copys`)
    Unload,
    /// (r981) a call that acts on the player who crossed is that one player's: told to the games it would act on every player (`Route::Everyone`)
    Box,
    /// (r1065) a quest's or an alias's handler (`handler_read`): a native of the called value's own type counts as known too
    Story,
    /// (r1082) a thing's own graph event (`graph_hold`), on a base whose length the server knows: its `self.GetLength()` is answered
    Sized,
}

/// (r981) The variables that hold the crossing body or the player after `ins`, read down the code in order.
fn track_body(ins: &crate::papyrus::pex::Instruction, body: &mut BTreeSet<String>) {
    let arg = |i: usize| ins.args.get(i).map_or(String::new(), |a| a.s().to_ascii_lowercase());
    let (to, yes) = match ins.op {
        Op::Cast | Op::Assign => (arg(0), body.contains(&arg(1))),
        Op::CallStatic => (arg(2), arg(1) == "getplayer"),
        Op::CallMethod | Op::PropGet => (arg(2), false),
        _ => return,
    };
    if yes {
        body.insert(to);
    } else {
        body.remove(&to);
    }
}

fn read_events(model: &Model, vm: &mut Vm, script: &str, events: &[&str], mode: Mode, place_ok: &dyn Fn(&str) -> bool) -> Read {
    let mut shared = false;
    let chain = chain_of(vm, script);
    let all = |f: &str| -> Vec<Function> { chain.iter().flat_map(|sc| sc.states.values().filter_map(|fns| fns.get(f)).filter(|x| !x.is_native).map(|x| (**x).clone())).collect() };
    let heard = events.iter().any(|e| all(e).iter().any(|f| !f.code.is_empty()));
    let (mut todo, mut done) = (events.iter().map(|e| e.to_string()).collect::<Vec<_>>(), BTreeSet::new());
    while let Some(f) = todo.pop() {
        if !done.insert(f.clone()) {
            continue;
        }
        for func in all(&f) {
            // (`party_blow`: OnHit(player, None, None, false..): only the aggressor is told)
            if f == "onhit" {
                if let Some((n, _)) = func.params.iter().skip(1).find(|(n, _)| func.code.iter().any(|i| i.args.iter().any(|a| a.s().eq_ignore_ascii_case(n)))) {
                    return Read { keep: Some(Keep::Blow(n.to_ascii_lowercase())), heard, shared };
                }
            }
            let mut body: BTreeSet<String> = func.params.iter().take(events.contains(&f.as_str()) as usize).map(|(n, _)| n.to_ascii_lowercase()).collect();
            for (i, ins) in func.code.iter().enumerate() {
                if mode == Mode::Box && ins.op == Op::CallMethod {
                    let (m, on) = (ins.args[0].s().to_ascii_lowercase(), ins.args[1].s().to_ascii_lowercase());
                    if body.contains(&on) && !["get", "is", "has", "wornhas"].iter().any(|q| m.starts_with(q)) {
                        return Read { keep: Some(Keep::Local(m)), heard, shared };
                    }
                }
                track_body(ins, &mut body);
                let (m, class, me) = match ins.op {
                    Op::CallMethod => (ins.args[0].s().to_ascii_lowercase(), None, ins.args[1].s().eq_ignore_ascii_case("self")),
                    Op::CallParent => (ins.args[0].s().to_ascii_lowercase(), None, true),
                    Op::CallStatic => (ins.args[1].s().to_ascii_lowercase(), Some(ins.args[0].s().to_ascii_lowercase()), false),
                    _ => continue,
                };
                if me && m == "gotostate" {
                    todo.extend(["onbeginstate".into(), "onendstate".into()]);
                    continue;
                }
                if matches!(m.as_str(), "gotostate" | "getstate" | "onbeginstate" | "onendstate") {
                    continue;
                }
                if me && !all(&m).is_empty() {
                    todo.push(m);
                    continue;
                }
                if me && mode == Mode::Sized && m == "getlength" {
                    continue;
                }
                let ty = type_of(&func, ins.args.get(1).map_or("", |a| a.s()), &chain).unwrap_or_default();
                shared |= class.is_none() && shared_call(&ty, &m);
                if me && mode == Mode::Box && m == "registerforsingleupdate" {
                    todo.push("onupdate".into());
                }
                if m == "placeatme" {
                    // its first argument: the variable, or the temporary the instruction before cast it into
                    let mut a = ins.args.get(3).map_or("", |a| a.s()).to_string();
                    for back in func.code[..i].iter().rev().take(6) {
                        if matches!(back.op, Op::Cast | Op::Assign) && back.args[0].s().eq_ignore_ascii_case(&a) {
                            a = back.args[1].s().to_string();
                        }
                    }
                    if !place_ok(&a) {
                        return Read { keep: Some(Keep::Places), heard, shared };
                    }
                    continue;
                }
                // the native by its class: a static's own, else any class of the engine's that has it
                let key = match &class {
                    Some(c) => vec![format!("{c}.{m}")],
                    None => ["objectreference", "actor", "form", "quest", "scene", "visualeffect", "sound", "globalvariable", "actorbase", "imagespacemodifier", "referencealias", "spell", "message", "faction", "location", "keyword"]
                        .iter()
                        .map(|c| format!("{c}.{m}"))
                        .collect(),
                };
                if m == "stopinstance" || (class.is_none() && ty.eq_ignore_ascii_case("VisualEffect")) {
                    return Read { keep: Some(Keep::Local(m)), heard, shared };
                }
                // (a function of another script, a quest's or a linked trap's, is that script's own code: the VM runs it)
                let of_type = mode == Mode::Story && class.is_none() && model.knows_native(&format!("{}.{m}", ty.to_ascii_lowercase()));
                if !of_type && !key.iter().any(|k| model.knows_native(k)) && !scripted(vm, &ty, &m) {
                    return Read { keep: Some(Keep::Unknown(m)), heard, shared };
                }
            }
        }
    }
    let own = if mode == Mode::Unload { own_copys(&chain, &done) } else { None };
    Read { keep: own.map(Keep::Own), heard, shared }
}

/// (r978) A game unloads a cell when ITS player leaves it, the server when the party's last does: one run on the server is right only for
/// what the server tells every game (an enable, a stage, an item). The first thing the functions of `reached` do to the script's own copy
/// instead: a variable (or a state) that a function outside `reached` reads, an Unregister of its own, its own 3D's motion type.
fn own_copys(chain: &[Rc<Script>], reached: &BTreeSet<String>) -> Option<String> {
    let every = || chain.iter().flat_map(|sc| sc.states.values()).flat_map(|fns| fns.iter());
    let elsewhere = |v: &str| every().any(|(n, f)| !reached.contains(n) && f.code.iter().any(|i| i.args.iter().any(|a| matches!(a, Arg::Ident(x) if x.eq_ignore_ascii_case(v)))));
    let hears_more = every().any(|(n, f)| !reached.contains(n) && n.starts_with("on") && !matches!(n.as_str(), "onload" | "oncellattach" | "oncellload") && !f.code.is_empty());
    let variable = |v: &str| chain.iter().any(|sc| sc.variables.iter().any(|x| x.name.eq_ignore_ascii_case(v)));
    for (_, f) in every().filter(|(n, _)| reached.contains(*n)) {
        for i in &f.code {
            // where the instruction writes: a call's result, an element's array, a property's object (none: another script's), else its first operand
            let to = match i.op {
                Op::CallMethod | Op::CallStatic | Op::PropGet => 2,
                Op::CallParent => 1,
                Op::Nop | Op::Jmp | Op::JmpT | Op::JmpF | Op::Return | Op::PropSet => usize::MAX,
                _ => 0,
            };
            if let Some(v) = i.args.get(to).map(Arg::s).filter(|v| variable(v) && elsewhere(v)) {
                return Some(v.trim_start_matches("::").trim_end_matches("_var").to_ascii_lowercase());
            }
            if i.op == Op::CallMethod && type_of(f, i.args[1].s(), chain).is_some_and(|t| t.eq_ignore_ascii_case("EffectShader")) {
                return Some(format!("shader {}", i.args[0].s().to_ascii_lowercase())); // (a glow on this game's 3D)
            }
            if i.op == Op::CallMethod && i.args[1].s().eq_ignore_ascii_case("self") {
                let m = i.args[0].s().to_ascii_lowercase();
                if m.starts_with("unregister") || m == "setmotiontype" || m == "gotostate" && hears_more {
                    return Some(m);
                }
            }
        }
    }
    None
}

/// The declared type of `var`: a local or parameter of `f`, else a variable of the script or its parents.
fn type_of(f: &Function, var: &str, chain: &[Rc<Script>]) -> Option<String> {
    let own = f.locals.iter().chain(f.params.iter()).find(|(n, _)| n.eq_ignore_ascii_case(var)).map(|(_, t)| t.clone());
    own.or_else(|| chain.iter().flat_map(|sc| sc.variables.iter()).find(|v| v.name.eq_ignore_ascii_case(var)).map(|v| v.ty.clone()))
}

/// Whether `m` is a function written in Papyrus on the script type `ty`.
fn scripted(vm: &mut Vm, ty: &str, m: &str) -> bool {
    !ty.is_empty() && chain_of(vm, ty).iter().any(|sc| sc.states.values().any(|fns| fns.get(m).is_some_and(|f| !f.is_native)))
}

#[derive(Default)]
pub struct Cache {
    scripts: BTreeMap<(String, Family), (bool, bool, Option<Keep>)>,
}

/// Whose the family's events of the placed reference `r` are.
pub fn hold(model: &Model, vm: &mut Vm, r: u32, fam: Family, cache: &mut Cache) -> Keep {
    let w = &model.world;
    let Some(base) = w.refs.get(&r).map(|x| x.base) else { return Keep::NotHeard };
    if !fam.sent_to(w.types.get(&base).map_or("", String::as_str)) {
        return Keep::NotHeard;
    }
    let scripts: Vec<(u32, String)> = [r, base].iter().flat_map(|o| w.scripts.get(o).cloned().unwrap_or_default().into_iter().map(|n| (*o, n))).collect();
    let mut any = false;
    for (_, n) in &scripts {
        let key = (n.to_ascii_lowercase(), fam);
        // (a placed thing's type is the reference's own property value, so a script that places is read per reference)
        let (loaded, heard, keep) = match cache.scripts.get(&key).filter(|x| x.2 != Some(Keep::Places)) {
            Some(x) => x.clone(),
            None => {
                let loaded = vm.get_script(&key.0).is_some();
                let place_ok = |var: &str| -> bool {
                    let prop = var.trim_start_matches("::").trim_end_matches("_var").to_ascii_lowercase();
                    [r, base].iter().find_map(|o| w.props.get(o)?.iter().find(|(s, _)| s.eq_ignore_ascii_case(n))?.1.iter().find(|(p, _)| p.eq_ignore_ascii_case(&prop)).map(|(_, v)| v.h.form)).is_some_and(|f| f == 0 || matches!(w.types.get(&f).map(String::as_str), Some("EXPL" | "HAZD")))
                };
                let got = if loaded { read(model, vm, &key.0, fam, &place_ok) } else { Read { keep: None, heard: false, shared: false } };
                let x = (loaded, got.heard, got.keep);
                cache.scripts.insert(key, x.clone());
                x
            }
        };
        if !loaded {
            return Keep::Unloaded;
        }
        any |= heard;
        if let Some(k) = keep.filter(|_| heard) {
            return k;
        }
    }
    if any {
        Keep::Server
    } else {
        Keep::NotHeard
    }
}

/// (r1082) The message that names them: the `hold` list's namespace and wire, as `use`.
pub const GRAPH_NAME: &str = "graph";

/// (r1082, 12-27) `SK_OWN_GRAPH_EVENTS`: on; 0, no list is told and each game's own graph event runs its own copy of the script.
pub fn graph_on() -> bool {
    std::env::var("SK_OWN_GRAPH_EVENTS").map_or(true, |v| v.trim() != "0") // (r1082, 12-27)
}

/// Whether what `script`'s OnAnimationEvent reaches, through its own functions, sets a quest's stage.
fn graph_sets_stage(vm: &mut Vm, script: &str) -> bool {
    let chain = chain_of(vm, script);
    let (mut todo, mut done) = (vec!["onanimationevent".to_string()], BTreeSet::new());
    while let Some(f) = todo.pop() {
        if !done.insert(f.clone()) {
            continue;
        }
        for func in chain.iter().flat_map(|sc| sc.states.values()).filter_map(|fns| fns.get(&f)) {
            for ins in func.code.iter().filter(|i| matches!(i.op, Op::CallMethod | Op::CallParent)) {
                let m = ins.args[0].s().to_ascii_lowercase();
                if matches!(m.as_str(), "setstage" | "setcurrentstageid") {
                    return true;
                }
                todo.push(m); // (another object's function of the same name is read too: at worst a thing more is judged below)
            }
        }
    }
    false
}

/// (r1082, 12-27; docs/design/object-scripts.md section 13) Whose the graph events (OnAnimationEvent) of the placed reference `r` are. None: no
/// script of its own sets a stage from one, so its graph is each game's own show. `Keep::Server`: one does, and the server carries all the
/// handler does, so no game runs it. Build 472: Helgen's tower wall 0006CF54, opened by the client's own "Open" (Quests.cpp kWorldEffects),
/// raised `Begin` in each game, whose copy of dragonTowerWallScript set MQ101DragonAttack 103 with the server at 50. The server's 103
/// is its own `Begin` (killmoves.rs `due_events_seated`). A stage a game reports is refused whoever set it, so nothing waits on a game's copy.
pub fn graph_hold(model: &Model, vm: &mut Vm, r: u32) -> Option<Keep> {
    let w = &model.world;
    let base = w.refs.get(&r)?.base;
    let mut scripts: Vec<String> = [r, base].iter().flat_map(|o| w.scripts.get(o).into_iter().flatten()).map(|n| n.to_ascii_lowercase()).collect();
    scripts.sort_unstable();
    scripts.dedup();
    if !scripts.iter().any(|n| graph_sets_stage(vm, n)) {
        return None;
    }
    let mode = if length_of(base).is_some() { Mode::Sized } else { Mode::Once };
    for n in &scripts {
        if vm.get_script(n).is_none() {
            return Some(Keep::Unloaded);
        }
        // (the event is dropped for the reference, so every script on it that hears one must be the server's)
        let got = read_events(model, vm, n, &["onanimationevent"], mode, &|_| false);
        if let Some(k) = got.keep.filter(|_| got.heard) {
            return Some(k);
        }
    }
    Some(Keep::Server)
}
