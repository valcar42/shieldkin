//! The static dialogue audit (no game, no server run): what the dialogue catalogue (dialogue.txt, the same `Dialogue::parse` the
//! server loads) asks of the server, and what the server does not serve yet.
//!
//! - **Conditions.** Every condition function the quests' dialogue conditions (QC) and the infos' conditions (IC) use, with counts
//!   per quest, and whether the decompiled condition engine runs it (`sk_sim::ai::conditions::supported`). A condition the engine
//!   does not run is unknown (three-valued, `list_true`): a talk whose result hangs on it is refused (talk.rs `refused
//!   ... unsupported-<func>`). Run-on 7 (story event data) is a gap of its own (`item_true` refuses it).
//! - **Fragments.** Every info's Begin / End fragment, walked statically through its compiled script (sk-papyrus `pex`): each call
//!   resolved through the declared types (locals, parameters, script variables) and the scripts' parents, into non-native script
//!   functions (followed, bounded) and natives, each native checked against the model's bound natives (`Model::has_native`): an
//!   unbound native returns its type's default in the VM (vm.rs), so the line's effect is silently missing.
//! - **Ranked gaps.** Each gap ranked by what it blocks: main-quest (MQ*) lines first, then all lines; a quest-level condition
//!   blocks every line of its quest.
//!
//! `shieldkin-dialogue-audit` (src/bin) prints the summary and writes the JSON; `tools/test/dialogue_audit.py` checks it against
//! the allow-list (the ratchet) for `run.py --suite dialogueaudit`.
use crate::papyrus::model::Model;
use crate::papyrus::pex::{self, Arg, Function, Op, Script};
use sk_sim::ai::conditions::{function_name, supported, Item};
use sk_sim::ai::dialogue::Dialogue;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// The main quest: quests whose editor id begins "MQ" (MQ101..MQ306, MQ00, and their dialogue and scene quests).
pub fn is_main_quest(edid: &str) -> bool {
    edid.len() >= 2 && edid[..2].eq_ignore_ascii_case("MQ")
}

/// A gap's key: a condition function (`cond:<n>`), a run-on the engine port refuses (`runon:<n>`), an unbound native
/// (`native:<Owner.Method>`), a fragment script or function that is not there (`script:<name>`).
#[derive(Clone, Debug, Default)]
pub struct Gap {
    pub key: String,
    pub what: String,
    /// infos whose own conditions or fragment hold it
    pub infos: BTreeSet<u32>,
    /// infos blocked through their quest's dialogue conditions
    pub quest_infos: BTreeSet<u32>,
    pub quests: BTreeMap<String, usize>,
    /// the speakers (GetIsID on the subject) of the infos it holds
    pub speakers: BTreeSet<u32>,
    /// talkable infos it holds that are bound to no one speaker: each can refuse ANY conversation while its quest runs (the menu
    /// and the greeting read every running quest's top-level and Hello topics)
    pub any_conv: BTreeSet<u32>,
    /// some of `any_conv` belong to a quest that runs from the first moment (Start Game Enabled)
    pub always: bool,
}

impl Gap {
    pub fn blocked(&self) -> BTreeSet<u32> {
        self.infos.union(&self.quest_infos).copied().collect()
    }
}

#[derive(Clone, Debug, Default)]
pub struct FuncUse {
    pub func: u16,
    pub served: bool,
    pub info_items: usize,
    pub quest_items: usize,
    pub infos: BTreeSet<u32>,
    pub per_quest: BTreeMap<String, usize>,
}

#[derive(Clone, Debug, Default)]
pub struct NativeUse {
    pub bound: bool,
    pub infos: BTreeSet<u32>,
    pub per_quest: BTreeMap<String, usize>,
}

#[derive(Default)]
pub struct Audit {
    pub quests: usize,
    pub topics: usize,
    pub infos: usize,
    pub mq_infos: usize,
    pub fragments: usize,
    pub functions: BTreeMap<u16, FuncUse>,
    pub natives: BTreeMap<String, NativeUse>,
    pub gaps: BTreeMap<String, Gap>,
    /// info -> its owning quest's editor id
    pub quest_of: BTreeMap<u32, String>,
}

