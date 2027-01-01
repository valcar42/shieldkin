//! mq-run round 397: what the SERVER knows can set each next stage of the main-quest path (tools/linux/gym/mqrun_path.txt), one
//! machine-readable line per setter, for the pilots' path table (tools/linux/goal_from_path.py reads it instead of deriving its own
//! from catalogue text: one source of truth). Every script the server binds is scanned for `SetStage` on the next stage's quest (a
//! literal stage, or a property's: defaultSetStage*): the quests' stage fragments and own functions, their aliases' scripts (the event
//! by its function; the alias resolved as the server fills it), the lines' fragments (the speaker as the dialogue lab resolves it), the
//! scenes' and packages' fragments, and the placed references' and their bases' scripts (activators, trigger boxes).
//! `S <quest> <stage> -> <quest> <stage> kind=<k> src=<script>.<function> key=value ..`; `kind=none`: the server knows no setter.
use super::Story;
use crate::papyrus::pex::{Arg, Op};
use std::collections::BTreeMap;

/// The player's deed, or the server's own, by the script function that calls SetStage.
fn kind_of(function: &str) -> &'static str {
    match function {
        // (a container's or a door's opening is the same deed as its activation: the grant runs both, main.rs `story_container_grants`)
        "onactivate" | "onopen" => "activate",
        "ontriggerenter" | "ontriggerleave" | "ontrigger" => "trigger",
        "ondeath" | "ondying" => "death",
        "oncontainerchanged" | "onitemadded" | "onitemremoved" => "take",
        "onlocationchange" => "location",
        "onupdate" | "onupdategametime" => "timer",
        "onanimationevent" => "anim",
        "onread" => "read",
        "onequipped" | "onunequipped" => "equip",
        "oncellload" | "onload" | "oncellattach" | "onattachedtocell" => "load",
        "onenterbleedout" => "bleedout",
        "onhit" => "hit",
        "onpackageend" | "onpackagestart" | "onpackagechange" => "package",
        "oncombatstatechanged" => "combat",
        // (r520) a spell cast (the player's own alias: MQ104 100) or a magic effect that reaches an alias actor (MQ105 25's Greybeards):
        // the party's shout, the word named by the script's forms (`word_of`: ` word=<SHOU>:<word 0..2>` on the line)
        "onspellcast" | "onmagiceffectapply" => "cast",
        _ => "function",
    }
}

/// One `SetStage` call of a script: (function, the object it is called on, the stage: a literal or a variable's name).
pub(super) type Call = (String, String, Result<i32, String>);

type Props = BTreeMap<String, crate::papyrus::vm::Value>;

/// (round 401) One kill-set stage (`Story::kill_stages`): the deaths that set it as (the alias's quest, alias or -1, the reference
/// read at the table's making), and the stages whose own fragments set it too, as (quest, stage).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct KillStage {
    pub deaths: Vec<(u32, i32, u32)>,
    pub fragments: Vec<(u32, u16)>,
}

impl Story {
    /// (round 397, second slice) The events that reach `function` of `script` -> (event, the literal stages its handler sets before
    /// it gets there). An event is itself. A helper (defaultSetStageAliasScript.testForTrigger, defaultSetStageOnEnter.TriggerMe,
    /// MQ106InnRoomTriggerScript.fireTriggerEvent: called by the parent's OnTriggerEnter through SetTargetInTrigger) is every event of
    /// the script or its parents that calls it on `self`, less the callers the helper's own guard rules out: where it compares a
    /// property with one of its parameters (`TriggerType == pTestTriggerType`), a caller passing another literal than the property's
    /// bound value (else the script's default) is not it. No caller found: the helper itself (kind `function`).
    fn events_of(&mut self, script: &str, function: &str, stage: Option<i32>, props: Option<&Props>, depth: u8) -> Vec<(String, Vec<i32>)> {
        let lits = |code: &[crate::papyrus::pex::Instruction]| -> Vec<i32> {
            code.iter()
                .filter(|i| i.op == Op::CallMethod && i.args.len() >= 4 && i.args[0].s().eq_ignore_ascii_case("SetStage"))
                .filter_map(|i| if let Arg::Int(n) = i.args[3] { Some(n) } else { None })
                .collect()
        };
        let mut chain = Vec::new();
        let mut name = script.to_string();
        while let Some(sc) = self.vm.get_script(&name) {
            name = sc.parent.clone();
            chain.push(sc);
            if name.is_empty() || chain.len() > 8 {
                break;
            }
        }
        let fl = function.to_ascii_lowercase();
        if kind_of(&fl) != "function" || depth > 3 {
            // (what the handler has set by the time it sets this one: the stages before it in the same function)
            let mut before = Vec::new();
            for f in chain.iter().flat_map(|sc| sc.states.values()).filter_map(|fns| fns.get(&fl)) {
                let at = f.code.iter().position(|i| i.op == Op::CallMethod && i.args.len() >= 4 && i.args[0].s().eq_ignore_ascii_case("SetStage") && matches!(i.args[3], Arg::Int(n) if Some(n) == stage));
                before.extend(lits(&f.code[..at.unwrap_or(0)]).into_iter().filter(|n| Some(*n) != stage));
            }
            before.sort_unstable();
            before.dedup();
            return vec![(fl, before)];
        }
        // the helper's guards: (parameter index, property)
        let mut guards: Vec<(usize, String)> = Vec::new();
        if let Some(h) = chain.iter().flat_map(|sc| sc.states.values()).find_map(|fns| fns.get(&fl)) {
            for i in h.code.iter().filter(|i| i.op == Op::CmpEq && i.args.len() >= 3) {
                for (a, b) in [(1, 2), (2, 1)] {
                    let p = i.args[a].s().strip_prefix("::").and_then(|x| x.strip_suffix("_var")).map(str::to_ascii_lowercase);
                    let n = h.params.iter().position(|(n, _)| n.eq_ignore_ascii_case(i.args[b].s()));
                    if let (Some(p), Some(n)) = (p, n) {
                        guards.push((n, p));
                    }
                }
            }
        }
        let bound = |p: &str| -> Option<i32> {
            props.and_then(|m| m.get(p)).map(|v| v.as_int()).or_else(|| {
                let var = format!("::{p}_var");
                chain.iter().flat_map(|sc| sc.variables.iter()).find(|v| v.name.eq_ignore_ascii_case(&var)).and_then(|v| if let Arg::Int(n) = v.initial { Some(n) } else { None })
            })
        };
        let mut callers: Vec<(String, Vec<i32>)> = Vec::new();
        for sc in &chain {
            for (g, f) in sc.states.values().flat_map(|fns| fns.iter()) {
                if g.eq_ignore_ascii_case(&fl) {
                    continue;
                }
                for (j, ins) in f.code.iter().enumerate() {
                    let calls = ins.op == Op::CallMethod && ins.args.len() >= 3 && ins.args[0].s().eq_ignore_ascii_case(&fl) && ins.args[1].s().eq_ignore_ascii_case("self");
                    let ruled_out = guards.iter().any(|(n, p)| matches!((ins.args.get(3 + n), bound(p)), (Some(Arg::Int(x)), Some(v)) if *x != v));
                    if calls && !ruled_out {
                        let before: Vec<i32> = lits(&f.code[..j]).into_iter().filter(|n| Some(*n) != stage).collect();
                        if !callers.iter().any(|c| c.0.eq_ignore_ascii_case(g)) {
                            callers.push((g.to_ascii_lowercase(), before));
                        }
                    }
                }
            }
        }
        let mut out: Vec<(String, Vec<i32>)> = Vec::new();
        for (g, before) in callers {
            for (ev, mut b) in self.events_of(script, &g, None, props, depth + 1) {
                b.extend(before.iter().copied());
                b.sort_unstable();
                b.dedup();
                if !out.iter().any(|o| o.0 == ev) {
                    out.push((ev, b));
                }
            }
        }
        out.retain(|o| kind_of(&o.0) != "function");
        if out.is_empty() { vec![(fl, Vec::new())] } else { out }
    }

