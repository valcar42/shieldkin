//! Auto-calculated NPC stats (ACBS flag 0x10): skills from the class and level, health / magicka / stamina
//! (docs/re/AI.md 11.7), SkyrimVR.exe 1.4.15.
//!
//! - `TESNPC::sub_1403667A0` 0x140376100 (SE 24258), run when the NPC's data is initialised
//!   (`InitializeAfterAllFormsAreReadFromFile`) and when it is copied from a template: the skills start at
//!   iAVDSkillStart plus the race's boosts, then (level - 1) x iAVDSkillsLevelUp points are shared by the class's skill
//!   weights (0x14037B8D0, SE 24380); health, magicka and stamina start from the race's starting values plus the ACBS
//!   offsets (and (level - 1) x fNPCHealthLevelBonus for health), then (level - 1) x iAVDhmsLevelUp points are shared by
//!   the class's attribute weights.
//! - The weight list (0x14037C130, SE 24404): each entry is put before the first entry whose weight is not greater, so
//!   the list runs from the heaviest down and, among equal weights, the later skill comes first.
//! - The level: `TESActorBaseData::GetLevel` 0x14019C480 (SE 14262).
//!
//! Data: tools/re/detection_export.py (`detection.txt`).

/// iAVDSkillStart (exe 15), iAVDAutoCalcSkillMax (exe 100), iAVDSkillsLevelUp (Skyrim.esm 8; exe 10), iAVDhmsLevelUp
/// (10), fNPCHealthLevelBonus (5), fPCHealthLevelBonus (Skyrim.esm 0; exe 5).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoCalcSettings {
    pub skill_start: i32,
    pub skill_max: i32,
    pub skills_level_up: i32,
    pub hms_level_up: i32,
    pub npc_health_level_bonus: f32,
    pub pc_health_level_bonus: f32,
}

pub const ENGINE: AutoCalcSettings =
    AutoCalcSettings { skill_start: 15, skill_max: 100, skills_level_up: 8, hms_level_up: 10, npc_health_level_bonus: 5.0, pc_health_level_bonus: 0.0 };

/// The 18 skills are actor values 6..=23 (One-handed .. Enchanting); Sneak is 15.
pub const FIRST_SKILL: u8 = 6;
pub const SKILLS: usize = 18;
pub const SNEAK: u8 = 15;
const HEALTH: u8 = 0x18;
const MAGICKA: u8 = 0x19;
const STAMINA: u8 = 0x1A;

/// ACBS as the engine keeps it (TESActorBaseData +0x08..): flags, magicka and stamina offsets, level (or the PC level
/// multiplier x 1000 with flag 0x80), calc min and max, health offset.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Acbs {
    pub flags: u32,
    pub magicka_offset: i16,
    pub stamina_offset: i16,
    pub level: u16,
    pub calc_min: u16,
    pub calc_max: u16,
    pub health_offset: i16,
    /// ACBS +18: the template-use flags (TESActorBaseData +0x1A): bit 0 traits (race), bit 1 stats, ...
    pub template_flags: u16,
}

/// The template-use flags this module reads.
pub mod use_template {
    pub const TRAITS: u16 = 1 << 0;
    pub const STATS: u16 = 1 << 1;
    /// the other groups of the ACBS template flags (the loadout loader copies the fields they name, combat/loadout.rs)
    pub const SPELLS: u16 = 0x8;
    pub const AI_DATA: u16 = 0x10;
    pub const INVENTORY: u16 = 0x100;
    pub const ATTACK_DATA: u16 = 0x800;
}

impl Acbs {
    /// From the record's 24 bytes (detection.txt `acbs=`).
    pub fn parse(b: &[u8]) -> Option<Acbs> {
        if b.len() < 22 {
            return None;
        }
        let u16_ = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
        Some(Acbs {
            flags: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            magicka_offset: u16_(4) as i16,
            stamina_offset: u16_(6) as i16,
            level: u16_(8),
            calc_min: u16_(10),
            calc_max: u16_(12),
            health_offset: u16_(20) as i16,
            template_flags: u16_(18),
        })
    }
    pub fn auto_calc(&self) -> bool {
        self.flags & 0x10 != 0
    }
}