/// The owning quest of an info (its topic's quest), by editor id.
pub fn info_quest(d: &Dialogue, info: u32) -> (u32, String) {
    let q = d.infos.get(&info).and_then(|i| d.topics.get(&i.topic)).map_or(0, |t| t.quest);
    (q, d.quests.get(&q).map_or_else(|| format!("{q:08X}"), |x| x.edid.clone()))
}

/// The speakers an info names: GetIsID (72) on the subject (run-on 0), compared == 1.
pub fn speakers_of(conds: &[Item]) -> Vec<u32> {
    conds.iter().filter(|c| c.func == 72 && c.run_on == 0 && c.op() == 0 && f32::from_bits(c.value_bits) == 1.0).map(|c| c.p1).collect()
}

/// The topics a Talk reaches, with the shortest path of (topic, info) said before each can be chosen (empty: a root), and the Hello
/// greeting topics. Roots are what `dialogue::menu` and `greeting` read for every conversation: the start topics of the player
/// branches flagged top-level or blocking, and the Hello topics (category misc, subtype Hello); then, breadth first, every topic a
/// reachable info offers as a choice.
pub fn talk_reach(d: &Dialogue) -> (BTreeMap<u32, Vec<(u32, u32)>>, BTreeSet<u32>) {
    use sk_sim::ai::dialogue::{branch_flag, BRANCH_PLAYER, CAT_MISC, SUB_HELLO};
    let mut paths: BTreeMap<u32, Vec<(u32, u32)>> = BTreeMap::new();
    let mut greetings = BTreeSet::new();
    let mut q = std::collections::VecDeque::new();
    for (&id, t) in &d.topics {
        let b = d.branches.get(&t.branch);
        let root = b.is_some_and(|b| b.start == id && b.category == BRANCH_PLAYER && b.flags & (branch_flag::TOP_LEVEL | branch_flag::BLOCKING) != 0);
        let hello = t.category == CAT_MISC && t.subtype == SUB_HELLO;
        if hello {
            greetings.insert(id);
        }
        if root || hello {
            paths.insert(id, Vec::new());
            q.push_back(id);
        }
    }
    while let Some(t) = q.pop_front() {
        let base = paths[&t].clone();
        for &i in d.topics.get(&t).map(|x| x.infos.as_slice()).unwrap_or(&[]) {
            let Some(inf) = d.infos.get(&i).filter(|x| !x.deleted) else { continue };
            for &c in &inf.choices {
                if !paths.contains_key(&c) && d.topics.contains_key(&c) {
                    let mut p = base.clone();
                    p.push((t, i));
                    paths.insert(c, p);
                    q.push_back(c);
                }
            }
        }
    }
    (paths, greetings)
}

/// Whether an info is bound to one speaker (GetIsID, GetIsReference or GetIsAliasRef on the subject, == 1, in an AND group of its own):
/// a false group ends the list (`list_true`), so its unknown conditions cannot refuse anyone else's conversation.
pub fn speaker_bound(conds: &[Item]) -> bool {
    let gs = sk_sim::ai::dialogue_state::groups(conds);
    gs.iter().any(|g| g.len() == 1 && {
        let c = &conds[g[0]];
        matches!(c.func, 72 | 136 | 566) && c.run_on == 0 && c.op() == 0 && f32::from_bits(c.value_bits) == 1.0
    })
}

/// A static walk of one compiled script's calls.
pub struct Scripts {
    dir: PathBuf,
    cache: BTreeMap<String, Option<Rc<Script>>>,
}