    /// Whether `function` of `script` reaches its `SetStage(stage)` with no branch before it: the fragment always sets it.
    fn sets_always(&mut self, script: &str, function: &str, stage: i32) -> bool {
        let Some(sc) = self.vm.get_script(script) else { return false };
        sc.states.values().filter_map(|fns| fns.iter().find(|(n, _)| n.eq_ignore_ascii_case(function))).any(|(_, f)| {
            let at = f.code.iter().position(|i| i.op == Op::CallMethod && i.args.len() >= 4 && i.args[0].s().eq_ignore_ascii_case("SetStage") && matches!(i.args[3], Arg::Int(n) if n == stage));
            at.is_some_and(|at| !f.code[..at].iter().any(|i| matches!(i.op, Op::JmpF | Op::JmpT | Op::Jmp | Op::Return)))
        })
    }

    /// (r539) The update registrations of `scripts` (and their parents): (one registers on `self` or a local, the properties some
    /// registers through: `X.RegisterForSingleUpdate(..)` on `::X_var`). An `OnUpdate` / `OnUpdateGameTime` runs only for a form some
    /// script registered (RegisterForUpdate, RegisterForSingleUpdate, RegisterForUpdateGameTime, RegisterForSingleUpdateGameTime).
    fn update_registrations(&mut self, scripts: &[String]) -> (bool, Vec<String>) {
        let (mut own, mut via) = (false, Vec::new());
        for s in scripts {
            let mut name = s.clone();
            for _ in 0..8 {
                let Some(sc) = self.vm.get_script(&name) else { break };
                for f in sc.states.values().flat_map(|fns| fns.values()) {
                    for i in f.code.iter().filter(|i| i.op == Op::CallMethod && i.args.len() >= 2) {
                        let m = i.args[0].s().to_ascii_lowercase();
                        if !(m.starts_with("registerfor") && m.contains("update")) {
                            continue;
                        }
                        let obj = i.args[1].s().to_ascii_lowercase();
                        match obj.strip_prefix("::").and_then(|x| x.strip_suffix("_var")) {
                            Some(p) => via.push(p.to_string()),
                            None => own = true,
                        }
                    }
                }
                name = sc.parent.clone();
                if name.is_empty() {
                    break;
                }
            }
        }
        (own, via)
    }

    /// (r539) For an equip handler (`OnEquipped(akActor)`) that compares its actor with `Game.GetPlayer()`: the placed trigger boxes
    /// (`boxes`) its code calls a method on through the script's properties (`TimeWoundTrigger.IsTriggerReady()`: where the player
    /// must stand); None when the handler does not check for the player (an NPC's equip: the server's).
    fn player_equip_places(&mut self, script: &str, function: &str, props: &Props, boxes: &BTreeMap<u32, String>) -> Option<Vec<u32>> {
        let sc = self.vm.get_script(script)?;
        let f = sc.states.values().find_map(|fns| fns.iter().find(|(n, _)| n.eq_ignore_ascii_case(function)).map(|(_, f)| f.clone()))?;
        let player: Vec<String> = f.code.iter().filter(|i| i.op == Op::CallStatic && i.args.len() >= 3 && i.args[1].s().eq_ignore_ascii_case("GetPlayer")).map(|i| i.args[2].s().to_ascii_lowercase()).collect();
        let param = f.params.first().map(|p| p.0.to_ascii_lowercase())?;
        let checks = f.code.iter().any(|i| {
            i.op == Op::CmpEq && i.args.len() >= 3 && {
                let (a, b) = (i.args[1].s().to_ascii_lowercase(), i.args[2].s().to_ascii_lowercase());
                (a == param && player.contains(&b)) || (b == param && player.contains(&a))
            }
        });
        if !checks {
            return None;
        }
        let mut out = Vec::new();
        for i in f.code.iter().filter(|i| i.op == Op::CallMethod && i.args.len() >= 2) {
            let Some(p) = i.args[1].s().strip_prefix("::").and_then(|x| x.strip_suffix("_var")) else { continue };
            let Some(v) = props.iter().find(|(k, _)| k.eq_ignore_ascii_case(p)).map(|(_, v)| v.h.form) else { continue };
            if boxes.contains_key(&v) && !out.contains(&v) {
                out.push(v);
            }
        }
        Some(out)
    }

    /// One setter's event part: ` kind=<k> src=<script>.<function>[ event=<e>][ after=<stages>]` per event that reaches it.
    fn event_parts(&mut self, script: &str, c: &Call, to: i32, props: Option<&Props>) -> Vec<String> {
        self.events_of(script, &c.0, Some(to), props, 0)
            .into_iter()
            .map(|(ev, before)| {
                let e = if ev == c.0 { String::new() } else { format!(" event={ev}") };
                let a = if before.is_empty() { String::new() } else { format!(" after={}", before.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(",")) };
                format!("kind={} src={script}.{}{e}{a}{}", kind_of(&ev), c.0, c.1.strip_prefix("owner.").map_or(String::new(), |p| format!(" via=owner.{p}")))
            })
            .collect()
    }

