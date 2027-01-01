//! The Papyrus virtual machine (port of papyrus/src/Vm.cpp). Engine calls ("natives") are the world's:
//! unbound natives return a default value and are counted, so coverage can be measured per quest.

use super::pex::{self, Arg, Function, Op, Script};
use super::{lower, strtof, strtol_i32};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

/// A game object a script can be attached to: a form, or a quest alias (form = the quest).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Handle {
    pub form: u32,
    pub alias: i32,
}

impl Handle {
    pub fn form(form: u32) -> Handle {
        Handle { form, alias: -1 }
    }
}

impl Default for Handle {
    fn default() -> Self {
        Handle { form: 0, alias: -1 }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum T {
    #[default]
    None,
    Int,
    Float,
    Bool,
    Str,
    Object,
    Array,
}

pub type Array = Rc<RefCell<Vec<Value>>>;

/// A Papyrus value. Arrays are shared (Papyrus arrays are references).
#[derive(Clone, Debug, Default)]
pub struct Value {
    pub t: T,
    pub i: i32,
    pub f: f32,
    pub b: bool,
    pub s: String,
    pub h: Handle,
    pub ty: String, // object: script/form type, lower-case
    pub arr: Option<Array>,
}

impl Value {
    pub fn none() -> Value {
        Value::default()
    }
    pub fn int(v: i32) -> Value {
        Value { t: T::Int, i: v, ..Default::default() }
    }
    pub fn float(v: f32) -> Value {
        Value { t: T::Float, f: v, ..Default::default() }
    }
    pub fn boolean(v: bool) -> Value {
        Value { t: T::Bool, b: v, ..Default::default() }
    }
    pub fn str(v: impl Into<String>) -> Value {
        Value { t: T::Str, s: v.into(), ..Default::default() }
    }
    pub fn obj(h: Handle, ty: &str) -> Value {
        Value { t: T::Object, h, ty: lower(ty), ..Default::default() }
    }
    pub fn array(items: Vec<Value>) -> Value {
        Value { t: T::Array, arr: Some(Rc::new(RefCell::new(items))), ..Default::default() }
    }

    pub fn is_none(&self) -> bool {
        self.t == T::None || (self.t == T::Object && self.h.form == 0)
    }

    pub fn truthy(&self) -> bool {
        match self.t {
            T::Int => self.i != 0,
            T::Float => self.f != 0.0,
            T::Bool => self.b,
            T::Str => !self.s.is_empty(),
            T::Object => self.h.form != 0,
            T::Array => self.arr.as_ref().is_some_and(|a| !a.borrow().is_empty()),
            T::None => false,
        }
    }

    pub fn as_int(&self) -> i32 {
        match self.t {
            T::Int => self.i,
            T::Float => self.f as i32, // saturating, like arm64's conversion
            T::Bool => self.b as i32,
            T::Str => strtol_i32(&self.s),
            _ => 0,
        }
    }

    pub fn as_float(&self) -> f32 {
        match self.t {
            T::Int => self.i as f32,
            T::Float => self.f,
            T::Bool => {
                if self.b {
                    1.0
                } else {
                    0.0
                }
            }
            T::Str => strtof(&self.s),
            _ => 0.0,
        }
    }

    /// Like the C++ `ToString` (printf formats, the same 63-character limit on objects).
    pub fn to_text(&self) -> String {
        match self.t {
            T::Int => self.i.to_string(),
            T::Float => {
                let f = self.f;
                if f.is_nan() {
                    "nan".into()
                } else if f.is_infinite() {
                    if f < 0.0 { "-inf" } else { "inf" }.into()
                } else {
                    format!("{:.6}", f as f64)
                }
            }
            T::Bool => if self.b { "True" } else { "False" }.into(),
            T::Str => self.s.clone(),
            T::Object => {
                if self.h.form == 0 {
                    return "None".into();
                }
                let alias = if self.h.alias >= 0 { format!(" alias {}", self.h.alias) } else { String::new() };
                let mut s = format!("[{} <{:08X}{alias}>]", self.ty, self.h.form);
                if s.chars().count() > 63 {
                    s = s.chars().take(63).collect(); // snprintf into a 64-byte buffer
                }
                s
            }
            T::Array => format!("[array of {}]", self.arr.as_ref().map_or(0, |a| a.borrow().len())),
            T::None => "None".into(),
        }
    }
}

/// The default value of a Papyrus type ("int" -> 0, "string" -> "", objects -> None).
pub fn default_of(ty: &str) -> Value {
    match lower(ty).as_str() {
        "int" => Value::int(0),
        "float" => Value::float(0.0),
        "bool" => Value::boolean(false),
        "string" => Value::str(""),
        _ => Value::none(),
    }
}

fn equal(a: &Value, b: &Value) -> bool {
    if a.is_none() || b.is_none() {
        return a.is_none() && b.is_none();
    }
    if a.t == T::Object || b.t == T::Object {
        return a.t == b.t && a.h == b.h;
    }
    if a.t == T::Str || b.t == T::Str {
        return lower(&a.to_text()) == lower(&b.to_text()); // Papyrus string compare ignores case
    }
    if a.t == T::Float || b.t == T::Float {
        return a.as_float() == b.as_float();
    }
    if a.t == T::Array || b.t == T::Array {
        return match (&a.arr, &b.arr) {
            (Some(x), Some(y)) => Rc::ptr_eq(x, y),
            (None, None) => true,
            _ => false,
        };
    }
    a.as_int() == b.as_int()
}

fn compare(a: &Value, b: &Value) -> i32 {
    if a.t == T::Str && b.t == T::Str {
        let (x, y) = (lower(&a.s), lower(&b.s));
        return if x < y { -1 } else if x > y { 1 } else { 0 };
    }
    if a.t == T::Float || b.t == T::Float {
        let (x, y) = (a.as_float(), b.as_float());
        return if x < y { -1 } else if x > y { 1 } else { 0 };
    }
    let (x, y) = (a.as_int(), b.as_int());
    if x < y {
        -1
    } else if x > y {
        1
    } else {
        0
    }
}

const BUDGET: u64 = 2_000_000; // instructions per run before a script is declared stuck

pub struct NativeCall {
    pub cls: String,    // the defining script, e.g. "Quest"
    pub method: String, // e.g. "SetStage"
    pub self_: Value,   // None for global natives
    pub args: Vec<Value>,
}

pub struct NativeResult {
    pub ret: Value,
    pub wait: f64, // latent: suspend the calling thread this many seconds (Utility.Wait); < 0: no wait
}

impl Default for NativeResult {
    fn default() -> Self {
        NativeResult::none()
    }
}

impl NativeResult {
    pub fn ret(v: Value) -> NativeResult {
        NativeResult { ret: v, wait: -1.0 }
    }
    pub fn none() -> NativeResult {
        NativeResult { ret: Value::none(), wait: -1.0 }
    }
}

/// What the world model gives the runtime. Natives are the world's too (they act on its state), and
/// receive the VM so they can call back into scripts (SetStage runs fragments).
pub trait World {
    /// Scripts attached to an object (plugin VMAD), most specific last.
    fn scripts_on(&mut self, h: Handle) -> Vec<String>;
    /// A script property's value as set in the plugin (VMAD), if any.
    fn property_value(&mut self, h: Handle, script: &str, prop: &str) -> Option<Value>;
    /// Whether an object can be cast to a form type (e.g. "actor"); scripts are checked by the VM.
    fn is_a(&mut self, _vm: &mut Vm, _h: Handle, _ty: &str) -> bool {
        true
    }
    /// A script instance was just created (its variables and plugin properties set), e.g. to run OnInit.
    fn instance_created(&mut self, _vm: &mut Vm, _h: Handle, _script: &str) {}
    /// (mq-run round 366) The script variables of `h` whose value is the server's ledger's, not the script's own (name lower-case, as
    /// the instance holds it): set on the instance when it is made and again before every event it hears (`ensure_instance`,
    /// `send_event`). A two-state activator's `::isOpen_var` is its `act2` fact: default2StateActivator's OnLoad plays its start-up
    /// animation from isOpen, and with the placed value there the games were sent 'startRaised' for a bridge the ledger held run out.
    fn ledger_vars(&mut self, _h: Handle) -> Vec<(String, Value)> {
        Vec::new()
    }
    /// Runs the native bound to `key` ("class.method", lower-case); None if nothing is bound.
    fn native(&mut self, vm: &mut Vm, key: &str, call: &mut NativeCall) -> Option<NativeResult>;
}

#[derive(Clone, Default)]
pub struct Stats {
    pub instructions: u64,
    pub native_calls: u64,
    pub unbound: u64,
    pub errors: u64,
    pub calls: u64,
    pub unbound_by_name: BTreeMap<String, u64>,
}

#[derive(Default)]
struct Instance {
    vars: HashMap<String, Value>, // lower-case
    sent: HashMap<String, String>, // each variable as the games have it (its value at creation, then as sent)
    /// (mq-run round 233) each variable's value when `take_var_changes` last formatted it: an identical value has the same text,
    /// so it is not formatted again (the server's collect formatted every quest variable every tick: a quarter of leg 00's time)
    seen: HashMap<String, Value>,
    /// (mq-run round 306) each variable's value when the instance was created (`encode_value`): the runtime record
    /// (`vars_record`) keeps only what differs from it, and its restore (`restore_vars`) resets every variable to it first
    init: HashMap<String, String>,
    /// (round 432) a variable of this instance was written (or the instance made) since `take_var_changes` last read it through:
    /// a clean instance's variables are all as `seen` has them, so the reading passes it by. Every write to `vars` sets it (`touch`).
    dirty: bool,
}

impl Instance {
    /// The instance's variables are about to be written: `take_var_changes` reads it again.
    fn touch(&mut self) -> &mut HashMap<String, Value> {
        self.dirty = true;
        &mut self.vars
    }
}

/// (round 432) SK_PASS_VERIFY=1: `take_var_changes` reads every clean instance too and panics on a variable that is not as `seen`
/// has it (a write that did not mark its instance: the test of the dirty marks, tools/test/pass_results.py).
pub(crate) fn verify_var_marks() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_PASS_VERIFY").is_ok_and(|v| v != "0"))
}

/// Whether two values are identical (so their `to_text` is too): same type and the same bits of what the text reads.
fn same_value(a: &Value, b: &Value) -> bool {
    a.t == b.t
        && match a.t {
            T::Int => a.i == b.i,
            T::Float => a.f.to_bits() == b.f.to_bits(),
            T::Bool => a.b == b.b,
            T::Str => a.s == b.s,
            T::Object => a.h == b.h && a.ty == b.ty,
            T::None => true,
            T::Array => false,
        }
}

struct Frame {
    script: Option<Rc<Script>>,
    func: Rc<Function>,
    self_h: Handle,
    self_script: String, // the attached script (instance) this runs for
    locals: HashMap<String, Value>,
    types: HashMap<String, String>, // lower-case name -> lower-case type
    pc: usize,
    ret_dest: String, // caller's destination for our return value
}

#[derive(Default)]
struct Thread {
    stack: Vec<Frame>,
    wake_at: f64,
    wake_game: Option<f64>, // a Utility.WaitGameTime: game days passed at which it wakes (the shared clock, which can jump)
}

/// The world clock as the scripts see it (server-rs/src/clock.rs sets it): game days passed at VM time `at`, and the timescale.
/// Before any clock is set it is the server's old fake: day 0 at start, timescale 20.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GameClock {
    pub days: f64,
    pub at: f64,
    pub scale: f64,
}

