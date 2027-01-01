//! AI packages from the game's data (tools/re/package_export.py writes `packages.txt`; never shipped) and the
//! selection of an NPC's active package.
//!
//! What the sim does with a package today, said plainly (the user's rule: only the engine's decompiled behaviour):
//! - **Selection** is from data: the first package in the NPC's list whose schedule fits the game time. A package with
//!   conditions can't be decided until the condition engine is wired into the sim, so an NPC whose choice depends on
//!   one is not selectable (it stays legacy). The rule itself is confirmed or corrected by docs/re/AI.md.
//! - **Procedures** (sandbox, sleep, eat...) are not decompiled yet (docs/re/AI.md is the critical path). Until each
//!   lands, an NPC on that package HOLDS its placed position and heading (`mode::PACKAGE_HOLD`): static, not invented.

use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub struct Package {
    pub form: u32,
    pub edid: String,
    pub template: u32,
    /// PSDT: month, day of week, date, hour, minute (-1 / 0 = any) and duration in minutes
    pub month: i32,
    pub dow: i32,
    pub date: i32,
    pub hour: i32,
    pub minute: i32,
    pub duration: i32,
    /// how many conditions (CTDA) it has
    pub conditions: u32,
    /// PKDT general flags
    pub flags: u32,
    /// PKDT interrupt flags (0x200: world interactions, GetAllowWorldInteractions); None when the export predates them
    pub interrupt_flags: Option<u16>,
    /// PKDT byte 6, the package's preferred speed (0 walk, 1 jog, 2 run, 3 fast walk), exported only with flag 0x2000 ("use the
    /// package's speed", ai/travel.rs `speed`); None: the export predates it or the flag is unset
    pub speed: Option<u8>,
    /// its CTDA conditions, as exported (load-order form ids)
    pub conds: Vec<crate::ai::conditions::Item>,
    /// its data inputs (`I` lines): (input id, type, value as exported)
    pub inputs: Vec<(u8, String, String)>,
}

/// A Sandbox package's parameters, read by the template's own input names (`D` lines): docs/re/AI.md 1.1.
#[derive(Clone, Debug, PartialEq)]
pub struct SandboxInputs {
    /// ai::sandbox::allow bits
    pub allow: u32,
    pub preferred_path_only: bool,
    pub energy: Option<f32>,
    pub wander_min_dist: Option<f32>,
    /// the Location input: (PLDT type, value, radius)
    pub location: (i32, u32, u32),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Packages {
    pub by_form: BTreeMap<u32, Package>,
    /// NPC base form -> its package list in order (PKID)
    pub lists: BTreeMap<u32, Vec<u32>>,
    /// (r637) NPC base form -> the members, in the form list's order, of its default package list (`DPLT`, the export's `ND` line;
    /// the form list's members are world.txt's `F` line): docs/re/AI.md 4.1 step 3. Empty when SK_DEFAULT_PACKAGES=0.
    pub defaults: BTreeMap<u32, Vec<u32>>,
    /// (r637) NPC base form -> its template, for a base whose ACBS template flags take the default package list from the template (0x400,
    /// "Use Def Pack List"; loadout.txt `T <npc> tpl=<t> flags=<f>`): which list the engine walks then is OPEN (AI.md 4.1), so none is used
    pub defaults_inherited: BTreeMap<u32, u32>,
    /// (r660, SK_TEMPLATE_PACKAGES) NPC base form -> the leveled character its template chain ends at, for a base whose lists are the
    /// pick's and the list's leaves disagree (docs/re/AI.md 4.1.1: `CalculateCurrentFormList` is OPEN): no list is used for it
    pub pick_dependent: BTreeMap<u32, u32>,
    /// (r849) a `pick_dependent` base's lists for each NPC its leveled template can give: base -> pick -> (PKID, default list's members)
    pub pick_lists: BTreeMap<u32, BTreeMap<u32, (Vec<u32>, Vec<u32>)>>,
    /// (template, input id) -> the input's editor name ((r722) a template-less package's own `D` lines are under its own form: read
    /// them through `input_name`)
    pub names: BTreeMap<(u32, u8), String>,
    /// template -> its procedure tree's `T` / `TC` lines (ai::tree::Tree::parse reads them); (r722) a template-less package's own tree is
    /// under its own form (`tree_form`)
    pub tree_lines: BTreeMap<u32, String>,
    /// `tree`'s parses, each kept with the lines it was parsed from (mq-run round 171)
    trees: TreeMemo,
}

/// `Packages::tree`'s memo: tree form (the template, or with SK_PACKAGE_OWN_TREE a template-less package itself: `tree_form`) -> (the
/// `tree_lines` text it parsed, the tree). `Tree::parse` is a function of the template and
/// that text alone, and a hit is only taken when the text is equal to the one parsed, so the answer is the parse's whatever changed
/// `tree_lines` since. Not data: two `Packages` compare equal whatever their memos hold. (mq-run round 171: `escort_of` re-parsed its
/// template's tree for each alias actor every sim second, ~3% of mq206_vision.)
#[derive(Clone, Debug, Default)]
struct TreeMemo(std::cell::RefCell<BTreeMap<u32, (String, Option<crate::ai::tree::Tree>)>>);

impl PartialEq for TreeMemo {
    fn eq(&self, _: &TreeMemo) -> bool {
        true
    }
}

/// The procedure templates (their conditions apply to every package made from them).
const TEMPLATES: [u32; 6] = [0x1C254, 0x604EE, 0x6C872, 0x19717, 0x19714, 0x16FAA];
/// SitTarget (Skyrim.esm 000A9277): Sit (at its target) then Wait 0.
pub const SIT_TARGET_TEMPLATE: u32 = 0xA9277;
/// The Patrol templates (Patrol, PatrolStaticPathing): the Patrol procedure (docs/re/AI.md 17.4).
pub const PATROL_TEMPLATES: [u32; 2] = [0x17723, 0x1722F];

/// (r850) One Patrol leaf of a package's tree (`Packages::patrol_leaves`): its node, the input its start is (what tells a tree's leaves
/// apart), the start's target (PTDA type and value: 0 a reference, 3 the actor's linked one by keyword, 4 its quest's alias).
#[derive(Clone, Debug, PartialEq)]
pub struct PatrolLeaf {
    pub node: usize,
    pub input: u8,
    pub start: (i32, u32),
    pub radius: f32,
    pub repeat: bool,
    pub nearest: bool,
}

fn hex(s: &str) -> Option<u32> {
    u32::from_str_radix(s, 16).ok()
}

/// (r637) SK_DEFAULT_PACKAGES (default ON; "0" = off, the old selection): an NPC's default package list (`DPLT`) is step 3 of the
/// engine's package selection (docs/re/AI.md 4.1): walked when the NPC has no `PKID` list or none of its packages is valid.
pub fn default_packages_on() -> bool {
    DEFAULTS_OFF_HERE.with(|c| !c.get()) && std::env::var("SK_DEFAULT_PACKAGES").map_or(true, |v| v != "0")
}

thread_local! {
    /// (r637) A test's before/after on one thread: true = SK_DEFAULT_PACKAGES=0 for this thread only (the env is the process's).
    static DEFAULTS_OFF_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// (r637) Tests: the default package lists off (true) or as the env says (false) on this thread.
pub fn set_default_packages_off_here(off: bool) {
    DEFAULTS_OFF_HERE.with(|c| c.set(off));
}

/// The form lists of a text's `F <flst> <member>,<member>,...` lines (world.txt's FLST records, members in the record's order).
pub fn form_lists_in(text: &str) -> BTreeMap<u32, Vec<u32>> {
    text.lines().filter_map(|l| l.strip_prefix("F ")).filter_map(|r| {
        let mut t = r.split_whitespace();
        let f = hex(t.next()?)?;
        Some((f, t.next().unwrap_or("").split(',').filter_map(hex).collect()))
    }).collect()
}

static DEF_PACK_TEMPLATES: std::sync::OnceLock<BTreeMap<u32, u32>> = std::sync::OnceLock::new();

/// (r637) The NPC bases whose default package list is their template's (ACBS template flag 0x400 with a template), from the catalogue's
/// loadout.txt (`T <npc> tpl=<t> flags=<f>`); empty where this machine has none.
pub fn def_pack_templates() -> &'static BTreeMap<u32, u32> {
    DEF_PACK_TEMPLATES.get_or_init(|| {
        let Some(path) = catalog_dirs().into_iter().map(|d| d.join("loadout.txt")).find(|p| p.exists()) else { return BTreeMap::new() };
        let text = std::fs::read_to_string(path).unwrap_or_default();
        text.lines().filter_map(|l| l.strip_prefix("T ")).filter_map(|r| {
            let mut t = r.split_whitespace();
            let npc = hex(t.next()?)?;
            let field = |k: &str| r.split_whitespace().find_map(|x| x.strip_prefix(k));
            let tpl = field("tpl=").and_then(hex).filter(|&x| x != 0)?;
            let flags: u32 = field("flags=")?.parse().ok()?;
            (flags & 0x400 != 0).then_some((npc, tpl))
        }).collect()
    })
}

/// (r660) SK_TEMPLATE_PACKAGES (default on; "0" = off: r637's lists exactly): the package list (`PKID`) and the default package list
/// (`DPLT`) an actor's selection walks are its base's after the engine's template pass, and an NPC left with no `DPLT` walks the
/// default object `PLST` (form list 00021E81), as docs/re/AI.md 4.1.1 (r642's decompile) says; `ActorTemplates::resolve`.
/// (r849) DEFAULT ON ("0" = off): the region runs what they land on now (simhost `sandbox_anywhere_on`), so r662's reason is gone:
/// (r662) it was off because the NPCs it decides land mostly on packages the region holds in their placed pose (leg 09: the animals on
/// DefaultCreatureSandboxEditorLocation4000 0010D485, its own tree not looked up, Location near the editor location, Wander not run);
/// it goes on together with SK_ADOPT_RUNS (simhost), which keeps those NPCs their games' (out/reports/r662/notes.md).
pub fn template_packages_on() -> bool {
    TEMPLATES_OFF_HERE.with(|c| c.get()).map_or_else(|| std::env::var("SK_TEMPLATE_PACKAGES").map_or(true, |v| v != "0"), |off| !off)
}

thread_local! {
    /// (r660) A test's before/after on one thread: Some(true) = off, Some(false) = on, None = the environment's.
    static TEMPLATES_OFF_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// (r660) A test's own template data on this thread (else the catalogue's loadout.txt).
    static TEMPLATES_HERE: std::cell::RefCell<Option<std::rc::Rc<ActorTemplates>>> = const { std::cell::RefCell::new(None) };
}

/// (r660) Tests: SK_TEMPLATE_PACKAGES off (true) or on (false) on this thread (r662: explicit both ways; the default is off).
pub fn set_template_packages_off_here(off: bool) {
    TEMPLATES_OFF_HERE.with(|c| c.set(Some(off)));
}

/// (r722) A package with no template (PKCU template 0: in the six masters 114 custom
/// packages of PKDT type 18 and 6 unused templates, beside the 121 templates; e.g. MS13ArvelWebForcegreetPackage 0002FFD1, a Sit in
/// Arvel's linked web, and ambushSleepPackage 0009448B, the Sleep in a linked alcove that 184 NPC bases list) runs its OWN procedure
/// tree, read with its own input names (`D` lines) on its own inputs, as the engine does (docs/re/AI.md 4.3.1: TESCustomPackageData's
/// tree getter 0x14044C360 follows the template link +0x30 to the package that has none and returns that one's tree +0x20; the tree
/// runs on the running package's own data, 0x14064BD20). With it a SingleRef target of type 3 is the actor's linked reference by keyword,
/// the engine's resolve 0x140453040 (simhost `package_spec`), and a template-less package's Sit / Sleep is handed to a region only into
/// furniture it can enter (simhost `seat_refusal`). (`SK_PACKAGE_OWN_TREE`, r722, productionized by r760: stall-mq103-30-claw PASS on
/// build 431 with it, batch-1213-2216/99a037c8, the barrow's draugr in their alcoves and Arvel in his web as the server's puppets, its target;
/// the isolated cave section passed with it, batch-1213-2159/99a037c8; legs 03 (433), 06 (435) and 13 (433) passed in full with it. Its off
/// path, no tree for such a package (its procedure "00000000", the region never taking its actor), and the test override are gone.)

/// (r660) Tests: this thread's template data (None: the catalogue's).
pub fn set_actor_templates_here(t: Option<ActorTemplates>) {
    TEMPLATES_HERE.with(|c| *c.borrow_mut() = t.map(std::rc::Rc::new));
}

/// The default object `PLST` (Skyrim.esm `DOBJ 00000031`, `DefaultMasterPackageList`): the default package list of an NPC whose
/// resolved `DPLT` is null (docs/re/AI.md 4.1.1, 0x14036F3E0).
pub const DEFAULT_MASTER_PACKAGE_LIST: u32 = 0x21E81;

/// ACBS template flag 0x20 "Use AI Packages": the package list is the template's (AI.md 4.1.1, 0x14019DA70).
const USE_AI_PACKAGES: u16 = 0x20;
/// ACBS template flag 0x400 "Use Def Pack List": `+0x228` is the template's.
const USE_DEF_PACK_LIST: u16 = 0x400;

/// (r660) The NPC templates and leveled characters of loadout.txt (`T <npc> tpl= flags= tplist=`, `N <lvln> ... e=<lvl>:<form>:<n>,..`).
#[derive(Clone, Debug, Default)]
pub struct ActorTemplates {
    /// NPC -> (its TPLT, its ACBS template flags)
    npc: BTreeMap<u32, (u32, u16)>,
    /// leveled character -> its entries' forms in record order
    lvln: BTreeMap<u32, Vec<u32>>,
}

/// (r660) The lists an actor's package selection walks (AI.md 4.1 steps 2 and 3, after the template pass of 4.1.1).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum OwnLists {
    /// `pkid`: the package list (empty: none); `dplt`: the default package list's form list (`PLST` when the record's is null)
    Lists { pkid: Vec<u32>, dplt: u32 },
    /// the base's template chain ends at leveled character `lvln` with 0x20 / 0x400 set and its leaves give different lists: which
    /// NPC the actor gets (`CalculateCurrentFormList` 0x1401A7760) is OPEN, so the lists are not known here
    Pick { lvln: u32 },
}

