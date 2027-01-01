//! The loadout loader: an NPC's base form id and the party's level in, the `Stats` the server sends in a `Fighter` input
//! out, computed from the game's records (the catalog `tools/re/loadout_export.py` writes, `loadout.txt`, and
//! detection.txt's NS / CL / RS lines through `ai::autocalc`) instead of the hand-named presets. Deterministic: the same
//! catalog, NPC, level and seed give the same `Stats`, bit for bit; every random choice is `rng::roll(seed, npc,
//! stream::LOOT, 0, n)` with a counter n, never a generator that carries state.
//!
//! What is the engine's and what is not (docs/re/COMBAT.md, AI.md 11.7):
//! - DECOMPILED: the NPC's level (`TESActorBaseData::GetLevel`), its skills, health, magicka and stamina (`autocalc`,
//!   SE 24258), the template copy (`CopyFromTemplateForms`), the hit formulas that read these `Stats`.
//! - NOT DECOMPILED here, so the rule is the one the Python port (tools/train/combat_rules.py) and UESP give, marked
//!   below where it applies: the leveled-list code (which entries are eligible, "use all", "for each count", the none
//!   chance; the engine's own roll is replaced by the deterministic counter roll), the outfit's choice of worn pieces
//!   (the highest-rated piece that overlaps nothing worn), the per-piece armour rating `ceil(base x (1 + (fArmorRatingMax
//!   minus 1) x skill / 100))`, which pieces `fArmorBaseFactor` counts, the choice of the primary weapon, the radius of an
//!   actor whose OBND is empty (the skeleton's: 14 is the human one, confirmed for Nord and Khajiit bandits, COMBAT.md
//!   "Radii"; a creature's is its own, so a draugr or a troll gets the human one here), and the default combat style
//!   of an NPC without one (DefaultCombatstyle 0x3D is assumed).
//!
//! A server builds the `Fighter` input for an NPC reference from the reference's base form (`REFR.NAME`, an NPC_ or a
//! leveled character): `load(&cat, base, party_level(&levels), seed)`, then `combat::stats_ok` (the server refuses
//! a `Fighter` that fails it) and `put_stats`. `seed` is the world's seed; the stream index is the base form, so one
//! reference rolls the same gear on every machine and every run, and two NPCs of one kind roll differently only if
//! the caller mixes the reference id into `seed`.
use super::{Class, Element, Spell, Stats, Weapon, DEFAULT_DIFFICULTY, HUMANOID_ATTACKS, NEUTRAL_STYLE, NO_SPELL};
use super::{AttackData, ARMOR_RATING_BASE, ARMOR_RATING_MAX};
use crate::ai::autocalc::{self, Index, ENGINE};
use crate::ai::combat::Style;
use crate::rng::{roll, stream};
use std::collections::BTreeMap;

/// The party's level for an NPC that scales with the player (the user's rule): floor((max + mean) / 2).
pub fn party_level(levels: &[u32]) -> u32 {
    let n = levels.len() as u64;
    if n == 0 {
        return 1;
    }
    let max = levels.iter().copied().max().unwrap_or(1) as u64;
    let sum: u64 = levels.iter().map(|&l| l as u64).sum();
    // (max + sum / n) / 2 = (max x n + sum) / (2 n), floored, in integers
    (((max * n + sum) / (2 * n)) as u32).max(1)
}

// ---- the catalog ----

#[derive(Clone, Debug)]
struct Weap {
    class: Class,
    damage: f32,
    reach: f32,
    speed: f32,
    stagger: f32,
    weight: f32,
    /// the skill's actor value (6..23), 0 for none
    skill: u8,
    keywords: Vec<u32>,
    /// (r891, loadout v4) the WEAP CRDT: the critical damage and the critical % mult (a catalogue before v4: 0 and -1, no CRDT)
    crit: f32,
    crit_mult: f32,
}

#[derive(Clone, Debug)]
struct Armo {
    biped: u32,
    rating: f32,
    /// 'L' light, 'H' heavy, 'C' clothing or none
    kind: u8,
}

#[derive(Clone, Debug)]
struct List {
    flags: u32,
    none: u32,
    /// (level, ref, count)
    entries: Vec<(u32, u32, u32)>,
}

#[derive(Clone, Copy, Debug)]
struct Csty {
    style: Style,
    melee: f32,
    ranged: f32,
}

#[derive(Clone, Debug)]
struct PerkEffect {
    value: f32,
    /// (keyword, value, op, or)
    conds: Vec<(u32, f32, u32, bool)>,
}

/// (r892) One perk's critical entry-point effect (a `Q` line, loadout v3+, of entry point 1 CalculateMyCriticalHitChance, 2
/// CalculateMyCriticalHitDamage or 17 ModEnemyCriticalHitChance): its function (1 set, 2 add, 3 multiply), value and conditions.
#[derive(Clone, Debug)]
struct CritEntry {
    ep: u8,
    func: u8,
    value: f32,
    conds: Vec<PerkCond>,
}

/// (r892) A `Q` line's condition as exported (`<func>.<op>.<value>.<p1>.<run on>.<or>`), evaluated by `crit_cond`.
#[derive(Clone, Copy, Debug)]
struct PerkCond {
    func: u16,
    op: u8,
    value: f32,
    p1: u32,
    or: bool,
}

/// (r892) SK_CRIT_PERKS (default on; =0 off): a player's critical takes its perks' entry points 1 and 2 and the struck NPC's 17
/// (docs/re/COMBAT.md "The critical": +0x76F230 applies them to the chance in percent before x 10, and 2 to the CRDT damage);
/// off: the weapon's CRDT and the CriticalChance AV only, as r891.
pub fn crit_perks_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_CRIT_PERKS").map_or(true, |v| v.trim() != "0")) // (r892, 12-20)
}

/// (r892) One `Q` condition on the critical's entry points. The export keeps no PRKC tab, so each function is read where the vanilla
/// critical perks use it: HasPerk (448) on the perk owner's perks, HasKeyword (560) on the weapon (the WeapType keywords, as entry 35's
/// `P` lines), GetPlayerTeammate (453) on the owner (`owner_teammate`: never for a player or a foe). None: a function not ported (the
/// effect is not applied: `crit_perk_entries` counts it).
fn crit_cond(c: &PerkCond, owner_perks: &[u32], kws: &[u32], owner_teammate: bool) -> Option<bool> {
    let v = match c.func {
        448 => owner_perks.contains(&c.p1),
        560 => kws.contains(&c.p1),
        453 => owner_teammate,
        _ => return None,
    } as u8 as f32;
    Some(match c.op {
        0 => v == c.value,
        1 => v != c.value,
        2 => v > c.value,
        3 => v >= c.value,
        4 => v < c.value,
        5 => v <= c.value,
        _ => return None,
    })
}

/// (r892) What a set of perks' critical entries did: effects applied, and those skipped for a condition function not ported.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CritPerks {
    pub applied: u32,
    pub unported: u32,
}

#[derive(Clone, Copy, Debug)]
struct Damage {
    magnitude: f32,
    element: Element,
    second: f32,
    speed: f32,
    radius: f32,
    school: u8,
}

#[derive(Clone, Debug)]
struct Spel {
    cost: f32,
    charge: f32,
    /// (actor value, summed magnitude) of an ability's resistances
    res: Vec<(u8, f32)>,
    damage: Option<Damage>,
}

#[derive(Clone, Debug)]
struct Race {
    mass: f32,
    unarmed_damage: f32,
    unarmed_reach: f32,
    stamina_regen: f32,
    magicka_regen: f32,
    height: [f32; 2],
    spells: Vec<u32>,
    attacks: [Option<AttackData>; 4],
}

#[derive(Clone, Debug)]
struct Npc {
    template: u32,
    flags: u16,
    template_is_list: bool,
    race: u32,
    female: bool,
    height: f32,
    bounds: [i32; 6],
    items: Vec<(u32, u32)>,
    outfit: u32,
    csty: u32,
    attack_race: u32,
    perks: Vec<u32>,
    spells: Vec<u32>,
}

/// The parsed catalog: loadout.txt plus detection.txt (for `autocalc`).
pub struct Catalog<'a> {
    weapons: BTreeMap<u32, Weap>,
    ammo: BTreeMap<u32, f32>,
    armor: BTreeMap<u32, Armo>,
    outfits: BTreeMap<u32, Vec<u32>>,
    item_lists: BTreeMap<u32, List>,
    char_lists: BTreeMap<u32, List>,
    styles: BTreeMap<u32, Csty>,
    perks: BTreeMap<u32, Vec<PerkEffect>>,
    /// (r892) the perks' critical entry points (Q lines of entry points 1, 2, 17)
    crit_entries: BTreeMap<u32, Vec<CritEntry>>,
    spells: BTreeMap<u32, Spel>,
    races: BTreeMap<u32, Race>,
    npcs: BTreeMap<u32, Npc>,
    det: Index<'a>,
}

/// DefaultCombatstyle: what an actor without a combat style uses (assumed; not decompiled here).
pub const DEFAULT_COMBAT_STYLE: u32 = 0x3D;

fn hex(s: &str) -> Option<u32> {
    u32::from_str_radix(s, 16).ok()
}

fn num(s: &str) -> Option<f32> {
    s.parse().ok()
}

fn list<T>(s: &str, f: impl Fn(&str) -> Option<T>) -> Option<Vec<T>> {
    if s == "-" {
        return Some(Vec::new());
    }
    s.split(',').map(f).collect()
}

/// (r892) A `Q` line of entry point 1, 2 or 17 with a set / add / multiply of a plain value; None for any other.
fn crit_entry(k: &BTreeMap<&str, &str>) -> Option<CritEntry> {
    let ep: u8 = k.get("ep")?.parse().ok().filter(|e| matches!(e, 1 | 2 | 17))?;
    let func = match *k.get("fn")? {
        "set" | "1" => 1,
        "add" | "2" => 2,
        "multiply" | "3" => 3,
        _ => return None,
    };
    let value = num(k.get("v")?)?;
    let c = *k.get("c")?;
    let conds = if c == "-" {
        Vec::new()
    } else {
        c.split('+')
            .map(|c| {
                // <func>.<op>.<value>.<p1>.<run on>.<or>: the value may hold a decimal point, so it is what lies between op and p1
                let p: Vec<&str> = c.split('.').collect();
                let n = p.len();
                if n < 6 {
                    return None;
                }
                Some(PerkCond { func: p[0].parse().ok()?, op: p[1].parse().ok()?, value: num(&p[2..n - 3].join("."))?, p1: hex(p[n - 3])?, or: p[n - 1] != "0" })
            })
            .collect::<Option<Vec<_>>>()?
    };
    Some(CritEntry { ep, func, value, conds })
}

fn fields(line: &str) -> BTreeMap<&str, &str> {
    line.split(' ').skip(2).filter_map(|w| w.split_once('=')).collect()
}

fn class_of(n: u8) -> Option<Class> {
    Some(match n {
        0 => Class::Unarmed,
        1 => Class::OneHand,
        2 => Class::Dagger,
        3 => Class::TwoHand,
        4 => Class::Bow,
        5 => Class::Staff,
        _ => return None,
    })
}