impl Scripts {
    pub fn new(dir: &Path) -> Scripts {
        Scripts { dir: dir.to_path_buf(), cache: BTreeMap::new() }
    }
    pub fn get(&mut self, name: &str) -> Option<Rc<Script>> {
        let key = name.to_ascii_lowercase();
        if let Some(s) = self.cache.get(&key) {
            return s.clone();
        }
        let s = std::fs::read(self.dir.join(format!("{key}.pex"))).ok().and_then(|b| pex::load(&b).ok()).map(Rc::new);
        self.cache.insert(key, s.clone());
        s
    }
    /// The function `method` as `cls` (or a parent) declares it: (function, the declaring script's name).
    pub fn find(&mut self, cls: &str, method: &str) -> Option<(Rc<Function>, String)> {
        let method = method.to_ascii_lowercase();
        let mut c = cls.to_string();
        for _ in 0..32 {
            if c.is_empty() {
                return None;
            }
            let s = self.get(&c)?;
            for fns in s.states.values() {
                if let Some(f) = fns.get(&method) {
                    return Some((f.clone(), s.name.clone()));
                }
            }
            c = s.parent.clone();
        }
        None
    }
    fn var_type(&mut self, script: &Script, f: &Function, name: &str) -> Option<String> {
        if name.eq_ignore_ascii_case("self") {
            return Some(script.name.clone());
        }
        let n = name.to_ascii_lowercase();
        let hit = |v: &[(String, String)]| v.iter().find(|(k, _)| k.to_ascii_lowercase() == n).map(|(_, t)| t.clone());
        if let Some(t) = hit(&f.locals).or_else(|| hit(&f.params)) {
            return Some(t);
        }
        let mut c = script.name.clone();
        for _ in 0..32 {
            let s = self.get(&c)?;
            if let Some(v) = s.variables.iter().find(|v| v.name.to_ascii_lowercase() == n) {
                return Some(v.ty.clone());
            }
            if s.parent.is_empty() {
                return None;
            }
            c = s.parent.clone();
        }
        None
    }

    /// The natives a function reaches (directly, and through the script functions it calls, `depth` deep): "Owner.Method" ->
    /// times. Calls whose object type cannot be resolved are "?.<method>".
    pub fn natives_of(&mut self, script: &str, function: &str, depth: u32, out: &mut BTreeMap<String, usize>, seen: &mut BTreeSet<String>) -> bool {
        let Some(s) = self.get(script) else { return false };
        let Some((f, owner)) = self.find(script, function) else { return false };
        let key = format!("{}.{}", owner.to_ascii_lowercase(), f.name.to_ascii_lowercase());
        if !seen.insert(key) {
            return true;
        }
        let owner_script = self.get(&owner).unwrap_or(s);
        for ins in &f.code {
            let (cls, method) = match ins.op {
                Op::CallMethod => {
                    let obj = ins.args.get(1).map(Arg::s).unwrap_or("");
                    (self.var_type(&owner_script, &f, obj), ins.args.first().map(Arg::s).unwrap_or("").to_string())
                }
                Op::CallStatic => (Some(ins.args.first().map(Arg::s).unwrap_or("").to_string()), ins.args.get(1).map(Arg::s).unwrap_or("").to_string()),
                Op::CallParent => (Some(owner_script.parent.clone()), ins.args.first().map(Arg::s).unwrap_or("").to_string()),
                _ => continue,
            };
            let Some(cls) = cls.filter(|c| !c.is_empty()) else {
                *out.entry(format!("?.{method}")).or_insert(0) += 1;
                continue;
            };
            let cls = cls.trim_end_matches("[]").to_string();
            match self.find(&cls, &method) {
                Some((g, decl)) if g.is_native => *out.entry(format!("{decl}.{}", g.name)).or_insert(0) += 1,
                Some((g, decl)) => {
                    if depth > 0 {
                        self.natives_of(&decl, &g.name, depth - 1, out, seen);
                    }
                }
                None => *out.entry(format!("{cls}.{method}?")).or_insert(0) += 1,
            }
        }
        true
    }
}

impl Audit {
    fn gap(&mut self, key: String, what: String) -> &mut Gap {
        self.gaps.entry(key.clone()).or_insert_with(|| Gap { key, what, ..Default::default() })
    }