impl Default for GameClock {
    fn default() -> Self {
        GameClock { days: 0.0, at: 0.0, scale: 20.0 }
    }
}

impl GameClock {
    /// Game days passed at VM time `now`.
    pub fn days_at(&self, now: f64) -> f64 {
        self.days + (now - self.at).max(0.0) * self.scale / 86400.0
    }
    /// Real seconds one game hour takes now.
    pub fn secs_per_hour(&self) -> f64 {
        3600.0 / self.scale.max(0.001)
    }
}

pub type Loader = Box<dyn FnMut(&str) -> Option<Vec<u8>>>;

pub struct Vm {
    loader: Loader,
    scripts: HashMap<String, Option<Rc<Script>>>,
    instances: HashMap<(Handle, String), Instance>,
    threads: Vec<Thread>,
    now: Rc<Cell<f64>>,
    game: Rc<Cell<GameClock>>,
    pub game_wait: Option<f64>, // set by Utility.WaitGameTime: the native's wait is in game days, not seconds
    /// Set by a native that cannot act yet (a player move behind a fade still going: natives.rs `held_move`): the call is
    /// made again when the thread wakes from the native's wait, instead of the script going on
    pub again: bool,
    /// A new script instance starts in its script's `auto state` (Papyrus), so the handlers an object script keeps in that
    /// state (OnTriggerEnter, OnActivate...) can run. Off by default: the quest runtime the live server runs today was
    /// checked against the C++ reference without it (state-less quest scripts are unaffected either way); the world host
    /// (host.rs) turns it on.
    pub auto_states: bool,
    /// (r612) A call on an object resolves to the script instance whose script *is* the value's type when the object has one
    /// (`self` is the running instance: Value::obj(self_h, self_script)), else the most derived attached script that extends it.
    /// A reference whose base attaches BlackreachLockScript and whose own record attaches AlftandBlackreachLockScript (extends it)
    /// has two instances, each with its own state; the base's instance's `GotoState(self, "busy")` / `SetOpen` on self went to the
    /// derived instance, so the base's stayed "waiting" and a second use of Alftand's lock ran it again. SK_VM_SELF_INSTANCE=0: off.
    pub self_instance: bool,
    pub stats: Stats,
    pub errors: Vec<String>, // runtime errors (Papyrus logs and continues)
    /// While a native runs: the script function that called it (its frame's instance script and function), else none. The model's
    /// SetStage names it on the stage's timeline line (`stage MQ106 25 by pf_mq106delphinetoroom_....fragment_0`): who set a stage.
    native_caller: Option<(String, Rc<Function>)>,
    /// (r494) While a native runs: its thread's root, the bottom frame's attached script and object (`native_root`).
    native_root: Option<(String, u32)>,
    /// (round 432) some instance is `dirty` (`Instance::touch`, a new instance): with none, `take_var_changes` has nothing to read
    var_dirty: bool,
    /// (r1039) the instances the last full reading left dirty because `of` did not pick them. While nothing was written since (`var_dirty`,
    /// set beside every mark), these are all the dirty ones: a reading that picks none of them has nothing to read
    var_left: Vec<Handle>,
}

impl Vm {
    pub fn new(loader: Loader) -> Vm {
        Vm { loader, scripts: HashMap::new(), instances: HashMap::new(), threads: Vec::new(), now: Rc::new(Cell::new(0.0)), game: Rc::new(Cell::new(GameClock::default())), game_wait: None, again: false, auto_states: false, self_instance: std::env::var("SK_VM_SELF_INSTANCE").map_or(true, |v| v != "0"), stats: Stats::default(), errors: Vec::new(), native_caller: None, native_root: None, var_dirty: false, var_left: Vec::new() }
    }

    /// The script function calling the native that runs now ("script.function"), or None outside a native call (the server's own call).
    pub fn native_caller(&self) -> Option<String> {
        self.native_caller.as_ref().map(|(s, f)| format!("{s}.{}", f.name))
    }

    /// (r494) The root of the thread calling the native that runs now: the attached script (lower case) and object of the function
    /// the thread was started with (`call`: a stage, scene or package fragment, an event). A thread keeps its stack through a latent
    /// wait (Utility.Wait), so a fragment that resumes is still its root. None outside a native call (the server's own call).
    pub fn native_root(&self) -> Option<(String, u32)> {
        self.native_root.clone()
    }

    /// Script variables changed since their instance was created (or since last taken), for the objects
    /// `of` picks: (object, script, variable, value). The games' copies of those scripts start from the
    /// same values, so only changes need to reach them. Arrays aren't sent.
    pub fn take_var_changes(&mut self, of: impl Fn(Handle) -> bool) -> Vec<(Handle, String, String, Value)> {
        let mut out = Vec::new();
        let verify = verify_var_marks();
        if !self.var_dirty && !verify && !self.var_left.iter().any(|&h| of(h)) {
            return out; // (round 432: no variable written since every instance was read)
        }
        let mut left = Vec::new(); // order-insensitive: only asked whether any is picked
        // order-insensitive: each instance's reading is its own (its dirty mark, seen, sent); `left` is a set; `out` is sorted below
        for ((h, script), inst) in self.instances.iter_mut() {
            if !of(*h) {
                left.extend(inst.dirty.then_some(*h)); // (not this reading's: still to be read by one that picks it)
                continue;
            }
            if !inst.dirty {
                if verify {
                    for (name, v) in inst.vars.iter().filter(|(_, v)| v.t != T::Array) { // order-insensitive: a check of each variable; only its failure message could differ
                        assert!(inst.seen.get(name).is_some_and(|w| same_value(v, w)), "SK_PASS_VERIFY: {script}.{name} on {:08X}/{} changed without its instance marked", h.form, h.alias);
                    }
                }
                continue;
            }
            inst.dirty = false;
            // order-insensitive: each name is read on its own; `out` is sorted below
            for (name, v) in &inst.vars {
                if v.t == T::Array {
                    continue;
                }
                if inst.seen.get(name).is_some_and(|w| same_value(v, w)) {
                    continue;
                }
                inst.seen.insert(name.clone(), v.clone());
                let text = v.to_text();
                if inst.sent.get(name) != Some(&text) {
                    inst.sent.insert(name.clone(), text);
                    out.push((*h, script.clone(), name.clone(), v.clone()));
                }
            }
        }
        self.var_dirty = false;
        self.var_left = left;
        out.sort_by(|a, b| (a.0.form, a.0.alias, &a.1, &a.2).cmp(&(b.0.form, b.0.alias, &b.1, &b.2)));
        out
    }