fn parse_list(line: &str) -> Option<List> {
    let k = fields(line);
    let entries = list(k.get("e")?, |e| {
        let mut p = e.split(':');
        Some((p.next()?.parse().ok()?, hex(p.next()?)?, p.next()?.parse().ok()?))
    })?;
    Some(List { flags: k.get("flags")?.parse().ok()?, none: k.get("none")?.parse().ok()?, entries })
}

fn parse_attack(s: &str) -> Option<Option<AttackData>> {
    if s == "-" {
        return Some(None);
    }
    let v: Vec<f32> = s.split(':').map(num).collect::<Option<_>>()?;
    // the ATKD fields, then optional ones (8th the knockDown: only the beast races' sprint attacks carry one, RAGDOLL.md
    // 2): a newer export's further fields are read by the loader that knows them and skipped by an older one (the
    // catalog is shared: new fields are optional, the file says its version on a `#` line)
    if v.len() < 7 {
        return None;
    }
    Some(Some(AttackData {
        damage_mult: v[0],
        stamina_mult: v[1],
        stagger: v[2],
        strike_angle: v[3],
        attack_angle: v[4],
        chance: v[5],
        recovery: v[6],
        knockdown: v.get(7).copied().unwrap_or(0.0),
        area_knock: 0.0, // (the R line's `area=` key: Catalog::add)
    }))
}

impl<'a> Catalog<'a> {
    /// Parse `loadout` (loadout.txt) and index `detection` (detection.txt). Err names a malformed record line.
    pub fn new(loadout: &str, detection: &'a str) -> Result<Catalog<'a>, String> {
        let mut c = Catalog {
            weapons: BTreeMap::new(),
            ammo: BTreeMap::new(),
            armor: BTreeMap::new(),
            outfits: BTreeMap::new(),
            item_lists: BTreeMap::new(),
            char_lists: BTreeMap::new(),
            styles: BTreeMap::new(),
            perks: BTreeMap::new(),
            crit_entries: BTreeMap::new(),
            spells: BTreeMap::new(),
            races: BTreeMap::new(),
            npcs: BTreeMap::new(),
            det: Index::new(detection),
        };
        for (i, line) in loadout.lines().enumerate() {
            c.add(line).ok_or_else(|| format!("loadout.txt line {}: {}", i + 1, &line[..line.len().min(120)]))?;
        }
        Ok(c)
    }

    fn add(&mut self, line: &str) -> Option<()> {
        let mut w = line.split(' ');
        let (Some(kind), Some(form)) = (w.next(), w.next().and_then(hex)) else { return Some(()) };
        let k = fields(line);
        let get = |n: &str| k.get(n).copied();
        let f = |n: &str| get(n).and_then(num);
        match kind {
            "W" => {
                self.weapons.insert(
                    form,
                    Weap {
                        class: class_of(get("class")?.parse().ok()?)?,
                        damage: f("dmg")?,
                        reach: f("reach")?,
                        speed: f("speed")?,
                        stagger: f("stagger")?,
                        weight: f("weight")?,
                        skill: get("skill")?.parse().ok()?,
                        keywords: list(get("kw")?, hex)?,
                        crit: f("crit").unwrap_or(0.0),
                        crit_mult: f("critmult").unwrap_or(-1.0),
                    },
                );
            }
            "M" => {
                self.ammo.insert(form, f("dmg")?);
            }
            "A" => {
                self.armor.insert(form, Armo { biped: get("biped")?.parse().ok()?, rating: f("rating")?, kind: *get("kind")?.as_bytes().first()? });
            }
            "O" => {
                self.outfits.insert(form, list(get("items")?, hex)?);
            }
            "I" => {
                self.item_lists.insert(form, parse_list(line)?);
            }
            "N" => {
                self.char_lists.insert(form, parse_list(line)?);
            }
            "C" => {
                let style = Style {
                    offensive: f("off")?,
                    defensive: f("def")?,
                    attack_staggered_mult: f("astag")?,
                    power_attack_staggered_mult: f("pastag")?,
                    bash_mult: f("bash")?,
                    bash_recoil_mult: f("brecoil")?,
                    bash_attack_mult: f("battack")?,
                    bash_power_attack_mult: f("bpower")?,
                    circle_mult: f("circle")?,
                    fallback_mult: f("fallback")?,
                    power_attack_blocking_mult: f("pblock")?,
                    special_attack_mult: f("special")?,
                    // CSLR strafe mult (a catalogue exported before it has none: the default)
                    strafe_mult: f("strafe").unwrap_or(crate::combat::DEFAULT_STRAFE_MULT),
                };
                self.styles.insert(form, Csty { style, melee: f("smelee")?, ranged: f("sranged")? });
            }
            "P" => {
                let effects = list(get("e")?, |e| {
                    let (v, cs) = e.split_once('/')?;
                    let conds = if cs == "-" {
                        Vec::new()
                    } else {
                        cs.split('+')
                            .map(|c| {
                                let mut p = c.split('.');
                                // the value is written with a decimal point ("1" or "0.5"): re-join its pieces
                                let kw = hex(p.next()?)?;
                                let rest: Vec<&str> = p.collect();
                                let (or, op) = (rest.last()?.parse::<u32>().ok()? != 0, rest.get(rest.len().checked_sub(2)?)?.parse().ok()?);
                                let val = num(&rest[..rest.len() - 2].join("."))?;
                                Some((kw, val, op, or))
                            })
                            .collect::<Option<_>>()?
                    };
                    Some(PerkEffect { value: num(v)?, conds })
                })?;
                self.perks.insert(form, effects);
            }
            "Q" => {
                // (r892) only the critical's entry points; any other Q line (or a value this reader does not take) is skipped, as before
                if let Some(e) = crit_entry(&k) {
                    self.crit_entries.entry(form).or_default().push(e);
                }
            }
            "S" => {
                let res = list(get("res")?, |r| {
                    let (a, v) = r.split_once(':')?;
                    Some((a.parse().ok()?, num(v)?))
                })?;
                let damage = match get("dmg")? {
                    "-" => None,
                    d => {
                        let v: Vec<&str> = d.split(':').collect();
                        if v.len() != 6 {
                            return None;
                        }
                        let element = match v[1] {
                            "1" => Element::Fire,
                            "2" => Element::Frost,
                            "3" => Element::Shock,
                            _ => Element::None,
                        };
                        Some(Damage { magnitude: num(v[0])?, element, second: num(v[2])?, speed: num(v[3])?, radius: num(v[4])?, school: v[5].parse::<i32>().ok()?.clamp(0, 255) as u8 })
                    }
                };
                self.spells.insert(form, Spel { cost: f("cost")?, charge: f("charge")?, res, damage });
            }
            "R" => {
                let mut a: Vec<Option<AttackData>> = get("atk")?.split(',').map(parse_attack).collect::<Option<_>>()?;
                // v2: each slot's spell knock-down (the magic area explosion's: docs/re/RAGDOLL.md 2), when the race has one
                if let Some(area) = get("area") {
                    for (slot, v) in a.iter_mut().zip(area.split(',')) {
                        if let (Some(at), Some(x)) = (slot.as_mut(), num(v)) {
                            at.area_knock = x;
                        }
                    }
                }
                self.races.insert(
                    form,
                    Race {
                        mass: f("mass")?,
                        unarmed_damage: f("udmg")?,
                        unarmed_reach: f("ureach")?,
                        stamina_regen: f("sregen")?,
                        magicka_regen: f("mregen")?,
                        height: [f("hm")?, f("hf")?],
                        spells: list(get("spells")?, hex)?,
                        attacks: a.try_into().ok()?,
                    },
                );
            }
            "T" => {
                let b: Vec<i32> = get("bounds")?.split(',').map(|x| x.parse().ok()).collect::<Option<_>>()?;
                self.npcs.insert(
                    form,
                    Npc {
                        template: hex(get("tpl")?)?,
                        flags: get("flags")?.parse().ok()?,
                        template_is_list: get("tplist")? == "1",
                        race: hex(get("race")?)?,
                        female: get("female")? == "1",
                        height: f("height")?,
                        bounds: b.try_into().ok()?,
                        items: list(get("items")?, |i| {
                            let (r, n) = i.split_once(':')?;
                            Some((hex(r)?, n.parse().ok()?))
                        })?,
                        outfit: hex(get("outfit")?)?,
                        csty: hex(get("csty")?)?,
                        attack_race: hex(get("attack_race")?)?,
                        perks: list(get("perks")?, hex)?,
                        spells: list(get("spells")?, hex)?,
                    },
                );
            }
            _ => {}
        }
        Some(())
    }

    /// Every NPC_ the catalog has, in form order.
    pub fn npcs(&self) -> impl Iterator<Item = u32> + '_ {
        self.npcs.keys().copied()
    }

    /// (r887) The weapon record `form` as a hand's `Weapon`, at the wielder's skills (actor values 6..23 in order, OneHanded first):
    /// the server's damage for a player's blow with the weapon in its other hand (a player's `Stats` carry the right hand's).
    pub fn weapon(&self, form: u32, skills: &[f32; 18]) -> Option<Weapon> {
        let w = self.weapons.get(&form)?;
        let av = if (6..=23).contains(&w.skill) { w.skill } else { 6 };
        Some(Weapon { form, class: w.class, damage: w.damage, reach: w.reach, speed: w.speed, stagger: w.stagger, weight: w.weight, skill: skills[(av - 6) as usize] })
    }

    /// (r891) The critical a player's blow with weapon record `form` rolls (docs/re/COMBAT.md "The critical"): its chance in per mille
    /// (`blow::crit_chance_permille`: an untempered weapon, condition index 1, x the attacker's CriticalChance AV `crit_av` x the CRDT
    /// % mult) and its damage (the CRDT's), before the perks (r892: `player_crit_with_perks`, `enemy_crit_chance`). None: no such weapon record. A catalogue before
    /// v4 (no CRDT): (0, 0), no critical, as before r891.
    pub fn weapon_crit(&self, form: u32, crit_av: f32) -> Option<(f32, f32)> {
        let w = self.weapons.get(&form)?;
        if w.crit_mult < 0.0 && w.crit == 0.0 {
            return Some((0.0, 0.0));
        }
        let h2h = w.class == Class::Unarmed;
        Some((super::blow::crit_chance_permille(h2h, 1, crit_av, w.crit_mult), w.crit))
    }

