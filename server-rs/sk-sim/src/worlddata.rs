//! What the condition engine (ai/conditions.rs) reads of the world, from tools/re/world_export.py's `world.txt` (the
//! operator's own game files; never shipped), plus the server's live state (quest stages, the clock).
//!
//! `CondWorld` answers `CondEnv` from that, and nothing else: a question the server can't answer from its data
//! (the weather's rain or snow without the world clock's weather, a faction, an actor value...) is recorded in
//! `missing` and answered with the engine's "false"/zero. The caller treats a decision that read missing data as
//! undecidable, never as decided: an NPC whose package hangs on it stays where it is (or legacy).

use crate::ai::conditions::{CondEnv, FormId, PackageValue, RefId};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

/// Record type names -> the engine's FormType codes the condition functions test (ai::conditions::ftype): the engine's FormType
/// enum, in its order (TESForm +0x1A; the record signature's index: KYWD 0x04, GLOB 0x09, NPC_ 0x2B, CELL 0x3C, ACHR 0x3E, QUST
/// 0x4D, PACK 0x4F, FLST 0x5B, VTYP 0x62, LCTN 0x68, ... VOLI 0x89). (mq-run round 264: every type world.txt's T lines name; round
/// 260 and before kept twelve, so a condition on any other form -- a package (GetIsCurrentPackage), an activator, a scene -- read
/// "a form's record type" as missing.)
const FORM_TYPES: &[&str] = &[
    "NONE", "TES4", "GRUP", "GMST", "KYWD", "LCRT", "AACT", "TXST", "MICN", "GLOB", "CLAS", "FACT", "HDPT", "EYES", "RACE", "SOUN",
    "ASPC", "SKIL", "MGEF", "SCPT", "LTEX", "ENCH", "SPEL", "SCRL", "ACTI", "TACT", "ARMO", "BOOK", "CONT", "DOOR", "INGR", "LIGH",
    "MISC", "APPA", "STAT", "SCOL", "MSTT", "GRAS", "TREE", "FLOR", "FURN", "WEAP", "AMMO", "NPC_", "LVLN", "KEYM", "ALCH", "IDLM",
    "NOTE", "COBJ", "PROJ", "HAZD", "SLGM", "LVLI", "WTHR", "CLMT", "SPGD", "RFCT", "REGN", "NAVI", "CELL", "REFR", "ACHR", "PMIS",
    "PARW", "PGRE", "PBEA", "PFLA", "PCON", "PBAR", "PHZD", "WRLD", "LAND", "NAVM", "TLOD", "DIAL", "INFO", "QUST", "IDLE", "PACK",
    "CSTY", "LSCR", "LVSP", "ANIO", "WATR", "EFSH", "TOFT", "EXPL", "DEBR", "IMGS", "IMAD", "FLST", "PERK", "BPTD", "ADDN", "AVIF",
    "CAMS", "CPTH", "VTYP", "MATT", "IPCT", "IPDS", "ARMA", "ECZN", "LCTN", "MESG", "RGDL", "DOBJ", "LGTM", "MUSC", "FSTP", "FSTS",
    "SMBN", "SMQN", "SMEN", "DLBR", "MUST", "DLVW", "WOOP", "SHOU", "EQUP", "RELA", "SCEN", "ASTP", "OTFT", "ARTO", "MATO", "MOVT",
    "SNDR", "DUAL", "SNCT", "SOPM", "COLL", "CLFM", "REVB", "LENS", "LSPR", "VOLI",
];

/// The twelve types kept before round 264 (`SK_FORM_TYPES_ALL=0`).
const FORM_TYPES_OLD: &[&str] = &["KYWD", "GLOB", "FACT", "RACE", "NPC_", "CELL", "REFR", "ACHR", "WRLD", "QUST", "FLST", "LCTN"];

/// (mq-run round 264, `SK_FORM_TYPES_ALL`, default on; 0: off, the twelve types kept before)
pub fn form_types_all() -> bool {
    std::env::var("SK_FORM_TYPES_ALL").map_or(true, |v| v != "0")
}

fn ftype_in(name: &str, all: bool) -> Option<u8> {
    if !all && !FORM_TYPES_OLD.contains(&name) {
        return None;
    }
    FORM_TYPES.iter().position(|n| *n == name).filter(|&i| i > 2).map(|i| i as u8)
}

/// What a base form is, as a cell's references are sorted (furniture, idle markers, NPCs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BaseKind {
    Furniture,
    IdleMarker,
    Npc,
}

/// The world facts the conditions read.
#[derive(Clone, Debug, Default)]
pub struct WorldData {
    /// (r851) (package, input id) -> its value, for the conditions on package data (simhost `set_vm_vars`)
    pub package_refs: BTreeMap<(FormId, u8), PackageValue>,
    /// (r851) (package, input id) -> the keyword of the running actor's linked reference (a target input of PTDA type 3; 0 the default link)
    pub package_links: BTreeMap<(FormId, u8), FormId>,
    /// (r861) (package, input id) -> the package quest's alias a target input names (PTDA type 4, `tgt=4,<alias>`): resolved through
    /// `alias_fills` (`package_value`)
    pub package_aliases: BTreeMap<(FormId, u8), i32>,
    /// (r861) (package, alias) -> the reference the package's quest's alias holds, as the server's story has it (simhost
    /// `pkg_alias_refs`, set by the interiors from the story's fills)
    pub alias_fills: BTreeMap<(FormId, i32), RefId>,
    /// (r861) references the server's story created at run time (a created alias's actor: MQ201's escape guards): no record, so no
    /// linked reference (`SK_CREATED_NO_LINK`)
    pub created: std::collections::BTreeSet<RefId>,
    pub types: BTreeMap<FormId, u8>,
    /// furniture, idle marker and NPC base forms (T lines), whatever `parse_with` keeps: a cell's references sorted by kind
    pub base_kind: BTreeMap<FormId, BaseKind>,
    /// furniture base -> MNAM (FM lines: 0x40000000 can sit, 0x80000000 can sleep)
    pub furn_mnam: BTreeMap<FormId, u32>,
    /// (r1007) who may use which furniture. Shared: every region's world facts are a copy of these
    pub users: std::sync::Arc<FurnitureUsers>,
    /// (r849) where the references stand that packages name as a Location or a target, by space (an interior cell or a worldspace): the
    /// server fills it with `ext_objects`
    #[allow(clippy::type_complexity)]
    pub places: std::sync::Arc<BTreeMap<FormId, Vec<(RefId, crate::state::Vec3, f32)>>>,
    /// (r849) the exteriors' furniture and idle markers by (worldspace, grid x, grid y): the server fills it (streamnpcs `Shared::build`),
    /// `parse_with` does not. Shared: every region's world facts are a copy of these.
    pub ext_objects: std::sync::Arc<BTreeMap<(FormId, i16, i16), Vec<(RefId, crate::brain::Object)>>>,
    /// reference or cell -> owner (OW lines: an NPC base or a faction)
    pub owner: BTreeMap<RefId, FormId>,
    /// references that start disabled (`D` lines)
    pub disabled: BTreeSet<RefId>,
    /// the export has `D` lines at all (an older world.txt doesn't: then "disabled" is unknown, not "no")
    pub disabled_known: bool,
    /// cell -> its location
    pub cell_location: BTreeMap<FormId, FormId>,
    /// location -> its parent
    pub location_parent: BTreeMap<FormId, FormId>,
    /// reference -> its cell (`R` lines)
    pub ref_cell: BTreeMap<RefId, FormId>,
    /// reference -> its base object
    pub ref_base: BTreeMap<RefId, FormId>,
    /// reference -> where it is (references kept by `parse_with`'s cells)
    pub ref_pos: BTreeMap<RefId, crate::state::Vec3>,
    /// reference -> its z rotation (radians), for the same references
    pub ref_angle: BTreeMap<RefId, f32>,
    /// (mq-run round 369) reference -> its linked reference by the default keyword (XLKR keyword 0: a patrol's next node, AI.md 17.4),
    /// for the same references
    pub ref_link: BTreeMap<RefId, RefId>,
    /// (r576) (reference, keyword) -> its linked reference by that keyword (XLKR with a keyword: a Patrol package's start of PTDA type
    /// 3 names one, e.g. MQ101PoolRoomPatrol's 000572B0), for the same references
    pub ref_link_kw: BTreeMap<(RefId, FormId), RefId>,
    /// (round 369) reference -> its patrol idle time in seconds (REFR XPRD; `PI <ref> <seconds>` lines, tools/re/world_export.py).
    pub patrol_idle: BTreeMap<RefId, f32>,
    /// (round 369) the export read XPRD (its `PIK 1` line): a reference without a `PI` line has no patrol idle time (0), rather
    /// than an unknown one. False from a catalogue made before the lines (the shared one of 2026-11-04) unless the side file
    /// (`add_patrol_idle`, tools/re/patrol_idle_side.sh) is read.
    pub patrol_idle_known: bool,
    /// LIGH records, placed lights' XRDS and XLIG fade offsets
    pub lights: BTreeMap<FormId, crate::ai::detection::LighRecord>,
    pub ref_xrds: BTreeMap<RefId, f32>,
    pub ref_xlig: BTreeMap<RefId, f32>,
    /// interior lighting (XCLL): ambient rgb, directional rgb, directional fade, LTMP template, inherit flags
    pub cell_lighting: BTreeMap<FormId, ([u8; 3], [u8; 3], f32, FormId, u32)>,
    /// lighting templates (LGTM): ambient rgb, directional rgb, directional fade
    pub templates: BTreeMap<FormId, ([u8; 3], [u8; 3], f32)>,
    /// NPC base -> ACBS flags; NPC base -> DNAM skill values and offsets
    pub npc_flags: BTreeMap<FormId, u32>,
    pub skills: BTreeMap<FormId, ([u8; 18], [u8; 18])>,
    /// NPC base -> its bounds (OBND: min xyz, max xyz) and height (NAM6); race -> (male, female) height; reference -> scale
    pub npc_bounds: BTreeMap<FormId, ([f32; 3], [f32; 3], f32)>,
    pub race_height: BTreeMap<FormId, (f32, f32)>,
    /// race -> RACE DATA flags (RC lines)
    pub race_flags: BTreeMap<FormId, u32>,
    pub ref_scale: BTreeMap<RefId, f32>,
    /// NPC base -> its race (N lines)
    pub npc_race: BTreeMap<FormId, FormId>,
    /// the story's script variables ((form, variable lower-case, e.g. "::playerinroom_var") -> value) as its VM has them, for
    /// GetVMQuestVariable / GetVMScriptVariable in package conditions (the server hands the story's view of the variables the
    /// packages name: simhost `set_vm_vars`); a variable not here is unknown. MQ106DelphineToRoom needs
    /// GetVMQuestVariable(MQ106, ::playerInRoom_var) == 1 (MQ106InnRoomTriggerScript sets it with stage 20).
    pub vm_vars: Option<BTreeMap<(FormId, String), f32>>,
    /// the story's done stages per quest (GetStageDone), when the server hands its story's view (simhost `set_vm_vars`); None: unknown
    pub stages_done: Option<BTreeMap<FormId, BTreeSet<u16>>>,
    /// (mq-run round 264) references' cells now as the server's story has them (storyactors `Procedures`: `Story::ref_cells_for`), ahead
    /// of the export's placed cell (`ref_cell`); None: the export's alone
    pub cells_now: Option<BTreeMap<RefId, FormId>>,
    /// (mq-run round 264) the party's cells (the story's `party_cells`): GetInCell / GetInSameCell on the player read them
    pub party_cells: Option<Vec<FormId>>,
    /// (r611) cell -> its DATA interior flag (bit 0), from world.txt's `C` lines (`C <cell> <loc> <world> <interior> ...`): IsInInterior
    /// (300) reads the subject's parent cell's flag. A cell without a line (an older export) is unknown, not "exterior".
    pub cell_interior: BTreeMap<FormId, bool>,
    /// (r854) an exterior cell -> its worldspace (C lines)
    pub cell_world: BTreeMap<FormId, FormId>,
    /// (bosgame act1-sims, `SK_COND_WORLDSPACE`) the worldspaces the C lines name: an exterior region hands its own worldspace's form
    /// as the "cell" of one it holds no placed cell for (simhost `Region::cell_of`), and such a subject's worldspace is that form
    pub worlds: BTreeSet<FormId>,
    /// (r900, `SK_REGION_QUEST_COMPLETED`) the quests the server's story has completed, handed to a region (simhost `set_completed`) for
    /// its own package decisions (GetQuestCompleted 543); None: not handed (a named miss)
    pub quests_completed: Option<BTreeSet<FormId>>,
}