    /// A quest's own Conditional scripts' numeric variables as they are right now (GetVMQuestVariable conditions: the
    /// engine reads only scripts with the Conditional flag, docs/re/AI.md 9.4).
    /// (round 468) One entry per variable name, sorted by name; a name two Conditional scripts declare has the value
    /// `conditional_var` reads (the first script by name), not whichever instance the map happened to visit last.
    pub fn quest_vars(&self, quest: u32) -> Vec<(String, f32)> {
        // order-insensitive: the instances are sorted by script name before they are read
        let mut found: Vec<(&String, &Instance)> = self.instances.iter().filter(|((h, s), _)| h.form == quest && h.alias < 0 && self.is_conditional(s)).map(|((_, s), i)| (s, i)).collect();
        found.sort_by(|a, b| a.0.cmp(b.0));
        let mut out: BTreeMap<String, f32> = BTreeMap::new();
        for (_, inst) in found {
            // order-insensitive: each name is kept once (the first script's), and `out` is a BTreeMap
            for (name, v) in &inst.vars {
                let x = match v.t {
                    T::Int => v.i as f32,
                    T::Float => v.f,
                    T::Bool => v.b as i32 as f32,
                    _ => continue,
                };
                out.entry(name.clone()).or_insert(x);
            }
        }
        out.into_iter().collect()
    }

    fn is_conditional(&self, script: &str) -> bool {
        self.scripts.get(&lower(script)).and_then(|s| s.as_ref()).is_some_and(|s| s.conditional)
    }

    /// GetVMQuestVariable / GetVMScriptVariable (SkyrimVR.exe 0x1402E7700, docs/re/AI.md 9.4): the first of `form`'s
    /// attached Conditional scripts whose class (or a parent) has the variable gives its value: Int as float, Float,
    /// Bool 1/0, any other type 0. None when no such script has it (the engine then answers 0). The engine visits the
    /// scripts in its attach order; here they are visited by script name (deterministic; the two differ only for an
    /// object with two Conditional scripts that both declare the variable).
    pub fn conditional_var(&self, form: u32, name: &str) -> Option<f32> {
        let key = lower(name);
        // order-insensitive: sorted by script name on the next line
        let mut found: Vec<(&String, &Instance)> = self.instances.iter().filter(|((h, s), _)| h.form == form && h.alias < 0 && self.is_conditional(s)).map(|((_, s), i)| (s, i)).collect();
        found.sort_by(|a, b| a.0.cmp(b.0));
        for (_, inst) in found {
            if let Some(v) = inst.vars.get(&key) {
                return Some(match v.t {
                    T::Int => v.i as f32,
                    T::Float => v.f,
                    T::Bool => {
                        if v.b {
                            1.0
                        } else {
                            0.0
                        }
                    }
                    _ => 0.0,
                });
            }
        }
        None
    }

    /// (r586) The current state (`GotoState`'s, lower-case; "" before any) of each script on reference `form` (not its aliases'), sorted
    /// by script name: a puzzle pillar's face is its script's `positionNN` (server-rs puzzles.rs).
    pub fn states_of(&self, form: u32) -> Vec<(String, String)> {
        // order-insensitive: sorted on the next line
        let mut out: Vec<(String, String)> = self
            .instances
            .iter()
            .filter(|((h, _), _)| h.form == form && h.alias < 0)
            .map(|((_, s), i)| (s.clone(), i.vars.get("::state").map_or(String::new(), |v| lower(&v.s))))
            .collect();
        out.sort();
        out
    }

    /// (r1102) Every script instance on a reference itself (no alias's), with the state it is in: (reference, script, state), in the keys' order.
    pub fn reference_states(&self) -> Vec<(u32, String, String)> {
        let state = |k: &(Handle, String)| self.instances[k].vars.get("::state").map_or(String::new(), |v| lower(&v.s));
        self.instance_keys().iter().filter(|(h, _)| h.form != 0 && h.alias < 0).map(|k| (k.0.form, k.1.clone(), state(k))).collect()
    }

    /// (r1102) Every script instance's key, sorted.
    fn instance_keys(&self) -> Vec<(Handle, String)> {
        let mut out: Vec<(Handle, String)> = self.instances.keys().cloned().collect(); // order-insensitive: sorted on the next line
        out.sort_by(|a, b| (a.0.form, a.0.alias, &a.1).cmp(&(b.0.form, b.0.alias, &b.1)));
        out
    }

    /// A specific reference script's bool, without merging names shared by two instances.
    pub fn script_bool(&self, form: u32, script: &str, name: &str) -> Option<bool> {
        let v = self.instances.get(&(Handle::form(form), lower(script)))?.vars.get(name)?;
        (v.t == T::Bool).then_some(v.b)
    }

    /// (r955) The reference an object variable `name` (lower-case key, as `script_int`) of script `script` (lower-case) on `form` holds; 0: None.
    pub fn script_ref(&self, form: u32, script: &str, name: &str) -> Option<u32> {
        let v = self.instances.get(&(Handle::form(form), lower(script)))?.vars.get(name)?;
        (v.t == T::Object).then_some(v.h.form)
    }

    /// (r610) An int variable `name` (lower-case key as the VM stores it, e.g. `currentpos` or a property's `::currentpos_var`) of the
    /// script `script` (lower-case) on reference `form`; None when that script or variable is not there.
    pub fn script_int(&self, form: u32, script: &str, name: &str) -> Option<i32> {
        // (tests/map_order.rs flagged the bare `find` that stood here: red since r610, build 416, unseen until the proof ran every server
        // test binary on 2026-12-11. One instance matches in practice: a reference's own handle holds a script once.)
        // order-insensitive: of the matching instances the one with the smallest key is taken, whatever order the map yields them in
        self.instances.iter()
            .filter(|((h, s), _)| h.form == form && h.alias < 0 && lower(s) == script)
            .min_by(|a, b| (a.0.0.alias, &a.0.1).cmp(&(b.0.0.alias, &b.0.1)))
            .and_then(|(_, i)| i.vars.get(name))
            .map(|v| v.i)
    }

    /// (mq-run round 383) `conditional_var` for each wanted (form, variable) whose form has a script instance: one pass over the
    /// instances for the forms, then the engine's read for those. A pair no Conditional script has is left out.
    pub fn conditional_vars_of(&self, wanted: &[(u32, String)]) -> Vec<((u32, String), f32)> {
        if wanted.is_empty() {
            return Vec::new();
        }
        let forms: std::collections::BTreeSet<u32> = wanted.iter().map(|w| w.0).collect();
        // order-insensitive: into a BTreeSet
        let live: std::collections::BTreeSet<u32> = self.instances.keys().filter(|(h, _)| h.alias < 0 && forms.contains(&h.form)).map(|(h, _)| h.form).collect();
        wanted.iter().filter(|w| live.contains(&w.0)).filter_map(|w| self.conditional_var(w.0, &w.1).map(|v| (w.clone(), v))).collect()
    }

    /// (mq-run round 153, tests) Sets variable `name` on `form`'s attached scripts that declare it (a quest's script variable, as a
    /// dialogue fragment sets it: MQ203's bMeetAtKarthspire). Returns how many instances had it.
    pub fn set_script_var(&mut self, form: u32, name: &str, v: Value) -> usize {
        let key = lower(name);
        let mut n = 0;
        self.var_dirty = true;
        // order-insensitive: the same value into each instance; the count commutes
        for ((h, _), inst) in self.instances.iter_mut().filter(|((h, _), _)| h.form == form && h.alias < 0) {
            let _ = h;
            if let Some(slot) = inst.touch().get_mut(&key) {
                *slot = v.clone();
                n += 1;
            }
        }
        n
    }

    /// (r1122, server-rs story.rs `disabled_box_empty_on`) Nobody is in trigger `form` any more, and no script runs to say so: each of its
    /// scripts that counts who is in it (defaultOnEnter and its kin: `targetCountCurrent`, `bAllTargetsInTrigger`) reads nobody, if it
    /// would have heard a leave in the state it is in. One that switched its own box off when it was full (`disableWhenDone`: state
    /// "hasBeenTriggered", which has no OnTriggerLeave) keeps its answer: it was full, and what waits for that must still see it.
    /// Returns how many scripts were emptied.
    pub fn empty_trigger(&mut self, w: &mut dyn World, form: u32) -> usize {
        const COUNT: &str = "targetcountcurrent";
        const FULL: &str = "::balltargetsintrigger_var";
        let counts = |i: &Instance| i.vars.get(COUNT).is_some_and(|v| v.i != 0) || i.vars.get(FULL).is_some_and(|v| v.b);
        let mut keys: Vec<(Handle, String)> = self
            .instances
            .iter()
            .filter(|((h, _), i)| h.form == form && h.alias < 0 && i.vars.contains_key(COUNT) && i.vars.contains_key(FULL) && counts(i))
            .map(|(k, _)| k.clone())
            .collect();
        keys.sort_by(|a, b| a.1.cmp(&b.1)); // (order-insensitive: sorted here)
        keys.retain(|(h, s)| self.find(w, s, Some(*h), "OnTriggerLeave").is_some());
        for k in &keys {
            let Some(i) = self.instances.get_mut(k) else { continue };
            let vars = i.touch();
            vars.insert(COUNT.to_string(), Value::int(0));
            vars.insert(FULL.to_string(), Value::boolean(false));
            self.var_dirty = true;
        }
        keys.len()
    }