    /// Runs the audit over the catalogue's dialogue and its compiled scripts (`scripts`: the catalogue's scripts/ directory; None:
    /// conditions only). `model` is a model with the natives bound (the same `bind_natives` the server's runs).
    pub fn run(d: &Dialogue, scripts: Option<&Path>, model: &Model) -> Audit {
        let mut a = Audit { quests: d.quests.len(), topics: d.topics.len(), ..Default::default() };
        let (reach, _) = talk_reach(d);
        let start_enabled = |q: u32| d.quests.get(&q).is_some_and(|x| x.flags & 1 != 0);
        let mut infos_of_quest: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
        for (&id, inf) in &d.infos {
            if inf.deleted {
                continue;
            }
            let (q, edid) = info_quest(d, id);
            infos_of_quest.entry(q).or_default().insert(id);
            a.quest_of.insert(id, edid);
        }
        a.infos = a.quest_of.len();
        a.mq_infos = a.quest_of.values().filter(|e| is_main_quest(e)).count();
        // the infos' own conditions
        for (&id, inf) in &d.infos {
            if inf.deleted {
                continue;
            }
            let edid = a.quest_of[&id].clone();
            let speakers = speakers_of(&inf.conds);
            let generic = reach.contains_key(&inf.topic) && !speaker_bound(&inf.conds);
            let owner = d.topics.get(&inf.topic).map_or(0, |t| t.quest);
            for c in &inf.conds {
                let u = a.functions.entry(c.func).or_insert_with(|| FuncUse { func: c.func, served: supported(c.func), ..Default::default() });
                u.info_items += 1;
                u.infos.insert(id);
                *u.per_quest.entry(edid.clone()).or_insert(0) += 1;
                let served = u.served;
                let mut keys = Vec::new();
                if !served {
                    keys.push((format!("cond:{}", c.func), format!("condition function {} {}", c.func, function_name(c.func).unwrap_or("?"))));
                }
                if c.run_on == 7 {
                    keys.push(("runon:7".to_string(), "run on story event data (run-on 7)".to_string()));
                }
                for (k, w) in keys {
                    let g = a.gap(k, w);
                    if g.infos.insert(id) {
                        *g.quests.entry(edid.clone()).or_insert(0) += 1;
                    }
                    g.speakers.extend(speakers.iter().copied());
                    if generic {
                        g.any_conv.insert(id);
                        g.always |= start_enabled(owner);
                    }
                }
            }
        }
        // the quests' dialogue conditions: every line of the quest
        for (&q, dq) in &d.quests {
            for c in &dq.conds {
                let u = a.functions.entry(c.func).or_insert_with(|| FuncUse { func: c.func, served: supported(c.func), ..Default::default() });
                u.quest_items += 1;
                *u.per_quest.entry(dq.edid.clone()).or_insert(0) += 1;
                let mut keys = Vec::new();
                if !u.served {
                    keys.push((format!("cond:{}", c.func), format!("condition function {} {}", c.func, function_name(c.func).unwrap_or("?"))));
                }
                if c.run_on == 7 {
                    keys.push(("runon:7".to_string(), "run on story event data (run-on 7)".to_string()));
                }
                let all = infos_of_quest.get(&q).cloned().unwrap_or_default();
                for (k, w) in keys {
                    let g = a.gap(k, w);
                    for &i in &all {
                        if g.quest_infos.insert(i) {
                            *g.quests.entry(dq.edid.clone()).or_insert(0) += 1;
                        }
                        let inf = &d.infos[&i];
                        if reach.contains_key(&inf.topic) && !speaker_bound(&inf.conds) {
                            g.any_conv.insert(i);
                            g.always |= dq.flags & 1 != 0;
                        }
                    }
                }
            }
        }
        // the fragments
        if let Some(dir) = scripts {
            let mut sc = Scripts::new(dir);
            for (&id, inf) in &d.infos {
                let Some(fr) = inf.fragment.as_ref().filter(|_| !inf.deleted) else { continue };
                let edid = a.quest_of[&id].clone();
                let speakers = speakers_of(&inf.conds);
                for func in [fr.begin.as_ref(), fr.end.as_ref()].into_iter().flatten() {
                    a.fragments += 1;
                    let mut natives = BTreeMap::new();
                    let mut seen = BTreeSet::new();
                    if !sc.natives_of(&fr.script, func, 4, &mut natives, &mut seen) {
                        let g = a.gap(format!("script:{}.{func}", fr.script), format!("fragment {}.{func} not in scripts/", fr.script));
                        g.infos.insert(id);
                        *g.quests.entry(edid.clone()).or_insert(0) += 1;
                        continue;
                    }
                    for n in natives.keys() {
                        let bound = !n.contains('?') && model.has_native(n);
                        let u = a.natives.entry(n.clone()).or_insert_with(|| NativeUse { bound, ..Default::default() });
                        if u.infos.insert(id) {
                            *u.per_quest.entry(edid.clone()).or_insert(0) += 1;
                        }
                        if !bound {
                            let g = a.gap(format!("native:{n}"), format!("native {n} (unbound: returns a default, its effect is missing)"));
                            if g.infos.insert(id) {
                                *g.quests.entry(edid.clone()).or_insert(0) += 1;
                            }
                            g.speakers.extend(speakers.iter().copied());
                        }
                    }
                }
            }
        }
        a
    }