/// LIGH flags that make a shadow-casting light (UESP's LIGH table: shadow spotlight, hemisphere, omnidirectional).
pub const LIGHT_SHADOW: u32 = 0x400 | 0x800 | 0x1000;
/// Inherit flags (XCLL +88) for the ambient and directional colours and the directional fade.
const INHERIT_AMBIENT: u32 = 0x1;
const INHERIT_DIRECTIONAL: u32 = 0x2;
const INHERIT_DIRECTIONAL_FADE: u32 = 0x40;
/// Sneak's place in DNAM's skill list (OneHanded .. Enchanting).
const SKILL_SNEAK: usize = 9;

/// (r1126) The item that every idle entering the furniture `base` asks its user to hold (GetItemCount > 0 on the idle; 0: none). One base of the
/// six masters: BucketCarryPourMarker (keyword 0001E376, BucketPourRoot 0001E344: both its enter idles ask for the bucket 00012FDF). The
/// wood and stone piles have an idle for each hand, the pickaxe markers a root for each pickaxe. `r1126_the_one_furniture_that_asks_for_an_item` checks it.
pub fn entry_item(base: FormId) -> FormId {
    if base == 0x1E342 { 0x12FDF } else { 0 }
}

/// (r1007) What the engine's furniture test 0x140235830 reads (docs/re/AI.md 1.3): the furniture's interaction keyword, and the keywords an
/// actor has (`Actor::HasKeyword` 0x1405D7140: the reference's base's, else its race's). Of every NPC, whatever `parse_with` keeps: a leveled
/// actor's pick is in no list of forms.
#[derive(Clone, Debug, Default)]
pub struct FurnitureUsers {
    /// furniture base -> its KNAM (`FK` lines of furn_mnam.txt)
    pub keywords: BTreeMap<FormId, FormId>,
    /// the export read KNAM (its `FKV 1` line): a furniture without an `FK` line is anyone's, rather than unknown
    pub known: bool,
    /// NPC base -> (race, template, ACBS template flags) (N lines)
    npcs: BTreeMap<FormId, (FormId, FormId, u32)>,
    /// NPC base or race -> its keywords (K lines)
    has: BTreeMap<FormId, Vec<FormId>>,
}

impl FurnitureUsers {
    /// The interaction keyword of the furniture `base` (0: none, or not known).
    pub fn keyword(&self, base: FormId) -> FormId {
        self.keywords.get(&base).copied().unwrap_or(0)
    }

    /// The record `base` takes a part from: itself, or its template's where the ACBS template flag `part` is set.
    fn source(&self, mut base: FormId, part: u32) -> Option<FormId> {
        for _ in 0..8 {
            let &(_, tmpl, flags) = self.npcs.get(&base)?;
            if tmpl == 0 || flags & part == 0 {
                return Some(base);
            }
            base = tmpl;
        }
        None
    }

    /// Has an actor of `base` the keyword? None: the export does not say who it is (a leveled actor before its pick).
    pub fn actor_has(&self, base: FormId, keyword: FormId) -> Option<bool> {
        let of = |f: FormId| self.has.get(&f).is_some_and(|k| k.contains(&keyword));
        let race = self.npcs.get(&self.source(base, 0x1)?)?.0; // (template flags: 0x1 traits, 0x1000 keywords)
        if race == 0 {
            return None;
        }
        Some(of(race) || of(self.source(base, 0x1000)?))
    }

    /// Of the keywords the furniture ask for, those an actor of `base` does not have.
    pub fn barred(&self, base: FormId) -> BTreeSet<FormId> {
        let asked: BTreeSet<FormId> = self.keywords.values().copied().collect();
        asked.into_iter().filter(|&k| self.actor_has(base, k) == Some(false)).collect()
    }
}

impl WorldData {
    /// Parse world.txt, keeping types and refs only for `forms` (the forms the NPCs' conditions name, and the NPCs;
    /// empty = all), and every cell, location and disabled line.
    pub fn parse(text: &str, forms: &BTreeSet<FormId>) -> WorldData {
        Self::parse_with(text, forms, &BTreeSet::new())
    }

    /// As `parse`, also keeping every reference placed in `cells` (with its position): a region's lights.
    pub fn parse_with(text: &str, forms: &BTreeSet<FormId>, cells: &BTreeSet<FormId>) -> WorldData {
        let keep = |f: FormId| forms.is_empty() || forms.contains(&f);
        let hex = |s: &str| u32::from_str_radix(s, 16).ok();
        let mut w = WorldData::default();
        let all_types = form_types_all();
        let mut users = FurnitureUsers::default();
        let mut races = BTreeSet::new();
        for line in text.lines() {
            let mut t = line.split_whitespace();
            match t.next() {
                Some("T") => {
                    if let (Some(f), Some(n)) = (t.next().and_then(hex), t.next()) {
                        match n {
                            "FURN" => {
                                w.base_kind.insert(f, BaseKind::Furniture);
                            }
                            "IDLM" => {
                                w.base_kind.insert(f, BaseKind::IdleMarker);
                            }
                            "NPC_" => {
                                w.base_kind.insert(f, BaseKind::Npc);
                            }
                            "RACE" => {
                                races.insert(f);
                            }
                            _ => {}
                        }
                        if keep(f) {
                            if let Some(c) = ftype_in(n, all_types) {
                                w.types.insert(f, c);
                            }
                        }
                    }
                }
                Some("PIK") => w.patrol_idle_known = true,
                Some("PI") => {
                    if let (Some(r), Some(v)) = (t.next().and_then(hex), t.next().and_then(|v| v.parse::<f32>().ok())) {
                        w.patrol_idle.insert(r, v);
                    }
                }
                Some("R") => {
                    if let (Some(r), Some(b), Some(c)) = (t.next().and_then(hex), t.next().and_then(hex), t.next().and_then(hex)) {
                        let in_cell = cells.contains(&c);
                        if keep(r) || in_cell {
                            w.ref_cell.insert(r, c);
                            w.ref_base.insert(r, b);
                        }
                        if in_cell {
                            let p: Vec<f32> = t.by_ref().take(6).filter_map(|v| v.parse().ok()).collect();
                            if p.len() >= 3 {
                                w.ref_pos.insert(r, crate::state::Vec3::new(p[0], p[1], p[2]));
                            }
                            if p.len() == 6 {
                                w.ref_angle.insert(r, p[5]);
                            }
                        }
                        // the linked references (`<keyword>:<ref>`): the default keyword's is the patrol link. Of every reference kept,
                        // not only the wanted cells': the interiors' world index is parsed with no cells (9c: before, an interior's
                        // patrol was its start node alone)
                        if keep(r) || in_cell {
                            // (r576) a line's first link of each keyword (as `find` took the default's); another keyword's link is
                            // kept too (a Patrol whose start is the actor's link by that keyword: `ref_link_kw`)
                            let mut seen = BTreeSet::new();
                            for (k, l) in t.filter_map(|v| v.split_once(':')).filter_map(|(k, l)| Some((hex(k)?, hex(l)?))) {
                                if !seen.insert(k) {
                                    continue;
                                }
                                if k == 0 {
                                    w.ref_link.insert(r, l);
                                } else {
                                    w.ref_link_kw.insert((r, k), l);
                                }
                            }
                        }
                    }
                }
                Some("LG") => {
                    let v: Vec<&str> = t.collect();
                    if let (Some(f), true) = (v.first().and_then(|x| hex(x)), v.len() >= 7) {
                        let n = |i: usize| v[i].parse::<u32>().unwrap_or(0);
                        w.lights.insert(f, crate::ai::detection::LighRecord { radius: n(1), color: [n(2) as u8, n(3) as u8, n(4) as u8], flags: n(5), fade: v[6].parse().unwrap_or(1.0) });
                    }
                }
                Some("XR") => {
                    if let (Some(r), Some(x)) = (t.next().and_then(hex), t.next().and_then(|v| v.parse().ok())) {
                        w.ref_xrds.insert(r, x);
                    }
                }
                Some("XL") => {
                    if let (Some(r), Some(x)) = (t.next().and_then(hex), t.next().and_then(|v| v.parse().ok())) {
                        w.ref_xlig.insert(r, x);
                    }
                }
                Some("CL") => {
                    let v: Vec<&str> = t.collect();
                    if v.len() >= 10 {
                        if let Some(c) = hex(v[0]) {
                            if cells.contains(&c) {
                                let b = |i: usize| v[i].parse::<u8>().unwrap_or(0);
                                w.cell_lighting.insert(c, ([b(1), b(2), b(3)], [b(4), b(5), b(6)], v[7].parse().unwrap_or(0.0), hex(v[8]).unwrap_or(0), v[9].parse().unwrap_or(0)));
                            }
                        }
                    }
                }
                Some("LT") => {
                    let v: Vec<&str> = t.collect();
                    if v.len() >= 8 {
                        if let Some(f) = hex(v[0]) {
                            let b = |i: usize| v[i].parse::<u8>().unwrap_or(0);
                            w.templates.insert(f, ([b(1), b(2), b(3)], [b(4), b(5), b(6)], v[7].parse().unwrap_or(0.0)));
                        }
                    }
                }
                Some("K") => {
                    if let (Some(f), Some(l)) = (t.next().and_then(hex), t.next()) {
                        if races.contains(&f) || w.base_kind.get(&f) == Some(&BaseKind::Npc) {
                            users.has.insert(f, l.split(',').filter_map(hex).collect());
                        }
                    }
                }
                Some("N") => {
                    let v: Vec<&str> = t.collect();
                    if let (Some(n), Some(r)) = (v.first().and_then(|x| hex(x)), v.get(2).and_then(|x| hex(x))) {
                        let template = v.get(6).and_then(|x| hex(x)).unwrap_or(0);
                        users.npcs.insert(n, (r, template, v.get(7).and_then(|x| x.parse().ok()).unwrap_or(0)));
                    }
                    if let (Some(n), Some(fl)) = (v.first().and_then(|x| hex(x)), v.get(4).and_then(|x| x.parse::<u32>().ok())) {
                        if keep(n) {
                            w.npc_flags.insert(n, fl);
                            if let Some(r) = v.get(2).and_then(|x| hex(x)) {
                                w.npc_race.insert(n, r);
                            }
                        }
                    }
                }
                Some("NB") => {
                    let v: Vec<&str> = t.collect();
                    if let (Some(n), true) = (v.first().and_then(|x| hex(x)), v.len() >= 8) {
                        if keep(n) {
                            let f = |i: usize| v[i].parse::<f32>().unwrap_or(0.0);
                            w.npc_bounds.insert(n, ([f(1), f(2), f(3)], [f(4), f(5), f(6)], f(7)));
                        }
                    }
                }
                Some("RH") => {
                    let v: Vec<&str> = t.collect();
                    if let (Some(r), true) = (v.first().and_then(|x| hex(x)), v.len() >= 3) {
                        w.race_height.insert(r, (v[1].parse().unwrap_or(1.0), v[2].parse().unwrap_or(1.0)));
                    }
                }
                Some("RC") => {
                    if let (Some(r), Some(f)) = (t.next().and_then(hex), t.next().and_then(|v| v.parse().ok())) {
                        w.race_flags.insert(r, f);
                    }
                }
                Some("FM") => {
                    if let (Some(f), Some(m)) = (t.next().and_then(hex), t.next().and_then(|v| v.parse().ok())) {
                        w.furn_mnam.insert(f, m);
                    }
                }
                Some("OW") => {
                    if let (Some(r), Some(o)) = (t.next().and_then(hex), t.next().and_then(hex)) {
                        w.owner.insert(r, o);
                    }
                }
                Some("XS") => {
                    if let (Some(r), Some(x)) = (t.next().and_then(hex), t.next().and_then(|v| v.parse().ok())) {
                        w.ref_scale.insert(r, x);
                    }
                }
                Some("NS") => {
                    let v: Vec<&str> = t.collect();
                    if let (Some(n), true) = (v.first().and_then(|x| hex(x)), v.len() >= 37) {
                        if keep(n) {
                            let mut a = [0u8; 18];
                            let mut o = [0u8; 18];
                            for i in 0..18 {
                                a[i] = v[1 + i].parse().unwrap_or(0);
                                o[i] = v[19 + i].parse().unwrap_or(0);
                            }
                            w.skills.insert(n, (a, o));
                        }
                    }
                }
                Some("C") => {
                    if let (Some(c), Some(l)) = (t.next().and_then(hex), t.next().and_then(hex)) {
                        if l != 0 {
                            w.cell_location.insert(c, l);
                        }
                        // (r611) the world, then the interior flag (tools/re/world_export.py: `int(DATA & 1)`)
                        if let (Some(ws), Some(i)) = (t.next(), t.next().and_then(|v| v.parse::<u8>().ok())) {
                            w.cell_interior.insert(c, i & 1 != 0);
                            if let Some(ws) = hex(ws).filter(|&x| x != 0 && i & 1 == 0) {
                                w.cell_world.insert(c, ws);
                                w.worlds.insert(ws);
                            }
                        }
                    }
                }
                Some("L") => {
                    if let (Some(l), Some(p)) = (t.next().and_then(hex), t.next().and_then(hex)) {
                        w.location_parent.insert(l, p);
                    }
                }
                Some("D") => {
                    w.disabled_known = true;
                    if let Some(r) = t.next().and_then(hex) {
                        w.disabled.insert(r);
                    }
                }
                _ => {}
            }
        }
        w.users = std::sync::Arc::new(users);
        w
    }