static ACTOR_TEMPLATES: std::sync::OnceLock<ActorTemplates> = std::sync::OnceLock::new();

impl ActorTemplates {
    pub fn parse(loadout: &str) -> ActorTemplates {
        let mut t = ActorTemplates::default();
        for line in loadout.lines() {
            let mut w = line.split_whitespace();
            let (kind, Some(form)) = (w.next(), w.next().and_then(hex)) else { continue };
            let field = |k: &str| line.split_whitespace().find_map(|x| x.strip_prefix(k));
            match kind {
                Some("T") => {
                    let tpl = field("tpl=").and_then(hex).unwrap_or(0);
                    let flags = field("flags=").and_then(|v| v.parse::<u32>().ok()).unwrap_or(0) as u16;
                    t.npc.insert(form, (tpl, flags));
                }
                Some("N") => {
                    let e = field("e=").unwrap_or("");
                    t.lvln.insert(form, e.split(',').filter_map(|x| x.split(':').nth(1).and_then(hex)).collect());
                }
                _ => {}
            }
        }
        t
    }

    /// The catalogue's (loadout.txt where this machine keeps it; empty when it has none), or this thread's test data.
    pub fn with<R>(f: impl FnOnce(&ActorTemplates) -> R) -> R {
        if let Some(t) = TEMPLATES_HERE.with(|c| c.borrow().clone()) {
            return f(&t);
        }
        f(ACTOR_TEMPLATES.get_or_init(|| {
            catalog_dirs().into_iter().map(|d| d.join("loadout.txt")).find(|p| p.exists()).and_then(|p| std::fs::read_to_string(p).ok()).map(|t| ActorTemplates::parse(&t)).unwrap_or_default()
        }))
    }

    fn is_npc(&self, f: u32) -> bool {
        self.npc.contains_key(&f)
    }

    /// `x`'s (PKID, DPLT, TPLT after the pass, flags after the pass) after the data handler's `ApplyTemplate(x, null)` (0x140371D80):
    /// a template that is an NPC is resolved first and copied by flag; a leveled template gives the blank NPC's (no package, no
    /// `DPLT`); then the chain walk 0x14019C350 ANDs the NPCs' flags and keeps the leveled character it ends at.
    fn load(&self, x: u32, pk: &dyn Fn(u32) -> Option<Vec<u32>>, dp: &dyn Fn(u32) -> Option<u32>, depth: u8) -> (Vec<u32>, Option<u32>, u32, u16) {
        let (own_p, own_d) = (pk(x).unwrap_or_default(), dp(x));
        let Some(&(t, f)) = self.npc.get(&x).filter(|e| e.0 != 0) else { return (own_p, own_d, 0, self.npc.get(&x).map_or(0, |e| e.1)) };
        let (sp, sd) = if self.is_npc(t) && depth < 32 { let s = self.load(t, pk, dp, depth + 1); (s.0, s.1) } else { (Vec::new(), None) };
        let p = if f & USE_AI_PACKAGES != 0 { sp } else { own_p };
        let d = if f & USE_DEF_PACK_LIST != 0 { sd } else { own_d };
        let (mut a, mut y, mut n) = (f, t, 0);
        while y != 0 && n < 32 {
            let Some(&(yt, yf)) = self.npc.get(&y) else { break };
            a &= yf;
            y = yt;
            n += 1;
        }
        if y != 0 && self.lvln.contains_key(&y) { (p, d, y, a) } else { (p, d, t, f) }
    }

    /// The NPCs a leveled character can give (nested lists walked; each once).
    fn leaves(&self, l: u32, seen: &mut Vec<u32>, out: &mut std::collections::BTreeSet<u32>) {
        if seen.contains(&l) {
            return;
        }
        seen.push(l);
        for &e in self.lvln.get(&l).into_iter().flatten() {
            if self.lvln.contains_key(&e) {
                self.leaves(e, seen, out);
            } else if self.is_npc(e) {
                out.insert(e);
            }
        }
    }

    /// (r849) The lists `base` walks for each NPC its leveled template can give (`resolve`'s comparison, kept): pick -> (PKID, DPLT).
    pub fn per_pick(&self, base: u32, pk: &dyn Fn(u32) -> Option<Vec<u32>>, dp: &dyn Fn(u32) -> Option<u32>) -> BTreeMap<u32, (Vec<u32>, u32)> {
        let (p, d, t, f) = self.load(base, pk, dp, 0);
        let mut leaves = std::collections::BTreeSet::new();
        self.leaves(t, &mut Vec::new(), &mut leaves);
        let lists = |&e: &u32| {
            let (ep, ed, _, _) = self.load(e, pk, dp, 0);
            (e, (if f & USE_AI_PACKAGES != 0 { ep } else { p.clone() }, if f & USE_DEF_PACK_LIST != 0 { ed } else { d }.unwrap_or(DEFAULT_MASTER_PACKAGE_LIST)))
        };
        leaves.iter().map(lists).collect()
    }

    /// The lists an actor of base `base` walks (AI.md 4.1.1): the load-time pass, then for a base whose template chain ends at a
    /// leveled character, the pick's lists by the base's flags (0x14019BDF0: `Copy(base)` then `ApplyTemplate(temp, pick)`), decided
    /// when every leaf of the list gives the same; a null `DPLT` is `PLST`. `pk` / `dp`: a base's own `PKID` / `DPLT` (the export's
    /// `N` / `ND` lines).
    pub fn resolve(&self, base: u32, pk: &dyn Fn(u32) -> Option<Vec<u32>>, dp: &dyn Fn(u32) -> Option<u32>) -> OwnLists {
        let (p, d, t, f) = self.load(base, pk, dp, 0);
        if t == 0 || !self.lvln.contains_key(&t) {
            return OwnLists::Lists { pkid: p, dplt: d.unwrap_or(DEFAULT_MASTER_PACKAGE_LIST) };
        }
        let mut leaves = std::collections::BTreeSet::new();
        self.leaves(t, &mut Vec::new(), &mut leaves);
        let got: std::collections::BTreeSet<OwnLists> = leaves
            .iter()
            .map(|&e| {
                let (ep, ed, _, _) = self.load(e, pk, dp, 0);
                OwnLists::Lists { pkid: if f & USE_AI_PACKAGES != 0 { ep } else { p.clone() }, dplt: if f & USE_DEF_PACK_LIST != 0 { ed } else { d }.unwrap_or(DEFAULT_MASTER_PACKAGE_LIST) }
            })
            .collect();
        match got.len() {
            0 => OwnLists::Lists { pkid: p, dplt: d.unwrap_or(DEFAULT_MASTER_PACKAGE_LIST) },
            1 => got.into_iter().next().unwrap_or(OwnLists::Pick { lvln: t }),
            _ => OwnLists::Pick { lvln: t },
        }
    }
}

/// (r849) The server's picks of the placed leveled actors (reference -> the NPC it is, leveledpick.rs's ledger): which of a
/// `pick_dependent` base's lists its selection walks. Every region and the story's index read the same ones.
static PICKED: std::sync::RwLock<BTreeMap<u32, u32>> = std::sync::RwLock::new(BTreeMap::new());

/// (r849) The server rolled `reference`'s leveled base: it is `pick`.
pub fn note_pick(reference: u32, pick: u32) {
    PICKED.write().unwrap_or_else(|e| e.into_inner()).insert(reference, pick);
}

/// (r900, tests) Forget every pick (a test that plays a fresh server's order: refused unrolled, then the roll lands).
pub fn clear_picks() {
    PICKED.write().unwrap_or_else(|e| e.into_inner()).clear();
}

/// (r849) The server's pick for `reference`, if it has rolled it.
pub fn picked(reference: u32) -> Option<u32> {
    PICKED.read().unwrap_or_else(|e| e.into_inner()).get(&reference).copied()
}

pub fn catalog_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(d) = std::env::var("SK_CELL_CACHE") {
        dirs.push(d.into());
    }
    if let Some(h) = crate::devdirs::home() {
        let h = std::path::Path::new(&h);
        dirs.extend([h.join(".cache/sk-allq/catalog"), h.join("sk-allq/catalog"), h.join("skyrimvr/agent/catalog")]);
    }
    dirs
}

static FORM_LISTS: std::sync::OnceLock<BTreeMap<u32, Vec<u32>>> = std::sync::OnceLock::new();

/// (r637) The game's form lists for the default package lists: the ones `register_form_lists` was given, else (first use) read from
/// the catalogue's world.txt where this machine keeps it (SK_CELL_CACHE, then the usual places: simhost::find_catalog's order);
/// empty when it has none (then no NPC has a default list and selection is the old one).
pub fn form_lists() -> &'static BTreeMap<u32, Vec<u32>> {
    FORM_LISTS.get_or_init(|| {
        let Some(path) = catalog_dirs().into_iter().map(|d| d.join("world.txt")).find(|p| p.exists()) else { return BTreeMap::new() };
        let Ok(f) = std::fs::File::open(path) else { return BTreeMap::new() };
        use std::io::BufRead;
        let mut out = BTreeMap::new();
        for line in std::io::BufReader::new(f).lines().map_while(Result::ok).filter(|l| l.starts_with("F ")) {
            out.extend(form_lists_in(&line));
        }
        out
    })
}

/// (r637) Give the form lists from a world.txt already read (the server's start: saves a second read of the 90 MB file). A no-op when
/// they are already known.
pub fn register_form_lists(world_txt: &str) {
    let _ = FORM_LISTS.set(form_lists_in(world_txt));
}