    /// (r892, SK_CRIT_PERKS) Entry point `ep` (1, 2 or 17) of the perks `owner_perks` applied to `value`, for a blow with weapon
    /// record `weapon` (its keywords for HasKeyword); `owner_teammate`: the perk owner is a player's teammate. The engine's
    /// ApplyPerkEntries (se23073): each perk's matching effects in order, set / add / multiply on the value. The conditions: the
    /// AND of the non-OR ones and, when any is OR, at least one OR one (as entry 35's `perk_damage_mult`).
    pub fn crit_perk_entries(&self, ep: u8, owner_perks: &[u32], weapon: u32, owner_teammate: bool, value: f32) -> (f32, CritPerks) {
        let kws: &[u32] = self.weapons.get(&weapon).map_or(&[], |w| &w.keywords);
        let mut v = value;
        let mut n = CritPerks::default();
        for p in owner_perks {
            for e in self.crit_entries.get(p).map_or(&[][..], |v| &v[..]).iter().filter(|e| e.ep == ep) {
                let (mut ok, mut any_or, mut res_or, mut unported) = (true, false, false, false);
                for c in &e.conds {
                    match crit_cond(c, owner_perks, kws, owner_teammate) {
                        None => unported = true,
                        Some(r) if c.or => (any_or, res_or) = (true, res_or | r),
                        Some(r) => ok &= r,
                    }
                }
                if unported {
                    n.unported += 1;
                    continue;
                }
                if ok && (!any_or || res_or) {
                    v = match e.func {
                        1 => e.value,
                        2 => v + e.value,
                        _ => v * e.value,
                    };
                    n.applied += 1;
                }
            }
        }
        (v, n)
    }

    /// (r892, SK_CRIT_PERKS) The critical of a player's blow with `weapon` after its perks (entries 1 and 2): `crit` is
    /// `weapon_crit`'s (chance per mille, damage). The engine applies entry 1 to the chance in percent (before x 10).
    pub fn player_crit_with_perks(&self, crit: (f32, f32), perks: &[u32], weapon: u32) -> ((f32, f32), CritPerks) {
        self.crit_with_perks(crit_perks_on(), crit, perks, weapon)
    }

    fn crit_with_perks(&self, on: bool, crit: (f32, f32), perks: &[u32], weapon: u32) -> ((f32, f32), CritPerks) {
        if !on {
            return (crit, CritPerks::default());
        }
        let (pct, a) = self.crit_perk_entries(1, perks, weapon, false, crit.0 / 10.0);
        let (dmg, b) = self.crit_perk_entries(2, perks, weapon, false, crit.1);
        ((pct.max(0.0) * 10.0, dmg), CritPerks { applied: a.applied + b.applied, unported: a.unported + b.unported })
    }

    /// (r892, SK_CRIT_PERKS) Entry 17 (ModEnemyCriticalHitChance) of the struck NPC record `target_base`'s perks on a chance per
    /// mille (the engine applies it after entry 1, in percent). Unchanged when the record is not in the catalogue or the switch is off.
    pub fn enemy_crit_chance(&self, permille: f32, target_base: u32, weapon: u32) -> f32 {
        let Some(n) = self.npcs.get(&target_base).filter(|_| crit_perks_on()) else { return permille };
        (self.crit_perk_entries(17, &n.perks, weapon, false, permille / 10.0).0).max(0.0) * 10.0
    }

    pub fn is_weapon(&self, form: u32) -> bool {
        self.weapons.contains_key(&form)
    }

    pub fn has_npc(&self, form: u32) -> bool {
        self.npcs.contains_key(&form)
    }

    /// (r562) Every leveled character list: list -> its entries' forms in order (assault.rs `with_char_lists`).
    pub fn char_list_members(&self) -> BTreeMap<u32, Vec<u32>> {
        self.char_lists.iter().map(|(&l, v)| (l, v.entries.iter().map(|e| e.1).collect())).collect()
    }

    /// (mq-run round 130) The leveled character list an NPC_ takes its template from (TPLT naming an LVLN): Some for a placed
    /// leveled actor's base (every placed ACHR's base is an NPC_; the leveled ones carry the list as their template), None otherwise.
    /// (r855) How many of `item` an NPC base's own container (CNTO) holds, its inventory template's when it takes it from one (ACBS
    /// "use inventory"). None: not knowable here: no record, a leveled template (a roll), or a leveled item list that may give it.
    pub fn base_item_count(&self, npc: u32, item: u32) -> Option<u32> {
        let mut form = npc;
        for _ in 0..16 {
            let n = self.npcs.get(&form)?;
            if n.template != 0 && n.flags & crate::ai::autocalc::use_template::INVENTORY != 0 {
                if n.template_is_list {
                    return None;
                }
                form = n.template;
                continue;
            }
            let mut count = 0;
            for &(i, c) in &n.items {
                if i == item {
                    count += c;
                } else if self.item_lists.contains_key(&i) && self.list_may_give(i, item, 0) {
                    return None;
                }
            }
            return Some(count);
        }
        None
    }

    fn list_may_give(&self, list: u32, item: u32, depth: u32) -> bool {
        depth > 16 || self.item_lists.get(&list).is_some_and(|l| l.entries.iter().any(|&(_, r, _)| r == item || self.list_may_give(r, item, depth + 1)))
    }

    /// The leveled list `npc` is rolled from: its template when that is a list, else (r862) its template NPC's, down the chain (at most
    /// 8 records), as the engine resolves a template chain that ends in a leveled list. Bleak Falls' draugr 00038E5F: base 000C3B26 ->
    /// NPC 000A6851 -> list 000A6844; one level deep it was never rolled, so its factions (GetInFaction in DefaultMasterPackage's
    /// Sandbox node) were nobody's.
    pub fn leveled_template(&self, npc: u32) -> Option<u32> {
        let mut at = npc;
        for _ in 0..8 {
            let n = self.npcs.get(&at).filter(|n| n.template != 0)?;
            if n.template_is_list {
                return Some(n.template);
            }
            at = n.template;
        }
        None
    }
}

// ---- the deterministic rolls ----

struct Roller {
    seed: u64,
    npc: u32,
    n: u32,
}

impl Roller {
    /// A number below `bound` (> 0): the next counter roll.
    fn below(&mut self, bound: u32) -> u32 {
        let r = roll(self.seed, self.npc, stream::LOOT, 0, self.n);
        self.n += 1;
        (r % bound.max(1) as u64) as u32
    }
}

/// The entries a leveled list can give at `level`. NOT DECOMPILED (COMBAT.md has no leveled-list section; the rule is
/// the Python port's `lvl_eligible` and UESP's): flag 0x1 ("calculate from all levels <= the PC's level") makes every
/// entry at or below `level` eligible, otherwise only those at the highest entry level at or below it.
fn eligible(l: &List, level: u32) -> Vec<(u32, u32, u32)> {
    let ents: Vec<_> = l.entries.iter().copied().filter(|e| e.0 <= level).collect();
    if ents.is_empty() || l.flags & 0x1 != 0 {
        return ents;
    }
    let top = ents.iter().map(|e| e.0).max().unwrap_or(0);
    ents.into_iter().filter(|e| e.0 == top).collect()
}

const MAX_DEPTH: u32 = 8;

/// A leveled item list, an outfit or an item, rolled into `out` as (form, count). NOT DECOMPILED: flag 0x4 gives every
/// eligible entry; flag 0x2 rolls once for each of `count` (each entry then counts as written), otherwise one roll
/// and the count multiplies; the none chance is a percentage; the roll is the deterministic counter.
fn expand(cat: &Catalog, r: &mut Roller, level: u32, form: u32, count: u32, depth: u32, out: &mut Vec<(u32, u32)>) {
    if depth > MAX_DEPTH {
        return;
    }
    if let Some(items) = cat.outfits.get(&form) {
        for &i in items {
            expand(cat, r, level, i, 1, depth + 1, out);
        }
        return;
    }
    let Some(l) = cat.item_lists.get(&form) else {
        out.push((form, count.max(1)));
        return;
    };
    let each = l.flags & 0x2 != 0;
    let (rolls, mult) = if each { (count.max(1), 1) } else { (1, count.max(1)) };
    for _ in 0..rolls {
        if l.none > 0 && r.below(100) < l.none {
            continue;
        }
        let ents = eligible(l, level);
        if ents.is_empty() {
            continue;
        }
        if l.flags & 0x4 != 0 {
            for e in ents {
                expand(cat, r, level, e.1, e.2.max(1) * mult, depth + 1, out);
            }
        } else {
            let e = ents[r.below(ents.len() as u32) as usize];
            expand(cat, r, level, e.1, e.2.max(1) * mult, depth + 1, out);
        }
    }
}

/// The character a leveled character list (LVLN) gives at `level`: a pure function of the list, the seed and the
/// stream's NPC, so the template resolution and the stats resolution agree. None when the list gives nothing.
fn pick_character(cat: &Catalog, form: u32, level: u32, seed: u64, stream_npc: u32, depth: u32) -> Option<u32> {
    if cat.npcs.contains_key(&form) {
        return Some(form);
    }
    let l = cat.char_lists.get(&form)?;
    if depth > MAX_DEPTH {
        return None;
    }
    if l.none > 0 && roll(seed, stream_npc, stream::LOOT, 0, 0x4000_0000 | form) % 100 < l.none as u64 {
        return None;
    }
    let ents = eligible(l, level);
    if ents.is_empty() {
        return None;
    }
    let e = if l.flags & 0x4 != 0 {
        ents[0]
    } else {
        ents[(roll(seed, stream_npc, stream::LOOT, 0, 0x8000_0000 | form) % ents.len() as u64) as usize]
    };
    pick_character(cat, e.1, level, seed, stream_npc, depth + 1)
}

/// (mq-run round 130) The NPC_ a leveled character list gives at `level` for the stream `stream` (the server rolls a placed
/// leveled reference with the campaign's seed and the reference's id as the stream): the same rule `load` uses (`eligible`, the
/// none chance, LVLN-in-LVLN), a pure function of its inputs. None when the list gives nothing (its none chance) or is unknown.
pub fn pick_leveled(cat: &Catalog, list: u32, level: u32, seed: u64, stream: u32) -> Option<u32> {
    pick_character(cat, list, level.clamp(1, 1000), seed, stream, 0).filter(|f| cat.npcs.contains_key(f))
}

// ---- resolving the NPC ----

/// The fields the template flags copy, resolved down the template chain (`CopyFromTemplateForms`: a template that has
/// its own template is resolved first).
#[derive(Clone, Debug)]
struct Fields {
    race: u32,
    female: bool,
    height: f32,
    items: Vec<(u32, u32)>,
    outfit: u32,
    csty: u32,
    attack_race: u32,
    spells: Vec<u32>,
}

fn resolve_fields(cat: &Catalog, form: u32, party: u32, seed: u64, stream_npc: u32, depth: u32) -> Option<Fields> {
    let n = cat.npcs.get(&form)?;
    let mut f = Fields { race: n.race, female: n.female, height: n.height, items: n.items.clone(), outfit: n.outfit, csty: n.csty, attack_race: n.attack_race, spells: n.spells.clone() };
    let groups = autocalc::use_template::TRAITS | autocalc::use_template::SPELLS | autocalc::use_template::AI_DATA | autocalc::use_template::INVENTORY | autocalc::use_template::ATTACK_DATA;
    if n.template != 0 && n.flags & groups != 0 && depth < 16 {
        let t = if n.template_is_list { pick_character(cat, n.template, party, seed, stream_npc, 0) } else { Some(n.template) };
        if let Some(t) = t.filter(|t| cat.npcs.contains_key(t)) {
            let tf = resolve_fields(cat, t, party, seed, stream_npc, depth + 1)?;
            if n.flags & autocalc::use_template::TRAITS != 0 {
                f.race = tf.race;
                f.female = tf.female;
                f.height = tf.height;
            }
            if n.flags & autocalc::use_template::SPELLS != 0 {
                f.spells = tf.spells;
            }
            if n.flags & autocalc::use_template::AI_DATA != 0 {
                f.csty = tf.csty;
            }
            if n.flags & autocalc::use_template::INVENTORY != 0 {
                f.items = tf.items;
                f.outfit = tf.outfit;
            }
            if n.flags & autocalc::use_template::ATTACK_DATA != 0 && tf.attack_race != 0 {
                f.attack_race = tf.attack_race;
            }
        }
    }
    Some(f)
}