    /// An NPC's Sneak skill (detection's detector_sneak). Err for an auto-calc NPC (ACBS 0x10): its skills come from
    /// its class and level, a formula not decompiled yet; or when the export lacks the NPC.
    /// (r894) An NPC's skill `av` (actor values 6..23: One-Handed .. Enchanting) as written (NS: base + offset); Err for an auto-calc NPC
    /// (its class and level decide: detect.rs) or one the export lacks.
    pub fn npc_skill(&self, base: FormId, av: u8) -> Result<f32, String> {
        let i = (av as usize).checked_sub(6).filter(|i| *i < 18).ok_or_else(|| format!("actor value {av} is not a skill"))?;
        match (self.npc_flags.get(&base), self.skills.get(&base)) {
            (Some(f), _) if f & 0x10 != 0 => Err(format!("{base:08X}'s skills are auto-calculated from class and level")),
            (Some(_), Some((v, o))) => Ok(v[i] as f32 + o[i] as f32),
            _ => Err(format!("{base:08X}'s skills aren't in world.txt (NS lines)")),
        }
    }

    pub fn npc_sneak(&self, base: FormId) -> Result<f32, String> {
        match (self.npc_flags.get(&base), self.skills.get(&base)) {
            (Some(f), _) if f & 0x10 != 0 => Err(format!("{base:08X}'s skills are auto-calculated from class and level (not decompiled yet)")),
            (Some(_), Some((v, o))) => Ok(v[SKILL_SNEAK] as f32 + o[SKILL_SNEAK] as f32),
            _ => Err(format!("{base:08X}'s skills aren't in world.txt (NS lines)")),
        }
    }

    /// An actor's body as detection reads it: (bound min z, bound max z, scale = race height x NAM6 x the reference's
    /// XSCL). None when the export lacks the NPC's bounds or race.
    pub fn actor_body(&self, base: FormId, reference: Option<RefId>) -> Option<(f32, f32, f32)> {
        let (lo, hi, nam6) = *self.npc_bounds.get(&base)?;
        let (m, f) = *self.race_height.get(self.npc_race.get(&base)?)?;
        let female = self.npc_flags.get(&base).is_some_and(|fl| fl & 1 != 0);
        let xs = reference.and_then(|r| self.ref_scale.get(&r)).copied().unwrap_or(1.0);
        Some((lo[2], hi[2], if female { f } else { m } * nam6 * xs))
    }

    /// The references placed in `cell` (kept by `parse_with`'s cells), ascending.
    pub fn refs_in(&self, cell: FormId) -> Vec<RefId> {
        self.ref_pos.keys().copied().filter(|r| self.ref_cell.get(r) == Some(&cell)).collect()
    }

    /// (mq-run round 369) The patrol side file's lines (tools/re/world_export.py --pi-only: `PIK 1`, `PI <ref> <seconds>`, the linked
    /// `R` lines) added to a world index made from a catalogue that predates them. Only links and idle times are taken from it: an
    /// `R` line here never places or re-bases a reference. Returns (idle times, links) read.
    pub fn add_patrol_idle(&mut self, text: &str) -> (usize, usize) {
        let hex = |s: &str| u32::from_str_radix(s, 16).ok();
        let (mut idle, mut links) = (0, 0);
        for line in text.lines() {
            let mut t = line.split_whitespace();
            match t.next() {
                Some("PIK") => self.patrol_idle_known = true,
                Some("PI") => {
                    if let (Some(r), Some(v)) = (t.next().and_then(hex), t.next().and_then(|v| v.parse::<f32>().ok())) {
                        self.patrol_idle.insert(r, v);
                        idle += 1;
                    }
                }
                Some("R") => {
                    let Some(r) = t.next().and_then(hex) else { continue };
                    if let Some(l) = t.filter_map(|v| v.split_once(':')).find(|(k, _)| hex(k) == Some(0)).and_then(|(_, l)| hex(l)) {
                        self.ref_link.insert(r, l);
                        links += 1;
                    }
                }
                _ => {}
            }
        }
        (idle, links)
    }

    /// (r722) The `FM <furniture> <MNAM>` lines of another file (furn_mnam.txt beside the activate-parents file: tools/re/world_export.py
    /// --fm-only writes it, the gym extracts it per build; the server's interiors read it with SK_FURN_MNAM=1): what a catalogue made
    /// before them lacks (the shared world.txt of 2026-11-04 has none, so every furniture had zero enabled markers). Into `furn_mnam`, a
    /// line of world.txt's own winning; any other line is ignored. Returns how many were read.
    /// (r1007) And its `FKV` / `FK <furniture> <keyword>` lines (the interaction keywords) into `users`.
    pub fn add_furn_mnam(&mut self, text: &str) -> usize {
        let hex = |s: &str| u32::from_str_radix(s, 16).ok();
        let mut n = 0;
        let users = std::sync::Arc::make_mut(&mut self.users);
        for line in text.lines() {
            let mut t = line.split_whitespace();
            match t.next() {
                Some("FM") => {}
                Some("FKV") => {
                    users.known = true;
                    continue;
                }
                Some("FK") => {
                    if let (Some(f), Some(k)) = (t.next().and_then(hex), t.next().and_then(hex)) {
                        users.keywords.insert(f, k);
                    }
                    continue;
                }
                _ => continue,
            }
            if let (Some(f), Some(m)) = (t.next().and_then(hex), t.next().and_then(|v| v.parse::<u32>().ok())) {
                self.furn_mnam.entry(f).or_insert(m);
                n += 1;
            }
        }
        n
    }

    /// The NPCs placed in `cell` (ACHR: a reference whose base is an NPC_): (reference, base), ascending.
    pub fn npcs_in(&self, cell: FormId) -> Vec<(RefId, FormId)> {
        self.refs_in(cell).into_iter().filter_map(|r| self.ref_base.get(&r).filter(|b| self.base_kind.get(b) == Some(&BaseKind::Npc)).map(|b| (r, *b))).collect()
    }

    /// An NPC's own path request (nav::cost::Req::for_actor: its OBND, scale and race flags), when the export has them.
    pub fn actor_req(&self, base: FormId, reference: Option<RefId>) -> Option<crate::nav::cost::Req> {
        let (lo, hi, _) = *self.npc_bounds.get(&base)?;
        let (_, _, scale) = self.actor_body(base, reference)?;
        let flags = *self.race_flags.get(self.npc_race.get(&base)?)?;
        Some(crate::nav::cost::Req::for_actor(lo, hi, scale, flags))
    }

    /// A cell's placed lights (each with whether it casts shadows) and its directional light, the template's values
    /// where the cell inherits them.
    pub fn cell_lights(&self, cell: FormId) -> (Vec<(crate::ai::detection::Light, bool)>, Option<crate::ai::detection::Directional>) {
        use crate::ai::detection::{light_from_record, Directional};
        let mut lights = Vec::new();
        for (r, c) in &self.ref_cell {
            if *c != cell {
                continue;
            }
            let (Some(b), Some(p)) = (self.ref_base.get(r), self.ref_pos.get(r)) else { continue };
            let Some(l) = self.lights.get(b) else { continue };
            let xlig = self.ref_xlig.get(r).map(|d| (*d, false));
            lights.push((light_from_record(l, self.ref_xrds.get(r).copied().unwrap_or(0.0), xlig, *p), l.flags & LIGHT_SHADOW != 0));
        }
        let dir = self.cell_lighting.get(&cell).map(|&(amb, dif, fade, tmpl, inherit)| {
            let t = self.templates.get(&tmpl).copied();
            let pick = |own: [u8; 3], tv: Option<[u8; 3]>, bit: u32| if inherit & bit != 0 { tv.unwrap_or(own) } else { own };
            let amb = pick(amb, t.map(|x| x.0), INHERIT_AMBIENT);
            let dif = pick(dif, t.map(|x| x.1), INHERIT_DIRECTIONAL);
            let fade = if inherit & INHERIT_DIRECTIONAL_FADE != 0 { t.map_or(fade, |x| x.2) } else { fade };
            let k = 1.0 / 255.0;
            Directional { ambient: [amb[0] as f32 * k, amb[1] as f32 * k, amb[2] as f32 * k], diffuse: [dif[0] as f32 * k, dif[1] as f32 * k, dif[2] as f32 * k], dimmer: fade }
        });
        (lights, dir)
    }

    /// Is `loc` the location of `cell` or one of its parents (the engine walks the parent chain)?
    pub fn cell_in_location(&self, cell: FormId, loc: FormId) -> bool {
        let mut l = self.cell_location.get(&cell).copied().unwrap_or(0);
        let mut n = 0;
        while l != 0 && n < 64 {
            if l == loc {
                return true;
            }
            l = self.location_parent.get(&l).copied().unwrap_or(0);
            n += 1;
        }
        false
    }
}

/// (round 522) The pseudo-variable under which the story hands GetOpenState (157) of a reference to the package conditions, in
/// `WorldData::vm_vars` beside the script variables (simhost `vm_var_wants` asks for it, `Story::vm_vars` answers it from the model's
/// one open state, sk-papyrus `Model::open_state_known`): 1 open, 2 opening, 3 closed, 4 closing; absent: not known.
pub const OPEN_STATE_VAR: &str = "::getopenstate";

/// (round 526) The pseudo-variable under which the story hands an actor's rank in a faction to the package conditions (GetInFaction 71,
/// GetFactionRank 73), in `WorldData::vm_vars` keyed (actor, `faction_rank_var(faction)`): simhost `vm_var_wants` asks for it,
/// `Story::vm_vars` answers it from the story model (sk-papyrus `Model::faction_rank_known`: the base record's factions with their ranks,
/// world.txt NF, and its VM's AddToFaction / RemoveFromFaction / SetFactionRank): the rank, -1 not a member; absent: not known.
pub const FACTION_RANK_VAR: &str = "::getfactionrank:";

/// (round 526) `FACTION_RANK_VAR` for faction `f`.
pub fn faction_rank_var(f: FormId) -> String {
    format!("{FACTION_RANK_VAR}{f:08x}")
}

/// (r588) The pseudo-variable under which the story hands an actor's current actor value to the package conditions (GetActorValue 14),
/// in `WorldData::vm_vars` keyed (actor, `actor_value_var(av)`): simhost `vm_var_wants` asks for it, `Story::vm_vars` answers it from
/// the story model (sk-papyrus `Model::actor_value_known`: only the values the server holds honestly); absent: not known.
pub const ACTOR_VALUE_VAR: &str = "::getactorvalue:";

/// (r611) The pseudo-variable under which the story hands a global's value to the package conditions (GetGlobalValue 74, and an item
/// whose comparison value is a global: CTDA flag 0x04), in `WorldData::vm_vars` keyed (the GLOB, `GLOBAL_VAR`): simhost `vm_var_wants`
/// asks for it, `Story::vm_vars` answers it from the story model (sk-papyrus `Model::global_known`); absent: not known.
pub const GLOBAL_VAR: &str = "::getglobalvalue";

/// (r588) `ACTOR_VALUE_VAR` for actor value index `av` (the condition's parameter: the exe's actor value index).
pub fn actor_value_var(av: u32) -> String {
    format!("{ACTOR_VALUE_VAR}{av}")
}