thread_local! {
    /// (r763) How many times the calling thread has parsed a package export (`parse_inner`: every way to a parse of the whole text).
    static PARSES_HERE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// (r763) The parses of a package export the calling thread has made, counted since its start (a test's measure of whose work a base's
/// first sight is, as `phys::worlds_made_here`: with `SK_BACKGROUND_BUILDS` the server's tick thread makes none; nothing reads it to
/// decide).
pub fn parses_made_here() -> u64 {
    PARSES_HERE.with(|c| c.get())
}

impl Packages {
    /// Parse packages.txt, keeping only the lists of `npcs` (base forms) and their packages (and every template).
    pub fn parse(text: &str, npcs: &[u32]) -> Packages {
        Self::parse_with(text, npcs, &[])
    }

    /// `parse`, also keeping the packages `extra` (a scene's package actions name packages outside any NPC's list).
    pub fn parse_with(text: &str, npcs: &[u32], extra: &[u32]) -> Packages {
        Self::parse_inner(text, npcs, extra, false)
    }

    /// `parse_with`'s pass over the text; `all`: every package of the text, not only the wanted ones (`ParsedText`'s one parse).
    fn parse_inner(text: &str, npcs: &[u32], extra: &[u32], all: bool) -> Packages {
        PARSES_HERE.with(|c| c.set(c.get() + 1));
        let mut p = Packages::default();
        let mut want: std::collections::BTreeSet<u32> = extra.iter().copied().collect();
        if !extra.is_empty() {
            want.extend(TEMPLATES);
        }
        if template_packages_on() && !npcs.is_empty() {
            // (r660) every base's own lists (a template's are read too), then each wanted NPC's resolved by the template pass
            let mut own_n: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
            let mut own_nd: BTreeMap<u32, u32> = BTreeMap::new();
            for line in text.lines() {
                let t: Vec<&str> = line.split_whitespace().collect();
                match (t.first(), t.get(1).and_then(|f| hex(f))) {
                    (Some(&"N"), Some(npc)) => {
                        own_n.insert(npc, t[2..].iter().filter_map(|f| hex(f)).collect());
                    }
                    (Some(&"ND"), Some(npc)) => {
                        if let Some(flst) = t.get(2).and_then(|f| hex(f)) {
                            own_nd.insert(npc, flst);
                        }
                    }
                    _ => {}
                }
            }
            let local = form_lists_in(text);
            let mut wanted: Vec<u32> = npcs.to_vec();
            wanted.sort_unstable();
            wanted.dedup();
            ActorTemplates::with(|tpl| {
                for npc in wanted {
                    match tpl.resolve(npc, &|x| own_n.get(&x).cloned(), &|x| own_nd.get(&x).copied()) {
                        OwnLists::Lists { pkid, dplt } => {
                            if !pkid.is_empty() {
                                want.extend(pkid.iter().copied());
                                want.extend(TEMPLATES);
                                p.lists.insert(npc, pkid);
                            }
                            if default_packages_on() {
                                if let Some(members) = local.get(&dplt).or_else(|| form_lists().get(&dplt)) {
                                    want.extend(members.iter().copied());
                                    want.extend(TEMPLATES);
                                    p.defaults.insert(npc, members.clone());
                                }
                            }
                        }
                        OwnLists::Pick { lvln } => {
                            p.pick_dependent.insert(npc, lvln);
                            for (pick, (pkid, dplt)) in tpl.per_pick(npc, &|x| own_n.get(&x).cloned(), &|x| own_nd.get(&x).copied()) {
                                // (r849) and each pick's lists: `select_engine_alias` walks the server's own pick's
                                let members = if default_packages_on() { local.get(&dplt).or_else(|| form_lists().get(&dplt)).cloned().unwrap_or_default() } else { Vec::new() };
                                want.extend(pkid.iter().chain(&members).copied());
                                want.extend(TEMPLATES);
                                p.pick_lists.entry(npc).or_default().insert(pick, (pkid, members));
                            }
                        }
                    }
                }
            });
        } else {
            Self::own_lists_r637(text, npcs, &mut p, &mut want);
        }
        Self::rest_of_parse(text, &mut p, &want, all);
        p
    }

    /// (r660) SK_TEMPLATE_PACKAGES=0: each wanted NPC's own `N` list, and (r637) its own `ND` list unless its template flag 0x400 says
    /// it is the template's (then none: `defaults_inherited`); exactly the lists before r660.
    fn own_lists_r637(text: &str, npcs: &[u32], p: &mut Packages, want: &mut std::collections::BTreeSet<u32>) {
        for line in text.lines() {
            let t: Vec<&str> = line.split_whitespace().collect();
            if t.first() == Some(&"N") && t.len() >= 2 {
                if let Some(npc) = hex(t[1]).filter(|n| npcs.contains(n)) {
                    let list: Vec<u32> = t[2..].iter().filter_map(|f| hex(f)).collect();
                    want.extend(list.iter().copied());
                    want.extend(TEMPLATES);
                    p.lists.insert(npc, list);
                }
            }
        }
        if default_packages_on() {
            let mut nd: Vec<(u32, u32)> = Vec::new();
            for line in text.lines().filter(|l| l.starts_with("ND ")) {
                let t: Vec<&str> = line.split_whitespace().collect();
                if let (Some(npc), Some(flst)) = (t.get(1).and_then(|f| hex(f)), t.get(2).and_then(|f| hex(f))) {
                    if npcs.contains(&npc) {
                        nd.push((npc, flst));
                    }
                }
            }
            if !nd.is_empty() {
                let local = form_lists_in(text);
                for (npc, flst) in nd {
                    if let Some(&tpl) = def_pack_templates().get(&npc) {
                        p.defaults_inherited.insert(npc, tpl);
                        continue;
                    }
                    let Some(members) = local.get(&flst).or_else(|| form_lists().get(&flst)) else { continue };
                    want.extend(members.iter().copied());
                    want.extend(TEMPLATES);
                    p.defaults.insert(npc, members.clone());
                }
            }
        }
    }

    /// `parse_inner`'s pass over the packages (`P`/`I`/`C` of the wanted ones, or all) and every template's tree and input names.
    fn rest_of_parse(text: &str, p: &mut Packages, want: &std::collections::BTreeSet<u32>, all: bool) {
        for line in text.lines() {
            let t: Vec<&str> = line.split_whitespace().collect();
            match t.first() {
                Some(&"P") if t.len() >= 3 => {
                    let Some(form) = hex(t[1]) else { continue };
                    if !all && !want.contains(&form) {
                        continue;
                    }
                    let field = |k: &str| t.iter().find_map(|x| x.strip_prefix(k));
                    let sched: Vec<i32> = field("sched=").map(|s| s.split(',').filter_map(|v| v.parse().ok()).collect()).unwrap_or_default();
                    let g = |i: usize, d: i32| sched.get(i).copied().unwrap_or(d);
                    p.by_form.insert(
                        form,
                        Package { form, edid: t[2].to_string(), template: field("template=").and_then(hex).unwrap_or(0), month: g(0, -1), dow: g(1, -1), date: g(2, 0), hour: g(3, -1), minute: g(4, -1), duration: g(5, 0), conditions: 0, flags: field("flags=").and_then(hex).unwrap_or(0), interrupt_flags: field("iflags=").and_then(hex).map(|v| v as u16), speed: field("speed=").and_then(|v| v.parse().ok()), conds: Vec::new(), inputs: Vec::new() },
                    );
                }
                Some(&"I") if t.len() >= 5 => {
                    if let (Some(pk), Ok(id)) = (hex(t[1]).and_then(|f| p.by_form.get_mut(&f)), u8::from_str_radix(t[2], 16)) {
                        pk.inputs.push((id, t[3].to_string(), t[4..].join(" ")));
                    }
                }
                Some(&"T") | Some(&"TC") if t.len() >= 3 => {
                    if let Some(tpl) = hex(t[1]) {
                        let e = p.tree_lines.entry(tpl).or_default();
                        e.push_str(line);
                        e.push('\n');
                    }
                }
                Some(&"D") if t.len() >= 4 => {
                    if let (Some(tpl), Ok(id)) = (hex(t[1]), u8::from_str_radix(t[2], 16)) {
                        p.names.insert((tpl, id), t[3..].join(" "));
                    }
                }
                Some(&"C") if t.len() >= 3 => {
                    if let Some(pk) = hex(t[1]).and_then(|f| p.by_form.get_mut(&f)) {
                        pk.conditions += 1;
                        if let Some(it) = crate::ai::conditions::Item::from_export(&t[2..]) {
                            pk.conds.push(it);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// (r637) Every package the selection may pick for `npc` from its own lists, in the selection's order: its PKID list, then its
    /// default package list (AI.md 4.1 steps 2 and 3).
    pub fn selectable(&self, npc: u32) -> impl Iterator<Item = u32> + '_ {
        let picks = self.pick_lists.get(&npc).into_iter().flat_map(|m| m.values()).flat_map(|(a, b)| a.iter().chain(b)); // (r849)
        self.lists.get(&npc).into_iter().chain(self.defaults.get(&npc)).flatten().chain(picks).copied()
    }

    /// (r851) The forms the packages' conditions name: their parameters, references and compared globals.
    pub fn condition_forms(&self) -> impl Iterator<Item = u32> + '_ {
        self.by_form.values().flat_map(|p| p.conds.iter()).flat_map(|c| [c.p1, c.p2, c.reference, if c.op_flags & 0x04 != 0 { c.value_bits } else { 0 }]).filter(|&f| f != 0 && f != 0x14)
    }

    /// (r637) `npc` has a PKID list or a default package list here.
    pub fn has_lists(&self, npc: u32) -> bool {
        self.lists.contains_key(&npc) || self.defaults.contains_key(&npc) || self.pick_lists.contains_key(&npc)
    }

    /// (r637) Merge another parse's lists and packages into this one (each site that merged `lists` by hand).
    pub fn merge(&mut self, more: Packages) {
        self.lists.extend(more.lists);
        self.defaults.extend(more.defaults);
        self.defaults_inherited.extend(more.defaults_inherited);
        self.pick_dependent.extend(more.pick_dependent);
        self.pick_lists.extend(more.pick_lists);
        self.by_form.extend(more.by_form);
        self.names.extend(more.names);
        self.tree_lines.extend(more.tree_lines);
    }

    /// The active package of `npc` (base form) at `hour` (game hour of day, 0..24; None = unknown). Err says why it
    /// can't be decided from what the sim has.
    pub fn select(&self, npc: u32, hour: Option<f64>) -> Result<u32, String> {
        let list = self.lists.get(&npc).ok_or_else(|| format!("no package list for {npc:08X} in the export"))?;
        for f in list {
            let p = self.by_form.get(f).ok_or_else(|| format!("package {f:08X} missing from the export"))?;
            if p.conditions > 0 {
                return Err(format!("{} ({:08X}) has {} condition(s): the condition engine isn't wired to the sim yet", p.edid, p.form, p.conditions));
            }
            if p.month != -1 || p.dow != -1 || p.date != 0 {
                return Err(format!("{} has a month/day schedule: not handled yet", p.edid));
            }
            if p.hour == -1 {
                return Ok(p.form);
            }
            let Some(h) = hour else { return Err(format!("{} runs on a schedule: the game hour is needed (--world-clock)", p.edid)) };
            let start = p.hour as f64 + if p.minute > 0 { p.minute as f64 / 60.0 } else { 0.0 };
            let end = start + p.duration as f64 / 60.0;
            let hh = h.rem_euclid(24.0);
            if (hh >= start && hh < end) || (end > 24.0 && hh < end - 24.0) {
                return Ok(p.form);
            }
        }
        Err(format!("no package of {npc:08X} fits hour {hour:?}"))
    }

    /// The engine's selection (ai::select, docs/re/AI.md 4): the first package of the NPC's list that IsValid (the
    /// schedule window, and its conditions and its template's on the condition engine). Err when the decision read
    /// something the server doesn't know (`missing` after the call says what) or a condition function isn't
    /// decompiled: then nothing is decided. `calendar_known`: the server has the date (month, day, weekday).
    pub fn select_engine(&self, npc: u32, cal: &crate::ai::select::Calendar, calendar_known: bool, env: &dyn crate::ai::conditions::CondEnv, sol: &crate::ai::conditions::Solution, rolls: &mut crate::rng::Rolls) -> Result<Option<u32>, String> {
        self.select_engine_alias(npc, &[], cal, calendar_known, env, sol, rolls)
    }

    /// `select_engine` with the packages the actor's quest aliases put on it first (`alias`: each alias instance's package
    /// list in turn, flattened). `Character::sub_1405CD930` asks `Actor::CheckForCurrentAliasPackage` (0x1405E3800, SE
    /// 36404) first: unless the actor's life state is 4 or its vfunc +0x4D0(1) answers true, it walks the
    /// ExtraAliasInstanceArray (extra 0x88; `BSExtraDataList::PackageStart` 0x140136FE0 -> 0x14014BB60): each instance in
    /// the array's order, each package of its alias's list in order; the first for which `TESPackage::IsValid`
    /// (0x14044A990) holds wins, and the NPC's own lists are not looked at then (docs/re/AI.md 4.1).
    #[allow(clippy::too_many_arguments)]
    pub fn select_engine_alias(&self, npc: u32, alias: &[u32], cal: &crate::ai::select::Calendar, calendar_known: bool, env: &dyn crate::ai::conditions::CondEnv, sol: &crate::ai::conditions::Solution, rolls: &mut crate::rng::Rolls) -> Result<Option<u32>, String> {
        use crate::ai::select::{is_valid, select, Schedule, ValidityInputs};
        let mut err: Option<String> = None;
        let mut valid = |f: u32| {
            if err.is_some() {
                return false;
            }
            let Some(p) = self.by_form.get(&f) else {
                err = Some(format!("package {f:08X} missing from the export"));
                return false;
            };
            if !calendar_known && (p.month != -1 || p.dow != -1 || p.date != 0) {
                err = Some(format!("{} is scheduled by date or weekday: the server needs the date (--world-clock)", p.edid));
                return false;
            }
            let sched = Schedule { month: p.month as i8, day_of_week: p.dow as i8, date: p.date as u8, hour: p.hour as i8, minute: p.minute as i8, duration_minutes: p.duration };
            let mut conds: Vec<crate::ai::conditions::Item> = p.conds.clone();
            if let Some(t) = self.by_form.get(&p.template) {
                conds.extend(t.conds.iter().copied()); // a template instance also needs its template's conditions
            }
            crate::worklog::work(1 + conds.len() as u64); // (r995: a measure: the package judged, and its conditions)
            let pass = match crate::ai::conditions::list_true(&conds, &crate::ai::conditions::Solution { package: f, ..*sol }, env, rolls) {
                Ok(b) => b,
                Err(u) => {
                    // (r611) a decompiled function refuses when what it reads is not known here (IsPleasant 266: the weather)
                    err = Some(if crate::ai::conditions::supported(u.func) {
                        format!("{}: condition function {} ({}) reads what the server doesn't know", p.edid, u.func, crate::ai::conditions::function_name(u.func).unwrap_or("?"))
                    } else {
                        format!("{}: condition function {} isn't decompiled", p.edid, u.func)
                    });
                    return false;
                }
            };
            is_valid(&sched, &ValidityInputs { flags: p.flags, missing_linked_ref: false, ran_today: false, conditions_pass: pass }, cal)
        };
        let forced = alias.iter().copied().find(|&f| valid(f));
        // step 2, the NPC's own PKID list, then (r637) step 3, its default package list (DPLT), each first valid wins (AI.md 4.1);
        // step 4 (the package already running) is the caller's: None here.
        let list = self.lists.get(&npc).map(|l| l.as_slice());
        let dplt = self.defaults.get(&npc).map(|l| l.as_slice());
        let picked = match (forced, list, dplt) {
            (Some(_), _, _) => forced,
            _ if self.pick_lists.contains_key(&npc) => {
                // (r849) the server's own pick of this reference decides; not rolled yet: what every possible pick would run, if they agree
                let m = &self.pick_lists[&npc];
                let own = picked(sol.subject).and_then(|k| m.get(&k));
                let mut got: Vec<Option<u32>> = own.map_or_else(|| m.values().collect::<std::collections::BTreeSet<_>>().into_iter().collect(), |l| vec![l]).into_iter().map(|(l, d)| select(None, l, d, None, &mut valid)).collect();
                got.dedup();
                drop(valid);
                if let Some(e) = err {
                    return Err(e);
                }
                if got.len() > 1 {
                    return Err(format!("its leveled template's pick decides the lists of {npc:08X} ({:08X}) and the server has not rolled {:08X} yet", self.pick_dependent.get(&npc).copied().unwrap_or(0), sol.subject));
                }
                return Ok(got.into_iter().next().flatten());
            }
            (None, l, d) if l.is_some() || d.is_some() => select(None, l.unwrap_or(&[]), d.unwrap_or(&[]), None, &mut valid),
            _ => {
                drop(valid);
                if let Some(l) = self.pick_dependent.get(&npc) {
                    // (r660) start with the class: the census keeps a reason's first 70 characters
                    return Err(err.unwrap_or_else(|| format!("its leveled template's pick decides the lists of {npc:08X} ({l:08X}; CalculateCurrentFormList OPEN, AI.md 4.1.1)")));
                }
                let inherited = self.defaults_inherited.get(&npc).map_or(String::new(), |t| format!("; its default package list is its template {t:08X}'s (ACBS flag 0x400): not resolved (OPEN, docs/re/AI.md 4.1)"));
                return Err(err.unwrap_or_else(|| format!("no package list for {npc:08X} in the export{inherited}")));
            }
        };
        match (err, picked, self.defaults_inherited.get(&npc)) {
            (Some(e), _, _) => Err(e),
            (None, None, Some(t)) => Err(format!("no package fits; its default package list is its template {t:08X}'s (ACBS flag 0x400): not resolved (OPEN, docs/re/AI.md 4.1)")),
            (None, p, _) => Ok(p),
        }
    }

    /// The Sandbox parameters of `package` (a package on a Sandbox template), by the template's input names.
    pub fn sandbox_inputs(&self, package: u32) -> Option<SandboxInputs> {
        use crate::ai::sandbox::allow;
        let p = self.by_form.get(&package)?;
        let name = |id: u8| self.input_name(package, id); // (r722: the tree form's names, `input_name`)
        let mut si = SandboxInputs { allow: 0, preferred_path_only: false, energy: None, wander_min_dist: None, location: (-1, 0, 0) };
        for (id, ty, val) in &p.inputs {
            let b = ty == "Bool" && val == "b1";
            match (name(*id), ty.as_str()) {
                ("Allow Eating", "Bool") if b => si.allow |= allow::EAT,
                ("Allow Sleeping", "Bool") if b => si.allow |= allow::SLEEP,
                ("Allow Idle Markers", "Bool") if b => si.allow |= allow::IDLE_MARKERS,
                ("Allow Sitting", "Bool") if b => si.allow |= allow::SIT,
                ("Allow Wandering", "Bool") if b => si.allow |= allow::WANDER,
                ("Allow Special Furniture", "Bool") if b => si.allow |= allow::SPECIAL_FURNITURE,
                ("Prefered Path Only?", "Bool") => si.preferred_path_only = b,
                ("Energy", "Float") => si.energy = val.strip_prefix('f').and_then(|v| v.parse().ok()),
                ("Min Wander Distance", "Float") => si.wander_min_dist = val.strip_prefix('f').and_then(|v| v.parse().ok()),
                ("Location", "Location") if *id == 0 => {
                    let v: Vec<&str> = val.trim_start_matches("loc=").split(',').collect();
                    if v.len() == 3 {
                        si.location = (v[0].parse().unwrap_or(-1), hex(v[1]).unwrap_or(0), v[2].parse().unwrap_or(0));
                    }
                }
                _ => {}
            }
        }
        (si.location.0 >= 0).then_some(si)
    }

    /// A Travel template's inputs by its names: (Place to Travel: location type, value, radius), Ride Horse if
    /// possible?, Prefer Preferred Path? (None when the package doesn't set it).
    pub fn travel_inputs(&self, package: u32) -> Option<((i32, u32, u32), bool, Option<bool>)> {
        let p = self.by_form.get(&package)?;
        let name = |id: u8| self.input_name(package, id); // (r722: the tree form's names, `input_name`)
        let (mut loc, mut ride, mut prefer) = (None, false, None);
        for (id, ty, val) in &p.inputs {
            match (name(*id), ty.as_str()) {
                ("Place to Travel", "Location") => {
                    let v: Vec<&str> = val.trim_start_matches("loc=").split(',').collect();
                    if v.len() == 3 {
                        loc = Some((v[0].parse().ok()?, hex(v[1])?, v[2].parse().ok()?));
                    }
                }
                ("Ride Horse if possible?", "Bool") => ride = val == "b1",
                ("Prefer Preferred Path?", "Bool") => prefer = Some(val == "b1"),
                _ => {}
            }
        }
        Some((loc?, ride, prefer))
    }

    /// (mq-run round 146) An Escort template's inputs by its names: (Destination: location type, value, radius) and the "Distance to
    /// Wait for Follower(s)" / "Distance to Wait for Player" float. None when either is missing. Escort 00023B73 names them
    /// "Destination" (03) and "Distance to Wait for Follower(s):" (04); dunCGRalofToTowerMarker01a 000B2384: (0, 000B2383, 0), 512.
    pub fn escort_inputs(&self, package: u32) -> Option<((i32, u32, u32), f32)> {
        let p = self.by_form.get(&package)?;
        let name = |id: u8| self.input_name(package, id); // (r722: the tree form's names, `input_name`)
        let (mut loc, mut wait) = (None, None);
        for (id, ty, val) in &p.inputs {
            // (round 151: EscortPlayerWhenNear 00069665 names its Location input "Destination:", with the colon)
            match (name(*id).trim_end_matches(':'), ty.as_str()) {
                ("Destination", "Location") if loc.is_none() => {
                    let v: Vec<&str> = val.trim_start_matches("loc=").split(',').collect();
                    if v.len() == 3 {
                        loc = Some((v[0].parse().ok()?, hex(v[1])?, v[2].parse().ok()?));
                    }
                }
                (n, "Float") if n.starts_with("Distance to Wait for") => wait = val.trim_start_matches('f').parse().ok(),
                _ => {}
            }
        }
        Some((loc?, wait?))
    }

    /// (mq-run round 151) An escort template's "Travel if player is outside this radius:" float (EscortPlayerWhenNear 00069665, input
    /// 0F: its Stacked tree's Travel branch to the Destination when the player is that far): None when the template has no such input.
    pub fn escort_alone(&self, package: u32) -> Option<f32> {
        let p = self.by_form.get(&package)?;
        p.inputs.iter().find_map(|(id, ty, val)| {
            let n = self.input_name(package, *id); // (r722: the tree form's names, `input_name`)
            (ty == "Float" && n.starts_with("Travel if player is outside")).then(|| val.trim_start_matches('f').parse().ok()).flatten()
        })
    }

    /// A package's Location input `id` as PLDT has it (type, value, radius), whatever the template calls it: the Sandbox family's
    /// walk-in Travel goes to input 00 (docs/re/AI.md 1.1: `Sequence[ Travel, UnlockDoors, <sandbox part> ]`, PKC2 00 Location).
    pub fn location_input(&self, package: u32, id: u8) -> Option<(i32, u32, u32)> {
        let p = self.by_form.get(&package)?;
        let (_, _, val) = p.inputs.iter().find(|(i, ty, _)| *i == id && ty == "Location")?;
        let v: Vec<&str> = val.trim_start_matches("loc=").split(',').collect();
        if v.len() != 3 {
            return None;
        }
        Some((v[0].parse().ok()?, hex(v[1])?, v[2].parse().ok()?))
    }

    /// SitTarget's seat (template 000A9277, "Sit then Wait 0"): its SingleRef input naming a specific reference (`tgt=0,<ref>,..`).
    /// The Sit procedure walks to that furniture and enters it by the engine's entry (docs/re/FURNITURE.md 3: sit state 1 then 3 in the
    /// entry's own frame once the furniture idle is accepted), so the package is done when the walk there is; None for another template
    /// or a target that is not one reference (a linked ref, an alias: type 3 / 4 ...).
    pub fn sit_target(&self, package: u32) -> Option<u32> {
        let p = self.by_form.get(&package).filter(|p| p.template == SIT_TARGET_TEMPLATE)?;
        p.inputs.iter().find_map(|(_, ty, val)| {
            let v: Vec<&str> = val.trim_start_matches("tgt=").split(',').collect();
            (ty == "SingleRef" && v.first() == Some(&"0")).then(|| v.get(1).and_then(|s| hex(s))).flatten().filter(|&r| r != 0)
        })
    }

    /// A Patrol package's inputs (templates Patrol 00017723 and PatrolStaticPathing 0001722F: the Patrol procedure's 0 "Patrol Start",
    /// 1 "Patrol Radius", 2 "Repeatable?", docs/re/AI.md 17.4): (the start reference, the radius, repeatable). None for any other package
    /// or a start that is not a single reference.
    pub fn patrol_inputs(&self, package: u32) -> Option<(u32, f32, bool)> {
        let p = self.by_form.get(&package).filter(|p| PATROL_TEMPLATES.contains(&p.template))?;
        let (mut start, mut radius, mut repeat) = (None, 0.0f32, false);
        for (id, ty, val) in &p.inputs {
            match (*id, ty.as_str()) {
                (0, "SingleRef") => {
                    let v: Vec<&str> = val.trim_start_matches("tgt=").split(',').collect();
                    start = (v.first() == Some(&"0")).then(|| v.get(1).and_then(|s| hex(s))).flatten().filter(|&r| r != 0);
                }
                (1, "Float") => radius = val.trim_start_matches('f').parse().unwrap_or(0.0),
                (2, "Bool") => repeat = val == "b1",
                _ => {}
            }
        }
        Some((start?, radius, repeat))
    }

    /// (r576) A Patrol package whose "Patrol Start" (input 0) is the running actor's linked reference (PTDA type 3, `tgt=3,<keyword>,..`):
    /// (the keyword, 0 for the default one; the radius; repeatable). The start is then per actor: the keyword's link of the actor's own
    /// placed reference (world.txt's R line `<keyword>:<ref>`). None for any other package or start.
    pub fn patrol_linked_inputs(&self, package: u32) -> Option<(u32, f32, bool)> {
        let p = self.by_form.get(&package).filter(|p| PATROL_TEMPLATES.contains(&p.template))?;
        let (mut kw, mut radius, mut repeat) = (None, 0.0f32, false);
        for (id, ty, val) in &p.inputs {
            match (*id, ty.as_str()) {
                (0, "SingleRef") => {
                    let v: Vec<&str> = val.trim_start_matches("tgt=").split(',').collect();
                    kw = (v.first() == Some(&"3")).then(|| v.get(1).and_then(|s| hex(s))).flatten();
                }
                (1, "Float") => radius = val.trim_start_matches('f').parse().unwrap_or(0.0),
                (2, "Bool") => repeat = val == "b1",
                _ => {}
            }
        }
        Some((kw?, radius, repeat))
    }

    /// (r850) Every Patrol leaf of `package`'s procedure tree with its inputs, read through the leaf's own parameter list (AI.md 17.4:
    /// parameter 0 "Patrol Start", 1 "Patrol Radius", 2 "Repeatable?", 3 "Start At Nearest?"). The parameter is an input's id, and only the
    /// Patrol templates have their start at 0: CWPatrolAndGuardContestedHold 000587DC (the towns' guards) has it at 0C, and a group's tree
    /// has up to five leaves with a start each. An input the package does not give is its tree form's.
    pub fn patrol_leaves(&self, package: u32) -> Vec<PatrolLeaf> {
        let (Some(p), Some(form)) = (self.by_form.get(&package), self.tree_form(package)) else { return Vec::new() };
        let t = self.by_form.get(&form).unwrap_or(p);
        let input = |id: u8, ty: &str| p.inputs.iter().chain(t.inputs.iter()).find(|i| i.0 == id && i.1 == ty).map(|i| i.2.as_str());
        let leaves: Vec<(usize, Vec<u8>)> = self
            .with_tree(package, |tree| {
                let one = |(n, x): (usize, &crate::ai::tree::Node)| match x {
                    crate::ai::tree::Node::Procedure { name, params, .. } if name == "Patrol" => Some((n, params.clone())),
                    _ => None,
                };
                tree.nodes.iter().enumerate().filter_map(one).collect()
            })
            .unwrap_or_default();
        let mut out = Vec::new();
        for (node, params) in leaves {
            let at = |i: usize| params.get(i).copied().filter(|&x| x != 0xFF);
            let Some(id) = at(0) else { continue };
            let mut v = input(id, "SingleRef").unwrap_or("").trim_start_matches("tgt=").split(',');
            let (Some(Ok(kind)), Some(value)) = (v.next().map(|k| k.parse::<i32>()), v.next().and_then(hex)) else { continue };
            let yes = |i: usize| at(i).and_then(|x| input(x, "Bool")) == Some("b1");
            let radius = at(1).and_then(|x| input(x, "Float")).and_then(|f| f.trim_start_matches('f').parse().ok()).unwrap_or(0.0);
            out.push(PatrolLeaf { node, input: id, start: (kind, value), radius, repeat: yes(2), nearest: yes(3) });
        }
        out
    }

    /// KeepAnEyeOn's inputs (template SandboxAndKeepEyeOn: TargetToObserve, Observation Area, EndPursuitArea), by the
    /// template's names: (target type, target value), (location type, value, radius) x2.
    pub fn eye_on_inputs(&self, package: u32) -> Option<((i32, u32), (i32, u32, u32), (i32, u32, u32))> {
        let p = self.by_form.get(&package)?;
        let name = |id: u8| self.input_name(package, id); // (r722: the tree form's names, `input_name`)
        let parse = |v: &str, pre: &str| -> Vec<String> { v.trim_start_matches(pre).split(',').map(String::from).collect() };
        let (mut target, mut obs, mut end) = (None, None, None);
        for (id, ty, val) in &p.inputs {
            match (name(*id), ty.as_str()) {
                ("TargetToObserve", "SingleRef") => {
                    let v = parse(val, "tgt=");
                    target = Some((v.first()?.parse().ok()?, hex(v.get(1)?)?));
                }
                ("Observation Area", "Location") | ("EndPursuitArea", "Location") => {
                    let v = parse(val, "loc=");
                    let l = (v.first()?.parse().ok()?, hex(v.get(1)?)?, v.get(2)?.parse().ok()?);
                    if name(*id) == "EndPursuitArea" {
                        end = Some(l);
                    } else {
                        obs = Some(l);
                    }
                }
                _ => {}
            }
        }
        Some((target?, obs?, end?))
    }

    /// A package's procedure tree (None: the export has no `T` lines for it): its template's, or (r722) a
    /// template-less package's own (`tree_form`).
    pub fn tree(&self, package: u32) -> Option<crate::ai::tree::Tree> {
        self.with_tree(package, |t| t.clone())
    }

    /// (r722) The form whose `T` / `TC` / `D` lines are `package`'s procedure tree and input names, as the engine's tree getter finds the
    /// tree (docs/re/AI.md 4.3.1, TESCustomPackageData 0x14044C360, SE 28861): the template link followed to the package that has none,
    /// whose own tree it is. A package with no template is its own tree form (before r722 the form was always the package's template: 0
    /// for a template-less package, no tree). A template this parse did not keep (only the wanted
    /// packages and `TEMPLATES` are in `by_form`) ends the walk: its own lines are the tree. The six masters' templates have no template
    /// of their own (r722 checked: no chain is longer than one link). None: `package` is not in the parse.
    pub fn tree_form(&self, package: u32) -> Option<u32> {
        let p = self.by_form.get(&package)?;
        let (mut form, mut next) = (package, p.template);
        for _ in 0..16 {
            if next == 0 {
                break;
            }
            form = next;
            next = self.by_form.get(&form).map_or(0, |t| t.template);
        }
        Some(form)
    }

    /// (r722) The editor name (`D` line) of `package`'s input `id`, from its tree form (`tree_form`: the template's names, a template-less
    /// package's own); "" when the export names none.
    pub fn input_name(&self, package: u32, id: u8) -> &str {
        self.tree_form(package).and_then(|t| self.names.get(&(t, id))).map_or("", String::as_str)
    }

    /// `f` on the package's procedure tree (`tree`), without a copy: parsed once per tree form and its lines (`TreeMemo`).
    pub fn with_tree<R>(&self, package: u32, f: impl FnOnce(&crate::ai::tree::Tree) -> R) -> Option<R> {
        let t = self.tree_form(package)?;
        let lines = self.tree_lines.get(&t)?;
        let mut memo = self.trees.0.borrow_mut();
        let hit = memo.get(&t).is_some_and(|(l, _)| l == lines);
        if !hit {
            memo.insert(t, (lines.clone(), crate::ai::tree::Tree::parse(t, lines)));
        }
        memo.get(&t).and_then(|(_, tree)| tree.as_ref()).map(f)
    }

    pub fn template_name(&self, package: u32) -> String {
        self.by_form.get(&package).map_or("?".into(), |p| match p.template {
            0x1C254 => "Sandbox".into(),
            0x604EE => "SandboxWorking".into(),
            0x6C872 => "SandboxAndKeepEyeOn".into(),
            0x19717 => "Sleep".into(),
            0x19714 => "Eat".into(),
            0x16FAA => "Travel".into(),
            t => format!("{t:08X}"),
        })
    }
}

/// packages.txt parsed once with every package in it (mq-run round 171). `Packages::parse_with` re-read the whole export (3.6 MB,
/// ~93k lines) on every call: a scene's package lookup re-parsed it on each call while a package it names is not in the text, and
/// the force-greet and alias lookups once per new package (~6% of mq206_vision's work). `ParsedText::parse_with(extra)` is exactly
/// `Packages::parse_with(text, &[], extra)`: a package's record comes from its own `P` / `I` / `C` lines alone (in text order), so
/// the full parse restricted to the wanted forms is the same data, and `names` / `tree_lines` are every line's in both
/// (tests below: a hit, a miss, an empty ask, a changed text, the real export when it is here).
#[derive(Debug)]
pub struct ParsedText {
    full: Packages,
    /// (r584) every NPC's package list (the text's `N` lines), for a list asked for one base at a time (`list_of`)
    lists: BTreeMap<u32, Vec<u32>>,
    /// (r637) every NPC's default package list's form (the text's `ND` lines), for `default_of`
    default_lists: BTreeMap<u32, u32>,
    /// (r637) the text's own `F` lines (a test's text; the real export has none: `form_lists` then)
    form_lists: BTreeMap<u32, Vec<u32>>,
    /// (r763) every `N` line's list per NPC, in the text's order (a base with two `N` lines: `Packages::parse` wants both lists'
    /// packages and keeps the last list), and every `ND ` line's form list per NPC in order: `packages_for`'s r637 path
    lists_all: BTreeMap<u32, Vec<Vec<u32>>>,
    nd_all: BTreeMap<u32, Vec<u32>>,
    /// (r763) the `ND` lines as the r660 template pass reads them (the first word `ND`, the last line a base has)
    nd_first: BTreeMap<u32, u32>,
}

/// (r763) The server's switch (`SK_BACKGROUND_BUILDS`, set once at its start): `parsed` gives one text's parse to every copy of that text
/// (an equal string in another allocation: the force greets', the story actors', the inn's and the streamed regions' each read
/// packages.txt), and `install_parsed` puts a parse made on another thread in. A parse is a function of the text alone, so sharing it
/// changes no answer, only how often the 3.6 MB export is parsed and on which thread.
static PARSE_BY_CONTENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// (r763) Turn `parsed`'s sharing by content on or off (the server's start).
pub fn set_parse_by_content(on: bool) {
    PARSE_BY_CONTENT.store(on, std::sync::atomic::Ordering::Relaxed);
}

thread_local! {
    /// Each live text's parse, by the text's allocation. A `Weak` keeps the address the text's own while the entry is kept (the
    /// allocation is not freed while a weak pointer is out), and an `Rc<String>` with a weak pointer out cannot be changed in
    /// place (`Rc::get_mut` refuses; `Rc::make_mut` moves the value to a new allocation), so one address is one text. Entries
    /// whose text is gone are dropped on the next look-up.
    static PARSED: std::cell::RefCell<Vec<(std::rc::Weak<String>, std::rc::Rc<ParsedText>)>> = const { std::cell::RefCell::new(Vec::new()) };
}

thread_local! {
    /// (r763) The texts `install_parsed` keeps alive for their parse (the process's packages.txt: one).
    static PINNED: std::cell::RefCell<Vec<std::rc::Rc<String>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The parse of `text` (made on the first ask for this text, kept while it lives).
pub fn parsed(text: &std::rc::Rc<String>) -> std::rc::Rc<ParsedText> {
    PARSED.with(|c| {
        let mut c = c.borrow_mut();
        c.retain(|(w, _)| w.strong_count() > 0);
        if let Some((_, p)) = c.iter().find(|(w, _)| std::ptr::eq(w.as_ptr(), std::rc::Rc::as_ptr(text))) {
            return p.clone();
        }
        // (r763) an equal text's parse (another copy of the same file), kept for this allocation too
        if PARSE_BY_CONTENT.load(std::sync::atomic::Ordering::Relaxed) {
            if let Some(p) = c.iter().find(|(w, _)| w.upgrade().is_some_and(|t| *t == **text)).map(|(_, p)| p.clone()) {
                c.push((std::rc::Rc::downgrade(text), p.clone()));
                return p;
            }
        }
        let _w = crate::worklog::span("packages parsed", String::new); // (r995: a measure: the first ask's parse of the whole text, by its lines)
        if crate::worklog::on() {
            crate::worklog::work(text.lines().count() as u64);
        }
        let p = std::rc::Rc::new(parse_text(text));
        c.push((std::rc::Rc::downgrade(text), p.clone()));
        p
    })
}

/// (r763) The one parse of a text, by itself: what `parsed` makes on a text's first ask (a thread can make it: it is `Send`).
pub fn parse_text(text: &str) -> ParsedText {
    let lists = text.lines().filter_map(|line| {
        let t: Vec<&str> = line.split_whitespace().collect();
        (t.first() == Some(&"N") && t.len() >= 2).then(|| hex(t[1]).map(|n| (n, t[2..].iter().filter_map(|f| hex(f)).collect())))?
    }).collect();
    let default_lists = text.lines().filter(|l| l.starts_with("ND ")).filter_map(|line| {
        let t: Vec<&str> = line.split_whitespace().collect();
        Some((hex(t.get(1)?)?, hex(t.get(2)?)?))
    }).collect();
    // (r763) the lists line by line, as `Packages::parse`'s passes read them (`packages_for`)
    let mut lists_all: BTreeMap<u32, Vec<Vec<u32>>> = BTreeMap::new();
    let mut nd_all: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    let mut nd_first: BTreeMap<u32, u32> = BTreeMap::new();
    for line in text.lines() {
        let t: Vec<&str> = line.split_whitespace().collect();
        if t.first() == Some(&"N") && t.len() >= 2 {
            if let Some(npc) = hex(t[1]) {
                lists_all.entry(npc).or_default().push(t[2..].iter().filter_map(|f| hex(f)).collect());
            }
        }
        if let (Some(&"ND"), Some(npc)) = (t.first(), t.get(1).and_then(|f| hex(f))) {
            if let Some(flst) = t.get(2).and_then(|f| hex(f)) {
                nd_first.insert(npc, flst);
            }
        }
        if line.starts_with("ND ") {
            if let (Some(npc), Some(flst)) = (t.get(1).and_then(|f| hex(f)), t.get(2).and_then(|f| hex(f))) {
                nd_all.entry(npc).or_default().push(flst);
            }
        }
    }
    ParsedText { full: Packages::parse_inner(text, &[], &[], true), lists, default_lists, form_lists: form_lists_in(text), lists_all, nd_all, nd_first }
}

/// (r763) Put `p`, the parse of `text` made on another thread (`parse_text`), in this thread's parses, the text kept alive with it: with
/// `set_parse_by_content` every copy of the text finds it. Nothing when an equal text's parse is here already.
pub fn install_parsed(text: String, p: ParsedText) {
    PARSED.with(|c| {
        let mut c = c.borrow_mut();
        c.retain(|(w, _)| w.strong_count() > 0);
        if c.iter().any(|(w, _)| w.upgrade().is_some_and(|t| *t == text)) {
            return;
        }
        let rc = std::rc::Rc::new(text);
        c.push((std::rc::Rc::downgrade(&rc), std::rc::Rc::new(p)));
        PINNED.with(|k| k.borrow_mut().push(rc));
    })
}

impl ParsedText {
    /// The forms `Packages::parse_with(_, &[], extra)` keeps: `extra`, and the templates when `extra` is not empty.
    fn want(extra: &[u32]) -> std::collections::BTreeSet<u32> {
        let mut want: std::collections::BTreeSet<u32> = extra.iter().copied().collect();
        if !extra.is_empty() {
            want.extend(TEMPLATES);
        }
        want
    }

    /// (r584) `npc`'s (base form's) package list as the text has it (its `N` line); None: the export has none.
    pub fn list_of(&self, npc: u32) -> Option<&Vec<u32>> {
        self.lists.get(&npc)
    }

    /// (r637) `npc`'s default package list's members (its `ND` line's form list), as `Packages::parse` resolves them; None: no
    /// default list, its form list is unknown here, or SK_DEFAULT_PACKAGES=0.
    pub fn default_of(&self, npc: u32) -> Option<&Vec<u32>> {
        if !default_packages_on() || def_pack_templates().contains_key(&npc) {
            return None;
        }
        let flst = self.default_lists.get(&npc)?;
        self.form_lists.get(flst).or_else(|| form_lists().get(flst))
    }

    /// (r660, SK_TEMPLATE_PACKAGES) `npc`'s lists as `Packages::parse(text, &[npc])` resolves them (`ActorTemplates::resolve` over this
    /// text's `N` / `ND` lines): Ok((PKID, the default list's members; None when its form list is unknown here or
    /// SK_DEFAULT_PACKAGES=0)), Err(the leveled character whose pick decides).
    pub fn resolved_lists(&self, npc: u32) -> Result<(Vec<u32>, Option<&Vec<u32>>), u32> {
        match ActorTemplates::with(|t| t.resolve(npc, &|x| self.lists.get(&x).cloned(), &|x| self.default_lists.get(&x).copied())) {
            OwnLists::Lists { pkid, dplt } => Ok((pkid, if default_packages_on() { self.form_lists.get(&dplt).or_else(|| form_lists().get(&dplt)) } else { None })),
            OwnLists::Pick { lvln } => Err(lvln),
        }
    }

    /// (r763) Exactly `Packages::parse(text, npcs)` for the text this is the parse of, from the parse (no pass of the text): the lists
    /// by the same rule (r660's template pass with SK_TEMPLATE_PACKAGES=1, else r637's own `N` / `ND` lines), the wanted packages' records
    /// (a package's record comes from its own `P` / `I` / `C` lines alone, in text order, as `parse_with` says), every name and tree line.
    /// `Packages::parse` is three passes of the 3.6 MB export a call; `prepare_procedure` and `adopt` made one a new base on the tick.
    pub fn packages_for(&self, npcs: &[u32]) -> Packages {
        let mut p = self.lists_for(npcs);
        p.names = self.full.names.clone();
        p.tree_lines = self.full.tree_lines.clone();
        p
    }

    /// (r948, 12-22, `SK_READY_OFF_TICK`) What `into.merge(packages_for(npcs))` and `into.merge(parse_with(extra))` give, without a copy of
    /// every package's names and tree lines (67,000 lines of the text) each time: they are the text's, the same for every call, so they
    /// are put in once and only compared after. The first sight of Helgen's actors made that copy for each actor's lists and each new
    /// alias package on the tick (`interiors_alias_near` 377 ms on the game PC).
    pub fn add_to(&self, into: &mut Packages, npcs: &[u32], extra: &[u32]) {
        into.merge(self.lists_for(npcs));
        into.by_form.extend(self.records_with(extra));
        if into.names != self.full.names {
            for (k, v) in &self.full.names {
                if into.names.get(k) != Some(v) {
                    into.names.insert(*k, v.clone());
                }
            }
        }
        if into.tree_lines != self.full.tree_lines {
            for (k, v) in &self.full.tree_lines {
                if into.tree_lines.get(k) != Some(v) {
                    into.tree_lines.insert(*k, v.clone());
                }
            }
        }
    }

    /// `packages_for` less the names and tree lines.
    fn lists_for(&self, npcs: &[u32]) -> Packages {
        let mut p = Packages::default();
        let mut want: std::collections::BTreeSet<u32> = std::collections::BTreeSet::new();
        if template_packages_on() && !npcs.is_empty() {
            let mut wanted: Vec<u32> = npcs.to_vec();
            wanted.sort_unstable();
            wanted.dedup();
            ActorTemplates::with(|tpl| {
                for npc in wanted {
                    match tpl.resolve(npc, &|x| self.lists.get(&x).cloned(), &|x| self.nd_first.get(&x).copied()) {
                        OwnLists::Lists { pkid, dplt } => {
                            if !pkid.is_empty() {
                                want.extend(pkid.iter().copied());
                                want.extend(TEMPLATES);
                                p.lists.insert(npc, pkid);
                            }
                            if default_packages_on() {
                                if let Some(members) = self.form_lists.get(&dplt).or_else(|| form_lists().get(&dplt)) {
                                    want.extend(members.iter().copied());
                                    want.extend(TEMPLATES);
                                    p.defaults.insert(npc, members.clone());
                                }
                            }
                        }
                        OwnLists::Pick { lvln } => {
                            p.pick_dependent.insert(npc, lvln);
                            for (pick, (pkid, dplt)) in tpl.per_pick(npc, &|x| self.lists.get(&x).cloned(), &|x| self.nd_first.get(&x).copied()) {
                                // (r849) and each pick's lists: `select_engine_alias` walks the server's own pick's
                                let members = if default_packages_on() { self.form_lists.get(&dplt).or_else(|| form_lists().get(&dplt)).cloned().unwrap_or_default() } else { Vec::new() };
                                want.extend(pkid.iter().chain(&members).copied());
                                want.extend(TEMPLATES);
                                p.pick_lists.entry(npc).or_default().insert(pick, (pkid, members));
                            }
                        }
                    }
                }
            });
        } else {
            let mut asked: Vec<u32> = npcs.to_vec();
            asked.sort_unstable();
            asked.dedup();
            for &npc in &asked {
                for list in self.lists_all.get(&npc).into_iter().flatten() {
                    want.extend(list.iter().copied());
                    want.extend(TEMPLATES);
                    p.lists.insert(npc, list.clone());
                }
            }
            if default_packages_on() {
                for &npc in &asked {
                    for &flst in self.nd_all.get(&npc).into_iter().flatten() {
                        if let Some(&tpl) = def_pack_templates().get(&npc) {
                            p.defaults_inherited.insert(npc, tpl);
                            continue;
                        }
                        let Some(members) = self.form_lists.get(&flst).or_else(|| form_lists().get(&flst)) else { continue };
                        want.extend(members.iter().copied());
                        want.extend(TEMPLATES);
                        p.defaults.insert(npc, members.clone());
                    }
                }
            }
        }
        p.by_form = want.iter().filter_map(|f| self.full.by_form.get(f).map(|x| (*f, x.clone()))).collect();
        p
    }

    /// Exactly `Packages::parse_with(text, &[], extra)`.
    pub fn parse_with(&self, extra: &[u32]) -> Packages {
        let by_form = Self::want(extra).into_iter().filter_map(|f| self.full.by_form.get(&f).map(|p| (f, p.clone()))).collect();
        Packages { by_form, names: self.full.names.clone(), tree_lines: self.full.tree_lines.clone(), ..Default::default() }
    }

    /// (r807, 12-17) `npc`'s own package list as a scan of the text's lines for it reads it: the last `N` line of that base that lists a
    /// package (forcegreet.rs `base_greeters`' scan); None when no `N` line of it lists one.
    pub fn own_list(&self, npc: u32) -> Option<&Vec<u32>> {
        self.lists_all.get(&npc).and_then(|v| v.iter().rev().find(|l| !l.is_empty()))
    }

    /// (r807, 12-17) `parse_with(extra)`'s records alone: its `by_form`, without its copy of every package's names and tree lines (the
    /// same for every `extra`: a caller that has them once needs only the new records).
    pub fn records_with(&self, extra: &[u32]) -> BTreeMap<u32, Package> {
        Self::want(extra).into_iter().filter_map(|f| self.full.by_form.get(&f).map(|p| (f, p.clone()))).collect()
    }

    /// Would `into.by_form.extend(parse_with(extra).by_form)` or `into.names.extend(..names)` add a key `into` lacks? When not,
    /// and `into`'s entries came from this text's parses (so equal values), the merge changes nothing (`merges_nothing`).
    pub fn adds_to(&self, into: &Packages, extra: &[u32]) -> bool {
        Self::want(extra).iter().any(|f| self.full.by_form.contains_key(f) && !into.by_form.contains_key(f)) || self.full.names.keys().any(|k| !into.names.contains_key(k))
    }

    /// Merging `parse_with(extra)`'s packages and names into `into` changes nothing: each is there with the same value (the
    /// debug builds' check of a skipped merge).
    pub fn merges_nothing(&self, into: &Packages, extra: &[u32]) -> bool {
        Self::want(extra).iter().all(|f| self.full.by_form.get(f).is_none_or(|p| into.by_form.get(f) == Some(p))) && self.full.names.iter().all(|(k, v)| into.names.get(k) == Some(v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const DATA: &str = "N 00013479 000B0D13\nN 00013478 0003D143 0002C746 0002C812\n\
P 000B0D13 OrgnarWorkInn0x24 type=18 flags=40 template=000604EE sched=-1,-1,0,-1,-1,0 loc=0,BD056,256 target=-\n\
P 0003D143 MQDelphineSandboxInn type=18 flags=200000 template=0001C254 sched=-1,-1,0,-1,-1,0 loc=3,0,768 target=-\n\
C 0003D143 00000000\n\
P 0002C746 DelphineInnServices6x18 type=18 flags=200001 template=0006C872 sched=-1,-1,0,6,-1,1080 loc=0,98E60,512 target=0,14,0\n\
P 0002C812 DelphineSleep0x6 type=18 flags=200000 template=00019717 sched=-1,-1,0,0,-1,360 loc=0,ADE0B,500 target=2,1A,0\n";

    /// MQ101FortGuard1SitBlock 000AAF8D (SitTarget): the chopping block 000AA7CC is its seat; a linked-ref target is not one reference.
    #[test]
    fn a_sit_target_packages_seat_is_its_single_ref() {
        let data = "P 000AAF8D MQ101FortGuard1SitBlock type=18 flags=0 template=000A9277 sched=-1,-1,0,-1,-1,0 loc=- target=0,AA7CC,0 iflags=0\n\
I 000AAF8D 10 SingleRef tgt=0,AA7CC,0\nI 000AAF8D 03 Float f0\n\
P 00021218 MQ201SitLinkedRef type=18 flags=0 template=000A9277 sched=-1,-1,0,-1,-1,0 loc=- target=3,0,0 iflags=FC25\n\
I 00021218 10 SingleRef tgt=3,0,0\n\
P 000B0D13 OrgnarWorkInn0x24 type=18 flags=40 template=000604EE sched=-1,-1,0,-1,-1,0 loc=0,BD056,256 target=-\nI 000B0D13 10 SingleRef tgt=0,AA7CC,0\n";
        let p = Packages::parse_with(data, &[], &[0xAAF8D, 0x21218, 0xB0D13]);
        assert_eq!(p.sit_target(0xAAF8D), Some(0xAA7CC));
        assert_eq!(p.sit_target(0x21218), None);
        assert_eq!(p.sit_target(0xB0D13), None); // (not a SitTarget package)
    }

    #[test]
    fn a_patrol_packages_start_radius_and_repeat() {
        let data = "P 00101AF1 MQ101CaptainPatroltoMarker7 type=18 flags=0 template=0001722F sched=-1,-1,0,-1,-1,0 loc=- target=0,101AED,0 iflags=0\n\
I 00101AF1 00 SingleRef tgt=0,101AED,0\nI 00101AF1 01 Float f50\nI 00101AF1 02 Bool b0\nI 00101AF1 08 Bool b1\n\
P 000AAF8D MQ101FortGuard1SitBlock type=18 flags=0 template=000A9277 sched=-1,-1,0,-1,-1,0 loc=- target=0,AA7CC,0 iflags=0\n\
I 000AAF8D 10 SingleRef tgt=0,AA7CC,0\n";
        let p = Packages::parse_with(data, &[], &[0x101AF1, 0xAAF8D]);
        assert_eq!(p.patrol_inputs(0x101AF1), Some((0x101AED, 50.0, false)));
        assert_eq!(p.patrol_inputs(0xAAF8D), None); // (not a Patrol package)
    }

    #[test]
    fn sandbox_inputs_by_the_templates_names() {
        use crate::ai::sandbox::allow;
        let data = format!("{DATA}I 000B0D13 00 Location loc=0,BD056,256\nI 000B0D13 01 Bool b1\nI 000B0D13 03 Bool b0\nI 000B0D13 05 Bool b1\nI 000B0D13 06 Bool b0\nI 000B0D13 1F Bool b1\nI 000B0D13 19 Bool b0\nI 000B0D13 1D Float f1\n\
D 000604EE 00 Location\nD 000604EE 01 Allow Eating\nD 000604EE 03 Allow Sleeping\nD 000604EE 05 Allow Idle Markers\nD 000604EE 06 Allow Sitting\nD 000604EE 19 Prefered Path Only?\nD 000604EE 1D Energy\nD 000604EE 1F Allow Special Furniture\n");
        let p = Packages::parse(&data, &[0x13479]);
        let si = p.sandbox_inputs(0xB0D13).unwrap();
        // the same as docs/re/AI.md's reading of OrgnarWorkInn0x24 (tests/ai_sandbox.rs)
        assert_eq!(si.allow, allow::EAT | allow::IDLE_MARKERS | allow::SPECIAL_FURNITURE);
        assert_eq!((si.energy, si.preferred_path_only, si.location), (Some(1.0), false, (0, 0xBD056, 256)));
    }

    /// (r637) docs/re/AI.md 4.1 step 3: an NPC with no PKID list, or none of whose packages is valid, takes the first valid package
    /// of its default package list (`ND` -> the form list's members, in order); its own list still comes first when one is valid.
    #[test]
    fn r637_the_default_package_list_is_step_three() {
        let text = "N 0000B002 0000C001\nND 0000B001 0000F001\nND 0000B002 0000F001\nF 0000F001 0000C010,0000C011\n\
P 0000C001 OwnAtNoon type=18 flags=0 template=0001C254 sched=-1,-1,0,12,-1,60 loc=3,0,512 target=-\n\
P 0000C010 DefaultAtNight type=18 flags=0 template=0001C254 sched=-1,-1,0,0,-1,360 loc=3,0,512 target=-\n\
P 0000C011 DefaultAlways type=18 flags=0 template=0001C254 sched=-1,-1,0,-1,-1,0 loc=3,0,1024 target=-\n";
        let p = Packages::parse(text, &[0xB001, 0xB002]);
        let w = crate::worlddata::WorldData::default();
        let stages = BTreeMap::new();
        let cells = BTreeMap::new();
        let pick = |npc: u32, hour: f32| {
            let env = crate::worlddata::CondWorld { data: &w, stages: &stages, hour, day_of_week: None, raining: None, snowing: None, cells: &cells, missing: Default::default(), facts: None };
            let cal = crate::ai::select::Calendar { month: 0, day: 1, day_of_week: 0, hour };
            let mut rolls = crate::rng::Rolls { seed: 1, entity: 1, stream: crate::rng::stream::AI, tick: 0, n: 0 };
            p.select_engine(npc, &cal, false, &env, &crate::ai::conditions::Solution { subject: 1, ..Default::default() }, &mut rolls)
        };
        // no PKID list: the default list, first valid in its order
        assert_eq!(pick(0xB001, 3.0), Ok(Some(0xC010)));
        assert_eq!(pick(0xB001, 12.0), Ok(Some(0xC011)));
        // a PKID list: its package when valid, else the default list
        assert_eq!(pick(0xB002, 12.5), Ok(Some(0xC001)));
        assert_eq!(pick(0xB002, 3.0), Ok(Some(0xC010)));
        assert_eq!(pick(0xB002, 20.0), Ok(Some(0xC011)));
        // the cached parse answers the same list
        let rc = std::rc::Rc::new(text.to_string());
        assert_eq!(parsed(&rc).default_of(0xB001), Some(&vec![0xC010, 0xC011]));
        assert_eq!(parsed(&rc).default_of(0xB003), None);
    }

    #[test]
    fn orgnar_always_works_the_inn_and_delphine_waits_on_conditions() {
        let p = Packages::parse(DATA, &[0x13479, 0x13478]);
        assert_eq!(p.select(0x13479, None), Ok(0xB0D13));
        assert_eq!(p.template_name(0xB0D13), "SandboxWorking");
        assert!(p.select(0x13478, Some(12.0)).unwrap_err().contains("condition"));
        // without the conditional one first, the schedule decides
        let p2 = Packages::parse(&DATA.replace("0003D143 0002C746", "0002C746"), &[0x13478]);
        assert_eq!(p2.select(0x13478, Some(12.0)), Ok(0x2C746));
        assert_eq!(p2.select(0x13478, Some(3.0)), Ok(0x2C812));
        assert!(p2.select(0x13478, None).unwrap_err().contains("hour"));
    }

    /// mq-run round 171: the cached parse answers what a fresh `parse_with` does -- a hit (with its I / C lines, one before its P
    /// line, which neither keeps), a miss (only the templates), an empty ask, several at once; a changed text (in place through
    /// `Rc::make_mut`, and a new text) gives the new text's answer; `adds_to` / `merges_nothing` after a merge.
    #[test]
    fn round171_the_cached_parse_is_a_fresh_parse_for_a_hit_a_miss_and_a_changed_text() {
        use std::rc::Rc;
        let text = format!(
            "{DATA}I 0002C746 00 SingleRef tgt=0,14,0\nI 000AAAAA 00 Float f1\nP 000AAAAA Late type=18 flags=0 template=0001C254 sched=-1,-1,0,-1,-1,0 loc=- target=-\n\
             C 000AAAAA 00000000\nT 0001C254 0 -1 Sequence 1 0\nT 0001C254 1 0 Procedure Sandbox 0 p=\nD 0001C254 00 Location\nD 00019717 01 Bed\n\
             P 0001C254 Sandbox type=18 flags=0 template=00000000 sched=-1,-1,0,-1,-1,0 loc=- target=-\n"
        );
        let mut rc = Rc::new(text.clone());
        let asks: [&[u32]; 6] = [&[0x2C746], &[0xDEAD], &[], &[0xAAAAA, 0x3D143, 0xDEAD], &[0x1C254], &[0x2C812, 0x2C812]];
        let cached = parsed(&rc);
        for a in asks {
            assert_eq!(cached.parse_with(a), Packages::parse_with(&rc, &[], a), "ask {a:X?}");
        }
        assert!(Rc::ptr_eq(&cached, &parsed(&rc)), "one parse per text");
        // a merge, then the same ask adds nothing and changes nothing; a new package would add
        let mut into = Packages::default();
        let more = Packages::parse_with(&rc, &[], &[0xDEAD]);
        into.by_form.extend(more.by_form);
        into.names.extend(more.names);
        assert!(!cached.adds_to(&into, &[0xDEAD]) && cached.merges_nothing(&into, &[0xDEAD]));
        assert!(cached.adds_to(&into, &[0x2C746]) && !cached.merges_nothing(&into, &[0x2C746]));
        // changed in place: make_mut moves the text (a weak pointer is out), so the next ask parses the new text
        Rc::make_mut(&mut rc).push_str("P 000BBBBB New type=18 flags=0 template=00019717 sched=-1,-1,0,-1,-1,0 loc=- target=-\nD 00019717 01 Pillow\n");
        let again = parsed(&rc);
        for a in asks.iter().copied().chain([&[0xBBBBB][..]]) {
            assert_eq!(again.parse_with(a), Packages::parse_with(&rc, &[], a), "changed text, ask {a:X?}");
        }
        assert_eq!(again.parse_with(&[0xBBBBB]).names[&(0x19717, 1)], "Pillow");
        // another text (the old one dropped: its entry goes)
        drop(cached);
        let other = Rc::new(text.replace("Late", "Later"));
        assert_eq!(parsed(&other).parse_with(&[0xAAAAA]), Packages::parse_with(&other, &[], &[0xAAAAA]));
        assert_eq!(parsed(&other).parse_with(&[0xAAAAA]).by_form[&0xAAAAA].edid, "Later");
        // the tree memo: the same tree as a parse, and the new lines' tree once tree_lines change
        let mut p = Packages::parse_with(&rc, &[], &[0xAAAAA]);
        let t0 = p.tree(0xAAAAA).unwrap();
        assert_eq!(t0.nodes, crate::ai::tree::Tree::parse(0x1C254, &p.tree_lines[&0x1C254]).unwrap().nodes);
        p.tree_lines.insert(0x1C254, "T 0001C254 0 -1 Procedure Escort 0 p=\n".into());
        assert_eq!(p.tree(0xAAAAA).unwrap().nodes, crate::ai::tree::Tree::parse(0x1C254, &p.tree_lines[&0x1C254]).unwrap().nodes);
        assert_ne!(p.tree(0xAAAAA).unwrap().nodes, t0.nodes);
    }

    /// The real export (when it is here): the cached parse is a fresh parse for each of a spread of packages, a miss, and all at once.
    #[test]
    fn round171_the_cached_parse_of_the_real_export_is_a_fresh_parse() {
        let Some(text) = crate::ai::test_data("packages.txt") else { return };
        let rc = std::rc::Rc::new(text);
        let forms: Vec<u32> = rc.lines().filter(|l| l.starts_with("P ")).filter_map(|l| l.split_whitespace().nth(1).and_then(hex)).collect();
        let pick: Vec<u32> = forms.iter().copied().step_by((forms.len() / 6).max(1)).collect();
        let cached = parsed(&rc);
        for &f in &pick {
            assert_eq!(cached.parse_with(&[f]), Packages::parse_with(&rc, &[], &[f]), "{f:08X}");
        }
        assert_eq!(cached.parse_with(&[0xFFFF_FFF0]), Packages::parse_with(&rc, &[], &[0xFFFF_FFF0]));
        assert_eq!(cached.parse_with(&forms), Packages::parse_with(&rc, &[], &forms));
    }

    /// (r660) The template pass (docs/re/AI.md 4.1.1) on made-up records: an NPC template with 0x20 gives its list, 0x400 its `DPLT`;
    /// a clear bit keeps the NPC's own; a leveled template's leaves that agree decide, leaves that disagree are a pick; no `DPLT`
    /// anywhere is `PLST`. Off: the NPC's own `N` line and `ND` line only, and the templated ones refused (r637).
    #[test]
    fn r660_template_pass_resolves_the_lists() {
        set_template_packages_off_here(false); // (r662: the default is off; this test is the rule on)
        let loadout = "T 0000A001 tpl=0000A002 flags=32 tplist=0\nT 0000A002 tpl=00000000 flags=0 tplist=0\n\
T 0000A003 tpl=0000A002 flags=1024 tplist=0\nT 0000A004 tpl=0000B001 flags=1056 tplist=1\n\
T 0000A005 tpl=0000B002 flags=1056 tplist=1\nT 0000A006 tpl=00000000 flags=0 tplist=0\n\
T 0000A007 tpl=00000000 flags=0 tplist=0\nT 0000A008 tpl=00000000 flags=0 tplist=0\n\
N 0000B001 flags=3 none=0 e=1:0000A002:1,1:0000A002:1\nN 0000B002 flags=3 none=0 e=1:0000A002:1,1:0000A007:1\n";
        let text = "N 0000A002 0000C001\nND 0000A002 0000F001\nN 0000A003 0000C002\nN 0000A007 0000C003\n\
F 0000F001 0000C004\nF 00021E81 0000C005\n\
P 0000C001 A type=18 flags=0 template=00000000 sched=-1,-1,0,-1,-1,0\nP 0000C002 B type=18 flags=0 template=00000000 sched=-1,-1,0,-1,-1,0\n\
P 0000C003 C type=18 flags=0 template=00000000 sched=-1,-1,0,-1,-1,0\nP 0000C004 D type=18 flags=0 template=00000000 sched=-1,-1,0,-1,-1,0\n\
P 0000C005 E type=18 flags=0 template=00000000 sched=-1,-1,0,-1,-1,0\n";
        set_actor_templates_here(Some(ActorTemplates::parse(loadout)));
        let all = [0xA001, 0xA003, 0xA004, 0xA005, 0xA006];
        let p = Packages::parse(text, &all);
        assert_eq!(p.lists.get(&0xA001), Some(&vec![0xC001]), "0x20: the template's PKID");
        assert_eq!(p.defaults.get(&0xA001), Some(&vec![0xC005]), "0x400 clear, no DPLT of its own: PLST");
        assert_eq!(p.lists.get(&0xA003), Some(&vec![0xC002]), "0x20 clear: its own PKID");
        assert_eq!(p.defaults.get(&0xA003), Some(&vec![0xC004]), "0x400: the template's DPLT");
        assert_eq!((p.lists.get(&0xA004), p.defaults.get(&0xA004)), (Some(&vec![0xC001]), Some(&vec![0xC004])), "a leveled template whose leaves agree");
        assert_eq!(p.pick_dependent.get(&0xA005), Some(&0xB002), "leaves that disagree: the pick decides");
        assert_eq!((p.lists.get(&0xA006), p.defaults.get(&0xA006)), (None, Some(&vec![0xC005])), "no template, no lists: PLST");
        assert!(p.by_form.contains_key(&0xC005) && p.by_form.contains_key(&0xC004));
        let hit = std::rc::Rc::new(text.to_string());
        let parsed = parsed(&hit);
        for &n in &all {
            let r = parsed.resolved_lists(n);
            match r {
                Ok((l, d)) => assert_eq!((p.lists.get(&n).cloned().unwrap_or_default(), d.cloned()), (l, p.defaults.get(&n).cloned()), "{n:X}: the on-demand lists are the parse's"),
                Err(l) => assert_eq!(p.pick_dependent.get(&n), Some(&l)),
            }
        }
        let (w, stages, cells) = (crate::worlddata::WorldData::default(), BTreeMap::new(), BTreeMap::new());
        let env = crate::worlddata::CondWorld { data: &w, stages: &stages, hour: 12.0, day_of_week: None, raining: None, snowing: None, cells: &cells, missing: Default::default(), facts: None };
        let cal = crate::ai::select::Calendar { month: 0, day: 1, day_of_week: 0, hour: 12.0 };
        let mut rolls = crate::rng::Rolls { seed: 1, entity: 1, stream: crate::rng::stream::AI, tick: 0, n: 0 };
        let e = p.select_engine(0xA005, &cal, false, &env, &crate::ai::conditions::Solution { subject: 1, ..Default::default() }, &mut rolls).unwrap_err();
        assert!(e.starts_with("its leveled template's pick decides the lists of 0000A005"), "{e}");
        // (r849) and the server's own pick of the reference does decide: each reference runs its pick's package
        note_pick(0xE849_0001, 0xA002);
        note_pick(0xE849_0002, 0xA007);
        let mut runs = |r: u32| p.select_engine(0xA005, &cal, false, &env, &crate::ai::conditions::Solution { subject: r, ..Default::default() }, &mut rolls);
        assert_eq!((runs(0xE849_0001), runs(0xE849_0002)), (Ok(Some(0xC001)), Ok(Some(0xC003))));
        set_template_packages_off_here(true);
        let off = Packages::parse(text, &all);
        set_template_packages_off_here(false);
        set_actor_templates_here(None);
        assert_eq!(off.lists.get(&0xA003), Some(&vec![0xC002]));
        assert!(off.lists.get(&0xA001).is_none() && off.defaults.is_empty() && off.pick_dependent.is_empty(), "off: r637's lists: {off:?}");
    }

    /// (r722) A package with no template (PKCU template 0) is its own tree, as the engine's tree getter has it (docs/re/AI.md 4.3.1,
    /// 0x14044C360: the template link followed to the package that has none). Arvel's web package as the export writes it: its own
    /// `Sequence[ Sit p=01 ]` and its own name for input 01. A template instance runs its template's. (r760: the off case, no tree and no
    /// names, went with SK_PACKAGE_OWN_TREE's off path.)
    #[test]
    fn r722_a_template_less_package_is_its_own_tree() {
        use crate::ai::tree::Node;
        let text = "P 0002FFD1 MS13ArvelWebForcegreetPackage type=18 flags=0 template=00000000 sched=-1,-1,0,-1,-1,0 loc=- target=3,0,0 iflags=0\n\
C 0002FFD1 00663535000000003b00000045960300230000000000000000000000ffffffff\n\
I 0002FFD1 01 SingleRef tgt=3,0,0\nD 0002FFD1 00 Place to Travel\nD 0002FFD1 01 Target\n\
T 0002FFD1 0 -1 Sequence 1 0\nT 0002FFD1 1 0 Procedure Sit 0 p=01\n\
P 000AAF8D MQ101FortGuard1SitBlock type=18 flags=0 template=000A9277 sched=-1,-1,0,-1,-1,0 loc=- target=0,AA7CC,0 iflags=0\n\
I 000AAF8D 10 SingleRef tgt=0,AA7CC,0\n\
P 000A9277 SitTarget type=19 flags=0 template=00000000 sched=-1,-1,0,-1,-1,0 loc=- target=2,0,0 iflags=FEFF\n\
D 000A9277 10 Target\nT 000A9277 0 -1 Sequence 2 0\nT 000A9277 1 0 Procedure Sit 0 p=10\nT 000A9277 2 0 Procedure Wait 0 p=03,04\n";
        let p = Packages::parse_with(text, &[], &[0x2FFD1, 0xAAF8D, 0xA9277]);
        let names = |p: &Packages, f: u32| p.tree(f).map(|t| t.nodes.iter().filter_map(|n| if let Node::Procedure { name, params, .. } = n { Some(format!("{name}{params:02X?}")) } else { None }).collect::<Vec<_>>());
        assert_eq!(names(&p, 0xAAF8D), Some(vec!["Sit[10]".to_string(), "Wait[03, 04]".to_string()]), "an instance runs its template's tree");
        assert_eq!(p.input_name(0xAAF8D, 0x10), "Target");
        assert_eq!(p.tree_form(0x2FFD1), Some(0x2FFD1), "its own");
        assert_eq!(names(&p, 0x2FFD1), Some(vec!["Sit[01]".to_string()]));
        assert_eq!(p.input_name(0x2FFD1, 1), "Target");
        assert_eq!((p.tree_form(0xAAF8D), names(&p, 0xAAF8D).map(|v| v.len())), (Some(0xA9277), Some(2)), "an instance still runs its template's");
        assert_eq!(p.tree_form(0xA9277), Some(0xA9277), "a template run as a package is its own tree too");
        assert_eq!(p.tree_form(0xDEAD), None);
    }

    /// (r722) The real export (when it is here): every standalone template-less package (template 0, named as no package's template: 120
    /// in the six masters) has its own tree (r760: none had one off; that half went with the switch's off path); Arvel's 0002FFD1 and ambushSleepPackage 0009448B (the Sleep in a
    /// linked alcove: the draugr and frostbite spiders of legs 00, 03, 05 and 14 in the gym's census of 2026-12-13) read as the export has them.
    #[test]
    fn r722_every_standalone_template_less_package_of_the_export_has_its_own_tree() {
        use crate::ai::tree::Node;
        let Some(text) = crate::ai::test_data("packages.txt") else { return };
        let rc = std::rc::Rc::new(text);
        let pt = parsed(&rc);
        let full = &pt.full;
        let used: std::collections::BTreeSet<u32> = full.by_form.values().map(|p| p.template).filter(|&t| t != 0).collect();
        let standalone: Vec<u32> = full.by_form.values().filter(|p| p.template == 0 && !used.contains(&p.form)).map(|p| p.form).collect();
        assert!(standalone.len() >= 100, "the export's standalone template-less packages: {}", standalone.len());
        let p = Packages::parse_with(&rc, &[], &standalone);
        let on: Vec<u32> = standalone.iter().copied().filter(|&f| p.tree(f).is_some()).collect();
        let (sit, sleep) = (p.tree(0x2FFD1).map(|t| t.nodes), p.tree(0x9448B).map(|t| t.nodes));
        let (n1, n16) = (p.input_name(0x2FFD1, 1).to_string(), p.input_name(0x9448B, 0x16).to_string());
        println!("r722: {} standalone template-less packages; with a tree {}", standalone.len(), on.len());
        assert_eq!(on.len(), standalone.len(), "each has its own: missing {:08X?}", standalone.iter().filter(|f| !on.contains(f)).collect::<Vec<_>>());
        let leaf = |n: &Option<Vec<Node>>| n.as_ref().and_then(|v| v.iter().find_map(|x| if let Node::Procedure { name, params, .. } = x { Some((name.clone(), params.clone())) } else { None }));
        assert_eq!(leaf(&sit), Some(("Sit".to_string(), vec![0x01])), "MS13ArvelWebForcegreetPackage: Sequence[ Sit p=01 ]");
        assert_eq!(leaf(&sleep), Some(("Sleep".to_string(), vec![0x16])), "ambushSleepPackage: Sleep p=16");
        assert_eq!((n1.as_str(), n16.as_str()), ("Target", "Target"));
    }

    /// (r660) On the real catalogue (when it is here): the bases the gym's census of build 419/420 (legs 01, 04, 08) had as "no package
    /// list for <base> in the export", resolved as out/reports/r642/resolve.py does (the same rule in Python): each is decided but the
    /// six whose leveled leaves disagree.
    #[test]
    fn r660_the_census_bases_resolve_as_r642_reads_the_rule() {
        set_template_packages_off_here(false); // (r662: the default is off; this test is the rule on)
        let Some(text) = crate::ai::test_data("packages.txt") else { return };
        if ActorTemplates::with(|t| t.npc.is_empty()) || form_lists().is_empty() {
            return;
        }
        let rc = std::rc::Rc::new(text);
        let p = parsed(&rc);
        let decided = |b: u32| p.resolved_lists(b).map(|(l, d)| (l, d.cloned())).ok();
        let plst = form_lists().get(&DEFAULT_MASTER_PACKAGE_LIST).cloned();
        let f10d483 = form_lists().get(&0x10D483).cloned();
        // no template, no lists: PLST
        for b in [0x1363E, 0x13640, 0x1B1D9, 0x1B1DA, 0x1B1DB] {
            assert_eq!(decided(b), Some((vec![], plst.clone())), "{b:08X}");
        }
        // own DPLT 0010D483 (the "parse never loaded it" two)
        for b in [0x6DC9D, 0x829B3] {
            assert_eq!(decided(b), Some((vec![], f10d483.clone())), "{b:08X}");
        }
        // a leveled template whose leaves agree
        for b in [0xEC968, 0xEC96A] {
            assert_eq!(decided(b), Some((vec![], f10d483.clone())), "{b:08X}");
        }
        for b in [0x4E50A, 0x978AA, 0xB623A, 0xB623B, 0xB623C, 0xB6FCD, 0xB9FD8, 0xC97D1, 0xD97EE] {
            assert_eq!(decided(b), Some((vec![], plst.clone())), "{b:08X}");
        }
        assert_eq!(decided(0x8CACC), Some((vec![0xC81D4], plst.clone())));
        for b in [0x1E7A0, 0x1E7A1, 0x422AF, 0x422B0, 0x422B1, 0xDC5A3] {
            assert!(p.resolved_lists(b).is_err(), "{b:08X}: the pick decides");
        }
        // the parse the regions make gives the same
        let parse = Packages::parse(&rc, &[0xEC968, 0x6DC9D, 0x422AF]);
        assert_eq!(parse.defaults.get(&0xEC968), f10d483.as_ref());
        assert_eq!(parse.defaults.get(&0x6DC9D), f10d483.as_ref());
        assert_eq!(parse.pick_dependent.get(&0x422AF), Some(&0x42298));
        // r637's parse already had 0006DC9D's own ND (so that census line came from a sim that did not parse the base, not the data)
        set_template_packages_off_here(true);
        let off = Packages::parse(&rc, &[0xEC968, 0x6DC9D]);
        set_template_packages_off_here(false);
        assert_eq!(off.defaults.get(&0x6DC9D), f10d483.as_ref());
        assert!(!off.has_lists(0xEC968));
    }
}

/// Each of `bases`' (None: every NPC's) first listed package (its PKID list's top, an `N` line) with the P line's procedure type and interrupt
/// flags, as `RunningPackage`. A stand-in for the package an NPC's game reports where nothing runs package selection (the
/// model gym's games, the real-data dialogue tests); the server itself uses what the games report and what it drives.
pub fn first_listed(text: &str, bases: Option<&[u32]>) -> BTreeMap<u32, crate::ai::conditions::RunningPackage> {
    let mut first: BTreeMap<u32, u32> = BTreeMap::new();
    for line in text.lines() {
        let t: Vec<&str> = line.split_whitespace().collect();
        if t.first() == Some(&"N") && t.len() >= 3 {
            if let (Some(npc), Some(p)) = (hex(t[1]).filter(|n| bases.is_none_or(|b| b.contains(n))), hex(t[2])) {
                first.entry(npc).or_insert(p);
            }
        }
    }
    let running = running_flags(text);
    first.into_iter().filter_map(|(npc, p)| running.get(&p).map(|&r| (npc, r))).collect()
}

/// Every package's P line as the condition functions read a running one (`RunningPackage`: interrupt flags, procedure
/// type, template), by package form.
pub fn running_flags(text: &str) -> BTreeMap<u32, crate::ai::conditions::RunningPackage> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let t: Vec<&str> = line.split_whitespace().collect();
        if t.first() == Some(&"P") && t.len() >= 2 {
            let field = |k: &str| t.iter().find_map(|x| x.strip_prefix(k));
            if let (Some(form), Some(f), Some(k)) = (hex(t[1]), field("iflags=").and_then(|f| u16::from_str_radix(f, 16).ok()), field("type=").and_then(|k| k.parse().ok())) {
                let template = field("template=").and_then(hex).unwrap_or(0);
                out.insert(form, crate::ai::conditions::RunningPackage { form, interrupt_flags: f, kind: k, template });
            }
        }
    }
    out
}