/// CLAS DATA: the skill weights (AV 6..23) and the health / magicka / stamina weights (class +0x56.., +0x70..+0x72).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Class {
    pub skill_weights: [u8; SKILLS],
    pub hms_weights: [u8; 3],
}

/// RACE DATA: seven (actor value, bonus) skill boosts (race +0xE8) and the starting health, magicka, stamina (+0x10C..).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Race {
    pub boosts: [(u8, i8); 7],
    pub start: [f32; 3],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stats {
    /// AV 6..23
    pub skills: [u8; SKILLS],
    pub health: i16,
    pub magicka: i16,
    pub stamina: i16,
}

impl Stats {
    pub fn skill(&self, av: u8) -> u8 {
        self.skills[(av - FIRST_SKILL) as usize]
    }
}

/// `TESActorBaseData::GetLevel`: with flag 0x80 (PC level multiplier), trunc(player level x level x 0.001) raised to
/// calc min and lowered to calc max (each when non-zero); else the level as written.
pub fn level(a: &Acbs, player_level: u16) -> u16 {
    if a.flags & 0x80 == 0 {
        return a.level;
    }
    let mut l = (player_level as f32 * a.level as f32 * 0.001) as u64 as u16;
    if a.calc_min != 0 && l < a.calc_min {
        return a.calc_min;
    }
    if a.calc_max != 0 && a.calc_max < l {
        l = a.calc_max;
    }
    l
}

/// The weight list (SE 24404): (actor value, weight), heaviest first, a later entry before an equal one.
fn weight_list(entries: &[(u8, i32)]) -> Vec<(u8, i32)> {
    let mut list: Vec<(u8, i32)> = Vec::new();
    for &(av, w) in entries {
        let at = list.iter().position(|&(_, lw)| lw <= w).unwrap_or(list.len());
        list.insert(at, (av, w));
    }
    list
}

struct Values<'a> {
    stats: &'a mut Stats,
}

impl Values<'_> {
    /// Add `n` to actor value `av` as the engine does (skills are bytes, capped at `cap`: returns the excess and whether
    /// the skill now sits at the cap; health / magicka / stamina are shorts with no cap).
    fn add(&mut self, av: u8, n: i32, cap: i32) -> (i32, bool) {
        if (FIRST_SKILL..FIRST_SKILL + SKILLS as u8).contains(&av) {
            let s = &mut self.stats.skills[(av - FIRST_SKILL) as usize];
            let v = s.wrapping_add(n as u8);
            let mut excess = 0;
            if cap < v as i32 {
                *s = cap as u8;
                excess = v as i32 - cap;
            } else {
                *s = v;
            }
            return (excess, *s as i32 == cap);
        }
        let t = match av {
            HEALTH => &mut self.stats.health,
            MAGICKA => &mut self.stats.magicka,
            STAMINA => &mut self.stats.stamina,
            _ => return (0, false),
        };
        *t = t.wrapping_add(n as i16);
        (0, false)
    }
    fn get(&self, av: u8) -> i32 {
        match av {
            HEALTH => self.stats.health as i32,
            MAGICKA => self.stats.magicka as i32,
            STAMINA => self.stats.stamina as i32,
            _ => self.stats.skills[(av - FIRST_SKILL) as usize] as i32,
        }
    }
}

/// 0x14037B8D0 (SE 24380): share `levels x per_level` points over `list` (weights summing to `total`; `count` entries).
fn distribute(v: &mut Values, levels: i32, list: &mut [(u8, i32)], count: i32, total: i32, per_level: i32, cap: i32) {
    let points = levels * per_level;
    if points <= 0 || total <= 0 {
        return;
    }
    let per = (points as f32 / total as f32).floor() as i32;
    let mut rem = points - per * total;
    let mut overflow: u32 = 0;
    let mut capped = 0;
    for &(av, w) in list.iter() {
        let add = w * per;
        if add < 1 {
            continue;
        }
        let (ex, at_cap) = v.add(av, add, cap);
        overflow = overflow.wrapping_add(ex as u32);
        if at_cap {
            capped += 1;
        }
    }
    if capped == 0 {
        if 0 < overflow as i32 {
            rem += overflow as i32;
        }
    } else if 0 < overflow as i32 {
        let mut changed = true;
        loop {
            if count == capped || !changed {
                if 0 < overflow as i32 {
                    rem += overflow as i32;
                }
                break;
            }
            changed = false;
            let share = overflow / (count - capped) as u32;
            if share != 0 {
                for &(av, w) in list.iter() {
                    if 0 < w && v.get(av) < cap {
                        let (ex, at_cap) = if 0 < share as i32 { v.add(av, share as i32, cap) } else { (0, false) };
                        overflow = overflow.wrapping_add((ex - share as i32) as u32);
                        if at_cap {
                            capped += 1;
                        }
                        changed = true;
                    }
                }
            }
            if overflow as i32 <= 0 {
                break;
            }
        }
    }
    // the remainder: a point at a time down the list, each taking one from the entry's weight
    if rem > 0 {
        loop {
            let mut any = false;
            for e in list.iter_mut() {
                if rem == 0 {
                    return;
                }
                if 0 < e.1 {
                    let (ex, _) = v.add(e.0, 1, cap);
                    e.1 -= 1;
                    rem = rem - 1 + ex;
                    any = true;
                }
            }
            if rem < 1 || !any {
                return;
            }
        }
    }
}