/// (r716) The pseudo-variable under which the story hands how many of an item a reference carries to the package conditions
/// (GetItemCount 47), in `WorldData::vm_vars` keyed (the reference, `item_count_var(item)`): simhost `vm_var_wants` asks for it for the
/// player (run on reference 0x14), `Story::vm_vars` answers it from the server's record of the party's quest items (a quest alias's
/// Create Reference base: every member carries it, the server decides each give and take); absent: not known (a named miss).
pub const ITEM_COUNT_VAR: &str = "::getitemcount:";

/// (r716) `ITEM_COUNT_VAR` for item `f`.
pub fn item_count_var(f: FormId) -> String {
    format!("{ITEM_COUNT_VAR}{f:08x}")
}

/// (r611) `SK_COND_INTERIOR` (default on; 0: off): IsInInterior from the cell's record (`CondWorld::in_interior`).
pub fn cond_interior_on() -> bool {
    switch(&COND_INTERIOR, "SK_COND_INTERIOR")
}
static COND_INTERIOR: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `cond_interior_on` (None: the environment's).
pub fn set_cond_interior(v: Option<bool>) {
    COND_INTERIOR.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}
fn switch(a: &std::sync::atomic::AtomicU8, var: &str) -> bool {
    match a.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var(var).map_or(true, |v| v != "0"),
    }
}