    fn mq_blocked(&self, g: &Gap) -> usize {
        g.blocked().iter().filter(|i| self.quest_of.get(i).is_some_and(|e| is_main_quest(e))).count()
    }

    /// Whether a gap can stop a main-quest conversation: it holds a main-quest line, or a talkable line bound to no speaker (which the
    /// menu or the greeting of every conversation reads while its quest runs: talk.rs refuses the whole conversation).
    pub fn threatens_mq(&self, g: &Gap) -> bool {
        self.mq_blocked(g) > 0 || (!g.any_conv.is_empty() && (g.key.starts_with("cond:") || g.key.starts_with("runon:")))
    }

    /// The gaps ranked: those that can stop a main-quest conversation first; conditions (a refused conversation) before natives (a lost
    /// effect); a gap in a quest that always runs first; then main-quest lines plus lines any conversation reads; then all lines.
    pub fn ranked(&self) -> Vec<&Gap> {
        let mut v: Vec<&Gap> = self.gaps.values().collect();
        let kind = |g: &Gap| if g.key.starts_with("cond:") || g.key.starts_with("runon:") { 0 } else { 1 };
        let reach = |g: &Gap| self.mq_blocked(g) + g.any_conv.len();
        v.sort_by(|a, b| {
            self.threatens_mq(b).cmp(&self.threatens_mq(a))
                .then(kind(a).cmp(&kind(b)))
                .then((b.always && kind(b) == 0).cmp(&(a.always && kind(a) == 0)))
                .then(reach(b).cmp(&reach(a)))
                .then(b.blocked().len().cmp(&a.blocked().len()))
                .then(a.key.cmp(&b.key))
        });
        v
    }

    pub fn summary(&self, top: usize) -> String {
        let mut s = String::new();
        let cf = self.functions.values();
        let unserved: Vec<&FuncUse> = self.functions.values().filter(|u| !u.served).collect();
        s += &format!(
            "dialogue audit: {} quests, {} topics, {} infos ({} main quest), {} fragments\n",
            self.quests, self.topics, self.infos, self.mq_infos, self.fragments
        );
        s += &format!(
            "conditions: {} functions used, {} served, {} not served ({} items)\n",
            cf.len(),
            self.functions.len() - unserved.len(),
            unserved.len(),
            unserved.iter().map(|u| u.info_items + u.quest_items).sum::<usize>()
        );
        let nb = self.natives.values().filter(|n| !n.bound).count();
        s += &format!("fragment natives: {} reached, {} bound, {} unbound\n", self.natives.len(), self.natives.len() - nb, nb);
        s += &format!(
            "ranked gaps ({} in all; those that can stop a main-quest conversation first. any-conv: talkable lines bound to no speaker, read by every conversation while their quest runs; * a quest that always runs):\n",
            self.gaps.len()
        );
        for (k, g) in self.ranked().into_iter().take(top).enumerate() {
            let mut q: Vec<(&String, &usize)> = g.quests.iter().collect();
            q.sort_by(|a, b| b.1.cmp(a.1));
            let qs: Vec<String> = q.iter().take(4).map(|(e, n)| format!("{e}:{n}")).collect();
            s += &format!(
                "  {:2}. {:<40} mq {:4}  any-conv {:4}{}  all {:5}  [{}]\n",
                k + 1,
                g.key,
                self.mq_blocked(g),
                g.any_conv.len(),
                if g.always { "*" } else { " " },
                g.blocked().len(),
                qs.join(" ")
            );
        }
        s
    }