    /// (mq-run round 226) Sets a script instance's variable as the campaign's start save has it (savefile.rs `read_papyrus`): the
    /// instance (`h`, `script`) is made if the VM has none yet (`ensure_instance`: declared initial values and auto properties; a quest's
    /// gets no OnInit there), then the variable set when the script's chain declares it (a variable, or an auto property's
    /// `::Name_var`). False when the script does not load or does not declare it.
    pub fn seed_var(&mut self, w: &mut dyn World, h: Handle, script: &str, name: &str, v: Value) -> bool {
        let key = lower(name);
        let (mut cls, mut declared) = (lower(script), false);
        for _ in 0..32 {
            if cls.is_empty() {
                break;
            }
            let Some(s) = self.get_script(&cls) else { break };
            declared |= s.variables.iter().any(|x| lower(&x.name) == key) || s.properties.iter().any(|p| p.is_auto && lower(&p.auto_var) == key);
            cls = lower(&s.parent);
        }
        if !declared {
            return false;
        }
        let k = self.ensure_instance(w, h, script);
        self.var_dirty = true;
        self.instances.get_mut(&k).map(|i| i.touch().insert(key, v)).is_some()
    }

    /// (mq-run round 306) The script variables that differ from their instance's creation values, one line each for the campaign's
    /// runtime record (story.rs `runtime_record`): `var <form> <alias> <script> <variable> <value>` (`encode_value`: typed, exact,
    /// arrays included), sorted. Each instance's `::state` is a variable here too.
    pub fn vars_record(&self) -> Vec<String> {
        let mut out = Vec::new();
        // order-insensitive: `out` is sorted below
        let mut e = String::new(); // (r1039: one buffer: the record is written every story save, and nearly every value is the one it was made with)
        for ((h, script), inst) in &self.instances {
            // order-insensitive: `out` is sorted below, and the buffer is cleared for each
            for (name, v) in &inst.vars {
                e.clear();
                encode_value_into(v, &mut e);
                if inst.init.get(name) != Some(&e) {
                    out.push(format!("var {:08X} {} {} {} {e}", h.form, h.alias, script, name));
                }
            }
        }
        out.sort();
        out
    }

    /// (mq-run round 306) The runtime record's variables made authoritative: every existing instance's variables go back to their
    /// creation values (so a variable a restore's re-read set, that the live run had set back, is undone), then each `var` line is
    /// set (its instance created when missing). Returns (set, refused lines).
    pub fn restore_vars(&mut self, w: &mut dyn World, lines: &[String]) -> (usize, Vec<String>) {
        self.var_dirty = true;
        // order-insensitive: each instance is reset on its own, to its own creation values
        for inst in self.instances.values_mut() {
            inst.dirty = true;
            let init: Vec<(String, Value)> = inst.init.iter().filter_map(|(n, e)| decode_value(e).map(|v| (n.clone(), v))).collect(); // order-insensitive: inserted back into a map by name
            let keep = inst.init.clone();
            inst.vars.retain(|n, _| keep.contains_key(n)); // order-insensitive: a filter
            for (n, v) in init {
                inst.vars.insert(n, v);
            }
        }
        self.restore_var_lines(w, lines)
    }

    /// (r656) Every script instance the VM holds, one `vinst <form> <alias> <script>` line each, sorted: the runtime record names the
    /// instances it speaks for, so a restore can tell "at its creation value" (named, no `var` line) from "the record never had it".
    pub fn instances_record(&self) -> Vec<String> {
        let mut out: Vec<String> = self.instance_keys().iter().map(|(h, s)| format!("vinst {:08X} {} {}", h.form, h.alias, s)).collect();
        out.sort();
        out
    }

    /// (r656, SK_RUNTIME_RECORD_WINS) `restore_vars` item by item: only the instances the record names (`named`: (form, alias, script)
    /// from its `vinst` and `var` lines) go back to their creation values before the record's lines are set; every other instance (one
    /// the record never had: made since by the saves' seed or a seeded quest's start) keeps what it holds. Returns (set, refused lines,
    /// variables of named instances whose value the record changed, unnamed instances kept, their variables off their creation value).
    pub fn restore_vars_named(&mut self, w: &mut dyn World, lines: &[String], named: &std::collections::BTreeSet<(u32, i32, String)>) -> (usize, Vec<String>, usize, usize, usize) {
        self.var_dirty = true;
        let is_named = |h: &Handle, s: &String| named.contains(&(h.form, h.alias, s.clone()));
        // the named instances' values before, to count what the record changed (order-insensitive: looked up by key below)
        let before: HashMap<(Handle, String, String), String> =
            self.instances.iter().filter(|((h, s), _)| is_named(h, s)).flat_map(|((h, s), i)| i.vars.iter().map(move |(n, v)| ((*h, s.clone(), n.clone()), encode_value(v)))).collect(); // order-insensitive: a map by key
        let (mut kept, mut kept_vars) = (0, 0);
        // order-insensitive: each instance is reset (or kept) on its own; the counts are sums
        for ((h, s), inst) in self.instances.iter_mut() {
            if !is_named(h, s) {
                kept += 1;
                kept_vars += inst.vars.iter().filter(|(n, v)| inst.init.get(*n) != Some(&encode_value(v))).count(); // order-insensitive: a count
                continue;
            }
            inst.dirty = true;
            let init: Vec<(String, Value)> = inst.init.iter().filter_map(|(n, e)| decode_value(e).map(|v| (n.clone(), v))).collect(); // order-insensitive: inserted back into a map by name
            let keep = inst.init.clone();
            inst.vars.retain(|n, _| keep.contains_key(n)); // order-insensitive: a filter
            for (n, v) in init {
                inst.vars.insert(n, v);
            }
        }
        let (set, bad) = self.restore_var_lines(w, lines);
        // order-insensitive: a count
        let changed = before.iter().filter(|((h, s, n), e)| self.instances.get(&(*h, s.clone())).and_then(|i| i.vars.get(n)).map(encode_value).as_ref() != Some(*e)).count();
        (set, bad, changed, kept, kept_vars)
    }

    /// (r1037, model.rs `renumber_kept`) Two references exchange their numbers: the scripts on each, and every variable that names one.
    pub fn swap_refs(&mut self, a: u32, b: u32) {
        fn put(v: &mut Value, a: u32, b: u32, depth: u8) {
            if v.t == T::Object && (v.h.form == a || v.h.form == b) {
                v.h.form = if v.h.form == a { b } else { a };
            }
            if let Some(items) = v.arr.as_ref().filter(|_| depth < 4) {
                items.borrow_mut().iter_mut().for_each(|x| put(x, a, b, depth + 1));
            }
        }
        // (an array two variables share is put once: the second pass would put it back)
        let mut seen: Vec<Array> = Vec::new();
        // order-insensitive: each variable is written on its own
        for i in self.instances.values_mut() {
            for v in i.vars.values_mut() {
                if let Some(arr) = v.arr.clone() {
                    if seen.iter().any(|x| Rc::ptr_eq(x, &arr)) {
                        continue;
                    }
                    seen.push(arr);
                }
                put(v, a, b, 0);
            }
            i.dirty = true;
        }
        // order-insensitive: moved by key
        let theirs: Vec<(Handle, String)> = self.instances.keys().filter(|(h, _)| h.form == a || h.form == b).cloned().collect();
        let moved: Vec<_> = theirs.into_iter().filter_map(|k| self.instances.remove(&k).map(|i| (k, i))).collect();
        for ((h, s), i) in moved {
            self.instances.insert((Handle { form: if h.form == a { b } else { a }, alias: h.alias }, s), i);
        }
        self.var_dirty = true;
    }

    /// The `var` lines set (each instance made when missing), for `restore_vars` and `restore_vars_named`. Returns (set, refused lines).
    fn restore_var_lines(&mut self, w: &mut dyn World, lines: &[String]) -> (usize, Vec<String>) {
        let (mut set, mut bad) = (0, Vec::new());
        for l in lines {
            let t: Vec<&str> = l.splitn(6, ' ').collect();
            let parsed = match t[..] {
                ["var", form, alias, script, name, val] => u32::from_str_radix(form, 16).ok().zip(alias.parse::<i32>().ok()).zip(decode_value(val)).map(|((form, alias), v)| (Handle { form, alias }, script, name, v)),
                _ => None,
            };
            let Some((h, script, name, v)) = parsed else {
                bad.push(l.clone());
                continue;
            };
            let k = self.ensure_instance(w, h, script);
            if let Some(i) = self.instances.get_mut(&k) {
                i.touch().insert(name.to_string(), v);
                set += 1;
            } else {
                bad.push(l.clone());
            }
        }
        (set, bad)
    }