/// The armour slots the worn-piece choice considers (the Python port's ARMOR_SLOTS: head, body, hands, forearms, amulet,
/// ring, feet, calves, shield, circlet).
const ARMOR_SLOTS: u32 = 0x1 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x100 | 0x200 | 0x1000;
const SHIELD_SLOT: u32 = 0x200;
const HEAVY_ARMOR: u8 = 11;
const LIGHT_ARMOR: u8 = 12;
const BLOCK: u8 = 9;

/// One piece's rating with the wearer's armour skill (NPC: fArmorRatingMax 2.5). NOT DECOMPILED (the UESP formula, as
/// `Rules.armor_piece_rating`): ceil(base x (1 + (max - 1) x skill / 100)), in f64 with a 1e-9 allowance so 20 x 1.3 stays 26.
fn piece_rating(base: f32, skill: f32) -> f32 {
    let s = skill.clamp(0.0, 100.0) as f64;
    let top = ARMOR_RATING_MAX as f64;
    let base_factor = ARMOR_RATING_BASE as f64;
    (base as f64 * ((top - base_factor) * s / 100.0 + base_factor) - 1e-9).ceil() as f32
}

/// Perk entry point 35 (ModAttackDamage) multiply effects for a weapon with keywords `kws` (combat_rules.
/// attack_damage_perk_mult): an effect with a condition other than a weapon-type keyword test was left out by the export.
fn perk_damage_mult(cat: &Catalog, perks: &[u32], kws: &[u32]) -> f32 {
    let mut damage_mult = 1.0f32;
    for p in perks {
        for e in cat.perks.get(p).map_or(&[][..], |v| &v[..]) {
            let (mut ok, mut any_or, mut res_or) = (true, false, false);
            for &(kw, value, op, or) in &e.conds {
                let has = if kws.contains(&kw) { 1.0f32 } else { 0.0 };
                let res = if op == 0 { has == value } else { has != value };
                if or {
                    any_or = true;
                    res_or |= res;
                } else {
                    ok &= res;
                }
            }
            if ok && (!any_or || res_or) {
                damage_mult *= e.value;
            }
        }
    }
    damage_mult
}

/// Resistances from abilities (magic 44, fire 41, frost 43, shock 42), summed.
fn resists<'b>(cat: &Catalog, spells: impl Iterator<Item = &'b u32>) -> [f32; 4] {
    let mut resist = [0.0f32; 4];
    for s in spells {
        for &(av, v) in cat.spells.get(s).map_or(&[][..], |s| &s.res[..]) {
            let i = match av {
                44 => 0,
                41 => 1,
                43 => 2,
                42 => 3,
                _ => continue,
            };
            resist[i] += v;
        }
    }
    resist
}

impl Catalog<'_> {
    /// (r971) A spell record's cost (SPIT).
    pub fn spell_cost(&self, form: u32) -> Option<f32> {
        self.spells.get(&form).map(|s| s.cost)
    }

    /// (r971) An aimed fire-and-forget damage spell as a caster with these skills throws it, whether or not a hand holds it now.
    pub fn damage_spell(&self, form: u32, skill: &dyn Fn(u8) -> f32) -> Option<Spell> {
        hand_spell(self, form, skill)
    }
}

/// An aimed damage spell in a hand (None: not one the sim ports).
fn hand_spell(cat: &Catalog, form: u32, skill: &dyn Fn(u8) -> f32) -> Option<Spell> {
    let sp = cat.spells.get(&form)?;
    let d = sp.damage?;
    Some(Spell {
        form,
        cost: sp.cost,
        skill: if (6..=23).contains(&d.school) { skill(d.school) } else { 0.0 },
        charge: sp.charge,
        magnitude: d.magnitude,
        element: d.element,
        second_weight: d.second,
        speed: d.speed.max(1.0),
        radius: d.radius,
    })
}

/// A player's equipment as its game reports it (the `pfighter` report, simhost.rs), in the server's load order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlayerGear {
    /// the maxima (the player's permanent actor values: its level-ups are its own)
    pub health: f32,
    pub magicka: f32,
    pub stamina: f32,
    /// the right hand's weapon (0: none), the left hand's object (a weapon, a shield or 0), the hands' spells (0: none)
    pub right: u32,
    pub left: u32,
    pub right_spell: u32,
    pub left_spell: u32,
    /// the known or equipped spells (the hands take the first two aimed damage ones when the hands' own aren't given)
    pub spells: Vec<u32>,
    /// the worn armour pieces (the shield too, when worn)
    pub armor: Vec<u32>,
    /// the equipped arrows (0: none)
    pub ammo: u32,
    /// the player's perks
    pub perks: Vec<u32>,
    /// the known shouts and their usable words, ShoutRecoveryMult
    pub shouts: Vec<(u32, u8)>,
    pub shout_recovery_mult: f32,
    /// the game's difficulty (0..5) and the player reference's own scale
    pub difficulty: u8,
    pub scale: f32,
    /// (r891, `pfighter crit=`) the player's CriticalChance actor value (0: not reported, no critical)
    pub crit_av: f32,
}

/// The player's `Stats` from its gear, its 18 skills (actor values 6..23 in order: OneHanded first), its race and sex,
/// by the same records and rules as an NPC's (`load_full`): the weapon's numbers, the worn pieces' ratings after their
/// armour skill, the shield, the arrows, the perks' ModAttackDamage for the weapon, aimed damage spells in the hands, the
/// race's attack data, regeneration, unarmed damage and reach, mass and height, the race's abilities' resistances; the
/// maxima, difficulty and shouts as reported. None when the race is not in the catalog. (Player-only perks are in the
/// catalog only as far as the export has them: it writes the perks NPCs use.)
pub fn player_stats(cat: &Catalog, gear: &PlayerGear, skills: &[f32; 18], race: u32, female: bool) -> Option<Stats> {
    let race_rec = cat.races.get(&race)?;
    let skill = |av: u8| if (6..=23).contains(&av) { skills[(av - 6) as usize] } else { 0.0 };
    let (mut armor_rating, mut armor_pieces, mut shield) = (0.0f32, 0u8, 0.0f32);
    let mut pieces: Vec<u32> = gear.armor.clone();
    if gear.left != 0 && cat.armor.contains_key(&gear.left) {
        pieces.push(gear.left);
    }
    pieces.sort_unstable();
    pieces.dedup();
    for form in &pieces {
        let Some(a) = cat.armor.get(form) else { continue };
        if a.biped & SHIELD_SLOT != 0 {
            shield = a.rating;
            continue;
        }
        let sk = match a.kind {
            b'L' => skill(LIGHT_ARMOR),
            b'H' => skill(HEAVY_ARMOR),
            _ => 0.0,
        };
        let rating = piece_rating(a.rating, sk);
        if rating > 0.0 {
            armor_rating += rating;
            armor_pieces = armor_pieces.saturating_add(1);
        }
    }
    let weapon = match cat.weapons.get(&gear.right) {
        Some(w) => {
            let wskill = if (6..=23).contains(&w.skill) { skill(w.skill) } else { skill(6) };
            Weapon { form: gear.right, class: w.class, damage: w.damage, reach: w.reach, speed: w.speed, stagger: w.stagger, weight: w.weight, skill: wskill }
        }
        None => Weapon { form: 0x1F4, class: Class::Unarmed, damage: 0.0, reach: 1.0, speed: 1.0, stagger: 0.0, weight: 0.0, skill: skill(6) },
    };
    let kws: &[u32] = cat.weapons.get(&gear.right).map_or(&[], |w| &w.keywords);
    let mut attacks = HUMANOID_ATTACKS;
    for (a, r) in attacks.iter_mut().zip(race_rec.attacks.iter()) {
        if let Some(d) = r {
            *a = *d;
        }
    }
    let scale = race_rec.height[female as usize] * if gear.scale > 0.0 { gear.scale } else { 1.0 };
    let mut spells = [NO_SPELL; 2];
    for (hand, form) in [gear.right_spell, gear.left_spell].into_iter().enumerate() {
        if let Some(sp) = hand_spell(cat, form, &skill) {
            spells[hand] = sp;
        }
    }
    if gear.right_spell == 0 && gear.left_spell == 0 {
        for (hand, sp) in gear.spells.iter().filter_map(|f| hand_spell(cat, *f, &skill)).take(2).enumerate() {
            spells[hand] = sp;
        }
    }
    let mut shouts = super::shouts::Shouts::NONE;
    for &(f, n) in gear.shouts.iter().filter(|s| s.1 > 0) {
        if !shouts.set(f, n.min(3)) {
            break;
        }
    }
    shouts.recovery_mult = gear.shout_recovery_mult;
    Some(Stats {
        health: gear.health,
        stamina: gear.stamina.max(0.0),
        magicka: gear.magicka.max(0.0),
        stamina_regen: race_rec.stamina_regen,
        magicka_regen: race_rec.magicka_regen,
        weapon,
        unarmed_damage: race_rec.unarmed_damage,
        unarmed_reach: race_rec.unarmed_reach,
        armor_rating,
        armor_pieces,
        shield,
        block: skill(BLOCK),
        mass: race_rec.mass,
        scale,
        ref_scale: 1.0,
        // the human bound's max y (COMBAT.md "Radii": a player's OBND is the race skeleton's)
        radius: 14.0 * scale,
        damage_mult: perk_damage_mult(cat, &gear.perks, kws),
        difficulty: gear.difficulty.min(5),
        attacks,
        style: NEUTRAL_STYLE,
        spells,
        resist: resists(cat, race_rec.spells.iter()),
        ammo_damage: if weapon.class == Class::Bow { cat.ammo.get(&gear.ammo).copied().unwrap_or(0.0) } else { 0.0 },
        ammo_speed: 3600.0,
        ammo_radius: 0.5,
        // (r891) the right hand's weapon's critical (its CRDT, the player's CriticalChance AV): `Catalog::weapon_crit`
        // (r892) then its perks' entries 1 and 2 (SK_CRIT_PERKS)
        crit_chance: cat.weapon_crit(gear.right, gear.crit_av).map_or(0.0, |c| cat.player_crit_with_perks(c, &gear.perks, gear.right).0 .0),
        crit_damage: cat.weapon_crit(gear.right, gear.crit_av).map_or(0.0, |c| cat.player_crit_with_perks(c, &gear.perks, gear.right).0 .1),
        shouts,
        kept: false,
    })
}