/// SE 24258: an auto-calculated NPC's skills and health / magicka / stamina at `level` (from `level()`).
/// `is_player` = the player's own base (fPCHealthLevelBonus instead of fNPCHealthLevelBonus).
pub fn auto_calc(acbs: &Acbs, class: Option<&Class>, race: Option<&Race>, level: u16, is_player: bool, s: &AutoCalcSettings) -> Stats {
    let mut stats = Stats { skills: [s.skill_start as u8; SKILLS], health: 0, magicka: 0, stamina: 0 };
    if let Some(r) = race {
        for &(av, bonus) in &r.boosts {
            if (FIRST_SKILL..FIRST_SKILL + SKILLS as u8).contains(&av) {
                let i = (av - FIRST_SKILL) as usize;
                stats.skills[i] = stats.skills[i].wrapping_add(bonus as u8);
            }
        }
    }
    let levels = level as i32 - 1;
    let weights: Vec<(u8, i32)> = (0..SKILLS).map(|i| (FIRST_SKILL + i as u8, class.map_or(0, |c| c.skill_weights[i] as i32))).collect();
    let total: i32 = weights.iter().map(|w| w.1).sum();
    let mut list = weight_list(&weights);
    let mut v = Values { stats: &mut stats };
    distribute(&mut v, levels, &mut list, SKILLS as i32, total, s.skills_level_up, s.skill_max);
    let bonus = if is_player { s.pc_health_level_bonus } else { s.npc_health_level_bonus };
    let start = |i: usize| race.map_or(0, |r| r.start[i] as i32 as i16);
    stats.health = start(0).wrapping_add(acbs.health_offset).wrapping_add((levels as f32 * bonus) as i32 as i16);
    stats.magicka = start(1).wrapping_add(acbs.magicka_offset);
    stats.stamina = start(2).wrapping_add(acbs.stamina_offset);
    let hms = class.map_or([0; 3], |c| c.hms_weights);
    let entries = [(HEALTH, hms[0] as i32), (MAGICKA, hms[1] as i32), (STAMINA, hms[2] as i32)];
    let total = entries.iter().map(|e| e.1).sum();
    let mut list = weight_list(&entries);
    let mut v = Values { stats: &mut stats };
    distribute(&mut v, levels, &mut list, 3, total, s.hms_level_up, s.skill_max);
    stats
}

/// detection.txt's NS / CL / RS lines by (kind, form), for lookups without rescanning the text.
pub struct Index<'a> {
    lines: std::collections::BTreeMap<(&'a str, u32), &'a str>,
}

impl<'a> Index<'a> {
    pub fn new(text: &'a str) -> Index<'a> {
        let mut lines = std::collections::BTreeMap::new();
        for l in text.lines() {
            let mut w = l.split(' ');
            if let (Some(k @ ("NS" | "CL" | "RS")), Some(f)) = (w.next(), w.next()) {
                if let Ok(f) = u32::from_str_radix(f, 16) {
                    lines.insert((k, f), l);
                }
            }
        }
        Index { lines }
    }
    fn get(&self, kind: &str, form: u32) -> Option<&'a str> {
        self.lines.get(&(kind, form)).copied()
    }
}