    pub fn now(&self) -> f64 {
        self.now.get()
    }
    /// The world clock the scripts read, shared with the model (conditions, timers).
    pub fn game_clock(&self) -> Rc<Cell<GameClock>> {
        self.game.clone()
    }
    pub fn set_game_clock(&mut self, c: GameClock) {
        self.game.set(c);
    }
    /// Game days passed now (Utility.GetCurrentGameTime).
    pub fn game_days(&self) -> f64 {
        self.game.get().days_at(self.now())
    }
    fn asleep(&self, t: &Thread) -> bool {
        t.wake_at > self.now() || t.wake_game.is_some_and(|g| g > self.game_days())
    }
    /// The clock, shared so the world model can read the time (GetCurrentTime conditions) without the VM.
    pub fn clock(&self) -> Rc<Cell<f64>> {
        self.now.clone()
    }
    pub fn idle(&self) -> bool {
        self.threads.is_empty()
    }
    /// Drops all script instances and threads (a fresh world); loaded scripts stay cached.
    pub fn reset(&mut self) {
        self.instances.clear();
        self.threads.clear();
    }

    pub fn get_script(&mut self, name: &str) -> Option<Rc<Script>> {
        let key = lower(name);
        if let Some(s) = self.scripts.get(&key) {
            return s.clone();
        }
        let mut s = None;
        if let Some(bytes) = (self.loader)(&key) {
            match pex::load(&bytes) {
                Ok(script) => s = Some(Rc::new(script)),
                Err(e) => self.errors.push(format!("load {key}: {e}")),
            }
        }
        self.scripts.insert(key, s.clone());
        s
    }

    /// (r933) Reads `name`'s script and its parents' now, so no later event waits for the disk. One that is missing or does not load is
    /// left alone: its first use says so, as without this. Returns how many were read.
    pub fn preload(&mut self, name: &str) -> usize {
        let (mut n, mut key) = (0, lower(name));
        while !key.is_empty() && !self.scripts.contains_key(&key) {
            let Some(Ok(s)) = (self.loader)(&key).map(|b| pex::load(&b)) else { break };
            let parent = lower(&s.parent);
            self.scripts.insert(key, Some(Rc::new(s)));
            n += 1;
            key = parent;
        }
        n
    }

    /// (r1122) The scripts asked for so far, read once each (a test's: which question still goes to the disk).
    pub fn scripts_asked(&self) -> usize {
        self.scripts.len()
    }

    pub fn extends(&mut self, script: &str, ty: &str) -> bool {
        let want = lower(ty);
        let mut cls = lower(script);
        for _ in 0..32 {
            if cls.is_empty() {
                break;
            }
            if cls == want {
                return true;
            }
            match self.get_script(&cls) {
                Some(s) => cls = lower(&s.parent),
                None => return false,
            }
        }
        false
    }

    fn instance_script_for(&mut self, w: &mut dyn World, h: Handle, ty: &str) -> String {
        let scripts = w.scripts_on(h);
        if self.self_instance {
            let want = lower(ty);
            if let Some(s) = scripts.iter().find(|s| lower(s) == want) {
                return lower(s); // (r612) the instance of exactly that script: `self`'s own
            }
        }
        for s in scripts.iter().rev() {
            if self.extends(s, ty) {
                return lower(s);
            }
        }
        String::new()
    }

    /// Makes sure the instance exists (variables of the whole script chain, then auto properties filled
    /// from the plugin), telling the world when it's new.
    fn ensure_instance(&mut self, w: &mut dyn World, h: Handle, script: &str) -> (Handle, String) {
        let key = (h, lower(script));
        if self.instances.contains_key(&key) {
            return key;
        }
        let mut inst = Instance::default();
        let mut cls = key.1.clone();
        for _ in 0..32 {
            if cls.is_empty() {
                break;
            }
            let Some(s) = self.get_script(&cls) else { break };
            for v in &s.variables {
                let init = match &v.initial {
                    Arg::Int(i) => Value::int(*i),
                    Arg::Float(f) => Value::float(*f),
                    Arg::Bool(b) => Value::boolean(*b),
                    Arg::Str(t) => Value::str(t.clone()),
                    _ => default_of(&v.ty),
                };
                inst.vars.entry(lower(&v.name)).or_insert(init);
            }
            for p in &s.properties {
                if !p.is_auto {
                    continue;
                }
                if let Some(mut val) = w.property_value(h, &key.1, &p.name) {
                    if val.t == T::Object && val.ty.is_empty() {
                        val.ty = lower(&p.ty);
                    }
                    if val.t == T::Array {
                        if let Some(arr) = &val.arr {
                            // the instance's own copy, elements typed as declared ("Actor[]")
                            let elem = lower(p.ty.split("[]").next().unwrap_or(""));
                            let mut items = arr.borrow().clone();
                            for e in items.iter_mut() {
                                if e.t == T::Object && e.ty.is_empty() {
                                    e.ty = elem.clone();
                                }
                            }
                            val.arr = Some(Rc::new(RefCell::new(items)));
                        }
                    }
                    inst.vars.insert(lower(&p.auto_var), val);
                }
            }
            cls = lower(&s.parent);
        }
        if self.auto_states {
            // the instance starts in the first auto state up its script chain
            let mut cls = key.1.clone();
            for _ in 0..32 {
                let Some(s) = self.get_script(&cls) else { break };
                if !s.auto_state.is_empty() {
                    inst.vars.insert("::state".to_string(), Value::str(s.auto_state.clone()));
                    break;
                }
                cls = lower(&s.parent);
                if cls.is_empty() {
                    break;
                }
            }
        }
        // (round 366) the ledger's word over the plugin's (`World::ledger_vars`), where the script declares the variable
        for (name, v) in w.ledger_vars(h) {
            if let Some(slot) = inst.vars.get_mut(&name) {
                *slot = v;
            }
        }
        // order-insensitive: collected into maps
        inst.sent = inst.vars.iter().filter(|(_, v)| v.t != T::Array).map(|(n, v)| (n.clone(), v.to_text())).collect();
        inst.init = inst.vars.iter().map(|(n, v)| (n.clone(), encode_value(v))).collect();
        inst.seen.clear();
        inst.dirty = true; // (nothing of it is seen yet)
        self.var_dirty = true;
        self.instances.insert(key.clone(), inst);
        w.instance_created(self, h, &key.1);
        key
    }

    fn find(&mut self, w: &mut dyn World, start: &str, h: Option<Handle>, method: &str) -> Option<(Rc<Function>, String)> {
        let method = lower(method);
        let mut state = String::new();
        if let Some(h) = h {
            // the instance's current state ("::State" is the compiler-generated state variable)
            let key = self.ensure_instance(w, h, start);
            if let Some(v) = self.instances.get(&key).and_then(|i| i.vars.get("::state")) {
                state = lower(&v.s);
            }
        }
        let mut cls = lower(start);
        for _ in 0..32 {
            if cls.is_empty() {
                break;
            }
            let s = self.get_script(&cls)?;
            for st in [state.as_str(), ""] {
                let Some(fns) = s.states.get(st) else { continue };
                if let Some(f) = fns.get(&method) {
                    return Some((f.clone(), s.name.clone()));
                }
                if st.is_empty() {
                    break;
                }
            }
            cls = lower(&s.parent);
        }
        None
    }

    fn make_frame(&mut self, script: Option<Rc<Script>>, func: Rc<Function>, self_h: Handle, self_script: &str, args: &[Value]) -> Frame {
        let mut f = Frame {
            script,
            func: func.clone(),
            self_h,
            self_script: lower(self_script),
            locals: HashMap::new(),
            types: HashMap::new(),
            pc: 0,
            ret_dest: String::new(),
        };
        for (k, (name, ty)) in func.params.iter().enumerate() {
            let name = lower(name);
            f.types.insert(name.clone(), lower(ty));
            f.locals.insert(name, args.get(k).cloned().unwrap_or_else(|| default_of(ty)));
        }
        // order-insensitive: `func.locals` is the function's Vec, not a Frame's map
        for (n, t) in &func.locals {
            f.types.insert(lower(n), lower(t));
            f.locals.insert(lower(n), default_of(t));
        }
        let mut cls = f.self_script.clone(); // instance variable types, for casts into them
        for _ in 0..32 {
            if cls.is_empty() {
                break;
            }
            let Some(s) = self.get_script(&cls) else { break };
            for v in &s.variables {
                f.types.entry(lower(&v.name)).or_insert_with(|| lower(&v.ty));
            }
            cls = lower(&s.parent);
        }
        f
    }