/// Everything `load_full` worked out, for tests and tools; `stats` is what `load` returns.
#[derive(Clone, Debug)]
pub struct Loadout {
    pub stats: Stats,
    /// the NPC_ the stats are of (the leaf when asked for a leveled character)
    pub npc: u32,
    /// the NPC's level at the party's level
    pub level: u32,
    /// the pieces worn, shield included, and the weapon form (0 unarmed)
    pub worn: Vec<u32>,
    pub weapon: u32,
    /// (r996) the AMMO its bow shoots, the one `stats.ammo_damage` is of (0: no bow, or a bow and no arrows carried)
    pub ammo: u32,
    /// (r936) its record's spells and shouts, templates and leveled picks resolved (a dragon's breath: airfight.rs)
    pub spells: Vec<u32>,
}

/// The `Stats` for NPC `npc` (an NPC_, or a leveled character list) at `party_level` (see `party_level`).
pub fn load(cat: &Catalog, npc: u32, party_level: u32, seed: u64) -> Option<Stats> {
    load_full(cat, npc, party_level, seed).map(|l| l.stats)
}

pub fn load_full(cat: &Catalog, requested: u32, party_level: u32, seed: u64) -> Option<Loadout> {
    let party = party_level.clamp(1, 1000);
    let npc = pick_character(cat, requested, party, seed, requested, 0)?;
    let pl = party as u16;
    let leveled = |l: u32| pick_character(cat, l, party, seed, requested, 0);
    let (rec, ac) = autocalc::resolve(npc, &cat.det, pl, &leveled, &ENGINE)?;
    let level = (autocalc::level(&rec.acbs, pl) as u32).max(1);
    let fl = resolve_fields(cat, npc, party, seed, requested, 0)?;
    let own = cat.npcs.get(&npc)?;
    let race = cat.races.get(&fl.race)?;
    if ac.health <= 0 {
        // a record with no health (a voice-type dummy, an unused base) is not an actor that can fight
        return None;
    }
    let skill = |av: u8| ac.skill(av) as f32;

    // gear: the inventory, then the default outfit; leveled lists rolled at the NPC's level
    let mut r = Roller { seed, npc: requested, n: 0 };
    let mut flat: Vec<(u32, u32)> = Vec::new();
    for &(form, count) in &fl.items {
        expand(cat, &mut r, level, form, count, 0, &mut flat);
    }
    if fl.outfit != 0 {
        expand(cat, &mut r, level, fl.outfit, 1, 0, &mut flat);
    }
    let mut weapons: Vec<u32> = flat.iter().map(|e| e.0).filter(|f| cat.weapons.contains_key(f)).collect();
    weapons.sort_unstable();
    weapons.dedup();
    let mut armors: Vec<u32> = flat.iter().map(|e| e.0).filter(|f| cat.armor.contains_key(f)).collect();
    armors.sort_unstable();
    armors.dedup();
    // (r996) which arrow: the engine makes one item of each (bow, ammo) pair carried and uses the best hit damage (docs/re/COMBAT.md "Which
    // arrow an NPC shoots"), so the best AMMO carried; the lower form on a tie. None carried: no pair, no arrow (0).
    let best = flat.iter().filter_map(|e| cat.ammo.get(&e.0).map(|&d| (d, e.0))).max_by(|a, b| a.0.total_cmp(&b.0).then(b.1.cmp(&a.1)));
    let best_ammo = best.map_or(0.0, |a| a.0.max(0.0));

    // worn armour: highest-rated first, then the lower form; a piece overlapping a worn one is left in the pack
    let rated = |form: u32| -> f32 {
        let a = &cat.armor[&form];
        let sk = match a.kind {
            b'L' => skill(LIGHT_ARMOR),
            b'H' => skill(HEAVY_ARMOR),
            _ => 0.0,
        };
        piece_rating(a.rating, sk)
    };
    let mut order: Vec<(f32, u32)> = armors.iter().map(|&f| (rated(f), f)).collect();
    order.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let (mut worn, mut used) = (Vec::new(), 0u32);
    for (_, form) in &order {
        let bf = cat.armor[form].biped & ARMOR_SLOTS;
        if bf != 0 && used & bf == 0 {
            worn.push(*form);
            used |= bf;
        }
    }
    let (mut armor_rating, mut armor_pieces, mut shield) = (0.0f32, 0u8, 0.0f32);
    for &form in &worn {
        let a = &cat.armor[&form];
        if a.biped & SHIELD_SLOT != 0 {
            // the shield's own rating, as the presets have it (ArmorIronShield 20)
            shield = a.rating;
        } else {
            let rating = rated(form);
            // which pieces fArmorBaseFactor counts is not decompiled: a worn piece with a rating
            if rating > 0.0 {
                armor_rating += rating;
                armor_pieces = armor_pieces.saturating_add(1);
            }
        }
    }

    // the combat style
    let csty = cat.styles.get(&fl.csty).or_else(|| cat.styles.get(&DEFAULT_COMBAT_STYLE));
    let style = csty.map_or(NEUTRAL_STYLE, |c| c.style);

    // the primary weapon: the best melee one, a bow when the style scores ranged above melee or there is no melee
    // weapon, a staff last (the Python port's resolve_gear)
    let pick = |pred: &dyn Fn(Class) -> bool| -> Option<u32> {
        weapons.iter().copied().filter(|f| pred(cat.weapons[f].class)).max_by(|&a, &b| cat.weapons[&a].damage.total_cmp(&cat.weapons[&b].damage).then(a.cmp(&b)))
    };
    let melee = pick(&|c| matches!(c, Class::OneHand | Class::Dagger | Class::TwoHand));
    let bow = pick(&|c| c == Class::Bow);
    let staff = pick(&|c| c == Class::Staff);
    let prefer_ranged = csty.is_some_and(|c| c.ranged > c.melee);
    let primary = if bow.is_some() && (prefer_ranged || melee.is_none()) { bow } else { melee.or(staff) };
    let weapon = match primary {
        Some(f) => {
            let w = &cat.weapons[&f];
            let wskill = if (6..=23).contains(&w.skill) { skill(w.skill) } else { skill(6) };
            Weapon { form: f, class: w.class, damage: w.damage, reach: w.reach, speed: w.speed, stagger: w.stagger, weight: w.weight, skill: wskill }
        }
        None => Weapon { form: 0x1F4, class: Class::Unarmed, damage: 0.0, reach: 1.0, speed: 1.0, stagger: 0.0, weight: 0.0, skill: skill(6) },
    };

    // perk entry point 35 (ModAttackDamage) multiply effects for this weapon (combat_rules.attack_damage_perk_mult):
    // an effect with a condition other than a weapon-type keyword test was left out by the export
    let kws: &[u32] = primary.map_or(&[], |f| &cat.weapons[&f].keywords);
    let damage_mult = perk_damage_mult(cat, &own.perks, kws);

    // the race's attack data (the attack race's when the NPC has one): light, power, bash, power bash
    let arace = if fl.attack_race != 0 { cat.races.get(&fl.attack_race).unwrap_or(race) } else { race };
    let mut attacks = HUMANOID_ATTACKS;
    for (a, r) in attacks.iter_mut().zip(arace.attacks.iter()) {
        if let Some(d) = r {
            *a = *d;
        }
    }

    // scale and radius (COMBAT.md "Radii": the base object's OBND max y x scale, the skeleton's 14 when empty)
    let scale = race.height[fl.female as usize] * fl.height;
    let b = own.bounds;
    let radius = if b[4] - b[1] > 0 { b[4] as f32 * scale } else { 14.0 * scale };

    // spells: the NPC's, aimed single-target damage ones into the hands (best magnitude first); resistances from the
    // abilities of the race and the NPC
    let mut spells = [NO_SPELL; 2];
    let mut cands: Vec<(f32, u32)> = Vec::new();
    for s in &fl.spells {
        if let Some(d) = cat.spells.get(s).and_then(|s| s.damage) {
            if !cands.iter().any(|c| c.1 == *s) {
                cands.push((d.magnitude, *s));
            }
        }
    }
    cands.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    for (hand, (_, form)) in cands.iter().take(2).enumerate() {
        spells[hand] = hand_spell(cat, *form, &skill)?;
    }
    let resist = resists(cat, race.spells.iter().chain(fl.spells.iter()));

    let stats = Stats {
        health: ac.health as f32,
        // a creature's offset can take the pool below 0 (the record: magicka -25 on a 0 start); the pool is 0
        stamina: (ac.stamina as f32).max(0.0),
        magicka: (ac.magicka as f32).max(0.0),
        stamina_regen: race.stamina_regen,
        magicka_regen: race.magicka_regen,
        weapon,
        unarmed_damage: race.unarmed_damage,
        unarmed_reach: race.unarmed_reach,
        armor_rating,
        armor_pieces,
        shield,
        block: skill(BLOCK),
        mass: race.mass,
        scale,
        ref_scale: 1.0,
        radius,
        damage_mult,
        difficulty: DEFAULT_DIFFICULTY,
        attacks,
        style,
        spells,
        resist,
        // the arrows: the best AMMO carried; their projectile's speed and radius are the Iron Arrow's PROJ (3600, 0.5:
        // COMBAT.md 6) until PROJ is in the catalog
        ammo_damage: if weapon.class == Class::Bow { best_ammo } else { 0.0 },
        ammo_speed: 3600.0,
        ammo_radius: 0.5,
        // critical hits need the perks' chance (entries 1 and 17) and WEAP CRDT: not in the catalog yet
        crit_chance: 0.0,
        crit_damage: 0.0,
        shouts: super::shouts::Shouts::NONE,
        kept: false,
    };
    Some(Loadout { stats, npc, level, worn, weapon: primary.unwrap_or(0), ammo: if weapon.class == Class::Bow { best.map_or(0, |a| a.1) } else { 0 }, spells: fl.spells.clone() })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (r892, SK_CRIT_PERKS) A player's critical takes its perks' entry points 1 (the chance, in percent before x 10) and 2 (the
    /// damage), and the struck NPC's 17: Bladesman's rank chain (HasPerk of the next rank == 0, a sword's keyword,
    /// GetPlayerTeammate == 0), an unconditioned set, an OR group, and a condition function not ported (skipped, counted).
    #[test]
    fn r892_the_critical_takes_the_perks_entries_1_2_17() {
        let lo = "# loadout v4\n\
W 00012EB7 class=1 anim=1 dmg=7 reach=1 speed=1 stagger=0.75 weight=9 skill=6 kw=0001E711 crit=3 critmult=1\n\
W 00013982 class=4 anim=4 dmg=11 reach=1 speed=1 stagger=0.75 weight=9 skill=7 kw=0001E712 crit=4 critmult=1\n\
Q 0005F56F ep=1 fn=set v=10 rank=0 c=448.0.0.000C1E90.0.0+560.0.1.0001E711.0.0+453.0.0.00000000.0.0\n\
Q 000C1E90 ep=2 fn=multiply v=1.25 rank=0 c=448.0.0.000C1E91.0.0+560.0.1.0001E711.0.0\n\
Q 000C1E90 ep=1 fn=set v=15 rank=0 c=448.0.0.000C1E91.0.0+560.0.1.0001E711.0.0+453.0.0.00000000.0.0\n\
Q 0403BD06 ep=1 fn=add v=2.5 rank=0 c=-\n\
Q 000D0001 ep=1 fn=set v=50 rank=0 c=560.0.1.0001E713.0.1+560.0.1.0001E711.0.1\n\
Q 000CB406 ep=1 fn=set v=100 rank=0 c=697.0.1.000914E6.0.0+560.0.1.0001E711.0.0\n\
Q 000E0017 ep=17 fn=multiply v=0.5 rank=0 c=-\n\
Q 0001BAC9 ep=32 fn=multiply v=0 rank=0 c=-\n\
Q 000E0018 ep=1 fn=set v=00012EB7:00000021 rank=0 c=-\n";
        let c = Catalog::new(lo, "").unwrap();
        let sword = c.weapon_crit(0x12EB7, 10.0).unwrap(); // 0.2 x 10 x 10 = 20 per mille, 3 damage
        assert_eq!(c.crit_with_perks(true, sword, &[], 0x12EB7), (sword, CritPerks::default()), "no perks: the CRDT's");
        // Bladesman 1 alone (rank 2 not taken): set 10 % -> 100 per mille; its damage entry is rank 2's
        let ((ch, dmg), n) = c.crit_with_perks(true, sword, &[0x5F56F], 0x12EB7);
        assert!((ch - 100.0).abs() < 1e-3 && dmg == 3.0 && n == CritPerks { applied: 1, unported: 0 }, "{ch} {dmg} {n:?}");
        // ranks 1 and 2 taken: rank 1's set is off (HasPerk rank 2 == 0 fails), rank 2 sets 15 % and x1.25 the damage
        let ((ch, dmg), _) = c.crit_with_perks(true, sword, &[0x5F56F, 0xC1E90], 0x12EB7);
        assert!((ch - 150.0).abs() < 1e-3 && (dmg - 3.75).abs() < 1e-5, "{ch} {dmg}");
        // a greatsword (no sword keyword): Bladesman does nothing
        let gs = c.weapon_crit(0x13982, 10.0).unwrap();
        assert_eq!(c.crit_with_perks(true, gs, &[0x5F56F, 0xC1E90], 0x13982).0, gs);
        // an unconditioned add, in perk order after the set: 15 + 2.5 = 17.5 %
        assert!((c.crit_with_perks(true, sword, &[0x5F56F, 0xC1E90, 0x403BD06], 0x12EB7).0 .0 - 175.0).abs() < 1e-3);
        // an OR group: one of its keywords is enough
        assert!((c.crit_with_perks(true, gs, &[0xD0001], 0x13982).0 .0 - 20.0).abs() < 1e-3, "neither keyword");
        assert!((c.crit_with_perks(true, sword, &[0xD0001], 0x12EB7).0 .0 - 500.0).abs() < 1e-3, "the sword's");
        // a condition function not ported: the effect is skipped and counted, never guessed
        assert_eq!(c.crit_with_perks(true, sword, &[0xCB406], 0x12EB7), (sword, CritPerks { applied: 0, unported: 1 }));
        // switch off: the CRDT's whatever the perks
        assert_eq!(c.crit_with_perks(false, sword, &[0x5F56F, 0xC1E90], 0x12EB7).0, sword);
        // entry 17 is the struck one's perks (owner = the target): x0.5 on the percent
        assert!((c.crit_perk_entries(17, &[0xE0017], 0x12EB7, false, 10.0).0 - 5.0).abs() < 1e-6);
        assert_eq!(c.crit_perk_entries(1, &[0xE0017], 0x12EB7, false, 10.0).0, 10.0, "17's effect is not 1's");
        // another entry point's Q line and a non-plain value are not critical entries
        assert_eq!(c.crit_entries.len(), 6);
    }

    /// (r892) The real data: a loadout.txt v4 (SK_LOADOUT_V4; else SK_CATALOG's once it is v4; else r891's out/reports/r891/data
    /// copy in the main checkout) and the installed catalogue (SK_CATALOG/loadout.txt, v3 or older until v4 is installed) both
    /// load; v4's Bladesman and the Iron Sword's CRDT (its % mult is 0 in Skyrim.esm) read as the engine's. Without a v4 file:
    /// NOT RUN, printed (a failure only when SK_LOADOUT_V4 names a file that is not there).
    #[test]
    fn r892_real_loadout_v4_and_v3_both_load() {
        let req = std::env::var("SK_REQUIRE_INPUTS").is_ok_and(|v| !v.is_empty() && v != "0");
        let named = std::env::var("SK_LOADOUT_V4").ok().map(std::path::PathBuf::from);
        let installed = std::env::var("SK_CATALOG").ok().map(|d| std::path::PathBuf::from(d).join("loadout.txt"));
        let v4 = named.clone().or_else(|| installed.clone().filter(|p| std::fs::read_to_string(p).is_ok_and(|t| t.contains("# loadout v4")))).unwrap_or_else(|| {
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../skyrimvr/out/reports/r891/data/loadout.txt")
        });
        match std::fs::read_to_string(&v4) {
            Err(e) => {
                eprintln!("NOT RUN: r892_real_loadout_v4_and_v3_both_load: no loadout v4 at {} ({e}); set SK_LOADOUT_V4", v4.display());
                assert!(named.is_none(), "SK_LOADOUT_V4 names {} and it is not there", v4.display());
            }
            Ok(t) => {
                assert!(t.contains("# loadout v4"), "{} is not a v4 loadout", v4.display());
                let c = Catalog::new(&t, "").unwrap();
                let iron = c.weapon_crit(0x12EB7, 10.0).unwrap();
                assert_eq!(iron, (0.0, 3.0), "the Iron Sword: CRDT 3 damage, % mult 0");
                // Bladesman rank 1 (0005F56F) with the Iron Sword: set 10 % whatever the CRDT's mult
                let ((ch, dmg), n) = c.crit_with_perks(true, iron, &[0x5F56F], 0x12EB7);
                assert!((ch - 100.0).abs() < 1e-3 && dmg == 3.0 && n.applied == 1, "{ch} {dmg} {n:?}");
                let ((_, dmg), _) = c.crit_with_perks(true, iron, &[0x5F56F, 0xC1E90], 0x12EB7);
                assert!((dmg - 3.75).abs() < 1e-5, "Bladesman 2: x1.25 the CRDT damage: {dmg}");
                assert!(c.crit_entries.values().flatten().count() >= 20, "{}", c.crit_entries.values().flatten().count());
                eprintln!("r892: loadout v4 {} read: {} critical perk entries", v4.display(), c.crit_entries.values().flatten().count());
            }
        }
        match installed.and_then(|p| std::fs::read_to_string(&p).ok().map(|t| (p, t))) {
            None => {
                eprintln!("NOT RUN: r892_real_loadout_v4_and_v3_both_load: the installed catalogue's loadout.txt (SK_CATALOG)");
                assert!(!req, "SK_REQUIRE_INPUTS is set and SK_CATALOG/loadout.txt is missing");
            }
            Some((p, t)) => {
                let c = Catalog::new(&t, "").unwrap_or_else(|e| panic!("{}: {e}", p.display()));
                if !t.contains("# loadout v4") {
                    assert_eq!(c.weapon_crit(0x12EB7, 10.0), Some((0.0, 0.0)), "a catalogue before v4: no CRDT, no critical");
                }
                eprintln!("r892: installed {} read", p.display());
            }
        }
    }

    /// (r891) A player's critical comes from its weapon's CRDT (loadout v4).
    #[test]
    fn r891_the_weapons_critical_is_the_crdt() {
        // v4: the CRDT on the W line (Iron Sword: 3 damage, mult 1); the chance = 10 x (1 + 1) x 0.1 x the AV x the mult
        let c = Catalog::new("# loadout v4\nW 00012EB7 class=1 anim=1 dmg=7 reach=1 speed=1 stagger=0.75 weight=9 skill=6 kw=- crit=3 critmult=1\nW 00012EB8 class=1 anim=1 dmg=7 reach=1 speed=1 stagger=0.75 weight=9 skill=6 kw=-\n", "").unwrap();
        let (chance, dmg) = c.weapon_crit(0x12EB7, 10.0).unwrap();
        assert!((chance - 20.0).abs() < 1e-4 && dmg == 3.0, "{chance} {dmg}");
        assert_eq!(c.weapon_crit(0x12EB7, 0.0), Some((0.0, 3.0)), "no CriticalChance reported: no chance");
        assert_eq!(c.weapon_crit(0x12EB8, 10.0), Some((0.0, 0.0)), "a v3 line (no CRDT): no critical, as before");
        assert_eq!(c.weapon_crit(0x99, 10.0), None);
    }

    /// The catalog is shared: an attack with fields this loader doesn't know (a newer export's) still reads, and the
    /// version line is skipped.
    #[test]
    fn newer_attack_fields_and_the_version_line_are_tolerated() {
        let a = parse_attack("1.5:1:1.5:65:0:0.65:0:0:100").unwrap().unwrap();
        assert_eq!((a.damage_mult, a.recovery, a.knockdown), (1.5, 0.0, 0.0));
        assert_eq!(parse_attack("1:1:1:65:0:0.5:1.5:2").unwrap().unwrap().knockdown, 2.0);
        assert!(parse_attack("1:1:1").is_none());
        assert!(Catalog::new("# loadout v2\nM 0001397D dmg=8\n", "").is_ok_and(|c| c.ammo.get(&0x1397D) == Some(&8.0)));
    }

    #[test]
    fn an_attack_line_carries_its_knock_downs() {
        // seven ATKD fields; an eighth, knockDown; anything after is a later format's: ignored, never refused
        let b = parse_attack("2:1:0:50:0:0:0:1").unwrap().unwrap();
        assert_eq!(b.knockdown, 1.0);
        let c = parse_attack("1:1:0:50:0:1:0").unwrap().unwrap();
        assert_eq!(c.knockdown, 0.0);
        assert!(parse_attack("1:1:0:50:0:1:0:0:5:6").is_some());
        assert!(parse_attack("1:1:0:50:0:1").is_none());
        assert_eq!(parse_attack("-"), Some(None));
        // v2: the R line's area= key (GiantRace's power slot, 100), and the version line and unknown keys are ignored
        let line = "R 000131F9 health=1 magicka=1 stamina=1 mass=10 udmg=1 ureach=1 sregen=1 mregen=1 hm=1 hf=1 spells=- atk=1:1:1:65:0:0.5:1.5,1.5:1:1.5:65:0:0.65:0,-,- area=0,100,0,0 future=7";
        let c = Catalog::new(&format!("# loadout.txt v2\n{line}\n"), "").unwrap();
        let r = &c.races[&0x131F9];
        assert_eq!(r.attacks[1].unwrap().area_knock, 100.0);
        assert_eq!(r.attacks[0].unwrap().area_knock, 0.0);
    }
    use crate::codec::W;

    /// loadout.txt and detection.txt, or None where they are not on this machine (the tests then skip).
    fn data() -> Option<(String, String)> {
        let l = crate::ai::test_data("loadout.txt")?;
        let d = crate::ai::test_data("detection.txt")?;
        Some((l, d))
    }

    fn bytes(s: &Stats) -> Vec<u8> {
        let mut w = W::default();
        crate::combat::put_stats(&mut w, s);
        w.b
    }

    #[test]
    fn party_level_rule() {
        assert_eq!(party_level(&[1, 10, 40]), 28);
        assert_eq!(party_level(&[7]), 7);
        assert_eq!(party_level(&[1, 2]), 1, "floor((2 + 1.5) / 2)");
        assert_eq!(party_level(&[3, 4, 4]), 3, "floor((4 + 3.67) / 2)");
        assert_eq!(party_level(&[]), 1);
    }

    #[test]
    fn piece_rating_rounds_up() {
        assert_eq!(piece_rating(20.0, 20.0), 26.0, "20 x 1.3 stays 26");
        assert_eq!(piece_rating(20.0, 15.0), 25.0, "20 x 1.225 = 24.5");
        assert_eq!(piece_rating(20.0, 0.0), 20.0);
        assert_eq!(piece_rating(0.0, 100.0), 0.0);
    }

    #[test]
    fn eligible_entries() {
        let l = |flags| List { flags, none: 0, entries: vec![(1, 10, 1), (5, 11, 1), (5, 12, 1), (9, 13, 1)] };
        let refs = |v: Vec<(u32, u32, u32)>| v.iter().map(|e| e.1).collect::<Vec<_>>();
        assert_eq!(refs(eligible(&l(1), 6)), vec![10, 11, 12], "all levels <= 6");
        assert_eq!(refs(eligible(&l(0), 6)), vec![11, 12], "only the highest level <= 6");
        assert_eq!(refs(eligible(&l(0), 0)), Vec::<u32>::new());
    }

    #[test]
    fn orgnar() {
        let Some((l, d)) = data() else { return };
        let cat = Catalog::new(&l, &d).unwrap();
        let o = load_full(&cat, 0x13479, 1, 7).unwrap();
        let s = o.stats;
        assert_eq!((s.health, s.stamina, s.magicka), (75.0, 60.0, 60.0), "his DNAM");
        assert_eq!(s.block, 22.0, "his DNAM Block");
        assert_eq!(s.weapon.skill, 24.0, "his One-handed");
        assert_eq!(o.level, 4);
        assert!(crate::combat::stats_ok(&s));
        if s.weapon.form != 0x1F4 {
            assert!(cat.is_weapon(s.weapon.form), "{:08X}", s.weapon.form);
        }
        // a Nord: the race's numbers
        let nord = Stats::unarmed_nord();
        assert_eq!((s.mass, s.unarmed_damage, s.unarmed_reach, s.stamina_regen, s.magicka_regen), (nord.mass, nord.unarmed_damage, nord.unarmed_reach, nord.stamina_regen, nord.magicka_regen));
        assert_eq!(s.attacks, HUMANOID_ATTACKS, "the Nord ATKD entries are the humanoid ones");
        assert_eq!((s.scale, s.radius), (1.03, 14.0 * 1.03));
    }

    #[test]
    fn level_one_bandit() {
        let Some((l, d)) = data() else { return };
        let cat = Catalog::new(&l, &d).unwrap();
        let o = load_full(&cat, 0x39CF5, 1, 7).unwrap();
        let s = o.stats;
        assert_eq!((s.health, s.stamina, s.magicka), (35.0, 70.0, 25.0));
        assert_eq!((s.armor_rating, s.armor_pieces), (45.0, 3), "{:?}", o.worn);
        assert_eq!(s.damage_mult, 0.5, "crNerfDamage05");
        assert_eq!(s.style, super::super::presets::CS_HUMAN_MELEE_LVL1);
        assert_eq!((s.block, s.weapon.skill), (20.0, 20.0));
        assert!(cat.is_weapon(s.weapon.form), "{:08X}", s.weapon.form);
        assert!(matches!(s.weapon.class, Class::OneHand | Class::Dagger | Class::TwoHand));
        assert!(crate::combat::stats_ok(&s));
        // the preset's numbers where the gear is the preset's: its mace (SteelMace 00013988) is one of the rolls
        let preset = super::super::presets::preset("bandit-l1-mace").unwrap();
        let mut maces = 0;
        for seed in 0..64 {
            let s = load(&cat, 0x39CF5, 1, seed).unwrap();
            if s.weapon.form == 0x13988 {
                maces += 1;
                assert_eq!(s.weapon, preset.weapon);
            }
            assert_eq!((s.health, s.stamina, s.magicka, s.damage_mult), (35.0, 70.0, 25.0, 0.5));
        }
        assert!(maces > 0, "the preset's mace is among the level-1 bandit's rolls");
    }

    #[test]
    fn delphine_at_levels() {
        let Some((l, d)) = data() else { return };
        let cat = Catalog::new(&l, &d).unwrap();
        let mut healths = Vec::new();
        for (party, level) in [(1u32, 10u32), (10, 10), (40, 30)] {
            let o = load_full(&cat, 0x13478, party, 3).unwrap();
            assert_eq!(o.level, level, "party {party}");
            assert!(crate::combat::stats_ok(&o.stats));
            healths.push(o.stats.health);
        }
        assert_eq!(healths[0], 190.0, "her DNAM at level 10");
        assert_eq!(healths[0], healths[1]);
        assert!(healths[2] > healths[1]);
        // her own combat style (csDelphine), her Breton magic resistance, her Block and One-handed from the autocalc
        let s = load(&cat, 0x13478, 10, 3).unwrap();
        assert_eq!((s.style.offensive, s.style.defensive), (0.5, 0.45));
        assert_eq!(s.resist[0], 25.0);
        assert_eq!((s.block, s.weapon.skill), (28.0, 28.0));
    }

    #[test]
    fn same_inputs_same_bytes() {
        let Some((l, d)) = data() else { return };
        let cat = Catalog::new(&l, &d).unwrap();
        for (npc, level) in [(0x39CF5u32, 1u32), (0x13478, 28), (0x13479, 5)] {
            let a = bytes(&load(&cat, npc, level, 99).unwrap());
            let b = bytes(&load(&cat, npc, level, 99).unwrap());
            assert_eq!(a, b);
        }
        // another catalog parse gives the same bytes
        let cat2 = Catalog::new(&l, &d).unwrap();
        assert_eq!(bytes(&load(&cat, 0x39CF5, 3, 5).unwrap()), bytes(&load(&cat2, 0x39CF5, 3, 5).unwrap()));
    }

    #[test]
    fn every_npc_that_loads_is_sound() {
        let Some((l, d)) = data() else { return };
        let cat = Catalog::new(&l, &d).unwrap();
        let (mut loaded, mut bad, mut fire) = (0, Vec::new(), 0);
        for npc in cat.npcs().collect::<Vec<_>>() {
            for party in [1, 12, 40] {
                if let Some(s) = load(&cat, npc, party, 1) {
                    loaded += 1;
                    fire += (s.spells[0].element == Element::Fire) as u32;
                    if !crate::combat::stats_ok(&s) {
                        bad.push(format!("{npc:08X}@{party}"));
                    }
                }
            }
        }
        eprintln!("{loaded} loads, {} bad", bad.len());
        assert!(loaded > 3000, "{loaded} loads");
        assert!(fire > 10, "{fire} loads with a fire spell in the right hand");
        assert!(bad.is_empty(), "stats_ok fails for {} loads: {:?}", bad.len(), &bad[..bad.len().min(20)]);
    }

    #[test]
    fn a_leveled_character_gives_a_leaf() {
        let Some((l, d)) = data() else { return };
        let cat = Catalog::new(&l, &d).unwrap();
        let lists: Vec<u32> = cat.char_lists.keys().copied().collect();
        let mut n = 0;
        for form in lists {
            if let Some(o) = load_full(&cat, form, 10, 4) {
                assert!(cat.has_npc(o.npc), "{form:08X} -> {:08X}", o.npc);
                n += 1;
            }
        }
        assert!(n > 100, "{n} leveled characters loaded");
    }

    /// (r996) Every NPC whose kit is a bow, by the records: how many carry its ammo (the launch names it), how many none.
    #[test]
    fn r996_real_bow_kits_name_their_ammo() {
        let Some((l, d)) = data() else { return };
        let cat = Catalog::new(&l, &d).unwrap();
        let crossbows: std::collections::BTreeSet<u32> = l.lines().filter(|x| x.starts_with("W ") && x.contains(" anim=9 ")).filter_map(|x| hex(x.split(' ').nth(1)?)).collect();
        let (mut n, mut bare, mut cross) = (0, Vec::new(), std::collections::BTreeSet::new());
        for npc in cat.npcs().collect::<Vec<_>>() {
            for seed in 0..4 {
                let Some(o) = load_full(&cat, npc, 20, seed) else { continue };
                if o.stats.weapon.class != Class::Bow {
                    assert_eq!(o.ammo, 0, "{npc:08X}: no bow, no arrow");
                    continue;
                }
                n += 1;
                if o.ammo == 0 {
                    bare.push(npc);
                } else {
                    assert_eq!(cat.ammo[&o.ammo], o.stats.ammo_damage, "{npc:08X}: the ammo named is the one the damage is of");
                }
                if crossbows.contains(&o.weapon) {
                    cross.insert(o.ammo);
                } else {
                    // (the bolts are Dawnguard's: 02000BB3 steel, 0200D099 dwarven, 0200F1xx their exploding ones)
                    assert!(!matches!(o.ammo, 0x2000BB3 | 0x200D099 | 0x200F1A0..=0x200F1BF), "{npc:08X}: a bolt {:08X} on a bow {:08X}", o.ammo, o.weapon);
                }
            }
        }
        bare.dedup();
        eprintln!("r996: {n} bow kits; {} NPCs with a bow and no ammo: {:08X?}; the crossbows' ammo {cross:08X?}", bare.len(), &bare[..bare.len().min(40)]);
        assert!(n > 500, "{n} bow kits");
        // EncBandit01MissileNordM, the probe's archer (probe-r982-archer-draw)
        let o = load_full(&cat, 0x37C00, 1, 0xFE00_E796).unwrap();
        eprintln!("r996: 00037C00: bow {:08X}, ammo {:08X}", o.weapon, o.ammo);
        assert!(o.stats.weapon.class == Class::Bow && o.ammo != 0);
        // the UseWeapon archers whose looses drew nothing: Helgen's tower archer 000D56D7, 00029613 (p458 setup-scripts-server)
        for (form, base) in [(0xD56D7u64, 0xD7D8E), (0x29613, 0x1E79E)] {
            let o = load_full(&cat, base, 1, form).unwrap();
            eprintln!("r996: {form:08X} (base {base:08X}): weapon {:08X} {:?}, ammo {:08X}", o.weapon, o.stats.weapon.class, o.ammo);
            assert!(o.stats.weapon.class == Class::Bow && o.ammo != 0, "{form:08X}");
        }
    }

    // ---- a synthetic world (runs without the game's files) ----

    /// (r996) A bow kit names its best ammo (the lower form on a tie), a bow with none names none, a sword kit names none.
    #[test]
    fn r996_a_bow_kit_names_the_ammo_it_shoots() {
        let kit = |items: &str| {
            let old = "items=00000C01:1,00000C02:1,00000A03:1,00000A10:3,";
            assert!(LOADOUT.contains(old));
            let lo = format!("{}M 00000A11 dmg=12\nM 00000A12 dmg=12\n", LOADOUT.replace(old, items));
            load_full(&Catalog::new(&lo, DETECTION).unwrap(), 0x100, 1, 3).unwrap()
        };
        let o = kit("items=00000A03:1,00000A10:3,00000A12:1,00000A11:1,");
        assert_eq!((o.weapon, o.ammo, o.stats.ammo_damage), (0xA03, 0xA11, 12.0));
        let o = kit("items=00000A03:1,00000A10:3,");
        assert_eq!((o.weapon, o.ammo, o.stats.ammo_damage), (0xA03, 0xA10, 8.0));
        let o = kit("items=00000A03:1,");
        assert_eq!((o.weapon, o.ammo, o.stats.ammo_damage), (0xA03, 0, 0.0), "no arrows carried: none is invented");
        let o = kit("items=00000A02:1,00000A03:1,00000A10:3,");
        assert_eq!((o.weapon, o.ammo), (0xA02, 0), "the sword is in hand: no arrow");
    }

    /// detection.txt lines: a Nord-like race (One-handed +5), a class weighting One-handed, Block and Heavy Armor, and
    /// auto-calculated NPC 100 at level 5.
    const DETECTION: &str = "RS 00000200 boosts=6:5,255:0,255:0,255:0,255:0,255:0,255:0 start=50,50,50\n\
CL 00000300 skills=1,0,0,1,0,1,0,0,0,0,0,0,0,0,0,0,0,0 hms=1,1,1\n\
NS 00000100 acbs=100000000000000005000000000064000000000000000000 class=00000300 race=00000200 template=00000000 dnam=- lvln=0\n";

    /// loadout.txt lines: swords (the second has the keyword the perk reads), a bow and arrows, three body pieces and a
    /// shield, a leveled weapon list, an ability and a Firebolt, the race and the NPC.
    const LOADOUT: &str = "W 00000A01 class=1 anim=1 dmg=10 reach=1 speed=1 stagger=0.5 weight=9 skill=6 kw=00000E01\n\
W 00000A02 class=1 anim=1 dmg=7 reach=1 speed=1.1 stagger=0.25 weight=8 skill=6 kw=-\n\
W 00000A03 class=4 anim=7 dmg=6 reach=1 speed=1 stagger=0 weight=5 skill=8 kw=-\n\
M 00000A10 dmg=8\n\
A 00000B01 biped=4 rating=20 kind=H\n\
A 00000B02 biped=4 rating=10 kind=L\n\
A 00000B03 biped=512 rating=20 kind=H\n\
A 00000B04 biped=128 rating=5 kind=C\n\
I 00000C01 flags=1 none=0 e=1:00000A02:1,10:00000A01:1\n\
I 00000C02 flags=3 none=100 e=1:00000A01:1\n\
O 00000D10 items=00000B04\n\
P 00000D01 e=2/00000E01.1.0.0\n\
S 00000F01 kind=spell cost=40 charge=0.5 res=- dmg=25:1:0:2500:10:20\n\
S 00000F02 kind=ability cost=0 charge=0 res=41:30,44:-10 dmg=-\n\
R 00000200 health=50 magicka=50 stamina=50 mass=1.5 udmg=4 ureach=96 sregen=5 mregen=3 hm=1.1 hf=1 spells=00000F02 atk=-,-,-,-\n\
T 00000100 tpl=00000000 flags=0 tplist=0 race=00000200 female=0 height=1 bounds=-22,-14,0,22,14,100 items=00000C01:1,00000C02:1,00000A03:1,00000A10:3,00000B01:1,00000B02:1,00000B03:1 outfit=00000D10 csty=00000000 attack_race=00000000 perks=00000D01 spells=00000F01\n";

    #[test]
    fn synthetic_loadout() {
        let cat = Catalog::new(LOADOUT, DETECTION).unwrap();
        // level 5: the leveled list's flag 0x1 makes only the level-1 sword eligible; the second list always gives nothing
        let o = load_full(&cat, 0x100, 1, 3).unwrap();
        assert_eq!(o.level, 5);
        let s = o.stats;
        assert_eq!(s.weapon.form, 0xA02);
        assert_eq!((s.weapon.damage, s.weapon.speed, s.weapon.class), (7.0, 1.1, Class::OneHand));
        assert_eq!(s.damage_mult, 1.0, "the perk wants the keyword of the other sword");
        // skills: 15 + 5 (race) + 4 levels x 8 points over weights 1, 1, 1 (One-handed, Block, Heavy Armor): 10 each, 2 left over
        assert_eq!(s.weapon.skill, 15.0 + 5.0 + 10.0, "the two remainder points go to the later skills of equal weight");
        // worn: the body piece B01 (heavy 20 x (1 + 1.5 x skill / 100)) beats B02, the boots (clothing, no skill) wear 5,
        // the shield is B03's raw rating
        let heavy = ac_skill(&cat, 11);
        assert_eq!(s.armor_rating, piece_rating(20.0, heavy) + 5.0);
        assert_eq!(s.armor_pieces, 2);
        assert_eq!(o.worn, vec![0xB01, 0xB03, 0xB04]);
        assert_eq!(s.shield, 20.0);
        // the Firebolt in the right hand, the left empty; the ability's resistances: fire 30, magic -10 (a weakness)
        assert_eq!((s.spells[0].form, s.spells[0].element, s.spells[0].magnitude, s.spells[0].cost), (0xF01, Element::Fire, 25.0, 40.0));
        assert_eq!(s.spells[0].skill, 15.0, "Destruction");
        assert_eq!(s.spells[1], NO_SPELL);
        assert_eq!(s.resist, [-10.0, 30.0, 0.0, 0.0]);
        // the race: scale 1.1, radius from the OBND (14 x 1.1), the race's mass; the humanoid attack data
        assert_eq!((s.mass, s.attacks), (1.5, HUMANOID_ATTACKS));
        assert!((s.scale - 1.1).abs() < 1e-6 && (s.radius - 14.0 * 1.1).abs() < 1e-5);
        assert_eq!(s.style, NEUTRAL_STYLE, "no combat style and no default one in the catalog");
        assert!(crate::combat::stats_ok(&s));
        // a bigger party does not change a fixed-level NPC
        assert_eq!(bytes(&s), bytes(&load(&cat, 0x100, 30, 3).unwrap()));
        // an unknown NPC does not load
        assert!(load(&cat, 0x999, 1, 3).is_none());
    }

    fn ac_skill(cat: &Catalog, av: u8) -> f32 {
        let (_, s) = autocalc::resolve(0x100, &cat.det, 1, &|_| None, &ENGINE).unwrap();
        s.skill(av) as f32
    }

    #[test]
    fn synthetic_perk_and_leveled_choice() {
        // the sword at 10 only exists from level 10: with a level-10 NPC the list's both entries are eligible and the
        // roll picks one; the perk's x2 holds only with the keyworded sword
        let det = DETECTION.replace("05000000", "0a000000");
        let cat = Catalog::new(LOADOUT, &det).unwrap();
        let mut seen = [false; 2];
        for seed in 0..32 {
            let o = load_full(&cat, 0x100, 1, seed).unwrap();
            assert_eq!(o.level, 10);
            match o.stats.weapon.form {
                0xA01 => {
                    assert_eq!(o.stats.damage_mult, 2.0, "the perk's keyword is on this sword");
                    seen[0] = true;
                }
                0xA02 => {
                    assert_eq!(o.stats.damage_mult, 1.0);
                    seen[1] = true;
                }
                f => panic!("{f:X}"),
            }
        }
        assert_eq!(seen, [true, true], "both swords are rolled by some seed");
    }

    #[test]
    fn rolls_are_deterministic_and_vary_with_the_seed() {
        // a list with many entries: the same seed gives the same pick, other seeds reach several
        let entries: Vec<String> = (0..8).map(|i| format!("1:{:08X}:1", 0xA10 + i)).collect();
        let lo = format!("{}I 00000C03 flags=1 none=0 e={}\nO 00000D11 items=00000C03\n", LOADOUT, entries.join(","));
        let cat = Catalog::new(&lo, DETECTION).unwrap();
        let mut got = std::collections::BTreeSet::new();
        for seed in 0..64u64 {
            let mut a = Vec::new();
            let mut b = Vec::new();
            expand(&cat, &mut Roller { seed, npc: 5, n: 0 }, 5, 0xD11, 1, 0, &mut a);
            expand(&cat, &mut Roller { seed, npc: 5, n: 0 }, 5, 0xD11, 1, 0, &mut b);
            assert_eq!(a, b);
            assert_eq!(a.len(), 1);
            got.insert(a[0].0);
        }
        assert!(got.len() >= 6, "{got:?}");
    }

    #[test]
    fn use_all_and_each_count() {
        let lo = format!(
            "{}I 00000C04 flags=5 none=0 e=1:00000B01:1,1:00000B04:2\nI 00000C05 flags=3 none=0 e=1:00000B04:1\n",
            LOADOUT
        );
        let cat = Catalog::new(&lo, DETECTION).unwrap();
        let mut r = Roller { seed: 1, npc: 1, n: 0 };
        let mut out = Vec::new();
        expand(&cat, &mut r, 1, 0xC04, 1, 0, &mut out);
        assert_eq!(out, vec![(0xB01, 1), (0xB04, 2)], "use all gives every eligible entry with its count");
        out.clear();
        expand(&cat, &mut r, 1, 0xC05, 3, 0, &mut out);
        assert_eq!(out, vec![(0xB04, 1); 3], "for each count: one roll each");
        out.clear();
        expand(&cat, &mut r, 1, 0xC02, 1, 0, &mut out);
        assert!(out.is_empty(), "chance none 100");
    }

    /// A Nord player with an Iron Sword, an Iron Shield and Unrelenting Force's two words: the records' numbers.
    #[test]
    fn a_player_from_its_gear() {
        let (Some(text), Some(det)) = (crate::ai::test_data("loadout.txt"), crate::ai::test_data("detection.txt")) else { return };
        let cat = Catalog::new(&text, &det).unwrap();
        let mut skills = [15.0f32; 18];
        skills[0] = 30.0; // OneHanded
        let gear = PlayerGear { health: 120.0, magicka: 100.0, stamina: 110.0, right: 0x12EB7, left: 0x12EB6, shouts: vec![(0x13E07, 2)], shout_recovery_mult: 1.0, difficulty: 2, scale: 1.0, ..Default::default() };
        let s = player_stats(&cat, &gear, &skills, 0x13746, false).expect("NordRace");
        assert_eq!((s.health, s.weapon.form, s.weapon.class, s.weapon.damage, s.weapon.skill), (120.0, 0x12EB7, Class::OneHand, 7.0, 30.0));
        assert_eq!((s.shield, s.shouts.words(0x13E07)), (20.0, 2));
        assert!(crate::combat::stats_ok(&s));
        assert!(player_stats(&cat, &gear, &skills, 0x1234, false).is_none());
    }
}