    pub fn json(&self) -> String {
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let map = |m: &BTreeMap<String, usize>| m.iter().map(|(k, v)| format!("\"{}\":{v}", esc(k))).collect::<Vec<_>>().join(",");
        let mut o = String::from("{\n");
        o += &format!(
            "\"totals\":{{\"quests\":{},\"topics\":{},\"infos\":{},\"mq_infos\":{},\"fragments\":{}}},\n",
            self.quests, self.topics, self.infos, self.mq_infos, self.fragments
        );
        o += "\"conditions\":[\n";
        let fs: Vec<String> = self
            .functions
            .values()
            .map(|u| {
                let mq = u.infos.iter().filter(|i| self.quest_of.get(i).is_some_and(|e| is_main_quest(e))).count();
                format!(
                    "{{\"func\":{},\"name\":\"{}\",\"served\":{},\"info_items\":{},\"quest_items\":{},\"infos\":{},\"mq_infos\":{},\"per_quest\":{{{}}}}}",
                    u.func,
                    function_name(u.func).unwrap_or("?"),
                    u.served,
                    u.info_items,
                    u.quest_items,
                    u.infos.len(),
                    mq,
                    map(&u.per_quest)
                )
            })
            .collect();
        o += &fs.join(",\n");
        o += "\n],\n\"natives\":[\n";
        let ns: Vec<String> = self
            .natives
            .iter()
            .map(|(n, u)| format!("{{\"native\":\"{}\",\"bound\":{},\"infos\":{},\"per_quest\":{{{}}}}}", esc(n), u.bound, u.infos.len(), map(&u.per_quest)))
            .collect();
        o += &ns.join(",\n");
        o += "\n],\n\"unserved\":[\n";
        let gs: Vec<String> = self
            .ranked()
            .iter()
            .enumerate()
            .map(|(k, g)| {
                let infos: Vec<String> = g.infos.iter().take(50).map(|i| format!("\"{i:08X}\"")).collect();
                let sp: Vec<String> = g.speakers.iter().take(50).map(|i| format!("\"{i:08X}\"")).collect();
                format!(
                    "{{\"rank\":{},\"key\":\"{}\",\"what\":\"{}\",\"threatens_mq\":{},\"any_conversation_lines\":{},\"always_running\":{},\"mq_lines\":{},\"lines\":{},\"own_lines\":{},\"quest_lines\":{},\"quests\":{{{}}},\"speakers\":[{}],\"sample_infos\":[{}]}}",
                    k + 1,
                    esc(&g.key),
                    esc(&g.what),
                    self.threatens_mq(g),
                    g.any_conv.len(),
                    g.always,
                    self.mq_blocked(g),
                    g.blocked().len(),
                    g.infos.len(),
                    g.quest_infos.len(),
                    map(&g.quests),
                    sp.join(","),
                    infos.join(",")
                )
            })
            .collect();
        o += &gs.join(",\n");
        o += "\n]\n}\n";
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: &str = "Q 00000001 MQ101 flags=0 priority=0\nQ 00000002 Side flags=0 priority=0\n\
D 00000010 T quest=00000001 branch=00000000 cat=0 subtype=0 snam=CUST flags=0 priority=50\n\
D 00000011 U quest=00000002 branch=00000000 cat=0 subtype=0 snam=CUST flags=0 priority=50\n\
I 00000020 00000010 flags=0 reset=0 shared=00000000 choices=- deleted=0 responses=1\n\
IC 00000020 000000000000803f3a0000000100000000000000000000000000000000000000\n\
IC 00000020 000000000000803f2900000000000000000000000000000000000000ffffffff\n\
I 00000021 00000011 flags=0 reset=0 shared=00000000 choices=- deleted=0 responses=1\n\
IC 00000021 000000000000803f2900000000000000000000000000000000000000ffffffff\n\
QC 00000002 000000000000803fffff000000000000000000000000000000000000ffffffff\n";

    #[test]
    fn unserved_conditions_are_ranked_main_quest_first() {
        let d = Dialogue::parse(D).unwrap();
        let a = Audit::run(&d, None, &Model::default());
        assert_eq!((a.infos, a.mq_infos), (2, 1));
        assert!(a.functions[&58].served && !a.functions[&41].served);
        let r = a.ranked();
        // 41 (GetClothingValue, unserved) holds the MQ101 line and the side line; 65535 holds only the side quest (through its quest conditions)
        assert_eq!(r[0].key, "cond:41");
        assert_eq!(r[0].blocked().len(), 2);
        assert_eq!(a.mq_blocked(r[0]), 1);
        assert_eq!(r[1].key, "cond:65535");
        assert_eq!(r[1].quest_infos.len(), 1);
        assert!(a.json().contains("\"key\":\"cond:41\""));
    }
}