    #[allow(clippy::too_many_arguments)]
    fn push_call(&mut self, w: &mut dyn World, t: &mut Thread, self_v: &Value, start_type: &str, method: &str, args: Vec<Value>, dest: &str,
        parent_only: bool, from_script: &str) -> bool {
        self.stats.calls += 1;
        let is_object = self_v.t == T::Object && self_v.h.form != 0;
        let inst_script = if is_object { self.instance_script_for(w, self_v.h, start_type) } else { String::new() };
        let mut start = if inst_script.is_empty() { lower(start_type) } else { inst_script.clone() };
        if parent_only {
            start = self.get_script(from_script).map_or(String::new(), |s| lower(&s.parent));
        }
        let handle = (is_object && !inst_script.is_empty()).then_some(self_v.h);
        let Some((func, owner)) = self.find(w, &start, handle, method) else { return false };
        if func.is_native {
            self.stats.native_calls += 1;
            let mut call = NativeCall { cls: owner.clone(), method: func.name.clone(), self_: self_v.clone(), args };
            let key = lower(&format!("{owner}.{}", func.name));
            let mut ret = default_of(&func.return_type);
            let outer = self.native_caller.take(); // (a native that calls back into scripts: restored after)
            let outer_root = self.native_root.take();
            self.native_caller = t.stack.last().map(|f| (f.self_script.clone(), f.func.clone()));
            self.native_root = t.stack.first().map(|f| (f.self_script.clone(), f.self_h.form));
            let result = w.native(self, &key, &mut call);
            self.native_caller = outer;
            self.native_root = outer_root;
            match result {
                None => {
                    self.stats.unbound += 1;
                    *self.stats.unbound_by_name.entry(format!("{owner}.{}", func.name)).or_insert(0) += 1;
                }
                Some(r) => {
                    if r.ret.t != T::None {
                        ret = r.ret;
                    }
                    if r.wait >= 0.0 {
                        // (r633) a latent wait always yields: Utility.Wait(0) (and any wait shorter than a tick) suspends the thread to
                        // a later tick, as the engine's latent natives suspend the stack to a later frame. Before, a wait of 0 ran on
                        // in the same tick, so WordWallTriggerScript.onUpdate's `while iInTrigger > 0 ... Utility.Wait(0)` spun until
                        // the instruction budget stopped it inside StartFX (no word wall ever finished on the server; leg 03's boss
                        // slept). SK_VM_WAIT_YIELDS=0: as before.
                        let least = if wait_yields() { WAIT_LEAST } else { 0.0 };
                        t.wake_at = self.now() + r.wait.max(least);
                        t.wake_game = self.game_wait.take().map(|d| self.game_days() + d);
                    }
                    if std::mem::take(&mut self.again) {
                        // (the caller's frame is on top, its pc past this call: back one, so the call runs again on waking)
                        if let Some(top) = t.stack.last_mut() {
                            top.pc = top.pc.saturating_sub(1);
                        }
                        return true;
                    }
                }
            }
            if !dest.is_empty() {
                if let Some(mut top) = t.stack.pop() {
                    self.write(w, &mut top, dest, ret);
                    t.stack.push(top);
                }
            }
            return true;
        }
        let script = self.get_script(&owner);
        let self_script = if inst_script.is_empty() { owner.clone() } else { inst_script };
        let mut f = self.make_frame(script, func, self_v.h, &self_script, &args);
        f.ret_dest = dest.to_string();
        t.stack.push(f);
        true
    }

    fn read(&mut self, w: &mut dyn World, f: &mut Frame, a: &Arg) -> Value {
        let name = match a {
            Arg::Int(i) => return Value::int(*i),
            Arg::Float(x) => return Value::float(*x),
            Arg::Bool(b) => return Value::boolean(*b),
            Arg::Str(s) => return Value::str(s.clone()),
            Arg::None => return Value::none(),
            Arg::Ident(s) => lower(s),
        };
        if name == "self" {
            return Value::obj(f.self_h, &f.self_script);
        }
        if name == "::nonevar" {
            return Value::none();
        }
        if let Some(v) = f.locals.get(&name) {
            return v.clone();
        }
        let key = self.ensure_instance(w, f.self_h, &f.self_script);
        if let Some(v) = self.instances.get(&key).and_then(|i| i.vars.get(&name)) {
            return v.clone();
        }
        if name == "::state" {
            // implicit: every script has a current state, "" until GotoState
            return Value::str("");
        }
        self.error(f, &format!("unknown identifier {}", a.s()));
        Value::none()
    }

    fn write(&mut self, w: &mut dyn World, f: &mut Frame, name: &str, v: Value) {
        let name = lower(name);
        if name.is_empty() || name == "::nonevar" {
            return;
        }
        if let Some(slot) = f.locals.get_mut(&name) {
            *slot = v;
            return;
        }
        let key = self.ensure_instance(w, f.self_h, &f.self_script);
        self.var_dirty = true;
        self.instances.get_mut(&key).unwrap().touch().insert(name, v);
    }

    /// Where a variable's value came from, for error messages ("GetReference() on ::Alias_Boss_var"):
    /// the last instruction before `before` that wrote it, followed back through temporaries and locals
    /// (script variables and properties are named as they are).
    fn origin(f: &Frame, var: &str, before: usize, depth: i32) -> String {
        let lv = lower(var);
        if depth > 6 || lv == "self" || (lv.starts_with("::") && !lv.starts_with("::temp")) {
            return var.to_string();
        }
        let code = &f.func.code;
        let mut k = before.min(code.len());
        while k > 0 {
            k -= 1;
            let a = &code[k].args;
            let writes = |i: usize| i < a.len() && lower(a[i].s()) == lv;
            match code[k].op {
                Op::Assign | Op::Cast => {
                    if writes(0) {
                        return if a.len() > 1 { Self::origin(f, a[1].s(), k, depth + 1) } else { var.to_string() };
                    }
                }
                Op::CallMethod => {
                    if writes(2) {
                        return format!("{}() on {}", a[0].s(), Self::origin(f, a[1].s(), k, depth + 1));
                    }
                }
                Op::CallStatic => {
                    if writes(2) {
                        return format!("{}.{}()", a[0].s(), a[1].s());
                    }
                }
                Op::PropGet => {
                    if writes(2) {
                        return format!("{}.{}", Self::origin(f, a[1].s(), k, depth + 1), a[0].s());
                    }
                }
                Op::ArrayGetElement => {
                    if writes(0) {
                        return format!("{}[]", Self::origin(f, a[1].s(), k, depth + 1));
                    }
                }
                _ => {}
            }
        }
        var.to_string() // a parameter, or set before this point in a loop
    }

    fn self_id(f: &Frame) -> String {
        if f.self_h.alias >= 0 {
            format!("{:08X}:{}", f.self_h.form, f.self_h.alias)
        } else {
            format!("{:08X}", f.self_h.form)
        }
    }

    fn error(&mut self, f: &Frame, msg: &str) {
        self.stats.errors += 1;
        if self.errors.len() < 1000 {
            let script = f.script.as_ref().map_or("?".to_string(), |s| s.name.clone());
            self.errors.push(format!("{script}.{}: {msg}", f.func.name));
        }
    }

    fn ret(&mut self, w: &mut dyn World, t: &mut Thread, v: Value) {
        let done = t.stack.pop().unwrap();
        if !done.ret_dest.is_empty() {
            if let Some(mut top) = t.stack.pop() {
                self.write(w, &mut top, &done.ret_dest, v);
                t.stack.push(top);
            }
        }
    }