/// (bosgame act1-sims, 12-26) `SK_COND_WORLDSPACE`, default off; 1: on. Off, as before: GetInWorldspace is a named miss ("worldspaces")
/// for every subject, so a package list with one such condition cannot be decided and its actor is refused by every region. OFF BY
/// DEFAULT because of what the sims showed with it on (fb2e86e68, 4 of 4 runs of section-03-mq103-180-182): both of Dragonsreach's
/// regions now take the porch guards, and WhiterunDragonsreachPorchPatrol 00108297's walk sends each of them through the front door
/// from either side (`interiors: 00037057: through load door 00016707 from 000165A3 to 0001A26F`, `stream: npcs: 00037057: walks on
/// through a load door to 000165A3`), in and out up to 11 times a run: the party in the hall would see a guard come and go at the door.
/// Off, he is refused inside and has no body. Turn it on by default once that walk is right. On:
/// `CondWorld::worldspace` reads the subject's cell (the region's, the story's, else the export's) and that cell's record: an exterior
/// cell's WRLD (`cell_world`), none for an interior (its `C` line's interior flag: such a cell has no worldspace, so the function is
/// false there, as conditions.rs 310 already reads a worldspace of 0). The function's rule is docs/re/AI.md's (310, 0x1402E89B0: "the
/// worldspace is the WRLD, or is in the FLST"); a cell with no `C` line is still the named miss. Origin: section-03-mq103-180-182's sim
/// on 5cc038b3d (build 468): Dragonsreach's porch guards 00037057 and 00078783 walk in through load door 0001A704 and "000165A3's
/// region did not take him at the door: the conditions read what the server doesn't know: GetInWorldspace: worldspaces", once a second
/// to the run's end (WhiterunDragonsreachPorchUseBow8x4 00108D88 in their list asks GetInWorldspace(00046033, the Great Porch) == 1).
/// 36 package conditions in the catalogue read the function.
pub fn cond_worldspace_on() -> bool {
    match COND_WORLDSPACE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_COND_WORLDSPACE").is_ok_and(|v| v == "1"),
    }
}
static COND_WORLDSPACE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `cond_worldspace_on` (None: the environment's).
pub fn set_cond_worldspace(v: Option<bool>) {
    COND_WORLDSPACE.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r611) `SK_COND_LINKED_REF` (default on; 0: off): HasLinkedRef from the export's links (`CondWorld::linked_ref`).
pub fn cond_linked_ref_on() -> bool {
    switch(&COND_LINKED_REF, "SK_COND_LINKED_REF")
}
static COND_LINKED_REF: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `cond_linked_ref_on` (None: the environment's).
pub fn set_cond_linked_ref(v: Option<bool>) {
    COND_LINKED_REF.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// The condition engine's view: the world facts, the server's quest stages, the game hour, where the actors are.
pub struct CondWorld<'a> {
    pub data: &'a WorldData,
    /// quest -> its current stage (the server's ledger); a quest not in it has not started (stage 0)
    pub stages: &'a BTreeMap<FormId, u16>,
    pub hour: f32,
    /// the weekday, when the server knows the date
    pub day_of_week: Option<i32>,
    /// rain and snow, when the server knows the weather
    pub raining: Option<bool>,
    pub snowing: Option<bool>,
    /// actor -> the cell it is in now (the sim's region), overriding the export's placement
    pub cells: &'a BTreeMap<RefId, FormId>,
    /// what was asked that the server has no data for, by the condition function that asked (round 264)
    pub missing: RefCell<Missing>,
    /// (r618) the story's facts for this ask (script variables, globals, actor values, stages done), over `data`'s own (`vm_vars`,
    /// `stages_done`): the schedule's shared WorldData has none of its own (schedule.rs `spot_with`)
    pub facts: Option<&'a StoryFacts>,
}

/// (r851) The condition functions the story's model answers for the region sim and the schedule: `CondWorld` has no data for them, or had
/// it approximately (GetQuestRunning by the stage, GetDisabled by the export's start state). The value is the engine's function run
/// over the server's story (sk-papyrus `Model::story_condition`), in `vm_vars` keyed (subject, `fn_var`).
pub const STORY_FUNCTIONS: &[u16] = &[
    1, 5, 6, 14, 32, 35, 45, 46, 47, 49, 50, 56, 62, 69, 70, 75, 79, 80, 84, 101, 125, 130, 131, 145, 149, 159, 161, 162, 182, 203, 214, 248, 249, 255, 263, 264, 266, 277, 278, 286, 289,
    310, 327, 339, 353, 360, 372, 403, 426, 430, 448, 453, 543, 550, 555, 560, 562, 565, 566, 580, 594, 606, 625, 633, 639, 640, 656, 675, 682, 698, 700, 722,
];
/// ... and these on the player alone: the player is the party, any member holds (r176 / r669, `party_cells` / `party_places`). An NPC's
/// are read here, where the region has it. (r859) GetInCell (67) too: TG00BrynjolfForceGreetBee 000352FD reads `GetInCell(00016BDF) == 1` on
/// the player (the Bee and Barb); the region knows no player's cell, so Brynjolf 00020545 had no server driver on leg 08 (a named miss).
pub const STORY_PLAYER_FUNCTIONS: &[u16] = &[67, 71, 73, 300, 359];
/// ... and these on a linked or a package's reference (run on 4 or 6), which the region's data may not hold: the story knows every placed
/// reference. Asked only for those, and read only where the region has no base of its own for the reference.
pub const STORY_REFERENCE_FUNCTIONS: &[u16] = &[72];

/// (r989, 12-23) `SK_PACKAGE_ALIAS_CONDS` (default on; `0`: off): a package condition run on a quest alias (run-on 5) is asked about the
/// reference the package's quest holds there. Before, its subject was nobody and the item false: WERoad02's noble and guard ("while
/// the other lives": GetDead on aliases 41 and 16) never had their Follow and Escort, and stood on the road.
pub fn package_alias_conds_on() -> bool {
    match PACKAGE_ALIAS_CONDS.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_PACKAGE_ALIAS_CONDS").map_or(true, |v| v.trim() != "0"), // (r989, 12-23)
    }
}
static PACKAGE_ALIAS_CONDS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r989, tests) force `package_alias_conds_on` (None: the environment's).
pub fn set_package_alias_conds(v: Option<bool>) {
    PACKAGE_ALIAS_CONDS.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}
/// The `vm_vars` name of a function's answer.
pub const FN_VAR: &str = "fn:";
/// (the functions of a quest alias read the package's quest, so their answers are per package)
pub fn fn_var(func: u16, p1: u64, p2: u64, package: FormId) -> String {
    let pkg = if matches!(func, 360 | 566) { package } else { 0 };
    format!("{FN_VAR}{func}:{p1:X}:{p2:X}:{pkg:X}")
}
/// `SK_STORY_CONDITIONS` (default on; 0: off): the story answers `STORY_FUNCTIONS`.
/// (r861, `SK_PACKAGE_ALIAS_INPUTS`, default on; 0: off) a package input whose target is the package quest's alias (PTDA type 4) is,
/// for the conditions, the reference the server's story has in that alias (`WorldData::package_value`). Before, a condition on such an
/// input was a named miss ("package inputs in conditions"): WEDL03GroupMovementWindhelm 000B8145's node 8 (GetIsReference on its
/// Actor1, `tgt=4,28`) kept WEDL03's created actors FD000100-102 game-run on leg 06.
/// (r861, `SK_PACKAGE_DATA_PARAMS`, default on; 0: off) a condition flagged "use package data" (0x08) reads from the package only the
/// parameters its function has (conditions.rs `item_true`'s resolve).
pub fn package_data_params_on() -> bool {
    switch(&PACKAGE_DATA_PARAMS, "SK_PACKAGE_DATA_PARAMS")
}
static PACKAGE_DATA_PARAMS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `package_data_params_on` (None: the environment's).
pub fn set_package_data_params(v: Option<bool>) {
    PACKAGE_DATA_PARAMS.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}
/// (r875, 12-20) `SK_FACTS_QUEST_COMPLETED` (default on; 0: off): GetQuestCompleted (543) reads the story's completed quests
/// (`StoryFacts::completed`). Before, it was always a named miss: build 456e's canary (batch-1220-1726 stall-mq104-70-kill) kept Faendal
/// 0001348C standing in Riverwood ("the conditions read what the server doesn't know: GetQuestCompleted: quest completion").
pub fn facts_quest_completed_on() -> bool {
    switch(&FACTS_QUEST_COMPLETED, "SK_FACTS_QUEST_COMPLETED")
}
static FACTS_QUEST_COMPLETED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r900, 12-21) `SK_REGION_QUEST_COMPLETED` (default on; 0: off): a region's own package decisions (no per-ask `StoryFacts`) read the
/// story's completed quests handed to its world data (`WorldData::quests_completed`). Before, r875's facts reached only the schedule's and
/// the replays' asks: every streamed exterior region judged GetQuestCompleted a named miss, and build 457's delivery-chest-elsewhere
/// kept Faendal 0001348C standing in Riverwood all scene ("the region: the conditions read what the server doesn't know:
/// GetQuestCompleted: quest completion").
pub fn region_quest_completed_on() -> bool {
    switch(&REGION_QUEST_COMPLETED, "SK_REGION_QUEST_COMPLETED")
}
static REGION_QUEST_COMPLETED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `region_quest_completed_on` (None: the environment's).
pub fn set_region_quest_completed(v: Option<bool>) {
    REGION_QUEST_COMPLETED.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}
/// (r861, 12-19) `SK_CREATED_NO_LINK` (default on; 0: off): a story-created actor has no linked reference.
pub fn created_no_link_on() -> bool {
    switch(&CREATED_NO_LINK, "SK_CREATED_NO_LINK")
}
static CREATED_NO_LINK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `created_no_link_on` (None: the environment's).
pub fn set_created_no_link(v: Option<bool>) {
    CREATED_NO_LINK.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}
/// (r861, 12-19) `SK_PACKAGE_ALIAS_INPUTS`: see the block above `package_data_params_on`.
pub fn package_alias_inputs_on() -> bool {
    switch(&PACKAGE_ALIAS_INPUTS, "SK_PACKAGE_ALIAS_INPUTS")
}
static PACKAGE_ALIAS_INPUTS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `package_alias_inputs_on` (None: the environment's).
pub fn set_package_alias_inputs(v: Option<bool>) {
    PACKAGE_ALIAS_INPUTS.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}
/// (r851, 12-18) `SK_STORY_CONDITIONS` (default on; 0: off): the story answers `STORY_FUNCTIONS`.
pub fn story_conditions_on() -> bool {
    switch(&STORY_CONDITIONS, "SK_STORY_CONDITIONS")
}
static STORY_CONDITIONS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `story_conditions_on` (None: the environment's).
pub fn set_story_conditions(v: Option<bool>) {
    STORY_CONDITIONS.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// (r618) The story's facts a condition list reads, handed to one ask (`CondWorld::facts`): the story's answers for the conditions'
/// wants (`Story::vm_vars`, keyed as `WorldData::vm_vars`) and every quest's done stages (`Story::stages_done`).
#[derive(Default, Debug, Clone, PartialEq)]
pub struct StoryFacts {
    pub vm_vars: BTreeMap<(FormId, String), f32>,
    pub stages_done: BTreeMap<FormId, BTreeSet<u16>>,
    /// (r621) the actors a player has talked to (the campaign's dialogue state, `dialogue::State::talked`): GetTalkedToPC. None: not
    /// handed (the condition reads what the server doesn't know, as before)
    pub talked: Option<BTreeSet<FormId>>,
    /// (r875, `SK_FACTS_QUEST_COMPLETED`) the quests the story has completed (GetQuestCompleted 543). None: not handed (a named miss,
    /// as before)
    pub completed: Option<BTreeSet<FormId>>,
}

/// (mq-run round 264) What a condition list read that the server lacks: (the condition function that read it, what it lacked).
#[derive(Default, Debug)]
pub struct Missing {
    /// the function `item_eval` is judging now (CondEnv `note_function`; 0: none named)
    pub func: u16,
    pub set: BTreeSet<(u16, &'static str)>,
}

impl WorldData {
    /// (r851) `actor`'s linked reference by `keyword` (0: the default one) from its record's XLKRs; 0: it has none. None: its record was
    /// not read.
    /// (r861, `SK_CREATED_NO_LINK`) `r` is a reference the story created at run time: it has no linked reference, by any keyword. The
    /// engine's new reference (PlaceAtMe, an alias's Create Reference) carries no `ExtraLinkedRef` and vanilla Papyrus cannot add one;
    /// before, HasLinkedRef on MQ201's escape guards FD00009D / 9E (DefaultMasterPackageTemplate 0003EAB8 node 3) was a named miss.
    pub fn created_unlinked(&self, r: RefId) -> bool {
        self.created.contains(&r) && !self.ref_cell.contains_key(&r) && created_no_link_on()
    }

    /// (r851, r861) A package input's value the conditions read: its own data (`package_refs`), else (`SK_PACKAGE_ALIAS_INPUTS`) a target
    /// naming the package quest's alias, as the reference the story's alias holds (`package_aliases` and `alias_fills`). None: unknown.
    pub fn package_value(&self, p: FormId, id: u8) -> Option<PackageValue> {
        if let Some(&v) = self.package_refs.get(&(p, id)) {
            return Some(v);
        }
        let a = self.package_aliases.get(&(p, id)).filter(|_| package_alias_inputs_on())?;
        self.alias_fills.get(&(p, *a)).map(|&r| PackageValue::Ref(r))
    }
    pub fn linked_by(&self, actor: RefId, keyword: FormId) -> Option<RefId> {
        if self.created_unlinked(actor) {
            return Some(0);
        }
        self.ref_cell.contains_key(&actor).then(|| if keyword == 0 { self.ref_link.get(&actor) } else { self.ref_link_kw.get(&(actor, keyword)) }.copied().unwrap_or(0))
    }
}

impl CondWorld<'_> {
    /// The story's script variables: this ask's facts, else the world's (a region's, `set_vm_vars`)
    fn vm_vars(&self) -> Option<&BTreeMap<(FormId, String), f32>> {
        self.facts.map(|f| &f.vm_vars).or(self.data.vm_vars.as_ref())
    }
    fn stages_done(&self) -> Option<&BTreeMap<FormId, BTreeSet<u16>>> {
        self.facts.map(|f| &f.stages_done).or(self.data.stages_done.as_ref())
    }
    fn miss<T>(&self, what: &'static str, v: T) -> T {
        let mut m = self.missing.borrow_mut();
        let f = m.func;
        m.set.insert((f, what));
        v
    }
    /// A reference's cell: the region's own (`cells`), the story's (`cells_now`), else where the export placed it.
    fn cell_of(&self, r: RefId) -> Option<FormId> {
        self.cells.get(&r).or_else(|| self.data.cells_now.as_ref().and_then(|c| c.get(&r))).or_else(|| self.data.ref_cell.get(&r)).copied()
    }
    /// What was read that the server lacks, each as `<condition function>: <what>` (round 264: the function named, for the census).
    /// (r849) Forget what was missing so far (each item of a list judged on its own).
    pub fn forget_missing(&self) {
        self.missing.borrow_mut().set.clear();
    }

    pub fn missing(&self) -> Vec<String> {
        self.missing.borrow().set.iter().map(|&(f, w)| format!("{}: {w}", crate::ai::conditions::function_name(f).unwrap_or("?"))).collect()
    }
}

impl CondEnv for CondWorld<'_> {
    /// (r851) the story's answer for this function (`STORY_FUNCTIONS`); none: run here, where what is lacking is a named miss
    fn answer(&self, func: u16, s: RefId, p1: u64, p2: u64, sol: &crate::ai::conditions::Solution) -> Option<f64> {
        let reference = STORY_REFERENCE_FUNCTIONS.contains(&func) && !self.data.ref_base.contains_key(&s);
        if !(STORY_FUNCTIONS.contains(&func) || reference || s == 0x14 && STORY_PLAYER_FUNCTIONS.contains(&func)) || !story_conditions_on() {
            return None;
        }
        self.vm_vars()?.get(&(s, fn_var(func, p1, p2, sol.package))).map(|&v| v as f64)
    }
    /// (round 522) GetOpenState (157): the story's answer (`OPEN_STATE_VAR` in `vm_vars`); none: a named miss (refused)
    fn open_state(&self, r: RefId) -> Option<u8> {
        match self.vm_vars().and_then(|v| v.get(&(r, OPEN_STATE_VAR.to_string()))) {
            Some(&v) => Some(v as u8),
            None => self.miss("GetOpenState: a reference with no placed state (the story's open state)", None),
        }
    }
    fn note_function(&self, func: u16) {
        self.missing.borrow_mut().func = func;
    }
    /// (r855) GetDestroyed (203) the story did not answer (`STORY_FUNCTIONS`: no story here, or the story has no such reference): a
    /// named miss, never a constant
    fn is_destroyed(&self, _r: RefId) -> Option<bool> {
        Some(self.miss("a reference's destroyed state (the story's answer)", false))
    }
    fn party_cells(&self) -> Vec<FormId> {
        self.data.party_cells.clone().unwrap_or_default()
    }
    /// (mq-run round 224) IsPlayerMovingIntoNewSpace (358): no player is between spaces in the server's world (each stands in the
    /// space its game reports; a game mid-load sends nothing), so 0 (`SK_PLAYER_SPACE_KNOWN=0`: not known, as before). Leg 13's
    /// MQ302CouncilForceGreet1Arngeir 00086CC7 reads it: unserved, no alias package of his was ever walked.
    fn player_moving_into_new_space(&self) -> Option<bool> {
        std::env::var("SK_PLAYER_SPACE_KNOWN").map_or(true, |v| v != "0").then_some(false)
    }
    fn form_type(&self, f: FormId) -> Option<u8> {
        if f == 0x14 && story_conditions_on() {
            return Some(crate::ai::conditions::ftype::ACHR); // the player's reference, in no plugin's T lines
        }
        match self.data.types.get(&f) {
            Some(t) => Some(*t),
            None if f == 0 => None,
            None => self.miss("a form's record type (world.txt T line)", None),
        }
    }
    fn base_object(&self, r: RefId) -> FormId {
        self.data.ref_base.get(&r).copied().unwrap_or_else(|| self.miss("a reference's base object", 0))
    }
    fn quest_stage(&self, q: FormId) -> u16 {
        self.stages.get(&q).copied().unwrap_or(0)
    }
    fn quest_stage_done(&self, q: FormId, s: u16) -> bool {
        match self.stages_done() {
            Some(d) => d.get(&q).is_some_and(|v| v.contains(&s)),
            None => self.miss("stages done (the ledger keeps only the current stage)", false),
        }
    }
    fn quest_running(&self, q: FormId) -> bool {
        self.stages.get(&q).is_some_and(|s| *s > 0)
    }
    fn quest_completed(&self, q: FormId) -> bool {
        // (r875, SK_FACTS_QUEST_COMPLETED) the story's answer when it was handed
        let handed = self.facts.and_then(|f| f.completed.as_ref()).filter(|_| facts_quest_completed_on());
        // (r900, SK_REGION_QUEST_COMPLETED) else the region's own copy (its world data's, handed by `set_completed`)
        match handed.or_else(|| self.data.quests_completed.as_ref().filter(|_| region_quest_completed_on())) {
            Some(c) => c.contains(&q),
            None => self.miss("quest completion", false),
        }
    }
    /// (r611) A global's value (GetGlobalValue 74, a global comparison value): the story's answer (`GLOBAL_VAR` in `vm_vars`); none: a
    /// named miss (refused)
    fn global(&self, g: FormId) -> Option<f32> {
        match self.vm_vars().and_then(|v| v.get(&(g, GLOBAL_VAR.to_string()))) {
            Some(&x) => Some(x),
            None => self.miss("a global's value", None),
        }
    }
    /// (round 526) GetInFaction (71): the story's rank (`faction_rank_var` in `vm_vars`) >= 0; none: a named miss (refused)
    fn in_faction(&self, a: RefId, f: FormId) -> bool {
        match self.vm_vars().and_then(|v| v.get(&(a, faction_rank_var(f)))) {
            Some(&r) => r >= 0.0,
            None => self.miss("faction membership", false),
        }
    }
    /// (round 526) GetFactionRank (73): the story's rank (`faction_rank_var` in `vm_vars`), -1 not a member; none: a named miss
    fn faction_rank(&self, a: RefId, f: FormId) -> i32 {
        match self.vm_vars().and_then(|v| v.get(&(a, faction_rank_var(f)))) {
            Some(&r) => r as i32,
            None => self.miss("faction rank", -1),
        }
    }
    fn distance(&self, _: RefId, _: RefId) -> f32 {
        self.miss("distances between references", f32::MAX)
    }
    fn distance_sq(&self, _: RefId, _: RefId) -> f32 {
        self.miss("distances between references", f32::MAX)
    }
    fn is_dead(&self, _: RefId) -> bool {
        self.miss("death state", false)
    }
    fn sit_state(&self, _: RefId) -> u8 {
        self.miss("sit states", 0)
    }
    fn is_disabled(&self, r: RefId) -> bool {
        // the export's initial state (nothing on the server enables or disables references yet); a reference the
        // export doesn't have is unknown, not "enabled"
        if !self.data.disabled_known || (!self.data.ref_cell.contains_key(&r) && !self.data.disabled.contains(&r)) {
            return self.miss("a reference's enabled state (world.txt)", false);
        }
        self.data.disabled.contains(&r)
    }
    /// (r611, `SK_COND_LINKED_REF`, default on; 0: off) HasLinkedRef (362) / a linked-reference run-on: the reference's default-keyword
    /// link (XLKR) as the export has it. Known only for a reference whose `R` line was read (`ref_cell`: its links were read with it);
    /// Skyrim's Papyrus has no SetLinkedRef, so the record's link is the link. Another reference (a runtime one): a named miss.
    fn linked_ref(&self, r: RefId) -> RefId {
        if self.data.created_unlinked(r) {
            return 0;
        }
        if cond_linked_ref_on() && self.data.ref_cell.contains_key(&r) {
            return self.data.ref_link.get(&r).copied().unwrap_or(0);
        }
        self.miss("linked references", 0)
    }
    fn in_location(&self, location: FormId, r: RefId) -> bool {
        match self.cell_of(r) {
            Some(c) => self.data.cell_in_location(c, location),
            None => self.miss("a reference's cell", false),
        }
    }
    fn race(&self, r: RefId) -> FormId {
        if self.data.types.get(&r).is_some_and(|t| *t != crate::ai::conditions::ftype::ACHR) {
            return 0; // (r849) a marker has none
        }
        self.miss("races", 0)
    }
    fn cell(&self, r: RefId) -> FormId {
        self.cell_of(r).unwrap_or_else(|| self.miss("a reference's cell", 0))
    }
    /// (r611, `SK_COND_INTERIOR`, default on; 0: off) IsInInterior (300, 0x1402ED030: the parent cell is an interior): the subject's
    /// cell (`cell_of`: the region's, the story's, else the export's) and that cell's DATA flag (`cell_interior`). Either unknown: a
    /// named miss.
    fn in_interior(&self, r: RefId) -> bool {
        if cond_interior_on() {
            if let Some(i) = self.cell_of(r).and_then(|c| self.data.cell_interior.get(&c)) {
                return *i;
            }
        }
        self.miss("interior flags", false)
    }
    /// (bosgame act1-sims, `SK_COND_WORLDSPACE`, default off; 1: on) GetInWorldspace (310, 0x1402E89B0)'s worldspace of the subject: its
    /// cell's (`cell_of`), from the cell's record: none (0) in an interior, the WRLD of an exterior cell. The cell or its record unknown:
    /// a named miss, never "no worldspace".
    fn worldspace(&self, r: RefId) -> FormId {
        if cond_worldspace_on() {
            if let Some(c) = self.cell_of(r) {
                if self.data.cell_interior.get(&c) == Some(&true) {
                    return 0;
                }
                if let Some(&w) = self.data.cell_world.get(&c).filter(|&&w| w != 0) {
                    return w;
                }
                // an exterior region's own worldspace, handed for one with no placed cell there (one who came through a load door)
                if self.data.worlds.contains(&c) {
                    return c;
                }
            }
        }
        self.miss("worldspaces", 0)
    }
    fn list_contains(&self, _: FormId, _: FormId) -> bool {
        self.miss("form lists", false)
    }
    /// (r588) GetActorValue (14): the story's value (`actor_value_var` in `vm_vars`); none: a named miss (refused)
    fn actor_value(&self, r: RefId, av: u32) -> f32 {
        match self.vm_vars().and_then(|v| v.get(&(r, actor_value_var(av)))) {
            Some(&v) => v,
            None => self.miss("actor values", 0.0),
        }
    }
    fn game_hour(&self) -> f32 {
        self.hour
    }
    fn day_of_week(&self) -> i32 {
        self.day_of_week.unwrap_or_else(|| self.miss("the weekday (--world-clock)", 0))
    }
    fn raining(&self) -> bool {
        self.raining.unwrap_or_else(|| self.miss("the weather (rain)", false))
    }
    fn snowing(&self) -> bool {
        self.snowing.unwrap_or_else(|| self.miss("the weather (snow)", false))
    }
    fn combat_target(&self, _: RefId) -> RefId {
        0 // nobody fights in the server's sim yet: no target is the true answer there
    }
    fn alias_ref(&self, _: FormId, _: u32) -> RefId {
        self.miss("quest aliases", 0)
    }
    fn package_alias_ref(&self, package: FormId, alias: i32, func: u16) -> Option<RefId> {
        let known = STORY_FUNCTIONS.contains(&func) || STORY_REFERENCE_FUNCTIONS.contains(&func);
        if !known || !story_conditions_on() || !package_alias_conds_on() {
            return None;
        }
        self.data.alias_fills.get(&(package, alias)).copied()
    }
    /// (r851) the running actor's linked reference, else the package's own data
    fn package_input_of(&self, p: FormId, id: u8, actor: RefId) -> Option<PackageValue> {
        match self.data.package_links.get(&(p, id)).map(|&kw| self.data.linked_by(actor, kw)) {
            Some(Some(r)) if story_conditions_on() => Some(PackageValue::Ref(r)),
            Some(_) => self.miss("linked references", None),
            None => match self.package_input(p, id) {
                Some(PackageValue::Actor) => Some(PackageValue::Ref(actor)),
                v => v,
            },
        }
    }
    fn linked_ref_by(&self, r: RefId, keyword: FormId) -> RefId {
        if keyword == 0 || !cond_linked_ref_on() {
            return self.linked_ref(r);
        }
        self.data.linked_by(r, keyword).unwrap_or_else(|| self.miss("linked references", 0))
    }
    /// (r851) the package's own data (`WorldData::package_refs`: a target that is one reference, a number); any other: a named miss
    fn package_input(&self, p: FormId, id: u8) -> Option<PackageValue> {
        match self.data.package_value(p, id) {
            Some(v) if story_conditions_on() => Some(v),
            // (r861) an input naming the package quest's alias whose fill the region was not handed: said apart
            None if self.data.package_aliases.contains_key(&(p, id)) => self.miss("a package input's quest alias (no fill handed)", None),
            _ => self.miss("package inputs in conditions", None),
        }
    }
    fn within_package_location(&self, _: FormId, _: u8, _: RefId) -> bool {
        self.miss("package locations in conditions", false)
    }
    fn vm_variable(&self, form: FormId, name: &str) -> Option<f32> {
        // the variables the region's package conditions name, as the story's VM has them (simhost `set_vm_vars`); any other: unknown
        match self.vm_vars().and_then(|v| v.get(&(form, name.to_lowercase()))) {
            Some(&x) => Some(x),
            None => self.miss("script variables", None),
        }
    }
    fn has_keyword(&self, _: RefId, _: FormId) -> bool {
        self.miss("keywords", false)
    }
    fn in_combat(&self, _: RefId) -> bool {
        false // (as combat_target)
    }
    fn ignoring_combat(&self, _: RefId) -> bool {
        false
    }
    fn scene_playing(&self, _: FormId) -> bool {
        self.miss("scenes", false)
    }
    fn player(&self) -> RefId {
        0x14 // the PlayerCharacter reference's form id in every game
    }
    /// (r716) a reference the story handed an item count for (`ITEM_COUNT_VAR`: the player, for the party's quest items) has an
    /// inventory; any other: a named miss
    fn has_inventory(&self, r: RefId) -> bool {
        if self.vm_vars().is_some_and(|v| v.range((r, ITEM_COUNT_VAR.to_string())..).next().is_some_and(|((f, n), _)| *f == r && n.starts_with(ITEM_COUNT_VAR))) {
            return true;
        }
        self.miss("inventories", false)
    }
    /// (r716) GetItemCount (47): the story's count (`ITEM_COUNT_VAR`); none: a named miss (refused)
    fn item_count(&self, r: RefId, f: FormId) -> i16 {
        match self.vm_vars().and_then(|v| v.get(&(r, item_count_var(f)))) {
            Some(&n) => n.clamp(i16::MIN as f32, i16::MAX as f32) as i16,
            None => self.miss("inventories", 0),
        }
    }
    fn is_bound_object(&self, f: FormId) -> bool {
        // (r716) an item the story hands counts of is a quest alias's Create Reference base: a placeable object, a bound object
        if self.vm_vars().is_some_and(|v| v.keys().any(|(_, n)| n.strip_prefix(ITEM_COUNT_VAR).and_then(|h| FormId::from_str_radix(h, 16).ok()) == Some(f))) {
            return true;
        }
        // bound objects are base forms; a reference or a non-object type isn't one, and an unknown form is missing
        match self.data.types.get(&f) {
            Some(_) => self.miss("bound-object types", false),
            None => self.miss("a form's record type (world.txt T line)", false),
        }
    }
    fn list_forms(&self, _: FormId) -> Vec<FormId> {
        self.miss("form lists", Vec::new())
    }
    fn talked_to_pc(&self, r: RefId) -> bool {
        // (r621) the story's talked-to set when this ask was handed it
        match self.facts.and_then(|f| f.talked.as_ref()) {
            Some(t) => t.contains(&r),
            None => self.miss("talked-to-player flags", false),
        }
    }
    fn sex(&self, _: RefId) -> Option<i32> {
        self.miss("actor sex", None)
    }
    fn voice_type(&self, _: RefId) -> FormId {
        self.miss("voice types", 0)
    }
    fn is_commanded(&self, _: RefId) -> bool {
        self.miss("commanded actors", false)
    }
    fn in_dialogue_with_player(&self, _: RefId) -> bool {
        self.miss("conversations (talk.rs holds them; not passed to package selection yet)", false)
    }
}

#[cfg(test)]
mod round264_tests {
    use super::*;
    use crate::ai::conditions::{item_true, Item, Solution, Text};

    fn item(func: u16, p1: u32, p2: u32, value: f32) -> Item {
        // (op 0: ==)
        Item { op_flags: 0, value_bits: value.to_bits(), func, p1, p2, run_on: 0, reference: 0, p3: 0, text: Text::default() }
    }

    fn rolls() -> crate::rng::Rolls {
        crate::rng::Rolls { seed: 1, entity: 1, stream: crate::rng::stream::AI, tick: 0, n: 0 }
    }

    #[test]
    fn round264_every_record_type_is_the_engines_form_type_and_the_old_twelve_with_it_off() {
        assert_eq!(ftype_in("PACK", true), Some(0x4F));
        assert_eq!(ftype_in("ACTI", true), Some(0x18));
        assert_eq!(ftype_in("SCEN", true), Some(0x7A));
        assert_eq!(ftype_in("VOLI", true), Some(0x89));
        for (n, c) in [("KYWD", 0x04), ("GLOB", 0x09), ("NPC_", 0x2B), ("CELL", 0x3C), ("ACHR", 0x3E), ("QUST", 0x4D), ("FLST", 0x5B), ("LCTN", 0x68)] {
            assert_eq!((ftype_in(n, true), ftype_in(n, false)), (Some(c), Some(c)), "{n}: the same code both ways");
        }
        assert_eq!(ftype_in("PACK", false), None, "off: the twelve only (round 260)");
        assert_eq!(ftype_in("GRUP", true), None);
        assert_eq!(ftype_in("XXXX", true), None);
    }

    #[test]
    fn round264_what_a_list_lacks_is_named_by_the_function_that_read_it() {
        let data = WorldData::default();
        let (stages, cells) = (BTreeMap::new(), BTreeMap::new());
        let env = CondWorld { data: &data, stages: &stages, hour: 12.0, day_of_week: None, raining: None, snowing: None, cells: &cells, missing: Default::default(), facts: None };
        let sol = Solution { subject: 0x10, ..Default::default() };
        // GetStageDone(quest 0x100, stage 10) == 1, the story's done set not handed over
        let _ = item_true(&item(59, 0x100, 10, 1.0), &sol, &env, &mut rolls());
        assert_eq!(env.missing(), vec!["GetStageDone: stages done (the ledger keeps only the current stage)".to_string()]);
        // handed over: decided, nothing missing
        let mut data = WorldData::default();
        data.stages_done = Some([(0x100, [10u16].into_iter().collect())].into_iter().collect());
        let env = CondWorld { data: &data, stages: &stages, hour: 12.0, day_of_week: None, raining: None, snowing: None, cells: &cells, missing: Default::default(), facts: None };
        assert_eq!(item_true(&item(59, 0x100, 10, 1.0), &sol, &env, &mut rolls()), Ok(true));
        assert_eq!(item_true(&item(59, 0x100, 20, 1.0), &sol, &env, &mut rolls()), Ok(false));
        assert!(env.missing().is_empty());
    }

    #[test]
    fn round264_a_references_cell_is_the_storys_before_the_exports() {
        let mut data = WorldData::default();
        data.ref_cell.insert(0x10, 0xAAA);
        let (stages, cells) = (BTreeMap::new(), BTreeMap::new());
        let env = CondWorld { data: &data, stages: &stages, hour: 12.0, day_of_week: None, raining: None, snowing: None, cells: &cells, missing: Default::default(), facts: None };
        assert_eq!(env.cell(0x10), 0xAAA, "the export's placed cell");
        assert_eq!(env.cell(0x11), 0);
        assert!(env.missing().iter().any(|m| m.ends_with(": a reference's cell")), "{:?}", env.missing());
        data.cells_now = Some([(0x10, 0xBBB), (0x11, 0xCCC)].into_iter().collect());
        let env = CondWorld { data: &data, stages: &stages, hour: 12.0, day_of_week: None, raining: None, snowing: None, cells: &cells, missing: Default::default(), facts: None };
        assert_eq!((env.cell(0x10), env.cell(0x11)), (0xBBB, 0xCCC), "the story's record of where each is now");
        assert!(env.missing().is_empty());
    }
    /// (r588) GetActorValue (14) in a package condition: the story's answer (`actor_value_var`), else refused with a named miss.
    /// MQ201GuestPartySandboxHello 000FEAA4: GetActorValue Variable01 (68) == 1 (MQ201PartyScript.OnUpdate sets it on the guests).
    #[test]
    fn r588_get_actor_value_reads_the_storys_values() {
        use crate::ai::conditions::{ftype, item_true, Item, Solution};
        let cond = |av: u32, want: f32| {
            let mut b = vec![0u8; 32];
            b[4..8].copy_from_slice(&want.to_le_bytes());
            b[8..10].copy_from_slice(&14u16.to_le_bytes());
            b[12..16].copy_from_slice(&av.to_le_bytes());
            Item::parse(&b).expect("the CTDA")
        };
        let rolls = || crate::rng::Rolls { seed: 1, entity: 1, stream: crate::rng::stream::AI, tick: 0, n: 0 };
        let (hello, quiet, unknown) = (0x198B6u32, 0x19DD1u32, 0x12345u32);
        let mut data = WorldData::default();
        data.vm_vars = Some([((hello, actor_value_var(68)), 1.0), ((quiet, actor_value_var(68)), 0.0)].into_iter().collect());
        data.types = [(hello, ftype::ACHR), (quiet, ftype::ACHR), (unknown, ftype::ACHR)].into_iter().collect();
        let (stages, cells) = (BTreeMap::new(), BTreeMap::new());
        let env = CondWorld { data: &data, stages: &stages, hour: 12.0, day_of_week: None, raining: None, snowing: None, cells: &cells, missing: Default::default(), facts: None };
        let sol = |s: u32| Solution { subject: s, target: 0, quest: 0, package: 0 };
        assert_eq!(item_true(&cond(68, 1.0), &sol(hello), &env, &mut rolls()), Ok(true), "Variable01 1: the hello package applies");
        assert_eq!(item_true(&cond(68, 1.0), &sol(quiet), &env, &mut rolls()), Ok(false), "Variable01 0: it does not");
        assert!(env.missing().is_empty(), "{:?}", env.missing());
        // a value the story does not hand (another actor value, or an actor it has no answer for): never a guess, a named miss
        let _ = item_true(&cond(24, 50.0), &sol(hello), &env, &mut rolls());
        let _ = item_true(&cond(68, 1.0), &sol(unknown), &env, &mut rolls());
        assert!(env.missing().iter().any(|m| m.starts_with("GetActorValue: ") && m.contains("actor values")), "{:?}", env.missing());
        assert_eq!(env.missing.borrow().set.len(), 1, "one named miss: {:?}", env.missing());
    }
    /// (round 526) GetInFaction (71) / GetFactionRank (73) in a package condition: the story's answer (`faction_rank_var`: the base
    /// record's factions and its VM's changes), else refused with a named miss.
    #[test]
    fn round526_get_in_faction_reads_the_storys_factions() {
        use crate::ai::conditions::{item_true, Item, Solution};
        let cond = |func: u16, fac: u32, want: f32| {
            let mut b = vec![0u8; 32];
            b[4..8].copy_from_slice(&want.to_le_bytes());
            b[8..10].copy_from_slice(&func.to_le_bytes());
            b[12..16].copy_from_slice(&fac.to_le_bytes());
            Item::parse(&b).expect("the CTDA")
        };
        let rolls = || crate::rng::Rolls { seed: 1, entity: 1, stream: crate::rng::stream::AI, tick: 0, n: 0 };
        let (member, outsider, unknown, fac) = (0x1A679u32, 0x1A67Au32, 0x12345u32, 0x267EAu32);
        let mut data = WorldData::default();
        data.vm_vars = Some([((member, faction_rank_var(fac)), 2.0), ((outsider, faction_rank_var(fac)), -1.0)].into_iter().collect());
        use crate::ai::conditions::ftype;
        data.types = [(member, ftype::ACHR), (outsider, ftype::ACHR), (unknown, ftype::ACHR), (fac, ftype::FACT)].into_iter().collect();
        let (stages, cells) = (BTreeMap::new(), BTreeMap::new());
        let env = CondWorld { data: &data, stages: &stages, hour: 12.0, day_of_week: None, raining: None, snowing: None, cells: &cells, missing: Default::default(), facts: None };
        let sol = |s: u32| Solution { subject: s, target: 0, quest: 0, package: 0 };
        assert_eq!(item_true(&cond(71, fac, 1.0), &sol(member), &env, &mut rolls()), Ok(true), "a member");
        assert_eq!(item_true(&cond(73, fac, 2.0), &sol(member), &env, &mut rolls()), Ok(true), "its rank");
        assert_eq!(item_true(&cond(71, fac, 1.0), &sol(outsider), &env, &mut rolls()), Ok(false), "not a member");
        assert_eq!(item_true(&cond(73, fac, -1.0), &sol(outsider), &env, &mut rolls()), Ok(true), "a non-member's rank: -1");
        assert!(env.missing().is_empty(), "{:?}", env.missing());
        // unknown factions: never a guess; the decision is refused on the named miss (simhost's deciders refuse on any `missing()`)
        assert_ne!(item_true(&cond(71, fac, 1.0), &sol(unknown), &env, &mut rolls()), Ok(true), "unknown factions: never a member");
        assert!(env.missing().iter().any(|m| m.starts_with("GetInFaction: ") && m.contains("faction membership")), "{:?}", env.missing());
    }
    /// (round 522) GetOpenState (157) in a package condition: the story's answer (`OPEN_STATE_VAR`), else refused with a named miss.
    #[test]
    fn round522_get_open_state_reads_the_storys_open_state() {
        use crate::ai::conditions::{item_true, Item, Solution};
        let open_state_is = |r: u32, want: f32| {
            let mut b = vec![0u8; 32];
            b[4..8].copy_from_slice(&want.to_le_bytes());
            b[8..10].copy_from_slice(&157u16.to_le_bytes());
            b[20..24].copy_from_slice(&2u32.to_le_bytes());
            b[24..28].copy_from_slice(&r.to_le_bytes());
            Item::parse(&b).expect("the CTDA")
        };
        let rolls = || crate::rng::Rolls { seed: 1, entity: 1, stream: crate::rng::stream::AI, tick: 0, n: 0 };
        let sol = Solution { subject: 0x14, target: 0, quest: 0, package: 0 };
        let mut data = WorldData::default();
        data.vm_vars = Some([((0xE3A79, OPEN_STATE_VAR.to_string()), 3.0), ((0xE3A7A, OPEN_STATE_VAR.to_string()), 1.0)].into_iter().collect());
        let (stages, cells) = (BTreeMap::new(), BTreeMap::new());
        let env = CondWorld { data: &data, stages: &stages, hour: 12.0, day_of_week: None, raining: None, snowing: None, cells: &cells, missing: Default::default(), facts: None };
        assert_eq!(item_true(&open_state_is(0xE3A79, 3.0), &sol, &env, &mut rolls()), Ok(true), "shut");
        assert_eq!(item_true(&open_state_is(0xE3A7A, 3.0), &sol, &env, &mut rolls()), Ok(false), "open");
        assert!(env.missing().is_empty());
        assert!(item_true(&open_state_is(0x12345, 3.0), &sol, &env, &mut rolls()).is_err(), "no state: refused, never a guess");
        assert!(env.missing().iter().any(|m| m.starts_with("GetOpenState: ")), "{:?}", env.missing());
    }
    /// (mq-run round 369) The patrol lines: a link is kept for a reference outside the wanted cells (the interiors' index has
    /// none), `PIK` says a missing `PI` is no idle time, and the side file adds links and idle times without placing anything.
    #[test]
    fn round369_patrol_links_and_idle_times() {
        let text = "R 00000A01 0000003B 00000C01 1.0 2.0 3.0 0.0000 0.0000 0.0000 00000000:00000A02 00012345:00000A09\nR 00000A02 0000003B 00000C01 4.0 5.0 6.0 0.0000 0.0000 0.0000\n";
        let w = WorldData::parse(text, &Default::default());
        assert_eq!(w.ref_link.get(&0xA01), Some(&0xA02), "the default keyword's link, with no cell wanted");
        assert!(w.ref_link.get(&0xA02).is_none() && !w.patrol_idle_known && w.patrol_idle.is_empty());
        let w2 = WorldData::parse(&format!("{text}PIK 1\nPI 00000A02 12.500\n"), &Default::default());
        assert!(w2.patrol_idle_known);
        assert_eq!(w2.patrol_idle.get(&0xA02), Some(&12.5));
        let mut w3 = WorldData::parse("R 00000A01 0000003B 00000C01 1.0 2.0 3.0 0.0000 0.0000 0.0000\n", &Default::default());
        assert_eq!(w3.add_patrol_idle("PIK 1\nPI 00000A01 3.000\nR 00000A01 0000003B 00000C01 9.0 9.0 9.0 0.0000 0.0000 0.0000 00000000:00000A02\nR 00000A07 0000003B 00000C09 0 0 0 0 0 0\n"), (1, 1));
        assert!(w3.patrol_idle_known && w3.ref_link.get(&0xA01) == Some(&0xA02) && w3.patrol_idle.get(&0xA01) == Some(&3.0));
        assert!(!w3.ref_base.contains_key(&0xA07) && !w3.ref_cell.contains_key(&0xA07), "the side file places nothing");
    }

    /// (r1007) `Actor::HasKeyword` (0x1405D7140): the base's keywords (its template's where the ACBS flag 0x1000 says so), else the race's
    /// (through the traits flag 0x1); a leveled template not picked yet: not known, so nothing is barred.
    #[test]
    fn r1007_who_has_the_furnitures_keyword() {
        let mut w = WorldData::parse(
            "T 000000A1 RACE\nT 000000A2 RACE\nT 00000010 NPC_\nT 00000020 NPC_\nT 00000021 NPC_\nT 00000022 NPC_\nT 00000030 NPC_\nT 00000099 ARMO\n\
             K 000000A1 00013794\nK 000000A2 00013795,00013798\nK 00000020 00000777\nK 00000099 00013794\n\
             N 00000010 1 000000A1 00000000 0 00000000 00000000 0\nN 00000020 1 000000A2 00000000 0 00000000 00000000 0\n\
             N 00000021 1 000000A1 00000000 0 00000000 00000020 4097\nN 00000022 1 000000A2 00000000 0 00000000 00000020 1\nN 00000030 1 000000A2 00000000 0 00000000 0004229D 4095\n",
            &[0x10].into_iter().collect(),
        );
        assert!(w.users.barred(0x20).is_empty() && !w.users.known, "no keywords in the data: nobody is barred");
        assert_eq!(w.add_furn_mnam("FM 00000F01 1073741825\nFKV 1\nFK 00000F01 00013794\nFK 00000F02 00000777\n"), 1);
        assert!(w.users.known);
        assert_eq!((w.users.keyword(0xF01), w.users.keyword(0xF03)), (0x13794, 0));
        let barred = |b: u32| w.users.barred(b).into_iter().collect::<Vec<_>>();
        assert_eq!(barred(0x10), [0x777], "a person: by the race");
        assert_eq!(barred(0x20), [0x13794], "an animal with a keyword of its own");
        assert_eq!(barred(0x21), [0x13794], "race and keywords through the template");
        assert_eq!(barred(0x22), [0x777, 0x13794], "the traits alone through it: its own keywords, none");
        assert!(barred(0x30).is_empty() && barred(0x40).is_empty(), "not picked, not in the data: not known");
    }

    /// (r722) furn_mnam.txt's FM lines (`SK_FURN_MNAM=1`, world_export.py --fm-only): they become the furniture's MNAM, a line
    /// of world.txt's own wins, anything else in the file is ignored; the furniture's enabled markers follow (brain `from_world`: bits
    /// 0-23). The two real bases of Bleak Falls Barrow: WebFurnitureMarker 00045D99 0x40000001, CreatureAlcoveBgMarker 00046B81 0x80000001.
    #[test]
    fn r722_the_furniture_mnam_side_file() {
        let mut w = WorldData::parse("T 00045D99 FURN\nT 00046B81 FURN\nFM 00046B81 1\n", &Default::default());
        assert_eq!(w.add_furn_mnam("FM 00045D99 1073741825\nFM 00046B81 2147483649\nPI 00000A01 3.000\nFM bad\n"), 2);
        assert_eq!(w.furn_mnam.get(&0x45D99), Some(&0x4000_0001));
        assert_eq!(w.furn_mnam.get(&0x46B81), Some(&1), "world.txt's own line wins");
        assert!(w.patrol_idle.is_empty(), "only FM lines are read");
    }

}

/// (r611) The package conditions the server decides from its own data rather than leave to a game: each from a real package of the
/// catalogue (packages.txt CTDA lines, world.txt lines as the export has them).
#[cfg(test)]
mod r611_tests {
    use super::*;
    use crate::ai::conditions::{item_true, Item, Solution};

    fn rolls() -> crate::rng::Rolls {
        crate::rng::Rolls { seed: 1, entity: 1, stream: crate::rng::stream::AI, tick: 0, n: 0 }
    }
    fn env<'a>(data: &'a WorldData, stages: &'a BTreeMap<FormId, u16>, cells: &'a BTreeMap<RefId, FormId>) -> CondWorld<'a> {
        CondWorld { data, stages, hour: 12.0, day_of_week: None, raining: None, snowing: None, cells, missing: Default::default(), facts: None }
    }

    /// IsInInterior (300): StumpFollowFrodnar7x14 0001E62C, `IsInInterior == 0` run on reference 0001348B (Frodnar's stump, placed in
    /// 000133C7, an interior by its C line). The cell's DATA flag decides it; a cell with no C line is still a named miss.
    #[test]
    fn r611_is_in_interior_reads_the_cells_record() {
        let it = Item::from_hex("00000000000000002c0100000000000000000000020000008b340100ffffffff").expect("the CTDA");
        let text = "C 000133C7 0001CB8A 00000000 1 0 0 0\nC 00009C2F 00000000 0000003C 0 3 -2 0\nR 0001348B 0001347E 000133C7 -253.0 13.2 0.0 0.0000 -0.0000 2.7832\n";
        let data = WorldData::parse(text, &Default::default());
        assert_eq!(data.cell_interior.get(&0x133C7), Some(&true));
        assert_eq!(data.cell_interior.get(&0x9C2F), Some(&false));
        let (stages, cells) = (BTreeMap::new(), BTreeMap::new());
        let e = env(&data, &stages, &cells);
        let sol = Solution { subject: 0x1E62C, ..Default::default() };
        assert_eq!(item_true(&it, &sol, &e, &mut rolls()), Ok(false), "the stump is in an interior: IsInInterior == 0 fails");
        assert!(e.missing().is_empty(), "{:?}", e.missing());
        // the story has moved it to the exterior cell: the story's cell wins
        let mut moved = data.clone();
        moved.cells_now = Some([(0x1348B, 0x9C2F)].into_iter().collect());
        let e = env(&moved, &stages, &cells);
        assert_eq!(item_true(&it, &sol, &e, &mut rolls()), Ok(true));
        assert!(e.missing().is_empty(), "{:?}", e.missing());
        // a cell without a C line: refused, never "exterior"
        let mut unknown = data.clone();
        unknown.cells_now = Some([(0x1348B, 0x12345)].into_iter().collect());
        let e = env(&unknown, &stages, &cells);
        let _ = item_true(&it, &sol, &e, &mut rolls());
        assert_eq!(e.missing(), vec!["IsInInterior: interior flags".to_string()]);
    }

    /// (bosgame act1-sims, SK_COND_WORLDSPACE) GetInWorldspace (310): WhiterunDragonsreachPorchUseBow8x4 00108D88's condition,
    /// `GetInWorldspace(00046033, the Great Porch) == 1` on the subject (the porch guard 00037057), with the cells' C lines as the
    /// export has them. Off: a named miss wherever he is (the sim's "GetInWorldspace: worldspaces"). On: decided from his cell's
    /// record; a cell with no C line is still the miss.
    #[test]
    fn bosgame_act1_sims_get_in_worldspace_reads_the_subjects_cells_record() {
        let it = Item::from_hex("006723230000803f3601000033600400000000000000000000000000ffffffff").expect("the CTDA");
        let text = "T 00046033 WRLD\nT 0001A26F WRLD\nC 000165A3 0001F871 00000000 1 0 0 0\nC 00046034 00000000 00046033 0 0 0 0\nC 0001A280 00000000 0001A26F 0 6 0 0\n";
        let data = WorldData::parse(text, &Default::default());
        let stages = BTreeMap::new();
        let sol = Solution { subject: 0x37057, package: 0x108D88, ..Default::default() };
        let ask = |cell: u32| {
            let cells: BTreeMap<RefId, FormId> = [(0x37057, cell)].into_iter().collect();
            let e = env(&data, &stages, &cells);
            let r = item_true(&it, &sol, &e, &mut rolls());
            (r.ok(), e.missing())
        };
        let miss = vec!["GetInWorldspace: worldspaces".to_string()];
        set_cond_worldspace(Some(false));
        for cell in [0x165A3, 0x46034, 0x1A280] {
            assert_eq!(ask(cell).1, miss, "off: a named miss in {cell:08X}, as the sim's log has it at Dragonsreach's door");
        }
        set_cond_worldspace(Some(true));
        assert_eq!(ask(0x165A3), (Some(false), Vec::new()), "inside Dragonsreach: an interior has no worldspace, the condition is false and nothing is missing");
        assert_eq!(ask(0x46034), (Some(true), Vec::new()), "on the Great Porch: its cell's WRLD is 00046033");
        assert_eq!(ask(0x1A280), (Some(false), Vec::new()), "in Whiterun's own worldspace 0001A26F: another WRLD");
        // the exterior region's own form as the subject's "cell" (one who came through a load door has no placed cell there): the
        // sim's line on 871f0d643, `stream: npcs: 00037057: the region of 0001A26F did not take him at the door: ... GetInWorldspace: worldspaces`
        assert_eq!(ask(0x46033), (Some(true), Vec::new()), "held by the Great Porch's worldspace region: that WRLD");
        assert_eq!(ask(0x1A26F), (Some(false), Vec::new()), "held by Whiterun's worldspace region: another WRLD, and nothing is missing");
        assert_eq!(ask(0x12345).1, miss, "a cell with no C line: refused, never 'no worldspace'");
        set_cond_worldspace(None);
    }

    /// (r859) GetInCell (67) on the player: TG00BrynjolfForceGreetBee 000352FD, `GetInCell(00016BDF) == 1` run on the player. The
    /// story's answer (the party's cell, `fn_var`) decides it; not handed, a named miss. Before r859 the region asked its own cells for
    /// the player's, which it never has: refused even with the story's answer handed (leg 08, Brynjolf 00020545 game-run).
    #[test]
    fn r859_get_in_cell_on_the_player_is_the_storys_answer() {
        let it = Item::from_hex("00684e4e0000803f43000000df6b0100000000000200000014000000ffffffff").expect("the CTDA");
        let data = WorldData::parse("T 00016BDF CELL\n", &Default::default());
        let (stages, cells) = (BTreeMap::new(), BTreeMap::new());
        let sol = Solution { subject: 0x20545, package: 0x352FD, ..Default::default() };
        let e = env(&data, &stages, &cells);
        let _ = item_true(&it, &sol, &e, &mut rolls());
        assert_eq!(e.missing(), vec!["GetInCell: a reference's cell".to_string()], "not handed: refused");
        for (v, want) in [(1.0, true), (0.0, false)] {
            let facts = StoryFacts { vm_vars: [((0x14, fn_var(67, 0x16BDF, 0, 0)), v)].into_iter().collect(), ..Default::default() };
            let mut e = env(&data, &stages, &cells);
            e.facts = Some(&facts);
            assert_eq!(item_true(&it, &sol, &e, &mut rolls()), Ok(want), "the party in the Bee and Barb: {v}");
            assert!(e.missing().is_empty(), "{:?}", e.missing());
        }
    }

    /// (r875, `SK_FACTS_QUEST_COMPLETED`) GetQuestCompleted (543) `== 1` on MQ101 0003372B: the story's completed quests decide it; not
    /// handed, a named miss (as before r875: build 456e's canary kept Faendal 0001348C standing, "GetQuestCompleted: quest completion").
    #[test]
    fn r875_get_quest_completed_is_the_storys_answer() {
        let it = Item::from_hex("000000000000803f1f0200002b37030000000000000000000000000000ffffffff").expect("the CTDA");
        let data = WorldData::parse("", &Default::default());
        let (stages, cells) = (BTreeMap::new(), BTreeMap::new());
        let sol = Solution { subject: 0x1348C, ..Default::default() };
        let e = env(&data, &stages, &cells);
        let _ = item_true(&it, &sol, &e, &mut rolls());
        assert_eq!(e.missing(), vec!["GetQuestCompleted: quest completion".to_string()], "not handed: refused");
        for (done, want) in [(true, true), (false, false)] {
            let facts = StoryFacts { completed: Some(if done { [0x3372B].into_iter().collect() } else { Default::default() }), ..Default::default() };
            let mut e = env(&data, &stages, &cells);
            e.facts = Some(&facts);
            assert_eq!(item_true(&it, &sol, &e, &mut rolls()), Ok(want), "MQ101 completed: {done}");
            assert!(e.missing().is_empty(), "{:?}", e.missing());
        }
    }

    /// (r900, `SK_REGION_QUEST_COMPLETED`) a region's own ask (no per-ask facts) reads the completed quests handed to its world data;
    /// off, a named miss as before (build 457: Faendal 0001348C kept standing in Riverwood).
    #[test]
    fn r900_region_reads_its_own_completed_quests() {
        let it = Item::from_hex("000000000000803f1f0200002b37030000000000000000000000000000ffffffff").expect("the CTDA");
        let mut data = WorldData::parse("", &Default::default());
        data.quests_completed = Some([0x3372B].into_iter().collect());
        let (stages, cells) = (BTreeMap::new(), BTreeMap::new());
        let sol = Solution { subject: 0x1348C, ..Default::default() };
        set_region_quest_completed(Some(true));
        let e = env(&data, &stages, &cells);
        assert_eq!(item_true(&it, &sol, &e, &mut rolls()), Ok(true), "the region's copy decides");
        assert!(e.missing().is_empty(), "{:?}", e.missing());
        set_region_quest_completed(Some(false));
        let e = env(&data, &stages, &cells);
        let _ = item_true(&it, &sol, &e, &mut rolls());
        assert_eq!(e.missing(), vec!["GetQuestCompleted: quest completion".to_string()], "off: refused as before");
        set_region_quest_completed(None);
    }

    /// HasLinkedRef (362): DefaultPatrolLinkedRefNoConvo 0001A733, `HasLinkedRef == 1` on the subject. A reference whose R line was
    /// read has its links (00029D87 links to 000487C4; 0001348B has keyword links only); one with no R line is a named miss.
    #[test]
    fn r611_has_linked_ref_reads_the_exports_links() {
        let it = Item::from_hex("00665e5e0000803f6a01000000000000000000000000000000000000ffffffff").expect("the CTDA");
        let text = "T 00029D87 ACHR\nT 0001348B REFR\nT FF000123 ACHR\nR 00029D87 0009CB66 00027D1C 13049.4 2100.2 896.0 0.0000 -0.0000 1.5533 00000000:000487C4\nR 0001348B 0001347E 000133C7 -253.0 13.2 0.0 0.0000 -0.0000 2.7832 0005D5E7:00013489 0005D5E6:0001348A\n";
        let data = WorldData::parse(text, &Default::default());
        let (stages, cells) = (BTreeMap::new(), BTreeMap::new());
        let e = env(&data, &stages, &cells);
        let sol = |s| Solution { subject: s, package: 0x1A733, ..Default::default() };
        assert_eq!(item_true(&it, &sol(0x29D87), &e, &mut rolls()), Ok(true), "a default-keyword link");
        assert_eq!(item_true(&it, &sol(0x1348B), &e, &mut rolls()), Ok(false), "keyword links only: no default link");
        assert!(e.missing().is_empty(), "{:?}", e.missing());
        let _ = item_true(&it, &sol(0xFF000123), &e, &mut rolls());
        assert_eq!(e.missing(), vec!["HasLinkedRef: linked references".to_string()], "a runtime reference: refused");
    }

    /// GetGlobalValue (74): MQ101StayOnHorseQT1 00015B67, `GetGlobalValue(0004679E) == 1`. The story's value (`GLOBAL_VAR`) decides it;
    /// without it, a named miss.
    #[test]
    fn r611_get_global_value_reads_the_storys_value() {
        let it = Item::from_hex("00665e5e0000803f4a0000009e670400000000000000000000000000ffffffff").expect("the CTDA");
        let mut data = WorldData::parse("T 0004679E GLOB\n", &Default::default());
        let (stages, cells) = (BTreeMap::new(), BTreeMap::new());
        let sol = Solution { subject: 0x14, package: 0x15B67, ..Default::default() };
        let e = env(&data, &stages, &cells);
        let _ = item_true(&it, &sol, &e, &mut rolls());
        assert_eq!(e.missing(), vec!["GetGlobalValue: a global's value".to_string()], "not handed: refused");
        for (v, want) in [(1.0, true), (0.0, false)] {
            data.vm_vars = Some([((0x4679E, GLOBAL_VAR.to_string()), v)].into_iter().collect());
            let e = env(&data, &stages, &cells);
            assert_eq!(item_true(&it, &sol, &e, &mut rolls()), Ok(want), "the global at {v}");
            assert!(e.missing().is_empty(), "{:?}", e.missing());
        }
    }
}