    /// (r457) What a location handler (`OnLocationChange(akOldLoc, akNewLoc)`) tests before its `SetStage(stage)`: ` loc=<tests>`,
    /// `|`-separated alternatives, read from the handler's code between the previous SetStage call and this one (each guarded block of
    /// the decompiled handlers: MQ104PlayerScript, MQ106PlayerScript, MQ203PlayerScript). A test is `eq:<prop>:<form>` (akNewLoc is
    /// the location), `ne:..` (akNewLoc is not it: `not` after the compare), `in:..` / `notin:..` (the player's IsInLocation, true or
    /// compared with 0) or `kw:<prop>:<keyword>` (akNewLoc.HasKeyword). A property is the handler's own script's, else one of the
    /// quest's scripts' (`GetOwningQuest() as <QuestScript>).<Prop>`); an alias-bound one is `alias<n>` (filled at run time) with
    /// form 0. ` loc_other=1`: another call site sets the stage with no location test (MQ104 110's summons timer). Empty: none read.
    fn location_tests(&mut self, script: &str, function: &str, stage: i32, own: Option<&Props>, quest_props: &BTreeMap<String, Props>) -> String {
        let fl = function.to_ascii_lowercase();
        let mut name = script.to_string();
        let mut code: Option<std::rc::Rc<crate::papyrus::pex::Function>> = None;
        for _ in 0..8 {
            let Some(sc) = self.vm.get_script(&name) else { break };
            if let Some(f) = sc.states.values().find_map(|fns| fns.iter().find(|(n, _)| n.eq_ignore_ascii_case(&fl)).map(|(_, f)| f.clone())) {
                code = Some(f);
                break;
            }
            name = sc.parent.clone();
            if name.is_empty() {
                break;
            }
        }
        let Some(f) = code else { return String::new() };
        let is_set = |i: &crate::papyrus::pex::Instruction| i.op == Op::CallMethod && i.args.len() >= 4 && i.args[0].s().eq_ignore_ascii_case("SetStage");
        // (the new location's names: the parameter, and locals assigned from it)
        let new_param = f.params.get(1).map(|p| p.0.to_ascii_lowercase()).unwrap_or_default();
        let mut news: Vec<String> = vec![new_param];
        for i in f.code.iter().filter(|i| i.op == Op::Assign && i.args.len() >= 2) {
            if news.contains(&i.args[1].s().to_ascii_lowercase()) {
                news.push(i.args[0].s().to_ascii_lowercase());
            }
        }
        let value = |p: &str| -> String {
            let p = p.to_ascii_lowercase();
            let v = own.and_then(|m| m.get(&p)).or_else(|| quest_props.values().find_map(|m| m.get(&p)));
            match v {
                Some(v) if v.h.alias >= 0 && v.h.form == 0 => format!("alias{}", v.h.alias),
                Some(v) => format!("{:08X}", v.h.form),
                None => "00000000".to_string(),
            }
        };
        let mut alts: Vec<String> = Vec::new();
        let mut other = false;
        let mut from = 0usize;
        for (j, ins) in f.code.iter().enumerate() {
            if !is_set(ins) {
                continue;
            }
            let region = &f.code[from..j];
            from = j + 1;
            if !matches!(ins.args[3], Arg::Int(n) if n == stage) {
                continue;
            }
            let mut temps: BTreeMap<String, String> = BTreeMap::new(); // temp -> the property it holds
            let mut zeros: Vec<String> = Vec::new(); // temps holding 0 / false
            let mut found = 0;
            // (the player's GetCurrentLocation() in the handler is the new location too: MQ201PlayerScript's 230)
            let mut news = news.clone();
            for (k, i) in region.iter().enumerate() {
                let a = |n: usize| i.args.get(n).map(|x| x.s().to_ascii_lowercase()).unwrap_or_default();
                match i.op {
                    Op::PropGet if i.args.len() >= 3 => {
                        temps.insert(a(2), i.args[0].s().to_string());
                    }
                    Op::CallMethod if i.args.len() >= 3 && i.args[0].s().eq_ignore_ascii_case("GetCurrentLocation") => news.push(a(2)),
                    Op::Cast if i.args.len() >= 2 && matches!(i.args[1], Arg::Int(0) | Arg::Bool(false)) => zeros.push(a(0)),
                    Op::CmpEq if i.args.len() >= 3 => {
                        let (x, y) = (a(1), a(2));
                        let prop = if news.contains(&x) { temps.get(&y) } else if news.contains(&y) { temps.get(&x) } else { None };
                        if let Some(p) = prop {
                            let negated = region.get(k + 1).is_some_and(|n| n.op == Op::Not && n.args.len() >= 2 && n.args[1].s().eq_ignore_ascii_case(&a(0)));
                            alts.push(format!("{}:{p}:{}", if negated { "ne" } else { "eq" }, value(p)));
                            found += 1;
                        }
                    }
                    Op::CallMethod if i.args.len() >= 4 && i.args[0].s().eq_ignore_ascii_case("IsInLocation") => {
                        let Some(p) = temps.get(&a(3)) else { continue };
                        let dest = a(2);
                        // (compared with 0 / false in the next few instructions: the zero cast before the call or right after it)
                        let mut z = zeros.clone();
                        let mut negated = false;
                        for n in region[k + 1..].iter().take(3) {
                            if n.op == Op::Cast && n.args.len() >= 2 && matches!(n.args[1], Arg::Int(0) | Arg::Bool(false)) {
                                z.push(n.args[0].s().to_ascii_lowercase());
                            }
                            let ab = |n: &crate::papyrus::pex::Instruction| [n.args[1].s().to_ascii_lowercase(), n.args[2].s().to_ascii_lowercase()];
                            if n.op == Op::CmpEq && n.args.len() >= 3 && ab(n).contains(&dest) && ab(n).iter().any(|s| z.contains(s)) {
                                negated = true;
                            }
                        }
                        alts.push(format!("{}:{p}:{}", if negated { "notin" } else { "in" }, value(p)));
                        found += 1;
                    }
                    Op::CallMethod if i.args.len() >= 4 && i.args[0].s().eq_ignore_ascii_case("HasKeyword") && news.contains(&a(1)) => {
                        if let Some(p) = i.args[3].s().strip_prefix("::").and_then(|x| x.strip_suffix("_var")) {
                            alts.push(format!("kw:{p}:{}", value(p)));
                            found += 1;
                        }
                    }
                    _ => {}
                }
            }
            if found == 0 {
                other = true;
            }
        }
        alts.dedup();
        let mut t = if alts.is_empty() { String::new() } else { format!(" loc={}", alts.join("|")) };
        if other && !alts.is_empty() {
            t.push_str(" loc_other=1");
        }
        t
    }

    pub(super) fn set_stage_calls(&mut self, script: &str, memo: &mut BTreeMap<String, Vec<Call>>) -> Vec<Call> {
        let key = script.to_ascii_lowercase();
        if let Some(v) = memo.get(&key) {
            return v.clone();
        }
        let mut out = Vec::new();
        // (r532) a quest's own script (a quest fragment's `kmyQuest`) has the quest as `self`
        let quest_script = self.model.bindings.values().any(|b| b.scripts.iter().any(|s| s.eq_ignore_ascii_case(script)));
        if let Some(sc) = self.vm.get_script(script) {
            for (name, f) in sc.states.values().flat_map(|fns| fns.iter()) {
                // (r458) the names holding the owning quest (`GetOwningQuest()`, cast or assigned on), and the temps read from that
                // quest's script property (`(GetOwningQuest() as MQ102QuestScript).MQ102`, MQ102PlayerScript's 75): `owner.<property>`.
                // (r532) In a quest's own script `self` holds it too: `kmyQuest.MQ201.SetStage(108)` (QF_MQ201Party Fragment_27).
                let mut owner: Vec<String> = if quest_script { vec!["self".to_string()] } else { Vec::new() };
                let mut via: BTreeMap<String, String> = BTreeMap::new();
                for ins in f.code.iter() {
                    let a = |n: usize| ins.args.get(n).map(|x| x.s().to_ascii_lowercase()).unwrap_or_default();
                    match ins.op {
                        Op::CallMethod if ins.args.len() >= 3 && ins.args[0].s().eq_ignore_ascii_case("GetOwningQuest") => owner.push(a(2)),
                        Op::Cast | Op::Assign if ins.args.len() >= 2 && owner.contains(&a(1)) => owner.push(a(0)),
                        Op::PropGet if ins.args.len() >= 3 && owner.contains(&a(1)) => {
                            via.insert(a(2), format!("owner.{}", a(0)));
                            owner.retain(|o| *o != a(2));
                        }
                        Op::PropGet | Op::Assign | Op::Cast if ins.args.len() >= 2 => {
                            via.remove(&a(if ins.op == Op::PropGet { 2 } else { 0 }));
                        }
                        _ => {}
                    }
                    if !(ins.op == Op::CallMethod && ins.args.len() >= 4 && ins.args[0].s().eq_ignore_ascii_case("SetStage")) {
                        continue;
                    }
                    let stage = match ins.args[3] {
                        Arg::Int(n) => Ok(n),
                        _ => Err(ins.args[3].s().to_ascii_lowercase()),
                    };
                    let obj = ins.args[1].s().to_ascii_lowercase();
                    let c = (name.to_ascii_lowercase(), via.get(&obj).cloned().unwrap_or(obj), stage);
                    if !out.contains(&c) {
                        out.push(c);
                    }
                }
            }
        }
        memo.insert(key, out.clone());
        out
    }

    /// (r461) The quest's own functions that pass a PARAMETER on to `SetStage` on the quest itself: function name (lower case) ->
    /// the parameter's index. MQGreybeardAbsorbScript.AbsorbEffect(target, stageToSet) waits out its effects and sets `stageToSet`.
    fn stage_forwarders(&mut self, scripts: &[String]) -> BTreeMap<String, usize> {
        let mut out = BTreeMap::new();
        for s in scripts {
            let Some(sc) = self.vm.get_script(s) else { continue };
            for (name, f) in sc.states.values().flat_map(|fns| fns.iter()) {
                let params: Vec<String> = f.params.iter().map(|p| p.0.to_ascii_lowercase()).collect();
                for ins in f.code.iter() {
                    if ins.op == Op::CallMethod && ins.args.len() >= 4 && ins.args[0].s().eq_ignore_ascii_case("SetStage") && ins.args[1].s().eq_ignore_ascii_case("self") {
                        if let Some(i) = params.iter().position(|p| ins.args[3].s().eq_ignore_ascii_case(p)) {
                            out.insert(name.to_ascii_lowercase(), i);
                        }
                    }
                }
            }
        }
        out
    }