    fn run(&mut self, w: &mut dyn World, t: &mut Thread) {
        let mut budget = BUDGET;
        while !t.stack.is_empty() {
            if self.asleep(t) {
                return; // latent native: resume on a later tick
            }
            t.wake_game = None;
            budget -= 1;
            if budget == 0 {
                let f = t.stack.last().unwrap();
                self.error(f, "script exceeded its instruction budget (stuck loop?); thread stopped");
                t.stack.clear();
                return;
            }
            let mut f = t.stack.pop().unwrap();
            let func = f.func.clone();
            if f.pc >= func.code.len() {
                t.stack.push(f);
                self.ret(w, t, default_of(&func.return_type));
                continue;
            }
            let ins = &func.code[f.pc];
            f.pc += 1;
            self.stats.instructions += 1;
            let a = &ins.args;
            let d = a.first().map_or("", |x| x.s());
            match ins.op {
                Op::Nop => {}
                Op::IAdd | Op::ISub | Op::IMul => {
                    let x = self.read(w, &mut f, &a[1]).as_int();
                    let y = self.read(w, &mut f, &a[2]).as_int();
                    let v = match ins.op {
                        Op::IAdd => x.wrapping_add(y),
                        Op::ISub => x.wrapping_sub(y),
                        _ => x.wrapping_mul(y),
                    };
                    self.write(w, &mut f, d, Value::int(v));
                }
                Op::FAdd | Op::FSub | Op::FMul | Op::FDiv => {
                    let x = self.read(w, &mut f, &a[1]).as_float();
                    let y = self.read(w, &mut f, &a[2]).as_float();
                    let v = match ins.op {
                        Op::FAdd => x + y,
                        Op::FSub => x - y,
                        Op::FMul => x * y,
                        _ => x / y,
                    };
                    self.write(w, &mut f, d, Value::float(v));
                }
                Op::IDiv | Op::IMod => {
                    let dv = self.read(w, &mut f, &a[2]).as_int();
                    if dv == 0 {
                        self.error(&f, "integer divide by zero");
                        self.write(w, &mut f, d, Value::int(0));
                    } else {
                        let n = self.read(w, &mut f, &a[1]).as_int();
                        let v = if ins.op == Op::IDiv { n.wrapping_div(dv) } else { n.wrapping_rem(dv) };
                        self.write(w, &mut f, d, Value::int(v));
                    }
                }
                Op::Not => {
                    let v = !self.read(w, &mut f, &a[1]).truthy();
                    self.write(w, &mut f, d, Value::boolean(v));
                }
                Op::INeg => {
                    let v = self.read(w, &mut f, &a[1]).as_int().wrapping_neg();
                    self.write(w, &mut f, d, Value::int(v));
                }
                Op::FNeg => {
                    let v = -self.read(w, &mut f, &a[1]).as_float();
                    self.write(w, &mut f, d, Value::float(v));
                }
                Op::Assign => {
                    let v = self.read(w, &mut f, &a[1]);
                    self.write(w, &mut f, d, v);
                }
                Op::Cast => {
                    let src = self.read(w, &mut f, &a[1]);
                    let ty = f.types.get(&lower(d)).cloned().unwrap_or_default();
                    let out = match ty.as_str() {
                        "int" => Value::int(src.as_int()),
                        "float" => Value::float(src.as_float()),
                        "bool" => Value::boolean(src.truthy()),
                        "string" => Value::str(src.to_text()),
                        _ if !ty.is_empty() && !ty.contains("[]") => {
                            if src.t == T::Object && src.h.form != 0 {
                                let ok = !self.instance_script_for(w, src.h, &ty).is_empty() || w.is_a(self, src.h, &ty);
                                if ok {
                                    Value::obj(src.h, &ty)
                                } else {
                                    Value::none()
                                }
                            } else {
                                Value::none()
                            }
                        }
                        _ => src,
                    };
                    self.write(w, &mut f, d, out);
                }
                Op::CmpEq | Op::CmpLt | Op::CmpLe | Op::CmpGt | Op::CmpGe => {
                    let x = self.read(w, &mut f, &a[1]);
                    let y = self.read(w, &mut f, &a[2]);
                    let v = match ins.op {
                        Op::CmpEq => equal(&x, &y),
                        Op::CmpLt => compare(&x, &y) < 0,
                        Op::CmpLe => compare(&x, &y) <= 0,
                        Op::CmpGt => compare(&x, &y) > 0,
                        _ => compare(&x, &y) >= 0,
                    };
                    self.write(w, &mut f, d, Value::boolean(v));
                }
                Op::Jmp => f.pc = (f.pc as i64 - 1 + a[0].i() as i64) as usize,
                Op::JmpT | Op::JmpF => {
                    let c = self.read(w, &mut f, &a[0]).truthy();
                    if c == (ins.op == Op::JmpT) {
                        f.pc = (f.pc as i64 - 1 + a[1].i() as i64) as usize;
                    }
                }
                Op::CallMethod | Op::CallParent | Op::CallStatic => {
                    let parent = ins.op == Op::CallParent;
                    let is_static = ins.op == Op::CallStatic;
                    let first = if parent { 2 } else { 3 };
                    let mut args = Vec::with_capacity(a.len().saturating_sub(first));
                    for x in a.iter().skip(first) {
                        args.push(self.read(w, &mut f, x));
                    }
                    let (method, dest, ty, self_v);
                    if is_static {
                        ty = a[0].s().to_string();
                        method = a[1].s().to_string();
                        dest = a[2].s().to_string();
                        self_v = Value::none();
                    } else if parent {
                        method = a[0].s().to_string();
                        dest = a[1].s().to_string();
                        self_v = Value::obj(f.self_h, &f.self_script);
                        ty = f.script.as_ref().map_or(String::new(), |s| s.name.clone());
                    } else {
                        method = a[0].s().to_string();
                        let sv = self.read(w, &mut f, &a[1]);
                        dest = a[2].s().to_string();
                        if sv.is_none() {
                            // (the calling frame too: a None argument passed in, e.g. IsInLocation's akLocation, names its real source there)
                            let from = t.stack.last().map_or(String::new(), |c| format!("; from {}.{}", c.script.as_ref().map_or("?", |s| s.name.as_str()), c.func.name));
                            let msg = format!("cannot call {method}() on a None object ({}; self {}{from})", Self::origin(&f, a[1].s(), f.pc - 1, 0), Self::self_id(&f));
                            self.error(&f, &msg);
                            self.write(w, &mut f, &dest, Value::none());
                            t.stack.push(f);
                            continue;
                        }
                        ty = sv.ty.clone();
                        self_v = sv;
                    }
                    let from = f.script.as_ref().map_or(String::new(), |s| s.name.clone());
                    t.stack.push(f);
                    if !self.push_call(w, t, &self_v, &ty, &method, args, &dest, parent, &from) {
                        let mut cur = t.stack.pop().unwrap();
                        self.error(&cur, &format!("unknown function {ty}.{method}"));
                        self.write(w, &mut cur, &dest, Value::none());
                        t.stack.push(cur);
                    }
                    continue; // (a frame may have been pushed)
                }
                Op::Return => {
                    let v = self.read(w, &mut f, &a[0]);
                    t.stack.push(f);
                    self.ret(w, t, v);
                    continue;
                }
                Op::StrCat => {
                    let x = self.read(w, &mut f, &a[1]).to_text();
                    let y = self.read(w, &mut f, &a[2]).to_text();
                    self.write(w, &mut f, d, Value::str(x + &y));
                }
                Op::PropGet | Op::PropSet => {
                    let get = ins.op == Op::PropGet;
                    let obj = self.read(w, &mut f, &a[1]);
                    if obj.is_none() {
                        let msg = format!("cannot access property {} on a None object ({}; self {})", a[0].s(), Self::origin(&f, a[1].s(), f.pc - 1, 0), Self::self_id(&f));
                        self.error(&f, &msg);
                        if get {
                            self.write(w, &mut f, a[2].s(), Value::none());
                        }
                        t.stack.push(f);
                        continue;
                    }
                    let mut inst = self.instance_script_for(w, obj.h, &obj.ty);
                    if inst.is_empty() {
                        inst = obj.ty.clone();
                    }
                    let mut prop = None;
                    let mut cls = inst.clone();
                    let want = lower(a[0].s());
                    for _ in 0..32 {
                        if cls.is_empty() || prop.is_some() {
                            break;
                        }
                        let Some(s) = self.get_script(&cls) else { break };
                        for p in &s.properties {
                            if lower(&p.name) == want {
                                prop = Some(p.clone()); // (the last match in a script, like the C++ loop)
                            }
                        }
                        cls = lower(&s.parent);
                    }
                    let Some(prop) = prop else {
                        self.error(&f, &format!("unknown property {}.{}", obj.ty, a[0].s()));
                        if get {
                            self.write(w, &mut f, a[2].s(), Value::none());
                        }
                        t.stack.push(f);
                        continue;
                    };
                    if prop.is_auto {
                        let key = self.ensure_instance(w, obj.h, &inst);
                        let var = lower(&prop.auto_var);
                        if get {
                            let v = self.instances.get(&key).and_then(|i| i.vars.get(&var)).cloned().unwrap_or_else(|| default_of(&prop.ty));
                            self.write(w, &mut f, a[2].s(), v);
                        } else {
                            let v = self.read(w, &mut f, &a[2]);
                            self.var_dirty = true;
                            self.instances.get_mut(&key).unwrap().touch().insert(var, v);
                        }
                        t.stack.push(f);
                        continue;
                    }
                    let accessor = if get { prop.getter.clone() } else { prop.setter.clone() };
                    let Some(accessor) = accessor else {
                        self.error(&f, &format!("property {} has no {}", a[0].s(), if get { "getter" } else { "setter" }));
                        t.stack.push(f);
                        continue;
                    };
                    let mut args = Vec::new();
                    if !get {
                        args.push(self.read(w, &mut f, &a[2]));
                    }
                    let dest = if get { a[2].s().to_string() } else { String::new() };
                    t.stack.push(f);
                    let script = self.get_script(&inst);
                    let mut nf = self.make_frame(script, accessor, obj.h, &inst, &args);
                    nf.ret_dest = dest;
                    t.stack.push(nf);
                    continue;
                }
                Op::ArrayCreate => {
                    let mut elem = f.types.get(&lower(d)).cloned().unwrap_or_default();
                    if let Some(p) = elem.find("[]") {
                        elem.truncate(p);
                    }
                    let n = self.read(w, &mut f, &a[1]).as_int().max(0) as usize;
                    let items = (0..n).map(|_| default_of(&elem)).collect();
                    self.write(w, &mut f, d, Value::array(items));
                }
                Op::ArrayLength => {
                    let arr = self.read(w, &mut f, &a[1]);
                    let n = arr.arr.as_ref().map_or(0, |x| x.borrow().len() as i32);
                    self.write(w, &mut f, d, Value::int(n));
                }
                Op::ArrayGetElement => {
                    let arr = self.read(w, &mut f, &a[1]);
                    let i = self.read(w, &mut f, &a[2]).as_int();
                    let got = arr.arr.as_ref().and_then(|x| if i >= 0 { x.borrow().get(i as usize).cloned() } else { None });
                    match got {
                        Some(v) => self.write(w, &mut f, d, v),
                        None => {
                            self.error(&f, &format!("array index {i} out of range"));
                            self.write(w, &mut f, d, Value::none());
                        }
                    }
                }
                Op::ArraySetElement => {
                    let arr = self.read(w, &mut f, &a[0]);
                    let i = self.read(w, &mut f, &a[1]).as_int();
                    let len = arr.arr.as_ref().map_or(0, |x| x.borrow().len() as i32);
                    if arr.arr.is_none() || i < 0 || i >= len {
                        self.error(&f, &format!("array index {i} out of range"));
                    } else {
                        let v = self.read(w, &mut f, &a[2]);
                        arr.arr.as_ref().unwrap().borrow_mut()[i as usize] = v;
                    }
                }
                Op::ArrayFindElement | Op::ArrayRFindElement => {
                    let arr = self.read(w, &mut f, &a[0]);
                    let want = self.read(w, &mut f, &a[2]);
                    let start = self.read(w, &mut f, &a[3]).as_int();
                    let items = arr.arr.as_ref().map(|x| x.borrow().clone()).unwrap_or_default();
                    let n = items.len() as i32;
                    let mut found = -1;
                    if ins.op == Op::ArrayFindElement {
                        let mut i = start.max(0);
                        while i < n && found < 0 {
                            if equal(&items[i as usize], &want) {
                                found = i;
                            }
                            i += 1;
                        }
                    } else {
                        let mut i = if start < 0 { n - 1 } else { start.min(n - 1) };
                        while i >= 0 && found < 0 {
                            if equal(&items[i as usize], &want) {
                                found = i;
                            }
                            i -= 1;
                        }
                    }
                    self.write(w, &mut f, a[1].s(), Value::int(found));
                }
            }
            t.stack.push(f);
        }
    }