/// One NPC's record lines from detection.txt: (ACBS, class, race).
pub fn parse_npc(text: &str, npc: u32) -> Option<(Acbs, Option<Class>, Option<Race>)> {
    parse_npc_in(&Index::new(text), npc)
}

pub fn parse_npc_in(ix: &Index, npc: u32) -> Option<(Acbs, Option<Class>, Option<Race>)> {
    let hex = |s: &str| u32::from_str_radix(s, 16).ok();
    let field = |l: &str, k: &str| l.split_whitespace().find_map(|w| w.strip_prefix(k)).map(str::to_string);
    let ns = ix.get("NS", npc)?;
    let acbs_hex = field(ns, "acbs=")?;
    let bytes: Option<Vec<u8>> = (0..acbs_hex.len() / 2).map(|i| u8::from_str_radix(&acbs_hex[2 * i..2 * i + 2], 16).ok()).collect();
    let acbs = Acbs::parse(&bytes?)?;
    let class_id = field(ns, "class=").and_then(|c| hex(&c)).unwrap_or(0);
    let race_id = field(ns, "race=").and_then(|r| hex(&r)).unwrap_or(0);
    let class = ix.get("CL", class_id).and_then(|l| {
        let w: Vec<u8> = field(l, "skills=")?.split(',').filter_map(|x| x.parse().ok()).collect();
        let h: Vec<u8> = field(l, "hms=")?.split(',').filter_map(|x| x.parse().ok()).collect();
        Some(Class { skill_weights: w.try_into().ok()?, hms_weights: h.try_into().ok()? })
    });
    let race = ix.get("RS", race_id).and_then(|l| {
        let b: Vec<(u8, i8)> = field(l, "boosts=")?.split(',').filter_map(|p| {
            let (a, v) = p.split_once(':')?;
            Some((a.parse().ok()?, v.parse().ok()?))
        }).collect();
        let st: Vec<f32> = field(l, "start=")?.split(',').filter_map(|x| x.parse().ok()).collect();
        Some(Race { boosts: b.try_into().ok()?, start: st.try_into().ok()? })
    });
    Some((acbs, class, race))
}

/// An NPC's record as detection.txt has it (`NS` with its class and race resolved).
#[derive(Clone, Debug, PartialEq)]
pub struct NpcRecord {
    pub acbs: Acbs,
    pub class: Option<Class>,
    pub race: Option<Race>,
    /// TPLT (0 none)
    pub template: u32,
    /// the template is a leveled character (resolved per reference when it is placed)
    pub leveled_template: bool,
    /// DNAM: the stored skills and health / magicka / stamina (what a non-auto-calc NPC has)
    pub stored: Option<Stats>,
}

pub fn parse_record(ix: &Index, npc: u32) -> Option<NpcRecord> {
    let (acbs, class, race) = parse_npc_in(ix, npc)?;
    let ns = ix.get("NS", npc)?;
    let field = |k: &str| ns.split_whitespace().find_map(|w| w.strip_prefix(k)).map(str::to_string);
    let template = field("template=").and_then(|t| u32::from_str_radix(&t, 16).ok()).unwrap_or(0);
    let stored = field("dnam=").filter(|d| d != "-" && d.len() >= 84).and_then(|d| {
        let b: Vec<u8> = (0..d.len() / 2).map(|i| u8::from_str_radix(&d[2 * i..2 * i + 2], 16).ok()).collect::<Option<_>>()?;
        let u = |o: usize| i16::from_le_bytes([b[o], b[o + 1]]);
        Some(Stats { skills: b[..SKILLS].try_into().ok()?, health: u(36), magicka: u(38), stamina: u(40) })
    });
    Some(NpcRecord { acbs, class, race, template, leveled_template: field("lvln=").as_deref() == Some("1"), stored })
}

/// An NPC's stats with its template chain applied (`TESActorBaseData::CopyFromTemplateForms` 0x140371D80, then SE 24258):
/// - with "use stats" (template flag bit 1) the NPC takes the template's class, level, calc min and max, health /
///   magicka / stamina offsets and PC-level-multiplier flag, and is auto-calculated when the template uses the PC level
///   multiplier, else exactly when the template is; a template that is not auto-calculated gives its own stats as they
///   stand (its skills and offsets are copied);
/// - with "use traits" (bit 0) it takes the template's race;
/// - a template that has its own template is resolved first (the copy recurses);
/// - a leveled template (LVLN) is resolved per reference: `leveled` gives the NPC its list chose there (None: the
///   engine's default NPC, which this does not model: the NPC's own data are used).
pub fn resolve(npc: u32, text: &Index, player_level: u16, leveled: &dyn Fn(u32) -> Option<u32>, s: &AutoCalcSettings) -> Option<(NpcRecord, Stats)> {
    resolve_depth(npc, text, player_level, leveled, s, 0)
}