    /// (r461) A script's calls, on its own quest (`self`, or a name cast or assigned from it: a fragment's `kmyQuest`), of one of
    /// `fwd`'s functions with a literal int in the forwarded parameter: `(caller, "call.<function>", Ok(stage))`, the stage that call sets
    /// (QF_MQ105 75's Fragment_102: `kmyQuest.AbsorbEffect(Einarth, 76)`).
    fn forwarded_calls(&mut self, script: &str, fwd: &BTreeMap<String, usize>) -> Vec<Call> {
        let mut out = Vec::new();
        let Some(sc) = self.vm.get_script(script) else { return out };
        for (name, f) in sc.states.values().flat_map(|fns| fns.iter()) {
            let mut me: Vec<String> = vec!["self".into()];
            for ins in f.code.iter() {
                let a = |n: usize| ins.args.get(n).map(|x| x.s().to_ascii_lowercase()).unwrap_or_default();
                match ins.op {
                    Op::Cast | Op::Assign if ins.args.len() >= 2 => {
                        if me.contains(&a(1)) {
                            me.push(a(0));
                        } else {
                            me.retain(|m| *m != a(0) || m == "self");
                        }
                    }
                    Op::CallMethod if ins.args.len() >= 3 && me.contains(&a(1)) => {
                        if let Some(&i) = fwd.get(&a(0)) {
                            if let Some(Arg::Int(n)) = ins.args.get(3 + i) {
                                let c = (name.to_ascii_lowercase(), format!("call.{}", a(0)), Ok(*n));
                                if !out.contains(&c) {
                                    out.push(c);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        out
    }

    /// The path's setters (the module's text). `path`: (quest editor id, stage) in order.
    pub fn path_setters(&mut self, path: &[(String, u16)]) -> Vec<String> {
        let form_of: BTreeMap<String, u32> = self.model.bindings.iter().map(|(&f, b)| (b.editor_id.to_ascii_lowercase(), f)).collect();
        let path_forms: Vec<(u32, i32)> = path.iter().map(|(e, s)| (form_of.get(&e.to_ascii_lowercase()).copied().unwrap_or(0), *s as i32)).collect();
        let quests: std::collections::BTreeSet<u32> = path_forms.iter().map(|p| p.0).collect();
        let by = self.setters_by(&quests);
        let mut out = Vec::new();
        for (i, w) in path.windows(2).enumerate() {
            let head = format!("S {} {} -> {} {}", w[0].0, w[0].1, w[1].0, w[1].1);
            match by.get(&path_forms[i + 1]) {
                Some(v) => {
                    out.extend(v.iter().map(|t| format!("{head} {}", Self::path_started_at(t, &path_forms, i))));
                    // (r533) one hop: a fragment of another quest's stage off the path runs when that stage is set, so that stage's own setters
                    // are this stage's (`hop=<quest>:<stage>`; never another fragment's, and never the stage itself: the cycle guard).
                    // MQ201 108 is MQ201Party 15's Fragment_27; MQ201Party 15 is set as info 0004C781 begins: the deed at 105 is that talk
                    for t in v.iter().filter(|t| t.starts_with("kind=fragment ")) {
                        let kv = |k: &str| t.split(' ').find_map(|w| w.strip_prefix(k)).map(str::to_string);
                        let (Some(q), Some(at)) = (kv("quest=").and_then(|h| u32::from_str_radix(&h, 16).ok()), kv("at=").and_then(|a| a.parse::<i32>().ok())) else { continue };
                        // (another quest's stage only: a stage of the quest's own off the path is a branch or a skip, not its way)
                        if q == path_forms[i + 1].0 || path_forms.contains(&(q, at)) {
                            continue;
                        }
                        for h in by.get(&(q, at)).into_iter().flatten().filter(|h| !h.starts_with("kind=fragment ") && !h.starts_with("kind=none")) {
                            out.push(format!("{head} {h} hop={q:08X}:{at}"));
                        }
                    }
                }
                None => out.push(format!("{head} kind=none")),
            }
        }
        out
    }

    /// (r533) A scene row's `started_at` on the path: its starter stages (Story::scene_starters), plus, for each dialogue starter (`start_info=<info>:<lo>..<hi>`), the path's latest stage of the
    /// scene's quest up to the row's standing stage (`path[i]`) inside the info's GetStage window (the stage the party stands at
    /// when the line can start it). MQ201 110 -> 140: LeavePartyScene's stage-120 starter is off the path; info 000362CB
    /// (MQ201 100..129) gives 110.
    fn path_started_at(t: &str, path: &[(u32, i32)], i: usize) -> String {
        if !t.starts_with("kind=scene ") {
            return t.to_string();
        }
        let q = t.split(' ').find_map(|w| w.strip_prefix("quest=")).and_then(|h| u32::from_str_radix(h, 16).ok()).unwrap_or(0);
        let mine: Vec<i32> = path[..=i].iter().filter(|p| p.0 == q).map(|p| p.1).collect();
        let mut at: Vec<i32> = Vec::new();
        for w in t.split(' ') {
            if let Some(v) = w.strip_prefix("started_at=") {
                at.extend(v.split(',').filter_map(|x| x.parse::<i32>().ok()).filter(|x| !at.contains(x)).collect::<Vec<_>>());
            } else if let Some((lo, hi)) = w.strip_prefix("start_info=").and_then(|v| v.split_once(':')).and_then(|(_, r)| r.split_once("..")) {
                let (lo, hi) = (lo.parse::<i32>().unwrap_or(i32::MAX), hi.parse::<i32>().unwrap_or(i32::MIN));
                if let Some(&s) = mine.iter().rev().find(|&&s| lo <= s && s <= hi && !at.contains(&s)) {
                    at.push(s);
                }
            }
        }
        let rest: Vec<&str> = t.split(' ').filter(|w| !w.starts_with("started_at=")).collect();
        let mut s = rest.join(" ");
        if !at.is_empty() {
            let at: Vec<String> = at.iter().map(|x| x.to_string()).collect();
            s.push_str(&format!(" started_at={}", at.join(",")));
        }
        s
    }

    /// (r458) Every setter the server knows for every bound quest's stages: `Q <quest> <stage> <setter text>` (each rule's reach).
    pub fn all_setters(&mut self) -> Vec<String> {
        let quests: std::collections::BTreeSet<u32> = self.model.bindings.keys().copied().collect();
        self.setters_by(&quests).into_iter().flat_map(|((q, s), v)| v.into_iter().map(move |t| format!("Q {q:08X} {s} {t}"))).collect()
    }

    /// (r458) The placed holders of the base items a script's properties name: (item, holder ref) for each placed reference whose base
    /// record's starting items hold the item (inventories.rs `bases_holding`), the holders in a named location's cell only when any is.
    fn held_by(&self, props: Option<&Props>) -> Vec<(u32, u32)> {
        let inv = crate::inventories::Inventories::global();
        let world = &self.model.world;
        let mut out = Vec::new();
        for v in props.into_iter().flat_map(|m| m.values()).filter(|v| v.h.form != 0 && v.h.alias < 0) {
            let bases = inv.bases_holding(v.h.form);
            if bases.is_empty() {
                continue;
            }
            let refs: Vec<u32> = world.refs.iter().filter(|(_, x)| bases.contains(&x.base)).map(|(&r, _)| r).collect();
            let named: Vec<u32> = refs.iter().copied().filter(|r| world.cells.get(&world.refs[r].cell).is_some_and(|c| c.location != 0)).collect();
            for r in if named.is_empty() { refs } else { named } {
                if !out.contains(&(v.h.form, r)) {
                    out.push((v.h.form, r));
                }
            }
        }
        out
    }

    /// Every setter the server knows, by (quest, stage): the texts of `path_setters`, without their `S ..` head. `scene_quests`: the
    /// quests whose scenes' fragments are read too (each scene's fragments run through the VM's reader: the path's quests for the
    /// path table, every bound quest for `kill_setters`).
    fn setters_by(&mut self, scene_quests: &std::collections::BTreeSet<u32>) -> BTreeMap<(u32, i32), Vec<String>> {
        let form_of: BTreeMap<String, u32> = self.model.bindings.iter().map(|(&f, b)| (b.editor_id.to_ascii_lowercase(), f)).collect();
        let prop = |v: &str| v.strip_prefix("::").and_then(|x| x.strip_suffix("_var")).map(str::to_string);
        // (the quest and stage one call sets, by the script's properties; `owner`: the quest of a fragment's or an alias's script)
        // (r458) (quest, property) -> the form a quest script's property holds, for `owner.<property>` (set_stage_calls)
        let quest_prop: BTreeMap<(u32, String), u32> = self.model.bindings.iter().flat_map(|(&q, b)| b.props.values().flat_map(move |m| m.iter().filter(|(_, v)| v.h.form != 0).map(move |(k, v)| ((q, k.to_ascii_lowercase()), v.h.form)))).collect();
        let resolve = |c: &Call, props: Option<&Props>, owner: u32| -> Option<(u32, i32)> {
            let q = match (prop(&c.1), c.1.strip_prefix("owner.")) {
                (_, Some(p)) => quest_prop.get(&(owner, p.to_string())).copied().filter(|&f| v_is_quest(&form_of, f))?,
                (Some(p), _) => props.and_then(|m| m.get(&p)).map(|v| v.h.form).filter(|&f| f != 0 && v_is_quest(&form_of, f))?,
                (None, None) => owner,
            };
            let s = match &c.2 {
                Ok(n) => *n,
                Err(v) => props.and_then(|m| m.get(&prop(v)?)).map(|v| v.as_int())?,
            };
            (q != 0).then_some((q, s))
        };
        fn v_is_quest(form_of: &BTreeMap<String, u32>, f: u32) -> bool {
            form_of.values().any(|&q| q == f)
        }
        let forms = |props: Option<&Props>| -> String {
            let v: Vec<String> = props.into_iter().flat_map(|m| m.iter()).filter(|(_, v)| v.h.form != 0 && v.h.alias < 0).map(|(k, v)| format!("{k}:{:08X}", v.h.form)).collect();
            if v.is_empty() { String::new() } else { format!(" props={}", v.join(",")) }
        };
        let mut memo = BTreeMap::new();
        // (quest, stage) -> the setters' texts
        let mut by: BTreeMap<(u32, i32), Vec<String>> = BTreeMap::new();
        let mut infos: Vec<((u32, i32), u32, String)> = Vec::new();
        let bindings = self.model.bindings.clone();
        let world = self.model.world.clone();
        // (r539) the forms some script registers for updates (`update_registrations`): a quest whose own or aliases' scripts register on
        // self, a placed reference's or base's scripts, and every form a script registers through a property. An OnUpdate setter of a
        // form not in it never runs: MQ206Script.OnUpdate sets MQ206 20, and nothing registers MQ206 (only QF_MQ205 registers MQ205)
        let mut updated: std::collections::BTreeSet<u32> = std::collections::BTreeSet::new();
        for (&q, b) in &bindings {
            let mut all = b.scripts.clone();
            all.extend(b.alias_scripts.values().flatten().cloned());
            let (own, via) = self.update_registrations(&all);
            if own {
                updated.insert(q);
            }
            let held = b.props.values().chain(b.alias_props.values().flat_map(|m| m.values()));
            for m in held {
                updated.extend(m.iter().filter(|(k, _)| via.iter().any(|p| k.eq_ignore_ascii_case(p))).map(|(_, v)| v.h.form).filter(|&f| f != 0));
            }
        }
        for (&form, scripts) in &world.props {
            let names: Vec<String> = scripts.keys().cloned().collect();
            let (own, via) = self.update_registrations(&names);
            if own {
                updated.insert(form);
            }
            for m in scripts.values() {
                updated.extend(m.iter().filter(|(k, _)| via.iter().any(|p| k.eq_ignore_ascii_case(p))).map(|(_, v)| v.h.form).filter(|&f| f != 0));
            }
        }
        let timer_dead = |head: &str, forms: &[u32]| head.starts_with("kind=timer ") && !forms.iter().any(|f| updated.contains(f));
        for (&q, b) in &bindings {
            let fwd = self.stage_forwarders(&b.scripts);
            for s in &b.scripts {
                let props = b.props.get(&s.to_ascii_lowercase());
                let mut calls = self.set_stage_calls(s, &mut memo);
                if !fwd.is_empty() {
                    calls.extend(self.forwarded_calls(s, &fwd));
                }
                for c in calls {
                    let Some(to) = resolve(&c, props, q) else { continue };
                    let frags: Vec<i32> = b.fragments.iter().filter(|f| f.script.eq_ignore_ascii_case(s) && f.function.eq_ignore_ascii_case(&c.0)).map(|f| f.stage).collect();
                    if frags.is_empty() {
                        let mut t = format!("kind={} src={s}.{} quest={q:08X}", kind_of(&c.0), c.0);
                        if let Some(f) = c.1.strip_prefix("call.") {
                            t.push_str(&format!(" via=call.{f}"));
                        }
                        if kind_of(&c.0) == "location" {
                            t.push_str(&self.location_tests(s, &c.0, to.1, props, &b.props));
                        }
                        if timer_dead(&t, &[q]) {
                            continue;
                        }
                        by.entry(to).or_default().push(t);
                    }
                    for at in frags {
                        // (a stage with several fragments has them as alternatives under the record's conditions, which no script shows:
                        // MQ202 10 has three, one sets 20; only a stage's single fragment can be said to always run)
                        let alone = b.fragments.iter().filter(|f| f.stage == at).count() == 1;
                        let always = (alone && self.sets_always(s, &c.0, to.1)) as u8;
                        let via = match (c.1.strip_prefix("call."), c.1.strip_prefix("owner.")) {
                            (Some(f), _) => format!(" via=call.{f}"),
                            (_, Some(p)) => format!(" via=owner.{p}"),
                            _ => String::new(),
                        };
                        by.entry(to).or_default().push(format!("kind=fragment src={s}.{} quest={q:08X} at={at} always={always}{via}", c.0));
                    }
                }
            }
            for (&alias, scripts) in &b.alias_scripts {
                for s in scripts {
                    let props = b.alias_props.get(&alias).and_then(|m| m.get(&s.to_ascii_lowercase()));
                    for c in self.set_stage_calls(s, &mut memo) {
                        let Some(to) = resolve(&c, props, q) else { continue };
                        let mut r = self.model.fill_pub(q, alias);
                        if r == 0 {
                            r = self.model.start_fill(q, alias);
                        }
                        for head in self.event_parts(s, &c, to.1, props) {
                        if timer_dead(&head, &[q]) {
                            continue;
                        }
                        let mut t = format!("{head} quest={q:08X} alias={alias} ref={r:08X}");
                        if r == super::PLAYER_REF {
                            t.push_str(" player=1");
                        }
                        if let (Some(&base), Some(&at)) = (b.creates.get(&alias), b.create_at.get(&alias)) {
                            let mut h = self.model.fill_pub(q, at);
                            if h == 0 {
                                h = self.model.start_fill(q, at);
                            }
                            t.push_str(&format!(" item={base:08X} at_alias={at} holder={h:08X} in={}", b.create_in.contains(&alias) as u8));
                        }
                        t.push_str(&forms(props));
                        if t.starts_with("kind=cast ") {
                            t.push_str(&cast_word(props));
                        }
                        if t.starts_with("kind=location ") {
                            // (r457: which location the handler compares the new one with)
                            t.push_str(&self.location_tests(s, &c.0, to.1, props, &b.props));
                        }
                        // (r458) the player's own take (OnItemAdded) of a base item its script names: the placed containers and
                        // actors whose starting items hold that item (data/inventories.txt), one line each; a holder in a cell of a
                        // named location before one in a dev cell with none (the QA chest 000E4CB2 holds every key)
                        if r == super::PLAYER_REF && t.starts_with("kind=take ") && !b.creates.contains_key(&alias) {
                            let held = self.held_by(props);
                            if !held.is_empty() {
                                for (item, h) in held {
                                    by.entry(to).or_default().push(format!("{t} item={item:08X} holder={h:08X}"));
                                }
                                continue;
                            }
                        }
                        by.entry(to).or_default().push(t);
                        }
                    }
                }
            }
        }
        for (&info, (s, b, e)) in &world.info_fragments {
            let owner = world.info_quests.get(&info).copied().unwrap_or(0);
            let props = world.props.get(&info).and_then(|m| m.get(&s.to_ascii_lowercase()));
            for c in self.set_stage_calls(s, &mut memo) {
                if ![b, e].iter().any(|f| f.as_ref().is_some_and(|f| f.eq_ignore_ascii_case(&c.0))) {
                    continue;
                }
                if let Some(to) = resolve(&c, props, owner) {
                    infos.push((to, info, format!("src={s}.{} quest={owner:08X}", c.0)));
                }
            }
        }
        for (&p, (s, fns)) in &world.package_fragments {
            let owner = self.model.package_quest(p);
            let props = world.props.get(&p).and_then(|m| m.get(&s.to_ascii_lowercase()));
            for c in self.set_stage_calls(s, &mut memo) {
                if !fns.iter().flatten().any(|f| f.eq_ignore_ascii_case(&c.0)) {
                    continue;
                }
                if let Some(to) = resolve(&c, props, owner) {
                    by.entry(to).or_default().push(format!("kind=package src={s}.{} quest={owner:08X} package={p:08X}", c.0));
                }
            }
        }
        let mut of_base: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for (&r, x) in world.refs.iter() {
            of_base.entry(x.base).or_default().push(r);
        }
        let boxes: BTreeMap<u32, String> = self.trigger_volumes().into_iter().map(|v| (v.0, format!(" box={:.0},{:.0},{:.0}", v.3[0], v.3[1], v.3[2]))).collect();
        for (&form, scripts) in &world.props {
            if world.info_fragments.contains_key(&form) || world.package_fragments.contains_key(&form) {
                continue;
            }
            for (s, props) in scripts {
                for c in self.set_stage_calls(s, &mut memo) {
                    let Some(to) = resolve(&c, Some(props), 0) else { continue };
                    // (a placed reference's own script, else its base's on each of that base's placed references)
                    let refs: Vec<u32> = if world.refs.contains_key(&form) { vec![form] } else { of_base.get(&form).cloned().unwrap_or_default() };
                    for head in self.event_parts(s, &c, to.1, Some(props)) {
                        if timer_dead(&head, &[&[form][..], &refs[..]].concat()) {
                            continue;
                        }
                        // (r539) an item's own equip handler that checks the equipper is the player (ElderScrollScript.OnEquipped:
                        // `akActor == Game.GetPlayer()`) is a player's act: the player equips (reads) that item, at the trigger the
                        // handler asks (`TimeWoundTrigger.IsTriggerReady()`), not anything done at the item's own placements
                        if head.starts_with("kind=equip ") {
                            if let Some(places) = self.player_equip_places(s, &c.0, props, &boxes) {
                                let item = if world.refs.contains_key(&form) { world.refs[&form].base } else { form };
                                let t = format!("{head} player=1 item={item:08X}");
                                if places.is_empty() {
                                    by.entry(to).or_default().push(t.clone());
                                }
                                for r in places {
                                    let x = &world.refs[&r];
                                    let place = format!(" cell={:08X} pos={:.0},{:.0},{:.0}", x.cell, x.pos[0], x.pos[1], x.pos[2]);
                                    by.entry(to).or_default().push(format!("{t} ref={r:08X}{place}{}", boxes.get(&r).cloned().unwrap_or_default()));
                                }
                                continue;
                            }
                        }
                        if refs.is_empty() {
                            by.entry(to).or_default().push(format!("{head} base={form:08X}"));
                        }
                        for &r in &refs {
                            let x = &world.refs[&r];
                            let place = format!(" cell={:08X} pos={:.0},{:.0},{:.0}", x.cell, x.pos[0], x.pos[1], x.pos[2]);
                            by.entry(to).or_default().push(format!("{head} ref={r:08X}{place}{}", boxes.get(&r).cloned().unwrap_or_default()));
                        }
                    }
                }
            }
        }
        let mut scene_rows: Vec<(u32, u32, i32, i32)> = Vec::new();
        if let Some(sc) = self.scenes.as_ref() {
            for &q in scene_quests {
                for f in sc.of_quest(q) {
                    // (r520) at_phase: the phase whose fragment sets it (-1 begin, 2147483647 end), for the generator's party rule
                    let at: Vec<(i32, i32)> = sc.stage_phases(f, &mut self.vm);
                    for s in sc.stages_set(f, &mut self.vm) {
                        let ph = at.iter().filter(|(n, _)| *n == s).map(|(_, p)| *p).min().unwrap_or(i32::MAX);
                        scene_rows.push((q, f, s, ph));
                    }
                }
            }
        }
        // (r533) a scene's dialogue starters: an info whose fragment Starts the scene through its quest script's property
        // (`GetOwningQuest() as X`, `propget <scene prop>`, `callmethod start`), with the window of the scene quest's stage its
        // conditions give (GetStage, func 58). MQ201LeavePartyScene 000665EE: info 000362CB, MQ201 100..129 (stage 120's fragment,
        // its other starter, is set by nothing in the game). path_setters turns the window into the path's stage (started_at).
        let mut info_starts: BTreeMap<u32, Vec<(u32, i32, i32)>> = BTreeMap::new();
        if let Some(d) = self.dialogue.as_ref() {
            use crate::papyrus::pex::Op;
            for (&info, x) in &d.infos {
                let Some(fr) = x.fragment.as_ref() else { continue };
                let Some(q) = d.topics.get(&x.topic).map(|t| t.quest) else { continue };
                let Some(b) = self.model.bindings.get(&q) else { continue };
                let scene_props: BTreeMap<String, u32> =
                    b.props.values().flat_map(|m| m.iter().map(|(k, v)| (k.to_ascii_lowercase(), v.h.form))).collect();
                let Some(sc) = self.vm.get_script(&fr.script) else { continue };
                for func in [fr.begin.as_ref(), fr.end.as_ref()].into_iter().flatten() {
                    let Some(code) = sc.states.get("").and_then(|fns| fns.get(&func.to_lowercase())).map(|f| f.code.clone()) else { continue };
                    let mut held: BTreeMap<String, u32> = BTreeMap::new();
                    for ins in &code {
                        if ins.op == Op::PropGet && ins.args.len() >= 3 {
                            if let Some(&form) = scene_props.get(&ins.args[0].s().to_ascii_lowercase()) {
                                held.insert(ins.args[2].s().to_ascii_lowercase(), form);
                            }
                        } else if ins.op == Op::CallMethod && ins.args.len() >= 2 && matches!(ins.args[0].s().to_lowercase().as_str(), "start" | "forcestart") {
                            if let Some(&form) = held.get(&ins.args[1].s().to_ascii_lowercase()) {
                                let (mut lo, mut hi) = (i32::MIN, i32::MAX);
                                for c in x.conds.iter().filter(|c| c.func == 58 && c.p1 == q && !c.is_or()) {
                                    let v = f32::from_bits(c.value_bits) as i32;
                                    match c.op() {
                                        0 => (lo, hi) = (lo.max(v), hi.min(v)),
                                        2 => lo = lo.max(v + 1),
                                        3 => lo = lo.max(v),
                                        4 => hi = hi.min(v - 1),
                                        5 => hi = hi.min(v),
                                        _ => {}
                                    }
                                }
                                info_starts.entry(form).or_default().push((info, lo, hi));
                            }
                        }
                    }
                }
            }
        }
        for (q, f, s, ph) in scene_rows {
            // (r520 agent5) started_at: the quest's stages whose fragments Start this scene (Story::scene_starters, nothing playing
            // here): the generator counts the scene's earlier path stages only from its start (MQ101 250 starts KeepIntroSceneA)
            let st: Vec<String> = match u16::try_from(s) {
                Ok(s16) => self.scene_starters(q, s16).into_iter().filter(|&(sf, _)| sf == f).map(|(_, a)| a.to_string()).collect(),
                Err(_) => Vec::new(),
            };
            let mut st = if st.is_empty() { String::new() } else { format!(" started_at={}", st.join(",")) };
            for (info, lo, hi) in info_starts.get(&f).into_iter().flatten().filter(|&&(_, lo, hi)| lo <= hi) {
                st.push_str(&format!(" start_info={info:08X}:{lo}..{hi}"));
            }
            by.entry((q, s)).or_default().push(format!("kind=scene scene={f:08X} quest={q:08X} at_phase={ph}{st}"));
        }
        // (r458) a scene topic's line (its topic said by a scene's dialogue action, scenes.txt `SA .. dialogue alias= topic=`) is the
        // scene's: said by that action's alias when the scene reaches it (the server's scenes run its fragment, run_topic_info), never
        // a player's Talk. MQ101 310 -> 315: MQ101KeepScene2A's Ralof (alias 1) or 2B's Hadvar (alias 12)
        let infos: Vec<((u32, i32), u32, String)> = infos
            .into_iter()
            .filter(|(to, info, t)| {
                let topic = self.dialogue.as_ref().and_then(|d| d.infos.get(info)).map_or(0, |i| i.topic);
                let acts = self.scenes.as_ref().map_or(Vec::new(), |sc| if topic == 0 { Vec::new() } else { sc.topic_actions(topic) });
                for &(scene, alias, phase) in &acts {
                    let q = self.scenes.as_ref().and_then(|sc| sc.quest_of(scene)).unwrap_or(0);
                    by.entry(*to).or_default().push(format!("kind=scene scene={scene:08X} line={info:08X} phase={phase} speaker_alias={q:08X}:{alias} {t}"));
                }
                acts.is_empty()
            })
            .collect();
        // (the lines' speakers, as the dialogue lab resolves a line's conditions: GetIsID's placed NPC, an alias's fill)
        {
            let mut lab = crate::dialoguelab::Lab::new(self, BTreeMap::new());
            for (to, info, t) in infos {
                let w = lab.want_of(info);
                let sp = lab.speaker_for(&w, 0).unwrap_or(0);
                let al = w.alias_speaker.map_or(String::new(), |(q, a)| format!(" speaker_alias={q:08X}:{a}"));
                by.entry(to).or_default().push(format!("kind=talk info={info:08X} speaker={sp:08X}{al} {t}"));
            }
        }
        by
    }

    /// (mq-run round 401) The kill-set stages of every quest, for each stage whose every setter the server knows is an actor's OnDeath
    /// / OnDying (`setters_by`'s `kind=death`: an alias script's or a placed actor's own, a literal stage or a property's, through the
    /// helpers) or a stage's own fragment (the server runs each when it sets that stage: MQ106 150 is Sahloknir's OnDeath's and MQ201
    /// 1's catch-up fragment's). A stage a line, a scene, a package or a quest function sets too is not one, nor one a player alias's
    /// death sets.
    ///
    /// The table is the checked-in file (`KILL_STAGES`, server-rs/data/kill-stages.txt), cut to the quests this story has bound: read
    /// in no time and without touching the story. It is NOT scanned here: the scan (`kill_stages_scan`) asks every scripted alias of
    /// every quest for its fill, and a fill is made on first ask (sk-papyrus `Model::fill`), so scanning a live story fills aliases
    /// the story had not filled (round 401: leg 03's MQ103 alias 52, the Dragonstone's holder 0009BCD6, became an alias holder, the
    /// census's 7th game-run actor against the pin 6, and the party's rows went to him). tests/path_setters.rs holds the file to the
    /// scan of a throwaway story.
    pub fn kill_stages(&mut self) -> &BTreeMap<(u32, u16), KillStage> {
        if self.kill_stages.is_none() {
            let m = parse_kill_stages(KILL_STAGES).into_iter().filter(|(k, _)| self.model.bindings.contains_key(&k.0)).collect();
            self.kill_stages = Some(m);
        }
        self.kill_stages.as_ref().unwrap()
    }

    /// The kill-set stages read from the scripts and records (seconds). For a THROWAWAY story only (the file's maker and its test):
    /// it fills aliases on first ask and sets the dialogue lab's player skills; never call it on a story that is being played.
    pub fn kill_stages_scan(&mut self) -> BTreeMap<(u32, u16), KillStage> {
        let field = |l: &str, k: &str| l.split_whitespace().find_map(|w| w.strip_prefix(k).map(str::to_string));
        let hex = |x: Option<String>| x.and_then(|x| u32::from_str_radix(&x, 16).ok()).unwrap_or(0);
        let mut m = BTreeMap::new();
        // (the scenes' fragments are read for the candidates' quests alone, once a quest)
        let mut scene_sets: BTreeMap<u32, Vec<i32>> = BTreeMap::new();
        for ((q, s), lines) in self.setters_by(&Default::default()) {
            if !(0..=u16::MAX as i32).contains(&s) || !lines.iter().all(|l| l.starts_with("kind=death ") || l.starts_with("kind=fragment ")) {
                continue;
            }
            let mut k = KillStage::default();
            for l in &lines {
                if l.starts_with("kind=fragment ") {
                    k.fragments.push((hex(field(l, "quest=")), field(l, "at=").and_then(|x| x.parse().ok()).unwrap_or(0)));
                } else {
                    k.deaths.push((hex(field(l, "quest=")), field(l, "alias=").and_then(|x| x.parse().ok()).unwrap_or(-1), hex(field(l, "ref="))));
                }
            }
            if k.deaths.is_empty() || k.deaths.iter().any(|x| x.2 == super::PLAYER_REF) {
                continue;
            }
            if !scene_sets.contains_key(&q) {
                let v = match self.scenes.as_ref() {
                    Some(sc) => sc.of_quest(q).into_iter().flat_map(|f| sc.stages_set(f, &mut self.vm)).collect(),
                    None => Vec::new(),
                };
                scene_sets.insert(q, v);
            }
            if !scene_sets[&q].contains(&s) {
                m.insert((q, s as u16), k);
            }
        }
        m
    }

    /// (round 401) The actors whose death sets `quest`'s kill-set `stage` (`kill_stages`), each alias as the story has it filled now
    /// (an alias whose fill would have to be asked is not known here).
    /// Empty: not a kill-set stage, one of its actors is not known here (nothing to hold a report against), or a stage whose fragment
    /// sets it too is done here (the server ran that fragment: the stage is its own run's to have set or not).
    pub fn kill_setters(&mut self, quest: u32, stage: u16) -> Vec<u32> {
        let Some(k) = self.kill_stages().get(&(quest, stage)).cloned() else { return Vec::new() };
        if k.fragments.iter().any(|&(q, t)| self.is_done(q, t)) {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (owner, alias, r) in k.deaths {
            // (read, never asked: `start_fill` is the fill the story has made, or a forced reference's / a unique actor's; asking
            // (`fill_pub`) would make the fill, and a report's check must leave the story as it found it)
            let a = if alias >= 0 { self.model.start_fill(owner, alias) } else { r };
            if a == 0 || a == super::PLAYER_REF {
                return Vec::new();
            }
            if !out.contains(&a) {
                out.push(a);
            }
        }
        out
    }

    /// (round 401, `SK_REPORT_KILL_STRICT`) Why a game's report of (quest, stage) is not the game's to make: only an actor's death
    /// sets it (`kill_setters`) and the server has no death of any such actor (`is_dead`: its own fight's, a ledgered fact's, a
    /// script's Kill). The server's death runs the OnDeath that sets the stage; a game that reports it had the actor die in its own
    /// engine. Leg 6 (batch-1206-1539): a raised Sahloknir in the host's engine, MQ106 150 his OnDeath's alone. (r987) So too when the
    /// server has no such actor at all (MQ102 26: its aliases 1 and 3 are optional, empty in this story): what is not here did not die
    /// here. None: this rule has nothing to say of it (main.rs refuses the report all the same, r984).
    pub fn kill_report_block(&mut self, quest: u32, stage: u16) -> Option<String> {
        // (r879: SK_REPORT_KILL_STRICT retired, always on)
        let actors = self.kill_setters(quest, stage);
        if actors.is_empty() {
            let k = self.kill_stages().get(&(quest, stage)).cloned()?;
            if k.fragments.iter().any(|&(q, t)| self.is_done(q, t)) {
                return None;
            }
            let empty: Vec<String> = k.deaths.iter().filter(|d| d.1 >= 0 && self.model.start_fill(d.0, d.1) == 0).map(|d| format!("{:08X}'s alias {}", d.0, d.1)).collect();
            // (one that is dead sets it, whoever else is missing)
            let died = k.deaths.iter().any(|d| {
                let a = if d.1 >= 0 { self.model.start_fill(d.0, d.1) } else { d.2 };
                a != 0 && self.is_dead(a)
            });
            return (!empty.is_empty() && !died).then(|| format!("a kill's stage (only the death of {} sets it, and the server has nobody there)", empty.join(" or ")));
        }
        if actors.iter().any(|&a| self.is_dead(a)) {
            return None;
        }
        let names: Vec<String> = actors.iter().take(4).map(|a| format!("{a:08X}")).collect();
        Some(format!("a kill's stage (only the death of {} sets it, and the server has no such death)", names.join(" ")))
    }
}

/// (round 401) The kill-set stages of the game's own quests, made by `Story::kill_stages_scan` on the proof catalogue and held to it
/// by tests/path_setters.rs (`SK_WRITE_KILL_STAGES=1` there rewrites it). Rows: `K <quest> <stage> deaths=<quest>:<alias or
/// -1>:<ref>,.. [fragments=<quest>:<stage>,..]`, forms in hex.
pub const KILL_STAGES: &str = include_str!("../data/kill-stages.txt");

/// `KILL_STAGES`' text of a table.
pub fn kill_stages_text(m: &BTreeMap<(u32, u16), KillStage>) -> String {
    let mut out = String::from("# The kill-set stages (story/pathsetters.rs `Story::kill_stages`): the stages only an actor's OnDeath / OnDying sets (and a stage's own\n# fragment). Made by `Story::kill_stages_scan`; tests/path_setters.rs holds this file to the scan (SK_WRITE_KILL_STAGES=1 rewrites it).\n# K <quest> <stage> deaths=<alias's quest>:<alias or -1>:<reference>,.. [fragments=<quest>:<stage>,..]\n");
    for ((q, s), k) in m {
        let d: Vec<String> = k.deaths.iter().map(|x| format!("{:08X}:{}:{:08X}", x.0, x.1, x.2)).collect();
        out.push_str(&format!("K {q:08X} {s} deaths={}", d.join(",")));
        if !k.fragments.is_empty() {
            let f: Vec<String> = k.fragments.iter().map(|x| format!("{:08X}:{}", x.0, x.1)).collect();
            out.push_str(&format!(" fragments={}", f.join(",")));
        }
        out.push('\n');
    }
    out
}

/// A `KILL_STAGES` text's table (a row that does not read is dropped: the file's test holds every row).
pub fn parse_kill_stages(text: &str) -> BTreeMap<(u32, u16), KillStage> {
    let hex = |x: &str| u32::from_str_radix(x, 16).ok();
    let mut m = BTreeMap::new();
    for l in text.lines().filter(|l| l.starts_with("K ")) {
        let p: Vec<&str> = l.split_whitespace().collect();
        let (Some(q), Some(s)) = (p.get(1).and_then(|x| hex(x)), p.get(2).and_then(|x| x.parse::<u16>().ok())) else { continue };
        let mut k = KillStage::default();
        for w in &p[3..] {
            if let Some(v) = w.strip_prefix("deaths=") {
                k.deaths.extend(v.split(',').filter_map(|d| {
                    let x: Vec<&str> = d.split(':').collect();
                    Some((hex(x.first()?)?, x.get(1)?.parse().ok()?, hex(x.get(2)?)?))
                }));
            } else if let Some(v) = w.strip_prefix("fragments=") {
                k.fragments.extend(v.split(',').filter_map(|d| d.split_once(':').and_then(|(a, b)| Some((hex(a)?, b.parse().ok()?)))));
            }
        }
        m.insert((q, s), k);
    }
    m
}

/// The path file's rows: `<n> <quest editor id> <stage> ..`.
pub fn read_path(text: &str) -> Vec<(String, u16)> {
    text.lines()
        .filter_map(|l| {
            let p: Vec<&str> = l.split_whitespace().collect();
            (p.len() >= 4 && p[0].chars().all(|c| c.is_ascii_digit())).then(|| p[2].parse().ok().map(|s| (p[1].to_string(), s))).flatten()
        })
        .collect()
}

/// (r520) ` word=<SHOU>:<word 0..2>` for each distinct shout word a cast handler's forms name (`word_of`); "" when none does (a
/// spell's own cast: the line stays kind=cast with its forms, and the table says what the script wants)
fn cast_word(props: Option<&Props>) -> String {
    let mut words: Vec<(u32, u8)> = props.into_iter().flat_map(|m| m.values()).filter_map(|v| word_of(v.h.form)).collect();
    words.sort();
    words.dedup();
    words.iter().map(|(s, l)| format!(" word={s:08X}:{l}")).collect()
}

/// (r520) The shout word a script's form names: (SHOU, word 0..2) whose spell (what the shouter's scripts hear as `OnSpellCast`) or
/// one of whose magic effects (what a reached actor's scripts hear as `OnMagicEffectApply`) is `form`. MQ104PlayerScript's
/// ForcePushSpell 00013E09 and MQ105ShoutTargetScript's PushEffect 00013E08 are both Unrelenting Force's FIRST word: a party that
/// shouts its third reaches the Greybeard with another effect and the stage never comes. None: no word casts it (a spell's own cast).
pub fn word_of(form: u32) -> Option<(u32, u8)> {
    if form == 0 {
        return None;
    }
    let ported = sk_sim::combat::shouts::DEFS.iter().find_map(|d| {
        d.words.iter().position(|w| w.spell == form || w.aimed == form || w.mgef[0] == form).map(|l| (d.form, l as u8))
    });
    ported.or_else(|| crate::voice::WORD_EFFECTS.iter().find(|e| e.2 == form || e.3.contains(&form)).map(|e| (e.0, e.1)))
}

#[cfg(test)]
mod r520_tests {
    use super::*;

    #[test]
    fn a_scripts_spell_or_effect_names_the_shout_word_that_casts_it() {
        assert_eq!(word_of(0x0001_3E09), Some((0x0001_3E07, 0)), "ForcePushSpell: Unrelenting Force word 1's spell");
        assert_eq!(word_of(0x0001_3E08), Some((0x0001_3E07, 0)), "PushEffect: Unrelenting Force word 1's effect");
        assert_eq!(word_of(0x0007_F82F), Some((0x0001_3E07, 2)));
        assert_eq!(word_of(0x0004_9454), Some((0x0004_6B8C, 2)), "Call Dragon's third (voice::WORD_EFFECTS)");
        assert_eq!(word_of(0x0002_F7B9), None, "SprintEffect: not a cone word here");
        assert_eq!(word_of(0), None);
        assert_eq!(kind_of("onspellcast"), "cast");
        assert_eq!(kind_of("onmagiceffectapply"), "cast");
    }
}