    /// Starts a function on an object's attached script (a stage fragment, a method). Runs until it
    /// finishes or waits. False if the script or function doesn't exist.
    pub fn call(&mut self, w: &mut dyn World, h: Handle, script: &str, function: &str, args: Vec<Value>) -> bool {
        let inst = lower(script);
        let Some((func, owner)) = self.find(w, &inst, Some(h), function) else { return false };
        if func.is_native {
            return false;
        }
        let _w = sk_sim::worklog::span("script", || format!("{inst}.{function}")); // (bench tick-cost: a measure)
        let owner_script = self.get_script(&owner);
        let mut t = Thread::default();
        let f = self.make_frame(owner_script, func, h, &inst, &args);
        t.stack.push(f);
        self.run(w, &mut t);
        if !t.stack.is_empty() {
            self.threads.push(t);
        }
        true
    }

    /// Sends an event (OnInit, OnUpdate, ...) to every script attached to an object.
    pub fn send_event(&mut self, w: &mut dyn World, h: Handle, event: &str, args: Vec<Value>) {
        // (round 366) an instance made before the ledger's fact changed hears the event with the ledger's value (`World::ledger_vars`)
        for (name, v) in w.ledger_vars(h) {
            self.set_script_var(h.form, &name, v);
        }
        for script in w.scripts_on(h) {
            self.call(w, h, &script, event, args.clone());
        }
    }

    /// How many threads wait now (a latent native, a Wait).
    pub fn thread_count(&self) -> usize {
        self.threads.len()
    }

    /// Drops the threads after the first `n` (mq-run round 198: a restore's re-read of a fragment that waited); returns how many.
    pub fn drop_threads_after(&mut self, n: usize) -> usize {
        let k = self.threads.len().saturating_sub(n);
        self.threads.truncate(n);
        k
    }

    /// Advances time; resumes threads whose wait has passed.
    pub fn tick(&mut self, w: &mut dyn World, now: f64) {
        let _w = sk_sim::worklog::span("scripts resumed", String::new); // (bench tick-cost: a measure)
        self.now.set(now);
        let mut current = std::mem::take(&mut self.threads);
        for t in current.iter_mut() {
            if !t.stack.is_empty() && !self.asleep(t) {
                self.run(w, t);
            }
        }
        current.append(&mut self.threads); // threads started while these ran come after them
        current.retain(|t| !t.stack.is_empty());
        self.threads = current;
    }
}

/// (mq-run round 306) A value as exact, typed text with no spaces or commas (the runtime record): `n` none, `i:<int>`,
/// `f:<f32 bits, hex>`, `b:0|1`, `s:<percent-escaped>`, `o:<form hex>:<alias>:<type>`, `a:<type>:<n>` then `,<item>` each (n -1: none).
pub fn encode_value(v: &Value) -> String {
    let mut o = String::new();
    encode_value_into(v, &mut o);
    o
}

/// (r1039) `encode_value` at the end of `o`.
fn encode_value_into(v: &Value, o: &mut String) {
    use std::fmt::Write;
    fn hex(x: u32, o: &mut String) {
        for i in (0..8).rev() {
            o.push(b"0123456789ABCDEF"[(x >> (4 * i) & 15) as usize] as char);
        }
    }
    fn esc(s: &str, o: &mut String) {
        for b in s.bytes() {
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-' {
                o.push(b as char);
            } else {
                let _ = write!(o, "%{b:02X}");
            }
        }
    }
    match v.t {
        T::None => o.push('n'),
        T::Int => {
            let _ = write!(o, "i:{}", v.i);
        }
        T::Float => {
            o.push_str("f:");
            hex(v.f.to_bits(), o);
        }
        T::Bool => o.push_str(if v.b { "b:1" } else { "b:0" }),
        T::Str => {
            o.push_str("s:");
            esc(&v.s, o);
        }
        T::Object => {
            o.push_str("o:");
            hex(v.h.form, o);
            let _ = write!(o, ":{}:", v.h.alias);
            esc(&v.ty, o);
        }
        T::Array => {
            o.push_str("a:");
            esc(&v.ty, o);
            let _ = write!(o, ":{}", v.arr.as_ref().map_or(-1, |a| a.borrow().len() as i64));
            if let Some(a) = &v.arr {
                for it in a.borrow().iter() {
                    o.push(',');
                    encode_value_into(it, o);
                }
            }
        }
    }
}

/// (mq-run round 306) `encode_value`'s inverse; None for text it did not write.
pub fn decode_value(s: &str) -> Option<Value> {
    fn unesc(s: &str) -> Option<String> {
        let b = s.as_bytes();
        let (mut out, mut k) = (Vec::new(), 0);
        while k < b.len() {
            if b[k] == b'%' {
                out.push(u8::from_str_radix(s.get(k + 1..k + 3)?, 16).ok()?);
                k += 3;
            } else {
                out.push(b[k]);
                k += 1;
            }
        }
        String::from_utf8(out).ok()
    }
    if s == "n" {
        return Some(Value::none());
    }
    let (tag, rest) = s.split_once(':')?;
    Some(match tag {
        "i" => Value::int(rest.parse().ok()?),
        "f" => Value::float(f32::from_bits(u32::from_str_radix(rest, 16).ok()?)),
        "b" => Value::boolean(rest == "1"),
        "s" => Value::str(unesc(rest)?),
        "o" => {
            let mut p = rest.splitn(3, ':');
            let (form, alias, ty) = (u32::from_str_radix(p.next()?, 16).ok()?, p.next()?.parse().ok()?, unesc(p.next()?)?);
            Value { t: T::Object, h: Handle { form, alias }, ty, ..Value::default() }
        }
        "a" => {
            let mut parts = rest.split(',');
            let (ty, n) = parts.next()?.rsplit_once(':')?;
            let n: i64 = n.parse().ok()?;
            let items: Vec<Value> = parts.map(decode_value).collect::<Option<_>>()?;
            if n >= 0 && items.len() as i64 != n {
                return None;
            }
            Value { t: T::Array, ty: unesc(ty)?, arr: (n >= 0).then(|| Rc::new(RefCell::new(items))), ..Value::default() }
        }
        _ => return None,
    })
}

/// (r633) The least a latent wait suspends a thread (seconds): any later tick wakes it, the same tick does not.
pub const WAIT_LEAST: f64 = 1e-6;

/// (r633) A latent wait always yields to a later tick; SK_VM_WAIT_YIELDS=0: off (Utility.Wait(0) runs on in the same tick, as before).
pub fn wait_yields() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_VM_WAIT_YIELDS").map_or(true, |v| v != "0"))
}