fn resolve_depth(npc: u32, text: &Index, player_level: u16, leveled: &dyn Fn(u32) -> Option<u32>, s: &AutoCalcSettings, depth: u32) -> Option<(NpcRecord, Stats)> {
    let mut rec = parse_record(text, npc)?;
    let flags = rec.acbs.template_flags;
    let tid = if rec.leveled_template { leveled(rec.template) } else { Some(rec.template).filter(|&t| t != 0) };
    let mut copied: Option<Stats> = None;
    if let (Some(t), true) = (tid, depth < 16 && flags & (use_template::STATS | use_template::TRAITS) != 0) {
        if let Some((trec, tstats)) = resolve_depth(t, text, player_level, leveled, s, depth + 1) {
            if flags & use_template::STATS != 0 {
                let a = &mut rec.acbs;
                a.level = trec.acbs.level;
                a.calc_min = trec.acbs.calc_min;
                a.calc_max = trec.acbs.calc_max;
                a.health_offset = trec.acbs.health_offset;
                a.magicka_offset = trec.acbs.magicka_offset;
                a.stamina_offset = trec.acbs.stamina_offset;
                a.flags = (a.flags & !0x80) | (trec.acbs.flags & 0x80);
                let auto = trec.acbs.flags & 0x80 != 0 || trec.acbs.auto_calc();
                a.flags = (a.flags & !0x10) | if auto { 0x10 } else { 0 };
                rec.class = trec.class;
                copied = Some(tstats);
            }
            if flags & use_template::TRAITS != 0 {
                rec.race = trec.race;
            }
        }
    }
    let stats = if rec.acbs.auto_calc() {
        auto_calc(&rec.acbs, rec.class.as_ref(), rec.race.as_ref(), level(&rec.acbs, player_level), false, s)
    } else if let Some(c) = copied {
        c
    } else {
        rec.stored?
    };
    Some((rec, stats))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_from_the_player_level() {
        let a = Acbs { flags: 0x80, level: 900, calc_min: 10, calc_max: 30, ..Default::default() };
        assert_eq!(level(&a, 1), 10, "0.9 -> 0, raised to calc min");
        assert_eq!(level(&a, 20), 18);
        assert_eq!(level(&a, 50), 30, "45 lowered to calc max");
        assert_eq!(level(&Acbs { level: 7, ..Default::default() }, 50), 7);
    }

    #[test]
    fn weight_list_order() {
        // heaviest first; a later entry goes before an equal one
        assert_eq!(weight_list(&[(6, 2), (7, 0), (8, 3), (9, 2), (15, 3)]), vec![(15, 3), (8, 3), (9, 2), (6, 2), (7, 0)]);
    }

    #[test]
    fn hand_worked_distribution() {
        // level 11: 10 x 8 = 80 points over weights 3, 3, 2, 2 (total 10): 8 per weight point, nothing left over
        let mut c = Class::default();
        c.skill_weights[(15 - 6) as usize] = 3; // Sneak
        c.skill_weights[(8 - 6) as usize] = 3; // Archery
        c.skill_weights[0] = 2; // One-handed
        c.skill_weights[3] = 2; // Block
        let s = auto_calc(&Acbs::default(), Some(&c), None, 11, false, &ENGINE);
        assert_eq!((s.skill(SNEAK), s.skill(8), s.skill(6), s.skill(9), s.skill(7)), (15 + 24, 15 + 24, 15 + 16, 15 + 16, 15));
        // level 12: 88 points: 8 per weight (80) and 8 left, one at a time from the heaviest down, each taking a weight
        // point: Sneak, Archery, Block, One-handed, Sneak, Archery, Block, One-handed
        let s = auto_calc(&Acbs::default(), Some(&c), None, 12, false, &ENGINE);
        assert_eq!((s.skill(SNEAK), s.skill(8), s.skill(9), s.skill(6)), (15 + 24 + 2, 15 + 24 + 2, 15 + 16 + 2, 15 + 16 + 2));
    }

    #[test]
    fn the_cap_and_its_overflow() {
        // one skill takes everything: capped at 100, its excess goes round the others that still have weight
        let mut c = Class::default();
        c.skill_weights[(15 - 6) as usize] = 10;
        c.skill_weights[0] = 1;
        let s = auto_calc(&Acbs::default(), Some(&c), None, 31, false, &ENGINE);
        assert_eq!(s.skill(SNEAK), 100);
        assert!(s.skill(6) > 15 + 21, "One-handed gets its share and Sneak's overflow: {}", s.skill(6));
    }

    /// Delphine (0x13478) from detection.txt (tools/re/detection_export.py; skipped where it is not on this machine).
    #[test]
    fn delphine_from_the_export() {
        let Some(text) = crate::ai::test_data("detection.txt") else { return };
        let (acbs, class, race) = parse_npc(&text, 0x13478).expect("Delphine");
        assert!(acbs.auto_calc() && acbs.flags & 0x80 != 0);
        assert_eq!((acbs.level, acbs.calc_min, acbs.calc_max), (900, 10, 30));
        let lvl = level(&acbs, 1);
        assert_eq!(lvl, 10);
        let s = auto_calc(&acbs, class.as_ref(), race.as_ref(), lvl, false, &ENGINE);
        // 9 levels x 8 = 72 points over her class's weights (One-handed 2, Archery 3, Block 2, Light Armor 1, Sneak 3:
        // total 11): 6 per weight point (66), 6 left: Sneak, Archery, Block, One-handed, Light Armor, Sneak
        assert_eq!(s.skill(SNEAK), 15 + 18 + 2);
        assert_eq!(s.skill(8), 15 + 18 + 1);
        assert_eq!(s.skill(19), 25, "Breton Conjuration +10, no class weight");
        // health: race 50 + offset 50 + 9 x fNPCHealthLevelBonus 5 + 45 (90 points over 3/3/0: 15 per weight point);
        // magicka 50 + 0 + 45; stamina 50 + 50
        assert_eq!((s.health, s.magicka, s.stamina), (190, 95, 100), "{s:?}");
    }

    /// Delphine's stored DNAM (the Creation Kit's own result at level 10) is exactly what auto_calc gives.
    #[test]
    fn delphine_matches_her_stored_dnam() {
        let Some(text) = crate::ai::test_data("detection.txt") else { return };
        let ix = Index::new(&text);
        let rec = parse_record(&ix, 0x13478).unwrap();
        let stored = rec.stored.expect("DNAM");
        let (_, s) = resolve(0x13478, &ix, 1, &|_| None, &ENGINE).unwrap();
        assert_eq!(s, stored, "computed {s:?} stored {stored:?}");
    }

    /// Templated NPCs from the export resolve; a non-auto-calc template gives its stored stats.
    #[test]
    fn templated_npcs_resolve() {
        let Some(text) = crate::ai::test_data("detection.txt") else { return };
        let ix = Index::new(&text);
        let mut n = 0;
        for l in text.lines().filter(|l| l.starts_with("NS ") && !l.contains("template=00000000") && l.contains("lvln=0")) {
            let f = u32::from_str_radix(&l[3..11], 16).unwrap();
            let rec = parse_record(&ix, f).unwrap();
            if rec.acbs.template_flags & use_template::STATS == 0 {
                continue;
            }
            let (r, s) = resolve(f, &ix, 10, &|_| None, &ENGINE).unwrap_or_else(|| panic!("{f:08X}"));
            let t = parse_record(&ix, rec.template).unwrap();
            let (tr, _) = resolve(rec.template, &ix, 10, &|_| None, &ENGINE).unwrap();
            assert_eq!(r.class, tr.class, "{f:08X}: the (resolved) template's class");
            if !t.acbs.auto_calc() && t.acbs.flags & 0x80 == 0 && t.template == 0 {
                assert_eq!(Some(s), t.stored, "{f:08X}: the template's stored stats");
            }
            n += 1;
        }
        assert!(n > 50, "{n} templated NPCs");
    }
}
